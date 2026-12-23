//! Slots: plugin nodes kept under Phoenix's parents, drawn and redrawn.

use std::collections::HashSet;

use phoenix_ui_mobile::{
   Op,
   Prop,
   ViewKind,
   get_prop,
   prop,
};
use phoenix_wire::Value;

use crate::patches::{
   Before,
   ContributionId,
   Draft,
   Handler,
   Outcome,
   Patches,
   Place,
   RESULTS_CAP,
   Slot,
   SlotKind,
   aids::{
      self,
      MessagePart,
      message_part,
   },
   targets::Target,
   worker::{
      Job,
      queue,
   },
};

/// How often a decoration is asked again while its plugin is busy. Each ask
/// waits up to 20 ms for the plugin, so this outlasts the 250 ms plugins were
/// seen busy with READY on a phone, while the worker's other jobs go between.
const BUSY_TRIES: u8 = 16;

impl Patches {
   /// Forgets the slots and anchors under or at `deleted` nodes. Returns the
   /// plugin nodes that go with them and the parents still on screen that
   /// held them.
   pub fn drop_deleted(&mut self, deleted: &[i32]) -> (Vec<i32>, HashSet<i32>) {
      let gone = deleted.iter().copied().collect::<HashSet<_>>();
      let (mut orphans, parents) =
         self.retire(|slot| gone.contains(&slot.parent) || gone.contains(&slot.anchor));
      for id in deleted {
         self.grown.remove(id);
         for anchors in self.anchors.values_mut() {
            anchors.remove(id);
         }
         self.shown.remove(id);
         self.static_tabs.remove(id);
         self.rust_heights.remove(id);
         self.page_heights.retain(|(pager, _), _| pager != id);
         self.tab_parts.remove(id);
         self.patched_lists.remove(id);
         self.hidden_nodes.remove(id);
         if self.suggestions.scroll == Some(*id) {
            orphans.extend(self.drop_suggestions());
         }
      }
      (orphans, parents)
   }

   /// Forgets the target slots at `anchors`, rows Phoenix gave another
   /// accessibility id, and their anchors, like [`Self::drop_deleted`].
   pub fn drop_anchors(&mut self, anchors: &[i32]) -> (Vec<i32>, HashSet<i32>) {
      let dropped = self
         .retire(|slot| matches!(slot.kind, SlotKind::Target(_)) && anchors.contains(&slot.anchor));
      for id in anchors {
         for set in self.anchors.values_mut() {
            set.remove(id);
         }
      }
      dropped
   }

   /// Forgets the slots `gone` picks, returning their plugin nodes and the
   /// parents still on screen that held them.
   pub fn retire(&mut self, gone: impl Fn(&Slot) -> bool) -> (Vec<i32>, HashSet<i32>) {
      let (gone, kept) = std::mem::take(&mut self.slots)
         .into_iter()
         .partition::<Vec<_>, _>(|slot| gone(slot));
      self.slots = kept;
      let mut orphans = Vec::new();
      let mut parents = HashSet::new();
      for slot in gone {
         match slot.kind {
            SlotKind::Menu(menu) => {
               if let Some(answer) = self.menus.remove(&menu) {
                  answer.send(-1);
               }
            },
            SlotKind::Page(page) => {
               self.trees.remove(&page);
               queue(Job::ClosePage(page));
            },
            SlotKind::Mounted(mount) => {
               self.mounted.remove(&mount);
            },
            SlotKind::Target(_) | SlotKind::Suggestions | SlotKind::Banner(_) => {},
         }
         self.grown.remove(&slot.parent);
         if self.mirror.exists(slot.parent) {
            parents.insert(slot.parent);
         }
         self.forget_slot(&slot);
         orphans.extend(slot.all);
      }
      (orphans, parents)
   }

