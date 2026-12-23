//! The bridge sink that splices plugin nodes into Rust's UI batches.

use std::{
   collections::{
      HashMap,
      HashSet,
   },
   sync::{
      Mutex,
      PoisonError,
      atomic::Ordering,
   },
};

use memchr::memmem;
use phoenix_runtime::permissions::badge_target;
use phoenix_ui_mobile::{
   Op,
   Prop,
   Props,
   ViewKind,
   decode,
   encode,
   get_prop,
   mirror::Created,
   prop,
   set_prop,
};
use phoenix_wire::Value;

use crate::{
   bridge::{
      Action,
      Sink,
   },
   patches::{
      ACTIVE,
      FORCE_VALUE,
      GUARDING,
      HIDDEN,
      ORIGINALS,
      PAGE,
      Patches,
      ROOT_ID,
      Slot,
      SlotKind,
      aids,
      colors,
      held::overlay,
      patches,
      profile::{
         avatar_user_in_mirror,
         profile_avatar,
         profile_user,
         profile_user_in_mirror,
      },
      props::apply_prop_patch,
      targets::Target,
      tints::recolored,
   },
};

/// Swaps hooked text Rust puts in an input back to what Discord has. Returns
/// whether it swapped any.
fn restore_originals(ops: &mut [Op]) -> bool {
   let originals = ORIGINALS.lock().unwrap_or_else(PoisonError::into_inner);
   let original = |text: &str| {
      originals
         .iter()
         .find(|(shown, _)| shown == text)
         .map(|(_, original)| original.clone())
   };
   let mut restored = false;
   for op in ops {
      let (Op::Update { props, .. } | Op::Create { props, .. }) = op else {
         continue;
      };
      for (key, value) in props.iter_mut() {
         let text = match value {
            Value::Str(text) if *key == Prop::VALUE => text,
            Value::Obj(fields) if *key == FORCE_VALUE => {
               let Some((_, Value::Str(text))) = fields
                  .iter_mut()
                  .find(|(field, _)| *field == Prop::TEXT.key())
               else {
                  continue;
               };
               text
            },
            _ => continue,
         };
         if let Some(original) = original(text) {
            *text = original;
            restored = true;
         }
      }
   }
   restored
}

/// Unwraps custom badge icon URLs encoded as `/badge-icons/phx_u_<hex>.png`
/// (from `phoenix.discord.onResponse` plugins injecting entries into profile
/// `badges[]` and the badge directory) back to their real `https://` image URI.
///
/// The badge sheet draws animated art at 180 inside a 120 slot with negative
/// margins. Unwrapped art keeps the static 120 size so small GIFs are not
/// scaled up.
fn unwrap_badge_uris(ops: &mut [Op]) -> bool {
   const MARKER: &str = "/badge-icons/phx_u_";
   const BADGE_ART: i32 = 120;
   let mut changed = false;
   for op in ops {
      let (Op::Create { props, .. } | Op::Update { props, .. }) = op else {
         continue;
      };
      let mut unwrapped = false;
      for (key, value) in props.iter_mut() {
         if *key != Prop::URI {
            continue;
         }
         let Value::Str(uri) = value else {
            continue;
         };
         let Some(pos) = uri.find(MARKER) else {
            continue;
         };
         let hex = &uri[pos + MARKER.len()..];
         let hex = hex.split(['.', '?', '#']).next().unwrap_or(hex);
         if let Some(decoded) = badge_target(hex) {
            *uri = decoded;
            unwrapped = true;
         }
      }
      if !unwrapped {
         continue;
      }
      changed = true;
      for (key, value) in props.iter_mut() {
         let is_size = *key == prop!("width") || *key == Prop::HEIGHT;
         match value {
            Value::Rect(margin)
               if *key == Prop::MARGIN && margin.iter().any(|side| *side < 0.0) =>
            {
               *margin = [0.0, 0.0, 0.0, 12.0];
            },
            Value::F64(size) if is_size && *size > f64::from(BADGE_ART) => {
               *size = f64::from(BADGE_ART);
            },
            Value::I32(size) if is_size && *size > BADGE_ART => *size = BADGE_ART,
            _ => {},
         }
      }
   }
   changed
}

