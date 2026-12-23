//! Plugin menu sheets, like the message long-press one, and their answers.

use std::{
   sync::{
      atomic::{
         AtomicU64,
         Ordering,
      },
      mpsc::{
         Sender,
         channel,
      },
   },
   thread,
};

use phoenix_runtime::{
   Choice,
   PageEvent,
};
use phoenix_ui_mobile::Op;

use crate::{
   patches::{
      Before,
      Handler,
      Patches,
      Place,
      Slot,
      SlotKind,
      targets,
      wasm::Subject,
      worker::{
         Job,
         WORKER_THREAD,
         queue,
      },
   },
   settings::ICON_CHECK,
};

/// A menu sheet row a plugin asked for.
pub struct MenuItem {
   pub label:  String,
   pub icon:   Option<String>,
   pub danger: bool,
}

/// Who takes a menu sheet's chosen row.
pub enum Answer {
   /// A thread waiting in [`show`].
   Wait(Sender<i32>),
   /// Wasm action `action`, pressed on `on`, whose child row is chosen.
   Submenu { action: u64, on: Subject },
   /// Select `key` of wasm page `page`, whose entries have `values`.
   Select {
      page:   u32,
      key:    u32,
      values: Vec<String>,
   },
   /// Select setting `key` of `plugin`, whose options have `values`.
   Setting {
      plugin: String,
      key:    String,
      values: Vec<String>,
   },
}

impl Answer {
   /// Hands over the chosen row, or -1 when the sheet was swiped away.
   pub fn send(self, index: i32) {
      match self {
         Self::Wait(sender) => {
            let _ = sender.send(index);
         },
         Self::Submenu { action, on } => {
            if let Ok(child) = u32::try_from(index) {
               queue(Job::ActionChild { action, child, on });
            }
         },
         Self::Setting {
            plugin,
            key,
            values,
         } => {
            if let Some(value) = picked(index, values) {
               crate::settings::choose(plugin, key, value);
            }
         },
         Self::Select { page, key, values } => {
            if let Some(value) = picked(index, values) {
               queue(Job::TreeEvent {
                  page,
                  event: PageEvent::Typed(key, value),
               });
            }
         },
      }
   }
}

/// A row for each of a select's options, given as its label and whether it is
/// the pick, which has a check.
pub fn options<'label>(options: impl Iterator<Item = (&'label str, bool)>) -> Vec<MenuItem> {
   options
      .map(|(label, picked)| {
         MenuItem {
            label:  label.to_owned(),
            icon:   picked.then(|| ICON_CHECK.to_owned()),
            danger: false,
         }
      })
      .collect()
}

/// The value of row `index`, `None` when the sheet was swiped away.
fn picked(index: i32, values: Vec<String>) -> Option<String> {
   values.into_iter().nth(usize::try_from(index).ok()?)
}

/// Opens the sheet of `choices` for select setting `key` of `plugin`.
pub fn open_setting(plugin: &str, key: &str, choices: &[Choice], chosen: &str) {
   if choices.is_empty() {
      return;
   }
   queue(Job::Menu {
      title:  None,
      body:   None,
      items:  options(
         choices
            .iter()
            .map(|choice| (choice.label.as_str(), choice.value == chosen)),
      ),
      answer: Answer::Setting {
         plugin: plugin.to_owned(),
         key:    key.to_owned(),
         values: choices.iter().map(|choice| choice.value.clone()).collect(),
      },
   });
}

/// Scrollable text content shown inside a plugin sheet.
pub struct SheetBody {
   pub text:      String,
   pub monospace: bool,
   pub highlight: bool,
}

/// Shows a menu sheet like the message long-press one, with `body` over the
/// rows when given, and waits for the choice: the row's index, -1 when it was
/// swiped away, or `None` before Phoenix's view tree is up. Also `None` on
/// the worker, which can't draw the sheet while it waits here.
pub fn show(title: Option<String>, body: Option<SheetBody>, items: Vec<MenuItem>) -> Option<i32> {
   if thread::current().name() == Some(WORKER_THREAD) {
      log::warn!("patches: a menu was asked for from a plugin callback, it can't open there");
      return None;
   }
   let (answer, receiver) = channel();
   queue(Job::Menu {
      title,
      body,
      items,
      answer: Answer::Wait(answer),
   });
   receiver.recv().ok()
}

impl Patches {
   /// Shows a menu sheet over everything, like the message long-press one.
   /// Phoenix stacks a sheet under the root above every other sheet.
   pub fn open_menu(
      &mut self,
      title: Option<&str>,
      body: Option<&SheetBody>,
      items: Vec<MenuItem>,
      answer: Answer,
   ) -> Vec<Op> {
      static NEXT: AtomicU64 = AtomicU64::new(1);
      #[expect(clippy::cast_possible_truncation, reason = "menus are few")]
      let menu = NEXT.fetch_add(1, Ordering::Relaxed) as u32;
      let Some(host) = self.mirror.root() else {
         return Vec::new();
      };
      let rows = items
         .into_iter()
         .enumerate()
         .map(|(index, item)| {
            targets::MenuRow {
               label:  item.label,
               icon:   item.icon,
               danger: item.danger,
               press:  Handler::Choice {
                  menu,
                  index: i32::try_from(index).unwrap_or_default(),
               },
               id:     None,
            }
         })
         .collect();
      let draft = self
         .templates
         .menu(title, body, rows, &Handler::Choice { menu, index: -1 });
      let mut out = Vec::new();
      let mut all = Vec::new();
      let root = self.emit(draft, None, &mut out, &mut all);
      self.slots.push(Slot {
         kind: SlotKind::Menu(menu),
         anchor: host,
         parent: host,
         before: Before::End,
         place: Place::Screen,
         roots: vec![root],
         all,
      });
      self.menus.insert(menu, answer);
      out.push(Op::Children {
         id:  host,
         ids: self.merged(host),
      });
      out
   }

   pub fn close_menu(&mut self, menu: u32, index: i32) -> Vec<Op> {
      if let Some(answer) = self.menus.remove(&menu) {
         answer.send(index);
      }
      let Some(at) = self
         .slots
         .iter()
         .position(|slot| slot.kind == SlotKind::Menu(menu))
      else {
         return Vec::new();
      };
      let slot = self.slots.remove(at);
      self.forget_ids(&slot.all);
      let mut out = Vec::new();
      if self.mirror.has_kids(slot.parent) {
         out.push(Op::Children {
            id:  slot.parent,
            ids: self.merged(slot.parent),
         });
      }
      out.push(Op::Delete { ids: slot.all });
      out
   }
}

#[cfg(test)]
mod tests {
   use super::*;

   #[test]
   fn a_pick_is_the_value_its_row_was_drawn_for() {
      let values = || ["a".to_owned(), "b".to_owned()].to_vec();
      assert_eq!(picked(1, values()).as_deref(), Some("b"));
      assert_eq!(picked(-1, values()), None, "swiped away");
      assert_eq!(picked(2, values()), None);
   }
}
