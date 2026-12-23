//! Wasm plugins' pages: their node trees as views on a plugin full-screen
//! page, swapped in place when the tree changes.

use std::{
   collections::HashMap,
   sync::{
      LazyLock,
      Mutex,
      MutexGuard,
      PoisonError,
      atomic::{
         AtomicU32,
         Ordering,
      },
   },
};

use phoenix_runtime::{
   Align,
   ButtonStyle,
   IconSpec,
   PageEvent,
   PageKind,
   PageNode,
   PageSpec,
   SelectEntry,
   TextStyle,
};
use phoenix_ui_mobile::{
   Prop,
   ViewKind,
   prop,
   templates,
};
use phoenix_wire::Value;

use crate::{
   patches::{
      ContributionId,
      Draft,
      Handler,
      Outcome,
      Place,
      menu::{
         self,
         Answer,
      },
      wasm::uri,
      worker::{
         Job,
         queue,
      },
   },
   settings::{
      ICON_CHECK,
      is_radius,
      theme::template_props,
   },
};

const TEXT: i64 = 0xFFF6_F6F7;
const MUTED: i64 = 0xFF94_9BA4;
const ACCENT: i64 = 0xFF58_65F2;
const DANGER: i64 = 0xFFDA_373C;
const FILL: i64 = 0xFF4E_5058;
const LINE: i64 = 0x33F6_F6F7;
const PICKED: i64 = 0x3397_979F;

/// Phone page ids for wasm pages, clear of the ones JS pages count up from.
const FIRST_PAGE: u32 = 1 << 31;

/// The wasm host's page behind a phone page id.
struct Shown {
   id:  u64,
   /// The profile tab and profile a tab's page is drawn on.
   tab: Option<(ContributionId, Place)>,
}

static PAGES: LazyLock<Mutex<HashMap<u32, Shown>>> = LazyLock::new(Mutex::default);

fn pages() -> MutexGuard<'static, HashMap<u32, Shown>> {
   PAGES.lock().unwrap_or_else(PoisonError::into_inner)
}

fn phone_page(id: u64) -> Option<(u32, Option<(ContributionId, Place)>)> {
   pages()
      .iter()
      .find(|(_, shown)| shown.id == id)
      .map(|(page, shown)| (*page, shown.tab.clone()))
}

fn next_page() -> u32 {
   static NEXT: AtomicU32 = AtomicU32::new(FIRST_PAGE);

   NEXT.fetch_add(1, Ordering::Relaxed)
}

pub fn open(id: u64, page: &PageSpec) {
   let phone = next_page();
   pages().insert(phone, Shown { id, tab: None });
   queue(Job::OpenTree {
      id:    phone,
      title: page.title.clone(),
      root:  body(phone, page),
   });
}

/// Draws wasm page `id` as profile tab `tab`'s page on `user`'s profile.
pub fn show_tab(tab: ContributionId, user: u64, id: u64, page: &PageSpec) {
   let phone = next_page();
   let place = Place::User(Some(user.to_string()));
   pages().insert(phone, Shown {
      id,
      tab: Some((tab, place.clone())),
   });
   queue(Job::Evaluated(tab, place, Outcome::Tree {
      page: phone,
      root: page.root.clone(),
   }));
}

pub fn update(id: u64, page: &PageSpec) {
   match phone_page(id) {
      Some((phone, Some((tab, place)))) => {
         queue(Job::Evaluated(tab, place, Outcome::Tree {
            page: phone,
            root: page.root.clone(),
         }));
      },
      Some((phone, None)) => {
         queue(Job::ReplaceTree {
            id:   phone,
            root: body(phone, page),
         });
      },
      None => {},
   }
}

pub fn close(id: u64) {
   let Some((phone, tab)) = phone_page(id) else {
      return;
   };
   let mut pages = pages();
   pages.remove(&phone);
   match tab {
      Some(shown) if pages.values().any(|other| other.tab.as_ref() == Some(&shown)) => {},
      Some((tab, place)) => queue(Job::Evaluated(tab, place, Outcome::Page(Vec::new()))),
      None => queue(Job::ClosePage(phone)),
   }
}

