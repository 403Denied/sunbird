//! `ui.open-page` and `ui.open-dialog`: a plugin's node tree drawn as a page
//! of its own, redrawn whenever a node in it changes.

use std::{
   collections::BTreeMap,
   sync::{
      Arc,
      Mutex,
      Weak,
      atomic::{
         AtomicU32,
         Ordering,
      },
   },
};

use wasmtime::component::Resource;

use crate::{
   Align,
   ButtonStyle,
   DialogSize,
   DialogSpec,
   IconSpec,
   PageEvent,
   PageKind,
   PageNode,
   PageSpec,
   SelectEntry,
   SliderMark,
   Space,
   TextStyle,
   WasmTab,
   wasm::{
      Guest,
      bindings::{
         exports::sunbird::plugin::ui_handler::Event as UiEvent,
         sunbird::plugin::ui,
      },
      imports::{
         Mounted,
         Node,
         next_id,
         place_here,
         refusal,
      },
      lock,
      session::Session,
   },
};

/// What a node draws: a `component`, or one of the controls added after it.
pub(crate) enum Made {
   Component(ui::Component),
   Select(ui::Select),
   Segmented(ui::Select),
   Progress(ui::Progress),
   Slider(ui::Slider),
   Range(ui::Range),
   Radio(ui::Select),
   Checkbox(ui::Checkbox),
   Badge(ui::Badge),
   ColorPicker(u32, u64),
   ColorSwatches(ui::ColorSwatches, u64),
   Markup(String),
   HoverRow,
   Panes { width: u32, height: u32 },
   ContextMenu,
   ServerIcon(u64, u32),
   Tabs(ui::Select),
}

impl Made {
   const fn pick_color(&mut self, rgb: u32, revision: u64) -> bool {
      let (color, current) = match self {
         Self::ColorPicker(color, current) => (color, current),
         Self::ColorSwatches(swatches, current) => (&mut swatches.color, current),
         _ => return false,
      };
      if *current != revision {
         return false;
      }
      *color = rgb;
      true
   }

   /// Whether `value` is still one of this choice control's entries.
   fn offers(&self, value: &str) -> bool {
      match self {
         Self::Select(select)
         | Self::Segmented(select)
         | Self::Radio(select)
         | Self::Tabs(select) => select.entries.iter().any(|entry| entry.value == value),
         _ => true,
      }
   }

   /// Whether what the user did in it is drawn from the node rather than
   /// held by the platform, as a range's dragged pair is.
   const fn picks(&self) -> bool {
      matches!(
         self,
         Self::Select(_) | Self::Segmented(_) | Self::Radio(_) | Self::Range(_) | Self::Tabs(_)
      )
   }
}

/// A node as the host keeps it: a page holds its root, and each node holds
/// its children, so nodes outlive the handles the plugin drops.
pub struct NodeData {
   /// Names the node in drawings and [`PageEvent`]s, kept for its lifetime
   /// so a text box keeps its state while nodes around it change.
   key:                  u32,
   pub(crate) tag:       u32,
   pub(crate) made:      Made,
   pub(crate) children:  Vec<Arc<Mutex<Self>>>,
   pub(crate) parent:    Weak<Mutex<Self>>,
   /// The platform id while the node is mounted as a button slot's root.
   pub(crate) mounted:   Option<u64>,
   /// The page id while the node is an open page's root or footer.
   pub(crate) page:      Option<u64>,
   /// What the user typed into an input or picked in a select, which
   /// replaces the plugin's text or pick until the plugin sets it again.
   pub(crate) typed:     Option<String>,
   pub(crate) highlight: bool,
   /// From `set-active-color`, as 0xAARRGGBB.
   pub(crate) color:     Option<u32>,
}

impl NodeData {
   pub(crate) fn new(tag: u32, made: Made) -> Arc<Mutex<Self>> {
      static NEXT: AtomicU32 = AtomicU32::new(0);

      Arc::new(Mutex::new(Self {
         key: NEXT.fetch_add(1, Ordering::Relaxed),
         tag,
         made,
         children: Vec::new(),
         parent: Weak::new(),
         mounted: None,
         page: None,
         typed: None,
         highlight: false,
         color: None,
      }))
   }

