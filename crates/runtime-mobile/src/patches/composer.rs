//! Room for the message box beside the buttons plugins add to its row.
//!
//! Every button takes its width from the text, on every line of it. Once the
//! text no longer fits on the line it shares with them, the box moves above
//! the buttons and takes the width they left it.

use phoenix_ui_mobile::{
   Op,
   Prop,
   get_prop,
   prop,
};
use phoenix_wire::Value;

use crate::patches::{
   Patches,
   SlotKind,
   targets::Target,
   worker::{
      Job,
      queue,
   },
};

/// The view whose layout tells how wide the message box's bar is.
const CONTAINER: &str = "chat-input-container";
/// The bar's width until its layout tells, that of a small phone.
const NARROW: f32 = 320.0;
/// What the bar spends beside the row: 17 outside its frame and 10 inside it
/// on both sides, and send with its gap.
const AROUND: f32 = 17.0 + 10.0 + 10.0 + 17.0 + 36.0 + 8.0;
/// The gap in the row, and the attach button with its padding.
const GAP: f32 = 8.0;
const ATTACH: f32 = 34.0;
/// A button after the box, and the gap between two.
const BUTTON: f32 = 32.0;
const BUTTON_GAP: f32 = 10.0;
/// The height the box leaves to the buttons under it.
const UNDER: f32 = 38.0;
/// The box's own padding, both sides, less what it reaches under the attach
/// button.
const PADDING: f32 = 8.0 - 5.0;
/// The mean width of a character at the box's font size.
const CHARACTER: f32 = 8.0;
/// The margin Discord gives the view that holds the box, for where the mirror
/// keeps no props.
const DISCORDS: [f32; 4] = [-5.0, 0.0, 0.0, 0.0];
/// A character this wide or wider counts twice: CJK and emojis.
const WIDE: char = '\u{1100}';

/// The message box while it is above the buttons.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Raised {
   /// The view that holds the box in the row.
   holder: i32,
   margin: [f32; 4],
}

fn text_width(text: &str) -> f32 {
   text
      .chars()
      .map(|char| if char >= WIDE { 2.0 * CHARACTER } else { CHARACTER })
      .sum()
}

/// Whether `text` needs more than the `room` beside the buttons. A box that is
/// `raised` stays so until the text fits well, so a letter typed and deleted
/// does not move it back and forth.
fn needs_room(text: &str, room: f32, raised: bool) -> bool {
   if text.is_empty() {
      return false;
   }
   let room = if raised { room * 0.75 } else { room };
   text.contains('\n') || text_width(text) > room
}

fn margin_op(id: i32, margin: [f32; 4]) -> Op {
   Op::Update {
      id,
      props: vec![(Prop::MARGIN, Value::Rect(margin))],
   }
}

impl Patches {
   /// Notes how wide the message box's bar is, from its layout event.
   pub fn composer_laid_out(&mut self, node: i32, payload: &Value) {
      if self.mirror.accessibility_id(node) != Some(CONTAINER) {
         return;
      }
      let width = match payload.field(prop!("width").key()) {
         #[expect(clippy::cast_possible_truncation, reason = "a width in dp")]
         Some(Value::F64(width)) => *width as f32,
         _ => return,
      };
      if width > 0.0 && self.composer_width != Some(width) {
         self.composer_width = Some(width);
         queue(Job::ArrangeComposer);
      }
   }

   /// Queues [`Self::arrange_composer`] when what is typed calls for it.
   pub fn composer_typed(&self) {
      if self.raise() != self.raised {
         queue(Job::ArrangeComposer);
      }
   }

   /// Where the message box goes for what is typed, or `None` for where
   /// Discord has it.
   fn raise(&self) -> Option<Raised> {
      self.raise_when(phoenix_runtime::expand_composer_enabled())
   }

   fn raise_when(&self, enabled: bool) -> Option<Raised> {
      if !enabled {
         return None;
      }
      let (input, text) = self.mirror.composer()?;
      // Hiding Discord's only button there hides the view it shares with the
      // plugins' ones, which leaves no button beside the box.
      let slot = self.slots.iter().find(|slot| {
         slot.kind == SlotKind::Target(Target::Composer)
            && !slot.roots.is_empty()
            && !self.hidden_nodes.contains(&slot.parent)
      })?;
      let row = self.mirror.parent(slot.parent)?;
      let mut holder = input;
      loop {
         let parent = self.mirror.parent(holder)?;
         if parent == row {
            break;
         }
         holder = parent;
      }
      let shown = self
         .mirror
         .kids(slot.parent)
         .iter()
         .chain(&slot.roots)
         .filter(|id| !self.hidden_nodes.contains(id))
         .count();
      let count = f32::from(u8::try_from(shown).ok()?);
      let buttons = count.mul_add(BUTTON + BUTTON_GAP, -BUTTON_GAP);
      let row_width = self.composer_width.unwrap_or(NARROW) - AROUND;
      let room = row_width - ATTACH - GAP - GAP - buttons - PADDING;
      let raised = self.raised.is_some_and(|raised| raised.holder == holder);
      needs_room(text, room, raised).then_some(Raised {
         holder,
         margin: [-(ATTACH + GAP), 0.0, -(buttons + GAP), UNDER],
      })
   }