/// Feeds a batch to the mirror while no patch is active, so one turned on
/// later starts from the live tree.
fn track(ops: &[Op], debug: bool) {
   let mut state = patches();
   state.mirror.apply(ops, debug);
   if let Some(found) = state.mirror.root() {
      ROOT_ID.store(found, Ordering::Release);
      state.note_root_ready();
   }
}

pub struct PatchSink;

impl Sink for PatchSink {
   fn ops(&self, batch: &[u8]) -> Action {
      let active = ACTIVE.load(Ordering::Acquire);
      let debug = phoenix_runtime::remote::enabled();
      let has_badge_uri = memmem::find(batch, b"/badge-icons/phx_u_").is_some();
      let no_haptics = crate::bridge::haptics_disabled();
      if !active && !GUARDING.load(Ordering::Acquire) && !has_badge_uri && !no_haptics {
         let root = ROOT_ID.load(Ordering::Acquire);
         if !debug && root != 0 && memmem::find(batch, &root.to_le_bytes()).is_none() {
            return Action::Pass;
         }
         if let Ok(ops) = decode(batch) {
            if debug {
               crate::debug::record_ops(&ops);
            }
            track(&ops, debug);
         }
         return Action::Pass;
      }
      let mut ops = match decode(batch) {
         Ok(ops) => ops,
         Err(err) => {
            log::warn!("patches: undecodable batch: {err}");
            return Action::Pass;
         },
      };
      // A rewrite below may add or drop word lists, which would point the
      // batch's later patches at other lists.
      if !phoenix_ui_mobile::resolve_word_patches(&mut ops) {
         log::warn!("patches: a word patch did not resolve, leaving the batch as sent");
         return Action::Pass;
      }
      if debug {
         crate::debug::record_ops(&ops);
      }
      let root = ROOT_ID.load(Ordering::Acquire);
      if !active && (debug || root == 0 || memmem::find(batch, &root.to_le_bytes()).is_some()) {
         track(&ops, debug);
      }
      let restored = restore_originals(&mut ops)
         | (has_badge_uri && unwrap_badge_uris(&mut ops))
         | (no_haptics && phoenix_ui_mobile::strip_haptic_props(&mut ops))
         | colors::apply(&mut ops);
      let rewritten = if active {
         patches().rewrite(ops, restored)
      } else {
         restored.then_some(ops)
      };
      rewritten.map_or(Action::Pass, |ops| {
         phoenix_ui_mobile::rejected(&ops).map_or_else(
            || Action::Replace(encode(&ops)),
            |why| {
               blame(&ops, why);
               Action::Pass
            },
         )
      })
   }

   fn dispatch(&self, frame: &[u8]) -> Action {
      if !ACTIVE.load(Ordering::Acquire) && !phoenix_runtime::remote::enabled() {
         return Action::Pass;
      }
      patches().filter(frame)
   }
}