   fn pick_choice(&mut self, value: String) -> bool {
      if !self.made.offers(&value) {
         return false;
      }
      self.typed = Some(value);
      true
   }

   /// The component, for a node made from one.
   pub(crate) const fn component(&self) -> Option<&ui::Component> {
      match &self.made {
         Made::Component(component) => Some(component),
         _ => None,
      }
   }
}

struct Page {
   session: Weak<Session>,
   title:   String,
   root:    Arc<Mutex<NodeData>>,
   /// Set when the plugin opened the page as a dialog.
   dialog:  Option<Dialog>,
   /// Set when the plugin opened it as a floating panel with a header tree.
   header:  Option<Arc<Mutex<NodeData>>>,
   /// The node behind each key of the last drawing.
   keys:    BTreeMap<u32, Weak<Mutex<NodeData>>>,
   /// Whether it changed since that drawing.
   stale:   bool,
}

pub(crate) struct Dialog {
   subtitle: Option<String>,
   size:     DialogSize,
   footer:   Option<Arc<Mutex<NodeData>>>,
}

impl Page {
   /// What the platforms draw, numbering nodes into `keys`.
   fn spec(&self, keys: &mut BTreeMap<u32, Weak<Mutex<NodeData>>>) -> PageSpec {
      PageSpec {
         title:  self.title.clone(),
         root:   draw(&self.root, keys),
         dialog: self.dialog.as_ref().map(|dialog| {
            DialogSpec {
               subtitle: dialog.subtitle.clone(),
               size:     dialog.size,
               footer:   dialog.footer.as_ref().map(|footer| draw(footer, keys)),
            }
         }),
         header: self.header.as_ref().map(|header| draw(header, keys)),
      }
   }

   /// Lets go of the page's trees, so they can be shown again.
   fn release(&self) {
      lock(&self.root).page = None;
      if let Some(footer) = self
         .dialog
         .as_ref()
         .and_then(|dialog| dialog.footer.as_ref())
      {
         lock(footer).page = None;
      }
      if let Some(header) = &self.header {
         lock(header).page = None;
      }
   }
}

static PAGES: Mutex<BTreeMap<u64, Page>> = Mutex::new(BTreeMap::new());

