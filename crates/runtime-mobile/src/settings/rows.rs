//! Sections, rows and text fields built from Phoenix's captured layouts.

pub use phoenix_ui_mobile::is_radius;
use phoenix_ui_mobile::{
   Prop,
   Props,
   ViewKind,
   motion::{
      Spring,
      Worklet,
   },
   prop,
   set_prop,
   templates,
};
use phoenix_wire::Value;

use crate::settings::{
   Field,
   ICON_CHECK,
   ICON_PLUGIN,
   Press,
   Slot,
   cards::{
      SURFACE,
      column,
      label,
      node,
   },
   theme::{
      Color,
      template_color,
      template_props,
   },
   tree::{
      Animate,
      Tree,
      text,
   },
};

pub fn section(title: &str, rows: Vec<Tree>) -> Tree {
   section_with_title(title, rows, None)
}

/// `section`, tinting the header when `title_color` is set.
fn section_with_title(title: &str, rows: Vec<Tree>, title_color: Option<i64>) -> Tree {
   let layouts = templates();
   let mut section = Tree::from_template(&layouts.section);
   if !title.is_empty() {
      let mut header = Tree::from_template(&layouts.header);
      header.set(Prop::TEXT, Some(text(title)));
      if let Some(color) = title_color {
         header.set(Prop::COLOR, Some(Value::I64(color)));
      }
      section.kids.push(header);
   }
   if !rows.is_empty() {
      let mut group = Tree::from_template(&layouts.group);
      group.kids = rows
         .into_iter()
         .enumerate()
         .flat_map(|(index, row)| {
            let divider = (index > 0).then(|| Tree::from_template(&layouts.divider));
            divider.into_iter().chain([row])
         })
         .collect();
      section.kids.push(group);
   }
   section
}

/// `root > row > [icon, text, chevron]`
pub fn button_row(title: &str, icon: &str, press: Option<Press>, chevron: bool) -> Tree {
   let mut root = Tree::from_template(&templates().button_row);
   root.props.retain(|(key, _)| !is_radius(*key));
   root.set(Prop::ACCESSIBILITY_LABEL, Some(text(title)));
   root.set(
      Prop::ACCESSIBILITY_ID,
      Some(text(&format!("phoenix-{title}"))),
   );
   if let Some(row) = root.kids.first_mut() {
      if let Some(icon_node) = row.kids.get_mut(0) {
         icon_node.set(Prop::URI, Some(text(icon)));
      }
      if let Some(label) = row.kids.get_mut(1) {
         label.set(Prop::TEXT, Some(text(title)));
      }
      if !chevron {
         row.kids.truncate(2);
      }
   }
   if press.is_none() {
      root.set(Prop::ON, None);
      root.set(Prop::ROLE, None);
   }
   root.press = press;
   root
}

/// `row`, a [`button_row`], with its icon and label in the danger color, for a
/// press that removes something.
pub fn danger(mut row: Tree) -> Tree {
   // `root > row > [icon, label]`.
   if let Some(inner) = row.kids.first_mut() {
      if let Some(icon) = inner.kids.get_mut(0) {
         icon.set(Prop::TINT, Some(Value::I64(Color::Error.argb())));
      }
      if let Some(label) = inner.kids.get_mut(1) {
         label.set(Prop::COLOR, Some(Value::I64(Color::Error.argb())));
      }
   }
   row
}

/// A button row without an icon that shows the option a select is on.
pub fn picked_row(option: &str, press: Press) -> Tree {
   let mut root = button_row(option, ICON_PLUGIN, Some(press), true);
   if let Some(row) = root.kids.first_mut() {
      row.kids.remove(0);
   }
   root
}

/// A button row without an icon, with a checkmark in the chevron's place when
/// `selected`.
pub fn select_row(label: &str, selected: bool, press: Press) -> Tree {
   let mut root = button_row(label, ICON_PLUGIN, Some(press), selected);
   if let Some(row) = root.kids.first_mut() {
      row.kids.remove(0);
      if let Some(check) = row.kids.get_mut(1).and_then(|wrap| wrap.kids.first_mut()) {
         check.set(Prop::URI, Some(text(ICON_CHECK)));
      }
   }
   root.set(Prop::ACCESSIBILITY_CHECKED, Some(Value::Bool(selected)));
   root
}