/// Whether phone page `page` belongs to a wasm plugin, telling it the user
/// closed the page when it does.
pub fn closed(page: u32) -> bool {
   if page < FIRST_PAGE {
      return false;
   }
   let shown = pages().remove(&page);
   if let Some(shown) = shown {
      phoenix_runtime::wasm_page_event(shown.id, PageEvent::Dismissed);
   }
   true
}

/// Sends a press, a toggle or typing on phone page `page` to its plugin.
pub fn event(page: u32, event: PageEvent) {
   let id = pages().get(&page).map(|shown| shown.id);
   if let Some(id) = id {
      phoenix_runtime::wasm_page_event(id, event);
   }
}

fn str(text: &str) -> Value {
   Value::Str(text.to_owned())
}

const fn view(kind: ViewKind, props: Vec<(Prop, Value)>, kids: Vec<Draft>) -> Draft {
   Draft {
      kind,
      props,
      kids,
      press: None,
      src: None,
   }
}

const fn align(align: Align) -> &'static str {
   match align {
      Align::Start => "start",
      Align::Center => "center",
      Align::End => "end",
      Align::Stretch => "stretch",
   }
}

fn label(text: &str, size: f64, weight: i32, color: i64) -> Draft {
   view(
      ViewKind::Text,
      vec![
         (Prop::TEXT, str(text)),
         (Prop::COLOR, Value::I64(color)),
         (Prop::FONT_SIZE, Value::F64(size)),
         (prop!("fontWeight"), Value::I32(weight)),
         (Prop::LINE_HEIGHT, Value::F64(size + 6.0)),
         (Prop::SELECTABLE, Value::Bool(true)),
      ],
      Vec::new(),
   )
}

/// A label that stays as it is under a press.
fn caption(text: &str, size: f64, weight: i32, color: i64) -> Draft {
   let mut caption = label(text, size, weight, color);
   caption.set(Prop::SELECTABLE, None);
   caption
}

/// `draft` sending `press`, which a selectable text in it would take.
fn pressable(mut draft: Draft, label: &str, press: Handler) -> Draft {
   fn unselectable(draft: &mut Draft) {
      draft.set(Prop::SELECTABLE, None);
      draft.kids.iter_mut().for_each(unselectable);
   }
   unselectable(&mut draft);
   draft.set(Prop::ROLE, Some(str("button")));
   draft.set(Prop::ACCESSIBILITY_LABEL, Some(str(label)));
   draft.set(Prop::ON, Some(Value::Arr(vec![str("press")])));
   draft.press = Some(press);
   draft
}

/// Room under a dialog's footer for the system navigation bar, which the page
/// scrolls under.
const UNDER_FOOTER: f32 = 48.0;

/// A control: a select as one row with its pick, a radio's entries as rows
/// with a check on the pick, and a checkbox as one row checked while it is.
/// Phoenix has no settings row like the others, so the runtime refuses them on
/// phones before a page can hold one.
fn control(page: u32, node: &PageNode) -> Draft {
   match &node.kind {
      PageKind::Select { entries, selected } => {
         select(page, node.key, entries, selected.as_deref())
      },
      PageKind::Radio { entries, selected } => {
         radio(page, node.key, entries, selected.as_deref())
      },
      PageKind::Checkbox { label, checked } => {
         group(std::iter::once(check_row(label, *checked, Handler::Tree {
            page,
            key: node.key,
            toggle: Some(!checked),
         })))
      },
      _ => view(ViewKind::View, Vec::new(), Vec::new()),
   }
}