   /// Opens `target`'s slot for the anchor `id` and draws into it. Returns
   /// the parent when it opened a new slot.
   pub fn place(&mut self, target: Target, id: i32, out: &mut Vec<Op>) -> Option<i32> {
      if !self
         .contributions
         .iter()
         .any(|contribution| contribution.target == target.drawn_by())
      {
         return None;
      }
      let aid = self
         .mirror
         .accessibility_id(id)
         .unwrap_or_default()
         .to_owned();
      if !target.matches(&aid) {
         return None;
      }
      let placement = target.place(&self.mirror, id, &aid, &self.seen)?;
      let before = match target {
         Target::ActionTop => Before::Start,
         _ => placement.before.map_or(Before::End, Before::Node),
      };
      if let Some(slot) = self
         .slots
         .iter_mut()
         .find(|slot| slot.parent == placement.parent && slot.kind == SlotKind::Target(target))
      {
         slot.before = before;
         return None;
      }
      if target == Target::Member
         && let Some(name) = Target::stretched_name(&self.mirror, id, &aid)
      {
         // The name stops growing and the slot grows in its place, so the
         // decorations follow the name and the time stays at the end.
         self.grown.insert(placement.parent);
         self.late.push(Op::Update {
            id:    name,
            props: vec![
               (prop!("flex"), Value::F64(0.0)),
               (prop!("shrink"), Value::Bool(true)),
            ],
         });
      }
      if target.reopens() {
         self.ask_again(target, &placement.place);
      }
      if target == Target::ActionTop
         && let Some(first) = placement.before
      {
         // Discord's first row is rounded like the group, which clips it.
         self.late.push(Op::Update {
            id:    first,
            props: vec![
               (Prop::RADIUS, Value::F64(0.0)),
               (Prop::RADIUS_TOP_LEFT, Value::F64(0.0)),
               (Prop::RADIUS_TOP_RIGHT, Value::F64(0.0)),
            ],
         });
      }
      if target.menu() {
         let rows = self
            .contributions
            .iter()
            .filter(|contribution| contribution.target == target)
            .map(|contribution| contribution.id)
            .collect::<Vec<_>>();
         self.results.retain(|(row, _), _| !rows.contains(row));
      }
      if target == Target::Content && matches!(placement.place, Place::MessageNear { .. }) {
         // Another message may have been that far from the anchor.
         self
            .results
            .retain(|(_, place), _| *place != placement.place);
         // An answer still on its way is about that one too, so it is asked for
         // again once it comes.
         let asked = self
            .pending
            .iter()
            .filter(|(_, place)| *place == placement.place)
            .cloned()
            .collect::<Vec<_>>();
         self.stale.extend(asked);
      }
      // In a menu of one group both slots go before it, the earlier one first.
      let index = if target == Target::ChannelActionTop {
         0
      } else {
         self.slots.len()
      };
      self.slots.insert(index, Slot {
         kind: SlotKind::Target(target),
         anchor: id,
         parent: placement.parent,
         before,
         place: placement.place,
         roots: Vec::new(),
         all: Vec::new(),
      });
      self.fill(index, out);
      Some(placement.parent)
   }

   /// Keeps the lines of messages without text where they belong after the
   /// batch `ops`: off a row that has text by now, on one that lost it, and
   /// about the message the row is for. Returns the plugin nodes to delete.
   pub fn settle_textless(
      &mut self,
      ops: &[Op],
      out: &mut Vec<Op>,
      touched: &mut HashSet<i32>,
   ) -> Vec<i32> {
      // An update moves no node, but a list that reuses a row for another
      // message changes the ids in it.
      let changes = |op: &Op| {
         match op {
            Op::Update { props, .. } => get_prop(props, Prop::ACCESSIBILITY_ID).is_some(),
            _ => true,
         }
      };
      let new_ids = ops.iter().any(|op| {
         match op {
            Op::Create { props, .. } | Op::Update { props, .. } => {
               get_prop(props, Prop::ACCESSIBILITY_ID).is_some()
            },
            Op::Delete { .. } => true,
            _ => false,
         }
      });
      if !ops.iter().any(changes)
         || !self
            .contributions
            .iter()
            .any(|contribution| contribution.target == Target::Content)
      {
         return Vec::new();
      }
      let rows = self
         .anchors
         .get(&Target::Content)
         .into_iter()
         .flatten()
         .copied()
         .filter(|id| self.mirror.accessibility_id(*id) == Some(aids::MESSAGE_ROW))
         .collect::<Vec<_>>();
      let mut deletes = Vec::new();
      for row in rows {
         let placement = Target::Content.place(&self.mirror, row, aids::MESSAGE_ROW, &self.seen);
         let held = self
            .slots
            .iter()
            .position(|slot| slot.anchor == row && slot.kind == SlotKind::Target(Target::Content));
         if let Some(index) = held {
            let slot = &mut self.slots[index];
            if let Some(placement) = &placement
               && placement.parent == slot.parent
               && placement.place == slot.place
            {
               slot.before = placement.before.map_or(Before::End, Before::Node);
               // With other ids around it, the same distance may lead to
               // another message.
               if new_ids && matches!(placement.place, Place::MessageNear { .. }) {
                  self.ask_again(Target::Content, &placement.place);
               }
               continue;
            }
            let (orphans, parents) = self
               .retire(|slot| slot.anchor == row && slot.kind == SlotKind::Target(Target::Content));
            deletes.extend(orphans);
            touched.extend(parents);
         }
         if placement.is_some() {
            touched.extend(self.place(Target::Content, row, out));
         }
      }
      deletes
   }