impl Patches {
   /// Mirrors `ops` and splices plugin nodes in. `None` leaves the batch as
   /// it was.
   fn rewrite(&mut self, ops: Vec<Op>, restored: bool) -> Option<Vec<Op>> {
      let mut mine = Vec::new();
      let mut touched = HashSet::new();
      let mut patch_ops: HashMap<i32, (Props, Vec<String>)> = HashMap::new();
      let mut list_updates: HashSet<i32> = HashSet::new();
      // Read before the mirror takes the new ids.
      let renaming = self.renamed(&ops);
      let mut extra_deletes;
      {
         let (created, deleted) = self.mirror.apply(&ops, phoenix_runtime::remote::enabled());
         if let Some(found) = self.mirror.root() {
            ROOT_ID.store(found, Ordering::Release);
            self.note_root_ready();
         }
         let renamed;
         (extra_deletes, renamed) = self.forget(&deleted, renaming, &created, &mut touched);
         self.track_texts(&ops, &created, &deleted);
         let named = self.named(&created, renamed);

         let skip_action_placement =
            self.match_prop_patches(&named, &created, &mut patch_ops, &mut list_updates);
         self.notify_watchers(&named);
         self.answer_delete(&named, &mut patch_ops);
         self.learn(&named, &ops, &created);
         self.anchor(
            named,
            skip_action_placement,
            &created,
            &mut mine,
            &mut touched,
         );
         extra_deletes.extend(self.replace_names(&ops, &mut mine, &mut touched));
         extra_deletes.extend(self.settle_textless(&ops, &mut mine, &mut touched));
      }

      let composer_slash = self
         .mirror
         .composer()
         .is_some_and(|(_, text)| text.starts_with('/'));
      let mut extra = Vec::new();
      if !self.commands.is_empty()
         && self.suggestions.scroll.is_some()
         && (self.has_suggestions() || composer_slash)
      {
         self.suggest(&mut extra);
      }

      let settled = self.refresh_hidden();
      let slot_parents = self
         .slots
         .iter()
         .map(|slot| slot.parent)
         .collect::<HashSet<_>>();
      if touched.is_empty()
         && extra_deletes.is_empty()
         && extra.is_empty()
         && settled.is_empty()
         && patch_ops.is_empty()
         && list_updates.is_empty()
         && !restored
         && !self.rewrites(&ops, &slot_parents)
      {
         return None;
      }

      let mut splice = Splice {
         patch_ops,
         list_updates,
         extra_deletes,
         slot_parents,
         touched,
         left: Vec::new(),
         recolor: Vec::new(),
      };
      let mut out = mine;
      for op in ops {
         self.splice(op, &mut splice, &mut out);
      }
      for list_id in splice.list_updates {
         if let Some(op) = self.list_update_op(list_id) {
            out.push(op);
         }
      }
      for parent in splice.touched {
         out.push(Op::Children {
            id:  parent,
            ids: self.merged(parent),
         });
      }
      if !splice.extra_deletes.is_empty() {
         out.push(Op::Delete {
            ids: splice.extra_deletes,
         });
      }
      out.extend(settled);
      out.extend(extra);
      for pager in splice.left {
         out.extend(self.leave_tab(pager, None));
      }
      for (pager, index) in splice.recolor {
         out.extend(self.rust_label_colors(pager, index));
      }
      out.append(&mut self.late);
      Some(out)
   }

   fn track_texts(&mut self, ops: &[Op], created: &Created<'_>, deleted: &[i32]) {
      for id in deleted {
         self.texts.remove(id);
      }
      for (id, (kind, props)) in created {
         if **kind == ViewKind::Text
            && let Some(message) = self.text_message(*id)
         {
            self.texts.insert(*id, (message, (*props).clone()));
         }
      }
      for op in ops {
         if let Op::Update { id, props } = op
            && let Some(height) = get_prop(props, Prop::HEIGHT)
            && self
               .anchors
               .get(&Target::Tab)
               .is_some_and(|pagers| pagers.contains(id))
         {
            self.rust_heights.insert(*id, height.clone());
         }
         if let Op::Update { id, props } = op
            && let Some((_, stored)) = self.texts.get_mut(id)
         {
            for (key, value) in props {
               set_prop(stored, *key, Some(value.clone()));
            }
         }
      }
   }

   fn learn(&mut self, named: &[i32], ops: &[Op], created: &Created<'_>) {
      for id in named {
         let aid = self
            .mirror
            .accessibility_id(*id)
            .unwrap_or_default()
            .to_owned();
         self.templates.learn(&self.mirror, *id, &aid, created);
         if aid == aids::SUGGESTIONS {
            self.suggestions.scroll = Some(*id);
         }
         if aid == aids::PROFILE_TAB_PAGES {
            self.seen.profile_user =
               profile_user(ops).or_else(|| profile_user_in_mirror(&self.mirror, *id));
         } else if aid == aids::AVATAR
            && self.seen.profile_user.is_none()
            && profile_avatar(&self.mirror, *id) == Some(*id)
         {
            // The profile's avatar came after its tab pages.
            self.seen.profile_user = avatar_user_in_mirror(&self.mirror, *id);
         }
      }
      if self.suggestions.scroll.is_some() {
         self.learn_suggestion_row(created);
      }
   }

