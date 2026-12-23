//! The runtime calls behind presses, submits and picked files.

use std::sync::atomic::Ordering;

use phoenix_runtime::{
   Chosen,
   Control,
   PluginInfo,
   installer::Installed,
   repos::{
      self,
      Fetch,
      Repo,
   },
   update::Catalog,
};
use phoenix_themes::{
   Param,
   ParamKind,
   Picked,
};
use serde_json::Value;

use crate::settings::{
   Field,
   Job,
   LOG_QUEUED,
   Press,
   WORKER,
   settings,
   theme::Color,
};

fn plugin(index: usize) -> Option<PluginInfo> {
   settings().plugins.get(index).cloned()
}

/// Makes the runtime calls `job` asks for. They take the engine lock, so they
/// run before the settings lock is taken.
pub fn act(job: &mut Job, haptics: &mut super::haptics::Haptics) {
   match *job {
      Job::Haptic(ref kind) => haptics.remember(kind),
      Job::Radius(ref file, _, ref mut percent) => {
         *percent = percent.filter(|&value| crate::themes::looks::set_radius(file, value));
      },
      Job::Log => LOG_QUEUED.store(false, Ordering::Relaxed),
      Job::NavigateTo(_) | Job::Draft(..) | Job::Refresh | Job::ThemeChanged => {},
      Job::Chosen(ref name, ref key, ref value) => {
         // Gone when the plugin offers other options by now.
         let offered = phoenix_runtime::plugins()
            .into_iter()
            .find(|plugin| plugin.name == *name)
            .and_then(|plugin| plugin.settings.into_iter().find(|setting| setting.key == *key))
            .is_some_and(|setting| offers(&setting.control, value));
         if offered {
            haptics.play();
            phoenix_runtime::set_setting(name, key, Chosen::Text(value.clone()));
         }
      },
      Job::PickedIcon(ref picked) => {
         match picked {
            Ok(Some((file, bytes))) => icon_status(install_icon(file, bytes)),
            Ok(None) => {},
            Err(err) => {
               log::error!("file picker: {err}");
               icon_status(Err(format!("The file picker failed: {err}")));
            },
         }
      },
      Job::PickedTheme(ref picked) => {
         let result = match picked {
            Ok(Some((file, bytes))) => crate::themes::looks::import(file, bytes),
            Ok(None) => return,
            Err(err) => Err(format!("The file picker failed: {err}")),
         };
         theme_status(result);
      },
      Job::Picked(ref picked) => {
         match picked {
            Ok(Some((file, bytes))) => {
               let file = if file.is_empty() { "plugin.js" } else { file };
               installed(phoenix_runtime::install_file(file, bytes.clone()), file);
            },
            Ok(None) => {},
            Err(err) => {
               log::error!("file picker: {err}");
               settings().install_status = Some((
                  format!("The file picker failed: {err}"),
                  Color::Error.argb(),
               ));
            },
         }
      },
      Job::Press(pressed) => {
         if feedback(pressed) {
            haptics.play();
         }
         press(pressed);
      },
   }
}

/// Whether select `control` has an option with `value`.
fn offers(control: &Control, value: &str) -> bool {
   matches!(control, Control::Select { options, .. }
      if options.iter().any(|option| option.value == value))
}

const fn feedback(pressed: Press) -> bool {
   matches!(
      pressed,
      Press::Toggle(_)
         | Press::Setting(..)
         | Press::OpenSelect(..)
         | Press::Choose(..)
         | Press::ToggleExpandComposer
         | Press::ToggleStaff
         | Press::ToggleRemoteShell
         | Press::ToggleChannel
         | Press::ToggleTheme(_)
         | Press::SelectIconPack(_)
         | Press::ThemeParam(..)
         | Press::ToggleHideInstalled
         | Press::OpenPlugin(_)
         | Press::Listed(_)
         | Press::RepoListed(..)
   )
}

