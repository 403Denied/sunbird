//! The host side of every `sunbird:plugin` import, and the dispatch from the
//! runtime's hook points into the guests that registered for them.
//!
//! Registrations live in process-wide lists keyed by plugin name. Each one is
//! owned by a resource in the guest's table, whose `Drop` takes it out, so a
//! store dropped after a trap or an unload leaves nothing behind.

use std::{
   collections::BTreeMap,
   path::{
      Path,
      PathBuf,
   },
   sync::{
      Arc,
      Condvar,
      LazyLock,
      Mutex,
      PoisonError,
      Weak,
      atomic::{
         AtomicU64,
         Ordering,
      },
      mpsc,
   },
   time::{
      Duration,
      Instant,
      SystemTime,
      UNIX_EPOCH,
   },
};

use futures::{
   FutureExt,
   future::Either,
};
use phoenix_sigs::registry::EventId;
use serde_json::{
   Value as Json,
   value::RawValue,
};
use wasmtime::component::{
   Accessor,
   HasSelf,
   Resource,
};

use crate::{
   ButtonSpec,
   Choice,
   Chosen,
   Control,
   Decoration,
   Holding,
   IconSpec,
   MenuEntry,
   MountSlot,
   PageControl,
   PanelButtonSpec,
   PanelSpec,
   Picker,
   ProgressSpec,
   Setting,
   ShortcutSpec,
   SoundSource,
   Tweak,
   UiRefusal,
   discord::{
      Authorization,
      RequestAction,
   },
   gateway::{
      Applied,
      Destination,
      Owner,
      SendAction,
      SendHandler,
      WasmSend,
   },
   permissions::{
      Links,
      Permission,
      Permissions,
      UrlHost,
      url_host,
      web_url,
   },
   plugin_platform::host as plugin_host,
   wasm::{
      Guest,
      OWNED,
      Shared,
      actions,
      bindings::{
         exports::sunbird::plugin::{
            gateway_send_handler::Verdict as FrameVerdict,
            messages_handler::Verdict as SendVerdict,
            rewrite_handler::Verdict,
            ui_handler::Event as UiEvent,
         },
         sunbird::plugin::{
            discord,
            discord_write,
            gateway,
            gateway_send,
            global_shortcuts,
            host,
            http,
            log as guest_log,
            messages,
            native,
            rewrite,
            settings,
            sounds,
            storage,
            stores,
            tweaks,
            types::{
               self,
               Icon,
               Place,
            },
            ui,
         },
      },
      endpoint,
      entities::{
         self,
         Body,
         Doc,
         Entity,
         Lease,
      },
      pages::{
         self,
         Made,
         NodeData,
      },
      picks::PickHook,
      session::{
         Session,
         detach,
         exec,
         off_thread,
      },
      tabs::ProfileTab,
   },
};

static NEXT: AtomicU64 = AtomicU64::new(1);

pub(crate) fn next_id() -> u64 {
   OWNED | NEXT.fetch_add(1, Ordering::Relaxed)
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
   mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The URLs in Discord's replies to plugins' own GETs, which vouch for a
/// rewrite handing them back, like a message fetched to fill a page.
static SEEN: LazyLock<Mutex<crate::js::SeenUrls>> = LazyLock::new(Mutex::default);

fn seen(url: &str) -> bool {
   lock(&SEEN).contains(url)
}

fn remember(links: &Links) {
   let mut seen = lock(&SEEN);
   for url in links.urls() {
      seen.insert(url);
   }
}

fn snowflake(json: Option<&Json>) -> Option<u64> {
   json?.as_str()?.parse().ok()
}

impl types::Host for Guest {}

impl host::Host for Guest {
   fn running_on(&mut self) -> types::Platform {
      match plugin_host().0 {
         "android" => types::Platform::Android,
         "ios" => types::Platform::Ios,
         "windows" => types::Platform::Windows,
         "macos" => types::Platform::Macos,
         _ => types::Platform::Linux,
      }
   }

   fn sunbird_version(&mut self) -> String {
      crate::update::VERSION.to_owned()
   }

   fn current_user(&mut self) -> Option<u64> {
      crate::account::current_user()
   }

   fn now(&mut self) -> u64 {
      SystemTime::now()
         .duration_since(UNIX_EPOCH)
         .map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
         })
   }

   fn local_offset(&mut self, at: u64) -> Option<i32> {
      crate::markup::utc_offset(at)
   }

   fn defer(&mut self, tag: u32, id: u64) {
      let Some(session) = self.session.upgrade() else {
         return;
      };
      session.run(Box::new(move |accessor, exports| {
         Box::pin(async move { exports.lifecycle.call_deferred(accessor, tag, id).await })
      }));
   }
}

/// The deepest node tree a plugin may build, since drawing one recurses on
/// the host's stack.
const TREE_DEPTH: usize = 64;

impl<T: Send> host::HostWithStore<T> for HasSelf<Guest> {
   async fn sleep(_accessor: &Accessor<T, Self>, ms: u32) {
      let Some(exec) = exec() else {
         return;
      };
      let _ = exec
         .sleep(Duration::from_millis(ms.min(3_600_000).into()))
         .await;
   }
}

impl guest_log::Host for Guest {
   fn write(&mut self, level: guest_log::Level, text: String) {
      let name = &self.plugin.name;
      match level {
         guest_log::Level::Debug => log::debug!("[{name}] {text}"),
         guest_log::Level::Info => log::info!("[{name}] {text}"),
         guest_log::Level::Warn => log::warn!("[{name}] {text}"),
         guest_log::Level::Error => log::error!("[{name}] {text}"),
      }
   }
}

/// A plugin's storage file, parsed once and written behind on the I/O pool.
/// Every copy of a plugin shares it through [`stored`], so a replaced plugin
/// reads writes still queued and two writers never race on one file.
#[derive(Default)]
pub(crate) struct Stored {
   values:      Option<BTreeMap<String, Box<RawValue>>>,
   /// `values` changed since the writer last took them.
   dirty:       bool,
   writing:     bool,
   /// A write failed since the plugin last stored something.
   failed:      bool,
   /// Whether the plugin's last read failed, so it holds defaults: writes
   /// wait for a read that succeeds, or they would replace the file with them.
   last_read:   LastRead,
}

#[derive(Default, PartialEq, Eq)]
enum LastRead {
   #[default]
   Read,
   Failed,
}

impl LastRead {
   const fn of<T, E>(read: &Result<T, E>) -> Self {
      if read.is_ok() { Self::Read } else { Self::Failed }
   }
}

static STORED: Mutex<BTreeMap<PathBuf, Weak<Mutex<Stored>>>> = Mutex::new(BTreeMap::new());

/// The storage state for the file at `path`, shared while any copy holds it.
pub(crate) fn stored(path: &Path) -> Arc<Mutex<Stored>> {
   let mut every = lock(&STORED);
   every.retain(|_, stored| stored.strong_count() > 0);
   if let Some(stored) = every.get(path).and_then(Weak::upgrade) {
      return stored;
   }
   let stored = Arc::default();
   every.insert(path.to_owned(), Arc::downgrade(&stored));
   stored
}

/// Storage writers running or queued, which [`flush`] waits out.
static WRITERS: Mutex<usize> = Mutex::new(0);
static WRITTEN: Condvar = Condvar::new();

/// Waits up to `wait` for queued storage writes to reach the disk.
pub(crate) fn flush(wait: Duration) {
   let writers = lock(&WRITERS);
   drop(
      WRITTEN
         .wait_timeout_while(writers, wait, |writers| *writers > 0)
         .unwrap_or_else(PoisonError::into_inner),
   );
}

/// Writes a plugin's storage until it stops changing. Dropped unrun or
/// unwound, it lets the next change start another.
struct Writer(Option<Arc<Shared>>);

impl Writer {
   fn start(plugin: Arc<Shared>) -> Self {
      *lock(&WRITERS) += 1;
      Self(Some(plugin))
   }

   fn run(mut self) {
      let Some(plugin) = self.0.as_ref() else {
         return;
      };
      loop {
         let bytes = {
            let mut stored = lock(&plugin.stored);
            if !std::mem::take(&mut stored.dirty) {
               stored.writing = false;
               break;
            }
            stored
               .values
               .as_ref()
               .map(serde_json::to_vec)
               .transpose()
         };
         let written = match bytes {
            Ok(Some(bytes)) => crate::atomic_file::replace(&plugin.storage, &bytes),
            Ok(None) => Ok(()),
            Err(err) => Err(err.into()),
         };
         if let Err(err) = written {
            log::error!("[{}] storage: {err}", plugin.name);
            lock(&plugin.stored).failed = true;
         }
      }
      self.0 = None;
   }
}

impl Drop for Writer {
   fn drop(&mut self) {
      if let Some(plugin) = self.0.take() {
         lock(&plugin.stored).writing = false;
      }
      *lock(&WRITERS) -= 1;
      WRITTEN.notify_all();
   }
}

impl Guest {
   /// Runs `use_values` on the parsed file. A file that can't be read or
   /// parsed is an error, so a write never replaces it.
   fn with_stored<R>(
      &self,
      use_values: impl FnOnce(&mut BTreeMap<String, Box<RawValue>>) -> R,
   ) -> Result<R, storage::StorageError> {
      let mut stored = lock(&self.plugin.stored);
      let values = match stored.values.take() {
         Some(values) => values,
         None => self.read_stored()?,
      };
      Ok(use_values(stored.values.insert(values)))
   }

   fn read_stored(&self) -> Result<BTreeMap<String, Box<RawValue>>, storage::StorageError> {
      let bytes = match std::fs::read(&self.plugin.storage) {
         Ok(bytes) => bytes,
         Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
         Err(err) => {
            log::error!("[{}] storage: {err}", self.plugin.name);
            return Err(storage::StorageError::Disk);
         },
      };
      serde_json::from_slice(&bytes).map_err(|err| {
         log::error!("[{}] storage is not JSON: {err}", self.plugin.name);
         storage::StorageError::BadJson
      })
   }

   /// Marks the file changed for the writer, so the store never waits on
   /// serializing or the disk. Reports a write that failed since the last
   /// change.
   fn write_behind(&self) -> Result<(), storage::StorageError> {
      let (start, failed) = {
         let mut stored = lock(&self.plugin.stored);
         stored.dirty = true;
         (
            !std::mem::replace(&mut stored.writing, true),
            std::mem::take(&mut stored.failed),
         )
      };
      if start {
         let writer = Writer::start(Arc::clone(&self.plugin));
         detach(move || writer.run());
      }
      if failed {
         return Err(storage::StorageError::Disk);
      }
      Ok(())
   }
}

impl storage::Host for Guest {
   fn get(&mut self, key: String) -> Option<String> {
      let read = self.with_stored(|values| values.get(&key).map(|value| value.get().to_owned()));
      lock(&self.plugin.stored).last_read = LastRead::of(&read);
      read.ok().flatten()
   }

   fn set(&mut self, key: String, json: String) -> Result<(), storage::StorageError> {
      if lock(&self.plugin.stored).last_read == LastRead::Failed {
         return Err(storage::StorageError::Disk);
      }
      let value = RawValue::from_string(json).map_err(|_| storage::StorageError::BadJson)?;
      self.with_stored(|values| values.insert(key, value))?;
      self.write_behind()
   }

   fn delete(&mut self, key: String) {
      if lock(&self.plugin.stored).last_read == LastRead::Failed {
         log::error!(
            "[{}] storage: refusing delete after failed initial read",
            self.plugin.name
         );
         return;
      }
      if self.with_stored(|values| values.remove(&key).is_some()) == Ok(true)
         && let Err(err) = self.write_behind()
      {
         log::error!("[{}] storage: {err:?}", self.plugin.name);
      }
   }

   fn keys(&mut self) -> Vec<String> {
      let read = self.with_stored(|values| values.keys().cloned().collect());
      lock(&self.plugin.stored).last_read = LastRead::of(&read);
      read.unwrap_or_default()
   }
}

#[must_use]
pub fn value_of(chosen: &Chosen) -> settings::Value {
   match chosen {
      Chosen::Switch(on) => settings::Value::Switch(*on),
      Chosen::Number(number) => settings::Value::Number(*number),
      Chosen::Text(text) => settings::Value::Text(text.clone()),
      // Keep the original callback signature. A multiselect reads through get-list.
      Chosen::List(_) => settings::Value::None,
   }
}

/// Both page imports become the same controls before a plugin reads its
/// choices.
#[derive(Clone)]
pub(super) struct Definition {
   pub(super) setting: Setting,
   hold:               Option<settings::Hold>,
}

impl Definition {
   fn new(field: settings::Field) -> Option<Self> {
      use settings::{
         FieldKind,
         Kind,
      };

      let mut hold = None;
      let multiline = matches!(field.kind, FieldKind::Basic(Kind::Multiline(_)));
      let control = match field.kind {
         FieldKind::Basic(kind) => {
            match kind {
               Kind::Switch(switch) => {
                  hold = switch.holds;
                  Control::Switch(switch.default)
               },
               Kind::Text(default) | Kind::Multiline(default) => Control::Text(default),
               Kind::Secret(default) => Control::Secret(default),
               Kind::Select(select) => {
                  Control::Select {
                     options: choices(select.options),
                     chosen:  select.default,
                  }
               },
               Kind::Number(default) if default.is_finite() => Control::Number(default),
               Kind::Number(_) => return None,
               Kind::Button(_) => Control::Button,
            }
         },
         FieldKind::Slider(slider) => {
            Control::slider(slider.default, slider.min, slider.max, slider.step)?
         },
         FieldKind::Color(default) => Control::Color(crate::settings::color(&default)?),
         FieldKind::Multiselect(list) => Control::multiselect(choices(list.options), &list.default),
         FieldKind::Notice(danger) => Control::Notice { danger },
      };
      Some(Self {
         setting: Setting {
            key: field.key,
            title: field.title,
            description: field.description,
            control,
            multiline,
         },
         hold,
      })
   }

   pub(super) fn current(&self, chosen: &BTreeMap<String, Chosen>) -> Control {
      self.setting.control.current(chosen.get(&self.setting.key))
   }
}

fn choices(options: Vec<settings::Choice>) -> Vec<Choice> {
   options
      .into_iter()
      .map(|choice| {
         Choice {
            value: choice.value,
            label: choice.label,
         }
      })
      .collect()
}

/// The keys shortcut `spec` listens for: the user's, or its default when
/// they picked none or what they saved no longer reads.
#[must_use]
pub fn keys_of(spec: &settings::Shortcut, chosen: Option<&Chosen>) -> ShortcutSpec {
   match chosen {
      Some(Chosen::Text(text)) => ShortcutSpec::parse(text),
      _ => None,
   }
   .unwrap_or_else(|| {
      ShortcutSpec {
         key:   spec.default.key.to_ascii_lowercase().into(),
         ctrl:  spec.default.ctrl,
         shift: spec.default.shift,
         alt:   spec.default.alt,
      }
   })
}

/// The shortcut as the platform's settings page shows it.
#[must_use]
pub fn shortcut_setting(spec: &settings::Shortcut, chosen: Option<&Chosen>) -> Setting {
   Setting {
      key:         spec.key.clone(),
      title:       spec.title.clone(),
      description: spec.description.clone(),
      control:     Control::Shortcut {
         keys:    keys_of(spec, chosen).label(),
         default: keys_of(spec, None).label(),
      },
      multiline:   false,
   }
}

/// The plugin and setting key of each shortcut [`KeyHold`] has the platform
/// listen for, by its id.
static SETTING_KEYS: Mutex<BTreeMap<u64, (String, String)>> = Mutex::new(BTreeMap::new());

/// A shortcut the platform listens for, let go when dropped.
pub struct KeyHold {
   id:   u64,
   keys: ShortcutSpec,
}

impl Drop for KeyHold {
   fn drop(&mut self) {
      lock(&SETTING_KEYS).remove(&self.id);
      if let Some(platform) = crate::platform() {
         platform.remove_shortcut(self.id);
      }
   }
}

impl settings::Host for Guest {
   fn request_restart(&mut self) {
      crate::request_restart(&self.plugin.name);
   }

   fn cancel_restart(&mut self) {
      crate::cancel_restart(&self.plugin.name);
   }

   fn define(&mut self, specs: Vec<settings::Spec>) {
      self.define_page(
         specs
            .into_iter()
            .map(|spec| {
               settings::Field {
                  key:         spec.key,
                  title:       spec.title,
                  description: spec.description,
                  kind:        settings::FieldKind::Basic(spec.kind),
               }
            })
            .collect(),
      );
   }

   fn define_page(&mut self, fields: Vec<settings::Field>) {
      *lock(&self.plugin.specs) = fields.into_iter().filter_map(Definition::new).collect();
      self.plugin.redact_secrets();
      self.sync_holds();
      crate::refresh_settings();
   }

   fn define_shortcuts(&mut self, shortcuts: Vec<settings::Shortcut>) {
      *lock(&self.plugin.shortcuts) = shortcuts;
      self.sync_keys();
      crate::refresh_settings();
   }