   /// Asks the plugins again what `target` draws at `place`, or whether its
   /// conditional rows show there. What they said last stays drawn until they
   /// answer.
   fn ask_again(&mut self, target: Target, place: &Place) {
      let known = self
         .contributions
         .iter()
         .filter(|contribution| {
            contribution.target == target.drawn_by()
               && (target.evaluates() || contribution.conditional)
         })
         .map(|contribution| (contribution.id, place.clone()))
         .collect::<Vec<_>>();
      for key in known {
         if self.pending.insert(key.clone()) {
            queue(Job::Evaluate(key.0, key.1));
         } else {
            // The answer on its way is an earlier opening's, so this one is
            // asked when it comes.
            self.stale.insert(key);
         }
      }
   }

   /// Whether slot `index` hangs off a message's text rather than its
   /// timestamp, so its mark is in the gutter of a row without a header.
   fn in_gutter(&self, index: usize) -> bool {
      matches!(
         self
            .mirror
            .accessibility_id(self.slots[index].anchor)
            .and_then(message_part),
         Some((MessagePart::Content, _))
      )
   }

   /// Draws slot `index` anew into `out`. The caller deletes what it held.
   fn fill(&mut self, index: usize, out: &mut Vec<Op>) {
      let SlotKind::Target(target) = self.slots[index].kind else {
         return;
      };
      let place = self.slots[index].place.clone();
      let contributions = self
         .contributions
         .iter()
         .filter(|contribution| contribution.target == target.drawn_by())
         .collect::<Vec<_>>();
      for contribution in &contributions {
         let key = (contribution.id, place.clone());
         if (target.evaluates() || contribution.conditional)
            && !self.results.contains_key(&key)
            && self.pending.insert(key)
         {
            queue(Job::Evaluate(contribution.id, place.clone()));
         }
      }
      let ids = contributions
         .iter()
         .map(|contribution| contribution.id)
         .collect::<Vec<_>>();
      let drafts = self
         .templates
         .draw(target, &contributions, &place, &|contribution| {
            self.results.get(&(contribution.id, place.clone())).cloned()
         });
      let row = |grows: bool| {
         let mut props = vec![
            (prop!("direction"), Value::Str("row".to_owned())),
            (prop!("gap"), Value::F64(4.0)),
            (prop!("align"), Value::Str("center".to_owned())),
         ];
         if grows {
            props.extend([
               (prop!("flex"), Value::F64(1.0)),
               (prop!("minWidth"), Value::F64(0.0)),
               (Prop::PADDING, Value::Rect([4.0, 0.0, 0.0, 0.0])),
            ]);
         }
         props
      };
      // A profile's name may sit in a column, which stays as Phoenix laid it
      // out, so its decorations line up in a row of their own.
      let wrap = if self.grown.contains(&self.slots[index].parent) {
         Some(row(true))
      } else if target == Target::Mark && !drafts.is_empty() && self.in_gutter(index) {
         Some(gutter_row())
      } else {
         (target == Target::ProfileName && !drafts.is_empty()).then(|| row(false))
      };
      let drafts = match wrap {
         Some(props) => {
            vec![Draft {
               kind: ViewKind::View,
               props,
               kids: drafts,
               press: None,
               src: None,
            }]
         },
         None => drafts,
      };
      let mut roots = Vec::new();
      let mut all = Vec::new();
      for mut draft in drafts {
         if target == Target::TabPage {
            self.restore_typed(&mut draft, &place);
         }
         let root = self.emit(draft, None, out, &mut all);
         if target == Target::Tab
            && let [.., text, _, bar, _] = all[..]
         {
            // Kids come first: text, inner, bar, then the tab.
            self.tab_parts.insert(root, (text, bar));
         }
         roots.push(root);
      }
      self.slots[index].roots = roots;
      self.slots[index].all = all;
      if target == Target::Tab {
         out.extend(self.tab_looks(self.slots[index].anchor));
      }
      // The content's tint, once no answer for it is outstanding.
      if target == Target::Content
         && !ids
            .iter()
            .any(|id| self.pending.contains(&(*id, place.clone())))
      {
         let tint = ids.iter().find_map(|id| {
            match self.results.get(&(*id, place.clone())) {
               Some(Outcome::Text(Some(rendered))) => rendered.tint,
               _ => None,
            }
         });
         if let Place::Message(message) = place {
            self.set_tint(&message, tint, out);
         }
      }
   }

