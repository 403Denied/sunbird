//! Sunbird pages in Discord's Settings.
//!
//! Phoenix builds its UI as a stream of UI-op batches from Rust to Java. This
//! module rewrites those batches to splice in nodes built from Phoenix's own
//! layouts, and answers view events on them. Injected nodes use ids from
//! `0x5000_0000`, far above the counter Rust allocates from.

mod actions;
mod batch;
mod cards;
mod code;
mod console;
mod haptics;
mod pages;
mod plugin;
mod render;
mod rows;
pub mod theme;
mod themes;
mod tree;
#[cfg(target_os = "android")] mod updater;

use std::{
   collections::{
      HashMap,
      HashSet,
   },
   sync::{
      Arc,
      LazyLock,
      Mutex,
      MutexGuard,
      OnceLock,
      PoisonError,
      atomic::{
         AtomicBool,
         AtomicU64,
         Ordering,
      },
      mpsc::{
         self,
         Sender,
      },
   },
   thread,
};

pub use haptics::observe_haptic;
use phoenix_runtime::PluginInfo;
use phoenix_themes::mobile::{
   MAX_RADIUS,
   RADIUS_STEP,
};
use phoenix_ui_mobile::{
   Op,
   Props,
};
pub use rows::is_radius;

use crate::{
   bridge::{
      self,
      Action,
      Sink,
   },
   settings::{
      actions::act,
      batch::{
         filter_dispatch,
         rewrite_ops,
      },
      tree::{
         SlotPool,
         Tree,
      },
   },
};

pub const FIRST_ID: i32 = 0x5000_0000;
/// The host drops motion slots at or above 65536, and Rust counts its own up
/// from 0, so phoenix takes them downward from the top.
const SLOT_END: i32 = 1 << 16;

// These are Phoenix asset names, including on Android builds that ship
// most icons in libapp instead of the density split.
const ICON_PLUGIN: &str = "res://ic_mana_puzzle_piece";
pub const ICON_CHECK: &str = "res://ic_mana_checkmark_large";
const ICON_RELOAD: &str = "res://ic_mana_retry";
const ICON_UNINSTALL: &str = "res://ic_mana_trash";
const ICON_CONSOLE: &str = "res://ic_mana_bug";
const ICON_FILE: &str = "res://ic_mana_file_up";
const ICON_THEMES: &str = "res://ic_mana_paint_palette";
const ICON_SETTINGS: &str = "res://ic_mana_settings";
const ICON_SEARCH: &str = "res://ic_mana_magnifying_glass";
const ICON_EXPORT: &str = "res://ic_mana_cloud_upload";

