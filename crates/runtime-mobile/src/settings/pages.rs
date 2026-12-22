//! General, Plugins, Plugin Catalog and Updater pages.

use phoenix_runtime::{
   PluginInfo,
   repos::{
      self,
      Fetch,
   },
   update::{
      Catalog,
      Listed,
   },
};
use phoenix_ui_mobile::{
   Prop,
   prop,
   templates,
};
use phoenix_wire::Value;

use crate::settings::{
   Field,
   ICON_CHECK,
   ICON_EXPORT,
   ICON_FILE,
   ICON_PLUGIN,
   ICON_RELOAD,
   ICON_SEARCH,
   ICON_SETTINGS,
   ICON_UNINSTALL,
   Import,
   Press,
   Search,
   cards::{
      SURFACE,
      badge,
      bar,
      button,
      card,
      column,
      divider,
      grow,
      heading,
      label,
      line,
      pill,
      row,
      small_button,
   },
   rows::{
      InputKind,
      button_row,
      section,
      switch_row,
      switch_widget,
      text_field,
      value_row,
   },
   theme::{
      Color,
      Role,
      template_color,
   },
   tree::{
      Filter,
      Tree,
      text,
   },
};

/// The Sunbird page: general and developer switches and what this build runs.
pub fn main_sections(plugins: &[PluginInfo]) -> Vec<Tree> {
   let enabled = plugins.iter().filter(|plugin| plugin.state.is_on()).count();
   vec![
      section("General", vec![switch_row(
         None,
         "Expand message box",
         Some("Move the message box above plugin buttons when text no longer fits beside them"),
         phoenix_runtime::expand_composer_enabled(),
         Press::ToggleExpandComposer,
         None,
      )]),
      debug_section(),
      section("About", vec![
         value_row("Version", phoenix_runtime::update::VERSION),
         value_row("Runtime", "rquickjs"),
         value_row("Gateway hooks", "registry pointer swap"),
         // iOS hooks nothing inline: it swaps the bridge's vtable slots.
         value_row(
            "Hook library",
            if cfg!(target_os = "ios") {
               "vtable slot swap"
            } else {
               "ShadowHook"
            },
         ),
         value_row("Enabled", &format!("{enabled} of {}", plugins.len())),
      ]),
   ]
}

pub fn plugins_sections(plugins: &[PluginInfo]) -> Vec<Tree> {
   let mut sections = vec![search_section(Search::Plugins)];
   sections.extend(
      plugins
         .iter()
         .enumerate()
         .map(|(index, plugin)| plugin_card(index, plugin)),
   );
   sections.push(empty_results("No plugins found", ICON_SEARCH));
   sections
}

const ICON_LINK: &str = "res://ic_mana_link_plus";

impl Import {
   pub const fn title(self) -> &'static str {
      match self {
         Self::Plugin => "Install from a link",
         Self::Theme => "Import a theme",
         Self::Icons => "Import an icon pack",
         Self::Repositories => "Repositories",
      }
   }

   pub fn sections(self, status: Option<&(String, i64)>) -> Vec<Tree> {
      let (field, hint, action) = match self {
         Self::Plugin => (Field::Install, "https://example.com/plugin.js", "Install"),
         Self::Theme => (Field::ThemeUrl, "https://.../name.theme.css", "Import"),
         Self::Icons => (Field::IconUrl, "https://.../manifest.json", "Import"),
         Self::Repositories => {
            (
               Field::Repository,
               "owner/repo or an https:// index URL",
               "Add repository",
            )
         },
      };
      let mut form = vec![text_field(
         field,
         Some(ICON_LINK),
         hint,
         "",
         InputKind::Text,
      )];
      if self == Self::Repositories {
         form.push(line(
            "Sunbird does not review plugins from repositories. Add only those of people you \
             trust.",
            Color::Muted.argb(),
         ));
      }
      form.push(button(action, Press::Submit(field)));
      let mut sections = vec![column(12.0, form)];
      if matches!(self, Self::Theme | Self::Icons) {
         let press = if self == Self::Theme {
            Press::PickTheme
         } else {
            Press::PickIcon
         };
         sections.push(section("", vec![button_row(
            "Import a file",
            ICON_FILE,
            Some(press),
            false,
         )]));
      }
      if let Some((message, color)) = status {
         sections.push(line(message, *color));
      }
      if self == Self::Repositories {
         for (at, repo) in repos::list().iter().enumerate() {
            let mut rows = Vec::new();
            match &repo.state {
               Fetch::Failed(err) => {
                  rows.push(load_failed(err));
                  rows.push(button_row(
                     "Try again",
                     ICON_RELOAD,
                     Some(Press::RefetchRepos),
                     false,
                  ));
               },
               Fetch::Unfetched | Fetch::Loading => {
                  rows.push(line("Loading the plugin list...", Color::Muted.argb()));
               },
               Fetch::Loaded(_) => {},
            }
            rows.push(button_row(
               "Remove repository",
               ICON_UNINSTALL,
               Some(Press::RemoveRepo(at)),
               false,
            ));
            sections.push(section(&repo.label(), rows));
         }
      }
      sections
   }
}