   pub fn emit(
      &mut self,
      draft: Draft,
      inherited: Option<&Handler>,
      out: &mut Vec<Op>,
      all: &mut Vec<i32>,
   ) -> i32 {
      self.emit_seen(draft, inherited, out, all, &mut Vec::new())
   }

   /// [`Self::emit`], noting the id each template node (by `src`) got.
   pub fn emit_seen(
      &mut self,
      draft: Draft,
      inherited: Option<&Handler>,
      out: &mut Vec<Op>,
      all: &mut Vec<i32>,
      seen: &mut Vec<(u32, i32)>,
   ) -> i32 {
      let handler = draft.press.or_else(|| inherited.cloned());
      let ids = draft
         .kids
         .into_iter()
         .map(|kid| self.emit_seen(kid, handler.as_ref(), out, all, seen))
         .collect::<Vec<_>>();
      let id = self.next_id;
      self.next_id += 1;
      if let Some(src) = draft.src {
         seen.push((src, id));
      }
      if let Some(handler) = handler {
         self.handlers.insert(id, handler);
      }
      out.push(Op::Create {
         id,
         kind: draft.kind,
         props: draft.props,
      });
      if !ids.is_empty() {
         out.push(Op::Children { id, ids });
      }
      all.push(id);
      id
   }

   /// `parent`'s children as Rust has them, with the slots spliced in.
   pub fn merged(&self, parent: i32) -> Vec<i32> {
      let mut list = self.mirror.kids(parent).to_vec();
      for slot in self.slots.iter().filter(|slot| slot.parent == parent) {
         let at = match slot.before {
            Before::Start => 0,
            Before::Node(node) => list.iter().position(|id| *id == node).unwrap_or(list.len()),
            Before::End => list.len(),
         };
         list.splice(at..at, slot.roots.iter().copied());
      }
      list
   }

   pub fn forget_slot(&mut self, slot: &Slot) {
      self.forget_ids(&slot.all);
   }

   pub fn forget_ids(&mut self, ids: &[i32]) {
      for id in ids {
         self.handlers.remove(id);
         self.tab_parts.remove(id);
      }
   }

   pub fn redraw(&mut self, target: Target) -> Vec<Op> {
      Target::ALL
         .into_iter()
         .filter(|drawn| drawn.drawn_by() == target)
         .flat_map(|drawn| self.refresh(drawn))
         .collect()
   }

   /// Draws every slot of `target` anew, and opens slots at anchors that had
   /// none.
   pub fn refresh(&mut self, target: Target) -> Vec<Op> {
      let mut out = Vec::new();
      let mut deletes = Vec::new();
      let mut touched = HashSet::new();
      for index in 0..self.slots.len() {
         if self.slots[index].kind != SlotKind::Target(target) {
            continue;
         }
         let old = std::mem::take(&mut self.slots[index].all);
         self.forget_ids(&old);
         deletes.extend(old);
         self.fill(index, &mut out);
         touched.insert(self.slots[index].parent);
      }
      let anchors = self
         .anchors
         .get(&target)
         .map_or_else(Vec::new, |anchors| anchors.iter().copied().collect());
      for anchor in anchors {
         if let Some(parent) = self.place(target, anchor, &mut out) {
            touched.insert(parent);
         }
      }
      let mut ops = self.finish(out, touched, deletes);
      ops.append(&mut self.late);
      ops
   }

