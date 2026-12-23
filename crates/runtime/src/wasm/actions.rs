//! `ui.add-message-action`, `ui.add-media-action` and `ui.choose`: wasm
//! plugins' rows in the message long-press menu, buttons on media, and
//! pickers.

use std::sync::{
   Arc,
   Mutex,
   Weak,
   atomic::{
      AtomicU64,
      Ordering,
   },
};

use futures::channel::oneshot;
use serde_json::Value as Json;
use wasmtime::component::{
   Accessor,
   HasSelf,
   Resource,
};

use crate::{
   ChoiceSpec,
   DmListLayoutSpec,
   DmSectionEvent,
   DmSectionOrder,
   DmSectionSpec,
   Gesture,
   IconSpec,
   ImageLens,
   MenuSide,
   MenuTarget,
   PickedGif,
   TapModifiers,
   WasmAction,
   WasmGifAction,
   WasmMediaAction,
   wasm::{
      Guest,
      bindings::{
         exports::sunbird::plugin::voice_join_handler::Verdict as VoiceVerdict,
         sunbird::plugin::{
            global_shortcuts,
            ui,
         },
      },
      entities::{
         Doc,
         Lease,
      },
      imports::{
         icon_uri,
         next_id,
         owner,
         refusal,
      },
      lock,
      session::{
         Session,
         off_thread,
      },
   },
};

struct Registration {
   id:      u64,
   session: Weak<Session>,
   tag:     u32,
}

struct DmListOwner {
   id:      u64,
   session: Weak<Session>,
}

static REGISTRATIONS: Mutex<Vec<Registration>> = Mutex::new(Vec::new());
static DM_LIST_OWNER: Mutex<Option<DmListOwner>> = Mutex::new(None);

/// A plugin's row, which it takes down when dropped.
pub struct Action(WasmAction);

impl Drop for Action {
   fn drop(&mut self) {
      lock(&REGISTRATIONS).retain(|registration| registration.id != self.0.id);
      if let Some(platform) = crate::platform() {
         platform.action_removed(&self.0);
      }
   }
}

impl ui::HostAction for Guest {
   fn place(
      &mut self,
      action: Resource<Action>,
      side: ui::MenuSide,
      row: String,
   ) -> Result<(), ui::UiError> {
      let action = self.table.get(&action).map_err(|_| ui::UiError::Failed)?;
      let side = match side {
         ui::MenuSide::Before => MenuSide::Before,
         ui::MenuSide::After => MenuSide::After,
         ui::MenuSide::With => MenuSide::With,
      };
      crate::platform()
         .ok_or(ui::UiError::NotOnThisPlatform)?
         .place_action(action.0.id, side, &row)
         .map_err(refusal)
   }

   fn drop(&mut self, action: Resource<Action>) -> wasmtime::Result<()> {
      self.table.delete(action)?;
      Ok(())
   }
}

static GIF_REGISTRATIONS: Mutex<Vec<Registration>> = Mutex::new(Vec::new());

/// A plugin's row in the GIF picker's menu, which it takes down when dropped.
pub struct GifAction(WasmGifAction);

impl Drop for GifAction {
   fn drop(&mut self) {
      lock(&GIF_REGISTRATIONS).retain(|registration| registration.id != self.0.id);
      if let Some(platform) = crate::platform() {
         platform.gif_action_removed(&self.0);
      }
   }
}

impl ui::HostGifAction for Guest {
   fn drop(&mut self, action: Resource<GifAction>) -> wasmtime::Result<()> {
      self.table.delete(action)?;
      Ok(())
   }
}

static MEDIA_REGISTRATIONS: Mutex<Vec<Registration>> = Mutex::new(Vec::new());

/// A plugin's button on media in messages, which it takes down when dropped.
pub struct MediaAction(WasmMediaAction);

impl Drop for MediaAction {
   fn drop(&mut self) {
      lock(&MEDIA_REGISTRATIONS).retain(|registration| registration.id != self.0.id);
      if let Some(platform) = crate::platform() {
         platform.media_action_removed(&self.0);
      }
   }
}