/// `node`'s subtree as the platforms draw it, numbering nodes into `keys`.
fn draw(node: &Arc<Mutex<NodeData>>, keys: &mut BTreeMap<u32, Weak<Mutex<NodeData>>>) -> PageNode {
   let data = lock(node);
   let key = data.key;
   keys.insert(key, Arc::downgrade(node));
   let kind = match &data.made {
      Made::Component(component) => kind(&data, component),
      Made::Select(select) => {
         PageKind::Select {
            entries:  entries(select),
            selected: data.typed.clone().or_else(|| select.selected.clone()),
         }
      },
      Made::Segmented(select) => {
         PageKind::Segmented {
            entries:  entries(select),
            selected: data.typed.clone().or_else(|| select.selected.clone()),
         }
      },
      Made::Tabs(select) => {
         PageKind::Tabs {
            entries:  entries(select),
            selected: data.typed.clone().or_else(|| select.selected.clone()),
         }
      },
      Made::Radio(select) => {
         PageKind::Radio {
            entries:  entries(select),
            selected: data.typed.clone().or_else(|| select.selected.clone()),
         }
      },
      Made::Checkbox(checkbox) => {
         PageKind::Checkbox {
            label:   checkbox.label.clone(),
            checked: checkbox.checked,
         }
      },
      Made::Badge(badge) => {
         PageKind::Badge {
            text:  badge.text.clone(),
            color: badge.color,
         }
      },
      &Made::ColorPicker(color, revision) => PageKind::ColorPicker { color, revision },
      Made::ColorSwatches(swatches, revision) => {
         PageKind::ColorSwatches {
            color:    swatches.color,
            default:  swatches.default,
            presets:  swatches.presets.clone(),
            revision: *revision,
         }
      },
      Made::Markup(text) => PageKind::Markup(text.clone()),
      Made::HoverRow => PageKind::HoverRow,
      &Made::Panes { width, height } => PageKind::Panes { width, height },
      Made::ContextMenu => PageKind::ContextMenu,
      &Made::ServerIcon(guild, size) => PageKind::ServerIcon { guild, size },
      Made::Slider(slider) => {
         // The platform keeps the user's drag, so the value is the
         // plugin's: a platform moves the knob only when it changes.
         PageKind::Slider {
            min:   slider.min,
            max:   slider.max,
            step:  slider.step,
            value: slider.value.clamp(slider.min, slider.max),
            marks: marks(slider),
         }
      },
      Made::Range(range) => {
         // What the drag last reported, until `update-range` replaces it.
         let (low, high) = data
            .typed
            .as_deref()
            .and_then(|pair| pair.split_once(','))
            .and_then(|(low, high)| Some((low.parse().ok()?, high.parse().ok()?)))
            // A span wide enough to overflow reports NaN, which clamp below
            // would panic on.
            .filter(|&(low, high): &(f32, f32)| low.is_finite() && high.is_finite())
            .unwrap_or((range.low, range.high));
         let low = low.clamp(range.min, range.max);
         PageKind::Range {
            min:    range.min,
            max:    range.max,
            step:   range.step,
            low,
            high:   high.clamp(low, range.max),
         }
      },
      Made::Progress(progress) => {
         PageKind::Progress {
            // `clamp` keeps a NaN, which would reach the bar.
            value: if progress.value.is_nan() {
               0.0
            } else {
               progress.value.clamp(0.0, 1.0)
            },
            label: progress.label.clone(),
         }
      },
   };
   let children = data.children.clone();
   drop(data);
   PageNode {
      key,
      kind,
      children: children.iter().map(|child| draw(child, keys)).collect(),
   }
}

fn marks(slider: &ui::Slider) -> Vec<SliderMark> {
   slider
      .marks
      .iter()
      .map(|mark| {
         SliderMark {
            value: mark.value,
            label: mark.label.clone(),
         }
      })
      .collect()
}

fn entries(select: &ui::Select) -> Vec<SelectEntry> {
   select
      .entries
      .iter()
      .map(|entry| {
         SelectEntry {
            value: entry.value.clone(),
            label: entry.label.clone(),
         }
      })
      .collect()
}

fn kind(data: &NodeData, component: &ui::Component) -> PageKind {
   match component {
      ui::Component::Row(stack) => {
         PageKind::Row {
            gap:   stack.gap.into(),
            align: stack.align.into(),
            wrap:  stack.wrap,
         }
      },
      ui::Component::Column(stack) => {
         PageKind::Column {
            gap:   stack.gap.into(),
            align: stack.align.into(),
         }
      },
      ui::Component::Text(text) => {
         PageKind::Text {
            text:  text.value.clone(),
            style: match text.style {
               ui::TextStyle::Body => TextStyle::Body,
               ui::TextStyle::Muted => TextStyle::Muted,
               ui::TextStyle::Heading => TextStyle::Heading,
               ui::TextStyle::Label => TextStyle::Label,
               ui::TextStyle::Code => TextStyle::Code { highlight: data.highlight },
            },
            color: text.color,
         }
      },
      ui::Component::Button(button) => {
         PageKind::Button {
            label:    button.label.clone(),
            icon:     button.icon.clone().map(IconSpec::from),
            style:    button.style.into(),
            active:   button.active,
            disabled: button.disabled,
         }
      },
      ui::Component::Input(input) => {
         PageKind::Input {
            text:        data.typed.clone().unwrap_or_else(|| input.initial.clone()),
            placeholder: input.placeholder.clone(),
            search:      input.style == ui::InputStyle::Search,
            multiline:   input.multiline,
         }
      },
      ui::Component::Scroll(scroll) => {
         PageKind::Scroll {
            max_height: scroll.max_height,
            columns:    scroll.columns,
         }
      },
      ui::Component::Image(image) => {
         PageKind::Image {
            url:    image.url.clone(),
            width:  image.width,
            height: image.height,
         }
      },
      ui::Component::Icon(icon) => PageKind::Icon(icon.clone().into()),
      ui::Component::Toggle(toggle) => {
         PageKind::Toggle {
            label: toggle.label.clone(),
            on:    toggle.on,
         }
      },
      ui::Component::Divider => PageKind::Divider,
   }
}

