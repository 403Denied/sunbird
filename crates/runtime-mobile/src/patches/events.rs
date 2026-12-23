//! Java-to-Rust view events: presses on plugin nodes, page events and sends.

use std::sync::atomic::Ordering;

use phoenix_runtime::PageEvent;
use phoenix_ui_mobile::{
   Prop,
   inspect::WireJson,
   mirror::Mirror,
   prop,
};
use phoenix_wire::{
   DispatchEvent,
   Key,
   Value,
   decode_dispatch,
   encode_batch,
   encode_view_event,
};

use crate::{
   bridge,
   bridge::Action,
   patches::{
      ACTIVE,
      EventHookMeta,
      FIRST_ID,
      Handler,
      Patches,
      Place,
      RESULTS_CAP,
      aids::{
         self,
         message_id,
      },
      commands,
      double_tap,
      mentions,
      number,
      patches,
      worker::{
         Job,
         queue,
      },
   },
};

/// Registers a raw view event hook (`phoenix.ui.onEvent`).
pub fn add_event_hook(id: u64, plugin: String, event: Key, intercept: bool) {
   ACTIVE.store(true, Ordering::Release);
   patches().event_hooks.push(EventHookMeta {
      id,
      plugin,
      event,
      intercept,
   });
}

pub fn remove_event_hook(id: u64) {
   patches().event_hooks.retain(|hook| hook.id != id);
}

/// Injects a raw view event (`phoenix.ui.dispatch`) straight to Phoenix's Rust
/// guest.
pub fn dispatch_event(node: i32, event: Key, payload: &Value) -> bool {
   // Settings controls commit user preferences. Only the host may drive them.
   if (crate::settings::FIRST_ID..FIRST_ID).contains(&node) {
      return false;
   }
   let frame = encode_view_event(node, event, payload);
   patches().resent.push(frame.clone());
   if !bridge::inject(&frame) {
      patches().resent.retain(|sent| *sent != frame);
      return false;
   }
   true
}

const DISMISS: Key = Prop::named("dismiss").key();
const ROW_LONG_PRESS: Key = Prop::named("rowLongPress").key();
const PAGE_EVENTS: [Key; 3] = [
   prop!("pageSelect").key(),
   prop!("pageSettle").key(),
   prop!("pageScroll").key(),
];
const LAYOUT: Key = Prop::named("layout").key();
const LONG_PRESS: Key = Prop::named("longPress").key();

impl Patches {
   /// Takes presses on plugin nodes, long presses, and sends out of a
   /// Java-to-Rust dispatch.
   pub fn filter(&mut self, frame: &[u8]) -> Action {
      let Ok(items) = decode_dispatch(frame) else {
         return Action::Pass;
      };
      let mut changed = false;
      let mut frames = Vec::new();
      for item in &items {
         let raw = frame[item.offset..item.offset + item.len].to_vec();
         if let Some(at) = self.resent.iter().position(|sent| *sent == raw) {
            self.resent.swap_remove(at);
            frames.push(raw);
            continue;
         }
         let DispatchEvent::View {
            node,
            event,
            payload,
         } = &item.event
         else {
            if phoenix_runtime::remote::enabled()
               && let DispatchEvent::Host { event, .. } = &item.event
            {
               phoenix_runtime::remote::record(&crate::debug::Trace::HostEvent { event: *event });
            }
            frames.push(raw);
            continue;
         };
         if *event == Prop::PRESS.key() {
            if let Some(question) = self.confirmations.remove(node) {
               question.confirm(self, &mut frames);
               changed = true;
               continue;
            }
            self.delete_pressed(*node);
            self.press_before_menu(*node);
         }
         changed |= self.take_view(*node, *event, payload, raw, &mut frames);
      }
      if !changed {
         return Action::Pass;
      }
      match frames.len() {
         0 => Action::Drop,
         1 => Action::Replace(frames.remove(0)),
         _ => Action::Replace(encode_batch(&frames)),
      }
   }