   fn anchor(
      &mut self,
      named: Vec<i32>,
      skip_action_placement: bool,
      created: &Created<'_>,
      mine: &mut Vec<Op>,
      touched: &mut HashSet<i32>,
   ) {
      for id in named {
         let aid = self
            .mirror
            .accessibility_id(id)
            .unwrap_or_default()
            .to_owned();
         for target in Target::ALL {
            if skip_action_placement && matches!(target, Target::Action | Target::ActionTop) {
               continue;
            }
            if !target.matches(&aid) {
               continue;
            }
            self.anchors.entry(target).or_default().insert(id);
            if target == Target::Tab
               && let Some((_, props)) = created.get(&id)
               && let Some(height) = get_prop(props, Prop::HEIGHT)
            {
               self.rust_heights.insert(id, height.clone());
            }
            if let Some(parent) = self.place(target, id, mine) {
               touched.insert(parent);
            }
         }
      }
      for (id, (kind, _)) in created {
         if **kind == ViewKind::Sheet {
            for target in [Target::ChannelAction, Target::ChannelActionTop] {
               self.anchors.entry(target).or_default().insert(*id);
               if let Some(parent) = self.place(target, *id, mine) {
                  touched.insert(parent);
               }
            }
         }
      }
   }

   /// Nodes `ops` give another accessibility id or take theirs from, as a
   /// list does when it reuses a row for another item.
   fn renamed(&self, ops: &[Op]) -> Vec<i32> {
      ops.iter()
         .filter_map(|op| {
            let Op::Update { id, props } = op else {
               return None;
            };
            let was = self.mirror.accessibility_id(*id);
            match get_prop(props, Prop::ACCESSIBILITY_ID)? {
               Value::Str(aid) => (was != Some(aid.as_str())).then_some(*id),
               Value::Null => was.is_some().then_some(*id),
               _ => None,
            }
         })
         .collect()
   }

   /// The nodes `created` or `renamed` that have an accessibility id.
   fn named(&self, created: &Created<'_>, renamed: Vec<i32>) -> Vec<i32> {
      let mut named = created
         .keys()
         .copied()
         .chain(renamed)
         .filter(|id| self.mirror.accessibility_id(*id).is_some())
         .collect::<Vec<_>>();
      named.sort_unstable();
      named.dedup();
      named
   }

   /// Forgets what went with `deleted` nodes and with `renamed` ones still on
   /// screen, which are anchored anew. Returns the plugin nodes to delete and
   /// those renamed nodes.
   fn forget(
      &mut self,
      deleted: &[i32],
      renamed: Vec<i32>,
      created: &Created<'_>,
      touched: &mut HashSet<i32>,
   ) -> (Vec<i32>, Vec<i32>) {
      let (mut orphans, parents) = self.drop_deleted(deleted);
      touched.extend(parents);
      self.drop_held(deleted);
      // A replacement modal may reuse the hidden one's id.
      self.confirmations
         .retain(|_, q| !deleted.contains(&q.modal) && !created.contains_key(&q.modal));
      let renamed = renamed
         .into_iter()
         .filter(|id| !created.contains_key(id) && self.mirror.exists(*id))
         .collect::<Vec<_>>();
      let (gone, parents) = self.drop_anchors(&renamed);
      orphans.extend(gone);
      touched.extend(parents);
      (orphans, renamed)
   }