/// `root > row > [label, value wrap > value, chevron]`
pub fn value_row(label: &str, value: &str) -> Tree {
   let mut root = Tree::from_template(&templates().value_row);
   root.props.retain(|(key, _)| !is_radius(*key));
   root.set(Prop::ON, None);
   root.set(Prop::ROLE, None);
   root.set(
      Prop::ACCESSIBILITY_LABEL,
      Some(text(&format!("{label}, {value}"))),
   );
   if let Some(row) = root.kids.first_mut() {
      if let Some(label_node) = row.kids.get_mut(0) {
         label_node.set(Prop::TEXT, Some(text(label)));
      }
      if let Some(value_node) = row
         .kids
         .get_mut(1)
         .and_then(|wrap| wrap.kids.get_mut(0))
         .and_then(|inner| inner.kids.get_mut(0))
      {
         value_node.set(Prop::TEXT, Some(text(value)));
      }
      row.kids.truncate(2);
   }
   root
}

/// A read-only notice: `title` heads the section and `value` wraps below,
/// with both in the error tint when `danger`. Tinting the title keeps a notice
/// that has no description distinct from a normal section heading.
pub fn notice_section(title: &str, value: &str, danger: bool) -> Tree {
   let color = danger.then(|| Color::Error.argb());
   let rows = if value.is_empty() {
      Vec::new()
   } else {
      vec![notice_row(value, danger)]
   };
   section_with_title(title, rows, color)
}

/// A notice's body, left-aligned and wrapping across the full row width, with
/// the error tint when `danger`.
fn notice_row(value: &str, danger: bool) -> Tree {
   let mut root = value_row(value, "");
   root.set(Prop::ACCESSIBILITY_LABEL, Some(text(value)));
   if let Some(row) = root.kids.first_mut() {
      row.kids.truncate(1);
      if let Some(node) = row.kids.first_mut() {
         let color = if danger { Color::Error } else { Color::Muted };
         node.set(Prop::COLOR, Some(Value::I64(color.argb())));
         node.set(Prop::FONT_SIZE, Some(Value::F64(14.0)));
         node.set(Prop::LINE_HEIGHT, Some(Value::F64(18.0)));
      }
   }
   root
}

/// `root > row > [icon, column > [title, subtitle], wrap > track > knob]`.
pub fn switch_row(
   icon: Option<&str>,
   title: &str,
   subtitle: Option<&str>,
   on: bool,
   toggle: Press,
   extra: Option<Tree>,
) -> Tree {
   let layouts = templates();
   let mut root = Tree::from_template(&layouts.switch_row);
   root.props.retain(|(key, _)| !is_radius(*key));
   let label = subtitle.map_or_else(
      || title.to_owned(),
      |subtitle| format!("{title}, {subtitle}"),
   );
   root.set(Prop::ACCESSIBILITY_LABEL, Some(text(&label)));
   root.set(Prop::ACCESSIBILITY_CHECKED, Some(Value::Bool(on)));
   root.set(
      Prop::ACCESSIBILITY_ID,
      Some(text(&format!("phoenix-{title}"))),
   );
   root.press = Some(toggle);
   let Some(row) = root.kids.first_mut() else {
      return root;
   };
   if let Some(icon_node) = row.kids.get_mut(0) {
      icon_node.set(Prop::URI, icon.map(text));
   }
   if let Some(column) = row.kids.get_mut(1) {
      if let Some(title_node) = column.kids.get_mut(0) {
         title_node.set(Prop::TEXT, Some(text(title)));
      }
      match subtitle {
         Some(subtitle) => {
            if let Some(subtitle_node) = column.kids.get_mut(1) {
               subtitle_node.set(Prop::TEXT, Some(text(subtitle)));
            }
         },
         None => column.kids.truncate(1),
      }
   }
   if let Some(wrap) = row.kids.get_mut(2) {
      if let Some(track) = wrap.kids.first_mut() {
         configure_switch(track, on, toggle);
      }
      if let Some(extra) = extra {
         wrap.set(prop!("direction"), Some(text("row")));
         wrap.set(prop!("align"), Some(text("center")));
         wrap.set(Prop::GAP, Some(Value::F64(6.0)));
         wrap.kids.insert(0, extra);
      }
   }
   if icon.is_none() {
      row.kids.remove(0);
   }
   root
}

/// A standalone track needs the semantics normally supplied by its row.
pub fn switch_widget(on: bool, toggle: Press, label: &str) -> Option<Tree> {
   let row = templates().switch_row.kids.first()?;
   let mut track = Tree::from_template(row.kids.get(2)?.kids.first()?);
   configure_switch(&mut track, on, toggle);
   track.set(prop!("accessibilityHidden"), Some(Value::Bool(false)));
   track.set(Prop::ROLE, Some(text("switch")));
   track.set(Prop::ACCESSIBILITY_LABEL, Some(text(label)));
   track.set(Prop::ACCESSIBILITY_CHECKED, Some(Value::Bool(on)));
   Some(track)
}