   fn take_view(
      &mut self,
      node: i32,
      event: Key,
      payload: &Value,
      raw: Vec<u8>,
      frames: &mut Vec<Vec<u8>>,
   ) -> bool {
      if phoenix_runtime::remote::enabled() {
         self.record_view(node, event, payload);
      }
      if event == mentions::LINK_PRESS
         && mentions::HOLDS.any()
         && let Some(press) = self.mention_press(node, payload)
      {
         // The lookup waits on Discord, which the worker must not.
         std::thread::spawn(move || mentions::open(&press, &raw));
         return true;
      }
      if event == Prop::NAVIGATE.key()
         && let Some(page) = self.top_page_on(node)
      {
         queue(Job::ClosePage(page));
         return true;
      }
      if PAGE_EVENTS.contains(&event) && self.beyond_rust(node, payload) {
         // About a plugin page, which Rust does not know.
         return true;
      }
      if event == Prop::PRESS.key()
         && let Some((pager, index)) = self.rust_tab(node)
         && self.shown.contains_key(&pager)
      {
         queue(Job::Leave { pager, index });
      }
      self.hold_before_menu(node, event, payload);
      if (double_tap::clicks(event) || self.event_hooks.iter().any(|hook| hook.event == event))
         && self.hook_view(node, event, payload, &raw)
      {
         return true;
      }
      if event == prop!("layout").key() {
         self.composer_laid_out(node, payload);
      }
      if event == Prop::CHANGE_TEXT.key() && self.mirror.is_composer(node) {
         let text = payload
            .field(Prop::TEXT.key())
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
         self.mirror.set_composer_text(node, text);
         self.composer_typed();
         if !self.commands.is_empty() {
            queue(Job::Suggest);
         }
      }
      if node >= FIRST_ID
         && let Some(handler) = self.handlers.get(&node).cloned()
      {
         if event == Prop::PRESS.key() {
            self.pressed(node, handler, frames);
         } else {
            self.page_event(node, &handler, event, payload);
         }
         return true;
      }
      if self.takes_emoji()
         && event == Prop::PRESS.key()
         && let Some(id) = self
            .mirror
            .accessibility_id(node)
            .and_then(|aid| aid.strip_prefix("expression.emoji:custom:"))
         && self.in_message_picker(node)
         && let Some((input, _)) = self.mirror.composer()
      {
         queue(Job::Emoji {
            input,
            id: id.to_owned(),
            frame: raw,
         });
         return true;
      }
      if self.takes_stickers()
         && event == Prop::PRESS.key()
         && let Some(id) = self
            .mirror
            .accessibility_id(node)
            .and_then(|aid| aid.strip_prefix("expression.sticker:"))
         && self.in_message_picker(node)
      {
         queue(Job::Sticker {
            id:    id.to_owned(),
            frame: raw,
         });
         return true;
      }
      if let Some(input) = self.sending(node, event)
         && let Some((_, text)) = self.mirror.composer()
      {
         queue(Job::Submit {
            input,
            text: text.to_owned(),
            frame: raw,
         });
         return true;
      }
      frames.push(raw);
      false
   }

   fn record_view(&self, node: i32, event: Key, payload: &Value) {
      phoenix_runtime::remote::record(&crate::debug::Trace::View {
         node,
         event: Prop::from(event),
         aid: self.mirror.accessibility_id(node),
         payload: WireJson(payload),
      });
   }

   /// Hands `event` to the worker for the hooks on it, and for the wasm
   /// plugins that take clicks on messages when it is a tap on a message's
   /// row. Returns whether it is kept from Discord until they answer.
   fn hook_view(&self, node: i32, event: Key, payload: &Value, raw: &[u8]) -> bool {
      let hooked = self.event_hooks.iter().any(|hook| hook.event == event);
      let message_id = payload
         .field(Prop::INDEX.key())
         .and_then(Value::as_i32)
         .and_then(|index| row_message(&self.mirror, node, index));
      let clicked = double_tap::clicks(event) && message_id.is_some();
      if !hooked && !clicked {
         return false;
      }
      let intercept = clicked
         || self
            .event_hooks
            .iter()
            .any(|hook| hook.event == event && hook.intercept);
      let aid = self.mirror.accessibility_id(node).map(str::to_owned);
      queue(Job::ViewEvent {
         node,
         event,
         payload: payload.clone(),
         aid,
         message_id,
         frame: intercept.then(|| raw.to_vec()),
      });
      intercept
   }