pub(super) fn search_section(search: Search) -> Tree {
   let hint = if search == Search::Themes {
      "Search themes and icon packs"
   } else {
      "Search plugins"
   };
   section("", vec![text_field(
      Field::Search(search),
      Some(ICON_SEARCH),
      hint,
      "",
      InputKind::Text,
   )])
}

pub(super) fn empty_results(title: &str, icon: &str) -> Tree {
   let mut empty = section("", vec![button_row(title, icon, None, false)]);
   empty.filter = Some(Filter::Empty);
   empty
}

fn plugin_card(index: usize, plugin: &PluginInfo) -> Tree {
   let supported = plugin.state.supported();
   let subtitle = if !supported {
      "Unsupported".to_owned()
   } else if let Some(error) = plugin.state.error() {
      format!("Failed: {error}")
   } else {
      plugin
         .header
         .author
         .as_ref()
         .map_or_default(|author| format!("by {author}"))
   };
   let button = settings_button(&plugin.name, Press::OpenPlugin(index));
   let mut controls = row(6.0, vec![button]);
   controls.set(prop!("width"), None);
   if supported {
      controls.kids.extend(switch_widget(
         plugin.state.is_on(),
         Press::Toggle(index),
         &format!("Toggle {}", plugin.name),
      ));
   }
   let mut tile = plugin_tile(
      &plugin.name,
      plugin.header.version.as_deref(),
      plugin.header.description.as_deref().unwrap_or_default(),
      &subtitle,
      supported,
      Some(controls),
      None,
   );
   // Like a switch row, the nested track consumes its own press. Even a
   // plugin without controls has a page for status, permissions and removal.
   tile.press = Some(Press::OpenPlugin(index));
   tile.set(Prop::ON, Some(Value::Arr(vec![text("press")])));
   tile.set(
      Prop::ACCESSIBILITY_ID,
      Some(text(&format!("phoenix-{} card", plugin.name))),
   );
   tile
}

fn plugin_tile(
   name: &str,
   version: Option<&str>,
   description: &str,
   subtitle: &str,
   supported: bool,
   trailing: Option<Tree>,
   warning: Option<&str>,
) -> Tree {
   let icon = if supported {
      badge(Role::Brand.argb(), Role::OnBrand.argb(), 36.0, ICON_PLUGIN)
   } else {
      badge(Color::Muted.argb(), 0xFFFF_FFFF, 36.0, ICON_PLUGIN)
   };
   let mut title = label(name, 16.0, 700, Color::Text.argb());
   if let Some(version) = version.filter(|version| !version.is_empty()) {
      // One wrapping text node keeps long names out of the controls on narrow
      // screens.
      let suffix = format!("  v{}", version.trim_start_matches('v'));
      title.set(Prop::TEXT, Some(text(&format!("{name}{suffix}"))));
      title.set(
         prop!("spans"),
         Some(Value::Arr(vec![
            super::tree::span(name, Color::Text.argb()),
            Value::Obj(vec![
               (Prop::TEXT.key(), text(&suffix)),
               (Prop::COLOR.key(), Value::I64(Color::Muted.argb())),
               (Prop::FONT_SIZE.key(), Value::F64(12.0)),
            ]),
         ])),
      );
   }
   let mut lines = vec![title];
   if !subtitle.is_empty() {
      lines.push(label(subtitle, 14.0, 400, Color::Muted.argb()));
   }
   let mut header = vec![icon, grow(column(2.0, lines))];
   header.extend(trailing);
   let mut kids = vec![row(10.0, header)];
   if !description.is_empty() {
      kids.push(line(description, Color::Muted.argb()));
   }
   if let Some(warning) = warning {
      kids.push(line(&format!("\u{26A0} {warning}"), Color::Warn.argb()));
   }
   let mut result = card(kids);
   result.filter = Some(Filter::Card(name.into(), description.into()));
   result
}