   /// Records a plugin's answer and redraws the slots it was for.
   pub fn evaluated(
      &mut self,
      contribution: ContributionId,
      place: Place,
      outcome: Outcome,
   ) -> Vec<Op> {
      let key = (contribution, place);
      let outcome = match outcome {
         Outcome::Busy => {
            let tries = self.busy.entry(key.clone()).or_default();
            *tries += 1;
            if *tries < BUSY_TRIES {
               queue(Job::Evaluate(key.0, key.1));
               return Vec::new();
            }
            // What it said last stands, and the next opening asks again. At a
            // distance, that may have been about another message.
            self
               .results
               .get(&key)
               .filter(|_| !matches!(key.1, Place::MessageNear { .. }))
               .cloned()
               .unwrap_or(Outcome::Text(None))
         },
         outcome => outcome,
      };
      self.busy.remove(&key);
      self.pending.remove(&key);
      let again = self.stale.remove(&key);
      let Some(target) = self
         .contributions
         .iter()
         .find(|known| known.id == contribution)
         .map(|known| known.target)
      else {
         // Its plugin left while the answer was on its way, so nothing is asked again.
         return Vec::new();
      };
      if again && self.pending.insert(key.clone()) {
         queue(Job::Evaluate(key.0, key.1.clone()));
      }
      // This may be about the message that was that far before, so what is
      // drawn waits for the next answer.
      if again && matches!(key.1, Place::MessageNear { .. }) {
         return Vec::new();
      }
      if self.results.len() >= RESULTS_CAP {
         self.results.clear();
      }
      let shows =
         |outcome: &Outcome| !matches!(outcome, Outcome::Text(None) | Outcome::Shown(false));
      let visible = shows(&outcome);
      // A row that shows as it did stays as it is drawn.
      let same = matches!(
         (self.results.get(&key), &outcome),
         (Some(Outcome::Shown(was)), Outcome::Shown(now)) if was == now
      );
      let place = key.1.clone();
      let was = self.results.insert(key, outcome);
      // The content's tint waits for the last answer about the message, so
      // that answer draws it even when its own row stays hidden: the tint an
      // answer gives, or the end of one no answer gives any more.
      let tinted = matches!(&place, Place::Message(message) if self.tints.contains_key(message));
      let tints = target == Target::Content
         && !self.contributions.iter().any(|known| {
            known.target == target && self.pending.contains(&(known.id, place.clone()))
         })
         && (tinted
            || self.contributions.iter().any(|known| {
               known.target == target
                  && matches!(
                     self.results.get(&(known.id, place.clone())),
                     Some(Outcome::Text(Some(rendered))) if rendered.tint.is_some()
                  )
            }));
      if !tints && (same || (!visible && !was.as_ref().is_some_and(shows))) {
         return Vec::new();
      }
      let mut out = Vec::new();
      let mut deletes = Vec::new();
      let mut touched = HashSet::new();
      for index in 0..self.slots.len() {
         let slot = &self.slots[index];
         if !matches!(slot.kind, SlotKind::Target(drawn) if drawn.drawn_by() == target)
            || slot.place != place
         {
            continue;
         }
         let old = std::mem::take(&mut self.slots[index].all);
         self.forget_ids(&old);
         deletes.extend(old);
         self.fill(index, &mut out);
         touched.insert(self.slots[index].parent);
      }
      self.finish(out, touched, deletes)
   }

   fn finish(&self, mut out: Vec<Op>, touched: HashSet<i32>, deletes: Vec<i32>) -> Vec<Op> {
      for parent in touched {
         // A gutter, and the column of a message with nothing left to show,
         // have no children of their own for the mirror to hold.
         let empty = || {
            self.mirror.exists(parent)
               && self.slots.iter().any(|slot| {
                  slot.parent == parent
                     && matches!(slot.kind, SlotKind::Target(Target::Mark | Target::Content))
               })
         };
         if self.mirror.has_kids(parent) || empty() {
            out.push(Op::Children {
               id:  parent,
               ids: self.merged(parent),
            });
         }
      }
      if !deletes.is_empty() {
         out.push(Op::Delete { ids: deletes });
      }
      out
   }
}

/// The row a mark sits in within the gutter of a message without a header: at
/// its end, where the text starts, level with the first line.
fn gutter_row() -> Vec<(Prop, Value)> {
   vec![
      (prop!("direction"), Value::Str("row".to_owned())),
      (prop!("justify"), Value::Str("end".to_owned())),
      (prop!("width"), Value::Str("fill".to_owned())),
      (Prop::PADDING, Value::Rect([0.0, 2.5, 8.0, 0.0])),
   ]
}

#[cfg(test)]
mod tests {
   use super::*;
   use crate::patches::{
      Contribution,
      Rendered,
      worker::queued,
   };