fn submit(field: Field) {
   // The editor is multiline: Enter is a newline there, and Save saves.
   if matches!(field, Field::Code(_)) {
      return;
   }
   // Search boxes keep their text: "go" only dismisses the keyboard, and the
   // next keystroke still filters.
   if matches!(field, Field::Search(_)) {
      if let Err(err) = crate::host::send(crate::host::Method::KeyboardDismiss, &[], Vec::new()) {
         log::warn!("settings: the keyboard stays up: {err}");
      }
      return;
   }
   let Some(draft) = settings().drafts.remove(&field) else {
      return;
   };
   let input = draft.trim();
   match field {
      Field::Eval if !input.is_empty() => phoenix_runtime::evaluate(input),
      Field::Install if !input.is_empty() => {
         installed(phoenix_runtime::install(input), input);
      },
      Field::ThemeUrl if !input.is_empty() => theme_status(crate::themes::looks::download(input)),
      Field::IconUrl if !input.is_empty() => icon_status(download_icon(input)),
      Field::ThemeParam(theme, at) => pick_param(theme, at, |param, _| typed(param, input)),
      Field::Repository if !input.is_empty() => add_repo(draft.clone()),
      Field::Setting(index, at) => {
         let Some(plugin) = plugin(index) else {
            return;
         };
         let Some(setting) = plugin.settings.get(at) else {
            return;
         };
         let value = match setting.control {
            Control::Text(_) | Control::Secret(_) => Chosen::Text(draft.clone()),
            Control::Color(_) => {
               let digits = input.strip_prefix('#').unwrap_or(input);
               Chosen::Text(format!("#{digits}"))
            },
            Control::Number(_) | Control::Slider { .. } => {
               let Ok(number) = input.parse::<f64>() else {
                  log::error!(
                     "[{}] {}: {input:?} is not a number",
                     plugin.name,
                     setting.key
                  );
                  return;
               };
               Chosen::Number(number)
            },
            Control::Switch(_)
            | Control::Select { .. }
            | Control::Multi { .. }
            | Control::Button
            | Control::Notice { .. }
            | Control::Shortcut { .. } => return,
         };
         phoenix_runtime::set_setting(&plugin.name, &setting.key, value);
      },
      Field::Eval
      | Field::Install
      | Field::ThemeUrl
      | Field::IconUrl
      | Field::Repository
      | Field::Search(_)
      | Field::Code(_) => {},
   }
}