pub fn settings_button(name: &str, press: Press) -> Tree {
   let mut button = badge(
      template_color(SURFACE),
      Color::Text.argb(),
      36.0,
      ICON_SETTINGS,
   );
   let label = format!("{name} settings");
   button.press = Some(press);
   button.set(Prop::ON, Some(Value::Arr(vec![text("press")])));
   button.set(Prop::ROLE, Some(text("button")));
   button.set(Prop::ACCESSIBILITY_LABEL, Some(text(&label)));
   button.set(
      Prop::ACCESSIBILITY_ID,
      Some(text(&format!("phoenix-{label}"))),
   );
   button
}

/// The Updater page: Sunbird's and Discord's updates, and the channel switch.
pub fn updater_sections() -> Vec<Tree> {
   let mut sections = updates_section().into_iter().collect::<Vec<_>>();
   sections.push(section("", vec![button_row(
      "Check for updates",
      ICON_RELOAD,
      Some(Press::CheckUpdates),
      false,
   )]));
   sections.extend(channel_section());
   sections
}

/// One card for what can update: Sunbird and its plugins, and on Android
/// Discord itself.
fn updates_section() -> Option<Tree> {
   let mut items = sunbird_item().into_iter().collect::<Vec<_>>();
   if let Some(discord) = discord_item() {
      if !items.is_empty() {
         items.push(divider());
      }
      items.push(discord);
   }
   if items.is_empty() {
      return None;
   }
   let mut header = Tree::from_template(&templates().header);
   header.set(Prop::TEXT, Some(text("Updates")));
   Some(column(0.0, vec![header, card(items)]))
}

fn sunbird_item() -> Option<Tree> {
   let found = phoenix_runtime::update::found();
   let status = phoenix_runtime::update::status();
   let busy = phoenix_runtime::update::busy();
   let Some(update) = found else {
      // The line can be a success or a failure, so it gets the old warning
      // color under a neutral heading.
      let status = status?;
      return Some(column(12.0, vec![
         heading(
            badge(Color::Muted.argb(), 0xFFFF_FFFF, 44.0, ICON_RELOAD),
            "Sunbird",
            phoenix_runtime::update::VERSION,
            None,
         ),
         line(&status, Color::Warn.argb()),
      ]));
   };
   let title = update.loader.as_ref().map_or_else(
      || "Plugin updates".to_owned(),
      |version| format!("Sunbird {version}"),
   );
   // The IPA is signed, so iOS takes a new loader only from a reinstall.
   let reinstall = cfg!(target_os = "ios") && update.loader.is_some();
   let subtitle = if busy {
      status.unwrap_or_else(|| "Updating...".to_owned())
   } else if reinstall {
      "Patch a new IPA on the site and install it over this one".to_owned()
   } else {
      let plugins = summary(&update.plugins);
      match (&update.loader, plugins) {
         (Some(_), Some(plugins)) => format!("New loader, and {plugins}"),
         (Some(_), None) => "A new loader, installed in-app".to_owned(),
         (None, plugins) => plugins.unwrap_or_default(),
      }
   };
   let trailing = if busy {
      label("Updating", 14.0, 700, Role::Brand.argb())
   } else if reinstall {
      pill("Site", Press::OpenSite)
   } else {
      pill("Update", Press::ApplyUpdate)
   };
   let mut kids = vec![heading(
      badge(Role::Positive.argb(), 0xFFFF_FFFF, 44.0, ICON_RELOAD),
      &title,
      &subtitle,
      Some(trailing),
   )];
   // Plugins update in place, so the site's full download is only for a
   // loader.
   if update.loader.is_some() && !busy && !reinstall {
      kids.push(row(8.0, vec![
         grow(label(
            "Or get the full download from the site",
            13.0,
            400,
            Color::Muted.argb(),
         )),
         pill("Site", Press::OpenSite),
      ]));
   }
   if let Some(status) = phoenix_runtime::update::status().filter(|_| !busy) {
      kids.push(line(&status, Color::Warn.argb()));
   }
   Some(column(12.0, kids))
}

