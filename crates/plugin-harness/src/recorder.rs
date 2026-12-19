//! A platform that draws nothing, writes down every call, and refuses the
//! ones the client it stands in for lacks.

use std::{
   collections::{
      BTreeMap,
      BTreeSet,
      VecDeque,
   },
   ffi::c_void,
   fmt::{
      self,
      Display,
      Formatter,
   },
   path::{
      Path,
      PathBuf,
   },
   str::FromStr,
   sync::{
      Arc,
      Mutex,
      MutexGuard,
      PoisonError,
   },
   time::Duration,
};

use phoenix_hook::image::Image;
use phoenix_runtime::{
   BannerPicture,
   ButtonSpec,
   ChoiceSpec,
   CommandRefusal,
   Decoration,
   DmListLayoutSpec,
   Face,
   Gesture,
   HeldKeys,
   Here,
   Holding,
   ImageLens,
   Look,
   LookError,
   MenuTarget,
   MountSlot,
   Notice,
   PageControl,
   PageSpec,
   PanelSpec,
   Picker,
   Platform,
   Share,
   ShareSources,
   ShortcutSpec,
   ShortcutWait,
   SoundSource,
   ThemeInfo,
   Tweak,
   UiRefusal,
   VoiceAction,
   WasmAction,
   WasmCommand,
   WasmCompletions,
   WasmDecorator,
   WasmGifAction,
   WasmMediaAction,
   WasmTab,
   account::FrontAccount,
   capabilities::{
      MobileSlot,
      MobileTweak,
   },
   discord::{
      Authorization,
      DiscordError,
   },
   fetch::{
      FetchError,
      Request,
      Response,
   },
   permissions::Permissions,
   store::{
      Rows,
      StoreError,
   },
};
use rquickjs::{
   Ctx,
   Object,
};

use crate::{
   RawRequest,
   app::Api,
   discord::Discord,
};

/// The signed-in user every run sees.
pub const ACCOUNT: u64 = 1;

type Delivery = Box<dyn FnOnce() + Send>;

struct State {
   query:    Option<[Delivery; 2]>,
   answer:   Option<Delivery>,
   fetch:    Option<Delivery>,
   drawn:    Option<(u64, Arc<str>)>,
   trace:    Vec<String>,
   /// How many holds were handed out.
   holds:    u64,
   /// What the plugins registered and have not taken back.
   kept:     BTreeSet<String>,
   host:     Host,
   /// Menu rows by the menu they sit in, with their labels and registered children.
   actions:  Vec<(MenuTarget, String, Vec<String>, u64)>,
   /// Buttons on message media, with their labels.
   media:    Vec<(String, u64)>,
   /// The status each scripted Discord request gets, and the body when the
   /// test gave one.
   replies:  Vec<ScriptedReply>,
   requests: Vec<Api>,
   toasts:   Vec<String>,
   /// The links the plugins opened in the browser.
   opened:   Vec<String>,
   /// The channels the plugins opened the voice message recorder in.
   voice:    Vec<u64>,
   copied:   Vec<String>,
   /// Text the plugins typed into the message box, oldest first.
   composed: Vec<String>,
   /// What the user typed into the open channel's message box and has not sent.
   draft:    String,
   /// The banners the plugins showed, as title and body.
   banners:  Vec<(String, String)>,
   /// The themes and fonts the plugins have on.
   looks:    Vec<(u64, Look)>,
   sounds:   Vec<(u64, String, SoundSource)>,
   imported: Vec<String>,
   file:     Option<Result<bool, UiRefusal>>,
   /// The tweaks the plugins hold.
   tweaks:   Vec<(u64, Tweak)>,
   /// The parts of Discord the plugins keep hidden, by the host's id.
   hidden:   Vec<(u64, String)>,
   /// What sites other than Discord answer, by the start of the URL.
   web:          Vec<(String, Response)>,
   voice_status: BTreeMap<u64, String>,
   front:    u64,
   switch:   Option<u64>,
   parallel: bool,
   /// The URLs the plugins asked of them, oldest first.
   fetched:  Vec<String>,
   /// Every request the plugins made, there and to Discord, oldest first.
   raw:      Vec<RawRequest>,
   /// The panel drawn above the account's own, when one is.
   panel:    Option<PanelSpec>,
   /// The custom Home DM list layout when a plugin holds it.
   dm_list:  Option<(u64, DmListLayoutSpec)>,
   lens:     Option<(u64, ImageLens)>,
   /// The page the plugins last opened, as last drawn.
   page:     Option<(u64, PageSpec)>,
   /// The options the user takes in the pickers still to come.
   picks:    VecDeque<u32>,
   /// Mounted buttons by slot, as last drawn.
   buttons:  Vec<(MountSlot, ButtonSpec, u64)>,
   /// Mounted pictures by handle, server folder and URL.
   icons:    Vec<(u64, u64, String)>,
   /// The keys the user holds down.
   held:     HeldKeys,
   /// The global shortcuts the plugins hold, oldest first.
   global:   Vec<(u64, ShortcutSpec)>,
   /// The keys the user presses at the recordings still to come.
   pressing: VecDeque<ShortcutSpec>,
   /// The plugin's own settings page is on screen, which a recording needs.
   settings: bool,
   discord:  Discord,
}

impl State {
   const fn next(&mut self) -> u64 {
      self.holds += 1;
      self.holds
   }
}

/// A scripted answer to a request to Discord.
struct ScriptedReply {
   request: Api,
   status:  u16,
   /// The body; `None` takes the one a 200 would hold.
   body:    Option<Vec<u8>>,
}

/// The client the plugins believe they run in.
#[derive(Clone, Copy, Debug)]
pub enum Host {
   Android,
   Ios,
   Linux,
   Macos,
   Windows,
}