#[expect(clippy::too_many_lines, reason = "one arm per press")]
fn press(pressed: Press) {
   match pressed {
      Press::Submit(field) => submit(field),
      Press::PickFile => crate::picker::pick(crate::settings::picked),
      Press::PickTheme => crate::picker::pick(crate::settings::picked_theme),
      Press::ExportList => export_list(),
      Press::ImportList => crate::picker::pick(import_list),
      Press::ToggleTheme(index) => toggle_theme(index),
      Press::DeleteTheme(index) => delete_theme(index),
      Press::ThemeParam(theme, at, option) => {
         pick_param(theme, at, |param, picked| press_value(param, picked, option));
      },
      // The editor starts from the plugin's code, kept as the field's draft.
      Press::EditCode(index) => {
         if let Some(plugin) = plugin(index)
            && let Some(source) = phoenix_runtime::source(&plugin.name)
         {
            settings().drafts.insert(Field::Code(index), source);
         }
      },
      Press::SaveCode(index) => {
         let draft = settings().drafts.get(&Field::Code(index)).cloned();
         if let (Some(plugin), Some(source)) = (plugin(index), draft) {
            match phoenix_runtime::save_source(&plugin.name, source) {
               Ok(()) => log::info!("saved {} and restarted it", plugin.name),
               Err(err) => {
                  log::error!("saving {} failed: {err}", plugin.name);
                  let _ = crate::picker::toast(&err.to_string());
               },
            }
         }
      },
      Press::Toggle(index) => {
         if let Some(plugin) = plugin(index) {
            phoenix_runtime::set_enabled(&plugin.name, !plugin.state.is_on());
         }
      },
      Press::Reload(index) => {
         if let Some(plugin) = plugin(index) {
            phoenix_runtime::reload(&plugin.name);
         }
      },
      Press::Uninstall(index) => {
         if let Some(plugin) = plugin(index) {
            match phoenix_runtime::uninstall(&plugin.name) {
               Ok(outcome) => log::info!("{}", uninstalled(&plugin.name, outcome)),
               Err(err) => log::error!("uninstall failed: {err}"),
            }
         }
      },
      Press::Setting(index, at) => {
         let Some(plugin) = plugin(index) else {
            return;
         };
         match plugin
            .settings
            .get(at)
            .map(|setting| (&setting.key, &setting.control))
         {
            Some((key, Control::Switch(on))) => {
               phoenix_runtime::set_setting(&plugin.name, key, Chosen::Switch(!on));
            },
            Some((key, Control::Button)) => phoenix_runtime::press(&plugin.name, key),
            _ => {},
         }
      },
      Press::OpenSelect(index, at) => {
         if let Some(plugin) = plugin(index)
            && let Some(setting) = plugin.settings.get(at)
            && let Control::Select { options, chosen } = &setting.control
            && !options.is_empty()
         {
            crate::patches::menu::open_setting(&plugin.name, &setting.key, options, chosen);
         }
      },
      Press::Choose(index, at, option) => {
         if let Some(plugin) = plugin(index)
            && let Some(setting) = plugin.settings.get(at)
            && let Some(value) = setting.control.pick(option)
         {
            phoenix_runtime::set_setting(&plugin.name, &setting.key, value);
         }
      },
      Press::Listed(index) => listed(index),
      Press::RepoListed(repo, index) => repo_listed(repo, index),
      Press::RemoveRepo(index) => remove_repo(index),
      Press::RefetchRepos => repos::fetch_all(true),
      Press::CheckUpdates => check_updates(),
      Press::ApplyUpdate => {
         phoenix_runtime::update::apply();
      },
      Press::OpenSite => {
         if let Err(err) = crate::picker::open(phoenix_runtime::update::SITE) {
            log::error!("opening {}: {err}", phoenix_runtime::update::SITE);
         }
      },
      Press::ToggleExpandComposer => {
         phoenix_runtime::set_expand_composer_enabled(!phoenix_runtime::expand_composer_enabled());
         crate::patches::arrange_composer();
      },
      Press::ToggleStaff => {
         phoenix_runtime::set_staff_enabled(!phoenix_runtime::staff_enabled());
      },
      Press::ToggleRemoteShell => {
         phoenix_runtime::set_remote_shell_enabled(!phoenix_runtime::remote_shell_enabled());
      },
      Press::ToggleChannel => toggle_channel(),
      Press::SelectIconPack(index) => select_icon_pack(index),
      Press::DeleteIconPack(index) => delete_icon_pack(index),
      Press::PickIcon => crate::picker::pick(crate::settings::picked_icon),
      Press::ToggleHideInstalled => {
         let mut settings = settings();
         settings.hide_installed = !settings.hide_installed;
      },
      Press::OpenInstall => {
         phoenix_runtime::update::fetch_catalog();
         repos::fetch_all(false);
      },
      Press::StartDiscordUpdate => {
         #[cfg(target_os = "android")]
         crate::discord_update::start();
      },
      Press::PluginEntry(id) => crate::js::settings_entry_pressed(id),
      Press::OpenMain
      | Press::OpenPlugins
      | Press::OpenUpdater
      | Press::OpenImport(_)
      | Press::OpenThemes
      | Press::OpenIconPack(_)
      | Press::OpenConsole
      | Press::OpenPlugin(_)
      | Press::OpenTheme(_)
      | Press::OpenDiscordUpdate
      | Press::Measure
      | Press::Back => {},
   }
}

fn export_list() {
   let copied = phoenix_runtime::plugin_list::export()
      .map_err(|err| err.to_string())
      .and_then(|json| crate::picker::copy(&json));
   match copied {
      Ok(()) => {
         phoenix_runtime::toast(&format!(
            "Copied your plugin list, save it as {} to share it",
            phoenix_runtime::plugin_list::FILE_NAME
         ));
      },
      Err(err) => {
         log::error!("export plugin list: {err}");
         phoenix_runtime::toast(&format!("Export failed: {err}"));
      },
   }
}

/// Runs on the picker's thread, since the import asks first and waits.
fn import_list(picked: crate::picker::Picked) {
   let imported = match picked {
      Ok(Some((_, bytes))) => {
         phoenix_runtime::plugin_list::import(&bytes).map_err(|err| err.to_string())
      },
      Ok(None) => return,
      Err(err) => Err(format!("the file picker failed: {err}")),
   };
   match imported {
      Ok(Some(done)) => {
         log::info!("{done}");
         phoenix_runtime::toast(&done.to_string());
      },
      Ok(None) => {},
      Err(err) => {
         log::error!("import plugin list: {err}");
         phoenix_runtime::toast(&format!("Import failed: {err}"));
      },
   }
}