/// What phone page `phone` shows: the page's tree, under a dialog's subtitle
/// and over its footer.
fn body(phone: u32, page: &PageSpec) -> Draft {
   let root = draft(phone, &page.root);
   let Some(dialog) = &page.dialog else {
      return root;
   };
   let mut kids = Vec::with_capacity(3);
   if let Some(subtitle) = &dialog.subtitle {
      kids.push(styled(subtitle, TextStyle::Muted, None));
   }
   kids.push(root);
   if let Some(footer) = &dialog.footer {
      kids.push(view(
         ViewKind::View,
         vec![
            (prop!("direction"), str("row")),
            (prop!("width"), str("fill")),
            (prop!("justify"), str("end")),
            (prop!("gap"), Value::F64(8.0)),
         ],
         vec![draft(phone, footer)],
      ));
   }
   view(
      ViewKind::View,
      vec![
         (prop!("direction"), str("column")),
         (prop!("width"), str("fill")),
         (prop!("gap"), Value::F64(16.0)),
         (Prop::PADDING, Value::Rect([0.0, 0.0, 0.0, UNDER_FOOTER])),
      ],
      kids,
   )
}

/// `node` as views on phone page `page`.
pub fn draft(page: u32, node: &PageNode) -> Draft {
   let kids = || node.children.iter().map(|child| draft(page, child)).collect();
   match &node.kind {
      PageKind::Row { gap, align: at, wrap } => {
         let kind = if *wrap {
            ViewKind::Flow
         } else {
            ViewKind::View
         };
         view(
            kind,
            vec![
               (prop!("direction"), str("row")),
               (prop!("gap"), Value::F64(f64::from(gap.px()))),
               (prop!("align"), str(align(*at))),
            ],
            if *wrap {
               kids()
            } else {
               side_by_side(page, node)
            },
         )
      },
      PageKind::Column { gap, align: at } => {
         view(
            ViewKind::View,
            vec![
               (prop!("direction"), str("column")),
               (prop!("width"), str("fill")),
               (prop!("gap"), Value::F64(f64::from(gap.px()))),
               (prop!("align"), str(align(*at))),
            ],
            kids(),
         )
      },
      PageKind::Scroll {
         max_height,
         columns,
      } => scroll(page, node, *max_height, *columns),
      PageKind::Text { text, style, color } => styled(text, *style, *color),
      PageKind::Button {
         label: text,
         icon: None,
         style: ButtonStyle::Ghost,
         active,
         disabled,
      } => list_row(page, node, text, *active, *disabled),
      PageKind::Button {
         label: text,
         icon,
         style,
         active,
         disabled,
      } => button(page, node.key, text, icon.as_ref(), *style, *active, *disabled),
      PageKind::Input {
         text,
         placeholder,
         multiline,
         ..
      } => input(page, node.key, text, placeholder, *multiline),
      PageKind::Image { url, width, height } => {
         view(
            ViewKind::Image,
            vec![
               (prop!("uri"), str(url)),
               (prop!("width"), Value::F64(f64::from(*width))),
               (prop!("height"), Value::F64(f64::from(*height))),
            ],
            Vec::new(),
         )
      },
      PageKind::Icon(icon) => glyph(icon),
      PageKind::Toggle { label: text, on } => toggle(page, node.key, text, *on),
      PageKind::Divider => {
         view(
            ViewKind::View,
            vec![
               (prop!("width"), str("fill")),
               (prop!("height"), Value::F64(1.0)),
               (prop!("background"), Value::I64(LINE)),
            ],
            Vec::new(),
         )
      },
      // Picks, checkboxes and the controls only desktop draws.
      _ => control(page, node),
   }
}

/// A captured layout of Phoenix's settings in the theme's colors.
fn template(node: &phoenix_ui_mobile::Node) -> Draft {
   let mut draft = Draft::from_node(node);
   template_props(&mut draft.props);
   draft.kids = node.kids.iter().map(template).collect();
   draft
}