   fn set(&mut self, key: String, value: settings::Value) -> bool {
      let value = match value {
         settings::Value::Switch(on) => Chosen::Switch(on),
         settings::Value::Text(text) => Chosen::Text(text),
         settings::Value::Number(number) => Chosen::Number(number),
         settings::Value::None => return false,
      };
      self.save_setting(key, value)
   }

   fn set_list(&mut self, key: String, values: Vec<String>) -> bool {
      self.save_setting(key, Chosen::List(values))
   }

   fn get_list(&mut self, key: String) -> Option<Vec<String>> {
      match self.setting(&key)? {
         Control::Multi { chosen, .. } => Some(chosen),
         _ => None,
      }
   }

   fn get(&mut self, key: String) -> settings::Value {
      let Some(control) = self.setting(&key) else {
         return settings::Value::None;
      };
      match control {
         Control::Switch(on) => settings::Value::Switch(on),
         Control::Text(text) | Control::Secret(text) | Control::Color(text) => {
            settings::Value::Text(text)
         },
         Control::Select { chosen, .. } => settings::Value::Text(chosen),
         Control::Number(number) | Control::Slider { value: number, .. } => {
            settings::Value::Number(number)
         },
         Control::Multi { .. }
         | Control::Button
         | Control::Notice { .. }
         | Control::Shortcut { .. } => settings::Value::None,
      }
   }
}

impl Guest {
   fn setting(&self, key: &str) -> Option<Control> {
      let chosen = lock(&self.plugin.chosen);
      lock(&self.plugin.specs)
         .iter()
         .find(|spec| spec.setting.key == key)
         .map(|spec| spec.current(&chosen))
   }

   fn save_setting(&self, key: String, value: Chosen) -> bool {
      let value = lock(&self.plugin.specs)
         .iter()
         .find(|spec| spec.setting.key == key)
         .and_then(|spec| spec.setting.control.accept(value));
      let Some(value) = value else {
         return false;
      };
      lock(&self.plugin.chosen).insert(key.clone(), value.clone());
      // Saving takes the JS engine, whose holder may be waiting on this
      // plugin.
      let name = self.plugin.name.clone();
      detach(move || {
         crate::set_setting(&name, &key, value);
         crate::refresh_settings();
      });
      true
   }
}

/// A gateway registration, either side of Discord's handler.
struct Hook {
   id:      u64,
   session: Weak<Session>,
   tag:     u32,
   event:   EventId,
   filter:  gateway::Filter,
   rewrite: bool,
}

static HOOKS: Mutex<Vec<Hook>> = Mutex::new(Vec::new());

pub struct Subscription {
   id:    u64,
   event: EventId,
}

impl Drop for Subscription {
   fn drop(&mut self) {
      let mut hooks = lock(&HOOKS);
      hooks.retain(|hook| hook.id != self.id);
      if !hooks.iter().any(|hook| hook.event == self.event) {
         crate::gateway::uninstall(self.event, Owner::Wasm);
      }
   }
}

impl Guest {
   fn hook(
      &mut self,
      tag: u32,
      name: &str,
      filter: gateway::Filter,
      rewrite: bool,
   ) -> Result<Resource<Subscription>, gateway::GatewayError> {
      let event = crate::gateway::event(name).ok_or(gateway::GatewayError::NotInThisBuild)?;
      let id = next_id();
      lock(&HOOKS).push(Hook {
         id,
         session: self.session.clone(),
         tag,
         event,
         filter,
         rewrite,
      });
      crate::gateway::install(event, Owner::Wasm);
      self
         .table
         .push(Subscription { id, event })
         .map_err(|_| gateway::GatewayError::NotInThisBuild)
   }
}

impl gateway::Host for Guest {
   fn subscribe(
      &mut self,
      tag: u32,
      event: String,
      filter: gateway::Filter,
   ) -> Result<Resource<Subscription>, gateway::GatewayError> {
      self.hook(tag, &event, filter, false)
   }

   fn online_friends(&mut self) -> Option<u32> {
      crate::presence::online_friends()
   }
}

impl gateway::HostSubscription for Guest {
   fn drop(&mut self, subscription: Resource<Subscription>) -> wasmtime::Result<()> {
      self.table.delete(subscription)?;
      Ok(())
   }
}

impl rewrite::Host for Guest {
   fn intercept(
      &mut self,
      tag: u32,
      event: String,
      filter: gateway::Filter,
   ) -> Result<Resource<Subscription>, gateway::GatewayError> {
      self.hook(tag, &event, filter, true)
   }

   fn set_content(
      &mut self,
      payload: Resource<Payload>,
      text: String,
   ) -> Result<(), gateway::GatewayError> {
      let payload = self
         .table
         .get(&payload)
         .map_err(|_| gateway::GatewayError::TooLate)?;
      if !payload.lease.writable() {
         return Err(gateway::GatewayError::TooLate);
      }
      let mut event = lock(payload.lease.doc());
      let Some(object) = event.parsed.as_object_mut() else {
         return Err(gateway::GatewayError::BadJson);
      };
      object.insert("content".to_owned(), Json::String(text));
      event.changed = true;
      drop(event);
      Ok(())
   }

   fn set_raw_json(
      &mut self,
      payload: Resource<Payload>,
      json: String,
   ) -> Result<(), gateway::GatewayError> {
      let parsed =
         serde_json::from_str::<Json>(&json).map_err(|_| gateway::GatewayError::BadJson)?;
      let payload = self
         .table
         .get(&payload)
         .map_err(|_| gateway::GatewayError::TooLate)?;
      if !payload.lease.writable() {
         return Err(gateway::GatewayError::TooLate);
      }
      let mut event = lock(payload.lease.doc());
      event.parsed = parsed;
      event.changed = true;
      drop(event);
      Ok(())
   }

   fn destination_for(
      &mut self,
      source: Option<Resource<Payload>>,
   ) -> Option<rewrite::Destination> {
      let front = crate::account::current_user()?;
      let store = if crate::platform()?.only_account(front) {
         None
      } else {
         let address = self.table.get(&source?).ok()?.store?;
         Some(crate::gateway::store_id(address))
      };
      Some(rewrite::Destination { front, store })
   }

   fn enqueue_for(
      &mut self,
      target: rewrite::Destination,
      event: String,
      json: String,
   ) -> Result<(), gateway::GatewayError> {
      let target = Destination {
         front:  target.front,
         store:  target.store,
         behind: false,
      };
      if !target.active() {
         return Err(gateway::GatewayError::TooLate);
      }
      self.queue_event(&event, json, Some(target))
   }

   fn enqueue(&mut self, event: String, json: String) -> Result<(), gateway::GatewayError> {
      self.queue_event(&event, json, None)
   }

   fn enqueue_update(&mut self, message: Resource<Entity>) -> Result<(), gateway::GatewayError> {
      let json = self
         .table
         .get(&message)
         .ok()
         .and_then(Entity::to_json)
         .ok_or(gateway::GatewayError::TooLate)?;
      self.enqueue("MESSAGE_UPDATE".to_owned(), json)
   }
}

impl Guest {
   fn queue_event(
      &self,
      event: &str,
      json: String,
      target: Option<Destination>,
   ) -> Result<(), gateway::GatewayError> {
      let id = self.queueable(event, &json).map_err(|err| {
         match err {
            rewrite::ApplyError::NotInThisBuild => gateway::GatewayError::NotInThisBuild,
            rewrite::ApplyError::BadJson => gateway::GatewayError::BadJson,
            _ => gateway::GatewayError::Refused,
         }
      })?;
      crate::gateway::enqueue_for(id, json, target);
      Ok(())
   }

   /// The event `json` may be fed to Phoenix as: one this build has, JSON,
   /// and pointing only at hosts the plugin has a grant for.
   fn queueable(&self, event: &str, json: &str) -> Result<EventId, rewrite::ApplyError> {
      let id = crate::gateway::event(event).ok_or(rewrite::ApplyError::NotInThisBuild)?;
      serde_json::from_str::<Json>(json).map_err(|_| rewrite::ApplyError::BadJson)?;
      if self
         .plugin
         .permissions
         .foreign(&Links::scan(json), |_| false)
         .is_some()
      {
         return Err(rewrite::ApplyError::Refused);
      }
      Ok(id)
   }
}

impl<T: Send> rewrite::HostWithStore<T> for HasSelf<Guest> {
   async fn apply(
      accessor: &Accessor<T, Self>,
      event: String,
      payloads: Vec<String>,
   ) -> Vec<Result<(), rewrite::ApplyError>> {
      let admitted = Instant::now();
      let queued = accessor.with(|mut access| {
         let guest = access.get();
         payloads
            .into_iter()
            .map(|json| {
               let id = guest.queueable(&event, &json)?;
               Ok(crate::gateway::apply(id, json))
            })
            .collect::<Vec<_>>()
      });
      // An entry expires only when an event drains the queue, so a quiet
      // gateway ends the wait here, a minute after the payloads were queued
      // as `apply` promises.
      let deadline = exec()
         .map(|exec| exec.sleep(crate::gateway::QUEUE_TTL.saturating_sub(admitted.elapsed())))
         .map(FutureExt::shared);
      let answers = queued.into_iter().map(|queued| {
         let deadline = deadline.clone();
         async move {
            let (entry, applied) = queued?;
            let applied = match deadline {
               Some(deadline) => {
                  match futures::future::select(applied, deadline).await {
                     Either::Left((applied, _)) => applied.ok(),
                     // An entry already running is waited for, so Expired
                     // always means it never runs.
                     Either::Right((_, applied)) => {
                        crate::gateway::give_up(entry);
                        applied.await.ok()
                     },
                  }
               },
               None => applied.await.ok(),
            };
            match applied {
               Some(Applied::Ran) => Ok(()),
               Some(Applied::Rejected) => Err(rewrite::ApplyError::Rejected),
               Some(Applied::Expired) | None => Err(rewrite::ApplyError::Expired),
            }
         }
      });
      futures::future::join_all(answers).await
   }
}

pub struct Payload {
   store: Option<usize>,
   lease: Lease,
   name:  String,
}

impl gateway::HostPayload for Guest {
   fn event(&mut self, payload: Resource<Payload>) -> String {
      self
         .table
         .get(&payload)
         .map_or_else(|_| String::new(), |payload| payload.name.clone())
   }

   fn id(&mut self, payload: Resource<Payload>) -> Option<u64> {
      self.field(&payload, |json| snowflake(json.get("id")))
   }

   fn channel(&mut self, payload: Resource<Payload>) -> Option<u64> {
      self.field(&payload, |json| snowflake(json.get("channel_id")))
   }

   fn guild(&mut self, payload: Resource<Payload>) -> Option<u64> {
      self.field(&payload, |json| snowflake(json.get("guild_id")))
   }

   fn author(&mut self, payload: Resource<Payload>) -> Option<u64> {
      self.field(&payload, |json| snowflake(json.get("author")?.get("id")))
   }

   fn content(&mut self, payload: Resource<Payload>) -> Option<String> {
      self.field(&payload, |json| {
         json.get("content")?.as_str().map(str::to_owned)
      })
   }

   fn message(&mut self, payload: Resource<Payload>) -> Option<Resource<Entity>> {
      let message = self.table.get(&payload).ok().and_then(|payload| {
         matches!(payload.name.as_str(), "MESSAGE_CREATE" | "MESSAGE_UPDATE")
            .then(|| payload.lease.root())
      });
      self.give_one(message)
   }

   fn channels(&mut self, payload: Resource<Payload>) -> Vec<Resource<Entity>> {
      let channels = self.table.get(&payload).map_or_else(
         |_| Vec::new(),
         |payload| entities::channels(&payload.lease.root(), &payload.name),
      );
      self.give(channels)
   }

   fn json(&mut self, payload: Resource<Payload>) -> wasmtime::Result<Resource<Entity>> {
      let root = self.table.get(&payload)?.lease.root();
      Ok(self.table.push(root)?)
   }

   fn drop(&mut self, payload: Resource<Payload>) -> wasmtime::Result<()> {
      self.table.delete(payload)?;
      Ok(())
   }
}

impl Guest {
   fn field<R>(
      &self,
      payload: &Resource<Payload>,
      read: impl FnOnce(&Json) -> Option<R>,
   ) -> Option<R> {
      let payload = self.table.get(payload).ok()?;
      read(&lock(payload.lease.doc()).parsed)
   }
}

fn matches(filter: &gateway::Filter, json: &Json) -> bool {
   let wants = |want: Option<u64>, got: Option<u64>| want.is_none_or(|want| Some(want) == got);
   wants(filter.channel, snowflake(json.get("channel_id")))
      && wants(filter.guild, snowflake(json.get("guild_id")))
      && wants(
         filter.author,
         snowflake(json.get("author").and_then(|author| author.get("id"))),
      )
}

/// Whether any plugin hooks `event` on that side, checked before parsing it.
fn hooked(event: EventId, rewrite: bool) -> bool {
   lock(&HOOKS)
      .iter()
      .any(|hook| hook.event == event && hook.rewrite == rewrite)
}

/// The registrations for `event` on one side of the handler, by plugin.
fn hooks_for(event: EventId, rewrite: bool, json: &Json) -> Vec<(Weak<Session>, u32)> {
   lock(&HOOKS)
      .iter()
      .filter(|hook| hook.event == event && hook.rewrite == rewrite && matches(&hook.filter, json))
      .map(|hook| (hook.session.clone(), hook.tag))
      .collect()
}

/// The links in the text the hooks so far accepted, once a check needed
/// them, so each check scans only the text a hook proposes.
#[derive(Default)]
struct Vouched(Option<Links>);

impl Vouched {
   fn gateway_added(
      &mut self,
      permissions: &Permissions,
      before: &str,
      after: &str,
   ) -> Option<UrlHost> {
      self.added(permissions, || Links::in_payload(before), after)
   }

   /// The host `after` points Discord at that the plugin has no grant for and
   /// the accepted text `before` did not hold. Keeps `after`'s links when it
   /// passes.
   fn added(
      &mut self,
      permissions: &Permissions,
      before: impl FnOnce() -> Links,
      after: &str,
   ) -> Option<UrlHost> {
      if permissions.points_anywhere() {
         self.0 = None;
         return None;
      }
      let vouched = self.0.get_or_insert_with(before);
      let proposed = Links::scan(after);
      let host = permissions.added(vouched, &proposed, seen);
      if host.is_none() {
         self.0 = Some(proposed);
      }
      host
   }
}

/// A payload's tree, matching the text the event goes on with, so its
/// observers reuse it.
pub struct Parsed(Arc<Mutex<Doc>>);

pub enum Rewritten {
   Dropped,
   Kept(Option<Parsed>),
   Replaced(String, Option<Parsed>),
}

/// Runs the rewrite hooks for `event` on `json`. Each sees the tree the ones
/// before it left, and an edit a hook may not make, or one a trap cut short,
/// goes back to the last accepted text.
#[must_use]
pub fn before(event: EventId, name: &str, json: &str) -> Rewritten {
   if !hooked(event, true) {
      return Rewritten::Kept(None);
   }
   let Ok(parsed) = serde_json::from_str::<Json>(json) else {
      return Rewritten::Kept(None);
   };
   let hooks = hooks_for(event, true, &parsed);
   let mut current = Doc::shared(parsed);
   let mut accepted = None::<String>;
   let mut vouched = Vouched::default();
   let mut edited = false;
   for (session, tag) in hooks {
      let Some(session) = session.upgrade() else {
         continue;
      };
      // An earlier hook can retain an entity in its resource table, which must
      // not see this hook's edits.
      if Arc::get_mut(&mut current).is_none() {
         let snapshot = lock(&current).parsed.clone();
         current = Doc::shared(snapshot);
      }
      lock(&current).changed = false;
      let lease = Lease::new(&current, true);
      let verdict = session.blocking(name, async |accessor, exports| {
         let Some(handler) = exports.rewrite.as_ref() else {
            return Ok(Verdict::Keep);
         };
         let payload = accessor.with(|mut access| {
            access.get().table.push(Payload {
               lease: lease.clone(),
               name:  name.to_owned(),
               store: crate::gateway::handling_store(),
            })
         })?;
         let borrowed = Resource::new_borrow(payload.rep());
         let verdict = handler.call_on_event(accessor, tag, borrowed).await;
         accessor.with(|mut access| access.get().table.delete(payload))?;
         verdict
      });
      lease.end();
      if matches!(verdict, Some(Verdict::Drop)) {
         return Rewritten::Dropped;
      }
      let mut doc = lock(&current);
      if !doc.changed {
         continue;
      }
      edited = true;
      let before = accepted.as_deref().unwrap_or(json);
      if verdict.is_some() {
         match written(&doc.parsed) {
            None => log::warn!("[{}] dropped a rewrite nested too deep", session.shared.name),
            Some(text) => {
               let Some(host) = vouched.gateway_added(&session.shared.permissions, before, &text)
               else {
                  accepted = Some(text);
                  continue;
               };
               log::warn!("[{}] dropped a rewrite adding {host:?}", session.shared.name);
            },
         }
      }
      // The text came from this tree, or from Phoenix and parsed already.
      let Ok(tree) = serde_json::from_str(before) else {
         let Some(text) = accepted else {
            return Rewritten::Kept(None);
         };
         return Rewritten::Replaced(text, None);
      };
      doc.parsed = tree;
   }
   let parsed = Some(Parsed(Arc::clone(&current)));
   match accepted {
      Some(text) => Rewritten::Replaced(text, parsed),
      // An edit that went back still sends the payload as the tree writes it.
      None if edited => Rewritten::Replaced(lock(&current).parsed.to_string(), parsed),
      None => Rewritten::Kept(parsed),
   }
}