impl ui::HostMediaAction for Guest {
   fn drop(&mut self, action: Resource<MediaAction>) -> wasmtime::Result<()> {
      self.table.delete(action)?;
      Ok(())
   }
}

impl Guest {
   /// `choice` for the platform, refused when its icon is on a host the
   /// plugin has no grant for.
   fn choice(&self, choice: ui::Choice) -> Result<ChoiceSpec, ui::UiError> {
      if choice
         .icon
         .as_ref()
         .and_then(icon_uri)
         .is_some_and(|uri| !self.plugin.permissions.image(uri))
      {
         return Err(ui::UiError::Refused);
      }
      Ok(ChoiceSpec {
         label:  choice.label,
         icon:   choice.icon.map(IconSpec::from),
         danger: choice.danger,
      })
   }

   fn register_action(
      &mut self,
      tag: u32,
      target: MenuTarget,
      action: ui::MessageAction,
   ) -> Result<Resource<Action>, ui::UiError> {
      static NEXT: AtomicU64 = AtomicU64::new(1);
      let platform = crate::platform().ok_or(ui::UiError::NotOnThisPlatform)?;
      let action = WasmAction {
         id: NEXT.fetch_add(1, Ordering::Relaxed),
         plugin: self.plugin.name.clone(),
         row: self.choice(action.row)?,
         priority: action.priority,
         conditional: action.conditional,
         children: self.choices(action.children)?,
         target,
      };
      platform.action_added(&action).map_err(refusal)?;
      let Ok(resource) = self.table.push(Action(action.clone())) else {
         platform.action_removed(&action);
         return Err(ui::UiError::Failed);
      };
      lock(&REGISTRATIONS).push(Registration {
         id: action.id,
         session: self.session.clone(),
         tag,
      });
      Ok(resource)
   }

   pub(crate) fn add_action(
      &mut self,
      tag: u32,
      action: ui::MessageAction,
   ) -> Result<Resource<Action>, ui::UiError> {
      self.register_action(tag, MenuTarget::Message, action)
   }

   /// A button in the toolbar over a message, which is asked and pressed like
   /// a message row.
   pub(crate) fn add_message_button(
      &mut self,
      tag: u32,
      action: ui::MessageAction,
   ) -> Result<Resource<Action>, ui::UiError> {
      self.register_action(tag, MenuTarget::MessageToolbar, action)
   }

   /// A row in one of the menus about a single thing, which only Desktop
   /// draws. It shares the message row's registry and `Action` resource.
   pub(crate) fn add_menu_row(
      &mut self,
      tag: u32,
      target: ui::MenuTarget,
      action: ui::MenuAction,
   ) -> Result<Resource<Action>, ui::UiError> {
      self.register_action(tag, from_wit(target), action)
   }

   /// A row in the menu where you set your status, the account sheet on a
   /// phone. Its callbacks get the person menu's target and your own id.
   pub(crate) fn add_status_row(
      &mut self,
      tag: u32,
      action: ui::MenuAction,
   ) -> Result<Resource<Action>, ui::UiError> {
      self.register_action(tag, MenuTarget::Status, action)
   }

   pub(crate) fn add_gif_action(
      &mut self,
      tag: u32,
      row: ui::Choice,
   ) -> Result<Resource<GifAction>, ui::UiError> {
      let platform = crate::platform().ok_or(ui::UiError::NotOnThisPlatform)?;
      if !self.gif_handler {
         return Err(ui::UiError::Refused);
      }
      let action = WasmGifAction {
         id:     next_id(),
         plugin: self.plugin.name.clone(),
         row:    self.choice(row)?,
      };
      platform.gif_action_added(&action).map_err(refusal)?;
      lock(&GIF_REGISTRATIONS).push(Registration {
         id:      action.id,
         session: self.session.clone(),
         tag,
      });
      self
         .table
         .push(GifAction(action))
         .map_err(|_| ui::UiError::Failed)
   }

