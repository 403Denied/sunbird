//! The worker thread that runs plugin callbacks, and the jobs it takes.

use std::sync::{
   LazyLock,
   Mutex,
   PoisonError,
   mpsc::{
      self,
      Receiver,
      Sender,
   },
};

use phoenix_runtime::{
   MenuTarget,
   PageEvent,
   js::Engine,
   store,
};
use phoenix_ui_mobile::{
   Op,
   Props,
};
use phoenix_wire::{
   Key,
   Value,
};
use serde::Deserialize;

use crate::{
   bridge,
   js::{
      mount::mount_callback,
      page::page_press,
      ui::{
         ui_evaluate,
         ui_press,
      },
      view,
   },
   patches::{
      ContributionId,
      Draft,
      Outcome,
      Patches,
      Place,
      RESULTS_CAP,
      UiContext,
      aids::message_id,
      banners,
      banners::BannerSpec,
      commands,
      delete_confirm,
      double_tap,
      emoji,
      menu::{
         Answer,
         MenuItem,
         SheetBody,
      },
      mount,
      mount::{
         MountBefore,
         MountNode,
      },
      nodes::NodeInfo,
      pages,
      pages::PageSection,
      patches,
      profile,
      targets::Target,
      tree,
      wasm,
      wasm::Subject,
   },
};

pub enum Job {
   Refresh(Target),
   ConfirmDelete(i32, Place),
   Evaluate(ContributionId, Place),
   Evaluated(ContributionId, Place, Outcome),
   Press(ContributionId, Place),
   Suggest,
   /// Fits the message box to what is typed in it.
   ArrangeComposer,
   Pick {
      input: i32,
      name:  String,
   },
   Submit {
      input: i32,
      text:  String,
      frame: Vec<u8>,
   },
   /// Appends `text` to the open message box and sends whether one was open.
   InsertComposer {
      text:   String,
      answer: mpsc::SyncSender<bool>,
   },
   /// Open a plugin's profile tab on `pager`.
   Select {
      pager:        i32,
      contribution: ContributionId,
   },
   /// Open Phoenix's tab `index` on `pager`.
   Leave {
      pager: i32,
      index: i32,
   },
   Block {
      contribution: ContributionId,
      place:        Place,
      index:        u32,
      text:         Option<String>,
      /// The text box to empty.
      input:        Option<i32>,
   },
   PageHeight {
      pager:        i32,
      contribution: ContributionId,
      height:       f64,
   },
   /// Submit the text box `index` on `contribution`'s page.
   Send {
      contribution: ContributionId,
      place:        Place,
      index:        u32,
   },
   /// Show a menu sheet. The chosen row's index, or -1, goes to `answer`,
   /// which is dropped unanswered when no sheet can be drawn.
   Menu {
      title:  Option<String>,
      body:   Option<SheetBody>,
      items:  Vec<MenuItem>,
      answer: Answer,
   },
   /// Press wasm action `action` on `on` with its child row `child`.
   ActionChild {
      action: u64,
      child:  u32,
      on:     Subject,
   },
   /// Close menu `menu`, answering `index`.
   CloseMenu {
      menu:  u32,
      index: i32,
   },
   /// Push a full-screen page onto the active navigator.
   OpenPage {
      id:       u32,
      title:    String,
      sections: Vec<PageSection>,
   },
   /// Push wasm page `id`, its tree drawn as `root`.
   OpenTree {
      id:    u32,
      title: String,
      root:  Draft,
   },
   /// Draw `root` in place of wasm page `id`'s tree.
   ReplaceTree {
      id:   u32,
      root: Draft,
   },
   /// Pass what the user did on wasm page `page` to its plugin.
   TreeEvent {
      page:  u32,
      event: PageEvent,
   },
   /// Pop plugin full-screen page `id`.
   ClosePage(u32),
   /// Run button `index` on plugin full-screen page `page`.
   PagePress {
      page:  u32,
      index: u32,
   },
   /// Reconcile `hidden: true` across live nodes matching `self.hidden`.
   RefreshHidden,
   /// A press on custom emoji `id` in the picker, held for the `onEmojiPick`
   /// handlers.
   Emoji {
      input: i32,
      id:    String,
      frame: Vec<u8>,
   },
   /// A press on sticker `id` in the picker, held for the `onStickerPick`
   /// handlers.
   Sticker {
      id:    String,
      frame: Vec<u8>,
   },
   /// Re-apply declarative `PatchTarget::List` prop patches to live lists.
   RefreshPropPatches,
   /// Send a raw `Op::Update` requested by `phoenix.ui.update`.
   UpdateNode {
      node:  i32,
      props: Props,
   },
   /// A view event matching one or more `phoenix.ui.onEvent` handlers.
   ViewEvent {
      node:       i32,
      event:      Key,
      payload:    Value,
      aid:        Option<String>,
      message_id: Option<String>,
      frame:      Option<Vec<u8>>,
   },
   /// A node matching one or more `phoenix.ui.onNode` watchers was created.
   NodeCreated {
      watchers: Vec<u64>,
      info:     NodeInfo,
   },
   /// Show a native top in-app notification banner.
   ShowBanner(BannerSpec),
   /// Show any banners queued while waiting for the root UI to settle.
   FlushBanners,
   /// Dismiss in-app notification banner `id` if still visible.
   DismissBanner(u32),
   /// User tapped in-app notification banner `id`.
   BannerPressed(u32),
   /// Mount a raw JS-built subtree onto `parent` (or `mirror.root()` when
   /// None).
   Mount {
      id:     u32,
      parent: Option<i32>,
      before: MountBefore,
      node:   MountNode,
   },
   /// Unmount a raw JS-built subtree.
   Unmount(u32),
   /// Redraw a raw JS-built subtree in place.
   Remount {
      id:   u32,
      node: MountNode,
   },
   /// Run callback `callback` for raw JS mount `mount`.
   MountCallback {
      mount:    u32,
      callback: u32,
   },
}