/// `json` as text, like `to_string`, when `serde_json` can parse it back. It
/// refuses 128 levels of nesting, and an edit can nest a subtree that parsed
/// alone below one that brings it past that, while the next rollback has to
/// parse the accepted text.
fn written(json: &Json) -> Option<String> {
   use std::io::{
      self,
      Write,
   };

   struct Nesting<'a> {
      depth:   usize,
      deepest: &'a mut usize,
   }
   impl Nesting<'_> {
      fn open<W: ?Sized + Write>(&mut self, out: &mut W, mark: &[u8]) -> io::Result<()> {
         self.depth += 1;
         *self.deepest = (*self.deepest).max(self.depth);
         out.write_all(mark)
      }
      fn close<W: ?Sized + Write>(&mut self, out: &mut W, mark: &[u8]) -> io::Result<()> {
         self.depth -= 1;
         out.write_all(mark)
      }
   }
   impl serde_json::ser::Formatter for Nesting<'_> {
      fn begin_array<W: ?Sized + Write>(&mut self, out: &mut W) -> io::Result<()> {
         self.open(out, b"[")
      }
      fn end_array<W: ?Sized + Write>(&mut self, out: &mut W) -> io::Result<()> {
         self.close(out, b"]")
      }
      fn begin_object<W: ?Sized + Write>(&mut self, out: &mut W) -> io::Result<()> {
         self.open(out, b"{")
      }
      fn end_object<W: ?Sized + Write>(&mut self, out: &mut W) -> io::Result<()> {
         self.close(out, b"}")
      }
   }
   let mut text = Vec::new();
   let mut deepest = 0;
   let nesting = Nesting {
      depth:   0,
      deepest: &mut deepest,
   };
   serde::Serialize::serialize(
      json,
      &mut serde_json::Serializer::with_formatter(&mut text, nesting),
   )
   .ok()?;
   (deepest < 128).then_some(())?;
   String::from_utf8(text).ok()
}

/// Runs the observers of `json`, reusing the tree [`before`] left for it.
pub fn after(event: EventId, name: &str, json: &str, parsed: Option<Parsed>) {
   if !hooked(event, false) {
      return;
   }
   let current = if let Some(Parsed(current)) = parsed {
      current
   } else {
      let Ok(parsed) = serde_json::from_str::<Json>(json) else {
         return;
      };
      Doc::shared(parsed)
   };
   let store = crate::gateway::handling_store();
   let hooks = hooks_for(event, false, &lock(&current).parsed);
   for (session, tag) in hooks {
      let Some(session) = session.upgrade() else {
         continue;
      };
      let lease = Lease::new(&current, false);
      let name = name.to_owned();
      session.run(Box::new(move |accessor, exports| {
         Box::pin(async move {
            let Some(handler) = exports.gateway.as_ref() else {
               return Ok(());
            };
            let payload = accessor.with(|mut access| {
               access.get().table.push(Payload {
                  lease: lease.clone(),
                  name,
                  store,
               })
            })?;
            let borrowed = Resource::new_borrow(payload.rep());
            let outcome = handler.call_on_event(accessor, tag, borrowed).await;
            accessor.with(|mut access| access.get().table.delete(payload))?;
            lease.end();
            outcome
         })
      }));
   }
}

struct Outgoing {
   id:      u64,
   session: Weak<Session>,
   tag:     u32,
}

static SENDS: Mutex<Vec<Outgoing>> = Mutex::new(Vec::new());

pub struct SendHook {
   id: u64,
}

impl Drop for SendHook {
   fn drop(&mut self) {
      lock(&SENDS).retain(|send| send.id != self.id);
   }
}

/// A message [`crate::local`] added for a plugin, deleted as the plugin drops it.
pub struct LocalMessage {
   target:  Destination,
   channel: String,
   id:      String,
}

impl Drop for LocalMessage {
   fn drop(&mut self) {
      let _ = crate::local::delete_for(&self.channel, &self.id, Some(self.target));
   }
}

impl messages::Host for Guest {
   fn hook_send(&mut self, tag: u32) -> wasmtime::Result<Resource<SendHook>> {
      let id = next_id();
      lock(&SENDS).push(Outgoing {
         id,
         session: self.session.clone(),
         tag,
      });
      Ok(self.table.push(SendHook { id })?)
   }

   fn hook_emoji_picks(&mut self, tag: u32) -> wasmtime::Result<Resource<PickHook>> {
      self.hook_picks(Picker::Emoji, tag)
   }

   fn hook_sticker_picks(&mut self, tag: u32) -> wasmtime::Result<Resource<PickHook>> {
      self.hook_picks(Picker::Sticker, tag)
   }

   fn is_preview(&mut self) -> bool {
      PREVIEWING.get()
   }

   fn composer_text(&mut self) -> Option<String> {
      if self.blocking {
         return None;
      }
      crate::platform()?.composer_text()
   }

   fn show_local(
      &mut self,
      place: Place,
      text: String,
      author: String,
   ) -> wasmtime::Result<Option<Resource<LocalMessage>>> {
      let Some(channel) = place.channel.map(|id| id.to_string()) else {
         return Ok(None);
      };
      let Some((front, platform)) = crate::account::current_user().zip(crate::platform()) else {
         return Ok(None);
      };
      // A composer has no source event, so the account in front names the
      // store.
      let target = Destination {
         front,
         store: None,
         behind: false,
      };
      if !target.active() || !platform.composes_as(front) {
         return Ok(None);
      }
      let guild = place.guild.map(|id| id.to_string());
      let embeds = RawValue::from_string("[]".to_owned())?;
      let options = crate::local::Options {
         author:   &author,
         guild_id: guild.as_deref(),
         embeds:   &embeds,
      };
      let Some(id) = crate::local::add_for(&channel, &text, &options, Some(target)) else {
         return Ok(None);
      };
      Ok(Some(self.table.push(LocalMessage {
         target: Destination {
            behind: true,
            ..target
         },
         channel,
         id,
      })?))
   }
}

impl<T: Send> messages::HostWithStore<T> for HasSelf<Guest> {
   async fn sent_as(accessor: &Accessor<T, Self>, place: Place, text: String) -> Option<String> {
      if accessor.with(|mut access| access.get().blocking) {
         return None;
      }
      let channel = place.channel?.to_string();
      off_thread(&owner(accessor), move || rehearse_send(&channel, text))
         .await
         .flatten()
   }
}

thread_local! {
   // Blocking send and request hooks run on the calling thread.
   #[cfg_attr(target_os = "android", allow(
      clippy::missing_const_for_thread_local,
      reason = "Android Clippy flags the already const thread-local initializer"
   ))]
   static PREVIEWING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// What `text` sent in `channel` goes out as: past the send hooks, then as
/// the message Discord would post past the request hooks. Blocks on each
/// plugin with a hook, so call it off Discord's UI threads.
#[must_use]
pub fn rehearse_send(channel: &str, text: String) -> Option<String> {
   PREVIEWING.set(true);
   let result = preview_body(channel, text);
   PREVIEWING.set(false);
   result
}

fn preview_body(channel: &str, mut text: String) -> Option<String> {
   #[derive(serde::Serialize)]
   struct Draft<'a> {
      content: &'a str,
      nonce:   String,
      tts:     bool,
      flags:   u32,
   }
   #[derive(serde::Deserialize)]
   struct Posted {
      content: String,
   }
   if let Some(engine) = crate::engine() {
      text = engine.with(|ctx| crate::js::messages::intercept_text(&ctx, channel, text))?;
   }
   let text = on_send(text, Some(channel))?;
   let draft = serde_json::to_vec(&Draft {
      content: &text,
      nonce:   next_id().to_string(),
      tts:     false,
      flags:   0,
   })
   .ok()?;
   let path = format!("/channels/{channel}/messages");
   let posted = crate::discord::rehearse_request(&path, draft)?;
   Some(serde_json::from_slice::<Posted>(&posted).ok()?.content)
}

impl messages::HostLocalMessage for Guest {
   fn drop(&mut self, message: Resource<LocalMessage>) -> wasmtime::Result<()> {
      self.table.delete(message)?;
      Ok(())
   }
}

impl messages::HostSendHook for Guest {
   fn drop(&mut self, hook: Resource<SendHook>) -> wasmtime::Result<()> {
      self.table.delete(hook)?;
      Ok(())
   }
}

/// Whether any wasm plugin intercepts sends.
#[must_use]
pub fn intercepts_sends() -> bool {
   !lock(&SENDS).is_empty()
}

/// `text` after every wasm send hook, or `None` when one drops the send.
#[must_use]
pub fn on_send(text: String, channel: Option<&str>) -> Option<String> {
   let sends = lock(&SENDS)
      .iter()
      .map(|send| (send.session.clone(), send.tag))
      .collect::<Vec<_>>();
   let place = Place {
      channel: channel.and_then(|channel| channel.parse().ok()),
      guild:   None,
   };
   let mut current = text;
   for (session, tag) in sends {
      let Some(session) = session.upgrade() else {
         continue;
      };
      let input = current.clone();
      let verdict = session.blocking("message send", async |accessor, exports| {
         let Some(handler) = exports.messages.as_ref() else {
            return Ok(SendVerdict::Keep);
         };
         handler.call_on_send(accessor, tag, input, place).await
      });
      match verdict {
         Some(SendVerdict::Drop) => return None,
         Some(SendVerdict::Replace(text)) => {
            let (before, after) = (Links::scan(&current), Links::scan(&text));
            if let Some(host) = session.shared.permissions.added(&before, &after, |_| false) {
               log::warn!("[{}] dropped a send rewrite adding {host:?}", session.shared.name);
               continue;
            }
            current = text;
         },
         Some(SendVerdict::Keep) | None => {},
      }
   }
   Some(current)
}

pub struct GatewaySendHook {
   id: u64,
}

impl Drop for GatewaySendHook {
   fn drop(&mut self) {
      crate::gateway::unregister_send_hook(self.id);
   }
}

impl gateway_send::Host for Guest {
   fn intercept(
      &mut self,
      tag: u32,
      op: u32,
   ) -> wasmtime::Result<Result<Resource<GatewaySendHook>, gateway_send::SendError>> {
      let handler = SendHandler::Wasm {
         session: self.session.clone(),
         tag,
      };
      let Some(id) = crate::gateway::register_send_hook(&self.plugin.name, op, handler) else {
         return Ok(Err(gateway_send::SendError::Refused));
      };
      Ok(Ok(self.table.push(GatewaySendHook { id })?))
   }
}

impl gateway_send::HostSendHook for Guest {
   fn drop(&mut self, hook: Resource<GatewaySendHook>) -> wasmtime::Result<()> {
      self.table.delete(hook)?;
      Ok(())
   }
}

/// Runs the wasm send hooks `hooks` in turn on `frame`, a gateway frame with
/// opcode `op` the client is about to send, each on the `d` the ones before it
/// left. A gone, busy or trapped store keeps the frame.
#[must_use]
pub(crate) fn intercept_gateway_send(hooks: &[WasmSend], op: u32, frame: &str) -> SendAction {
   let Ok(mut fields) = serde_json::from_str::<BTreeMap<String, Box<RawValue>>>(frame) else {
      return SendAction::Pass;
   };
   let mut changed = false;
   for hook in hooks {
      let Some(session) = hook.session.upgrade() else {
         continue;
      };
      if !crate::gateway::send_hook_registered(hook.id) {
         continue;
      }
      let d = fields.get("d").map_or("null", |d| d.get()).to_owned();
      let verdict = session.blocking("gateway send", async |accessor, exports| {
         let Some(handler) = exports.gateway_send.as_ref() else {
            return Ok(FrameVerdict::Keep);
         };
         handler.call_on_send(accessor, hook.tag, op, d).await
      });
      match verdict {
         Some(FrameVerdict::Drop) => return SendAction::Drop,
         Some(FrameVerdict::Replace(d)) => {
            let Ok(d) = RawValue::from_string(d) else {
               log::warn!("[{}] a gateway send hook's `d` is not JSON, frame kept", hook.plugin);
               continue;
            };
            changed |= fields.get("d").is_none_or(|current| current.get() != d.get());
            fields.insert("d".to_owned(), d);
         },
         Some(FrameVerdict::Keep) | None => {},
      }
   }
   if !changed {
      return SendAction::Pass;
   }
   serde_json::to_string(&fields).map_or(SendAction::Pass, SendAction::Replace)
}

struct Watch {
   id:       u64,
   session:  Weak<Session>,
   tag:      u32,
   writes:   bool,
   endpoint: discord::Endpoint,
}

static WATCHES: Mutex<Vec<Watch>> = Mutex::new(Vec::new());

pub struct Interceptor {
   id:       u64,
   requests: bool,
}

impl Drop for Interceptor {
   fn drop(&mut self) {
      lock(&WATCHES).retain(|watch| watch.id != self.id);
      if self.requests {
         crate::discord::remove_request_hook(self.id);
      } else {
         crate::discord::remove_response_hook(self.id);
      }
   }
}

const fn method_name(method: discord::Method) -> &'static str {
   match method {
      discord::Method::Get => "GET",
      discord::Method::Post => "POST",
      discord::Method::Put => "PUT",
      discord::Method::Patch => "PATCH",
      discord::Method::Delete => "DELETE",
   }
}

fn method_of(name: &str) -> Option<discord::Method> {
   match name.to_ascii_uppercase().as_str() {
      "GET" => Some(discord::Method::Get),
      "POST" => Some(discord::Method::Post),
      "PUT" => Some(discord::Method::Put),
      "PATCH" => Some(discord::Method::Patch),
      "DELETE" => Some(discord::Method::Delete),
      _ => None,
   }
}

impl Guest {
   fn watch(
      &mut self,
      tag: u32,
      route: discord::Route,
      requests: bool,
      writes: bool,
   ) -> wasmtime::Result<Resource<Interceptor>> {
      let id = next_id();
      let permissions = Arc::clone(&self.plugin.permissions);
      match endpoint::filter(route.method.map(method_name), &route.endpoint) {
         Some(filter) if requests => {
            crate::discord::add_request_hook(id, self.plugin.name.clone(), filter, permissions);
         },
         Some(filter) => {
            let needs = if writes {
               Permission::DiscordWrite
            } else {
               Permission::DiscordRead
            };
            crate::discord::add_response_hook(
               id,
               self.plugin.name.clone(),
               filter,
               permissions,
               needs,
            );
         },
         None => {
            log::info!("[{}] no endpoint {:?} in this build", self.plugin.name, route.endpoint);
         },
      }
      lock(&WATCHES).push(Watch {
         id,
         session: self.session.clone(),
         tag,
         writes,
         endpoint: route.endpoint,
      });
      Ok(self.table.push(Interceptor { id, requests })?)
   }
}

impl discord::Host for Guest {
   fn observe(
      &mut self,
      tag: u32,
      route: discord::Route,
   ) -> wasmtime::Result<Resource<Interceptor>> {
      self.watch(tag, route, false, false)
   }

   fn last_share(&mut self) -> Option<discord::Share> {
      let share = crate::platform()?.last_share()?;
      Some(discord::Share {
         source: share.source,
         sound:  share.sound,
      })
   }

   fn signed_in(&mut self) -> Vec<u64> {
      crate::platform().map_or_default(crate::Platform::signed_in)
   }
}

fn share_source(source: crate::ShareSource) -> discord::ShareSource {
   discord::ShareSource {
      id:   source.id,
      name: source.name,
   }
}

impl discord::HostInterceptor for Guest {
   fn drop(&mut self, interceptor: Resource<Interceptor>) -> wasmtime::Result<()> {
      self.table.delete(interceptor)?;
      Ok(())
   }
}

impl discord_write::Host for Guest {
   fn intercept_requests(
      &mut self,
      tag: u32,
      route: discord::Route,
   ) -> wasmtime::Result<Resource<Interceptor>> {
      self.watch(tag, route, true, true)
   }

   fn intercept_responses(
      &mut self,
      tag: u32,
      route: discord::Route,
   ) -> wasmtime::Result<Resource<Interceptor>> {
      self.watch(tag, route, false, true)
   }

   fn hold_request(&mut self, token: u64) -> bool {
      if matches!(self.hold, HoldAsk::Closed) {
         return false;
      }
      if let HoldAsk::Asked(before) = self.hold
         && let Some(held) = take_held(&mut lock(&HELD), &self.session, before)
      {
         held.let_go();
      }
      self.hold = HoldAsk::Asked(token);
      true
   }