/// The pick as one row of Phoenix's settings, which opens a sheet with all the
/// entries: there can be as many as the servers one is in.
fn select(page: u32, key: u32, entries: &[SelectEntry], selected: Option<&str>) -> Draft {
   let label = entries
      .iter()
      .find(|entry| selected == Some(entry.value.as_str()))
      .map_or("Select", |entry| entry.label.as_str());
   // `root > row > [icon, label, chevron wrap > chevron]`
   let mut row = template(&templates().button_row);
   row.props.retain(|(prop, _)| !is_radius(*prop));
   if let Some(inner) = row.kids.first_mut()
      && inner.kids.len() == 3
   {
      inner.kids.remove(0);
      inner.kids[0].set(Prop::TEXT, Some(str(label)));
      if entries.is_empty() {
         inner.kids.pop();
      }
   }
   row.set(Prop::ACCESSIBILITY_ID, None);
   let row = if entries.is_empty() {
      row.set(Prop::ON, None);
      row.set(Prop::ROLE, None);
      row.set(Prop::ACCESSIBILITY_LABEL, Some(str(label)));
      row
   } else {
      pressable(row, label, Handler::TreeSelect {
         page,
         key,
         entries: entries.to_vec(),
         selected: selected.map(str::to_owned),
      })
   };
   group(std::iter::once(row))
}

/// Opens the sheet with a select's `entries`, a check on the pick.
pub fn open_select(page: u32, key: u32, entries: Vec<SelectEntry>, selected: Option<&str>) {
   if entries.is_empty() {
      return;
   }
   let items = menu::options(
      entries
         .iter()
         .map(|entry| (entry.label.as_str(), selected == Some(entry.value.as_str()))),
   );
   queue(Job::Menu {
      title: None,
      body: None,
      items,
      answer: Answer::Select {
         page,
         key,
         values: entries.into_iter().map(|entry| entry.value).collect(),
      },
   });
}

/// The entries as rows of Phoenix's settings with a check on the pick.
fn radio(page: u32, key: u32, entries: &[SelectEntry], selected: Option<&str>) -> Draft {
   group(entries.iter().map(|entry| {
      let on = selected == Some(entry.value.as_str());
      check_row(&entry.label, on, Handler::TreePick {
         page,
         key,
         value: entry.value.clone(),
      })
   }))
}

/// `rows` in one of Phoenix's settings groups, a divider between each two.
fn group(rows: impl Iterator<Item = Draft>) -> Draft {
   let layouts = templates();
   let mut group = template(&layouts.group);
   for (at, row) in rows.enumerate() {
      if at > 0 {
         group.kids.push(template(&layouts.divider));
      }
      group.kids.push(row);
   }
   group
}

/// A row of Phoenix's settings showing `label`, with a check when `on`, as
/// its selects and multi-selects draw an option.
fn check_row(label: &str, on: bool, press: Handler) -> Draft {
   // `root > row > [icon, label, chevron wrap > chevron]`
   let mut row = template(&templates().button_row);
   row.props.retain(|(prop, _)| !is_radius(*prop));
   if let Some(inner) = row.kids.first_mut()
      && inner.kids.len() == 3
   {
      inner.kids.remove(0);
      inner.kids[0].set(Prop::TEXT, Some(str(label)));
      match inner.kids[1].kids.first_mut() {
         Some(check) if on => check.set(Prop::URI, Some(str(ICON_CHECK))),
         _ => inner.kids.truncate(1),
      }
   }
   row.set(Prop::ACCESSIBILITY_ID, None);
   row.set(Prop::ACCESSIBILITY_CHECKED, Some(Value::Bool(on)));
   pressable(row, label, press)
}

fn styled(text: &str, style: TextStyle, color: Option<u32>) -> Draft {
   let color = color.map(|rgb| 0xFF00_0000 | i64::from(rgb));
   match style {
      TextStyle::Heading => label(text, 18.0, 700, color.unwrap_or(TEXT)),
      TextStyle::Label => label(text, 12.0, 600, color.unwrap_or(MUTED)),
      TextStyle::Muted => label(text, 14.0, 400, color.unwrap_or(MUTED)),
      TextStyle::Body => label(text, 14.0, 400, color.unwrap_or(TEXT)),
      TextStyle::Code { highlight } => {
         let mut code = label(text, 12.0, 400, color.unwrap_or(TEXT));
         code.set(Prop::FONT_FAMILY, Some(str("monospace")));
         if highlight {
            super::pages::highlight_code(&mut code, text);
         }
         view(
            ViewKind::View,
            vec![
               (prop!("width"), str("fill")),
               (prop!("background"), Value::I64(0xFF14_1518)),
               (Prop::PADDING, Value::Rect([12.0, 10.0, 12.0, 10.0])),
               (prop!("radius"), Value::F64(8.0)),
            ],
            vec![code],
         )
      },
   }
}