   /// Moves member decorations to where their name went once `ops` moved
   /// it, as a styled name does when it loads, and opens the ones whose name
   /// only now shows, like a profile's under an avatar from a later batch.
   /// Returns the plugin nodes to delete.
   fn replace_names(
      &mut self,
      ops: &[Op],
      mine: &mut Vec<Op>,
      touched: &mut HashSet<i32>,
   ) -> Vec<i32> {
      let moved = ops
         .iter()
         .any(|op| matches!(op, Op::Children { .. } | Op::ChildEdits { .. }));
      if !moved
         || !self
            .contributions
            .iter()
            .any(|contribution| contribution.target == Target::Member)
      {
         return Vec::new();
      }
      let mut orphans = Vec::new();
      for target in [Target::Member, Target::ProfileName] {
         let anchors = self
            .anchors
            .get(&target)
            .map_or_else(Vec::new, |anchors| anchors.iter().copied().collect());
         for anchor in anchors {
            let Some(next) = self
               .mirror
               .accessibility_id(anchor)
               .and_then(|aid| target.place(&self.mirror, anchor, aid, &self.seen))
            else {
               continue;
            };
            let at = |slot: &Slot| slot.kind == SlotKind::Target(target) && slot.anchor == anchor;
            match self.slots.iter().find(|slot| at(slot)) {
               Some(slot) if slot.parent == next.parent => continue,
               Some(_) => {
                  let (gone, parents) = self.retire(at);
                  orphans.extend(gone);
                  touched.extend(parents);
               },
               None => {},
            }
            if let Some(parent) = self.place(target, anchor, mine) {
               touched.insert(parent);
            }
         }
      }
      orphans
   }

   fn rewrites(&self, ops: &[Op], slot_parents: &HashSet<i32>) -> bool {
      let rewrites_children = ops.iter().any(|op| {
         matches!(op, Op::Children { id, .. } | Op::ChildEdits { id, .. }
            if slot_parents.contains(id))
      });
      let unhides_hidden = !self.hidden_nodes.is_empty()
         && ops.iter().any(|op| {
            matches!(op, Op::Update { id, props }
               if self.hidden_nodes.contains(id) && get_prop(props, HIDDEN).is_some())
         });
      let tabbed = ops.iter().any(|op| {
         matches!(op, Op::Update { id, .. }
            if self.shown.contains_key(id) || self.static_tabs.contains(id))
      });
      let recolors = !self.tints.is_empty()
         && ops.iter().any(|op| {
            matches!(op, Op::Create { id, .. } | Op::Update { id, .. } if self.tint_of(*id).is_some())
         });
      let updates_list_on = !self.patched_lists.is_empty()
         && ops.iter().any(|op| {
            matches!(op, Op::Create { id, props, .. } | Op::Update { id, props }
               if self.patched_lists.contains_key(id) && get_prop(props, Prop::ON).is_some())
         });
      let switches_expressions = ops.iter().any(|op| {
         matches!(op, Op::Update { props, .. }
            if get_prop(props, prop!("accessibilitySelected")).is_some())
      }) && self
         .slots
         .iter()
         .any(|slot| slot.kind == SlotKind::Target(Target::GifPicker));
      let held = self.holds_anything()
         && ops.iter().any(
            |op| matches!(op, Op::Update { id, props } if self.held_over(*id, props).is_some()),
         );
      unhides_hidden
         || held
         || updates_list_on
         || rewrites_children
         || recolors
         || tabbed
         || switches_expressions
   }