impl From<ui::DialogSize> for DialogSize {
   fn from(size: ui::DialogSize) -> Self {
      match size {
         ui::DialogSize::Small => Self::Small,
         ui::DialogSize::Medium => Self::Medium,
         ui::DialogSize::Large => Self::Large,
      }
   }
}

impl From<ui::Space> for Space {
   fn from(space: ui::Space) -> Self {
      match space {
         ui::Space::None => Self::None,
         ui::Space::Xs => Self::Xs,
         ui::Space::Sm => Self::Sm,
         ui::Space::Md => Self::Md,
         ui::Space::Lg => Self::Lg,
         ui::Space::Xl => Self::Xl,
      }
   }
}

impl From<ui::Align> for Align {
   fn from(align: ui::Align) -> Self {
      match align {
         ui::Align::Start => Self::Start,
         ui::Align::Center => Self::Center,
         ui::Align::End => Self::End,
         ui::Align::Stretch => Self::Stretch,
      }
   }
}

impl From<ui::ButtonStyle> for ButtonStyle {
   fn from(style: ui::ButtonStyle) -> Self {
      match style {
         ui::ButtonStyle::Primary => Self::Primary,
         ui::ButtonStyle::Secondary => Self::Secondary,
         ui::ButtonStyle::Ghost => Self::Ghost,
         ui::ButtonStyle::Pill => Self::Pill,
         ui::ButtonStyle::Icon => Self::Icon,
         ui::ButtonStyle::Danger => Self::Danger,
      }
   }
}

/// The tree's root, following parents up from `node`.
fn root_of(node: &Arc<Mutex<NodeData>>) -> Arc<Mutex<NodeData>> {
   let mut at = Arc::clone(node);
   loop {
      let parent = lock(&at).parent.upgrade();
      match parent {
         Some(parent) => at = parent,
         None => return at,
      }
   }
}

/// Has the page `node` is on, if it is on one, drawn again by [`flush`].
pub(crate) fn redraw(node: &Arc<Mutex<NodeData>>) {
   let root = root_of(node);
   let Some(id) = lock(&root).page else {
      return;
   };
   if let Some(page) = lock(&PAGES).get_mut(&id) {
      page.stale = true;
   }
}

/// Draws `session`'s pages that changed since its store was last let go, once
/// each however many changes a guest call made. Called while the store is
/// still held, so an older drawing can't land after a newer one.
pub(crate) fn flush(session: &Arc<Session>) {
   let Some(platform) = crate::platform() else {
      return;
   };
   let changed = lock(&PAGES)
      .iter_mut()
      .filter(|(_, page)| page.stale && std::ptr::eq(page.session.as_ptr(), Arc::as_ptr(session)))
      .map(|(id, page)| {
         page.stale = false;
         let mut keys = BTreeMap::new();
         let spec = page.spec(&mut keys);
         page.keys = keys;
         (*id, spec)
      })
      .collect::<Vec<_>>();
   for (id, spec) in changed {
      platform.update_page(id, &spec);
   }
}

/// Where a page's tree is put on screen.
pub(crate) enum How<'a> {
   /// A page of its own.
   Page,
   /// That tab's page on the user's profile.
   Tab(&'a WasmTab, u64),
   Dialog(Dialog),
   /// A floating panel over Discord's own window, with a header tree drawn
   /// beside its collapse and close controls. Desktop only.
   Floating(crate::platform::FloatingPanelLook, Option<Arc<Mutex<NodeData>>>),
}