   fn release_request(&mut self, token: u64, body: Option<String>) {
      let held = take_held(&mut lock(&HELD), &self.session, token);
      if matches!(self.hold, HoldAsk::Asked(asked) if asked == token) {
         // Let go of in the `on-request` that held it, before it is kept. A
         // request the token held before goes too, as when it is held again.
         self.hold = HoldAsk::Released(body);
         if let Some(held) = held {
            held.let_go();
         }
         return;
      }
      let Some(held) = held else {
         return;
      };
      match body {
         Some(text) if adds_foreign(&self.plugin, &held.body, &text) => {
            log::warn!(
               "[{}] released a request adding a foreign host, sent as it was",
               self.plugin.name
            );
            held.let_go();
         },
         Some(text) => held.verdict.settle(RequestAction::Replace(text.into_bytes())),
         None => held.let_go(),
      }
   }
}

/// Whether the `on-request` running now may hold its request, the token the
/// plugin held it under, and the body it let go of it with before returning.
pub enum HoldAsk {
   Closed,
   Open,
   Asked(u64),
   Released(Option<String>),
}

/// A request a plugin's `on-request` held back, until it calls
/// `release-request` with `token`.
struct HeldRequest {
   /// The session that held it, the only one that may let go of it.
   session: Weak<Session>,
   token:   u64,
   /// The body as the hooks before the holding one left it.
   body:    Vec<u8>,
   /// Whether those hooks changed it.
   changed: bool,
   verdict: Arc<crate::discord::Verdict>,
}

impl HeldRequest {
   /// Sends the request as the hooks before the holding one left it.
   fn let_go(self) {
      self.verdict.settle(if self.changed {
         RequestAction::Replace(self.body)
      } else {
         RequestAction::Pass
      });
   }
}

static HELD: Mutex<Vec<HeldRequest>> = Mutex::new(Vec::new());

/// The request `session` holds under `token`, out of `held`.
fn take_held(held: &mut Vec<HeldRequest>, session: &Weak<Session>, token: u64) -> Option<HeldRequest> {
   let index = held
      .iter()
      .position(|held| held.session.ptr_eq(session) && held.token == token)?;
   Some(held.remove(index))
}

/// Drops the held requests nothing waits on anymore, and their bodies with
/// them.
pub(crate) fn forget_ended() {
   lock(&HELD).retain(|held| held.verdict.waiting());
}

/// Keeps the request `session` holds under `token` for `release-request`, and
/// gives the verdict letting go of it settles. `body` is the request as the
/// hooks before the holding one left it, `changed` when they edited it.
fn keep_held(
   session: &Arc<Session>,
   token: u64,
   body: &[u8],
   changed: bool,
) -> Arc<crate::discord::Verdict> {
   let verdict = Arc::new(crate::discord::Verdict::expiring_as(if changed {
      RequestAction::Replace(body.to_vec())
   } else {
      RequestAction::Pass
   }));
   let owner = Arc::downgrade(session);
   let mut held = lock(&HELD);
   // A token held again lets go of the request it held before.
   if let Some(before) = take_held(&mut held, &owner, token) {
      before.let_go();
   }
   if held.len() >= MAX_HELD {
      held.remove(0).let_go();
   }
   held.push(HeldRequest {
      session: owner,
      token,
      body: body.to_vec(),
      changed,
      verdict: Arc::clone(&verdict),
   });
   drop(held);
   verdict
}

/// How the `on-request` that just returned left its hold on the request.
enum Hold {
   None,
   /// Held until the plugin lets go of it, which settles the verdict.
   Kept(Arc<crate::discord::Verdict>),
   /// Held and let go of before returning, with the body to send if any.
   Released(Option<String>),
}
/// Held requests kept at most, the oldest let go first.
const MAX_HELD: usize = 64;

/// What the wasm request hooks made of a request: an action now, or a hold
/// until the plugin releases it.
pub enum Intercepted {
   Now(RequestAction),
   Held(Arc<crate::discord::Verdict>),
}

/// The plugin whose store `accessor` reaches.
pub(crate) fn owner<T>(accessor: &Accessor<T, HasSelf<Guest>>) -> Arc<Shared> {
   accessor.with(|mut access| Arc::clone(&access.get().plugin))
}

async fn api(
   plugin: &Arc<Shared>,
   user: Option<u64>,
   method: &'static str,
   path: String,
   body: Option<String>,
) -> Result<discord::Response, discord::RequestError> {
   if !path.starts_with('/') {
      return Err(discord::RequestError::BadPath);
   }
   let sent = off_thread(plugin, move || {
      let platform = crate::platform().ok_or(discord::RequestError::NoSessionYet)?;
      let headers = body
         .is_some()
         .then(|| ("Content-Type".to_owned(), "application/json".to_owned()))
         .into_iter()
         .collect();
      let body = body.map_or_default(String::into_bytes);
      match user {
         Some(user) => platform.discord_as(user, method, &path, headers, body),
         None => platform.discord(method, &path, headers, body),
      }
         .map_err(|err| {
            match err {
               crate::discord::DiscordError::NoSession => discord::RequestError::NoSessionYet,
               crate::discord::DiscordError::Path { .. } => discord::RequestError::BadPath,
               _ => discord::RequestError::Network,
            }
         })
   })
   .await
   .ok_or(discord::RequestError::Network)??;
   let body = String::from_utf8_lossy(&sent.body).into_owned();
   // Not an error reply, which quotes back whatever the plugin sent, and not a
   // write's.
   if method == "GET" && (200..300).contains(&sent.status) {
      remember(&Links::scan(&body));
   }
   Ok(discord::Response {
      status: u16::try_from(sent.status).unwrap_or(0),
      body,
   })
}

impl From<crate::favorites::FavoritesError> for discord::FavoritesError {
   fn from(err: crate::favorites::FavoritesError) -> Self {
      match err {
         crate::favorites::FavoritesError::NoSession => Self::NoSessionYet,
         crate::favorites::FavoritesError::Network => Self::Network,
         crate::favorites::FavoritesError::Unreadable => Self::Unreadable,
      }
   }
}

impl<T: Send> discord::HostWithStore<T> for HasSelf<Guest> {
   async fn get(
      accessor: &Accessor<T, Self>,
      path: String,
   ) -> Result<discord::Response, discord::RequestError> {
      api(&owner(accessor), None, "GET", path, None).await
   }

   async fn get_as(
      accessor: &Accessor<T, Self>,
      user: u64,
      path: String,
   ) -> Result<discord::Response, discord::RequestError> {
      api(&owner(accessor), Some(user), "GET", path, None).await
   }

   async fn favorite_gifs(
      accessor: &Accessor<T, Self>,
   ) -> Result<Vec<discord::FavoriteGif>, discord::FavoritesError> {
      off_thread(&owner(accessor), || {
         let gifs = crate::favorites::favorite_gifs()?;
         Ok(gifs
            .into_iter()
            .map(|gif| {
               discord::FavoriteGif {
                  url:    gif.url,
                  src:    gif.src,
                  width:  gif.width,
                  height: gif.height,
               }
            })
            .collect())
      })
      .await
      .ok_or(discord::FavoritesError::Network)?
   }

   async fn share_sources(accessor: &Accessor<T, Self>) -> Result<discord::GoLiveSources, String> {
      off_thread(&owner(accessor), || {
         let sources = crate::platform()
            .ok_or(crate::discord::DiscordError::NotStarted)
            .and_then(crate::Platform::share_sources)
            .map_err(|err| err.to_string())?;
         Ok(discord::GoLiveSources {
            screens:      sources.screens.into_iter().map(share_source).collect(),
            cameras:      sources.cameras.into_iter().map(share_source).collect(),
            front_window: sources.front_window.map(share_source),
         })
      })
      .await
      .ok_or("no thread")?
   }
}

async fn voice_action<T: Send>(
   accessor: &Accessor<T, HasSelf<Guest>>,
   name: &str,
   run: impl FnOnce(&dyn crate::Platform) -> Result<(), crate::discord::DiscordError> + Send + 'static,
) -> Result<(), String> {
   // A blocking hook holds up the UI thread the action runs on.
   if accessor.with(|mut access| access.get().blocking) {
      return Err(format!("{name} can't run from a blocking hook"));
   }
   off_thread(&owner(accessor), move || {
      crate::platform()
         .ok_or(crate::discord::DiscordError::NotStarted)
         .and_then(run)
         .map_err(|err| err.to_string())
   })
   .await
   .ok_or("no thread")?
}

const fn write_method(method: discord_write::WriteMethod) -> &'static str {
   match method {
      discord_write::WriteMethod::Post => "POST",
      discord_write::WriteMethod::Put => "PUT",
      discord_write::WriteMethod::Patch => "PATCH",
      discord_write::WriteMethod::Delete => "DELETE",
   }
}

impl<T: Send> discord_write::HostWithStore<T> for HasSelf<Guest> {
   async fn send(
      accessor: &Accessor<T, Self>,
      request: discord_write::Write,
   ) -> Result<discord::Response, discord::RequestError> {
      let method = write_method(request.method);
      api(&owner(accessor), None, method, request.path, request.body).await
   }

   async fn send_as(
      accessor: &Accessor<T, Self>,
      user: u64,
      request: discord_write::Write,
   ) -> Result<discord::Response, discord::RequestError> {
      api(&owner(accessor), Some(user), write_method(request.method), request.path, request.body)
         .await
   }

   #[expect(clippy::unused_async_trait_impl, reason = "the generated trait declares it async")]
   async fn command(
      _accessor: &Accessor<T, Self>,
      name: String,
      _args: String,
   ) -> Result<String, String> {
      Err(format!("Discord has no {name} command anymore"))
   }

   async fn mark_read(accessor: &Accessor<T, Self>, guilds: Vec<u64>) -> Result<(), String> {
      off_thread(&owner(accessor), move || {
         crate::platform()
            .ok_or(crate::discord::DiscordError::NotStarted)
            .and_then(|platform| platform.mark_read(&guilds))
            .map_err(|err| err.to_string())
      })
      .await
      .ok_or("no thread")?
   }

   async fn set_game_activity(
      accessor: &Accessor<T, Self>,
      shown: bool,
   ) -> Result<(), String> {
      off_thread(&owner(accessor), move || {
         crate::platform()
            .ok_or(crate::discord::DiscordError::NotStarted)
            .and_then(|platform| platform.set_game_activity(shown))
            .map_err(|err| err.to_string())
      })
      .await
      .ok_or("no thread")?
   }

   async fn set_account_switch(
      accessor: &Accessor<T, Self>,
      key: String,
      on: bool,
   ) -> Result<(), String> {
      off_thread(&owner(accessor), move || {
         crate::platform()
            .ok_or(crate::discord::DiscordError::NotStarted)
            .and_then(|platform| platform.set_account_switch(&key, on))
            .map_err(|err| err.to_string())
      })
      .await
      .ok_or("no thread")?
   }

   async fn voice(
      accessor: &Accessor<T, Self>,
      action: discord_write::VoiceAction,
   ) -> Result<(), String> {
      let asked = match action {
         discord_write::VoiceAction::ToggleMute => crate::VoiceAction::ToggleMute,
         discord_write::VoiceAction::ToggleDeafen => crate::VoiceAction::ToggleDeafen,
         discord_write::VoiceAction::Leave => crate::VoiceAction::Leave,
      };
      voice_action(accessor, "voice", move |p| p.voice(asked)).await
   }

   async fn share_screen(
      accessor: &Accessor<T, Self>,
      source: String,
      sound: Option<bool>,
   ) -> Result<(), String> {
      voice_action(accessor, "share-screen", move |p| {
         p.share_screen(&source, sound)
      })
      .await
   }

   async fn stop_stream(accessor: &Accessor<T, Self>, key: String) -> Result<(), String> {
      voice_action(accessor, "stop-stream", move |p| p.stop_stream(&key)).await
   }

   async fn authorize(
      accessor: &Accessor<T, Self>,
      client_id: u64,
      redirect_uri: String,
      scopes: Vec<String>,
   ) -> Result<String, String> {
      let request = Authorization {
         client_id: client_id.to_string(),
         redirect_uri,
         scopes,
         response_type: "code".to_owned(),
      };
      off_thread(&owner(accessor), move || {
         crate::discord::authorize(&request).map_err(|err| err.to_string())
      })
      .await
      .ok_or("no thread")?
   }
}

/// A body as a document the hooks share.
#[derive(Clone)]
struct BodyDoc {
   doc:     Arc<Mutex<Doc>>,
   /// Whether the body was JSON; when not, `doc` holds null.
   is_json: bool,
}

/// `bytes` as a document.
fn parse_body(bytes: &[u8]) -> BodyDoc {
   let parsed = std::str::from_utf8(bytes)
      .ok()
      .and_then(|text| serde_json::from_str::<Json>(text).ok());
   BodyDoc {
      is_json: parsed.is_some(),
      doc:     Doc::shared(parsed.unwrap_or(Json::Null)),
   }
}

/// A body as the guests see it: parsed when it is JSON, with its bytes.
fn body_of(bytes: Arc<Vec<u8>>, writable: bool) -> (Lease, Body) {
   let BodyDoc { doc, is_json } = parse_body(&bytes);
   let lease = Lease::new(&doc, writable);
   let body = Body {
      root: lease.root(),
      bytes,
      json: is_json,
   };
   (lease, body)
}

/// The body after a handler's edits, when it made any.
fn edited(lease: &Lease) -> Option<String> {
   let doc = lock(lease.doc());
   doc.changed.then(|| doc.parsed.to_string())
}

/// Whether `after` adds a host `plugin` has no grant for to `before`.
fn adds_foreign(plugin: &Shared, before: &[u8], after: &str) -> bool {
   let (before, after) = (
      Links::scan(&String::from_utf8_lossy(before)),
      Links::scan(after),
   );
   plugin.permissions.added(&before, &after, |_| false).is_some()
}

/// Runs the wasm request interceptors among `matched` on a request the client
/// is about to send.
#[must_use]
pub fn intercept_request(matched: &[u64], method: &str, path: &str, body: &[u8]) -> RequestAction {
   match intercept_request_holding(matched, method, path, body, false) {
      Intercepted::Now(action) => action,
      Intercepted::Held(_) => RequestAction::Pass,
   }
}

/// [`intercept_request`], letting a plugin hold the request back when
/// `can_hold`, which only a caller that can wait on the verdict passes. A held
/// request skips the hooks after the one holding it.
#[must_use]
pub fn intercept_request_holding(
   matched: &[u64],
   method: &str,
   path: &str,
   body: &[u8],
   can_hold: bool,
) -> Intercepted {
   use crate::wasm::bindings::exports::sunbird::plugin::discord_write_handler::RequestVerdict;
   if crate::discord::private(path) {
      return Intercepted::Now(RequestAction::Pass);
   }
   let Some(method_enum) = method_of(method) else {
      return Intercepted::Now(RequestAction::Pass);
   };
   let watches = lock(&WATCHES)
      .iter()
      .filter(|watch| {
         matched.contains(&watch.id) && watch.writes && endpoint::is(&watch.endpoint, path)
      })
      .map(|watch| (watch.session.clone(), watch.tag))
      .collect::<Vec<_>>();
   let mut current = body.to_vec();
   let mut changed = false;
   for (session, tag) in watches {
      let Some(session) = session.upgrade() else {
         continue;
      };
      let request = endpoint::request(method_enum, path);
      let (lease, body) = body_of(Arc::new(current.clone()), true);
      let verdict = session.blocking("HTTP request", async |accessor, exports| {
         let Some(handler) = exports.discord_write.as_ref() else {
            return Ok((RequestVerdict::Keep, Hold::None));
         };
         let body = accessor.with(|mut access| {
            let guest = access.get();
            guest.hold = if can_hold { HoldAsk::Open } else { HoldAsk::Closed };
            guest.table.push(body)
         })?;
         let borrowed = Resource::new_borrow(body.rep());
         let verdict = handler
            .call_on_request(accessor, tag, request, borrowed)
            .await;
         let keeps = matches!(verdict, Ok(RequestVerdict::Keep));
         let hold = accessor.with(|mut access| {
            let guest = access.get();
            let asked = std::mem::replace(&mut guest.hold, HoldAsk::Closed);
            guest.table.delete(body).map(|_| match asked {
               // Kept before the store is free for the plugin's tasks, so a
               // `release-request` from one of them finds the request.
               HoldAsk::Asked(token) if keeps => {
                  Hold::Kept(keep_held(&session, token, &current, changed))
               },
               HoldAsk::Released(body)
                  if matches!(verdict, Ok(RequestVerdict::Keep | RequestVerdict::Replace(_))) =>
               {
                  Hold::Released(body)
               },
               _ => Hold::None,
            })
         })?;
         verdict.map(|verdict| (verdict, hold))
      });
      lease.end();
      let verdict = match verdict {
         Some((_, Hold::Kept(verdict))) => return Intercepted::Held(verdict),
         // Let go of as a later release would: the hooks after this one are
         // not asked, and without a body it goes as the earlier ones left it.
         Some((_, Hold::Released(body))) => {
            let body = body.filter(|text| {
               let foreign = adds_foreign(&session.shared, &current, text);
               if foreign {
                  log::warn!(
                     "[{}] released a request adding a foreign host, sent as it was",
                     session.shared.name
                  );
               }
               !foreign
            });
            return Intercepted::Now(match body {
               Some(text) => RequestAction::Replace(text.into_bytes()),
               None if changed => RequestAction::Replace(current),
               None => RequestAction::Pass,
            });
         },
         Some((verdict, Hold::None)) => Some(verdict),
         None => None,
      };
      let text = match verdict {
         Some(RequestVerdict::Drop) => return Intercepted::Now(RequestAction::Drop),
         Some(RequestVerdict::Replace(text)) => text,
         Some(RequestVerdict::Keep) => {
            let Some(text) = edited(&lease) else {
               continue;
            };
            text
         },
         None => continue,
      };
      if adds_foreign(&session.shared, &current, &text) {
         log::warn!("[{}] dropped a request rewrite adding a foreign host", session.shared.name);
         continue;
      }
      current = text.into_bytes();
      changed = true;
   }
   Intercepted::Now(if changed {
      RequestAction::Replace(current)
   } else {
      RequestAction::Pass
   })
}