impl Host {
   pub const ALL: [Self; 5] = [
      Self::Android,
      Self::Ios,
      Self::Linux,
      Self::Macos,
      Self::Windows,
   ];

   const fn desktop(self) -> bool {
      match self {
         Self::Linux | Self::Macos | Self::Windows => true,
         Self::Android | Self::Ios => false,
      }
   }

   fn desktop_ui(self) -> Result<(), UiRefusal> {
      self
         .desktop()
         .then_some(())
         .ok_or(UiRefusal::NotOnThisPlatform)
   }

   fn windows_share(self) -> Result<(), DiscordError> {
      matches!(self, Self::Windows)
         .then_some(())
         .ok_or(DiscordError::NotOnThisPlatform)
   }

   fn windows_ui(self) -> Result<(), UiRefusal> {
      matches!(self, Self::Windows)
         .then_some(())
         .ok_or(UiRefusal::NotOnThisPlatform)
   }

   fn desktop_look(self) -> Result<(), LookError> {
      self
         .desktop()
         .then_some(())
         .ok_or(LookError::NotOnThisPlatform)
   }

   fn android_fonts(self) -> Result<(), LookError> {
      matches!(self, Self::Android)
         .then_some(())
         .ok_or(LookError::NotOnThisPlatform)
   }

   /// The OS and CPU as `std::env::consts` names them.
   #[must_use]
   pub const fn names(self) -> (&'static str, &'static str) {
      match self {
         Self::Android => ("android", "aarch64"),
         Self::Ios => ("ios", "aarch64"),
         Self::Linux => ("linux", "x86_64"),
         Self::Macos => ("macos", "aarch64"),
         Self::Windows => ("windows", "x86_64"),
      }
   }
}

impl FromStr for Host {
   type Err = ();

   fn from_str(name: &str) -> Result<Self, ()> {
      Self::ALL
         .into_iter()
         .find(|host| host.names().0 == name)
         .ok_or(())
   }
}

impl Display for Host {
   fn fmt(&self, out: &mut Formatter<'_>) -> fmt::Result {
      out.write_str(self.names().0)
   }
}

/// The font families installed where the plugins run.
pub const FONTS: [&str; 3] = ["Inter", "Inter Display", "JetBrains Mono"];

pub struct Recorder(Mutex<Option<State>>);

pub static RECORDER: Recorder = Recorder(Mutex::new(None));

pub fn record(line: String) {
   RECORDER.with(|state| state.trace.push(line));
}

impl Recorder {
   fn with<R>(&self, run: impl FnOnce(&mut State) -> R) -> R {
      let mut state: MutexGuard<'_, Option<State>> =
         self.0.lock().unwrap_or_else(PoisonError::into_inner);
      run(state.get_or_insert_with(|| {
         State {
            query:    None,
            answer:   None,
            fetch:    None,
            drawn:    None,
            trace:    Vec::new(),
            holds:    0,
            kept:     BTreeSet::new(),
            host:     Host::Linux,
            actions:  Vec::new(),
            media:    Vec::new(),
            replies:  Vec::new(),
            requests: Vec::new(),
            toasts:   Vec::new(),
            opened:   Vec::new(),
            voice:    Vec::new(),
            copied:   Vec::new(),
            composed: Vec::new(),
            draft:    String::new(),
            banners:  Vec::new(),
            looks:    Vec::new(),
            sounds:   Vec::new(),
            imported: Vec::new(),
            file:     None,
            tweaks:   Vec::new(),
            hidden:   Vec::new(),
            web:          Vec::new(),
            voice_status: BTreeMap::new(),
            front:    ACCOUNT,
            switch:   None,
            parallel: false,
            fetched:  Vec::new(),
            raw:      Vec::new(),
            panel:    None,
            dm_list:  None,
            lens:     None,
            page:     None,
            picks:    VecDeque::new(),
            buttons:  Vec::new(),
            icons:    Vec::new(),
            held:     HeldKeys::default(),
            global:   Vec::new(),
            pressing: VecDeque::new(),
            settings: false,
            discord:  Discord::default(),
         }
      }))
   }

   /// Answers as `host`'s client from here on, refusing the calls it lacks.
   pub fn run_as(&self, host: Host) {
      self.with(|state| state.host = host);
   }

   pub fn on_query(&self, deliveries: [Delivery; 2]) {
      self.with(|state| state.query = Some(deliveries));
   }

   pub fn before_answer(&self, deliver: Delivery) {
      self.with(|state| state.answer = Some(deliver));
   }

   pub fn on_fetch(&self, deliver: Delivery) {
      self.with(|state| state.fetch = Some(deliver));
   }

   pub fn draw(&self, id: u64, message: String) {
      self.with(|state| state.drawn = Some((id, message.into())));
   }

   pub fn reply(&self, request: Api, status: u16) {
      self.reply_with(request, status, None);
   }

   pub fn reply_with(&self, request: Api, status: u16, body: Option<Vec<u8>>) {
      self.with(|state| {
         state.replies.push(ScriptedReply {
            request,
            status,
            body,
         });
      });
   }

   /// The id and label of the row the plugins last added to `menu`.
   pub fn action(&self, menu: MenuTarget) -> Option<(u64, String)> {
      self.with(|state| {
         state
            .actions
            .iter()
            .rev()
            .find(|(known, ..)| *known == menu)
            .map(|(_, label, _, id)| (*id, label.clone()))
      })
   }

   /// The id and label of every row the plugins added to `menu`, oldest first.
   pub fn actions(&self, menu: MenuTarget) -> Vec<(u64, String)> {
      self.with(|state| {
         state
            .actions
            .iter()
            .filter(|(known, ..)| *known == menu)
            .map(|(_, label, _, id)| (*id, label.clone()))
            .collect()
      })
   }