   fn pressed(&self, node: i32, handler: Handler, frames: &mut Vec<Vec<u8>>) {
      match handler {
         Handler::Press {
            contribution,
            place,
            dismiss,
         } => {
            queue(Job::Press(contribution, place));
            let slot = self.slots.iter().find(|slot| slot.all.contains(&node));
            if dismiss && let Some(sheet) = slot.and_then(|slot| self.mirror.sheet_of(slot.parent))
            {
               frames.push(encode_view_event(sheet, DISMISS, &Value::Obj(Vec::new())));
            }
         },
         Handler::Tab { contribution } => {
            if let Some(slot) = self.slots.iter().find(|slot| slot.all.contains(&node)) {
               queue(Job::Select {
                  pager: slot.anchor,
                  contribution,
               });
            }
         },
         Handler::Block {
            contribution,
            index,
         } => {
            if let Some(slot) = self.slots.iter().find(|slot| slot.all.contains(&node)) {
               queue(Job::Block {
                  contribution,
                  place: slot.place.clone(),
                  index,
                  text: None,
                  input: None,
               });
            }
         },
         Handler::Send {
            contribution,
            index,
         } => {
            if let Some(slot) = self.slots.iter().find(|slot| slot.all.contains(&node)) {
               queue(Job::Send {
                  contribution,
                  place: slot.place.clone(),
                  index,
               });
            }
         },
         Handler::Choice { menu, index } => queue(Job::CloseMenu { menu, index }),
         Handler::PageBack(page) => queue(Job::ClosePage(page)),
         Handler::PageButton { page, index } => queue(Job::PagePress { page, index }),
         Handler::Tree { page, key, toggle } => {
            let event = toggle.map_or(PageEvent::Pressed(key), |on| PageEvent::Toggled(key, on));
            queue(Job::TreeEvent { page, event });
         },
         Handler::TreePick { page, key, value } => {
            queue(Job::TreeEvent {
               page,
               event: PageEvent::Typed(key, value),
            });
         },
         Handler::TreeSelect {
            page,
            key,
            entries,
            selected,
         } => super::tree::open_select(page, key, entries, selected.as_deref()),
         Handler::BannerPress(id) => queue(Job::BannerPressed(id)),
         Handler::BannerDismiss(id) => queue(Job::DismissBanner(id)),
         Handler::Mounted {
            mount,
            press: Some(callback),
            ..
         } => queue(Job::MountCallback { mount, callback }),
         Handler::Mounted { press: None, .. }
         | Handler::Input { .. }
         | Handler::TreeInput { .. }
         | Handler::Page { .. }
         | Handler::Hold { .. } => {},
         Handler::Pick(name) => {
            if let Some((input, _)) = self.mirror.composer() {
               frames.push(commands::change_text(input, &format!("/{name} ")));
               queue(Job::Pick { input, name });
            }
         },
      }
   }