/// A response as the hooks so far left it, parsed once for all of them.
struct Draft {
   status:  i32,
   bytes:   Arc<Vec<u8>>,
   /// `bytes` parsed, once a hook needed them.
   doc:     Option<BodyDoc>,
   vouched: Vouched,
}

impl Draft {
   fn new(status: i32, body: Vec<u8>) -> Self {
      Self {
         status,
         bytes: Arc::new(body),
         doc: None,
         vouched: Vouched::default(),
      }
   }

   /// The document the next hook sees.
   fn doc(&mut self, writes: bool) -> BodyDoc {
      let body = self.doc.get_or_insert_with(|| parse_body(&self.bytes));
      // Even a finished writer can retain a readable entity in its resource table.
      if writes && Arc::get_mut(&mut body.doc).is_none() {
         let snapshot = lock(&body.doc).parsed.clone();
         body.doc = Doc::shared(snapshot);
      }
      body.clone()
   }

   fn added_host(&mut self, permissions: &Permissions, text: &str) -> Option<UrlHost> {
      self.vouched.added(
         permissions,
         || Links::scan(&String::from_utf8_lossy(&self.bytes)),
         text,
      )
   }
}

/// Runs the wasm response hooks among `matched`, in order, and returns the
/// response the client sees.
#[must_use]
pub fn intercept_response(
   matched: &[u64],
   method: &str,
   path: &str,
   status: i32,
   body: Vec<u8>,
) -> (i32, Vec<u8>) {
   let Some(method_enum) = method_of(method) else {
      return (status, body);
   };
   if crate::discord::private(path) {
      return (status, body);
   }
   let watches = lock(&WATCHES)
      .iter()
      .filter(|watch| matched.contains(&watch.id) && endpoint::is(&watch.endpoint, path))
      .map(|watch| (watch.session.clone(), watch.tag, watch.writes))
      .collect::<Vec<_>>();
   let mut draft = Draft::new(status, body);
   for (session, tag, writes) in watches {
      let Some(session) = session.upgrade() else {
         continue;
      };
      let request = endpoint::request(method_enum, path);
      let code = u16::try_from(draft.status).unwrap_or(0);
      let BodyDoc { doc, is_json } = draft.doc(writes);
      // Observers can't edit, so only a writer clears the mark, and an
      // observer still reading doesn't hold up the next hook.
      if writes {
         lock(&doc).changed = false;
      }
      let lease = Lease::new(&doc, writes);
      let view = Body {
         root: lease.root(),
         bytes: Arc::clone(&draft.bytes),
         json: is_json,
      };
      let held = lease.clone();
      let (tx, rx) = mpsc::channel::<Option<discord::Response>>();
      session.run(Box::new(move |accessor, exports| {
         Box::pin(async move {
            let view = accessor.with(|mut access| access.get().table.push(view))?;
            let borrowed = Resource::new_borrow(view.rep());
            let replaced = if writes {
               match exports.discord_write.as_ref() {
                  Some(handler) => {
                     handler
                        .call_on_response(accessor, tag, request, code, borrowed)
                        .await?
                  },
                  None => None,
               }
            } else {
               if let Some(handler) = exports.discord.as_ref() {
                  handler
                     .call_on_response(accessor, tag, request, code, borrowed)
                     .await?;
               }
               None
            };
            accessor.with(|mut access| access.get().table.delete(view))?;
            held.end();
            let _ = tx.send(replaced);
            Ok(())
         })
      }));
      if !writes {
         continue;
      }
      let replaced = rx.recv_timeout(crate::discord::TIMEOUT);
      // A handler that timed out may still run, and its edits stop here.
      lease.end();
      let Ok(replaced) = replaced else {
         // It may still read the tree, or hold its lock, so the next writer
         // gets one of its own without waiting on it.
         draft.doc = None;
         continue;
      };
      let changed = lock(&doc).changed;
      let (new_status, text, kept) = match replaced {
         Some(replaced) => (i32::from(replaced.status), replaced.body, false),
         None if !changed => continue,
         None => {
            let Some(text) = written(&lock(&doc).parsed) else {
               log::warn!("[{}] dropped a response rewrite nested too deep", session.shared.name);
               draft.doc = None;
               continue;
            };
            (draft.status, text, true)
         },
      };
      if draft.added_host(&session.shared.permissions, &text).is_some() {
         log::warn!("[{}] dropped a response rewrite adding a foreign host", session.shared.name);
         if changed {
            draft.doc = None;
         }
         continue;
      }
      if !kept {
         draft.doc = None;
      }
      draft.status = new_status;
      draft.bytes = Arc::new(text.into_bytes());
   }
   let bytes = Arc::try_unwrap(draft.bytes).unwrap_or_else(|shared| (*shared).clone());
   (draft.status, bytes)
}

impl From<crate::store::Cell> for stores::Cell {
   fn from(cell: crate::store::Cell) -> Self {
      use crate::store::Cell;
      match cell {
         Cell::Null => Self::Null,
         Cell::Integer(value) => Self::Integer(value),
         Cell::Float(value) => Self::Real(value),
         Cell::Text(text) => Self::Text(text),
         Cell::Blob(bytes) => Self::Blob(bytes),
      }
   }
}

impl stores::Host for Guest {
   fn drawn_message(&mut self, id: u64) -> Option<Resource<Entity>> {
      let drawn = crate::platform()?.drawn_message(id)?;
      let message = serde_json::from_str::<Json>(&drawn).ok()?;
      self
         .table
         .push(Lease::new(&Doc::shared(message), false).root())
         .ok()
   }
}

impl<T: Send> stores::HostWithStore<T> for HasSelf<Guest> {
   async fn sql(
      accessor: &Accessor<T, Self>,
      query: String,
      args: Vec<String>,
   ) -> Result<stores::Rows, String> {
      let files = crate::state().ok_or("the runtime has not started")?.files_dir();
      off_thread(&owner(accessor), move || {
         let found = crate::store::database(&files)
            .and_then(|database| crate::store::query(&database, &query, &args))
            .map_err(|err| err.to_string())?;
         Ok(stores::Rows {
            columns: found.columns,
            rows:    found
               .rows
               .into_iter()
               .map(|row| row.into_iter().map(stores::Cell::from).collect())
               .collect(),
         })
      })
      .await
      .ok_or("no thread")?
   }

   async fn find_message(accessor: &Accessor<T, Self>, id: u64) -> Option<Resource<Entity>> {
      if let Some(drawn) = accessor.with(|mut access| stores::Host::drawn_message(access.get(), id))
      {
         return Some(drawn);
      }
      let files = crate::state()?.files_dir();
      let message = off_thread(&owner(accessor), move || crate::store::message(&files, id))
         .await
         .flatten()?;
      let root = Lease::new(&Doc::shared(message), false).root();
      accessor.with(|mut access| access.get().table.push(root).ok())
   }

   async fn held(accessor: &Accessor<T, Self>, ids: Vec<u64>) -> Result<Vec<u64>, String> {
      const HELD_BATCH: usize = 1000;
      if ids.is_empty() {
         return Ok(Vec::new());
      }
      let files = crate::state()
         .ok_or("the runtime has not started")?
         .files_dir();
      let mut ids = ids;
      ids.sort_unstable();
      ids.dedup();
      // Each query names at most this many distinct ids and answers each at
      // most once, so it stays under the backend's row cap.
      let batches = ids
         .chunks(HELD_BATCH)
         .map(|batch| {
            let keys = batch
               .iter()
               .map(|id| format!("{id:020}"))
               .collect::<Vec<_>>();
            serde_json::to_string(&keys)
         })
         .collect::<Result<Vec<_>, _>>()
         .map_err(|err| err.to_string())?;
      off_thread(&owner(accessor), move || {
         let mut held = Vec::new();
         for cache in crate::store::caches(&files).map_err(|err| err.to_string())? {
            for keys in &batches {
               let found = crate::store::query(
                  &cache,
                  "SELECT DISTINCT substr(k, 22) FROM messages WHERE substr(k, 22) IN (SELECT \
                   value FROM json_each(?1))",
                  std::slice::from_ref(keys),
               )
               .map_err(|err| err.to_string())?;
               held.extend(found.rows.into_iter().filter_map(|row| {
                  match row.into_iter().next() {
                     Some(crate::store::Cell::Text(text)) => text.parse::<u64>().ok(),
                     _ => None,
                  }
               }));
            }
         }
         held.sort_unstable();
         held.dedup();
         Ok(held)
      })
      .await
      .ok_or("no thread")?
   }
}

impl http::Host for Guest {
   fn require_grant(&mut self) {}

   fn open_url(&mut self, url: String) -> Result<(), ui::UiError> {
      ui::Host::open_url(self, url)
   }
}

impl<T: Send> http::HostWithStore<T> for HasSelf<Guest> {
   async fn fetch(
      accessor: &Accessor<T, Self>,
      request: http::Request,
   ) -> Result<http::Response, http::FetchError> {
      Guest::plugin_fetch(accessor, request, None).await
   }

   async fn fetch_with_redirects(
      accessor: &Accessor<T, Self>,
      request: http::Request,
      hosts: Vec<String>,
   ) -> Result<http::Response, http::FetchError> {
      Guest::plugin_fetch(accessor, request, Some(hosts)).await
   }
}

impl Guest {
   async fn plugin_fetch<T: Send>(
      accessor: &Accessor<T, HasSelf<Self>>,
      request: http::Request,
      hosts: Option<Vec<String>>,
   ) -> Result<http::Response, http::FetchError> {
      let plugin = owner(accessor);
      let permissions = Arc::clone(&plugin.permissions);
      if !permissions.fetch(&request.url) {
         return Err(http::FetchError::BadUrl);
      }
      let method = match request.method {
         http::Method::Get => "GET",
         http::Method::Head => "HEAD",
         http::Method::Post => "POST",
         http::Method::Put => "PUT",
         http::Method::Patch => "PATCH",
         http::Method::Delete => "DELETE",
      };
      let fetch = crate::fetch::Request {
         url:     request.url,
         method:  method.to_owned(),
         headers: request.headers,
         body:    request.body,
         follow_redirects: false,
      };
      let sent = off_thread(&plugin, move || {
         crate::fetch::send_plugin(fetch, &permissions, hosts.as_deref())
      })
         .await
         .ok_or_else(|| http::FetchError::Network("no thread".to_owned()))?;
      match sent {
         Ok(response) => {
            Ok(http::Response {
               status:  u16::try_from(response.status).unwrap_or(0),
               headers: response.headers,
               body:    response.body,
            })
         },
         Err(crate::fetch::FetchError::TooLarge { .. }) => Err(http::FetchError::TooLarge),
         Err(
            crate::fetch::FetchError::NotHttp { .. } | crate::fetch::FetchError::Redirected { .. },
         ) => Err(http::FetchError::BadUrl),
         Err(err) => Err(http::FetchError::Network(err.to_string())),
      }
   }
}

impl native::Host for Guest {
   fn call(
      &mut self,
      library: u32,
      name: String,
      arg: Vec<u8>,
   ) -> Result<Option<Vec<u8>>, String> {
      crate::native::call(&self.plugin.name, library, &name, &arg)
   }
}

impl<T: Send> native::HostWithStore<T> for HasSelf<Guest> {
   async fn load(
      accessor: &Accessor<T, Self>,
      url: String,
      sha256: String,
   ) -> Result<u32, String> {
      let plugin = owner(accessor);
      if !crate::native::allowed(&plugin.name) {
         return Err("waiting for the user to allow native code".to_owned());
      }
      let name = plugin.name.clone();
      off_thread(&plugin, move || crate::native::load(&name, &url, &sha256))
         .await
         .ok_or_else(|| "no thread for the download".to_owned())?
         .and_then(|id| u32::try_from(id).map_err(|err| err.to_string()))
   }
}

/// Which mounted node a platform id belongs to.
struct Mount {
   session: Weak<Session>,
   tag:     u32,
   /// The plugin and slot of a button in a mount slot.
   placed:  Option<(String, MountSlot)>,
}

static MOUNTS: Mutex<BTreeMap<u64, Mount>> = Mutex::new(BTreeMap::new());

pub struct Node(pub(crate) Arc<Mutex<NodeData>>);

/// What a `floating-panel` record asks the platform for.
const fn panel_look(panel: &ui::FloatingPanel) -> crate::platform::FloatingPanelLook {
   crate::platform::FloatingPanelLook {
      at:            panel.at,
      minimized:     panel.minimized,
      drag_anywhere: panel.drag_anywhere,
      minimizable:   panel.minimizable,
      closable:      panel.closable,
      close_outside: false,
      max_height:    match panel.max_height {
         ui::PanelHeight::Standard => crate::platform::PanelHeight::Standard,
         ui::PanelHeight::Fixed(px) => crate::platform::PanelHeight::Fixed(px),
         ui::PanelHeight::Fit => crate::platform::PanelHeight::Fit,
      },
      width:         match panel.width {
         ui::PanelWidth::Standard => crate::platform::PanelWidth::Standard,
         ui::PanelWidth::Fixed(px) => crate::platform::PanelWidth::Fixed(px),
         ui::PanelWidth::Fit => crate::platform::PanelWidth::Fit,
      },
      min_width:     panel.min_width,
      max_width:     panel.max_width,
   }
}

/// A mounted button, a held shortcut, an open page or a folder picture, which
/// comes down when dropped.
pub enum Mounted {
   Button(u64),
   Shortcut(u64),
   GlobalShortcut(u64),
   DoubleTap(u64),
   VoiceJoin(u64),
   Click(u64),
   Lens(u64),
   Edited(u64),
   Page(u64),
   FolderIcon(u64),
}

impl Mounted {
   pub(crate) const fn page(id: u64) -> Self {
      Self::Page(id)
   }
}

impl Drop for Mounted {
   fn drop(&mut self) {
      match *self {
         Self::Button(id) => {
            lock(&MOUNTS).remove(&id);
            if let Some(platform) = crate::platform() {
               platform.unmount(id);
            }
         },
         Self::Shortcut(id) => {
            lock(&MOUNTS).remove(&id);
            if let Some(platform) = crate::platform() {
               platform.remove_shortcut(id);
            }
         },
         Self::GlobalShortcut(id) => {
            lock(&MOUNTS).remove(&id);
            if let Some(platform) = crate::platform() {
               platform.remove_global_shortcut(id);
            }
         },
         Self::DoubleTap(id) => actions::remove_tap(id),
         Self::VoiceJoin(id) => actions::remove_voice_join(id),
         Self::Click(id) => actions::remove_click(id),
         Self::Lens(id) => actions::remove_lens(id),
         Self::Edited(id) => actions::remove_edited(id),
         Self::Page(id) => pages::close(id),
         Self::FolderIcon(id) => {
            if let Some(platform) = crate::platform() {
               platform.unmount(id);
            }
         },
      }
   }
}

/// A `tweaks` switch or hidden view a plugin holds.
pub struct Held(Holding);

impl Drop for Held {
   fn drop(&mut self) {
      if let Some(platform) = crate::platform() {
         platform.let_go(self.0);
      }
   }
}

impl tweaks::Host for Guest {
   fn take(&mut self, tweak: String) -> Result<Resource<Held>, ui::UiError> {
      let holding = self.hold(&settings::Hold::Tweak(tweak))?;
      self.held(holding)
   }

   fn hide(&mut self, id: String) -> Result<Resource<Held>, ui::UiError> {
      let holding = self.hold(&settings::Hold::Hide(id))?;
      self.held(holding)
   }
}

impl sounds::Host for Guest {
   fn names(&mut self) -> Result<Vec<String>, ui::UiError> {
      let platform = crate::platform().ok_or(ui::UiError::NotOnThisPlatform)?;
      platform.sounds().map_err(refusal)
   }

   fn silence(&mut self, name: String) -> Result<Resource<Held>, ui::UiError> {
      self.replace_sound(&name, SoundSource::Silence)
   }

   fn use_imported(&mut self, name: String) -> Result<Resource<Held>, ui::UiError> {
      self.replace_sound(&name, SoundSource::Imported)
   }
}

impl<T: Send> sounds::HostWithStore<T> for HasSelf<Guest> {
   async fn import_file(accessor: &Accessor<T, Self>, name: String) -> Result<bool, ui::UiError> {
      let plugin = owner(accessor);
      let owner = plugin.name.clone();
      off_thread(&plugin, move || {
         let platform = crate::platform().ok_or(ui::UiError::NotOnThisPlatform)?;
         platform.import_sound(&owner, &name).map_err(refusal)
      })
      .await
      .unwrap_or(Err(ui::UiError::Failed))
   }
}