   pub(crate) fn add_media_action(
      &mut self,
      tag: u32,
      row: ui::Choice,
   ) -> Result<Resource<MediaAction>, ui::UiError> {
      let platform = crate::platform().ok_or(ui::UiError::NotOnThisPlatform)?;
      let action = WasmMediaAction {
         id:     next_id(),
         plugin: self.plugin.name.clone(),
         row:    self.choice(row)?,
      };
      platform.media_action_added(&action).map_err(refusal)?;
      lock(&MEDIA_REGISTRATIONS).push(Registration {
         id:      action.id,
         session: self.session.clone(),
         tag,
      });
      self
         .table
         .push(MediaAction(action))
         .map_err(|_| ui::UiError::Failed)
   }

   pub(crate) fn choices(&self, options: Vec<ui::Choice>) -> Result<Vec<ChoiceSpec>, ui::UiError> {
      options
         .into_iter()
         .map(|option| self.choice(option))
         .collect()
   }
}

impl<T: Send> global_shortcuts::HostWithStore<T> for HasSelf<Guest> {
   async fn record_shortcut(
      accessor: &Accessor<T, Self>,
   ) -> Result<Option<ui::Shortcut>, ui::UiError> {
      const WAIT: std::time::Duration = std::time::Duration::from_secs(30);
      let platform = crate::platform().ok_or(ui::UiError::NotOnThisPlatform)?;
      let plugin = owner(accessor);
      // Armed before the first await, while the executor holds the plugin's
      // store, so `Session::close` (which takes the store first) either comes
      // after and cancels it, or came before and left no store to run this.
      let wait = platform
         .record_shortcut(&plugin.name, WAIT)
         .map_err(refusal)?;
      let recorded = off_thread(&plugin, wait).await.ok_or(ui::UiError::Failed)?;
      Ok(recorded.map(|shortcut| {
         ui::Shortcut {
            key:   shortcut.key.to_string(),
            ctrl:  shortcut.ctrl,
            shift: shortcut.shift,
            alt:   shortcut.alt,
         }
      }))
   }
}

impl<T: Send> ui::HostWithStore<T> for HasSelf<Guest> {
   async fn choose(
      accessor: &Accessor<T, Self>,
      title: Option<String>,
      message: Option<String>,
      options: Vec<ui::Choice>,
   ) -> Option<u32> {
      // A blocking hook holds up the thread that would draw the chooser, and
      // can't outlast its deadline waiting on the user anyway.
      let (blocking, options) = accessor.with(|mut access| {
         let guest = access.get();
         (guest.blocking, guest.choices(options))
      });
      if blocking {
         return None;
      }
      let options = options.ok()?;
      let platform = crate::platform()?;
      let (tx, rx) = oneshot::channel();
      // The platform waits on the user, so it waits on its own thread.
      std::thread::Builder::new()
         .name("sunbird-wasm-choose".to_owned())
         .spawn(move || {
            let picked = platform
               .choose(title.as_deref(), message.as_deref(), &options)
               .inspect_err(|refused| log::warn!("choose: {:?}", refusal(*refused)))
               .ok()
               .flatten();
            let _ = tx.send(picked);
         })
         .ok()?;
      rx.await.ok().flatten()
   }
}

/// The session and `tag` of action `id`.
fn registered(id: u64) -> Option<(Arc<Session>, u32)> {
   registered_in(&REGISTRATIONS, id)
}

/// The session and `tag` of registration `id` in `registry`.
fn registered_in(registry: &Mutex<Vec<Registration>>, id: u64) -> Option<(Arc<Session>, u32)> {
   lock(registry)
      .iter()
      .find(|registration| registration.id == id)
      .and_then(|registration| Some((registration.session.upgrade()?, registration.tag)))
}

#[derive(Clone)]
struct Tap {
   id:       u64,
   session:  Weak<Session>,
   tag:      u32,
   modifier: Option<ui::TapModifier>,
}