   #[expect(
      clippy::too_many_lines,
      reason = "one arm per kind of op the rewriter changes, read top to bottom"
   )]
   fn splice(&self, op: Op, splice: &mut Splice, out: &mut Vec<Op>) {
      match op {
         Op::Create {
            id,
            kind,
            mut props,
         } if splice.patch_ops.contains_key(&id) => {
            if let Some((extra_props, add_on)) = splice.patch_ops.get(&id) {
               apply_prop_patch(&mut props, extra_props, add_on, None);
            }
            out.push(Op::Create { id, kind, props });
         },
         Op::Create {
            id,
            kind,
            mut props,
         } if self.patched_lists.contains_key(&id) && get_prop(&props, Prop::ON).is_some() => {
            let (extra_props, add_on) = self.list_patch_for(id);
            apply_prop_patch(
               &mut props,
               &extra_props,
               &add_on,
               Some(self.mirror.list_on(id)),
            );
            splice.list_updates.remove(&id);
            out.push(Op::Create { id, kind, props });
         },
         Op::Update { id, mut props }
            if self.patched_lists.contains_key(&id) && get_prop(&props, Prop::ON).is_some() =>
         {
            let (extra_props, add_on) = self.list_patch_for(id);
            apply_prop_patch(
               &mut props,
               &extra_props,
               &add_on,
               Some(self.mirror.list_on(id)),
            );
            splice.list_updates.remove(&id);
            out.push(Op::Update { id, props });
         },
         Op::Update { id, mut props }
            if self.shown.contains_key(&id) || self.static_tabs.contains(&id) =>
         {
            if let Some(page) = get_prop(&props, PAGE) {
               // Rust opened one of its tabs.
               if self.shown.contains_key(&id) {
                  splice.left.push(id);
               }
               let index = page
                  .field(Prop::INDEX.key())
                  .and_then(Value::as_i32)
                  .and_then(|index| usize::try_from(index).ok());
               splice.recolor.push((id, index));
            } else if self.shown.contains_key(&id)
               && get_prop(&props, Prop::HEIGHT).is_some()
               && let Some(height) = self
                  .shown
                  .get(&id)
                  .and_then(|shown| self.page_heights.get(&(id, *shown)))
            {
               // Rust sized the pager to its own page, under ours.
               set_prop(&mut props, Prop::HEIGHT, Some(Value::F64(*height)));
            }
            out.push(Op::Update { id, props });
         },
         Op::Update { id, mut props }
            if self.hidden_nodes.contains(&id) && get_prop(&props, HIDDEN).is_some() =>
         {
            set_prop(&mut props, HIDDEN, Some(Value::Bool(true)));
            out.push(Op::Update { id, props });
         },
         Op::Children { id, .. } | Op::ChildEdits { id, .. }
            if splice.slot_parents.contains(&id) =>
         {
            out.push(Op::Children {
               id,
               ids: self.merged(id),
            });
            splice.touched.remove(&id);
         },
         Op::Update { id, mut props }
            if let Some(held) = self
               .holds_anything()
               .then(|| self.held_over(id, &props))
               .flatten() =>
         {
            overlay(&mut props, &held);
            out.push(Op::Update { id, props });
         },
         Op::Create { id, kind, props } if let Some(color) = self.tint_of(id) => {
            out.push(Op::Create {
               id,
               kind,
               props: recolored(&props, color, true),
            });
         },
         Op::Update { id, props } if let Some(color) = self.tint_of(id) => {
            out.push(Op::Update {
               id,
               props: recolored(&props, color, false),
            });
         },
         op => out.push(op),
      }
   }
}

struct Splice {
   patch_ops:     HashMap<i32, (Props, Vec<String>)>,
   list_updates:  HashSet<i32>,
   extra_deletes: Vec<i32>,
   slot_parents:  HashSet<i32>,
   touched:       HashSet<i32>,
   left:          Vec<i32>,
   recolor:       Vec<(i32, Option<usize>)>,
}

/// Plugins already told about, so a screen that keeps updating toasts once.
static BLAMED: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Names the plugins whose nodes `ops` carries, by the `phoenix.<plugin>.<id>`
/// accessibility ids Sunbird gives them, when Discord would reject the batch.
/// The batch goes on as Discord sent it, so the screen keeps working without
/// them. ponytail: the patch state still counts their nodes as shown, so later
/// batches touching them may be rejected too; undo the splice if that bites.
fn blame(ops: &[Op], why: &str) {
   let mut plugins = ops
      .iter()
      .filter_map(|op| {
         let Op::Create { props, .. } = op else {
            return None;
         };
         let Some(Value::Str(id)) = get_prop(props, Prop::ACCESSIBILITY_ID) else {
            return None;
         };
         id.strip_prefix("phoenix.")?
            .split_once('.')
            .map(|(plugin, _)| plugin.to_owned())
      })
      .collect::<Vec<_>>();
   plugins.sort_unstable();
   plugins.dedup();
   let named = if plugins.is_empty() {
      "a Sunbird patch".to_owned()
   } else {
      plugins.join(", ")
   };
   log::error!("patches: {named} broke a screen update ({why}), showing it without them");
   let mut blamed = BLAMED.lock().unwrap_or_else(PoisonError::into_inner);
   if !blamed.contains(&named) {
      blamed.push(named.clone());
      drop(blamed);
      phoenix_runtime::toast(&format!(
         "{named} broke this screen, so Sunbird left it out"
      ));
   }
}