   #[test]
   fn draws_a_mark_into_a_gutter_with_no_children() {
      const MESSAGE: &str = "100000000000000002";
      const BLUE: i64 = 0xFF58_65F2;
      let mut patches = Patches {
         next_id: 1000,
         ..Patches::default()
      };
      let create = |id, aid: Option<&str>| {
         Op::Create {
            id,
            kind: ViewKind::View,
            props: aid.map_or_else(Vec::new, |aid| {
               vec![(Prop::ACCESSIBILITY_ID, Value::Str(aid.to_owned()))]
            }),
         }
      };
      let kids = |id, ids: &[i32]| {
         Op::Children {
            id,
            ids: ids.to_vec(),
         }
      };
      // row > [gutter, column > [content]]
      patches.mirror.apply(
         &[
            Op::Root { id: 1 },
            create(1, None),
            create(20, None),
            create(21, None),
            create(22, None),
            create(23, Some(&format!("message.content:{MESSAGE}"))),
            kids(20, &[21, 22]),
            kids(22, &[23]),
            kids(1, &[20]),
         ],
         true,
      );
      let id = ContributionId::next();
      patches.contributions.push(Contribution {
         id,
         plugin: "translate".to_owned(),
         target: Target::Mark,
         label: String::new(),
         icon: None,
         tint: None,
         danger: false,
         priority: 0,
         conditional: false,
      });
      patches.results.insert(
         (id, Place::Message(MESSAGE.to_owned())),
         Outcome::Text(Some(Rendered {
            text:      String::new(),
            color:     None,
            tint:      None,
            icons:     vec!["res://icon".to_owned()],
            icon_tint: Some(BLUE),
         })),
      );

      let mut out = Vec::new();
      assert_eq!(patches.place(Target::Mark, 23, &mut out), Some(21));
      let roots = patches.slots[0].roots.clone();
      assert_eq!(roots.len(), 1);
      assert!(out.iter().any(|op| {
         matches!(op, Op::Create { kind: ViewKind::Image, props, .. }
            if matches!(get_prop(props, Prop::TINT), Some(Value::I64(BLUE))))
      }));

      // The mirror holds no children for the gutter, which takes the mark all
      // the same once the plugin answers.
      let ops = patches.finish(Vec::new(), HashSet::from([21]), Vec::new());
      assert!(matches!(&ops[..], [Op::Children { id: 21, ids }] if *ids == roots));
   }