/// Downloads the icon pack at `url` and shows it.
fn download_icon(url: &str) -> Result<String, String> {
   let home = phoenix_runtime::state()
      .map(|state| state.home.clone())
      .ok_or("Phoenix has not started")?;
   let name = crate::icons::download(&home, url)?;
   crate::icons::flush();
   Ok(format!("Imported {name}"))
}

/// Installs the icon pack file the picker returned.
fn install_icon(file: &str, bytes: &[u8]) -> Result<String, String> {
   let home = phoenix_runtime::state()
      .map(|state| state.home.clone())
      .ok_or("Phoenix has not started")?;
   let hint = file.trim_end_matches(".json");
   let name = crate::icons::install(&home, hint, bytes)?;
   crate::icons::flush();
   Ok(format!("Imported {name}"))
}

/// Shows an icon import's outcome as a toast, and keeps a failure in the log.
fn icon_status(result: Result<String, String>) {
   match result {
      Ok(done) => {
         let _ = crate::picker::toast(&done);
      },
      Err(err) => {
         log::error!("icons: {err}");
         let _ = crate::picker::toast(&err);
      },
   }
}

/// Shows icon pack `index`, or Discord's own icons, and keeps it for the
/// next start.
fn select_icon_pack(index: Option<usize>) {
   let folder = index.and_then(|index| {
      crate::icons::packs()
         .get(index)
         .map(|pack| pack.folder.clone())
   });
   let Some(home) = phoenix_runtime::state().map(|state| state.home.clone()) else {
      return;
   };
   let result = folder.map_or_else(
      || crate::icons::set_active(&home, None),
      |folder| crate::icons::toggle(&home, &folder),
   );
   if let Err(err) = result {
      log::error!("icons: {err}");
      return;
   }
   crate::icons::flush();
}

/// Deletes pack `index` and shows what is left.
fn delete_icon_pack(index: usize) {
   let Some(pack) = crate::icons::packs().get(index).cloned() else {
      return;
   };
   let Some(home) = phoenix_runtime::state().map(|state| state.home.clone()) else {
      return;
   };
   let result = crate::icons::remove(&home, &pack.folder);
   crate::icons::flush();
   if let Err(err) = result {
      log::error!("icons: {err}");
      let _ = crate::picker::toast(&err);
   }
}

fn toggle_theme(index: usize) {
   use crate::themes::looks::{
      self,
      Owner,
   };
   let Some(theme) = looks::list().into_iter().nth(index) else {
      return;
   };
   if looks::active_file().as_deref() == Some(theme.file.as_str()) {
      looks::clear();
   } else if let Err(err) = looks::apply_file(Owner::Settings, &theme.file) {
      theme_status(Err(err));
   }
}

/// Saves what `value` picks for parameter `at` of the theme showing, once
/// the parameter takes it and it differs from what is picked now.
fn pick_param(theme: usize, at: usize, value: impl FnOnce(&Param, &Picked) -> Option<Value>) {
   use crate::themes::looks;
   let Some((file, param)) = looks::list().into_iter().nth(theme).and_then(|theme| {
      let param = theme.params.into_iter().nth(at)?;
      Some((theme.file, param))
   }) else {
      return;
   };
   let mut picked = looks::picked(&file);
   let Some(value) = value(&param, &picked).and_then(|value| param.accept(&value)) else {
      return;
   };
   if param.value(&picked) != value {
      picked.insert(param.name, value);
      looks::set_picked(&file, picked);
   }
}

/// What a press on `param` picks: the other state of a switch, or option
/// `option` of a select.
fn press_value(param: &Param, picked: &Picked, option: usize) -> Option<Value> {
   match &param.kind {
      ParamKind::Switch { .. } => Some(Value::Bool(param.value(picked) != Value::Bool(true))),
      ParamKind::Select { options } => options.get(option).cloned().map(Value::String),
      ParamKind::Number { .. } | ParamKind::Color { .. } => None,
   }
}