static TAPS: Mutex<Vec<Tap>> = Mutex::new(Vec::new());

/// Holds the list while it turns the platform's double taps on, so a last
/// removal racing a first addition can't leave them off.
pub(crate) fn add_tap(
   id: u64,
   session: Weak<Session>,
   tag: u32,
   modifier: Option<ui::TapModifier>,
) -> Result<(), ui::UiError> {
   let platform = crate::platform().ok_or(ui::UiError::NotOnThisPlatform)?;
   let mut taps = lock(&TAPS);
   if taps.is_empty() {
      platform.double_taps(true).map_err(refusal)?;
   }
   taps.push(Tap {
      id,
      session,
      tag,
      modifier,
   });
   drop(taps);
   Ok(())
}

pub(crate) fn remove_tap(id: u64) {
   let mut taps = lock(&TAPS);
   taps.retain(|tap| tap.id != id);
   if taps.is_empty()
      && let Some(platform) = crate::platform()
   {
      let _ = platform.double_taps(false);
   }
}

#[must_use]
pub fn double_tapped(message: &str, modifiers: Option<TapModifiers>) -> Option<Gesture> {
   let taps = lock(&TAPS).clone();
   let lease = lease_of(message);
   let gesture = taps.into_iter().find_map(|tap| {
      if !accepts_modifier(tap.modifier, modifiers) {
         return None;
      }
      let session = tap.session.upgrade()?;
      let root = lease.root();
      session
         .blocking("double tap", async |accessor, exports| {
            let Some(handler) = exports.ui.as_ref() else {
               return Ok(None);
            };
            let message = accessor.with(|mut access| access.get().table.push(root))?;
            let borrowed = Resource::new_borrow(message.rep());
            let gesture = handler
               .call_double_tapped(accessor, tap.tag, borrowed)
               .await;
            accessor.with(|mut access| access.get().table.delete(message))?;
            gesture
         })
         .flatten()
   });
   lease.end();
   gesture.map(|gesture| {
      match gesture {
         ui::Gesture::Reply => Gesture::Reply,
         ui::Gesture::Edit => Gesture::Edit,
      }
   })
}

const fn accepts_modifier(required: Option<ui::TapModifier>, held: Option<TapModifiers>) -> bool {
   match (required, held) {
      (Some(ui::TapModifier::Ctrl), Some(held)) => held.ctrl,
      (Some(ui::TapModifier::Shift), Some(held)) => held.shift,
      _ => true,
   }
}

#[derive(Clone)]
struct VoiceJoin {
   id:      u64,
   session: Weak<Session>,
   tag:     u32,
}

static VOICE_JOINS: Mutex<Vec<VoiceJoin>> = Mutex::new(Vec::new());

/// Holds the list while it turns the platform's voice join hook on, so a last
/// removal racing a first addition can't leave it off.
pub(crate) fn add_voice_join(
   id: u64,
   session: Weak<Session>,
   tag: u32,
) -> Result<(), ui::UiError> {
   let platform = crate::platform().ok_or(ui::UiError::NotOnThisPlatform)?;
   let mut hooks = lock(&VOICE_JOINS);
   if hooks.is_empty() {
      platform.voice_joins(true).map_err(refusal)?;
   }
   hooks.push(VoiceJoin { id, session, tag });
   drop(hooks);
   Ok(())
}

pub(crate) fn remove_voice_join(id: u64) {
   let mut hooks = lock(&VOICE_JOINS);
   hooks.retain(|hook| hook.id != id);
   if hooks.is_empty()
      && let Some(platform) = crate::platform()
   {
      let _ = platform.voice_joins(false);
   }
}