impl Guest {
   /// Shows `root`'s tree the way `how` asks.
   pub(crate) fn show_page(
      &mut self,
      title: String,
      root: &Resource<Node>,
      how: How<'_>,
   ) -> Result<Resource<Mounted>, ui::UiError> {
      self.show(title, root, how)
   }

   /// Shows `root`'s tree as a dialog, with `footer`'s buttons in its footer.
   pub(crate) fn show_dialog(
      &mut self,
      dialog: ui::Dialog,
      root: &Resource<Node>,
      footer: Option<&Resource<Node>>,
   ) -> Result<Resource<Mounted>, ui::UiError> {
      let footer = footer.map(|footer| self.free_tree(footer)).transpose()?;
      let shown = Dialog {
         subtitle: dialog.subtitle,
         size: dialog.size.into(),
         footer,
      };
      self.show(dialog.title, root, How::Dialog(shown))
   }

   /// A tree no page shows and no node holds, which a page can show.
   pub(crate) fn free_tree(
      &self,
      node: &Resource<Node>,
   ) -> Result<Arc<Mutex<NodeData>>, ui::UiError> {
      let tree = Arc::clone(
         &self
            .table
            .get(node)
            .map_err(|_| ui::UiError::NotOnThisPlatform)?
            .0,
      );
      if lock(&tree).page.is_some() || lock(&tree).parent.upgrade().is_some() {
         return Err(ui::UiError::WrongKind);
      }
      Ok(tree)
   }

   fn show(
      &mut self,
      title: String,
      root: &Resource<Node>,
      how: How<'_>,
   ) -> Result<Resource<Mounted>, ui::UiError> {
      let platform = crate::platform().ok_or(ui::UiError::NotOnThisPlatform)?;
      let tree = self.free_tree(root)?;
      let (dialog, header, how) = match how {
         How::Dialog(dialog) => (Some(dialog), None, How::Page),
         How::Floating(look, header) => (None, header, How::Floating(look, None)),
         how => (None, None, how),
      };
      // Neither the footer nor the header may be the root as well: the page
      // would hold the same nodes twice and draw them in two places.
      let footer = dialog.as_ref().and_then(|dialog| dialog.footer.as_ref());
      if footer
         .into_iter()
         .chain(&header)
         .any(|other| Arc::ptr_eq(other, &tree))
      {
         return Err(ui::UiError::WrongKind);
      }
      let id = next_id();
      let page = Page {
         session: self.session.clone(),
         title,
         root: Arc::clone(&tree),
         dialog,
         header,
         keys: BTreeMap::new(),
         stale: false,
      };
      let mut keys = BTreeMap::new();
      let spec = page.spec(&mut keys);
      lock(&tree).page = Some(id);
      if let Some(footer) = page
         .dialog
         .as_ref()
         .and_then(|dialog| dialog.footer.as_ref())
      {
         lock(footer).page = Some(id);
      }
      if let Some(header) = &page.header {
         lock(header).page = Some(id);
      }
      lock(&PAGES).insert(id, Page { keys, ..page });
      let shown = match how {
         How::Tab(tab, user) => platform.show_tab(tab, user, id, &spec),
         How::Page | How::Dialog(_) => platform.open_page(id, &spec),
         How::Floating(look, _) => platform.open_floating_panel(id, &spec, &look),
      };
      if let Err(refused) = shown {
         let page = lock(&PAGES).remove(&id);
         if let Some(page) = page {
            page.release();
         }
         return Err(refusal(refused));
      }
      self
         .table
         .push(Mounted::page(id))
         .map_err(|_| ui::UiError::NotOnThisPlatform)
   }
}

pub(crate) fn is_open(id: u64) -> bool {
   lock(&PAGES).contains_key(&id)
}

/// Forgets page `id`, closing it on screen when the plugin asked.
pub(crate) fn close(id: u64) {
   let Some(page) = lock(&PAGES).remove(&id) else {
      return;
   };
   page.release();
   if let Some(platform) = crate::platform() {
      platform.close_page(id);
   }
}