/// What typed `text` gives a number or color parameter. A color takes six
/// digits only, so "#123" on the way to "#123456" applies nothing.
fn typed(param: &Param, text: &str) -> Option<Value> {
   match param.kind {
      ParamKind::Number { .. } => {
         serde_json::Number::from_f64(text.parse().ok()?).map(Value::Number)
      },
      ParamKind::Color { .. } => {
         let digits = text.strip_prefix('#').unwrap_or(text);
         (digits.len() == 6).then(|| Value::String(format!("#{digits}")))
      },
      ParamKind::Switch { .. } | ParamKind::Select { .. } => None,
   }
}

/// The first press arms a theme's Delete and the second deletes it.
fn delete_theme(index: usize) {
   let Some(theme) = crate::themes::looks::list().into_iter().nth(index) else {
      return;
   };
   theme_status(crate::themes::looks::delete(&theme.file));
}

/// Logs a theme import or delete and keeps it for the Themes page.
fn theme_status(result: Result<String, String>) {
   let status = match result {
      Ok(done) => {
         log::info!("themes: {done}");
         (format!("{done}."), Color::String.argb())
      },
      Err(err) => {
         log::warn!("themes: {err}");
         (err, Color::Error.argb())
      },
   };
   settings().theme_status = Some(status);
}

/// Saves the other update channel and asks it for updates, which offer its
/// loader even when it is older than this one.
fn toggle_channel() {
   use phoenix_runtime::update::{
      self,
      Channel,
   };
   let next = match update::channel() {
      Channel::Stable => Channel::Prerelease,
      Channel::Prerelease => Channel::Stable,
   };
   match update::select_channel(next) {
      Ok(()) => update::check_now(),
      Err(err) => {
         log::error!("switching to {}: {err}", next.name());
         let _ = crate::picker::toast(&format!("Couldn't switch channels: {err}"));
      },
   }
}

/// Sunbird's and its plugins' updates, and on Android Discord's.
fn check_updates() {
   phoenix_runtime::update::check_now();
   #[cfg(target_os = "android")]
   std::thread::spawn(crate::discord_update::check);
}

/// Installs a plugin the site lists, or uninstalls a downloaded copy. One
/// bundled in the APK stays.
fn listed(index: usize) {
   let Catalog::Loaded(listed) = phoenix_runtime::update::catalog() else {
      return;
   };
   let Some(plugin) = listed.get(index) else {
      return;
   };
   let present = settings()
      .plugins
      .iter()
      .find(|other| other.name == plugin.name)
      .cloned();
   match present {
      None => {
         let name = plugin.name.clone();
         download(plugin.name.clone(), move || {
            phoenix_runtime::update::install_listed(&name)
         });
      },
      Some(info) if info.installed && !repos::sources().contains_key(&info.name) => {
         uninstall_listed(&info.name);
      },
      Some(_) => {},
   }
}

/// The same for a plugin a repository lists. Only a copy that came from that
/// repository is its to uninstall.
fn repo_listed(repo: usize, index: usize) {
   let Some(Repo {
      url,
      state: Fetch::Loaded(listed),
   }) = repos::list().into_iter().nth(repo)
   else {
      return;
   };
   let Some(plugin) = listed.into_iter().nth(index) else {
      return;
   };
   let present = settings()
      .plugins
      .iter()
      .find(|other| other.name == plugin.name)
      .cloned();
   match (present, plugin.download) {
      (None, Some(from)) => {
         let name = plugin.name.clone();
         download(plugin.name, move || repos::install(&url, &name, &from));
      },
      (Some(info), _) if info.installed && repos::sources().get(&info.name) == Some(&url) => {
         uninstall_listed(&info.name);
      },
      _ => {},
   }
}

fn remove_repo(index: usize) {
   let Some(repo) = repos::list().into_iter().nth(index) else {
      return;
   };
   let status = match repos::remove(&repo.url) {
      Ok(()) => {
         (
            format!("Removed repository {}.", repo.label()),
            Color::String.argb(),
         )
      },
      Err(err) => {
         log::error!("removing repository {}: {err}", repo.url);
         (
            format!("Could not remove the repository: {err}"),
            Color::Error.argb(),
         )
      },
   };
   settings().install_status = Some(status);
}