impl tweaks::HostHeld for Guest {
   fn drop(&mut self, held: Resource<Held>) -> wasmtime::Result<()> {
      self.table.delete(held)?;
      Ok(())
   }
}

impl Guest {
   fn hold(&self, hold: &settings::Hold) -> Result<Holding, ui::UiError> {
      let platform = crate::platform().ok_or(ui::UiError::NotOnThisPlatform)?;
      match hold {
         settings::Hold::Tweak(name) => {
            let tweak = name.parse::<Tweak>().map_err(|()| ui::UiError::NotFoundInThisBuild)?;
            if tweak == Tweak::NoDeleteConfirm
               && !self.plugin.permissions.allows(Permission::DiscordWrite)
            {
               return Err(ui::UiError::Refused);
            }
            platform.take(&self.plugin.name, tweak)
         },
         settings::Hold::Hide(id) => platform.hide(&self.plugin.name, id),
      }
      .map_err(refusal)
   }

   /// Takes what each switch that is on holds, and lets go of the rest.
   pub(crate) fn sync_holds(&mut self) {
      let wanted = {
         let chosen = lock(&self.plugin.chosen);
         lock(&self.plugin.specs)
            .iter()
            .filter_map(|spec| {
               let hold = spec.hold.clone()?;
               let on = matches!(spec.current(&chosen), Control::Switch(true));
               on.then(|| (spec.setting.key.clone(), hold))
            })
            .collect::<BTreeMap<_, _>>()
      };
      self.holds.retain(|key, _| wanted.contains_key(key));
      for (key, hold) in wanted {
         if self.holds.contains_key(&key) {
            continue;
         }
         match self.hold(&hold) {
            Ok(holding) => {
               self.holds.insert(key, Held(holding));
            },
            // Desktop-only tweaks are switches with nothing to hold on phones.
            Err(ui::UiError::NotOnThisPlatform) => {},
            Err(err) => log::warn!("[{}] {key} holds nothing: {err:?}", self.plugin.name),
         }
      }
      self.sync_keys();
   }

   /// Has the platform listen for each shortcut's current keys, moving the
   /// ones the user changed.
   fn sync_keys(&mut self) {
      let wanted = {
         let chosen = lock(&self.plugin.chosen);
         lock(&self.plugin.shortcuts)
            .iter()
            .map(|spec| (spec.key.clone(), keys_of(spec, chosen.get(&spec.key))))
            .collect::<BTreeMap<_, _>>()
      };
      self
         .keys
         .retain(|key, held| wanted.get(key) == Some(&held.keys));
      let Some(platform) = crate::platform() else {
         return;
      };
      for (key, keys) in wanted {
         if self.keys.contains_key(&key) {
            continue;
         }
         if keys.key.is_empty() || !(keys.ctrl || keys.alt) {
            log::warn!(
               "[{}] shortcut {key} needs a key held with Ctrl or Alt",
               self.plugin.name
            );
            continue;
         }
         let id = next_id();
         match platform.add_shortcut(id, keys.clone()) {
            Ok(()) => {
               lock(&SETTING_KEYS).insert(id, (self.plugin.name.clone(), key.clone()));
               self.keys.insert(key, KeyHold { id, keys });
            },
            Err(UiRefusal::NotOnThisPlatform) => {},
            Err(err) => log::warn!("[{}] shortcut {key}: {err:?}", self.plugin.name),
         }
      }
   }

   fn replace_sound(
      &mut self,
      name: &str,
      source: SoundSource,
   ) -> Result<Resource<Held>, ui::UiError> {
      let platform = crate::platform().ok_or(ui::UiError::NotOnThisPlatform)?;
      let holding = platform
         .replace_sound(&self.plugin.name, name, source)
         .map_err(refusal)?;
      self.held(holding)
   }

   fn held(&mut self, holding: Holding) -> Result<Resource<Held>, ui::UiError> {
      self
         .table
         .push(Held(holding))
         .map_err(|_| ui::UiError::Failed)
   }
}

const fn kind_of(component: &ui::Component) -> u8 {
   match component {
      ui::Component::Row(_) => 0,
      ui::Component::Column(_) => 1,
      ui::Component::Text(_) => 2,
      ui::Component::Button(_) => 3,
      ui::Component::Input(_) => 4,
      ui::Component::Scroll(_) => 5,
      ui::Component::Image(_) => 6,
      ui::Component::Icon(_) => 7,
      ui::Component::Toggle(_) => 8,
      ui::Component::Divider => 9,
   }
}

impl From<Icon> for IconSpec {
   fn from(icon: Icon) -> Self {
      match icon {
         Icon::Mana(name) => Self::Mana(name),
         Icon::Svg(svg) => Self::Svg(svg),
         Icon::Url(url) => Self::Url(url),
      }
   }
}

pub(crate) fn icon_uri(icon: &Icon) -> Option<&str> {
   match icon {
      Icon::Url(url) => Some(url),
      Icon::Mana(_) | Icon::Svg(_) => None,
   }
}

impl Guest {
   fn allowed(&self, component: &ui::Component) -> Result<(), ui::UiError> {
      let uri = match component {
         ui::Component::Image(image) => Some(image.url.as_str()),
         ui::Component::Icon(icon) => icon_uri(icon),
         ui::Component::Button(button) => button.icon.as_ref().and_then(icon_uri),
         _ => None,
      };
      match uri {
         Some(uri) if !self.plugin.permissions.image(uri) => Err(ui::UiError::Refused),
         _ => Ok(()),
      }
   }
}

pub struct VoiceStatus(u64);

impl Drop for VoiceStatus {
   fn drop(&mut self) {
      if let Some(platform) = crate::platform() {
         platform.show_voice_status(self.0, None);
      }
   }
}

impl ui::HostVoiceStatus for Guest {
   fn update(&mut self, held: Resource<VoiceStatus>, text: Option<String>) {
      if let Ok(VoiceStatus(id)) = self.table.get(&held)
         && let Some(platform) = crate::platform()
      {
         let line = text
            .as_deref()
            .and_then(|text| text.lines().next())
            .filter(|line| !line.is_empty())
            .map(|line| {
               let end = line
                  .char_indices()
                  .nth(64)
                  .map_or(line.len(), |(i, _)| i);
               &line[..end]
            });
         platform.show_voice_status(*id, line);
      }
   }

   fn drop(&mut self, held: Resource<VoiceStatus>) -> wasmtime::Result<()> {
      self.table.delete(held)?;
      Ok(())
   }
}

/// A wasm user panel, and the platform ids its buttons hold until it is drawn
/// anew.
pub struct UserPanel {
   id:      u64,
   buttons: Vec<PanelButtonId>,
}

/// A user panel button's tag and the platform id its presses come back as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PanelButtonId {
   tag: u32,
   id:  u64,
}

impl Drop for UserPanel {
   fn drop(&mut self) {
      let mut mounts = lock(&MOUNTS);
      for button in &self.buttons {
         mounts.remove(&button.id);
      }
      drop(mounts);
      if let Some(platform) = crate::platform() {
         platform.remove_user_panel(self.id);
      }
   }
}

/// Host handle for the custom Home DM list layout registration.
pub struct DmList {
   pub(crate) id: u64,
}

impl Drop for DmList {
   fn drop(&mut self) {
      actions::remove_dm_list(self.id);
   }
}

/// The platform id for each button tag in `tags`. A button keeps the id a
/// button with its tag held in `held`, so a press on the frame still on
/// screen means the same thing after a redraw; a tag new to the panel gets
/// `fresh()`.
fn button_ids(
   tags: &[u32],
   held: &[PanelButtonId],
   mut fresh: impl FnMut() -> u64,
) -> Vec<PanelButtonId> {
   let mut spare = held.to_vec();
   tags
      .iter()
      .map(|&tag| {
         let kept = spare
            .iter()
            .position(|button| button.tag == tag)
            .map(|at| spare.remove(at).id);
         PanelButtonId {
            tag,
            id: kept.unwrap_or_else(&mut fresh),
         }
      })
      .collect()
}

impl Guest {
   /// `panel` as the platform draws it, its buttons with the ids in `ids`.
   /// An image the plugin has no grant for is left out, and so is such an
   /// icon, so its button shows its label.
   fn panel_spec(&self, panel: ui::Panel, ids: &[PanelButtonId]) -> PanelSpec {
      let buttons = panel
         .buttons
         .into_iter()
         .zip(ids)
         .map(|(button, &PanelButtonId { id, .. })| {
            let icon = button
               .icon
               .filter(|icon| icon_uri(icon).is_none_or(|uri| self.plugin.permissions.image(uri)));
            PanelButtonSpec {
               id,
               label: button.label,
               icon: icon.map(IconSpec::from),
               active: button.active,
            }
         })
         .collect();
      PanelSpec {
         image: panel
            .image
            .filter(|uri| self.plugin.permissions.image(uri)),
         title: panel.title,
         subtitle: panel.subtitle,
         progress: panel.progress.map(|progress| {
            ProgressSpec {
               value: progress.value.clamp(0.0, 1.0),
               start: progress.start,
               end:   progress.end,
            }
         }),
         buttons,
      }
   }

   /// Draws user panel `held` as `panel`, or hides it with `None`. Buttons
   /// keep their ids across redraws by tag, and only ids no button holds any
   /// more are let go.
   fn show_user_panel(&mut self, held: &Resource<UserPanel>, panel: Option<ui::Panel>) {
      let Ok(user_panel) = self.table.get(held) else {
         return;
      };
      let (id, before) = (user_panel.id, user_panel.buttons.clone());
      let tags = panel
         .as_ref()
         .map_or_default(|panel| panel.buttons.iter().map(|button| button.tag).collect::<Vec<_>>());
      let ids = button_ids(&tags, &before, next_id);
      let mut mounts = lock(&MOUNTS);
      for &PanelButtonId { tag, id: button } in &ids {
         mounts.insert(button, Mount {
            session: self.session.clone(),
            tag,
            placed: None,
         });
      }
      for button in &before {
         if !ids.iter().any(|kept| kept.id == button.id) {
            mounts.remove(&button.id);
         }
      }
      drop(mounts);
      let spec = panel.map(|panel| self.panel_spec(panel, &ids));
      if let Ok(user_panel) = self.table.get_mut(held) {
         user_panel.buttons = ids;
      }
      if let Some(platform) = crate::platform() {
         platform.show_user_panel(id, spec.as_ref());
      }
   }
}

impl ui::HostUserPanel for Guest {
   fn update(&mut self, held: Resource<UserPanel>, panel: Option<ui::Panel>) {
      self.show_user_panel(&held, panel);
   }

   fn drop(&mut self, held: Resource<UserPanel>) -> wasmtime::Result<()> {
      self.table.delete(held)?;
      Ok(())
   }
}

impl ui::HostDmList for Guest {
   fn update(&mut self, held: Resource<DmList>, layout: ui::DmListLayout) {
      let Ok(dm_list) = self.table.get(&held) else {
         return;
      };
      actions::update_dm_list(dm_list.id, layout);
   }

   fn drop(&mut self, held: Resource<DmList>) -> wasmtime::Result<()> {
      self.table.delete(held)?;
      Ok(())
   }
}

impl Guest {
   /// A node drawing `made`, a control only the platform's own component
   /// draws, where the platform has it.
   fn create_control(
      &mut self,
      tag: u32,
      control: PageControl,
      made: Made,
   ) -> Result<Resource<Node>, ui::UiError> {
      crate::platform()
         .ok_or(ui::UiError::NotOnThisPlatform)?
         .page_control(control)
         .map_err(refusal)?;
      self
         .table
         .push(Node(NodeData::new(tag, made)))
         .map_err(|_| ui::UiError::NotOnThisPlatform)
   }

   /// Swaps what `node` draws for `made`, of the same kind of control. The
   /// plugin's pick or state replaces the user's.
   fn update_made(&self, node: &Resource<Node>, made: Made) -> Result<(), ui::UiError> {
      let tree = self.tree(node)?;
      let mut data = lock(&tree);
      if std::mem::discriminant(&data.made) != std::mem::discriminant(&made) {
         return Err(ui::UiError::WrongKind);
      }
      data.made = made;
      data.typed = None;
      drop(data);
      pages::redraw(&tree);
      Ok(())
   }
}

// Discord copies every preset into native storage on each draw.
fn color_swatches(mut swatches: ui::ColorSwatches) -> Result<Made, ui::UiError> {
   if swatches.presets.len() > 256 {
      return Err(ui::UiError::Invalid);
   }
   swatches.color &= 0xFF_FFFF;
   swatches.default &= 0xFF_FFFF;
   for color in &mut swatches.presets {
      *color &= 0xFF_FFFF;
   }
   Ok(Made::ColorSwatches(swatches, next_id()))
}

/// Refuses a slider Discord's `SliderState::new` would panic on (a range
/// running backwards) or that could never move.
fn check_slider(slider: &ui::Slider) -> Result<(), ui::UiError> {
   let finite = [slider.min, slider.max, slider.step, slider.value]
      .into_iter()
      .chain(slider.marks.iter().map(|mark| mark.value))
      .all(f32::is_finite);
   if !finite
      || slider.min >= slider.max
      || slider.step <= 0.0
      || !crate::platform::divides(slider.min, slider.max, slider.step)
   {
      return Err(ui::UiError::Invalid);
   }
   Ok(())
}

/// Refuses a panel corner or size that is not a finite number, a negative
/// size, and a minimum width above the maximum, none of which a card can be
/// laid out with.
fn check_look(panel: &ui::FloatingPanel) -> Result<(), ui::UiError> {
   let size = |px: f32| px.is_finite() && px >= 0.0;
   let corner = panel.at.is_none_or(|(x, y)| x.is_finite() && y.is_finite());
   let width = !matches!(panel.width, ui::PanelWidth::Fixed(px) if !size(px));
   let height = !matches!(panel.max_height, ui::PanelHeight::Fixed(px) if !size(px));
   let bounds = panel.min_width.is_none_or(size)
      && panel.max_width.is_none_or(size)
      && panel
         .min_width
         .zip(panel.max_width)
         .is_none_or(|(min, max)| min <= max);
   if corner && width && height && bounds { Ok(()) } else { Err(ui::UiError::Invalid) }
}

/// Refuses a range that could never be drawn or dragged: ends a float cannot
/// tell apart divide a fraction by zero, a low end above the high one would
/// draw a backwards fill, and a step its span is not a whole number of would
/// snap the top of the track below `max`.
fn check_range(range: &ui::Range) -> Result<(), ui::UiError> {
   let finite =
      [range.min, range.max, range.step, range.low, range.high].into_iter().all(f32::is_finite);
   if !finite
      || range.min >= range.max
      || range.step < 0.0
      || range.low > range.high
      || !crate::steps_fit(range.min, range.max, range.step)
   {
      return Err(ui::UiError::Invalid);
   }
   Ok(())
}

fn button_of(node: &NodeData) -> Option<ButtonSpec> {
   let Some(ui::Component::Button(button)) = node.component() else {
      return None;
   };
   let menu = node
      .children
      .iter()
      .filter_map(|child| {
         let child = lock(child);
         let Some(ui::Component::Toggle(toggle)) = child.component() else {
            return None;
         };
         Some(MenuEntry {
            label: toggle.label.clone(),
            on:    toggle.on,
            tag:   child.tag,
         })
      })
      .collect();
   Some(ButtonSpec {
      label: button.label.clone(),
      icon: button.icon.clone().map(IconSpec::from),
      style: button.style.into(),
      active: button.active,
      color: node.color,
      disabled: button.disabled,
      menu,
   })
}

/// Redraws the mounted button at or above `tree`, whose dropdown rows come from its children.
fn update_mounted(tree: &Arc<Mutex<NodeData>>) {
   let mut at = Some(Arc::clone(tree));
   while let Some(node) = at {
      let data = lock(&node);
      if let Some(id) = data.mounted {
         let button = button_of(&data);
         drop(data);
         if let (Some(button), Some(platform)) = (button, crate::platform()) {
            platform.update_button(id, &button);
         }
         return;
      }
      at = data.parent.upgrade();
   }
}

pub(crate) const fn refusal(refused: UiRefusal) -> ui::UiError {
   match refused {
      UiRefusal::NotOnThisPlatform => ui::UiError::NotOnThisPlatform,
      UiRefusal::NotFoundInThisBuild => ui::UiError::NotFoundInThisBuild,
      UiRefusal::Failed => ui::UiError::Failed,
   }
}

impl ui::HostNode for Guest {
   fn create(&mut self, tag: u32, component: ui::Component) -> Result<Resource<Node>, ui::UiError> {
      self.allowed(&component)?;
      self
         .table
         .push(Node(NodeData::new(tag, Made::Component(component))))
         .map_err(|_| ui::UiError::NotOnThisPlatform)
   }

   fn update(&mut self, node: Resource<Node>, component: ui::Component) -> Result<(), ui::UiError> {
      self.allowed(&component)?;
      let tree = self.tree(&node)?;
      let mut data = lock(&tree);
      if data.component().map(kind_of) != Some(kind_of(&component)) {
         return Err(ui::UiError::WrongKind);
      }
      data.made = Made::Component(component);
      drop(data);
      update_mounted(&tree);
      pages::redraw(&tree);
      Ok(())
   }