fn scroll(page: u32, node: &PageNode, max_height: Option<u32>, columns: u8) -> Draft {
   let rows = if columns <= 1 {
      node.children.iter().map(|child| draft(page, child)).collect()
   } else {
      node
         .children
         .chunks(usize::from(columns))
         .map(|chunk| {
            view(
               ViewKind::View,
               vec![
                  (prop!("direction"), str("row")),
                  (prop!("gap"), Value::F64(8.0)),
               ],
               chunk.iter().map(|child| draft(page, child)).collect(),
            )
         })
         .collect()
   };
   let content = view(
      ViewKind::View,
      vec![
         (prop!("direction"), str("column")),
         (prop!("width"), str("fill")),
         (prop!("gap"), Value::F64(8.0)),
      ],
      rows,
   );
   let mut props = vec![(prop!("width"), str("fill"))];
   if let Some(height) = max_height {
      props.push((prop!("maxHeight"), Value::F64(f64::from(height))));
   }
   view(ViewKind::Scroll, props, vec![content])
}

/// `icon` in its own colors where it has any, and muted otherwise.
fn glyph(icon: &IconSpec) -> Draft {
   let Some(uri) = uri(Some(icon)) else {
      return view(ViewKind::View, Vec::new(), Vec::new());
   };
   let mut image = view(
      ViewKind::Image,
      vec![
         (prop!("uri"), str(&uri)),
         (prop!("width"), Value::F64(20.0)),
         (prop!("height"), Value::F64(20.0)),
      ],
      Vec::new(),
   );
   let colored = match icon {
      IconSpec::Mana(_) => false,
      IconSpec::Svg(svg) => svg.contains("fill=\"#") || svg.contains("stroke=\"#"),
      IconSpec::Url(_) => true,
   };
   if !colored {
      image.set(Prop::TINT, Some(Value::I64(MUTED)));
   }
   image
}

/// What `node` holds, for a row.
fn side_by_side(page: u32, node: &PageNode) -> Vec<Draft> {
   let side = |child: &PageNode| {
      let mut kid = draft(page, child);
      match child.kind {
         // As on Desktop, a column gets the width its siblings leave, where a
         // filling one would push those after it off the page.
         PageKind::Column { .. } => {
            kid.set(prop!("width"), None);
            kid.set(prop!("flex"), Some(Value::F64(1.0)));
         },
         PageKind::Divider => {
            kid.set(prop!("width"), Some(Value::F64(1.0)));
            kid.set(prop!("height"), None);
         },
         _ => {},
      }
      kid
   };
   node.children.iter().map(side).collect()
}

/// A row of a list to pick from, which holds its children or else says `text`,
/// with Discord's `background-mod-strong` behind the picked one.
fn list_row(page: u32, node: &PageNode, text: &str, active: bool, disabled: bool) -> Draft {
   let mut kids = side_by_side(page, node);
   if kids.is_empty() {
      kids.push(caption(text, 14.0, 500, if active { TEXT } else { MUTED }));
   }
   let mut row = view(
      ViewKind::View,
      vec![
         (prop!("direction"), str("row")),
         (prop!("align"), str("center")),
         (prop!("gap"), Value::F64(8.0)),
         (Prop::PADDING, Value::Rect([8.0, 8.0, 8.0, 8.0])),
         (prop!("radius"), Value::F64(5.0)),
      ],
      kids,
   );
   if active {
      row.set(prop!("background"), Some(Value::I64(PICKED)));
   }
   if disabled {
      row.set(prop!("opacity"), Some(Value::F64(0.5)));
      return row;
   }
   pressable(row, text, Handler::Tree {
      page,
      key: node.key,
      toggle: None,
   })
}