/// Plugins queue jobs while they load, before `start` spawns the worker, so
/// those jobs wait in the channel until the worker takes the receiver.
static WORKER: LazyLock<Worker> = LazyLock::new(|| {
   let (sender, receiver) = mpsc::channel();
   Worker {
      sender,
      receiver: Mutex::new(Some(receiver)),
   }
});

struct Worker {
   sender:   Sender<Job>,
   receiver: Mutex<Option<Receiver<Job>>>,
}

pub const WORKER_THREAD: &str = "phoenix-patches";

pub fn take_jobs() -> Option<Receiver<Job>> {
   WORKER
      .receiver
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .take()
}

#[cfg(not(test))]
pub fn queue(job: Job) {
   let _ = try_queue(job);
}

#[cfg(test)]
thread_local! {
   static QUEUED: std::cell::RefCell<Vec<Job>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Keeps `job` for the test on this thread to read with [`queued`].
#[cfg(test)]
pub fn queue(job: Job) {
   QUEUED.with_borrow_mut(|jobs| jobs.push(job));
}

/// The jobs this thread's test queued since it last asked.
#[cfg(test)]
pub fn queued() -> Vec<Job> {
   QUEUED.with_borrow_mut(std::mem::take)
}

/// [`queue`], returning whether the worker took the job.
pub fn try_queue(job: Job) -> bool {
   let sent = WORKER.sender.send(job).is_ok();
   if !sent {
      log::warn!("patches: the worker is gone");
   }
   sent
}

/// Runs `job`'s plugin calls, then returns the ops it leaves for the screen.
/// The engine and the patch state are never held together.
pub fn run(job: Job) -> Vec<Op> {
   match job {
      Job::Refresh(target) => patches().refreshed(target),
      Job::ConfirmDelete(id, on) => delete_confirm::answer(id, on),
      Job::Select {
         pager,
         contribution,
      } => patches().select_tab(pager, contribution),
      Job::Leave { pager, index } => patches().leave_tab(pager, Some(index)),
      Job::PageHeight {
         pager,
         contribution,
         height,
      } => patches().page_height(pager, contribution, height),
      Job::Send {
         contribution,
         place,
         index,
      } => profile::send(contribution, &place, index),
      Job::Menu {
         title,
         body,
         items,
         answer,
      } => patches().open_menu(title.as_deref(), body.as_ref(), items, answer),
      Job::CloseMenu { menu, index } => patches().close_menu(menu, index),
      Job::ActionChild { action, child, on } => {
         on.press(action, Some(child));
         Vec::new()
      },
      Job::OpenPage {
         id,
         title,
         sections,
      } => pages::open_sections(id, &title, sections),
      Job::OpenTree { id, title, root } => pages::open(id, &title, root),
      Job::ReplaceTree { id, root } => patches().replace_tree(id, root),
      Job::TreeEvent { page, event } => {
         tree::event(page, event);
         Vec::new()
      },
      Job::ClosePage(id) => pages::close(id),
      Job::PagePress { page, index } => callback(|engine| page_press(engine, page, index)),
      Job::RefreshHidden => patches().refresh_hidden(),
      Job::Block {
         contribution,
         place,
         index,
         text,
         input,
      } => profile::block(contribution, &place, index, text, input),
      Job::Evaluate(contribution, place) => evaluate(contribution, place),
      Job::Evaluated(contribution, place, outcome) => {
         patches().evaluated(contribution, place, outcome)
      },
      Job::Press(contribution, place) => press(contribution, &place),
      Job::Suggest => patches().suggested(),
      Job::ArrangeComposer => patches().arrange_composer(),
      Job::Pick { input, name } => patches().pick(input, &name),
      Job::Submit { input, text, frame } => commands::submit(input, &text, &frame),
      Job::InsertComposer { text, answer } => commands::insert_composer(&text, &answer),
      Job::Emoji { input, id, frame } => emoji::pick(input, &id, &frame),
      Job::Sticker { id, frame } => emoji::pick_sticker_press(&id, &frame),
      Job::RefreshPropPatches => patches().refresh_list_patches(),
      Job::UpdateNode { node, props } => vec![Op::Update { id: node, props }],
      Job::ViewEvent {
         node,
         event,
         payload,
         aid,
         message_id,
         frame,
      } => {
         view_event(
            node,
            event,
            &payload,
            aid.as_deref(),
            message_id.as_deref(),
            frame,
         )
      },
      Job::NodeCreated { watchers, info } => node_created(&watchers, &info),
      Job::ShowBanner(spec) => patches().show_banner(spec),
      Job::FlushBanners => patches().flush_banners(),
      Job::DismissBanner(id) => banners::dismiss(id),
      Job::BannerPressed(id) => banners::pressed(id),
      Job::Mount {
         id,
         parent,
         before,
         node,
      } => patches().open_mount(id, parent, before, node),
      Job::Unmount(id) => mount::close(id),
      Job::Remount { id, node } => mount::redrawn(id, node),
      Job::MountCallback {
         mount,
         callback: id,
      } => callback(|engine| mount_callback(engine, mount, id)),
   }
}

fn node_created(watchers: &[u64], info: &NodeInfo) -> Vec<Op> {
   if watchers.contains(&double_tap::ID) {
      double_tap::sheet_opened(info);
   }
   callback(|engine| view::node_created(engine, watchers, info))
}

fn callback(call: impl FnOnce(&Engine)) -> Vec<Op> {
   if let Some(engine) = phoenix_runtime::engine() {
      call(&engine);
   }
   Vec::new()
}

/// Runs `contribution`'s press in the engine that owns it.
fn press(contribution: ContributionId, place: &Place) -> Vec<Op> {
   let context = press_context(place);
   if wasm::press(contribution, subject(place, &context)) {
      return Vec::new();
   }
   callback(|engine| {
      ui_press(engine, contribution, &context);
   })
}

/// What a menu at `place` is on.
fn subject(place: &Place, context: &UiContext) -> Option<Subject> {
   match place {
      Place::Channel(id) => Some(Subject::Menu(MenuTarget::Channel, id.parse().ok()?)),
      Place::Guild(id) => {
         let id = id.clone().or_else(open_guild)?;
         Some(Subject::Menu(MenuTarget::Guild, id.parse().ok()?))
      },
      _ => context.message.clone().map(Subject::Message),
   }
}

fn evaluate(contribution: ContributionId, place: Place) -> Vec<Op> {
   let target = patches()
      .contributions
      .iter()
      .find(|known| known.id == contribution)
      .map(|known| known.target);
   if target.is_some_and(Target::decorates) {
      return decorate(contribution, place);
   }
   // A wasm tab's page arrives later, when its plugin shows a tree.
   if let Place::User(Some(user)) = &place
      && wasm::tab_opened(contribution, user)
   {
      return Vec::new();
   }
   // A message action's `visible` decides on the message, so it gets the
   // same context as the press.
   let action = matches!(
      target,
      Some(
         Target::Action
            | Target::ActionTop
            | Target::ChannelAction
            | Target::ChannelActionTop
            | Target::ServerAction
      )
   );
   let context = if action {
      press_context(&place)
   } else {
      let message_id = match &place {
         Place::Message(id) => Some(id.clone()),
         // A message without text whose row names it nowhere.
         Place::MessageNear { .. } => press_context(&place).message_id,
         _ => None,
      };
      // Read apart: a guard held in the literal below would lock out
      // `press_context`, which takes it too.
      let channel_id = patches().channel.clone();
      UiContext {
         channel_id,
         message_id,
         user_id:         match &place {
            Place::User(id) => id.clone(),
            _ => None,
         },
         current_user_id: None,
         message:         None,
      }
   };
   let owned = match &place {
      _ if action => wasm::visible(contribution, subject(&place, &context)),
      _ if target == Some(Target::Status) => wasm::visible(contribution, None),
      Place::Message(id) | Place::User(Some(id)) => wasm::render(contribution, id),
      Place::MessageNear { .. } => {
         let Some(id) = &context.message_id else {
            return patches().evaluated(contribution, place, Outcome::Text(None));
         };
         wasm::render(contribution, id)
      },
      _ => None,
   };
   let outcome = owned.or_else(|| {
      phoenix_runtime::engine()
         .and_then(|engine| ui_evaluate(&engine, contribution, &place, &context))
   });
   outcome.map_or_else(Vec::new, |outcome| {
      patches().evaluated(contribution, place, outcome)
   })
}

/// Evaluates member or header decoration `contribution` for the user `place`
/// is about, or draws nothing when there is none, like in a group DM.
fn decorate(contribution: ContributionId, place: Place) -> Vec<Op> {
   let known = patches().users.get(&place).cloned();
   let user = if let Some(user) = known {
      user
   } else {
      let user = match &place {
         Place::User(user) => user.clone(),
         Place::Message(message) => message_author(message),
         Place::Channel(channel) => {
            match dm_recipient(channel) {
               Recipient::One(user) => Some(user),
               Recipient::Nobody => None,
               // Left out of `users`, so the next redraw looks again.
               Recipient::Uncached => {
                  return patches().evaluated(contribution, place, Outcome::Text(None));
               },
            }
         },
         Place::MessageNear { .. } | Place::Guild(_) | Place::Screen => None,
      };
      let mut state = patches();
      if state.users.len() >= RESULTS_CAP {
         state.users.clear();
      }
      state.users.insert(place.clone(), user.clone());
      drop(state);
      user
   };
   let Some(user) = user else {
      return patches().evaluated(contribution, place, Outcome::Text(None));
   };
   if let Some(outcome) = wasm::render(contribution, &user) {
      return patches().evaluated(contribution, place, outcome);
   }
   let context = UiContext {
      user_id: Some(user),
      ..UiContext::default()
   };
   let outcome = phoenix_runtime::engine()
      .and_then(|engine| ui_evaluate(&engine, contribution, &place, &context));
   outcome.map_or_else(Vec::new, |outcome| {
      patches().evaluated(contribution, place, outcome)
   })
}

/// A row of Phoenix's cache by its key, as JSON.
fn cached<T: for<'de> Deserialize<'de>>(table: &str, key: String) -> Option<T> {
   let database = store::database(&phoenix_runtime::state()?.files_dir()).ok()?;
   // `LIKE` for a message, whose key starts with a channel we do not know.
   let sql = format!("SELECT CAST(v AS TEXT) AS v FROM {table} WHERE k LIKE ? LIMIT 1");
   let rows = store::query(&database, &sql, &[key])
      .inspect_err(|err| log::warn!("patches: {table}: {err}"))
      .ok()?;
   serde_json::from_str(rows.first("v")?.text()?).ok()
}

/// The author of `message` in Phoenix's cache.
fn message_author(message: &str) -> Option<String> {
   #[derive(Deserialize)]
   struct Message {
      author: Author,
   }
   cached::<Message>("messages", format!("%:{message:0>20}"))
      .map(|message| message.author.id.into())
}

#[derive(Deserialize)]
struct Author {
   id: Snowflake,
}

/// Whether cached `message` has no text and follows `previous` by the same
/// author, which is when Phoenix's row for it shows no message id. A row count
/// that disagrees with the cache then finds no message instead of a wrong one.
fn grouped_without_text(message: &str, previous: &str) -> bool {
   #[derive(Deserialize)]
   struct Message {
      author:  Author,
      #[serde(default)]
      content: String,
   }
   let parse = |json| serde_json::from_str::<Message>(json).ok();
   let (Some(message), Some(previous)) = (parse(message), parse(previous)) else {
      return false;
   };
   message.content.is_empty() && String::from(message.author.id) == String::from(previous.author.id)
}

/// Whom a DM channel is with.
enum Recipient {
   /// The one user of a DM.
   One(String),
   /// A group DM, or a channel that names no single user.
   Nobody,
   /// Not in Phoenix's cache yet.
   Uncached,
}

/// The recipient of DM `channel` in Phoenix's cache, kept under the empty
/// guild.
fn dm_recipient(channel: &str) -> Recipient {
   #[derive(Deserialize)]
   struct Channel {
      r#type:        u8,
      recipient_ids: Vec<Snowflake>,
   }
   let Some(channel) = cached::<Channel>("channels", format!("{:0>20}:{channel:0>20}", 0)) else {
      return Recipient::Uncached;
   };
   match <[Snowflake; 1]>::try_from(channel.recipient_ids) {
      Ok([user]) if channel.r#type == 1 => Recipient::One(user.into()),
      _ => Recipient::Nobody,
   }
}

fn view_event(
   node: i32,
   event: Key,
   payload: &Value,
   aid: Option<&str>,
   message_id: Option<&str>,
   frame: Option<Vec<u8>>,
) -> Vec<Op> {
   let context = message_id.map(|id| press_context(&Place::Message(id.to_owned())));
   let message = context.as_ref().and_then(|context| context.message.as_deref());
   if message.is_some_and(|message| double_tap::tapped(node, event, payload, message)) {
      return Vec::new();
   }
   // A click a plugin took is kept from Discord, which the held frame is.
   if frame.is_some() && message.is_some_and(|message| double_tap::clicked(event, message)) {
      return Vec::new();
   }
   let consumed = phoenix_runtime::engine().is_some_and(|engine| {
      view::view_event(
         &engine,
         node,
         event,
         payload,
         aid,
         context.as_ref(),
         frame.is_some(),
      )
   });
   if let Some(frame) = frame
      && !consumed
   {
      patches().resent.push(frame.clone());
      if !bridge::inject(&frame) {
         patches().resent.retain(|sent| *sent != frame);
         log::warn!("patches: view event re-inject failed");
      }
   }
   Vec::new()
}

/// A snowflake, which Phoenix's cache keeps as a string or a number.
#[derive(Deserialize)]
#[serde(untagged)]
enum Snowflake {
   Text(String),
   Number(u64),
}

impl From<Snowflake> for String {
   fn from(id: Snowflake) -> Self {
      match id {
         Snowflake::Text(text) => text,
         Snowflake::Number(number) => number.to_string(),
      }
   }
}

/// The `me` row of Phoenix's `meta` table.
#[derive(Deserialize)]
struct Me {
   id: Snowflake,
}

/// The `selected` row of Phoenix's `meta` table.
#[derive(Deserialize)]
struct Selected {
   channel_id: Snowflake,
   guild_id:   Option<Snowflake>,
}

/// The open server, or `None` in DMs.
pub fn open_guild() -> Option<String> {
   let database = store::database(&phoenix_runtime::state()?.files_dir()).ok()?;
   let selected = store::meta(&database, "selected").ok().flatten()?;
   let selected = serde_json::from_str::<Selected>(&selected).ok()?;
   selected.guild_id.map(Into::into)
}

/// `ctx` for a press: the open channel, and the message when there is one.
/// It reads Phoenix's cache, so it runs on the worker.
pub fn press_context(place: &Place) -> UiContext {
   let database =
      phoenix_runtime::state().and_then(|state| store::database(&state.files_dir()).ok());
   let rows = |sql: &str, args: &[String]| {
      let database = database.as_ref()?;
      store::query(database, sql, args)
         .inspect_err(|err| log::warn!("patches: {sql}: {err}"))
         .ok()
   };
   let message = |id: &str| {
      let found = rows("SELECT k, v FROM messages WHERE k LIKE ? LIMIT 1", &[
         format!("%:{id:0>20}"),
      ]);
      let text = |column| found.as_ref()?.first(column)?.text();
      let channel =
         text("k").and_then(|key| Some(key.split(':').next()?.trim_start_matches('0').to_owned()));
      (channel, text("v").map(str::to_owned))
   };

   // The list keeps no id on some rows; keys sort like ids, all padded to 20.
   let near = |anchor: &str, offset: i32| {
      let found = rows("SELECT k FROM messages WHERE k LIKE ? LIMIT 1", &[format!(
         "%:{anchor:0>20}"
      )])?;
      let anchor = found.first("k")?.text()?;
      let channel = anchor.split(':').next()?;
      let (compare, order) = if offset > 0 {
         (">", "ASC")
      } else {
         ("<", "DESC")
      };
      let skip = offset.unsigned_abs().checked_sub(1)?;
      let sql = format!(
         "SELECT k, CAST(v AS TEXT) AS v FROM messages WHERE k {compare} ? AND k LIKE ? ORDER BY \
          k {order} LIMIT 1 OFFSET {skip}"
      );
      let target = rows(&sql, &[anchor.to_owned(), format!("{channel}:%")])?;
      let key = target.first("k")?.text()?;
      let previous = rows(
         "SELECT CAST(v AS TEXT) AS v FROM messages WHERE k < ? AND k LIKE ? ORDER BY k DESC \
          LIMIT 1",
         &[key.to_owned(), format!("{channel}:%")],
      )?;
      if !grouped_without_text(target.first("v")?.text()?, previous.first("v")?.text()?) {
         return None;
      }
      Some(key.rsplit(':').next()?.trim_start_matches('0').to_owned())
   };

   let mut context = UiContext::default();
   if let Place::MessageNear { anchor, offset } = place
      && let Some(id) = near(anchor, *offset)
   {
      (context.channel_id, context.message) = message(&id);
      context.message_id = Some(id);
   }
   if let Place::Message(id) = place {
      (context.channel_id, context.message) = message(id);
      context.message_id = Some(id.clone());
   }
   if let Place::User(id) = place {
      context.user_id.clone_from(id);
   }
   let meta = |key: &str| {
      let database = database.as_ref()?;
      store::meta(database, key)
         .inspect_err(|err| log::warn!("patches: meta {key}: {err}"))
         .ok()
         .flatten()
   };
   context.current_user_id = meta("me")
      .and_then(|me| serde_json::from_str::<Me>(&me).ok())
      .map(|me| me.id.into());
   if context.channel_id.is_none() {
      context.channel_id = meta("selected")
         .and_then(|selected| serde_json::from_str::<Selected>(&selected).ok())
         .map(|selected| selected.channel_id.into());
   }
   if context.channel_id.is_none() {
      let newest = patches().newest_message();
      context.channel_id = newest.and_then(|id| message(&id).0);
   }
   if context.channel_id.is_some() {
      patches().channel.clone_from(&context.channel_id);
   }
   context
}

impl Patches {
   /// The newest message on screen.
   fn newest_message(&self) -> Option<String> {
      self
         .anchors
         .get(&Target::Content)?
         .iter()
         .filter_map(|id| message_id(self.mirror.accessibility_id(*id)?))
         .max_by_key(|id| (id.len(), *id))
         .map(str::to_owned)
   }
}