   #[test]
   fn draws_the_line_of_a_message_without_text() {
      const FIRST: &str = "100000000000000001";
      let first = Place::Message(FIRST.to_owned());
      let second = Place::MessageNear {
         anchor: FIRST.to_owned(),
         offset: 1,
      };
      let mut patches = Patches {
         next_id: 1000,
         ..Patches::default()
      };
      let create = |id, aid: &str| {
         Op::Create {
            id,
            kind: ViewKind::View,
            props: if aid.is_empty() {
               Vec::new()
            } else {
               vec![(Prop::ACCESSIBILITY_ID, Value::Str(aid.to_owned()))]
            },
         }
      };
      let kids = |id, ids: &[i32]| {
         Op::Children {
            id,
            ids: ids.to_vec(),
         }
      };
      patches.mirror.apply(
         &[
            Op::Root { id: 1 },
            create(1, ""),
            Op::Create {
               id:    2,
               kind:  ViewKind::List,
               props: vec![(prop!("first"), Value::I32(0))],
            },
            // row > [line > [avatar, column > [header > [timestamp], media]]]
            create(10, aids::MESSAGE_ROW),
            create(11, ""),
            create(12, &format!("message.avatar:{FIRST}")),
            create(13, ""),
            create(14, ""),
            create(15, &format!("message.timestamp:{FIRST}")),
            create(16, ""),
            // A message under the same header, with nothing left in it:
            // row > [line > [gutter, column]]
            create(20, aids::MESSAGE_ROW),
            create(21, ""),
            create(22, ""),
            create(23, ""),
            kids(14, &[15]),
            kids(13, &[14, 16]),
            kids(11, &[12, 13]),
            kids(10, &[11]),
            kids(21, &[22, 23]),
            kids(20, &[21]),
            kids(2, &[10, 20]),
            kids(1, &[2]),
         ],
         true,
      );
      let id = ContributionId::next();
      patches.contributions.push(Contribution {
         id,
         plugin: "hide-media".to_owned(),
         target: Target::Content,
         label: String::new(),
         icon: None,
         tint: None,
         danger: false,
         priority: 0,
         conditional: false,
      });
      patches
         .anchors
         .insert(Target::Content, HashSet::from([10, 20]));

      let batch = [kids(1, &[2])];
      let mut touched = HashSet::new();
      assert!(
         patches
            .settle_textless(&batch, &mut Vec::new(), &mut touched)
            .is_empty()
      );
      assert_eq!(touched, HashSet::from([13, 23]));
      for (place, column) in [(&first, 13), (&second, 23)] {
         let ops = patches.evaluated(
            id,
            place.clone(),
            Outcome::Text(Some(Rendered {
               text:      "Media hidden".to_owned(),
               color:     None,
               tint:      None,
               icons:     Vec::new(),
               icon_tint: None,
            })),
         );
         assert!(
            ops.iter()
               .any(|op| matches!(op, Op::Children { id, .. } if *id == column)),
            "drawn in {column}"
         );
      }
      // Under the header, ahead of media still shown.
      assert!(matches!(patches.merged(13)[..], [14, line, 16] if line >= 1000));
      assert_eq!(patches.merged(23).len(), 1);

      // An unrelated batch leaves both lines alone.
      touched.clear();
      assert!(
         patches
            .settle_textless(&batch, &mut Vec::new(), &mut touched)
            .is_empty()
      );
      assert!(touched.is_empty());

      // The row is reused for another message, which only its ids tell.
      const OTHER: &str = "100000000000000009";
      let reused = [Op::Update {
         id:    15,
         props: vec![(
            Prop::ACCESSIBILITY_ID,
            Value::Str(format!("message.timestamp:{OTHER}")),
         )],
      }];
      patches.mirror.apply(&reused, true);
      asked(id, &second);
      patches.settle_textless(&reused, &mut Vec::new(), &mut touched);
      let place = |patches: &Patches| {
         let slot = patches.slots.iter().find(|slot| slot.anchor == 10);
         slot.map(|slot| slot.place.clone())
      };
      assert_eq!(place(&patches), Some(Place::Message(OTHER.to_owned())));

      // The grouped row's place reads the same, but it is asked about anew,
      // with its line drawn meanwhile.
      assert_eq!(asked(id, &second), 1);
      assert_eq!(patches.merged(23).len(), 1);
      assert!(patches.results.contains_key(&(id, second.clone())));

      // An answer on its way may be about the message before, so it draws
      // nothing and the row is asked about once more when it comes.
      patches.settle_textless(&reused, &mut Vec::new(), &mut touched);
      assert_eq!(asked(id, &second), 0);
      patches.evaluated(id, second.clone(), Outcome::Text(None));
      assert_eq!(asked(id, &second), 1);
      assert_eq!(patches.merged(23).len(), 1);

      // A plugin that stays busy leaves no line that may be another's.
      for _ in 0..BUSY_TRIES {
         patches.evaluated(id, second.clone(), Outcome::Busy);
      }
      assert!(patches.merged(23).is_empty());

      // A new row at that distance draws nothing kept about the one before.
      asked(id, &second);
      patches.retire(|slot| slot.anchor == 20);
      let kept = Outcome::Text(Some(Rendered {
         text:      "Media hidden".to_owned(),
         color:     None,
         tint:      None,
         icons:     Vec::new(),
         icon_tint: None,
      }));
      patches.results.insert((id, second.clone()), kept);
      patches.place(Target::Content, 20, &mut Vec::new());
      assert!(patches.merged(23).is_empty());
      assert_eq!(asked(id, &second), 1);

      // Once the message has text, the line hangs on that instead.
      patches.mirror.apply(
         &[
            create(17, &format!("message.content:{FIRST}")),
            kids(13, &[14, 17, 16]),
         ],
         true,
      );
      let gone = patches.settle_textless(&batch, &mut Vec::new(), &mut touched);
      assert!(gone.is_empty(), "the other message had no line yet");
      assert_eq!(place(&patches), None);
      assert_eq!(patches.merged(13), [14, 17, 16]);
   }

   /// How often `id` was asked about `place` since the last look.
   fn asked(id: ContributionId, place: &Place) -> usize {
      queued()
         .iter()
         .filter(|job| matches!(job, Job::Evaluate(asked, at) if *asked == id && at == place))
         .count()
   }

   #[test]
   fn an_opening_asks_again_once_an_earlier_answer_comes() {
      let id = ContributionId::next();
      let mut patches = Patches::default();
      patches.contributions.push(Contribution {
         id,
         plugin: "plugin".to_owned(),
         target: Target::Action,
         label: "Row".to_owned(),
         icon: None,
         tint: None,
         danger: false,
         priority: 0,
         conditional: true,
      });
      let place = Place::Message("1".to_owned());
      let key = (id, place.clone());
      patches.results.insert(key.clone(), Outcome::Shown(true));

      // The sheet opens, closes and opens again before the plugin answers.
      patches.ask_again(Target::Action, &place);
      assert_eq!(asked(id, &place), 1, "the first opening is asked");
      patches.ask_again(Target::Action, &place);
      assert_eq!(asked(id, &place), 0, "an answer is on its way");
      patches.evaluated(id, place.clone(), Outcome::Shown(false));
      assert!(patches.pending.contains(&key), "the second opening is asked");
      assert_eq!(asked(id, &place), 1, "the second opening is asked");

      patches.evaluated(id, place.clone(), Outcome::Shown(true));
      assert_eq!(asked(id, &place), 0);
      assert!(!patches.pending.contains(&key));
      assert!(matches!(patches.results.get(&key), Some(Outcome::Shown(true))));
   }