   /// The submenu labels registered on action `id`.
   pub fn action_children(&self, id: u64) -> Vec<String> {
      self.with(|state| {
         state
            .actions
            .iter()
            .find(|(.., known)| *known == id)
            .map_or_default(|(_, _, children, _)| children.clone())
      })
   }

   /// The ids of the media buttons labeled `label`, oldest first.
   pub fn media_buttons(&self, label: &str) -> Vec<u64> {
      self.with(|state| {
         state
            .media
            .iter()
            .filter(|(known, _)| known == label)
            .map(|(_, id)| *id)
            .collect()
      })
   }

   /// The id and spec of the button the plugins last mounted in `slot`.
   pub fn button(&self, slot: MountSlot) -> Option<(u64, ButtonSpec)> {
      self.with(|state| {
         state
            .buttons
            .iter()
            .rev()
            .find(|(known, ..)| *known == slot)
            .map(|(_, button, id)| (*id, button.clone()))
      })
   }

   /// Runs `run` on the Discord the plugins talk to.
   pub fn discord<R>(&self, run: impl FnOnce(&mut Discord) -> R) -> R {
      self.with(|state| run(&mut state.discord))
   }

   pub fn requests(&self) -> Vec<Api> {
      self.with(|state| state.requests.clone())
   }

   pub fn page(&self) -> Option<(u64, PageSpec)> {
      self.with(|state| state.page.clone())
   }

   pub fn voice_status(&self) -> Option<String> {
      self.with(|state| state.voice_status.values().next().cloned())
   }

   pub fn panel(&self) -> Option<PanelSpec> {
      self.with(|state| state.panel.clone())
   }

   pub fn lens(&self) -> Option<(u64, ImageLens)> {
      self.with(|state| state.lens)
   }

   pub fn dm_list(&self) -> Option<DmListLayoutSpec> {
      self.with(|state| state.dm_list.as_ref().map(|(_, layout)| layout.clone()))
   }

   pub fn web(&self, url: &str, status: u16, body: Vec<u8>, location: Option<&str>) {
      let reply = Response {
         status: i32::from(status),
         headers: location
            .into_iter()
            .map(|next| ("Location".to_owned(), next.to_owned()))
            .collect(),
         body,
      };
      self.with(|state| state.web.push((url.to_owned(), reply)));
   }

   pub fn switch_on_fetch(&self, user: u64) {
      self.with(|state| state.switch = Some(user));
   }

   pub fn accounts(&self, front: u64, parallel: bool) {
      self.with(|state| {
         state.front = front;
         state.parallel = parallel;
      });
   }

   pub fn fetched(&self) -> Vec<String> {
      self.with(|state| state.fetched.clone())
   }

   pub fn raw_requests(&self) -> Vec<RawRequest> {
      self.with(|state| state.raw.clone())
   }

   pub fn pick_sound(&self, result: Result<bool, UiRefusal>) {
      self.with(|state| state.file = Some(result));
   }

   pub fn sound(&self, name: &str) -> Option<SoundSource> {
      self.with(|state| {
         state.sounds.iter().rev().find(|(_, sound, _)| sound == name).map(|(_, _, source)| *source)
      })
   }

   pub fn tweaks(&self) -> Vec<Tweak> {
      self.with(|state| state.tweaks.iter().map(|(_, tweak)| *tweak).collect())
   }

   pub fn folder_icon(&self, folder: u64) -> Option<String> {
      self.with(|state| {
         state
            .icons
            .iter()
            .rev()
            .find(|(_, id, _)| *id == folder)
            .map(|(_, _, url)| url.clone())
      })
   }

   pub fn hidden(&self) -> Vec<String> {
      self.with(|state| state.hidden.iter().map(|(_, id)| id.clone()).collect())
   }

   pub fn looks(&self) -> Vec<Look> {
      self.with(|state| state.looks.iter().map(|(_, look)| look.clone()).collect())
   }

   pub fn banners(&self) -> Vec<(String, String)> {
      self.with(|state| state.banners.clone())
   }

   pub fn recorders(&self) -> Vec<u64> {
      self.with(|state| state.voice.clone())
   }

   pub fn opened(&self) -> Vec<String> {
      self.with(|state| state.opened.clone())
   }

   pub fn copied(&self) -> Vec<String> {
      self.with(|state| state.copied.clone())
   }

   pub fn composed(&self) -> Vec<String> {
      self.with(|state| state.composed.clone())
   }

   pub fn type_message(&self, text: &str) {
      self.with(|state| text.clone_into(&mut state.draft));
   }

   /// Whether a picker or a recording has an answer waiting.
   pub fn picks_waiting(&self) -> bool {
      self.with(|state| !state.picks.is_empty() || !state.pressing.is_empty())
   }

   pub fn pick(&self, option: u32) {
      self.with(|state| state.picks.push_back(option));
   }

   pub fn hold(&self, held: HeldKeys) {
      self.with(|state| state.held = held);
   }

   /// Shows or leaves the plugin's own settings page.
   pub fn show_settings(&self, shown: bool) {
      self.with(|state| state.settings = shown);
   }

   /// Has the user press `keys` at the next shortcut recording.
   pub fn press_next(&self, keys: ShortcutSpec) {
      self.with(|state| state.pressing.push_back(keys));
   }

   /// The global shortcuts the plugins hold, oldest first.
   pub fn global_shortcuts(&self) -> Vec<(u64, ShortcutSpec)> {
      self.with(|state| state.global.clone())
   }

   pub fn toasts(&self) -> Vec<String> {
      self.with(|state| state.toasts.clone())
   }