   /// Redraws `target`, whose buttons leave the message box more room or less.
   pub fn refreshed(&mut self, target: Target) -> Vec<Op> {
      let mut out = self.redraw(target);
      if target == Target::Composer {
         out.extend(self.arrange_composer());
      }
      out
   }

   /// Moves the message box above the buttons beside it, or back.
   pub fn arrange_composer(&mut self) -> Vec<Op> {
      self.arrange_composer_when(phoenix_runtime::expand_composer_enabled())
   }

   fn arrange_composer_when(&mut self, enabled: bool) -> Vec<Op> {
      let next = self.raise_when(enabled);
      if next == self.raised {
         return Vec::new();
      }
      let mut out = Vec::new();
      if let Some(last) = self.raised
         && next.is_none_or(|next| next.holder != last.holder)
         && self.mirror.exists(last.holder)
      {
         let margin = self
            .mirror
            .props(last.holder)
            .and_then(|props| get_prop(props, Prop::MARGIN))
            .and_then(|margin| {
               match margin {
                  Value::Rect(margin) => Some(*margin),
                  _ => None,
               }
            })
            .unwrap_or(DISCORDS);
         out.push(margin_op(last.holder, margin));
      }
      if let Some(next) = next {
         out.push(margin_op(next.holder, next.margin));
      }
      self.raised = next;
      out
   }
}

#[cfg(test)]
mod tests {
   use phoenix_ui_mobile::ViewKind;

   use super::*;
   use crate::patches::{
      Before,
      Place,
      Slot,
   };

   /// row 10 > [attach 11, holder 12 > input 13, buttons 14 > emoji 15], with
   /// a plugin's buttons at `roots`.
   fn typed(roots: Vec<i32>, text: &str) -> Patches {
      typed_on(335.0, true, roots, text)
   }

   /// [`typed`] on a bar `width` wide, the mirror keeping props if `capture`.
   fn typed_on(width: f32, capture: bool, roots: Vec<i32>, text: &str) -> Patches {
      let mut patches = Patches {
         composer_width: Some(width),
         ..Patches::default()
      };
      let create = |id, kind, props| Op::Create { id, kind, props };
      let kids = |id, ids: &[i32]| {
         Op::Children {
            id,
            ids: ids.to_vec(),
         }
      };
      let aid = |aid: &str| vec![(Prop::ACCESSIBILITY_ID, Value::Str(aid.to_owned()))];
      patches.mirror.apply(
         &[
            Op::Root { id: 10 },
            create(10, ViewKind::View, Vec::new()),
            create(11, ViewKind::View, Vec::new()),
            create(12, ViewKind::View, vec![(
               Prop::MARGIN,
               Value::Rect([-5.0, 0.0, 0.0, 0.0]),
            )]),
            create(13, ViewKind::Input, aid("composer")),
            create(14, ViewKind::View, Vec::new()),
            create(15, ViewKind::View, aid("composer.expressions")),
            kids(12, &[13]),
            kids(14, &[15]),
            kids(10, &[11, 12, 14]),
         ],
         capture,
      );
      patches.slots.push(Slot {
         kind: SlotKind::Target(Target::Composer),
         anchor: 15,
         parent: 14,
         before: Before::Node(15),
         place: Place::Screen,
         all: roots.clone(),
         roots,
      });
      patches.mirror.set_composer_text(13, text.to_owned());
      patches
   }

   fn margin(ops: &[Op]) -> Option<[f32; 4]> {
      match ops {
         [Op::Update { id: 12, props }] => {
            match props.as_slice() {
               [(Prop::MARGIN, Value::Rect(margin))] => Some(*margin),
               _ => None,
            }
         },
         _ => None,
      }
   }

   #[test]
   fn a_long_text_goes_above_the_buttons_and_back() {
      let mut patches = typed(vec![100, 101], "hi");
      assert!(patches.arrange_composer().is_empty(), "a short text stays");

      let long = "a text that needs more than one line";
      patches.mirror.set_composer_text(13, long.to_owned());
      // Emoji and two plugin buttons with their gaps, and the row's gap.
      assert_eq!(
         margin(&patches.arrange_composer()),
         Some([-42.0, 0.0, -124.0, 38.0])
      );
      assert!(patches.arrange_composer().is_empty(), "it is there already");

      patches.mirror.set_composer_text(13, String::new());
      assert_eq!(
         margin(&patches.arrange_composer()),
         Some([-5.0, 0.0, 0.0, 0.0]),
         "Discord's own place"
      );
   }