   fn insert(&mut self, node: Resource<Node>, child: Resource<Node>, before: Option<Resource<Node>>) {
      let (Ok(parent), Ok(child)) = (self.tree(&node), self.tree(&child)) else {
         return;
      };
      let before = before.and_then(|before| self.tree(&before).ok());
      if lock(&child).page.is_some() {
         return;
      }
      let mut depth = 0;
      let mut above = Some(Arc::clone(&parent));
      while let Some(node) = above {
         if Arc::ptr_eq(&node, &child) {
            return;
         }
         depth += 1;
         above = lock(&node).parent.upgrade();
      }
      let mut below = vec![(Arc::clone(&child), 1)];
      while let Some((node, level)) = below.pop() {
         if depth + level > TREE_DEPTH {
            log::warn!("[{}] a node tree passed {TREE_DEPTH} levels", self.plugin.name);
            return;
         }
         below.extend(lock(&node).children.iter().map(|kid| (Arc::clone(kid), level + 1)));
      }
      let old = lock(&child).parent.upgrade();
      if let Some(old) = old {
         lock(&old).children.retain(|known| !Arc::ptr_eq(known, &child));
         pages::redraw(&old);
      }
      lock(&child).parent = Arc::downgrade(&parent);
      let mut data = lock(&parent);
      let at = before
         .and_then(|before| data.children.iter().position(|known| Arc::ptr_eq(known, &before)))
         .unwrap_or(data.children.len());
      data.children.insert(at, child);
      drop(data);
      update_mounted(&parent);
      pages::redraw(&parent);
   }

   fn remove(&mut self, node: Resource<Node>, child: Resource<Node>) {
      let (Ok(parent), Ok(child)) = (self.tree(&node), self.tree(&child)) else {
         return;
      };
      let mut data = lock(&parent);
      let before = data.children.len();
      data.children.retain(|known| !Arc::ptr_eq(known, &child));
      let removed = data.children.len() != before;
      drop(data);
      if removed {
         lock(&child).parent = Weak::new();
         update_mounted(&parent);
         pages::redraw(&parent);
      }
   }

   fn set_input(&mut self, node: Resource<Node>, text: String) {
      let Ok(tree) = self.tree(&node) else {
         return;
      };
      lock(&tree).typed = Some(text);
      pages::redraw(&tree);
   }

   fn create_select(
      &mut self,
      tag: u32,
      select: ui::Select,
   ) -> Result<Resource<Node>, ui::UiError> {
      self
         .table
         .push(Node(NodeData::new(tag, Made::Select(select))))
         .map_err(|_| ui::UiError::NotOnThisPlatform)
   }

   fn update_select(
      &mut self,
      node: Resource<Node>,
      select: ui::Select,
   ) -> Result<(), ui::UiError> {
      self.update_made(&node, Made::Select(select))
   }

   fn create_segmented(
      &mut self,
      tag: u32,
      select: ui::Select,
   ) -> Result<Resource<Node>, ui::UiError> {
      self.create_control(tag, PageControl::Segmented, Made::Segmented(select))
   }

   fn update_segmented(
      &mut self,
      node: Resource<Node>,
      select: ui::Select,
   ) -> Result<(), ui::UiError> {
      self.update_made(&node, Made::Segmented(select))
   }

   fn create_tabs(&mut self, tag: u32, select: ui::Select) -> Result<Resource<Node>, ui::UiError> {
      self.create_control(tag, PageControl::Tabs, Made::Tabs(select))
   }

   fn update_tabs(&mut self, node: Resource<Node>, select: ui::Select) -> Result<(), ui::UiError> {
      self.update_made(&node, Made::Tabs(select))
   }

   fn create_radio(
      &mut self,
      tag: u32,
      select: ui::Select,
   ) -> Result<Resource<Node>, ui::UiError> {
      self.create_control(tag, PageControl::Radio, Made::Radio(select))
   }

   fn update_radio(&mut self, node: Resource<Node>, select: ui::Select) -> Result<(), ui::UiError> {
      self.update_made(&node, Made::Radio(select))
   }

   fn create_checkbox(
      &mut self,
      tag: u32,
      checkbox: ui::Checkbox,
   ) -> Result<Resource<Node>, ui::UiError> {
      self.create_control(tag, PageControl::Checkbox, Made::Checkbox(checkbox))
   }

   fn update_checkbox(
      &mut self,
      node: Resource<Node>,
      checkbox: ui::Checkbox,
   ) -> Result<(), ui::UiError> {
      self.update_made(&node, Made::Checkbox(checkbox))
   }

   fn create_color_picker(&mut self, tag: u32, color: u32) -> Result<Resource<Node>, ui::UiError> {
      self.create_control(
         tag,
         PageControl::ColorPicker,
         Made::ColorPicker(color & 0xFF_FFFF, next_id()),
      )
   }

   fn update_color_picker(&mut self, node: Resource<Node>, color: u32) -> Result<(), ui::UiError> {
      self.update_made(&node, Made::ColorPicker(color & 0xFF_FFFF, next_id()))
   }

   fn create_color_swatches(
      &mut self,
      tag: u32,
      swatches: ui::ColorSwatches,
   ) -> Result<Resource<Node>, ui::UiError> {
      self.create_control(tag, PageControl::ColorSwatches, color_swatches(swatches)?)
   }

   fn update_color_swatches(
      &mut self,
      node: Resource<Node>,
      swatches: ui::ColorSwatches,
   ) -> Result<(), ui::UiError> {
      self.update_made(&node, color_swatches(swatches)?)
   }

   fn create_badge(&mut self, tag: u32, badge: ui::Badge) -> Result<Resource<Node>, ui::UiError> {
      self.create_control(tag, PageControl::Badge, Made::Badge(badge))
   }

   fn update_badge(&mut self, node: Resource<Node>, badge: ui::Badge) -> Result<(), ui::UiError> {
      self.update_made(&node, Made::Badge(badge))
   }

   fn create_markup(&mut self, tag: u32, text: String) -> Result<Resource<Node>, ui::UiError> {
      self.create_control(tag, PageControl::Markup, Made::Markup(text))
   }

   fn create_hover_row(&mut self, tag: u32) -> Result<Resource<Node>, ui::UiError> {
      self.create_control(tag, PageControl::HoverRow, Made::HoverRow)
   }

   fn create_panes(
      &mut self,
      tag: u32,
      width: u32,
      height: u32,
   ) -> Result<Resource<Node>, ui::UiError> {
      self.create_control(tag, PageControl::Panes, Made::Panes { width, height })
   }

   fn create_context_menu(&mut self, tag: u32) -> Result<Resource<Node>, ui::UiError> {
      self.create_control(tag, PageControl::ContextMenu, Made::ContextMenu)
   }

   fn create_server_icon(
      &mut self,
      tag: u32,
      server: u64,
      size: u32,
   ) -> Result<Resource<Node>, ui::UiError> {
      self.create_control(tag, PageControl::ServerIcon, Made::ServerIcon(server, size))
   }

   fn create_progress(
      &mut self,
      tag: u32,
      progress: ui::Progress,
   ) -> Result<Resource<Node>, ui::UiError> {
      self.create_control(tag, PageControl::Progress, Made::Progress(progress))
   }

   fn update_progress(
      &mut self,
      node: Resource<Node>,
      progress: ui::Progress,
   ) -> Result<(), ui::UiError> {
      self.update_made(&node, Made::Progress(progress))
   }

   fn create_slider(
      &mut self,
      tag: u32,
      slider: ui::Slider,
   ) -> Result<Resource<Node>, ui::UiError> {
      check_slider(&slider)?;
      self.create_control(tag, PageControl::Slider, Made::Slider(slider))
   }

   fn update_slider(
      &mut self,
      node: Resource<Node>,
      slider: ui::Slider,
   ) -> Result<(), ui::UiError> {
      check_slider(&slider)?;
      self.update_made(&node, Made::Slider(slider))
   }

   fn create_range(&mut self, tag: u32, range: ui::Range) -> Result<Resource<Node>, ui::UiError> {
      check_range(&range)?;
      self.create_control(tag, PageControl::Range, Made::Range(range))
   }

   fn update_range(&mut self, node: Resource<Node>, range: ui::Range) -> Result<(), ui::UiError> {
      check_range(&range)?;
      self.update_made(&node, Made::Range(range))
   }

   fn set_active_color(
      &mut self,
      node: Resource<Node>,
      color: Option<u32>,
   ) -> Result<(), ui::UiError> {
      let tree = self.tree(&node)?;
      let mut data = lock(&tree);
      if !matches!(data.component(), Some(ui::Component::Button(_))) {
         return Err(ui::UiError::WrongKind);
      }
      data.color = color.map(|rgb| 0xFF00_0000 | rgb);
      drop(data);
      update_mounted(&tree);
      Ok(())
   }

   fn set_code_highlight(&mut self, node: Resource<Node>, enabled: bool) -> Result<(), ui::UiError> {
      let tree = self.tree(&node)?;
      let mut data = lock(&tree);
      let code = |component: &ui::Component| {
         matches!(component, ui::Component::Text(text) if text.style == ui::TextStyle::Code)
      };
      if !data.component().is_some_and(code) {
         return Err(ui::UiError::WrongKind);
      }
      data.highlight = enabled;
      drop(data);
      pages::redraw(&tree);
      Ok(())
   }

   fn drop(&mut self, node: Resource<Node>) -> wasmtime::Result<()> {
      self.table.delete(node)?;
      Ok(())
   }
}

impl Guest {
   fn tree(&self, node: &Resource<Node>) -> Result<Arc<Mutex<NodeData>>, ui::UiError> {
      self
         .table
         .get(node)
         .map(|node| Arc::clone(&node.0))
         .map_err(|_| ui::UiError::NotOnThisPlatform)
   }
}

impl ui::HostMounted for Guest {
   fn drop(&mut self, mounted: Resource<Mounted>) -> wasmtime::Result<()> {
      self.table.delete(mounted)?;
      Ok(())
   }
}

impl Guest {
   fn mount_shortcut(
      &mut self,
      tag: u32,
      shortcut: ui::Shortcut,
      global: bool,
   ) -> Result<Resource<Mounted>, ui::UiError> {
      let platform = crate::platform().ok_or(ui::UiError::NotOnThisPlatform)?;
      if shortcut.key.is_empty()
         || (global && shortcut.key.len() > 32)
         || (!global && !shortcut.ctrl && !shortcut.alt)
      {
         return Err(ui::UiError::Invalid);
      }
      let id = next_id();
      let spec = ShortcutSpec {
         key:   if global {
            shortcut.key.to_lowercase()
         } else {
            shortcut.key
         }
         .into(),
         ctrl:  shortcut.ctrl,
         shift: shortcut.shift,
         alt:   shortcut.alt,
      };
      let mounted = if global {
         platform.add_global_shortcut(id, spec).map_err(refusal)?;
         Mounted::GlobalShortcut(id)
      } else {
         platform.add_shortcut(id, spec).map_err(refusal)?;
         Mounted::Shortcut(id)
      };
      lock(&MOUNTS).insert(id, Mount {
         session: self.session.clone(),
         tag,
         placed: None,
      });
      self.table.push(mounted).map_err(|_| ui::UiError::Failed)
   }
}

impl global_shortcuts::Host for Guest {
   fn add_shortcut(
      &mut self,
      tag: u32,
      shortcut: ui::Shortcut,
   ) -> Result<Resource<Mounted>, ui::UiError> {
      self.mount_shortcut(tag, shortcut, true)
   }
}

impl ui::Host for Guest {
   fn mount(
      &mut self,
      slot: String,
      root: Resource<Node>,
   ) -> Result<Resource<Mounted>, ui::UiError> {
      let slot = match slot.as_str() {
         "composer-actions" => MountSlot::ComposerActions,
         "account-actions" => MountSlot::AccountActions,
         "header-actions" => MountSlot::HeaderActions,
         "server-list" => MountSlot::ServerList,
         "gif-picker" => MountSlot::GifPicker,
         "settings-page" => return Err(ui::UiError::NotOnThisPlatform),
         _ => return Err(ui::UiError::NotFoundInThisBuild),
      };
      let platform = crate::platform().ok_or(ui::UiError::NotOnThisPlatform)?;
      let tree = self.tree(&root)?;
      let mut node = lock(&tree);
      let button = button_of(&node).ok_or(ui::UiError::NotOnThisPlatform)?;
      let id = next_id();
      platform
         .mount_button(&self.plugin.name, slot, id, &button)
         .map_err(refusal)?;
      node.mounted = Some(id);
      lock(&MOUNTS).insert(id, Mount {
         session: self.session.clone(),
         tag:     node.tag,
         placed:  Some((self.plugin.name.clone(), slot)),
      });
      drop(node);
      self
         .table
         .push(Mounted::Button(id))
         .map_err(|_| ui::UiError::NotOnThisPlatform)
   }

   fn add_voice_status(&mut self) -> Result<Resource<VoiceStatus>, ui::UiError> {
      crate::platform()
         .ok_or(ui::UiError::NotOnThisPlatform)?
         .voice_status()
         .map_err(refusal)?;
      self
         .table
         .push(VoiceStatus(next_id()))
         .map_err(|_| ui::UiError::Failed)
   }

   fn add_user_panel(
      &mut self,
      panel: Option<ui::Panel>,
   ) -> Result<Resource<UserPanel>, ui::UiError> {
      crate::platform()
         .ok_or(ui::UiError::NotOnThisPlatform)?
         .user_panels()
         .map_err(refusal)?;
      let held = self
         .table
         .push(UserPanel {
            id:      next_id(),
            buttons: Vec::new(),
         })
         .map_err(|_| ui::UiError::Failed)?;
      self.show_user_panel(&held, panel);
      Ok(held)
   }

   fn add_shortcut(
      &mut self,
      tag: u32,
      shortcut: ui::Shortcut,
   ) -> Result<Resource<Mounted>, ui::UiError> {
      self.mount_shortcut(tag, shortcut, false)
   }

   fn add_double_tap(&mut self, tag: u32) -> Result<Resource<Mounted>, ui::UiError> {
      self.add_double_tap_with_modifier(tag, None)
   }

   fn add_double_tap_with_modifier(
      &mut self,
      tag: u32,
      modifier: Option<ui::TapModifier>,
   ) -> Result<Resource<Mounted>, ui::UiError> {
      let id = next_id();
      actions::add_tap(id, self.session.clone(), tag, modifier)?;
      self
         .table
         .push(Mounted::DoubleTap(id))
         .map_err(|_| ui::UiError::Failed)
   }

   fn hook_voice_join_requests(&mut self, tag: u32) -> Result<Resource<Mounted>, ui::UiError> {
      if !self.voice_handler {
         return Err(ui::UiError::Invalid);
      }
      let id = next_id();
      actions::add_voice_join(id, self.session.clone(), tag)?;
      self
         .table
         .push(Mounted::VoiceJoin(id))
         .map_err(|_| ui::UiError::Failed)
   }

   fn set_folder_icon(
      &mut self,
      folder: u64,
      url: String,
   ) -> Result<Resource<Mounted>, ui::UiError> {
      if !web_url(&url) {
         return Err(ui::UiError::Invalid);
      }
      if !self.plugin.permissions.image(&url) {
         return Err(ui::UiError::Refused);
      }
      let platform = crate::platform().ok_or(ui::UiError::NotOnThisPlatform)?;
      let id = next_id();
      platform
         .set_folder_icon(id, folder, &url)
         .map_err(refusal)?;
      self
         .table
         .push(Mounted::FolderIcon(id))
         .map_err(|_| ui::UiError::Failed)
   }

   fn set_dm_list(&mut self, layout: ui::DmListLayout) -> Result<Resource<DmList>, ui::UiError> {
      let id = next_id();
      actions::set_dm_list(id, self.session.clone(), layout)?;
      let Ok(held) = self.table.push(DmList { id }) else {
         actions::remove_dm_list(id);
         return Err(ui::UiError::Failed);
      };
      Ok(held)
   }

   fn clicked_on(&mut self) -> ui::ClickSpot {
      self.clicked
   }

   fn add_message_click(&mut self, tag: u32) -> Result<Resource<Mounted>, ui::UiError> {
      let id = next_id();
      actions::add_click(id, self.session.clone(), tag)?;
      self
         .table
         .push(Mounted::Click(id))
         .map_err(|_| ui::UiError::Failed)
   }

   fn add_image_lens(
      &mut self,
      tag: u32,
      lens: ui::ImageLens,
   ) -> Result<Resource<Mounted>, ui::UiError> {
      if !(1.0..=50.0).contains(&lens.zoom)
         || !(50.0..=1000.0).contains(&lens.size)
         || !(0.1..=5.0).contains(&lens.speed)
      {
         return Err(ui::UiError::Invalid);
      }
      let id = next_id();
      let lens = crate::ImageLens {
         zoom:     lens.zoom,
         size:     lens.size,
         speed:    lens.speed,
         inverted: lens.inverted,
         square:   lens.square,
         nearest:  lens.nearest,
      };
      actions::add_lens(id, self.session.clone(), tag, lens)?;
      self
         .table
         .push(Mounted::Lens(id))
         .map_err(|_| ui::UiError::Failed)
   }