/// The Stable/Prerelease switch. Android installs the other channel's loader
/// in-app; an iOS loader comes only with a new IPA from the site, which
/// patches stable, so iOS stays there.
fn channel_section() -> Option<Tree> {
   use phoenix_runtime::update::{
      self,
      Channel,
   };
   if !cfg!(target_os = "android") {
      return None;
   }
   let chosen = update::channel();
   let subtitle = match (chosen, Channel::of_build()) {
      (Channel::Stable, Channel::Stable) => {
         "Get Sunbird builds from the prerelease branch before they reach a release. They can \
          break, and switching back is one tap."
      },
      (Channel::Prerelease, Channel::Prerelease) => {
         "On prerelease builds. Turn this off, then tap Update to go back to Stable."
      },
      (Channel::Prerelease, Channel::Stable) => {
         "Tap Update above to install the prerelease loader."
      },
      (Channel::Stable, Channel::Prerelease) => "Tap Update above to go back to the stable loader.",
   };
   Some(section("Update channel", vec![switch_row(
      None,
      "Prerelease builds",
      Some(subtitle),
      chosen == Channel::Prerelease,
      Press::ToggleChannel,
      None,
   )]))
}

/// "a, b and 3 more have updates".
fn summary(plugins: &[String]) -> Option<String> {
   match plugins {
      [] => None,
      [one] => Some(format!("{one} has an update")),
      [first, second] => Some(format!("{first} and {second} have updates")),
      [first, second, rest @ ..] => {
         Some(format!(
            "{first}, {second} and {} more have updates",
            rest.len()
         ))
      },
   }
}

/// Discord's own update, with its progress while it runs.
fn discord_item() -> Option<Tree> {
   #[cfg(target_os = "android")]
   {
      use crate::discord_update::State;
      let (title, subtitle, progress, pill_text) = match crate::discord_update::state() {
         State::Current => return None,
         State::Available(build) => {
            (
               format!("Discord {}", build.version_name),
               format!(
                  "Checked for Sunbird \u{00B7} {} MB",
                  crate::discord_update::download_size(&build) >> 20
               ),
               None,
               "View",
            )
         },
         State::Running(build, progress) => {
            let step = progress
               .steps
               .get(progress.at)
               .map_or_default(|step| step.label.clone());
            (
               format!("Discord {}", build.version_name),
               format!("{step} \u{00B7} {}%", progress.percent()),
               Some(progress.fraction()),
               "View",
            )
         },
         State::Failed { build, .. } => {
            (
               format!("Discord {}", build.version_name),
               "The update failed".to_owned(),
               None,
               "Retry",
            )
         },
         State::Handed(build) => {
            (
               format!("Discord {}", build.version_name),
               "Ready to install".to_owned(),
               None,
               "Install",
            )
         },
      };
      let mut kids = vec![heading(
         badge(Role::Brand.argb(), Role::OnBrand.argb(), 44.0, ICON_RELOAD),
         &title,
         &subtitle,
         Some(pill(pill_text, Press::OpenDiscordUpdate)),
      )];
      kids.extend(progress.map(|fraction| bar(fraction, 6.0, Role::Brand.argb())));
      Some(column(12.0, kids))
   }
   #[cfg(not(target_os = "android"))]
   None
}

/// The site's plugins as cards with their install buttons, filtered by the
/// search box and, when `hide_installed`, leaving out the ones installed. A
/// bundled one cannot go.
fn listed_sections(
   plugins: &[PluginInfo],
   installing: &[String],
   hide_installed: bool,
   sources: &repos::Sources,
) -> Vec<Tree> {
   let listed = match phoenix_runtime::update::catalog() {
      Catalog::Unfetched | Catalog::Loading => {
         return vec![section("From Sunbird", vec![button_row(
            "Loading the plugin list...",
            ICON_PLUGIN,
            None,
            false,
         )])];
      },
      Catalog::Failed(err) => {
         return vec![section("From Sunbird", vec![load_failed(&err)])];
      },
      Catalog::Loaded(listed) => listed,
   };
   let mut sections = vec![section("From Sunbird", Vec::new())];
   sections.extend(catalog_cards(
      &listed,
      plugins,
      installing,
      hide_installed,
      sources,
      None,
   ));
   sections
}

fn catalog_cards(
   listed: &[Listed],
   plugins: &[PluginInfo],
   installing: &[String],
   hide_installed: bool,
   sources: &repos::Sources,
   repo: Option<usize>,
) -> Vec<Tree> {
   let mut cards = Vec::new();
   let mut skipped_installed = false;
   for (index, plugin) in listed.iter().enumerate() {
      let present = plugins.iter().find(|other| other.name == plugin.name);
      let supported =
         plugin.platform.catalog_candidate() && present.is_none_or(|other| other.state.supported());
      if cfg!(target_os = "android") && !supported {
         continue;
      }
      if hide_installed && present.is_some() {
         skipped_installed = true;
         continue;
      }
      // The same name can appear in multiple sources. Only the source the
      // copy came from can offer to uninstall it.
      let ours = sources.get(&plugin.name) == plugin.repo.as_ref();
      let press = repo.map_or(Press::Listed(index), |at| Press::RepoListed(at, index));
      cards.push(plugin_row(
         plugin, present, installing, ours, supported, press,
      ));
   }
   cards.push(if skipped_installed && cards.is_empty() {
      empty_results("Every listed plugin is installed", ICON_CHECK)
   } else {
      empty_results("No plugins found", ICON_SEARCH)
   });
   cards
}