/// Adds the repository typed as `draft` once the user confirms it, off the
/// worker, since the sheet waits for an answer and adding one downloads its
/// plugin list. A failed or canceled add puts the text back as the field's
/// draft, so submitting it again tries again. One submitted while another is
/// still being added stays the field's draft, to submit once that one is done.
fn add_repo(draft: String) {
   {
      let mut state = settings();
      if state.adding_repo {
         state.drafts.insert(Field::Repository, draft);
         return;
      }
      state.adding_repo = true;
   }
   std::thread::spawn(move || {
      let input = draft.trim();
      if !confirm_repo(input) {
         let mut state = settings();
         state.adding_repo = false;
         state.drafts.entry(Field::Repository).or_insert(draft);
         drop(state);
         return;
      }
      settings().install_status =
         Some(("Adding the repository...".to_owned(), Color::Muted.argb()));
      if let Some(worker) = WORKER.get() {
         let _ = worker.send(Job::Refresh);
      }
      let added = repos::add(input);
      if let Err(err) = &added {
         log::error!("adding repository {input}: {err}");
      }
      let mut state = settings();
      state.adding_repo = false;
      state.install_status = Some(match added {
         Ok(url) => {
            (
               format!("Added repository {}.", repos::label(&url)),
               Color::String.argb(),
            )
         },
         Err(err) => {
            let status = (
               format!("Could not add the repository: {err}"),
               Color::Error.argb(),
            );
            state.drafts.entry(Field::Repository).or_insert(draft);
            status
         },
      });
      drop(state);
      if let Some(worker) = WORKER.get() {
         let _ = worker.send(Job::Refresh);
      }
   });
}

/// Asks before adding repository `input`, since its plugins run with the
/// user's Discord session and nobody has checked them.
fn confirm_repo(input: &str) -> bool {
   use crate::patches::menu::{
      MenuItem,
      SheetBody,
      show,
   };
   let item = |label: &str, danger| {
      MenuItem {
         label: label.to_owned(),
         icon: None,
         danger,
      }
   };
   let body = SheetBody {
      text:      format!(
         "Plugins from {input} run inside Discord as you: they can read your messages, send \
          messages and change your account. Sunbird does not review them. Add it only if you \
          trust whoever runs it."
      ),
      monospace: false,
      highlight: false,
   };
   show(Some("Add this repository?".to_owned()), Some(body), vec![
      item("Add repository", true),
      item("Cancel", false),
   ]) == Some(0)
}

/// Runs `install` for plugin `name` off the worker, so the page shows the
/// download while it runs and a second tap finds it underway.
fn download(
   name: String,
   install: impl FnOnce() -> Result<Installed, phoenix_runtime::Error> + Send + 'static,
) {
   {
      let mut state = settings();
      if state.installing.contains(&name) {
         return;
      }
      state.installing.push(name.clone());
   }
   std::thread::spawn(move || {
      installed(install(), &name);
      settings().installing.retain(|other| *other != name);
      if let Some(worker) = WORKER.get() {
         let _ = worker.send(Job::Refresh);
      }
   });
}

fn uninstall_listed(name: &str) {
   let status = match phoenix_runtime::uninstall(name) {
      Ok(outcome) => {
         (
            format!("{}.", uninstalled(name, outcome)),
            Color::String.argb(),
         )
      },
      Err(err) => (format!("Uninstall failed: {err}"), Color::Error.argb()),
   };
   settings().install_status = Some(status);
}

fn uninstalled(name: &str, outcome: phoenix_runtime::Uninstalled) -> String {
   match outcome {
      phoenix_runtime::Uninstalled::Removed => format!("Uninstalled {name}"),
      phoenix_runtime::Uninstalled::RestoredBundled => format!("Restored the bundled {name}"),
   }
}

/// Logs an install's outcome and keeps it for the install page.
fn installed(result: Result<Installed, phoenix_runtime::Error>, from: &str) {
   let status = match result {
      Ok(installed) => {
         log::info!("{installed} from {from}");
         (
            format!("{installed}. Find it in Plugins."),
            Color::String.argb(),
         )
      },
      Err(err) => {
         log::error!("install failed: {err}");
         (format!("Install failed: {err}"), Color::Error.argb())
      },
   };
   settings().install_status = Some(status);
}