#[must_use]
pub fn voice_join(channel: u64) -> bool {
   let hooks = lock(&VOICE_JOINS).clone();
   for hook in hooks {
      let Some(session) = hook.session.upgrade() else {
         continue;
      };
      let allowed = session
         .blocking("voice join", async |accessor, exports| {
            let Some(handler) = exports.voice.as_ref() else {
               return Ok(true);
            };
            let verdict = handler
               .call_on_voice_join_request(accessor, hook.tag, channel)
               .await?;
            Ok(verdict == VoiceVerdict::Keep)
         })
         .unwrap_or(true);
      if !allowed {
         return false;
      }
   }
   true
}

/// Plugins asking about single clicks, as `(mount id, session, tag)`.
static CLICKS: Mutex<Vec<(u64, Weak<Session>, u32)>> = Mutex::new(Vec::new());

/// Holds the list while it turns the platform's clicks on, like [`add_tap`].
pub(crate) fn add_click(id: u64, session: Weak<Session>, tag: u32) -> Result<(), ui::UiError> {
   let platform = crate::platform().ok_or(ui::UiError::NotOnThisPlatform)?;
   let mut clicks = lock(&CLICKS);
   // Phones refresh marks when their owner starts or stops listening,
   // even if another plugin still takes row clicks.
   platform.message_clicks(true).map_err(refusal)?;
   clicks.push((id, session, tag));
   drop(clicks);
   Ok(())
}

pub(crate) fn remove_click(id: u64) {
   let mut clicks = lock(&CLICKS);
   clicks.retain(|(click, ..)| *click != id);
   if let Some(platform) = crate::platform() {
      let _ = platform.message_clicks(!clicks.is_empty());
   }
}

/// Whether this decoration's own plugin takes message clicks.
#[must_use]
pub fn wasm_decorator_clicks(id: u64) -> bool {
   crate::wasm::decorations::owner(id).is_some_and(|owner| {
      lock(&CLICKS).iter().any(|(_, session, _)| owner.ptr_eq(session))
   })
}

static EDITED: Mutex<Vec<(u64, Weak<Session>, u32)>> = Mutex::new(Vec::new());

/// Holds the list while it turns the platform's "(edited)" clicks on, like
/// [`add_click`].
pub(crate) fn add_edited(id: u64, session: Weak<Session>, tag: u32) -> Result<(), ui::UiError> {
   let platform = crate::platform().ok_or(ui::UiError::NotOnThisPlatform)?;
   let mut edited = lock(&EDITED);
   if edited.is_empty() {
      platform.edited_clicks(true).map_err(refusal)?;
   }
   edited.push((id, session, tag));
   drop(edited);
   Ok(())
}

pub(crate) fn remove_edited(id: u64) {
   let mut edited = lock(&EDITED);
   edited.retain(|(held, ..)| *held != id);
   if edited.is_empty()
      && let Some(platform) = crate::platform()
   {
      let _ = platform.edited_clicks(false);
   }
}

pub fn edited_clicked(message: u64) {
   let edited = lock(&EDITED).clone();
   for (_, session, tag) in edited {
      let Some(session) = session.upgrade() else {
         continue;
      };
      session.run(Box::new(move |accessor, instance| {
         Box::pin(async move {
            let Some(handler) = instance.edited.as_ref() else {
               return Ok(());
            };
            handler.call_edited_clicked(accessor, tag, message).await
         })
      }));
   }
}

/// A stale decoration must never turn into a click on the message beneath it.
#[must_use]
pub fn clicked(message: &str, decorator: Option<u64>) -> bool {
   let (owner, spot) = match decorator {
      Some(id) => {
         let Some(owner) = crate::wasm::decorations::owner(id) else {
            return false;
         };
         (Some(owner), ui::ClickSpot::Decoration)
      },
      None => (None, ui::ClickSpot::Message),
   };
   let clicks = lock(&CLICKS).clone();
   let lease = lease_of(message);
   let mut taken = false;
   for (_, session, tag) in clicks {
      if owner.as_ref().is_some_and(|owner| !owner.ptr_eq(&session)) {
         continue;
      }
      let Some(session) = session.upgrade() else {
         continue;
      };
      let root = lease.root();
      let took = session.blocking("message click", async |accessor, exports| {
         let Some(handler) = exports.click.as_ref() else {
            return Ok(false);
         };
         let message = accessor.with(|mut access| {
            let guest = access.get();
            guest.table.push(root).inspect(|_| guest.clicked = spot)
         })?;
         let borrowed = Resource::new_borrow(message.rep());
         let took = handler.call_message_clicked(accessor, tag, borrowed).await;
         accessor.with(|mut access| {
            let guest = access.get();
            guest.clicked = ui::ClickSpot::Message;
            guest.table.delete(message)
         })?;
         took
      });
      taken |= took == Some(true);
   }
   lease.end();
   taken
}