   /// Takes typing, sends and heights from a plugin page.
   fn page_event(&mut self, node: i32, handler: &Handler, event: Key, payload: &Value) {
      let slot = self.slots.iter().find(|slot| slot.all.contains(&node));
      match *handler {
         Handler::TreeInput { page, key } if event == Prop::CHANGE_TEXT.key() => {
            let text = payload
               .field(Prop::TEXT.key())
               .and_then(Value::as_str)
               .or_else(|| payload.as_str())
               .unwrap_or_default();
            queue(Job::TreeEvent {
               page,
               event: PageEvent::Typed(key, text.to_owned()),
            });
         },
         Handler::Input {
            contribution,
            index,
         } => {
            let Some(place) = slot.map(|slot| slot.place.clone()) else {
               return;
            };
            if event == Prop::CHANGE_TEXT.key() {
               let text = payload
                  .field(Prop::TEXT.key())
                  .and_then(Value::as_str)
                  .or_else(|| payload.as_str())
                  .unwrap_or_default();
               if self.typed.len() >= RESULTS_CAP {
                  self.typed.clear();
               }
               self
                  .typed
                  .insert((contribution, place, index), text.to_owned());
            } else if event == Prop::SUBMIT.key() {
               let text = self.typed.remove(&(contribution, place.clone(), index));
               queue(Job::Block {
                  contribution,
                  place,
                  index,
                  text: Some(text.unwrap_or_default()),
                  input: Some(node),
               });
            }
         },
         Handler::Hold {
            contribution,
            index,
         } if event == LONG_PRESS => {
            if let Some(slot) = slot {
               queue(Job::Block {
                  contribution,
                  place: slot.place.clone(),
                  index,
                  text: None,
                  input: None,
               });
            }
         },
         Handler::Choice { menu, .. } if event == DISMISS => {
            queue(Job::CloseMenu { menu, index: -1 });
         },
         Handler::Mounted {
            mount,
            dismiss: Some(callback),
            ..
         } if event == DISMISS => {
            queue(Job::MountCallback { mount, callback });
         },
         Handler::Page { contribution } if event == LAYOUT => {
            if let (Some(slot), Some(height)) =
               (slot, payload.field(Prop::HEIGHT.key()).and_then(number))
            {
               queue(Job::PageHeight {
                  pager: slot.anchor,
                  contribution,
                  height,
               });
            }
         },
         _ => {},
      }
   }

   /// The composer input when `event` on `node` sends a message and a plugin
   /// wants to see it first.
   fn sending(&self, node: i32, event: Key) -> Option<i32> {
      if self.commands.is_empty()
         && self.interceptors == 0
         && !phoenix_runtime::wasm_intercepts_sends()
      {
         return None;
      }
      let (input, _) = self.mirror.composer()?;
      let submit = event == Prop::SUBMIT.key() && self.mirror.is_composer(node);
      let send = event == Prop::PRESS.key() && self.mirror.accessibility_id(node) == Some("send");
      (submit || send).then_some(input)
   }

   /// The channel, server or message in row `index` of list `node`.
   fn held_row(&self, node: i32, index: i32) -> Option<Place> {
      let row = self.mirror.row(node, index)?;
      self
         .mirror
         .search(row, 3, &|node| {
            let aid = self.mirror.accessibility_id(node)?;
            let channel = aids::snowflake(aid, aids::CHANNEL_ROW_PREFIX)
               .or_else(|| aids::snowflake(aid, aids::DM_ROW_PREFIX));
            if let Some(channel) = channel {
               return Some(Place::Channel(channel.to_owned()));
            }
            let server = aids::snowflake(aid, aids::SERVER_ROW_PREFIX)?;
            Some(Place::Guild(Some(server.to_owned())))
         })
         .or_else(|| self.row_place(node, index))
   }

   /// Keeps what a hold on `node` opens the menu of.
   fn hold_before_menu(&mut self, node: i32, event: Key, payload: &Value) {
      if event == ROW_LONG_PRESS
         && let Some(index) = payload.field(Prop::INDEX.key()).and_then(Value::as_i32)
      {
         self.seen.menu_on = self.held_row(node, index);
      }
      if event == LONG_PRESS {
         // Categories, DMs and media in a message report their own hold, where
         // a channel's or message's row does.
         self.seen.menu_on = self
            .mirror
            .accessibility_id(node)
            .and_then(|aid| {
               aids::snowflake(aid, aids::CATEGORY_ROW_PREFIX)
                  .or_else(|| aids::snowflake(aid, aids::DM_ROW_PREFIX))
            })
            .map(|channel| Place::Channel(channel.to_owned()))
            .or_else(|| self.message_around(node));
      }
   }

   /// Keeps track of whose menu a press on `node` opens, so a sheet opened
   /// some other way is not taken for a channel's or server's.
   fn press_before_menu(&mut self, node: i32) {
      let aid = self.mirror.accessibility_id(node).unwrap_or_default();
      if aid == aids::SERVER_HEADER {
         self.seen.menu_on = Some(Place::Guild(None));
      } else if !aid.starts_with(aids::POPUP_ROW_PREFIX)
         && matches!(self.seen.menu_on, Some(Place::Channel(_) | Place::Guild(_)))
      {
         self.seen.menu_on = None;
      }
   }