fn button(
   page: u32,
   key: u32,
   text: &str,
   icon: Option<&IconSpec>,
   style: ButtonStyle,
   active: bool,
   disabled: bool,
) -> Draft {
   let (fill, color) = match style {
      ButtonStyle::Primary => (ACCENT, TEXT),
      ButtonStyle::Danger => (DANGER, TEXT),
      ButtonStyle::Ghost | ButtonStyle::Icon => (0, if active { ACCENT } else { TEXT }),
      ButtonStyle::Secondary | ButtonStyle::Pill => (if active { ACCENT } else { FILL }, TEXT),
   };
   let mut kids = Vec::new();
   if let Some(uri) = uri(icon) {
      let mut image = view(
         ViewKind::Image,
         vec![
            (prop!("uri"), str(&uri)),
            (prop!("width"), Value::F64(18.0)),
            (prop!("height"), Value::F64(18.0)),
         ],
         Vec::new(),
      );
      image.set(Prop::TINT, Some(Value::I64(color)));
      kids.push(image);
   }
   if style != ButtonStyle::Icon || kids.is_empty() {
      kids.push(caption(text, 14.0, 600, color));
   }
   let radius = if style == ButtonStyle::Pill { 18.0 } else { 8.0 };
   let mut props = vec![
      (prop!("direction"), str("row")),
      (prop!("align"), str("center")),
      (prop!("justify"), str("center")),
      (prop!("gap"), Value::F64(6.0)),
      (Prop::PADDING, Value::Rect([14.0, 8.0, 14.0, 8.0])),
      (prop!("radius"), Value::F64(radius)),
   ];
   if fill != 0 {
      props.push((prop!("background"), Value::I64(fill)));
   }
   if disabled {
      props.push((prop!("opacity"), Value::F64(0.5)));
   }
   let button = view(ViewKind::View, props, kids);
   if disabled {
      return button;
   }
   pressable(button, text, Handler::Tree {
      page,
      key,
      toggle: None,
   })
}

fn toggle(page: u32, key: u32, text: &str, on: bool) -> Draft {
   let knob = view(
      ViewKind::View,
      vec![
         (prop!("width"), Value::F64(20.0)),
         (prop!("height"), Value::F64(20.0)),
         (prop!("radius"), Value::F64(10.0)),
         (prop!("background"), Value::I64(TEXT)),
      ],
      Vec::new(),
   );
   let track = view(
      ViewKind::View,
      vec![
         (prop!("direction"), str("row")),
         (prop!("justify"), str(if on { "end" } else { "start" })),
         (Prop::PADDING, Value::Rect([2.0, 2.0, 2.0, 2.0])),
         (prop!("width"), Value::F64(44.0)),
         (prop!("radius"), Value::F64(12.0)),
         (prop!("background"), Value::I64(if on { ACCENT } else { FILL })),
      ],
      vec![knob],
   );
   let mut name = caption(text, 15.0, 500, TEXT);
   name.set(prop!("flex"), Some(Value::F64(1.0)));
   let row = view(
      ViewKind::View,
      vec![
         (prop!("direction"), str("row")),
         (prop!("width"), str("fill")),
         (prop!("align"), str("center")),
         (prop!("gap"), Value::F64(12.0)),
         (Prop::PADDING, Value::Rect([0.0, 6.0, 0.0, 6.0])),
      ],
      vec![name, track],
   );
   let mut row = pressable(row, text, Handler::Tree {
      page,
      key,
      toggle: Some(!on),
   });
   row.set(prop!("accessibilityChecked"), Some(Value::Bool(on)));
   row
}