type Lens = (u64, Weak<Session>, u32, ImageLens);

/// The image lenses plugins have, the last of which the platform shows.
static LENSES: Mutex<Vec<Lens>> = Mutex::new(Vec::new());

pub(crate) fn add_lens(
   id: u64,
   session: Weak<Session>,
   tag: u32,
   lens: ImageLens,
) -> Result<(), ui::UiError> {
   let platform = crate::platform().ok_or(ui::UiError::NotOnThisPlatform)?;
   let mut lenses = lock(&LENSES);
   platform.image_lens(Some((id, lens))).map_err(refusal)?;
   lenses.push((id, session, tag, lens));
   drop(lenses);
   Ok(())
}

pub(crate) fn remove_lens(id: u64) {
   let mut lenses = lock(&LENSES);
   let active = lenses.last().is_some_and(|(held, ..)| *held == id);
   lenses.retain(|(held, ..)| *held != id);
   if active && let Some(platform) = crate::platform() {
      let _ = platform.image_lens(lenses.last().map(|&(id, .., lens)| (id, lens)));
   }
}

pub fn lens_changed(id: u64, zoom: f64, size: f64) {
   let Some((held, session, tag, lens)) = lock(&LENSES).last().cloned() else {
      return;
   };
   if held != id
      || (lens.zoom.to_bits() == zoom.to_bits() && lens.size.to_bits() == size.to_bits())
   {
      return;
   }
   let Some(session) = session.upgrade() else {
      return;
   };
   session.run(Box::new(move |accessor, instance| {
      Box::pin(async move {
         let Some(handler) = instance.lens.as_ref() else {
            return Ok(());
         };
         handler.call_lens_changed(accessor, tag, zoom, size).await
      })
   }));
}

fn lease_of(message: &str) -> Lease {
   let parsed = serde_json::from_str::<Json>(message).unwrap_or(Json::Null);
   Lease::new(&Doc::shared(parsed), false)
}

/// Whether action `id` shows on `message`, and `None` when the plugin could
/// not be asked, which a caller redrawing the row wants to tell from a no.
#[must_use]
pub fn asked(id: u64, message: &str) -> Option<bool> {
   let (session, tag) = registered(id)?;
   let lease = lease_of(message);
   let root = lease.root();
   let shown = session.blocking("message action visibility", async |accessor, exports| {
      let Some(handler) = exports.ui.as_ref() else {
         return Ok(false);
      };
      let message = accessor.with(|mut access| access.get().table.push(root))?;
      let borrowed = Resource::new_borrow(message.rep());
      let shown = handler.call_action_visible(accessor, tag, borrowed).await;
      accessor.with(|mut access| access.get().table.delete(message))?;
      shown
   });
   lease.end();
   shown
}

const fn from_wit(target: ui::MenuTarget) -> MenuTarget {
   match target {
      ui::MenuTarget::User => MenuTarget::User,
      ui::MenuTarget::Channel => MenuTarget::Channel,
      ui::MenuTarget::Guild => MenuTarget::Guild,
   }
}