   fn keep(&self, what: String) {
      self.with(|state| state.kept.insert(what));
   }

   fn free(&self, what: &str) {
      self.with(|state| state.kept.remove(what));
   }

   fn set(&self, what: String, on: bool) {
      if on {
         self.keep(what);
      } else {
         self.free(&what);
      }
   }

   /// What the plugins registered with the platform and have not taken back.
   pub fn kept(&self) -> BTreeSet<String> {
      self.with(|state| state.kept.clone())
   }

   /// Records `line` for an optional call, including refusals in the trace.
   fn asked<Error>(
      &self,
      line: String,
      check: impl FnOnce(Host) -> Result<(), Error>,
   ) -> Result<(), Error> {
      self.with(|state| {
         let result = check(state.host);
         state.trace.push(if result.is_ok() {
            line
         } else {
            format!("{line} refused")
         });
         result
      })
   }

   pub fn trace(&self) -> Vec<String> {
      self.with(|state| state.trace.clone())
   }
}

impl Platform for Recorder {
   fn send(&self, request: &Request) -> Result<Response, FetchError> {
      record(format!("http {} {}", request.method, request.url));
      self.with(|state| {
         state.fetched.push(request.url.clone());
         state.raw.push(RawRequest {
            method:  request.method.clone(),
            url:     request.url.clone(),
            headers: request.headers.clone(),
            body:    request.body.clone().unwrap_or_default(),
         });
         if let Some(user) = state.switch.take() {
            state.front = user;
         }
      });
      if let Some(deliver) = self.with(|state| state.fetch.take()) {
         deliver();
      }
      self.with(|state| {
         state
            .web
            .iter()
            .rev()
            .find(|(url, ..)| request.url.starts_with(url))
            .map(|(_, reply)| {
               Response {
                  status:  reply.status,
                  headers: reply.headers.clone(),
                  body:    reply.body.clone(),
               }
            })
            .ok_or_else(|| {
               FetchError::Platform {
                  url:     request.url.clone(),
                  message: "the scenario has no answer".to_owned(),
               }
            })
      })
   }

   fn drawn_message(&self, id: u64) -> Option<Arc<str>> {
      self.with(|state| {
         let (known, json) = state.drawn.as_ref()?;
         (state.host.desktop() && *known == id).then(|| Arc::clone(json))
      })
   }

   fn query(&self, database: &Path, sql: &str, args: &[String]) -> Result<Rows, StoreError> {
      record(format!("query {sql}"));
      let after = if sql.contains("FROM messages") {
         self
            .with(|state| state.query.take())
            .map(|[before, after]| {
               before();
               after
            })
      } else {
         None
      };
      // A concurrent plugin query must not rebuild the fixture under this read.
      let result = self.with(|state| {
         if database.ends_with(format!("{ACCOUNT}/cache.sqlite")) {
            state.discord.save(database)?;
         }
         phoenix_runtime::store::sqlite(database, sql, args)
      });
      if let Some(deliver) = after {
         deliver();
      }
      result
   }

   fn discord(
      &self,
      method: &str,
      path: &str,
      headers: Vec<(String, String)>,
      body: Vec<u8>,
   ) -> Result<Response, DiscordError> {
      record(format!(
         "discord {method} {path} {}",
         String::from_utf8_lossy(&body)
      ));
      let request = Api::parse(method, path, &body).ok_or(DiscordError::Unsupported)?;
      self.with(|state| {
         state.raw.push(RawRequest {
            method: method.to_owned(),
            url: path.to_owned(),
            headers,
            body,
         });
      });
      if let Some(deliver) = self.with(|state| state.answer.take()) {
         deliver();
      }
      // A scripted reply wins, so a scenario can make even the requests the
      // fake Discord answers itself fail.
      let scripted = self.with(|state| {
         state
            .replies
            .iter()
            .rev()
            .find(|reply| reply.request == request)
            .map(|reply| (reply.status, reply.body.clone()))
      });
      // What the fake Discord answers itself.
      let read = match request {
         Api::FavoriteGifs => Some(self.with(|state| state.discord.favorites_reply())),
         Api::ServerCounts => Some(self.with(|state| state.discord.counted_reply())),
         Api::Sessions => Some(self.with(|state| state.discord.sessions_reply())),
         _ => None,
      };
      let Some((status, body)) = scripted else {
         if let Some(body) = read {
            return Ok(Response {
               status: 200,
               headers: Vec::new(),
               body,
            });
         }
         self.with(|state| state.requests.push(request));
         return Err(DiscordError::NoSession);
      };

      let answer = request.answer();
      self.with(|state| state.requests.push(request));
      Ok(Response {
         status:  i32::from(status),
         headers: Vec::new(),
         // A body given wins; a plain 200 gets what the fake Discord or the
         // request's own answer would hold; other statuses come bare.
         body:    match (status, body) {
            (_, Some(body)) => body,
            (200, None) => read.unwrap_or(answer),
            _ => Vec::new(),
         },
      })
   }

   fn authorize(&self, _request: &Authorization) -> Result<String, DiscordError> {
      Err(DiscordError::Unsupported)
   }

   fn mark_read(&self, guilds: &[u64]) -> Result<(), DiscordError> {
      self.asked(format!("mark_read {guilds:?}"), |host| {
         host.desktop().then_some(()).ok_or(DiscordError::NotOnThisPlatform)
      })?;

      self.with(|state| state.discord.ack(guilds));
      Ok(())
   }

   fn set_game_activity(&self, shown: bool) -> Result<(), DiscordError> {
      self.asked(format!("set_game_activity {shown}"), |host| {
         host.desktop().then_some(()).ok_or(DiscordError::NotOnThisPlatform)
      })?;

      self.with(|state| state.discord.set_shows_game(shown));
      Ok(())
   }