fn load_failed(err: &str) -> Tree {
   line(
      &format!("The plugin list did not load: {err}"),
      Color::Error.argb(),
   )
}

fn plugin_row(
   plugin: &Listed,
   present: Option<&PluginInfo>,
   installing: &[String],
   ours: bool,
   supported: bool,
   press: Press,
) -> Tree {
   let installing = installing.contains(&plugin.name);
   let subtitle = if !supported {
      "Unsupported"
   } else if installing {
      "Installing..."
   } else if present.is_some() {
      "Installed"
   } else {
      ""
   };
   let trailing = match present {
      None if supported && !installing => Some(pill("Install", press)),
      Some(other) if other.installed && ours && !installing => {
         Some(small_button("Uninstall", press, true))
      },
      _ => None,
   };
   plugin_tile(
      &plugin.name,
      plugin.version.as_deref(),
      &plugin.description,
      subtitle,
      supported,
      trailing,
      plugin.warning.as_deref(),
   )
}

fn debug_section() -> Tree {
   let debug_rows = vec![
      switch_row(
         None,
         "Staff unlock",
         Some(if cfg!(target_os = "ios") {
            "Unlock Discord's staff settings and developer tools; relaunch Discord to apply"
         } else {
            "Grant the staff flag to unlock Discord experiments"
         }),
         phoenix_runtime::staff_enabled(),
         Press::ToggleStaff,
         None,
      ),
      switch_row(
         None,
         "Remote debug shell",
         Some(
            "Listen on 127.0.0.1:4242 for ADB eval, logs & plugin hot-reload (adb forward \
             tcp:4242 tcp:4242)",
         ),
         phoenix_runtime::remote_shell_enabled(),
         Press::ToggleRemoteShell,
         None,
      ),
   ];
   section("Debug", debug_rows)
}

fn install_controls(repositories: usize) -> Tree {
   let list_button = |title, icon, press| {
      let mut group = Tree::from_template(&templates().group);
      group.kids.push(button_row(title, icon, Some(press), false));
      grow(group)
   };
   column(6.0, vec![
      section("", vec![
         button_row(
            Import::Plugin.title(),
            ICON_LINK,
            Some(Press::OpenImport(Import::Plugin)),
            true,
         ),
         button_row(
            "Install a .js or .wasm file",
            ICON_FILE,
            Some(Press::PickFile),
            false,
         ),
         button_row(
            &format!("{} ({repositories})", Import::Repositories.title()),
            ICON_PLUGIN,
            Some(Press::OpenImport(Import::Repositories)),
            true,
         ),
      ]),
      row(6.0, vec![
         list_button("Copy list", ICON_EXPORT, Press::ExportList),
         list_button("Import list", ICON_FILE, Press::ImportList),
      ]),
   ])
}

pub fn install_sections(
   status: Option<&(String, i64)>,
   plugins: &[PluginInfo],
   installing: &[String],
   hide_installed: bool,
) -> Vec<Tree> {
   let added = repos::list();
   let mut sections = vec![
      install_controls(added.len()),
      search_section(Search::Catalog),
      section("", vec![switch_row(
         None,
         "Hide installed plugins",
         None,
         hide_installed,
         Press::ToggleHideInstalled,
         None,
      )]),
   ];
   if let Some((message, color)) = status {
      sections.push(line(message, *color));
   }
   let sources = repos::sources();
   sections.extend(listed_sections(
      plugins,
      installing,
      hide_installed,
      &sources,
   ));
   for (at, repo) in added.iter().enumerate() {
      sections.push(section(&repo.label(), Vec::new()));
      match &repo.state {
         Fetch::Unfetched | Fetch::Loading => {
            sections.push(line("Loading the plugin list...", Color::Muted.argb()));
         },
         Fetch::Failed(err) => sections.push(load_failed(err)),
         Fetch::Loaded(listed) => {
            sections.extend(catalog_cards(
               listed,
               plugins,
               installing,
               hide_installed,
               &sources,
               Some(at),
            ));
         },
      }
   }
   sections
}