/// Phoenix's search box without its icon, `root > frame > row > input`.
fn input(page: u32, key: u32, text: &str, placeholder: &str, multiline: bool) -> Draft {
   let mut root = Draft::from_node(&templates().input);
   let Some(row) = root
      .kids
      .first_mut()
      .and_then(|frame| frame.kids.first_mut())
   else {
      return root;
   };
   if row.kids.len() > 1 {
      row.kids.remove(0);
   }
   if let Some(input) = row.kids.first_mut() {
      input.set(Prop::MARGIN, None);
      input.set(Prop::PLACEHOLDER, Some(str(placeholder)));
      input.set(Prop::VALUE, Some(str(text)));
      input.set(Prop::COLOR, Some(Value::I64(TEXT)));
      input.set(prop!("placeholderColor"), Some(Value::I64(MUTED)));
      input.set(Prop::ROLE, None);
      input.set(Prop::ACCESSIBILITY_ID, None);
      input.set(prop!("multiline"), multiline.then_some(Value::Bool(true)));
      input.set(Prop::ON, Some(Value::Arr(vec![str("changeText")])));
      input.press = Some(Handler::TreeInput { page, key });
   }
   root
}

#[cfg(test)]
mod tests {
   use phoenix_ui_mobile::get_prop;

   use super::*;

   fn entries() -> Vec<SelectEntry> {
      ["ro", "en", "es"]
         .map(|value| {
            SelectEntry {
               value: value.to_owned(),
               label: value.to_uppercase(),
            }
         })
         .to_vec()
   }

   fn texts(draft: &Draft) -> Vec<String> {
      let own = draft.props.iter().filter_map(|(prop, value)| {
         match value {
            Value::Str(text) if *prop == Prop::TEXT => Some(text.clone()),
            _ => None,
         }
      });
      own.chain(draft.kids.iter().flat_map(texts)).collect()
   }

   fn images(draft: &Draft) -> usize {
      let own = usize::from(get_prop(&draft.props, Prop::URI).is_some());
      own + draft.kids.iter().map(images).sum::<usize>()
   }

   #[test]
   fn a_select_is_one_row_with_its_pick() {
      let group = select(1, 2, &entries(), Some("en"));
      assert_eq!(texts(&group), ["EN"]);
      let [row] = group.kids.as_slice() else {
         panic!("one row");
      };
      assert!(matches!(
         &row.press,
         Some(Handler::TreeSelect { page: 1, key: 2, entries, selected })
            if entries.len() == 3 && selected.as_deref() == Some("en")
      ));
   }

   #[test]
   fn an_empty_select_is_not_pressable() {
      let full = select(1, 2, &entries(), None);
      assert!(get_prop(&full.kids[0].props, Prop::ON).is_some());
      assert!(get_prop(&full.kids[0].props, Prop::ROLE).is_some());
      assert_eq!(images(&full), 1, "the chevron");

      let group = select(1, 2, &[], None);
      assert_eq!(texts(&group), ["Select"]);
      let row = &group.kids[0];
      assert!(row.press.is_none());
      assert!(get_prop(&row.props, Prop::ON).is_none());
      assert!(get_prop(&row.props, Prop::ROLE).is_none());
      assert!(matches!(
         get_prop(&row.props, Prop::ACCESSIBILITY_LABEL),
         Some(Value::Str(label)) if label == "Select"
      ));
      assert_eq!(images(&group), 0, "no chevron");
   }

   #[test]
   fn a_select_with_no_pick_asks_for_one() {
      assert_eq!(texts(&select(1, 2, &entries(), None)), ["Select"]);
   }

   #[test]
   fn a_radio_lists_its_entries() {
      assert_eq!(texts(&radio(1, 2, &entries(), Some("en"))), ["RO", "EN", "ES"]);
   }

   #[test]
   fn the_sheet_checks_the_pick() {
      let items = menu::options([("RO", false), ("EN", true)].into_iter());
      assert!(items[0].icon.is_none());
      assert_eq!(items[1].icon.as_deref(), Some(ICON_CHECK));
   }
}