   fn set_account_switch(&self, key: &str, on: bool) -> Result<(), DiscordError> {
      self.asked(format!("set_account_switch {key} {on}"), |host| {
         host.desktop().then_some(()).ok_or(DiscordError::NotOnThisPlatform)
      })?;

      self.with(|state| state.discord.set_switch(key, on))
   }

   fn share_screen(&self, source: &str, sound: Option<bool>) -> Result<(), DiscordError> {
      self.asked(
         format!("share_screen {source:?} {sound:?}"),
         Host::windows_share,
      )?;
      phoenix_runtime::discord::check_share_source(source)?;
      self.with(|state| {
         let go_live = state.discord.go_live();
         if sound.is_some() && go_live.missed {
            return Err(DiscordError::NotInBuild {
               what: "Go Live's sound flag",
            });
         }
         go_live.share(source, sound.unwrap_or(true));
         Ok(())
      })
   }

   fn stop_stream(&self, key: &str) -> Result<(), DiscordError> {
      self.asked(format!("stop_stream {key:?}"), Host::windows_share)?;
      phoenix_runtime::discord::check_stream_key(key)?;
      self.with(|state| state.discord.go_live().stop(key));
      Ok(())
   }

   fn last_share(&self) -> Option<Share> {
      self.with(|state| {
         matches!(state.host, Host::Windows)
            .then(|| state.discord.go_live().last())
            .flatten()
      })
   }

   fn share_sources(&self) -> Result<ShareSources, DiscordError> {
      self.asked("share_sources".to_owned(), Host::windows_share)?;
      Ok(self.with(|state| state.discord.go_live().sources.clone()))
   }

   fn voice(&self, action: VoiceAction) -> Result<(), DiscordError> {
      self.asked(format!("voice {action:?}"), |host| {
         host.desktop().then_some(()).ok_or(DiscordError::NotOnThisPlatform)
      })
   }

   fn front_account(&self) -> FrontAccount {
      self.with(|state| FrontAccount::User(state.front))
   }

   fn only_account(&self, user: u64) -> bool {
      self.with(|state| !state.parallel && state.front == user)
   }

   fn init(&self, _ctx: &Ctx<'_>) -> rquickjs::Result<()> {
      Ok(())
   }