/// `target` as the guest spells it.
const fn to_wit(target: MenuTarget) -> Option<ui::MenuTarget> {
   match target {
      // The status menu is on yourself.
      MenuTarget::User | MenuTarget::Status => Some(ui::MenuTarget::User),
      MenuTarget::Channel => Some(ui::MenuTarget::Channel),
      MenuTarget::Guild => Some(ui::MenuTarget::Guild),
      MenuTarget::Message | MenuTarget::MessageToolbar | MenuTarget::Folder => None,
   }
}

/// The same for a menu row, `None` when the plugin could not be asked.
#[must_use]
pub fn menu_asked(id: u64, target: MenuTarget, on: u64) -> Option<bool> {
   let (session, tag) = registered(id)?;
   let target = to_wit(target)?;
   session.blocking("menu action visibility", async |accessor, exports| {
      let Some(handler) = exports.menu.as_ref() else {
         return Ok(false);
      };
      handler.call_menu_action_visible(accessor, tag, target, on).await
   })
}

/// The rows of menu row `id`'s submenu for the thing the menu is on, as the
/// plugin labels them now, and `None` when it could not be asked.
#[must_use]
pub fn menu_children(id: u64, target: MenuTarget, on: u64) -> Option<Vec<ChoiceSpec>> {
   let (session, tag) = registered(id)?;
   let target = to_wit(target)?;
   let rows = session.blocking("menu children", async |accessor, exports| {
      let Some(handler) = exports.menu.as_ref() else {
         return Ok(Vec::new());
      };
      handler.call_menu_children(accessor, tag, target, on).await
   })?;
   Some(
      rows
         .into_iter()
         .map(|row| {
            ChoiceSpec {
               label:  row.label,
               icon:   row.icon.map(IconSpec::from),
               danger: row.danger,
            }
         })
         .collect(),
   )
}

pub fn menu_press(id: u64, child: Option<u32>, target: MenuTarget, on: u64) {
   let (Some((session, tag)), Some(target)) = (registered(id), to_wit(target)) else {
      return;
   };
   session.run(Box::new(move |accessor, instance| {
      Box::pin(async move {
         let Some(handler) = instance.menu.as_ref() else {
            return Ok(());
         };
         handler
            .call_on_menu_action(accessor, tag, child, target, on)
            .await
      })
   }));
}

pub fn press(id: u64, child: Option<u32>, message: &str) {
   if let Some((session, tag)) = registered(id) {
      run_message_action(&session, tag, child, message);
   }
}

/// Runs media button `id` on `message`, through the plugin's message action
/// handler.
pub fn media_press(id: u64, message: &str) {
   if let Some((session, tag)) = registered_in(&MEDIA_REGISTRATIONS, id) {
      run_message_action(&session, tag, None, message);
   }
}

fn run_message_action(session: &Arc<Session>, tag: u32, child: Option<u32>, message: &str) {
   let lease = lease_of(message);
   session.run(Box::new(move |accessor, instance| {
      Box::pin(async move {
         let Some(handler) = instance.ui.as_ref() else {
            return Ok(());
         };
         let root = lease.root();
         let message = accessor.with(|mut access| access.get().table.push(root))?;
         let borrowed = Resource::new_borrow(message.rep());
         let pressed = handler
            .call_on_message_action(accessor, tag, child, borrowed)
            .await;
         accessor.with(|mut access| access.get().table.delete(message))?;
         lease.end();
         pressed
      })
   }));
}

pub fn gif_press(id: u64, gif: PickedGif) {
   let Some((session, tag)) = lock(&GIF_REGISTRATIONS)
      .iter()
      .find(|registration| registration.id == id)
      .and_then(|registration| Some((registration.session.upgrade()?, registration.tag)))
   else {
      return;
   };
   let gif = ui::PickedGif {
      url:    gif.url,
      src:    gif.src,
      width:  gif.width,
      height: gif.height,
   };
   session.run(Box::new(move |accessor, instance| {
      Box::pin(async move {
         match instance.gif.as_ref() {
            Some(handler) => handler.call_on_gif_action(accessor, tag, gif).await,
            None => Ok(()),
         }
      })
   }));
}