   /// The message whose row holds `node`.
   fn message_around(&self, node: i32) -> Option<Place> {
      let mut row = node;
      for _ in 0..16 {
         let parent = self.mirror.parent(row)?;
         if self.mirror.accessibility_id(row) == Some(aids::MESSAGE_ROW)
            && self.mirror.is_row_list(parent)
         {
            return self.row_place(parent, self.mirror.row_index(parent, row)?);
         }
         row = parent;
      }
      None
   }

   /// [`row_place`] in this tree.
   pub fn row_place(&self, node: i32, index: i32) -> Option<Place> {
      row_place(&self.mirror, node, index)
   }
}

/// The message id in row `index` of list `node`.
fn row_message(mirror: &Mirror, node: i32, index: i32) -> Option<String> {
   let row = mirror.row(node, index)?;
   let hit = mirror.find_down(row, &|aid| message_id(aid).is_some(), 8)?;
   message_id(mirror.accessibility_id(hit)?).map(str::to_owned)
}

/// The message in row `index` of list `node`. A row without a message id
/// is placed by the nearest row that has one, counting message rows only.
pub fn row_place(mirror: &Mirror, node: i32, index: i32) -> Option<Place> {
   const NEAR_ROWS: i32 = 12;
   if let Some(id) = row_message(mirror, node, index) {
      return Some(Place::Message(id));
   }
   let message_row = |at: i32| {
      let row = mirror.row(node, at)?;
      Some(mirror.accessibility_id(row) == Some(aids::MESSAGE_ROW))
   };
   if message_row(index) != Some(true) {
      return None;
   }
   for direction in [-1, 1] {
      let mut offset = 0;
      for step in 1..=NEAR_ROWS {
         let other = index + direction * step;
         match message_row(other) {
            None => break,
            Some(false) => continue,
            Some(true) => offset += 1,
         }
         if let Some(anchor) = row_message(mirror, node, other) {
            return Some(Place::MessageNear {
               anchor,
               offset: -direction * offset,
            });
         }
      }
   }
   None
}

#[cfg(test)]
mod tests {
   use phoenix_ui_mobile::{
      Op,
      ViewKind,
   };

   use super::*;

   fn view(id: i32, aid: &str) -> Op {
      Op::Create {
         id,
         kind: ViewKind::View,
         props: vec![(Prop::ACCESSIBILITY_ID, Value::Str(aid.to_owned()))],
      }
   }

   fn kids(id: i32, ids: &[i32]) -> Op {
      Op::Children {
         id,
         ids: ids.to_vec(),
      }
   }

   #[test]
   fn a_hold_on_media_opens_the_menu_of_its_message() {
      const MESSAGE: &str = "100000000000000001";
      let mut patches = Patches::default();
      patches.mirror.apply(
         &[
            Op::Root { id: 1 },
            view(1, ""),
            Op::Create {
               id:    2,
               kind:  ViewKind::List,
               props: vec![(prop!("first"), Value::I32(5))],
            },
            // The second row is grouped under the first one's author, so
            // nothing in it holds an id.
            view(10, aids::MESSAGE_ROW),
            view(11, &format!("message.author:{MESSAGE}")),
            view(12, ""),
            view(20, aids::MESSAGE_ROW),
            view(21, ""),
            view(30, &format!("{}{MESSAGE}", aids::DM_ROW_PREFIX)),
            view(40, ""),
            kids(10, &[11, 12]),
            kids(20, &[21]),
            kids(2, &[10, 20, 30]),
            kids(1, &[2, 40]),
         ],
         true,
      );
      let mut held = |node| {
         patches.hold_before_menu(node, LONG_PRESS, &Value::Null);
         patches.seen.menu_on.clone()
      };

      assert_eq!(held(12), Some(Place::Message(MESSAGE.to_owned())));
      assert_eq!(
         held(21),
         Some(Place::MessageNear {
            anchor: MESSAGE.to_owned(),
            offset: 1,
         })
      );
      assert_eq!(held(30), Some(Place::Channel(MESSAGE.to_owned())));
      assert_eq!(held(40), None);
   }
}