   #[test]
   fn an_opening_before_the_first_answer_asks_again() {
      let id = ContributionId::next();
      let mut patches = Patches::default();
      patches.contributions.push(Contribution {
         id,
         plugin: "plugin".to_owned(),
         target: Target::Action,
         label: "Row".to_owned(),
         icon: None,
         tint: None,
         danger: false,
         priority: 0,
         conditional: true,
      });
      let place = Place::Message("1".to_owned());
      let key = (id, place.clone());

      // The sheet opens again before the plugin said anything about the row.
      patches.ask_again(Target::Action, &place);
      assert!(patches.pending.contains(&key), "the first opening is asked");
      assert_eq!(asked(id, &place), 1, "the first opening is asked");
      patches.ask_again(Target::Action, &place);
      assert_eq!(asked(id, &place), 0, "an answer is on its way");
      patches.evaluated(id, place.clone(), Outcome::Shown(false));
      assert!(patches.pending.contains(&key), "the second opening is asked");
      assert_eq!(asked(id, &place), 1, "the second opening is asked");

      patches.evaluated(id, place.clone(), Outcome::Shown(true));
      assert_eq!(asked(id, &place), 0);
      assert!(!patches.pending.contains(&key));
   }

   #[test]
   fn a_channel_menu_opened_again_before_an_answer_asks_again() {
      for target in [Target::ChannelAction, Target::ChannelActionTop] {
         let id = ContributionId::next();
         let place = Place::Channel("5".to_owned());
         let mut patches = Patches::default();
         patches.contributions.push(Contribution {
            id,
            plugin: "plugin".to_owned(),
            target,
            label: "Row".to_owned(),
            icon: None,
            tint: None,
            danger: false,
            priority: 0,
            conditional: true,
         });
         patches.seen.menu_on = Some(place.clone());
         // sheet > scroll > view > column > [header, groups > [group > [row]]]
         for sheet in [10, 20] {
            let mut ops = (0..8)
               .map(|node| {
                  Op::Create {
                     id:    sheet + node,
                     kind:  ViewKind::View,
                     props: Vec::new(),
                  }
               })
               .collect::<Vec<_>>();
            for (node, kids) in [(0, 1..2), (1, 2..3), (2, 3..4), (3, 4..6), (5, 6..7), (6, 7..8)] {
               ops.push(Op::Children {
                  id:  sheet + node,
                  ids: kids.map(|kid| sheet + kid).collect(),
               });
            }
            patches.mirror.apply(&ops, true);
         }

         assert!(patches.place(target, 10, &mut Vec::new()).is_some());
         assert_eq!(asked(id, &place), 1, "the first opening is asked");
         assert!(patches.place(target, 20, &mut Vec::new()).is_some());
         assert_eq!(asked(id, &place), 0, "an answer is on its way");
         patches.evaluated(id, place.clone(), Outcome::Shown(false));
         assert_eq!(asked(id, &place), 1, "the second opening is asked");
      }
   }

   #[test]
   fn an_answer_for_a_row_that_left_asks_nothing() {
      let id = ContributionId::next();
      let mut patches = Patches::default();
      patches.contributions.push(Contribution {
         id,
         plugin: "plugin".to_owned(),
         target: Target::Action,
         label: "Row".to_owned(),
         icon: None,
         tint: None,
         danger: false,
         priority: 0,
         conditional: true,
      });
      let place = Place::Message("1".to_owned());
      let key = (id, place.clone());

      // The sheet opens twice, then the plugin unloads before it answers.
      patches.ask_again(Target::Action, &place);
      patches.ask_again(Target::Action, &place);
      assert_eq!(asked(id, &place), 1, "only the first opening is asked");
      assert!(patches.stale.contains(&key));
      patches.contributions.clear();

      patches.evaluated(id, place.clone(), Outcome::Shown(true));
      assert_eq!(asked(id, &place), 0, "no one is left to ask");
      assert!(!patches.pending.contains(&key));
      assert!(!patches.stale.contains(&key));
   }
}