pub(crate) fn dm_list_layout_from_wit(layout: ui::DmListLayout) -> DmListLayoutSpec {
   DmListLayoutSpec {
      sections:               layout
         .sections
         .into_iter()
         .map(|section| {
            DmSectionSpec {
               id:        section.id,
               name:      section.name,
               color:     section.color,
               channels:  section.channels,
               collapsed: section.collapsed,
               order:     match section.order {
                  ui::DmSectionOrder::Recent => DmSectionOrder::Recent,
                  ui::DmSectionOrder::Custom => DmSectionOrder::Custom,
               },
            }
         })
         .collect(),
      dm_section_collapsible: layout.dm_section_collapsible,
      dm_section_collapsed:   layout.dm_section_collapsed,
   }
}

fn dm_section_event_to_wit(event: DmSectionEvent) -> ui::DmSectionEvent {
   match event {
      DmSectionEvent::Toggle(id) => ui::DmSectionEvent::Toggle(id),
      DmSectionEvent::ContextMenu(id) => ui::DmSectionEvent::ContextMenu(id),
      DmSectionEvent::ToggleDmSection => ui::DmSectionEvent::ToggleDmSection,
      DmSectionEvent::MoveSection(mv) => {
         ui::DmSectionEvent::MoveSection(ui::DmSectionMove {
            section: mv.section,
            target:  mv.target,
            after:   mv.after,
         })
      },
      DmSectionEvent::MoveChannel(mv) => {
         ui::DmSectionEvent::MoveChannel(ui::DmChannelMove {
            channel: mv.channel,
            section: mv.section,
            target:  mv.target,
            after:   mv.after,
         })
      },
   }
}

pub(crate) fn set_dm_list(
   id: u64,
   session: Weak<Session>,
   layout: ui::DmListLayout,
) -> Result<(), ui::UiError> {
   let spec = dm_list_layout_from_wit(layout);
   if spec.has_duplicate_section_ids() {
      return Err(ui::UiError::Invalid);
   }
   let mut owner = lock(&DM_LIST_OWNER);
   if let Some(existing) = owner.as_ref()
      && existing.session.strong_count() > 0
   {
      return Err(ui::UiError::Refused);
   }
   let platform = crate::platform().ok_or(ui::UiError::NotOnThisPlatform)?;
   platform.set_dm_list(id, spec).map_err(refusal)?;
   *owner = Some(DmListOwner { id, session });
   drop(owner);
   Ok(())
}

pub(crate) fn update_dm_list(id: u64, layout: ui::DmListLayout) {
   let spec = dm_list_layout_from_wit(layout);
   if spec.has_duplicate_section_ids() {
      log::warn!("wasm dm_list: rejecting layout update with duplicate section IDs");
      return;
   }
   let owned = lock(&DM_LIST_OWNER)
      .as_ref()
      .is_some_and(|owner| owner.id == id);
   if owned && let Some(platform) = crate::platform() {
      platform.update_dm_list(id, spec);
   }
}

pub(crate) fn remove_dm_list(id: u64) {
   let mut owner = lock(&DM_LIST_OWNER);
   if owner.as_ref().is_some_and(|held| held.id == id) {
      *owner = None;
      drop(owner);
      if let Some(platform) = crate::platform() {
         platform.remove_dm_list(id);
      }
   }
}

pub fn dm_section(expected_owner: Option<u64>, event: DmSectionEvent) {
   let session = lock(&DM_LIST_OWNER)
      .as_ref()
      .filter(|owner| expected_owner.is_none_or(|want| owner.id == want))
      .and_then(|owner| owner.session.upgrade());
   let Some(session) = session else {
      return;
   };
   let event = dm_section_event_to_wit(event);
   session.run(Box::new(move |accessor, instance| {
      Box::pin(async move {
         match instance.dm_list.as_ref() {
            Some(handler) => handler.call_on_dm_section(accessor, event).await,
            None => Ok(()),
         }
      })
   }));
}