/// A titled slider in Phoenix's settings group, `value` of `steps` positions.
pub fn slider_row(title: &str, value: u16, steps: u16, slot: Slot) -> Tree {
   let mut slider = node(
      ViewKind::Slider,
      vec![
         (prop!("width"), Value::Str("fill".to_owned())),
         (Prop::HEIGHT, Value::F64(40.0)),
         (prop!("value"), Value::I32(i32::from(value))),
         (prop!("steps"), Value::I32(i32::from(steps))),
         (prop!("minTrackTint"), Value::I64(Color::Accent.argb())),
         (prop!("maxTrackTint"), Value::I64(Color::Muted.argb())),
         (prop!("thumbTint"), Value::I64(Color::Accent.argb())),
         (Prop::ON, Value::Arr(vec![text("change")])),
         (Prop::ACCESSIBILITY_LABEL, text(title)),
      ],
      Vec::new(),
   );
   slider.slot = Some(slot.clone());
   let mut title = label(title, 16.0, 500, Color::Text.argb());
   title.slot = Some(slot);
   let mut root = column(6.0, vec![title, slider]);
   root.set(
      prop!("background"),
      Some(Value::I64(template_color(SURFACE))),
   );
   root.set(Prop::PADDING, Some(Value::Rect([12.0, 10.0, 12.0, 10.0])));
   root
}

fn configure_switch(track: &mut Tree, on: bool, toggle: Press) {
   let layouts = templates();
   track.press = Some(toggle);
   let (track_worklet, knob_worklet) = super::batch::switch_worklets();
   animate(track, track_worklet, &layouts.track_off, on);
   if let Some(knob) = track.kids.first_mut() {
      animate(knob, knob_worklet, &layouts.knob_off, on);
   }
}

/// Gives a switch part built from the "on" template the props for `on` and a
/// worklet to spring between both states.
fn animate(node: &mut Tree, worklet: &'static Worklet, off: &Props, on: bool) {
   let mut off = off.clone();
   template_props(&mut off);
   // Track, border and thumb share stock colors with unrelated controls.
   let mut paint = |key, selected, idle| {
      for (props, slot) in [(&mut node.props, selected), (&mut off, idle)] {
         if let Some(color) = crate::themes::painted(slot) {
            set_prop(props, key, Some(Value::I64(i64::from(color))));
         }
      }
   };
   if node.press.is_some() {
      paint(
         prop!("background"),
         "switch_background_selected_default",
         "switch_background_default",
      );
      paint(
         prop!("borderColor"),
         "switch_border_selected_default",
         "switch_border_default",
      );
   } else {
      paint(
         prop!("background"),
         "switch_thumb_background_selected_default",
         "switch_thumb_background_default",
      );
   }
   let other = if on {
      off
   } else {
      std::mem::replace(&mut node.props, off)
   };
   node.animate = Some(Animate {
      worklet,
      other,
      flipped: false,
      spring: Spring::SWITCH,
   });
}

/// What a text field takes, which picks its keyboard.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum InputKind {
   Text,
   Number,
   Secret,
}

/// `root > frame > row > [icon wrap > icon, input]`, Phoenix's search box.
pub fn text_field(
   field: Field,
   icon: Option<&str>,
   placeholder: &str,
   value: &str,
   entry: InputKind,
) -> Tree {
   let mut root = Tree::from_template(&templates().input);
   let Some(row) = root
      .kids
      .first_mut()
      .and_then(|frame| frame.kids.first_mut())
   else {
      return root;
   };
   if let Some(icon_node) = row.kids.first_mut().and_then(|wrap| wrap.kids.first_mut()) {
      icon_node.set(Prop::URI, icon.map(text));
   }
   if let Some(input) = row.kids.get_mut(1) {
      input.set(Prop::PLACEHOLDER, Some(text(placeholder)));
      input.set(Prop::VALUE, Some(text(value)));
      input.set(
         Prop::KEYBOARD,
         (entry == InputKind::Number).then(|| text("number")),
      );
      input.set(
         Prop::SECURE,
         (entry == InputKind::Secret).then_some(Value::Bool(true)),
      );
      input.set(Prop::RETURN_KEY, Some(text("go")));
      if !matches!(field, Field::Search(_)) {
         input.set(Prop::ROLE, None);
      }
      input.set(
         Prop::ACCESSIBILITY_ID,
         Some(text(&format!("phoenix-{placeholder}"))),
      );
      input.slot = Some(Slot::Input(field));
   }
   if icon.is_none() {
      row.kids.remove(0);
      if let Some(input) = row.kids.first_mut() {
         input.set(Prop::MARGIN, None);
      }
   }
   root
}