   #[test]
   fn a_text_that_would_wrap_goes_above_the_buttons() {
      // 68 dp are left beside two buttons on a bar 335 dp wide.
      let mut patches = typed(vec![100, 101], "eight ch");
      assert!(patches.arrange_composer().is_empty());
      patches.mirror.set_composer_text(13, "Short text".to_owned());
      assert!(margin(&patches.arrange_composer()).is_some());
   }

   #[test]
   fn an_empty_box_is_discords_even_without_room() {
      // Nothing is left beside so many buttons on a small phone.
      let mut patches = typed_on(320.0, false, vec![100, 101, 102, 103], "");
      assert!(patches.arrange_composer().is_empty());
      patches.mirror.set_composer_text(13, "a".to_owned());
      assert!(margin(&patches.arrange_composer()).is_some());
      patches.mirror.set_composer_text(13, String::new());
      assert_eq!(
         margin(&patches.arrange_composer()),
         Some([-5.0, 0.0, 0.0, 0.0]),
         "Discord's own place without its props at hand"
      );
   }

   #[test]
   fn a_box_goes_back_once_its_last_plugin_button_is_gone() {
      let mut patches = typed(vec![100], "a text that needs more than one line");
      assert!(margin(&patches.arrange_composer()).is_some());
      patches.slots[0].roots.clear();
      assert_eq!(margin(&patches.arrange_composer()), Some([-5.0, 0.0, 0.0, 0.0]));
   }

   #[test]
   fn a_hidden_button_leaves_the_box_its_room_until_it_shows() {
      let mut patches = typed(vec![100], "a text that needs more than one line");
      patches.mirror.apply(
         &[
            Op::Create {
               id:    16,
               kind:  ViewKind::View,
               props: vec![(Prop::ACCESSIBILITY_ID, Value::Str("gift".to_owned()))],
            },
            Op::Children {
               id:  14,
               ids: vec![15, 16],
            },
         ],
         true,
      );
      let three = Some([-42.0, 0.0, -124.0, 38.0]);
      assert_eq!(margin(&patches.arrange_composer()), three);

      patches.hidden.insert("gift".to_owned(), 1);
      let ops = patches.refresh_hidden();
      assert!(matches!(ops[0], Op::Update { id: 16, .. }), "hidden first");
      assert_eq!(margin(&ops[1..]), Some([-42.0, 0.0, -82.0, 38.0]));
      assert!(patches.refresh_hidden().is_empty(), "it is settled");

      patches.hidden.clear();
      let ops = patches.refresh_hidden();
      assert!(matches!(ops[0], Op::Update { id: 16, .. }), "shown first");
      assert_eq!(margin(&ops[1..]), three);
   }

   #[test]
   fn a_box_goes_back_while_the_view_of_its_buttons_is_hidden() {
      let mut patches = typed(vec![100], "a text that needs more than one line");
      assert!(margin(&patches.arrange_composer()).is_some());

      // The emoji button is alone in its view, which hides in its place.
      patches.hidden.insert("composer.expressions".to_owned(), 1);
      let ops = patches.refresh_hidden();
      assert!(matches!(ops[0], Op::Update { id: 14, .. }));
      assert_eq!(margin(&ops[1..]), Some([-5.0, 0.0, 0.0, 0.0]));

      patches.hidden.clear();
      assert!(margin(&patches.refresh_hidden()[1..]).is_some());
   }

   #[test]
   fn a_line_break_goes_above_the_buttons() {
      let mut patches = typed(vec![100], "a\nb");
      assert!(margin(&patches.arrange_composer()).is_some());
   }

   #[test]
   fn a_box_without_plugin_buttons_stays_discords() {
      let mut patches = typed(Vec::new(), "a text that needs more than one line");
      assert!(patches.arrange_composer().is_empty());
   }

   #[test]
   fn a_letter_at_the_edge_does_not_move_the_box_back() {
      let mut patches = typed(vec![100, 101], "");
      let fits = (1..80)
         .take_while(|count| {
            patches.mirror.set_composer_text(13, "a".repeat(*count));
            patches.arrange_composer().is_empty()
         })
         .count();
      patches.mirror.set_composer_text(13, "a".repeat(fits));
      assert!(patches.arrange_composer().is_empty(), "raised a letter ago");
   }

   #[test]
   fn turning_the_switch_off_restores_discords_place() {
      let mut patches = typed(vec![100, 101], "a text that needs more than one line");
      assert!(margin(&patches.arrange_composer_when(true)).is_some());
      assert_eq!(
         margin(&patches.arrange_composer_when(false)),
         Some([-5.0, 0.0, 0.0, 0.0])
      );
      assert_eq!(patches.arrange_composer_when(false), Vec::new());
      assert!(margin(&patches.arrange_composer_when(true)).is_some());
   }
}