   fn api<'js>(
      &self,
      _ctx: &Ctx<'js>,
      _plugin: &str,
      _permissions: &Permissions,
      _api: &Object<'js>,
      _messages: &Object<'js>,
   ) -> rquickjs::Result<()> {
      Ok(())
   }

   fn unload(&self, _ctx: &Ctx<'_>, _plugin: &str) {}

   fn staff(&self, _image: &'static Image<'static>) {}

   fn gateway(&self, _store: *mut c_void) {}

   fn started(&self, _first_run: bool, _plugins: &[String]) {}

   fn here(&self) -> Here {
      Here {
         channel: self.with(|state| state.discord.open().map(|channel| channel.to_string())),
         ..Here::default()
      }
   }

   fn refresh(&self) {}

   fn toast(&self, message: &str) {
      record(format!("toast {message:?}"));
      self.with(|state| state.toasts.push(message.to_owned()));
   }

   fn notify(&self, _notice: Notice<'_>) {
      record("notify".to_owned());
   }

   fn banner(
      &self,
      plugin: &str,
      title: &str,
      body: Option<&str>,
      _sticky: bool,
      _picture: Option<BannerPicture<'_>>,
   ) {
      record(format!("banner {plugin:?} {title:?} {body:?}"));
      let banner = (title.to_owned(), body.unwrap_or_default().to_owned());
      self.with(|state| state.banners.push(banner));
   }

   fn action_added(&self, action: &WasmAction) -> Result<(), UiRefusal> {
      let line = format!(
         "action_added {} {:?} {:?} conditional={}",
         action.plugin, action.target, action.row.label, action.conditional
      );

      self.asked(line, |host| {
         if host.desktop() {
            Ok(())
         } else {
            action.target.on_mobile()
         }
      })?;

      self.keep(format!("action {}", action.id));
      self.with(|state| {
         state.actions.push((
            action.target,
            action.row.label.clone(),
            action
               .children
               .iter()
               .map(|choice| choice.label.clone())
               .collect(),
            action.id,
         ));
      });
      Ok(())
   }

   fn decorator_added(&self, decorator: &WasmDecorator) {
      record(format!(
         "decorator_added {} {:?} priority={}",
         decorator.plugin, decorator.decoration, decorator.priority
      ));
      self.keep(format!("decorator {}", decorator.id));
   }

   fn redecorate(&self, decorator: &WasmDecorator, id: Option<u64>) {
      record(format!(
         "redecorate {} {:?} priority={} {id:?}",
         decorator.plugin, decorator.decoration, decorator.priority
      ));
   }

   fn update_button(&self, id: u64, button: &ButtonSpec) {
      record(format!("update_button {id:?} {button:?}"));
      self.with(|state| {
         for (_, drawn, known) in &mut state.buttons {
            if *known == id {
               drawn.clone_from(button);
            }
         }
      });
   }

   fn unmount(&self, id: u64) {
      record(format!("unmount {id:?}"));
      self.free(&format!("button {id}"));
      self.with(|state| state.icons.retain(|(held, ..)| *held != id));
   }

   fn remove_shortcut(&self, id: u64) {
      record(format!("remove_shortcut {id:?}"));
      self.free(&format!("shortcut {id}"));
   }

   fn voice_status(&self) -> Result<(), UiRefusal> {
      self.asked("voice_status".to_owned(), Host::desktop_ui)
   }

   fn show_voice_status(&self, id: u64, text: Option<&str>) {
      record(format!("show_voice_status {id:?} {text:?}"));
      self.set(format!("voice status {id}"), text.is_some());
      self.with(|state| {
         if let Some(text) = text {
            state.voice_status.insert(id, text.to_owned());
         } else {
            state.voice_status.remove(&id);
         }
      });
   }

   fn show_user_panel(&self, id: u64, panel: Option<&PanelSpec>) {
      record(format!("show_user_panel {id:?} {panel:?}"));
      match panel {
         Some(_) => self.keep(format!("panel {id}")),
         None => self.free(&format!("panel {id}")),
      }
      self.with(|state| state.panel = panel.cloned());
   }

   fn remove_user_panel(&self, id: u64) {
      record(format!("remove_user_panel {id:?}"));
      self.free(&format!("panel {id}"));
      self.with(|state| state.panel = None);
   }

   fn set_dm_list(&self, id: u64, layout: DmListLayoutSpec) -> Result<(), UiRefusal> {
      self.asked(format!("set_dm_list {id:?}"), Host::desktop_ui)?;
      self.keep(format!("dm_list {id}"));
      self.with(|state| state.dm_list = Some((id, layout)));
      Ok(())
   }

   fn update_dm_list(&self, id: u64, layout: DmListLayoutSpec) {
      record(format!("update_dm_list {id:?}"));
      self.with(|state| {
         if let Some((held, current)) = &mut state.dm_list
            && *held == id
         {
            *current = layout;
         }
      });
   }

   fn remove_dm_list(&self, id: u64) {
      record(format!("remove_dm_list {id:?}"));
      self.free(&format!("dm_list {id}"));
      self.with(|state| state.dm_list.take_if(|(held, _)| *held == id));
   }

   fn update_page(&self, id: u64, page: &PageSpec) {
      record(format!("update_page {id:?} {page:?}"));
      self.with(|state| state.page = Some((id, page.clone())));
   }

   fn close_page(&self, id: u64) {
      record(format!("close_page {id:?}"));
      self.free(&format!("page {id}"));
      self.with(|state| state.page.take_if(|(open, _)| *open == id));
   }

   fn command_removed(&self, id: u64) {
      record(format!("command_removed {id:?}"));
      self.free(&format!("command {id}"));
   }

   fn let_go(&self, holding: Holding) {
      record(format!("let_go {holding:?}"));
      self.free(&format!("{holding:?}"));
      self.with(|state| {
         match holding {
            Holding::StreamCodecs(id) => phoenix_runtime::codecs::release(id),
            Holding::Tweak(held) => {
               state.tweaks.retain(|(id, _)| *id != held);
               state.sounds.retain(|(id, _, _)| *id != held);
            },
            Holding::Hidden(held) => state.hidden.retain(|(id, _)| *id != held),
         }
      });
   }

   fn pickers(&self, picker: Picker, on: bool) {
      record(format!("pickers {picker:?} {on:?}"));
      self.set(format!("picker {picker:?}"), on);
   }

   fn drop_look(&self, id: u64) {
      record(format!("drop_look {id:?}"));
      self.free(&format!("look {id}"));
      self.with(|state| state.looks.retain(|(known, _)| *known != id));
   }

   fn action_removed(&self, action: &WasmAction) {
      record(format!("action_removed {action:?}"));
      self.free(&format!("action {}", action.id));
      self.with(|state| state.actions.retain(|(.., id)| *id != action.id));
   }

   fn gif_action_removed(&self, action: &WasmGifAction) {
      record(format!("gif_action_removed {action:?}"));
      self.free(&format!("gif action {}", action.id));
   }

   fn media_action_removed(&self, action: &WasmMediaAction) {
      record(format!("media_action_removed {action:?}"));
      self.free(&format!("media action {}", action.id));
      self.with(|state| state.media.retain(|(_, id)| *id != action.id));
   }

   fn completions_removed(&self, id: u64) {
      record(format!("completions_removed {id:?}"));
      self.free(&format!("completions {id}"));
   }

   fn supports_decoration(&self, decoration: Decoration) -> Result<(), UiRefusal> {
      self.with(|state| {
         match (decoration, state.host) {
            (Decoration::TimeoutTooltip, Host::Linux | Host::Windows) => Ok(()),
            (Decoration::TimeoutTooltip, _) => Err(UiRefusal::NotOnThisPlatform),
            _ => Ok(()),
         }
      })
   }

   fn decorator_removed(&self, decorator: &WasmDecorator) {
      record(format!("decorator_removed {decorator:?}"));
      self.free(&format!("decorator {}", decorator.id));
   }

   fn tab_removed(&self, tab: &WasmTab) {
      record(format!("tab_removed {tab:?}"));
      self.free(&format!("tab {}", tab.id));
   }

   fn mount_button(
      &self,
      plugin: &str,
      slot: MountSlot,
      id: u64,
      button: &ButtonSpec,
   ) -> Result<(), UiRefusal> {
      self.asked(
         format!("mount_button {plugin:?} {slot:?} {id:?} {button:?}"),
         |host| {
            if !host.desktop() {
               MobileSlot::try_from(slot)?;
            }

            Ok(())
         },
      )?;

      self.keep(format!("button {id}"));
      self.with(|state| state.buttons.push((slot, button.clone(), id)));
      Ok(())
   }

   fn set_folder_icon(&self, id: u64, folder: u64, url: &str) -> Result<(), UiRefusal> {
      self.asked(
         format!("set_folder_icon {id:?} {folder:?} {url:?}"),
         Host::desktop_ui,
      )?;
      self.with(|state| state.icons.push((id, folder, url.to_owned())));
      Ok(())
   }

   fn add_shortcut(&self, id: u64, shortcut: ShortcutSpec) -> Result<(), UiRefusal> {
      self.asked(
         format!("add_shortcut {id:?} {shortcut:?}"),
         Host::desktop_ui,
      )?;

      self.keep(format!("shortcut {id}"));
      Ok(())
   }

   fn add_global_shortcut(&self, id: u64, shortcut: ShortcutSpec) -> Result<(), UiRefusal> {
      self.asked(
         format!("add_global_shortcut {id:?} {shortcut:?}"),
         Host::windows_ui,
      )?;
      self.keep(format!("global shortcut {id}"));
      self.with(|state| state.global.push((id, shortcut)));
      Ok(())
   }

   fn remove_global_shortcut(&self, id: u64) {
      record(format!("remove_global_shortcut {id:?}"));
      self.free(&format!("global shortcut {id}"));
      self.with(|state| state.global.retain(|(held, _)| *held != id));
   }

   fn record_shortcut(&self, owner: &str, _timeout: Duration) -> Result<ShortcutWait, UiRefusal> {
      self.asked(format!("record_shortcut {owner:?}"), Host::windows_ui)?;
      // Desktop records only while the plugin's own settings page is open.
      if !self.with(|state| std::mem::take(&mut state.settings)) {
         return Err(UiRefusal::Failed);
      }
      // With nothing pressed the recording runs out, as it does after its
      // timeout, and Escape alone cancels it as Windows does.
      let pressed = self
         .with(|state| state.pressing.pop_front())
         .filter(|pressed| {
            &*pressed.key != "escape" || pressed.ctrl || pressed.shift || pressed.alt
         });
      Ok(Box::new(move || pressed))
   }

   fn user_panels(&self) -> Result<(), UiRefusal> {
      self.asked("user_panels".to_owned(), Host::desktop_ui)
   }

   fn open_page(&self, id: u64, page: &PageSpec) -> Result<(), UiRefusal> {
      record(format!("open_page {id:?} {page:?}"));
      self.keep(format!("page {id}"));
      self.with(|state| state.page = Some((id, page.clone())));
      Ok(())
   }

   fn insert_composer(&self, text: &str) -> Result<(), UiRefusal> {
      record(format!("insert_composer {text:?}"));
      self.with(|state| state.composed.push(text.to_owned()));
      Ok(())
   }

   fn composer_text(&self) -> Option<String> {
      record("composer_text".to_owned());
      self.with(|state| state.discord.open().map(|_| state.draft.clone()))
   }

   fn start_gesture(&self, message: u64, gesture: Gesture) -> Result<(), UiRefusal> {
      record(format!("start_gesture {message} {gesture:?}"));
      Ok(())
   }

   fn record_voice(&self, channel: u64) -> Result<(), UiRefusal> {
      self.with(|state| {
         if !matches!(state.host, Host::Linux | Host::Windows) {
            return Err(UiRefusal::NotOnThisPlatform);
         }
         state.voice.push(channel);
         Ok(())
      })
   }

   fn command_added(&self, command: &WasmCommand) -> Result<(), CommandRefusal> {
      record(format!("command_added {command:?}"));
      self.keep(format!("command {}", command.id));
      Ok(())
   }

   fn copy(&self, text: &str) -> Result<(), UiRefusal> {
      record(format!("copy {text:?}"));
      self.with(|state| state.copied.push(text.to_owned()));
      Ok(())
   }

   fn open_url(&self, url: &str) -> Result<(), UiRefusal> {
      record(format!("open_url {url:?}"));
      self.with(|state| state.opened.push(url.to_owned()));
      Ok(())
   }

   fn double_taps(&self, on: bool) -> Result<(), UiRefusal> {
      record(format!("double_taps {on:?}"));
      self.set("double taps".to_owned(), on);
      Ok(())
   }

   fn image_lens(&self, lens: Option<(u64, ImageLens)>) -> Result<(), UiRefusal> {
      if let Some((_, lens)) = lens {
         self.asked(format!("image_lens {lens:?}"), |host| {
            match host {
               Host::Windows => Ok(()),
               Host::Linux if !lens.nearest => Ok(()),
               _ => Err(UiRefusal::NotOnThisPlatform),
            }
         })?;
      }
      self.set("image lens".to_owned(), lens.is_some());
      self.with(|state| state.lens = lens);
      Ok(())
   }

   fn message_clicks(&self, on: bool) -> Result<(), UiRefusal> {
      self.asked(format!("message_clicks {on:?}"), |_| Ok(()))?;
      self.set("message clicks".to_owned(), on);
      Ok(())
   }

   fn keys_held(&self) -> Option<HeldKeys> {
      self.with(|state| matches!(state.host, Host::Linux | Host::Windows).then_some(state.held))
   }

   fn voice_joins(&self, on: bool) -> Result<(), UiRefusal> {
      self.asked(format!("voice_joins {on:?}"), Host::desktop_ui)?;
      self.set("voice joins".to_owned(), on);
      Ok(())
   }

   fn themes(&self) -> Result<Vec<ThemeInfo>, LookError> {
      self.asked("themes".to_owned(), Host::desktop_look)?;
      Ok(Vec::new())
   }

   fn set_look(&self, id: u64, look: &Look) -> Result<(), LookError> {
      self.asked(format!("set_look {id:?} {look:?}"), Host::desktop_look)?;
      self.keep(format!("look {id}"));
      self.with(|state| state.looks.push((id, look.clone())));
      Ok(())
   }

   fn open_themes_folder(&self) -> Result<(), LookError> {
      self.asked("open_themes_folder".to_owned(), Host::desktop_look)
   }

   fn show_folder(&self, _dir: &Path) -> Result<(), UiRefusal> {
      self.asked("show_folder".to_owned(), Host::desktop_ui)
   }

   fn save_path(&self, suggested: &str) -> Result<Option<PathBuf>, UiRefusal> {
      self.asked(format!("save_path {suggested}"), Host::desktop_ui)?;
      Ok(None)
   }

   fn font_families(&self) -> Result<Vec<String>, LookError> {
      self.asked("font_families".to_owned(), Host::desktop_look)?;
      Ok(FONTS.map(str::to_owned).into())
   }

   fn import_font(&self, plugin: &str) -> Result<bool, LookError> {
      self.asked(format!("import_font {plugin:?}"), Host::android_fonts)?;
      Ok(false)
   }

   fn set_face(&self, plugin: &str, face: Face) -> Result<(), LookError> {
      self.asked(format!("set_face {plugin:?} {face:?}"), Host::android_fonts)
   }

   fn restart(&self) -> Result<(), LookError> {
      self.asked("restart".to_owned(), |host| {
         if matches!(host, Host::Ios) {
            Err(LookError::NotOnThisPlatform)
         } else {
            Ok(())
         }
      })
   }

   fn choose(
      &self,
      title: Option<&str>,
      message: Option<&str>,
      options: &[ChoiceSpec],
   ) -> Result<Option<u32>, UiRefusal> {
      record(format!("choose {title:?} {message:?} {options:?}"));
      Ok(self.with(|state| state.picks.pop_front()))
   }

   fn page_control(&self, control: PageControl) -> Result<(), UiRefusal> {
      self.asked(format!("page_control {control:?}"), |host| {
         if host.desktop() {
            Ok(())
         } else {
            control.on_mobile()
         }
      })
   }

   fn gif_action_added(&self, action: &WasmGifAction) -> Result<(), UiRefusal> {
      self.asked(format!("gif_action_added {action:?}"), Host::desktop_ui)?;
      self.keep(format!("gif action {}", action.id));
      Ok(())
   }

   fn media_action_added(&self, action: &WasmMediaAction) -> Result<(), UiRefusal> {
      self.asked(format!("media_action_added {action:?}"), Host::desktop_ui)?;
      self.keep(format!("media action {}", action.id));
      self.with(|state| state.media.push((action.row.label.clone(), action.id)));
      Ok(())
   }

   fn completions_added(&self, completions: WasmCompletions) -> Result<(), UiRefusal> {
      self.asked(
         format!("completions_added {completions:?}"),
         Host::desktop_ui,
      )?;

      self.keep(format!("completions {}", completions.id));
      Ok(())
   }

   fn tab_added(&self, tab: &WasmTab) -> Result<(), UiRefusal> {
      record(format!("tab_added {tab:?}"));
      self.keep(format!("tab {}", tab.id));
      Ok(())
   }

   fn show_tab(&self, tab: &WasmTab, user: u64, id: u64, page: &PageSpec) -> Result<(), UiRefusal> {
      record(format!("show_tab {tab:?} {user:?} {id:?} {page:?}"));
      Ok(())
   }

   fn sounds(&self) -> Result<Vec<String>, UiRefusal> {
      self.asked("sounds".to_owned(), Host::desktop_ui)?;
      Ok(vec!["message1".to_owned(), "call_ringing".to_owned()])
   }

   fn import_sound(&self, plugin: &str, name: &str) -> Result<bool, UiRefusal> {
      self.asked(format!("import_sound {plugin:?} {name:?}"), Host::desktop_ui)?;
      self.with(|state| {
         let picked = state.file.take().unwrap_or(Ok(false))?;
         if picked && !state.imported.iter().any(|sound| sound == name) {
            state.imported.push(name.to_owned());
         }
         Ok(picked)
      })
   }

   fn replace_sound(
      &self,
      plugin: &str,
      name: &str,
      source: SoundSource,
   ) -> Result<Holding, UiRefusal> {
      self.asked(format!("replace_sound {plugin:?} {name:?} {source:?}"), Host::desktop_ui)?;
      let holding = self.with(|state| {
         if source == SoundSource::Imported && !state.imported.iter().any(|sound| sound == name) {
            return Err(UiRefusal::Failed);
         }
         let held = state.next();
         state.sounds.push((held, name.to_owned(), source));
         Ok(Holding::Tweak(held))
      })?;
      self.keep(format!("{holding:?}"));
      Ok(holding)
   }

   fn take(&self, plugin: &str, tweak: Tweak) -> Result<Holding, UiRefusal> {
      self.asked(format!("take {plugin:?} {tweak:?}"), |host| {
         if host.desktop() {
            return tweak.check_desktop(host.names());
         }

         MobileTweak::try_from(tweak).map(drop)
      })?;

      if let Tweak::StreamCodecs(options) = tweak {
         phoenix_runtime::codecs::ready();
         let holding = phoenix_runtime::codecs::take(options)?;
         self.keep(format!("{holding:?}"));
         return Ok(holding);
      }

      let held = self.with(|state| {
         let held = state.next();
         state.tweaks.push((held, tweak));
         held
      });
      let holding = Holding::Tweak(held);
      self.keep(format!("{holding:?}"));
      Ok(holding)
   }

   fn hide(&self, plugin: &str, id: &str) -> Result<Holding, UiRefusal> {
      record(format!("hide {plugin:?} {id:?}"));
      let held = self.with(|state| {
         let held = state.next();
         state.hidden.push((held, id.to_owned()));
         held
      });
      let holding = Holding::Hidden(held);
      self.keep(format!("{holding:?}"));
      Ok(holding)
   }

   fn host(&self) -> (&'static str, &'static str) {
      self.with(|state| state.host.names())
   }
}