/// Sends what the user did on page `id` to the plugin that opened it.
pub fn event(id: u64, event: PageEvent) {
   let found = {
      let mut pages = lock(&PAGES);
      let Some(page) = pages.get(&id) else {
         return;
      };
      let node = match &event {
         PageEvent::Pressed(key)
         | PageEvent::Toggled(key, _)
         | PageEvent::Typed(key, _)
         | PageEvent::Picked { node: key, .. }
         | PageEvent::Dragged { node: key, .. } => page.keys.get(key).and_then(Weak::upgrade),
         PageEvent::Dismissed => Some(Arc::clone(&page.root)),
      };
      let session = page.session.clone();
      let closed = matches!(event, PageEvent::Dismissed)
         .then(|| pages.remove(&id))
         .flatten();
      drop(pages);
      if let Some(page) = closed {
         page.release();
      }
      node.map(|node| (session, node))
   };
   let Some((session, node)) = found else {
      return;
   };
   let mut data = lock(&node);
   let tag = data.tag;
   let mut select = data.made.picks();
   let mut pick = None;
   let mut choice = None;
   let ui_event = match event {
      PageEvent::Pressed(_) => UiEvent::Press,
      PageEvent::Toggled(_, on) => {
         // The user's click shows until the plugin sets the box again.
         if let Made::Checkbox(checkbox) = &mut data.made {
            checkbox.checked = on;
            select = true;
         }
         UiEvent::Toggled(on)
      },
      PageEvent::Typed(_, text) => {
         if select {
            if !data.made.offers(&text) {
               return;
            }
            choice = Some((Arc::clone(&node), text.clone()));
         } else {
            data.typed = Some(text.clone());
         }
         UiEvent::Input(text)
      },
      PageEvent::Picked {
         color, revision, ..
      } => {
         pick = Some((Arc::clone(&node), color, revision));
         UiEvent::Input(format!("#{color:06x}"))
      },
      PageEvent::Dragged {
         low, high, scale, ..
      } => {
         let Made::Range(range) = &data.made else {
            return;
         };
         // Dropped rather than clamped: the pair is in a scale this node no
         // longer has.
         if scale != [range.min.to_bits(), range.max.to_bits(), range.step.to_bits()] {
            return;
         }
         let text = format!("{low},{high}");
         data.typed = Some(text.clone());
         UiEvent::Input(text)
      },
      PageEvent::Dismissed => UiEvent::Dismissed,
   };
   drop(data);
   // A pick draws from the page's snapshot, so the user's pick only shows
   // once the page draws again. That redraw runs as the plugin's job, which
   // holds its store like the plugin's own redraws, so an older drawing can't
   // land after a newer one.
   let feedback =
      (select && matches!(ui_event, UiEvent::Input(_) | UiEvent::Toggled(_))).then_some(node);
   let Some(session) = session.upgrade() else {
      return;
   };
   let place = place_here();
   session.run(Box::new(move |accessor, exports| {
      Box::pin(async move {
         // A plugin update can overtake a queued pick. Validate while holding
         // the plugin store, immediately before the callback.
         if let Some((node, color, revision)) = pick
            && !lock(&node).made.pick_color(color, revision)
         {
            return Ok(());
         }
         if let Some((node, value)) = choice
            && !lock(&node).pick_choice(value)
         {
            return Ok(());
         }
         if let Some(node) = feedback {
            redraw(&node);
         }
         match exports.ui.as_ref() {
            Some(handler) => handler.call_on_event(accessor, tag, ui_event, place).await,
            None => Ok(()),
         }
      })
   }));
}

#[test]
fn a_queued_pick_cannot_overwrite_a_newer_color() {
   let mut made = Made::ColorPicker(0xAB_CDEF, 2);
   assert!(!made.pick_color(0, 1));
   assert!(matches!(made, Made::ColorPicker(0xAB_CDEF, 2)));
   assert!(made.pick_color(0x12_3456, 2));
   assert!(matches!(made, Made::ColorPicker(0x12_3456, 2)));
}