/// Plugins are named by their index in [`phoenix_runtime::plugins`] as of the
/// last render, which every install follows with a fresh one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Press {
   OpenMain,
   OpenPlugins,
   OpenUpdater,
   OpenConsole,
   OpenInstall,
   OpenImport(Import),
   Submit(Field),
   OpenPlugin(usize),
   /// A plugin's code page, and saving what it holds.
   EditCode(usize),
   SaveCode(usize),
   PickFile,
   /// Copies the plugin list, and applies one the user picks.
   ExportList,
   ImportList,
   /// Installs or uninstalls a plugin the site lists, by its index in
   /// [`phoenix_runtime::update::catalog`].
   Listed(usize),
   /// The same for a plugin one of [`phoenix_runtime::repos::list`] lists, by
   /// the repository's index there and the plugin's in its index.
   RepoListed(usize, usize),
   /// Removes a repository, by its index in [`phoenix_runtime::repos::list`].
   RemoveRepo(usize),
   /// Fetches every repository's plugin list again.
   RefetchRepos,
   Toggle(usize),
   Reload(usize),
   Uninstall(usize),
   /// A plugin's switch or button, by its index in [`PluginInfo::settings`].
   Setting(usize, usize),
   /// A plugin's select setting, which opens the sheet of its options.
   OpenSelect(usize, usize),
   /// Option `option` of a plugin's multi-select setting.
   Choose(usize, usize, usize),
   /// Asks the site for Sunbird and plugin updates, and on Android for a
   /// newer Discord.
   CheckUpdates,
   /// Apply the pending update in-app (OTA plugins / APK self-updater).
   ApplyUpdate,
   /// The site, to get the update [`crate::update`] found.
   OpenSite,
   /// The page that updates Discord itself, and starting that update.
   OpenDiscordUpdate,
   StartDiscordUpdate,
   /// A progress bar's track, which reports its width for its fill's spring.
   Measure,
   OpenThemes,
   /// A pack card: shows pack `index` of [`crate::icons::packs`], or
   /// Discord's own icons for `None`.
   SelectIconPack(Option<usize>),
   /// Imports an icon pack from a file the picker returns.
   PickIcon,
   /// A pack's page, by its index in [`crate::icons::packs`].
   OpenIconPack(usize),
   /// Deletes a pack by the same index.
   DeleteIconPack(usize),
   /// A theme's page, by its index in [`crate::themes::looks::list`].
   OpenTheme(usize),
   /// Shows a theme by the same index, or Discord's colors when it is showing.
   ToggleTheme(usize),
   DeleteTheme(usize),
   /// A press on `@param` `at` of theme `theme`, by their indexes in the list
   /// and its params: its switch, or option `option` of its select.
   ThemeParam(usize, usize, usize),
   PickTheme,
   ToggleExpandComposer,
   ToggleStaff,
   ToggleRemoteShell,
   /// Switches between the stable and prerelease update channels.
   ToggleChannel,
   /// Whether the install page leaves out the plugins that are already on.
   ToggleHideInstalled,
   /// A plugin's row under Sunbird's in Discord's Settings list, by its id.
   PluginEntry(u64),
   Back,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PageKind {
   Main,
   Plugins,
   Updater,
   Console,
   Install,
   Import(Import),
   Plugin(usize),
   Code(usize),
   DiscordUpdate,
   Themes,
   Theme(usize),
   IconPack(usize),
}