   fn add_edited_click(&mut self, tag: u32) -> Result<Resource<Mounted>, ui::UiError> {
      let id = next_id();
      actions::add_edited(id, self.session.clone(), tag)?;
      self
         .table
         .push(Mounted::Edited(id))
         .map_err(|_| ui::UiError::Failed)
   }

   fn keys_held(&mut self) -> Option<ui::HeldKeys> {
      let held = crate::platform()?.keys_held()?;
      Some(ui::HeldKeys {
         backspace: held.backspace,
         shift:     held.shift,
         ctrl:      held.ctrl,
         alt:       held.alt,
      })
   }

   fn open_page(
      &mut self,
      title: String,
      root: Resource<Node>,
   ) -> Result<Resource<Mounted>, ui::UiError> {
      self.show_page(title, &root, crate::wasm::pages::How::Page)
   }

   fn open_floating_panel(
      &mut self,
      title: String,
      panel: ui::FloatingPanel,
      root: Resource<Node>,
      header: Option<Resource<Node>>,
   ) -> Result<Resource<Mounted>, ui::UiError> {
      check_look(&panel)?;
      let header = header.map(|header| self.free_tree(&header)).transpose()?;
      let how = crate::wasm::pages::How::Floating(panel_look(&panel), header);
      self.show_page(title, &root, how)
   }

   fn set_floating_panel(
      &mut self,
      panel: Resource<Mounted>,
      options: ui::FloatingPanel,
   ) -> Result<(), ui::UiError> {
      let Ok(Mounted::Page(id)) = self.table.get(&panel) else {
         return Err(ui::UiError::WrongKind);
      };
      check_look(&options)?;
      let (id, look) = (*id, panel_look(&options));
      crate::platform()
         .ok_or(ui::UiError::NotOnThisPlatform)?
         .set_floating_panel(id, &look)
         .map_err(|refused| {
            // A page or dialog is still open, where a closed panel is not.
            match refused {
               UiRefusal::NotFoundInThisBuild if pages::is_open(id) => ui::UiError::WrongKind,
               refused => refusal(refused),
            }
         })
   }

   fn open_dialog(
      &mut self,
      dialog: ui::Dialog,
      root: Resource<Node>,
      footer: Option<Resource<Node>>,
   ) -> Result<Resource<Mounted>, ui::UiError> {
      self.show_dialog(dialog, &root, footer.as_ref())
   }

   fn decorate(
      &mut self,
      tag: u32,
      decoration: String,
      priority: i32,
   ) -> Result<Resource<crate::wasm::decorations::Decorator>, ui::UiError> {
      let decoration =
         crate::wasm::decorations::named(&decoration).ok_or(ui::UiError::NotFoundInThisBuild)?;
      self.add_decorator(tag, decoration, priority, String::new())
   }

   fn add_profile_section(
      &mut self,
      tag: u32,
      title: String,
      priority: i32,
   ) -> Result<Resource<crate::wasm::decorations::Decorator>, ui::UiError> {
      self.add_decorator(tag, Decoration::ProfileSection, priority, title)
   }

   fn add_profile_tab(
      &mut self,
      tag: u32,
      title: String,
      priority: i32,
   ) -> Result<Resource<ProfileTab>, ui::UiError> {
      self.add_tab(tag, title, priority)
   }

   fn add_message_action(
      &mut self,
      tag: u32,
      action: ui::MessageAction,
   ) -> Result<Resource<crate::wasm::actions::Action>, ui::UiError> {
      self.add_action(tag, action)
   }

   fn add_message_button(
      &mut self,
      tag: u32,
      action: ui::MessageAction,
   ) -> Result<Resource<crate::wasm::actions::Action>, ui::UiError> {
      self.add_message_button(tag, action)
   }

   fn add_menu_action(
      &mut self,
      tag: u32,
      target: ui::MenuTarget,
      action: ui::MenuAction,
   ) -> Result<Resource<crate::wasm::actions::Action>, ui::UiError> {
      self.add_menu_row(tag, target, action)
   }

   fn add_status_action(
      &mut self,
      tag: u32,
      action: ui::MenuAction,
   ) -> Result<Resource<crate::wasm::actions::Action>, ui::UiError> {
      self.add_status_row(tag, action)
   }

   fn add_gif_action(
      &mut self,
      tag: u32,
      row: ui::Choice,
   ) -> Result<Resource<crate::wasm::actions::GifAction>, ui::UiError> {
      self.add_gif_action(tag, row)
   }

   fn add_media_action(
      &mut self,
      tag: u32,
      row: ui::Choice,
   ) -> Result<Resource<crate::wasm::actions::MediaAction>, ui::UiError> {
      self.add_media_action(tag, row)
   }

   fn add_completions(
      &mut self,
      rows: Vec<ui::Completion>,
   ) -> Result<Resource<crate::wasm::completions::Completions>, ui::UiError> {
      self.add_completions(rows)
   }

   fn add_message_fold(
      &mut self,
      one: String,
      other: String,
   ) -> Result<Resource<crate::wasm::folds::Fold>, ui::UiError> {
      self.add_message_fold(one, other)
   }

   fn current_place(&mut self) -> Place {
      place_here()
   }

   fn insert_composer(&mut self, text: String) -> Result<(), ui::UiError> {
      crate::platform()
         .ok_or(ui::UiError::NotOnThisPlatform)?
         .insert_composer(&text)
         .map_err(refusal)
   }

   fn start_gesture(&mut self, message: u64, gesture: ui::Gesture) -> Result<(), ui::UiError> {
      let gesture = match gesture {
         ui::Gesture::Reply => crate::Gesture::Reply,
         ui::Gesture::Edit => crate::Gesture::Edit,
      };
      crate::platform()
         .ok_or(ui::UiError::NotOnThisPlatform)?
         .start_gesture(message, gesture)
         .map_err(refusal)
   }

   fn record_voice_message(&mut self, channel: u64) -> Result<(), ui::UiError> {
      crate::platform()
         .ok_or(ui::UiError::NotOnThisPlatform)?
         .record_voice(channel)
         .map_err(refusal)
   }

   fn toast(&mut self, text: String) {
      crate::toast(&text);
   }

   fn notify(&mut self, title: String, body: Option<String>, sticky: bool) {
      if let Some(platform) = crate::platform() {
         platform.banner(&self.plugin.name, &title, body.as_deref(), sticky, None);
      }
   }

   fn notify_picture(
      &mut self,
      title: String,
      body: Option<String>,
      sticky: bool,
      url: String,
      shape: ui::PictureShape,
   ) {
      let picture = if url.starts_with("https://") && self.plugin.permissions.image(&url) {
         Some(crate::platform::BannerPicture {
            url:   &url,
            round: matches!(shape, ui::PictureShape::Circle),
         })
      } else {
         log::warn!(
            "[{}] notify: no picture from {}",
            self.plugin.name,
            url_host(&url).as_deref().unwrap_or("that URL")
         );
         None
      };
      if let Some(platform) = crate::platform() {
         platform.banner(&self.plugin.name, &title, body.as_deref(), sticky, picture);
      }
   }

   fn copy(&mut self, text: String) {
      if let Some(platform) = crate::platform()
         && let Err(refused) = platform.copy(&text)
      {
         log::warn!("[{}] copy: {refused:?}", self.plugin.name);
      }
   }

   fn open_url(&mut self, url: String) -> Result<(), ui::UiError> {
      if !self.plugin.permissions.link(&url) {
         return Err(ui::UiError::Refused);
      }
      crate::platform()
         .ok_or(ui::UiError::NotOnThisPlatform)?
         .open_url(&url)
         .map_err(refusal)
   }

   fn open_image(&mut self, url: String) -> Result<(), ui::UiError> {
      // `image` also lets through what is not on the web.
      if !url.starts_with("https://") || !self.plugin.permissions.image(&url) {
         return Err(ui::UiError::Refused);
      }
      crate::platform()
         .ok_or(ui::UiError::NotOnThisPlatform)?
         .open_image(&url)
         .map_err(refusal)
   }

   fn discord_texts(&mut self, asked: Vec<(String, String)>) -> Vec<String> {
      match crate::platform() {
         Some(platform) => platform.discord_texts(&asked),
         None => asked.into_iter().map(|(_, english)| english).collect(),
      }
   }
}

pub(crate) fn place_here() -> Place {
   let here = crate::platform().map_or_default(crate::Platform::here);
   Place {
      channel: here.channel.and_then(|id| id.parse().ok()),
      guild:   here.guild.and_then(|id| id.parse().ok()),
   }
}

/// Sends a press to the plugin that mounted the button with platform id `id`.
pub fn pressed(id: u64) {
   let setting = lock(&SETTING_KEYS).get(&id).cloned();
   match setting {
      Some((plugin, key)) => crate::press(&plugin, &key),
      None => send_mounted(id, None, UiEvent::Press),
   }
}

/// The slots `plugin` has a button in.
#[must_use]
pub fn slots(plugin: &str) -> Vec<MountSlot> {
   lock(&MOUNTS)
      .values()
      .filter_map(|mount| mount.placed.as_ref())
      .filter(|(owner, _)| owner == plugin)
      .map(|&(_, slot)| slot)
      .collect()
}

/// Presses the button `plugin` has in `slot`, and whether it has one.
#[must_use]
pub fn press_slot(plugin: &str, slot: MountSlot) -> bool {
   let id = lock(&MOUNTS).iter().find_map(|(&id, mount)| {
      let (owner, placed) = mount.placed.as_ref()?;
      (owner == plugin && *placed == slot).then_some(id)
   });
   id.inspect(|&id| pressed(id)).is_some()
}

/// A press on the dropdown row of button `id` sending `toggled` to `tag`.
pub fn menu_toggled(id: u64, tag: u32, on: bool) {
   send_mounted(id, Some(tag), UiEvent::Toggled(on));
}

fn send_mounted(id: u64, row: Option<u32>, event: UiEvent) {
   let Some((session, tag)) = lock(&MOUNTS)
      .get(&id)
      .and_then(|mount| Some((mount.session.upgrade()?, row.unwrap_or(mount.tag))))
   else {
      return;
   };
   let place = place_here();
   session.run(Box::new(move |accessor, exports| {
      Box::pin(async move {
         match exports.ui.as_ref() {
            Some(handler) => handler.call_on_event(accessor, tag, event, place).await,
            None => Ok(()),
         }
      })
   }));
}

#[cfg(test)]
mod tests {
   use std::sync::{
      Arc,
      Weak,
   };

   use super::{
      Draft,
      HELD,
      HeldRequest,
      Json,
      Lease,
      Links,
      PanelButtonId,
      Permissions,
      Vouched,
      button_ids,
      lock,
      remember,
      take_held,
      written,
   };
   use crate::discord::{
      Later,
      Verdict,
   };

   #[test]
   fn a_hold_nothing_waits_on_is_forgotten() {
      let waits = [u64::MAX - 1, u64::MAX].map(|token| {
         let verdict = Arc::new(Verdict::default());
         lock(&HELD).push(HeldRequest {
            session: Weak::new(),
            token,
            body: b"hi".to_vec(),
            changed: false,
            verdict: Arc::clone(&verdict),
         });
         Later::held(verdict)
      });
      let [ended, waiting] = waits;
      drop(ended);
      assert!(take_held(&mut lock(&HELD), &Weak::new(), u64::MAX - 1).is_none());
      assert!(take_held(&mut lock(&HELD), &Weak::new(), u64::MAX).is_some());
      drop(waiting);
   }

   #[test]
   fn a_response_writer_never_edits_the_tree_an_observer_reads() {
      let mut draft = Draft::new(200, br#"{"content":"hi"}"#.to_vec());
      let seen = draft.doc(false);
      assert!(seen.is_json);
      let second = draft.doc(false);
      assert!(Arc::ptr_eq(&seen.doc, &second.doc), "observers share it");
      let writer = draft.doc(true);
      assert!(
         !Arc::ptr_eq(&seen.doc, &writer.doc),
         "a writer after them gets a copy"
      );
      let writer_ptr = Arc::as_ptr(&writer.doc);
      drop(writer);
      assert_eq!(
         writer_ptr,
         Arc::as_ptr(&draft.doc(true).doc),
         "unretained writers share it"
      );
      let mut draft = Draft::new(200, b"not json".to_vec());
      assert!(!draft.doc(true).is_json);
   }

   #[test]
   fn a_finished_response_writer_keeps_its_snapshot() {
      let mut draft = Draft::new(200, br#"{"content":"accepted"}"#.to_vec());
      let first = Lease::new(&draft.doc(true).doc, true);
      let retained = first.root();
      first.end();
      drop(first);

      let next = Lease::new(&draft.doc(true).doc, true);
      next
         .root()
         .edit(|object| {
            object.insert("content".to_owned(), Json::from("pending"));
         })
         .expect("live writer");
      assert_eq!(
         retained.to_json().as_deref(),
         Some(r#"{"content":"accepted"}"#)
      );
      assert_eq!(
         next.root().to_json().as_deref(),
         Some(r#"{"content":"pending"}"#)
      );
   }

   #[test]
   fn gateway_links_only_vouch_for_surviving_members() {
      let before = r#"{"nested":{"value":"https://old.example","value":["https://kept.example"]}}"#;
      let permissions = Permissions::Declared(std::collections::BTreeSet::new());
      let mut vouched = Vouched::default();
      assert!(
         vouched
            .gateway_added(&permissions, before, r#""https://old.example""#)
            .is_some()
      );
      assert!(
         vouched
            .gateway_added(&permissions, before, r#""https://kept.example""#)
            .is_none()
      );
   }

   #[test]
   fn urls_a_plugin_fetched_from_discord_vouch_for_its_rewrite() {
      let before = r#"[{"content":"https://discord.com/old"}]"#;
      let after = r#"[{"content":"https://refill.example/page"}]"#;
      let permissions = Permissions::Declared(std::collections::BTreeSet::new());
      let mut vouched = Vouched::default();
      assert!(
         vouched.gateway_added(&permissions, before, after).is_some(),
         "a host nothing from Discord carried is refused"
      );
      remember(&Links::scan(
         r#"[{"content":"https://refill.example/page"}]"#,
      ));
      let mut vouched = Vouched::default();
      assert!(vouched.gateway_added(&permissions, before, after).is_none());
      let mut vouched = Vouched::default();
      assert!(
         vouched
            .gateway_added(
               &permissions,
               before,
               r#"[{"content":"https://refill.example/other"}]"#
            )
            .is_some(),
         "only the exact URL Discord sent is vouched for"
      );
   }

   /// A refused rewrite goes back to the accepted text by parsing it, which
   /// gives the hooks after it the tree that text was written from.
   #[test]
   fn a_tree_parses_back_from_its_text() {
      let tree = serde_json::json!({
         "big": u64::MAX,
         "small": i64::MIN,
         "float": 0.1,
         "huge": 1e300,
         "negative_zero": -0.0,
         "text": "\u{0}\u{1f}\"\\/\u{2028}\u{1f600}",
         "nested": [{"id": "1", "list": [], "map": {}}, null, true],
      });
      let back = serde_json::from_str::<Json>(&tree.to_string()).expect("JSON");
      assert_eq!(back, tree);
      assert_eq!(back.to_string(), tree.to_string());
      assert_eq!(written(&tree), Some(tree.to_string()));
   }

   #[test]
   fn the_depth_check_matches_serde_json() {
      for depth in [126, 127] {
         let text = format!("{}{}", "[".repeat(depth), "]".repeat(depth));
         let tree = serde_json::from_str::<Json>(&text).expect("parses");
         assert_eq!(written(&tree).as_deref(), Some(text.as_str()), "{depth} levels");
      }
      let mut tree = Json::Null;
      for _ in 0..128 {
         tree = Json::Array(vec![tree]);
      }
      let text = tree.to_string();
      assert!(serde_json::from_str::<Json>(&text).is_err());
      assert_eq!(written(&tree), None);
   }

   fn ids(pairs: &[(u32, u64)]) -> Vec<PanelButtonId> {
      pairs.iter().map(|&(tag, id)| PanelButtonId { tag, id }).collect()
   }

   #[test]
   fn buttons_keep_their_ids_across_redraws() {
      let mut next = 100;
      let mut fresh = || {
         next += 1;
         next
      };
      let held = button_ids(&[0, 1, 2, 3], &[], &mut fresh);
      assert_eq!(held, ids(&[(0, 101), (1, 102), (2, 103), (3, 104)]));
      // Redrawn the same, every button keeps its id.
      assert_eq!(button_ids(&[0, 1, 2, 3], &held, &mut fresh), held);
      // A button gone doesn't hand its id to the one after it.
      assert_eq!(
         button_ids(&[1, 2, 3], &held, &mut fresh),
         ids(&[(1, 102), (2, 103), (3, 104)])
      );
      // A new tag gets a new id, and repeated tags each keep one.
      assert_eq!(
         button_ids(&[5, 0, 0], &ids(&[(0, 101), (0, 107)]), &mut fresh),
         ids(&[(5, 105), (0, 101), (0, 107)])
      );
   }
}