/// What the UI thread hands to the worker. UI ops must not be sent from the
/// main thread, where Rust may hold the UI lock while it waits on Java.
enum Job {
   Press(Press),
   NavigateTo(usize),
   /// A text field's contents after an edit.
   Draft(Field, String),
   /// File, slider node, and the requested percent (cleared if saving failed).
   Radius(Arc<str>, i32, Option<u16>),
   Haptic(Box<str>),
   Log,
   /// The file picker's answer, for a plugin or a theme.
   Picked(crate::picker::Picked),
   PickedTheme(crate::picker::Picked),
   PickedIcon(crate::picker::Picked),
   /// The value picked for a plugin's select setting, by its name and the
   /// setting's key: the settings can change while the sheet is open.
   Chosen(String, String, String),
   /// Something the open pages show changed.
   Refresh,
   /// Phoenix redrawn Settings for another light/dark theme.
   ThemeChanged,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Import {
   Plugin,
   Theme,
   Icons,
   Repositories,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Search {
   Plugins,
   Catalog,
   Themes,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Field {
   Eval,
   Install,
   ThemeUrl,
   IconUrl,
   Search(Search),
   /// A number or color `@param`, indexed like [`Press::ThemeParam`].
   ThemeParam(usize, usize),
   /// A plugin repository to add.
   Repository,
   /// A text or number setting, indexed like [`Press::Setting`].
   Setting(usize, usize),
   /// A plugin's code, by its index in [`phoenix_runtime::plugins`].
   Code(usize),
}

/// Nodes updated in place, so typing is not interrupted.
#[derive(Clone, PartialEq, Eq)]
enum Slot {
   Input(Field),
   Log,
   Radius(Arc<str>),
}

/// The Sunbird section in the Settings list.
struct Entry {
   root: i32,
   ids:  Vec<i32>,
}

struct Page {
   root:     i32,
   ids:      Vec<i32>,
   kind:     PageKind,
   content:  i32,
   slots:    Vec<(i32, Slot)>,
   /// The built sections, to update in place when a rerender keeps their shape.
   trees:    Vec<Tree>,
}

/// The open Settings screen and what phoenix added to it.
struct Screen {
   list:      i32,
   rows:      Option<Rows>,
   navigator: Option<Navigator>,
   header:    Option<Props>,
   stack:     Vec<Page>,
}

/// Rust's own rows in the list and pages on the navigator, kept current
/// from its batches.
struct Rows {
   rust:   Vec<i32>,
   search: Option<i32>,
   entry:  Entry,
}

struct Navigator {
   id:         i32,
   rust_pages: Option<Vec<i32>>,
}

impl Screen {
   fn navigator_id(&self) -> Option<i32> {
      self.navigator.as_ref().map(|navigator| navigator.id)
   }

   fn rust_pages(&self) -> Option<&[i32]> {
      self.navigator.as_ref()?.rust_pages.as_deref()
   }
}

struct Settings {
   next_id:        i32,
   slots:          SlotPool,
   /// Motion words for nodes built since the last batch went out. They run
   /// after the batch attaches those nodes.
   motion:         Vec<i32>,
   navigators:     HashSet<i32>,
   screen:         Option<Screen>,
   handlers:       HashMap<i32, Press>,
   plugins:        Vec<PluginInfo>,
   drafts:         HashMap<Field, String>,
   /// The line nodes in each console log box, replaced on every refresh.
   log_rows:       HashMap<i32, Vec<i32>>,
   /// A counter for `forceValue`, which the host applies when it changes.
   force_seq:      i64,
   /// What the last install did, shown on the install page.
   install_status: Option<(String, i64)>,
   /// What the last theme import or delete did, shown on the Themes page.
   theme_status:   Option<(String, i64)>,
   /// Site plugins downloading now, whose rows offer no button meanwhile.
   installing:     Vec<String>,
   /// Whether the install page leaves out the plugins that are already installed.
   hide_installed: bool,
   /// Whether a repository is being added now. Only one is at a time.
   adding_repo:    bool,
}

static SETTINGS: LazyLock<Mutex<Settings>> = LazyLock::new(|| {
   Mutex::new(Settings {
      next_id:        FIRST_ID,
      slots:          SlotPool {
         next:  SLOT_END,
         free:  Vec::new(),
         owned: HashMap::new(),
      },
      motion:         Vec::new(),
      navigators:     HashSet::new(),
      screen:         None,
      handlers:       HashMap::new(),
      plugins:        Vec::new(),
      drafts:         HashMap::new(),
      log_rows:       HashMap::new(),
      force_seq:      1 << 40,
      install_status: None,
      theme_status:   None,
      installing:     Vec::new(),
      hide_installed: false,
      adding_repo:    false,
   })
});

static WORKER: OnceLock<Sender<Job>> = OnceLock::new();
/// Set while a [`Job::Log`] is queued, so a burst of lines costs one update.
static LOG_QUEUED: AtomicBool = AtomicBool::new(false);

fn settings() -> MutexGuard<'static, Settings> {
   SETTINGS.lock().unwrap_or_else(PoisonError::into_inner)
}

struct SettingsSink;

impl Sink for SettingsSink {
   fn ops(&self, batch: &[u8]) -> Action {
      rewrite_ops(batch)
   }

   fn dispatch(&self, frame: &[u8]) -> Action {
      filter_dispatch(frame)
   }
}

/// Hooks the UI bridge and starts the worker that answers presses.
pub fn start() {
   let (sender, receiver) = mpsc::channel::<Job>();
   if WORKER.set(sender).is_err() {
      log::warn!("settings: already started");
      return;
   }
   bridge::install(Box::new(SettingsSink));
   thread::spawn(move || {
      let mut haptics = haptics::Haptics::load();
      for mut job in receiver {
         act(&mut job, &mut haptics);
         let plugins = matches!(
            job,
            Job::Press(_)
            | Job::Picked(_)
            | Job::PickedTheme(_)
            | Job::PickedIcon(_)
            | Job::Chosen(..)
            | Job::Refresh
         )
         .then(phoenix_runtime::plugins);
         let ops = {
            let mut state = settings();
            if let Some(plugins) = plugins {
               let old = state
                  .plugins
                  .iter()
                  .map(|plugin| plugin.name.clone())
                  .collect::<Vec<_>>();
               state.plugins = plugins;
               let names = state
                  .plugins
                  .iter()
                  .map(|plugin| plugin.name.clone())
                  .collect::<Vec<_>>();
               state.drafts.retain(|field, _| {
                  match *field {
                     Field::Eval
                     | Field::Install
                     | Field::Repository
                     | Field::ThemeUrl
                     | Field::IconUrl
                     | Field::Search(_)
                     | Field::ThemeParam(..) => true,
                     Field::Setting(index, _) | Field::Code(index) => {
                        old.get(index)
                           .is_some_and(|name| names.get(index).is_some_and(|new| new == name))
                     },
                  }
               });
            }
            let mut ops = state.run(job);
            if !state.motion.is_empty() {
               ops.push(Op::Motion {
                  words: std::mem::take(&mut state.motion),
               });
            }
            ops
         };
         if !ops.is_empty() && !bridge::apply_ops(ops) {
            log::warn!("settings: the UI update did not apply");
         }
      }
   });
   #[cfg(target_os = "android")]
   thread::spawn(|| {
      // Sunbird's banner first, since a banner replaces the one showing.
      phoenix_runtime::update::check_and_notify();
      crate::discord_update::check();
   });
   #[cfg(not(target_os = "android"))]
   phoenix_runtime::update::check();
}

/// Opens the Discord update page on the worker, over Updater.
#[cfg(target_os = "android")]
fn open_discord_update() {
   if let Some(worker) = WORKER.get() {
      let _ = worker.send(Job::Press(Press::OpenUpdater));
      let _ = worker.send(Job::Press(Press::OpenDiscordUpdate));
   }
}

/// A plugin's row under Sunbird's in Discord's Settings list
/// (`phoenix.ui.addSettingsEntry`).
struct PluginEntry {
   id:     u64,
   plugin: String,
   label:  String,
   icon:   String,
}

static ENTRIES: Mutex<Vec<PluginEntry>> = Mutex::new(Vec::new());

/// Adds `plugin`'s row, shown from the next time Settings opens. Returns its
/// id, which its presses carry.
pub fn add_entry(plugin: String, label: String, icon: Option<String>) -> u64 {
   static NEXT: AtomicU64 = AtomicU64::new(1);
   let id = NEXT.fetch_add(1, Ordering::Relaxed);
   ENTRIES
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .push(PluginEntry {
         id,
         plugin,
         label,
         icon: icon.unwrap_or_else(|| ICON_PLUGIN.to_owned()),
      });
   id
}

pub fn remove_entry(id: u64) {
   ENTRIES
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .retain(|entry| entry.id != id);
}

pub fn forget_entries(plugin: &str) {
   ENTRIES
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .retain(|entry| entry.plugin != plugin);
}

/// The rows plugins added, as `(id, label, icon)` in the order they came.
fn plugin_entries() -> Vec<(u64, String, String)> {
   ENTRIES
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .iter()
      .map(|entry| (entry.id, entry.label.clone(), entry.icon.clone()))
      .collect()
}

/// A new paint or base changes the entry and navigator shell too.
pub fn repaint() {
   send(Job::ThemeChanged);
}

/// Sets select setting `key` of `plugin` to `value`, from the sheet of its
/// options.
pub fn choose(plugin: String, key: String, value: String) {
   send(Job::Chosen(plugin, key, value));
}

/// Rebuilds the open pages, for state that changed outside them.
pub fn refresh() {
   if let Some(worker) = WORKER.get() {
      let _ = worker.send(Job::Refresh);
   }
}

/// Refreshes the console page's log, if one is open.
pub fn log_changed() {
   if LOG_QUEUED.swap(true, Ordering::Relaxed) {
      return;
   }
   if let Some(worker) = WORKER.get()
      && worker.send(Job::Log).is_err()
   {
      LOG_QUEUED.store(false, Ordering::Relaxed);
   }
}

/// Hands the file picker's answer for a plugin to the worker.
pub fn picked(picked: crate::picker::Picked) {
   send(Job::Picked(picked));
}

/// Hands the file picker's answer for a theme to the worker.
pub fn picked_theme(picked: crate::picker::Picked) {
   send(Job::PickedTheme(picked));
}

/// Hands the file picker's answer for an icon pack to the worker.
pub fn picked_icon(picked: crate::picker::Picked) {
   send(Job::PickedIcon(picked));
}

fn send(job: Job) {
   if let Some(worker) = WORKER.get()
      && worker.send(job).is_err()
   {
      log::warn!("settings: the worker stopped");
   }
}
