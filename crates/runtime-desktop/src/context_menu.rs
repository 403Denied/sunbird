//! Native GPUI context menus (`phoenix.ui.addMessageAction` and
//! `add-menu-action`) for Desktop Phoenix.
//!
//! Hooks Discord's `MessageContextMenu` item builder (called by both the
//! right-click context menu and the `...` message action popover), reads
//! `message_id` and `channel_id` from the input before Discord consumes it,
//! and appends a native `MenuItem::Separator` plus each visible plugin
//! `MenuItem::Action` with a native `Rc<dyn Fn>` click callback.
//!
//! The menus on a person, a channel and a server reuse those item
//! constructors: only their builders differ, and each takes its target's id
//! by value, so there is no input struct to read. Since 101056 the server
//! menu is built from items of another type, whose rows get their click
//! handlers by string id ([`ItemMenu`]).

use std::{
   collections::{
      HashMap,
      VecDeque,
   },
   ffi::c_void,
   ptr,
   sync::{
      LazyLock,
      Mutex,
      OnceLock,
      PoisonError,
      RwLock,
      atomic::{
         AtomicU64,
         AtomicUsize,
         Ordering,
      },
      mpsc,
   },
};

use phoenix_hook::image::Image;
use phoenix_runtime::{
   ChoiceSpec,
   IconSpec,
   MenuSide,
   MenuTarget,
   WasmAction,
   WasmTab,
};
use phoenix_sigs::{
   layout,
   locate::menu::{
      ITEM_DANGER,
      ItemMenu,
      ItemStyle,
      MenuLayout,
      SubmenuLayout,
      icon_names,
   },
};

use crate::{
   double_click,
   gpui::{
      self,
      RcFnVtbl,
      Scratch,
      SharedString,
      VecPusher,
   },
   os::{
      DesktopOs as _,
      Os,
   },
};

/// `Vec<MenuItem>` in Discord's Rust ABI (`[cap, ptr, len]`).
#[repr(C)]
pub struct RawMenuVec {
   cap: usize,
   ptr: *mut c_void,
   len: usize,
}

impl RawMenuVec {
   const EMPTY: Self = Self {
      cap: 0,
      ptr: ptr::without_provenance_mut(align_of::<u64>()),
      len: 0,
   };
}

type RawMenuItem = Scratch<{ layout::SCRATCH_CAP }>;

type BuildMenuFn = unsafe extern "C" fn(
   sret: *mut RawMenuVec,
   input: *const c_void,
   a2: usize,
   a3: usize,
   s0: u64,
   s1: u64,
   s2: u64,
   s3: u64,
) -> *mut RawMenuVec;

/// The menu builders that take one id: `fn(sret, id, ..) -> Vec<MenuItem>`'s
/// own conversion. Eight arguments covers every one of them (the person menu
/// reads seven), and a detour that forwards fewer than its target reads hands
/// Discord stack garbage. On arm64 the sret thunks forward `x0` to `x6`, and
/// the person menu reads `x0` to `x5` on 100825.
type BuildTargetFn = unsafe extern "C" fn(
   sret: *mut c_void,
   id: u64,
   a2: usize,
   a3: usize,
   s0: u64,
   s1: u64,
   s2: u64,
   s3: u64,
) -> *mut c_void;

/// The step those builders end on, which reads the items they built.
type MenuRowsFn = unsafe extern "C" fn(
   sret: *mut c_void,
   items: *mut RawMenuVec,
   a2: usize,
   a3: usize,
   s0: u64,
   s1: u64,
   s2: u64,
   s3: u64,
) -> *mut c_void;

/// [`ItemMenu`]'s string type, `smol_str`'s 24 bytes.
type Text = [u64; 3];
type ItemNewFn =
   unsafe extern "C" fn(*mut RawMenuItem, *const u8, usize, *const Text) -> *mut RawMenuItem;
type TextFn = unsafe extern "C" fn(*mut Text, *const u8, usize) -> *mut Text;
/// `fn(out, handler, id) -> out`, with room for every argument it reads.
type ItemSelectFn = unsafe extern "C" fn(
   out: *mut [usize; 3],
   handler: *const c_void,
   id: *const u8,
   a3: usize,
   s0: u64,
   s1: u64,
   s2: u64,
   s3: u64,
) -> *mut [usize; 3];

/// `fn(out, handler, id) -> Vec<Item>`, with room for every argument it reads.
type ItemSubmenuFn = unsafe extern "C" fn(
   out: *mut RawMenuVec,
   handler: *const c_void,
   id: *const u8,
   a3: usize,
   s0: u64,
   s1: u64,
   s2: u64,
   s3: u64,
) -> *mut RawMenuVec;

type PropsNewFn = unsafe extern "C" fn(*mut u8, *const SharedString, u8, u8) -> *mut u8;
type WithIdFn =
   unsafe extern "C" fn(*mut RawMenuItem, *mut RawMenuItem, *const u8, usize) -> *mut RawMenuItem;
type WithIconFn = unsafe extern "C" fn(*mut RawMenuItem, *mut RawMenuItem, u16) -> *mut RawMenuItem;
type WithColorFn = unsafe extern "C" fn(*mut RawMenuItem, *mut RawMenuItem, u8) -> *mut RawMenuItem;

struct MenuSymbols {
   /// x86's [`BuildMenuFn`]; arm64 keeps its own in `arm64::ORIG`.
   orig_build:        Option<BuildMenuFn>,
   msg_ptr_offset:    usize,
   msg_id_offset:     usize,
   channel_id_offset: usize,
   props_new:         PropsNewFn,
   with_id:           WithIdFn,
   with_icon:         WithIconFn,
   /// `None` on a build where it does not decode, where danger items keep the
   /// default color.
   with_color:        Option<WithColorFn>,
   vec_push:          VecPusher,
   /// `MenuItem::Separator`'s tag, `None` when arm64's push doesn't decode.
   separator_tag:     Option<u64>,
   layout:            MenuLayout,
   /// Where `with_id` keeps a short id inline, its length byte first.
   id_offset:         Option<usize>,
   /// Where `props_new` keeps the label in the props.
   label_offset:      Option<usize>,
   /// Without it, plugin submenus show their items inline.
   submenu:           Option<SubmenuLayout>,
}

// SAFETY: function pointers and plain struct offsets into `Discord.exe`.
unsafe impl Send for MenuSymbols {}
unsafe impl Sync for MenuSymbols {}

static MENU_SYMS: OnceLock<MenuSymbols> = OnceLock::new();

/// The channel `message` is in, once the message menu was located.
///
/// # Safety
/// `message` points to a live `Message`.
#[cfg(all(x86_desktop, any(windows, target_os = "linux")))]
pub unsafe fn channel_of(message: *const u8) -> Option<u64> {
   let at = MENU_SYMS.get()?.channel_id_offset;
   // SAFETY: the located field of the caller's live message.
   let channel = unsafe { message.add(at).cast::<u64>().read_unaligned() };
   (channel != 0).then_some(channel)
}

/// Each detour's own original, stored right after the hook that made it: a
/// detour without one has nowhere to send the call.
static ROWS_ORIG: [OnceLock<MenuRowsFn>; 4] = [const { OnceLock::new() }; 4];
static TARGET_ORIG: [OnceLock<Builder>; 5] = [const { OnceLock::new() }; 5];
/// The item type each rows step walks, when it isn't the message menu's.
static ROWS_ITEMS: [OnceLock<ItemRows>; 4] = [const { OnceLock::new() }; 4];
/// Each click handler's address, its original and the tag its rows carry.
/// The server and folder menus ask handlers of their own.
static SELECT_ORIG: [OnceLock<(usize, ItemSelectFn, u64)>; 2] = [const { OnceLock::new() }; 2];
static ITEM_SUBMENU_ORIG: OnceLock<(ItemSubmenuFn, usize)> = OnceLock::new();
#[cfg(x86_desktop)]
type DropdownItemsFn = unsafe extern "C" fn(
   *mut RawMenuVec,
   *const c_void,
   u64,
   *const c_void,
   usize,
) -> *mut RawMenuVec;
#[cfg(x86_desktop)]
type DropdownClickFn = unsafe extern "C" fn(*const c_void, *const u8, *mut c_void);
#[cfg(x86_desktop)]
static DROPDOWN_ITEMS_ORIG: OnceLock<DropdownItemsFn> = OnceLock::new();
#[cfg(x86_desktop)]
static DROPDOWN_CLICK_ORIG: OnceLock<DropdownClickFn> = OnceLock::new();
#[cfg(x86_desktop)]
static DROPDOWN_ROWS: OnceLock<ItemRows> = OnceLock::new();
/// The search result menu's original builder and `Message::id`'s offset.
static SEARCH_MENU: OnceLock<(BuildMenuFn, usize)> = OnceLock::new();
/// The id prefix of the rows [`menu_item`] makes, short enough that
/// `smol_str` keeps the whole id inline.
const ITEM_ID: &str = "sb-";

struct Builder {
   build:  BuildTargetFn,
   id_arg: usize,
   rows:   BuilderRows,
}

/// Most menus pass their vector to a rows step. The folder builder returns it.
enum BuilderRows {
   Step(usize),
   Returned(ItemRows),
}

struct ItemRows {
   menu:         ItemMenu,
   label_offset: Option<usize>,
   /// Whether every row of Discord's here has an icon. Else none has, and the
   /// plugin rows among them draw none either.
   icons:        bool,
}

thread_local! {
   /// `(rows_slot, target)` of the menu currently being built. Only the
   /// matching rows step consumes it so another menu's step cannot steal it.
   static BUILDING: std::cell::Cell<Option<(usize, Target)>> = const { std::cell::Cell::new(None) };
}

/// Whether this build hooked the menu for `target`.
pub fn supports(target: MenuTarget) -> bool {
   match target {
      MenuTarget::Message => MENU_SYMS.get().is_some(),
      MenuTarget::User => TARGET_ORIG[0].get().is_some(),
      MenuTarget::Channel => TARGET_ORIG[1].get().is_some() || TARGET_ORIG[3].get().is_some(),
      MenuTarget::Guild => TARGET_ORIG[2].get().is_some(),
      MenuTarget::Folder => TARGET_ORIG[4].get().is_some(),
      MenuTarget::Status => STATUS_ORIG.get().is_some(),
      #[cfg(x86_desktop)]
      MenuTarget::MessageToolbar => crate::message_toolbar::ready(),
      #[cfg(not(x86_desktop))]
      MenuTarget::MessageToolbar => false,
   }
}

/// Whether at least one of the non-message context menus was hooked.
pub fn supports_target_menus() -> bool {
   TARGET_ORIG.iter().any(|slot| slot.get().is_some())
}

/// What a menu is on, which is what its rows act on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
   Message { id: u64, channel: u64 },
   User(u64),
   Channel(u64),
   Guild(u64),
   Folder(u64),
   /// The menu where you set your status, on your own id.
   Status(u64),
}

impl Target {
   const fn kind(self) -> MenuTarget {
      match self {
         Self::Message { .. } => MenuTarget::Message,
         Self::User(_) => MenuTarget::User,
         Self::Channel(_) => MenuTarget::Channel,
         Self::Guild(_) => MenuTarget::Guild,
         Self::Folder(_) => MenuTarget::Folder,
         Self::Status(_) => MenuTarget::Status,
      }
   }

   const fn id(self) -> u64 {
      match self {
         Self::Message { id, .. }
         | Self::User(id)
         | Self::Channel(id)
         | Self::Guild(id)
         | Self::Folder(id)
         | Self::Status(id) => id,
      }
   }
}

/// One slot per [`MenuTarget`].
const KINDS: usize = 7;

const fn slot(kind: MenuTarget) -> usize {
   match kind {
      MenuTarget::Message => 0,
      MenuTarget::User => 1,
      MenuTarget::Channel => 2,
      MenuTarget::Guild => 3,
      MenuTarget::MessageToolbar => 4,
      MenuTarget::Folder => 5,
      MenuTarget::Status => 6,
   }
}

/// Snapshot of one registered `phoenix.ui.addMessageAction` item, read on the
/// GPUI thread when a message context menu opens.
#[derive(Clone, Debug)]
pub struct ActionMeta {
   pub id:          u64,
   pub label:       String,
   pub icon:        Option<String>,
   pub danger:      bool,
   pub priority:    i32,
   pub has_visible: bool,
   /// The action whose submenu this one sits in.
   pub parent:      Option<u64>,
   pub place:       Option<RowPlace>,
   pub owner:       Owner,
   /// Which menu it belongs in.
   pub kind:        MenuTarget,
}

/// Which engine runs an action.
#[derive(Clone, Copy, Debug)]
pub enum Owner {
   Js,
   /// Wasm action `action`, or its submenu row `child`.
   Wasm { action: u64, child: Option<u32> },
   /// Wasm profile tab `tab`, opened for the message's author.
   Tab(u64),
}

static ACTIVE_COUNT: [AtomicUsize; KINDS] = [const { AtomicUsize::new(0) }; KINDS];

/// How many rows a menu of this kind would draw.
pub fn active(kind: MenuTarget) -> usize {
   ACTIVE_COUNT[slot(kind)].load(Ordering::Acquire)
}
static ACTIONS: LazyLock<RwLock<Vec<ActionMeta>>> = LazyLock::new(|| RwLock::new(Vec::new()));
static JS_ACTIONS: RwLock<Vec<ActionMeta>> = RwLock::new(Vec::new());
static WASM_ACTIONS: RwLock<Vec<ActionMeta>> = RwLock::new(Vec::new());

/// Maps an opaque click token stored inside `RcInner::action_id` to the
/// `(action_id, message_id, channel_id)` to invoke when the user clicks it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PendingClick {
   action: u64,
   target: Target,
}

const MAX_PENDING_CLICKS: usize = 512;

struct ClickTable<T = PendingClick> {
   order: VecDeque<u64>,
   map:   HashMap<u64, T>,
}

impl<T: PartialEq> ClickTable<T> {
   /// Keeps `value` under a token, forgetting the oldest past
   /// [`MAX_PENDING_CLICKS`]. A value already kept keeps its token: a menu
   /// Discord rebuilds every frame, like the status dropdown, would otherwise
   /// push its rows' tokens out before they are clicked.
   fn insert(&mut self, value: T) -> u64 {
      if let Some(at) = self
         .order
         .iter()
         .rposition(|token| self.map.get(token) == Some(&value))
      {
         let token = self.order[at];
         self.order.remove(at);
         self.order.push_back(token);
         return token;
      }
      let token = NEXT_CLICK_TOKEN.fetch_add(1, Ordering::Relaxed);
      while self.order.len() >= MAX_PENDING_CLICKS {
         if let Some(old) = self.order.pop_front() {
            self.map.remove(&old);
         }
      }
      self.order.push_back(token);
      self.map.insert(token, value);
      token
   }
}

static NEXT_CLICK_TOKEN: AtomicU64 = AtomicU64::new(1);
static CLICKS: LazyLock<Mutex<ClickTable>> = LazyLock::new(|| {
   Mutex::new(ClickTable {
      order: VecDeque::new(),
      map:   HashMap::new(),
   })
});
static WORKER_TX: OnceLock<mpsc::Sender<PendingClick>> = OnceLock::new();

/// A plugin submenu's children, found again when its builder runs.
#[derive(Clone, Copy, PartialEq, Eq)]
struct PendingSubmenu {
   parent: u64,
   target: Target,
}

static SUBMENUS: LazyLock<Mutex<ClickTable<PendingSubmenu>>> = LazyLock::new(|| {
   Mutex::new(ClickTable {
      order: VecDeque::new(),
      map:   HashMap::new(),
   })
});

/// Plugin submenus' builder vtable, entering [`build_submenu`] through an
/// `sret_callee` thunk on arm64.
static SUBMENU_VTBL: OnceLock<RcFnVtbl> = OnceLock::new();

static MENU_ACTION_VTBL: RcFnVtbl = RcFnVtbl {
   drop_in_place: ptr::null(),
   size:          size_of::<u64>(),
   align:         align_of::<u64>(),
   call_once:     menu_action_callback as *const c_void,
   call_mut:      menu_action_callback as *const c_void,
   call:          menu_action_callback as *const c_void,
   extra:         ptr::null(),
};

/// Updates the menu-thread snapshot of registered `addMessageAction` entries.
pub fn sync_actions(items: Vec<ActionMeta>) {
   if let Ok(mut guard) = JS_ACTIONS.write() {
      *guard = items;
   }
   merge();
}

/// Adds wasm action `action`'s row and submenu rows.
pub fn wasm_added(action: &WasmAction) {
   // Clear of JS actions' ids, which count up from 1.
   static NEXT: AtomicU64 = AtomicU64::new(1 << 48);
   let meta = |choice: &ChoiceSpec, parent: Option<u64>, child| {
      ActionMeta {
         id: NEXT.fetch_add(1, Ordering::Relaxed),
         label: choice.label.clone(),
         icon: match &choice.icon {
            Some(IconSpec::Mana(name)) => Some(name.clone()),
            Some(IconSpec::Svg(_) | IconSpec::Url(_)) | None => None,
         },
         danger: choice.danger,
         priority: action.priority,
         has_visible: action.conditional && parent.is_none(),
         parent,
         place: None,
         owner: Owner::Wasm {
            action: action.id,
            child,
         },
         kind: action.target,
      }
   };
   let row = meta(&action.row, None, None);
   let parent = row.id;
   let rows = std::iter::once(row).chain(
      action
         .children
         .iter()
         .zip(0..)
         .map(|(child, index)| meta(child, Some(parent), Some(index))),
   );
   if let Ok(mut guard) = WASM_ACTIONS.write() {
      guard.extend(rows);
   }
   merge();
}

/// Moves wasm action `action`'s row to `place`.
pub fn wasm_placed(action: u64, place: RowPlace) {
   if let Ok(mut guard) = WASM_ACTIONS.write() {
      for meta in guard.iter_mut() {
         if matches!(meta.owner, Owner::Wasm { action: id, child: None } if id == action) {
            meta.place = Some(place);
         }
      }
   }
   merge();
}

/// Wasm profile tab `tab` as a row that opens it for the message's author.
pub fn tab_added(tab: &WasmTab) {
   static NEXT: AtomicU64 = AtomicU64::new(1 << 56);
   let row = ActionMeta {
      id:          NEXT.fetch_add(1, Ordering::Relaxed),
      label:       tab.title.clone(),
      icon:        None,
      danger:      false,
      priority:    tab.priority,
      has_visible: false,
      parent:      None,
      place:       None,
      owner:       Owner::Tab(tab.id),
      kind:        MenuTarget::Message,
   };
   if let Ok(mut guard) = WASM_ACTIONS.write() {
      guard.push(row);
   }
   merge();
}

pub fn tab_removed(tab: u64) {
   if let Ok(mut guard) = WASM_ACTIONS.write() {
      guard.retain(|meta| !matches!(meta.owner, Owner::Tab(id) if id == tab));
   }
   merge();
}

/// The author of the message in `json`, as Phoenix serialized it.
fn author_of(json: &str) -> Option<u64> {
   #[derive(serde::Deserialize)]
   struct Author {
      id: String,
   }

   #[derive(serde::Deserialize)]
   struct Message {
      author: Option<Author>,
   }

   serde_json::from_str::<Message>(json).ok()?.author?.id.parse().ok()
}

pub fn wasm_removed(action: u64) {
   if let Ok(mut guard) = WASM_ACTIONS.write() {
      guard.retain(|meta| !matches!(meta.owner, Owner::Wasm { action: id, .. } if id == action));
   }
   merge();
}

/// Rebuilds the menu's snapshot from both engines' actions.
fn merge() {
   let mut items = [&JS_ACTIONS, &WASM_ACTIONS]
      .iter()
      .filter_map(|list| list.read().ok().map(|list| list.clone()))
      .flatten()
      .collect::<Vec<_>>();
   items.sort_by_key(|item| (item.priority, item.id));
   let mut counts = [0_usize; KINDS];
   for item in &items {
      counts[slot(item.kind)] += 1;
   }
   let len = items.len();
   if let Ok(mut guard) = ACTIONS.write() {
      *guard = items;
   }
   for (count, held) in counts.into_iter().zip(&ACTIVE_COUNT) {
      held.store(count, Ordering::Release);
   }
   // A row that just came or went is answered for again rather than from the
   // list it was registered with.
   ASKED
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .clear();
   LABELS
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .clear();
   if len > 0 {
      ensure_worker();
   }
}

fn ensure_worker() -> &'static mpsc::Sender<PendingClick> {
   WORKER_TX.get_or_init(|| {
      let (tx, rx) = mpsc::channel::<PendingClick>();
      let _ = std::thread::Builder::new()
         .name("sunbird-msg-act".to_owned())
         .spawn(move || {
            while let Ok(click) = rx.recv() {
               let owner = ACTIONS.read().ok().and_then(|actions| {
                  Some(actions.iter().find(|meta| meta.id == click.action)?.owner)
               });
               let message = match click.target {
                  Target::Message { id, channel } => Some((id, channel)),
                  Target::User(_)
                  | Target::Channel(_)
                  | Target::Guild(_)
                  | Target::Folder(_)
                  | Target::Status(_) => None,
               };
               match (owner, message) {
                  (Some(Owner::Wasm { action, child }), Some((id, channel))) => {
                     phoenix_runtime::wasm_action_press(
                        action,
                        child,
                        &message_json(id, channel),
                     );
                  },
                  (Some(Owner::Wasm { action, child }), None) => {
                     phoenix_runtime::wasm_menu_press(
                        action,
                        child,
                        click.target.kind(),
                        click.target.id(),
                     );
                  },
                  (Some(Owner::Tab(tab)), Some((id, channel))) => {
                     match author_of(&message_json(id, channel)) {
                        Some(user) => phoenix_runtime::wasm_tab_opened(tab, user),
                        None => phoenix_ui_desktop::toast("This message has no author to show"),
                     }
                  },
                  (Some(Owner::Js), Some((id, channel))) => {
                     if let Some(engine) = phoenix_runtime::engine() {
                        crate::js::ui::invoke_message_action(&engine, click.action, id, channel);
                     }
                  },
                  (Some(Owner::Js), None) => {
                     if let Some(engine) = phoenix_runtime::engine() {
                        crate::js::ui::invoke_menu_action(
                           &engine,
                           click.action,
                           click.target.kind(),
                           click.target.id(),
                        );
                     }
                  },
                  // A profile tab's row is registered for the message menu
                  // alone, so its press arrives with a message or not at all.
                  (Some(Owner::Tab(_)), None) | (None, _) => {},
               }
               // A press can change the state a row's label and visibility read
               // from, so drop cached answers for this target immediately.
               let on = click.target.id();
               LABELS
                  .lock()
                  .unwrap_or_else(PoisonError::into_inner)
                  .invalidate_target(on);
               ASKED
                  .lock()
                  .unwrap_or_else(PoisonError::into_inner)
                  .invalidate_target(on);
            }
         });
      tx
   })
}

fn register_click(click: PendingClick) -> u64 {
   CLICKS
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .insert(click)
}

/// The live menu owns its row ids. Only a selection needs a pending click,
/// so a large submenu cannot evict the id of its own parent.
#[derive(Default)]
struct ItemIds {
   target: Option<Target>,
   tokens: HashMap<u64, u64>,
}

impl ItemIds {
   fn begin(&mut self, target: Target, actions: &[ActionMeta]) {
      if self.target != Some(target) {
         self.target = Some(target);
         self.tokens.clear();
      } else if self.tokens.len() > actions.len() {
         self
            .tokens
            .retain(|id, _| actions.iter().any(|a| a.id == *id));
      }
   }

   fn token(&mut self, action: u64) -> u64 {
      *self
         .tokens
         .entry(action)
         .or_insert_with(|| NEXT_CLICK_TOKEN.fetch_add(1, Ordering::Relaxed))
   }

   fn click(&self, token: u64) -> Option<PendingClick> {
      let target = self.target?;
      let (&action, _) = self.tokens.iter().find(|&(_, &id)| id == token)?;
      Some(PendingClick { action, target })
   }
}

static ITEM_IDS: LazyLock<Mutex<ItemIds>> = LazyLock::new(Mutex::default);

unsafe extern "C" fn menu_action_callback(
   data: *const u64,
   _event: *const c_void,
   _window: *mut c_void,
   _app: *mut c_void,
) {
   if data.is_null() {
      return;
   }
   // SAFETY: `data` points to `RcInner::action_id` allocated by `alloc_rc_u64`.
   press(unsafe { ptr::read_unaligned(data) });
}

/// Runs the plugin action `token` stands for.
pub fn press(token: u64) {
   let click = CLICKS
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .map
      .get(&token)
      .copied();
   match click {
      Some(click) => {
         let _ = ensure_worker().send(click);
      },
      None => log::warn!("desktop context menu: a click on a row no longer kept"),
   }
}

/// A plugin's button in the toolbar over a message.
#[cfg(x86_desktop)]
pub struct ToolbarButton {
   pub action: u64,
   pub label:  String,
   pub icon:   u16,
   /// What [`press`] takes.
   pub token:  u64,
}

/// The buttons plugins show in the toolbar over `message`.
#[cfg(x86_desktop)]
pub fn toolbar_buttons(message: u64) -> Vec<ToolbarButton> {
   if active(MenuTarget::MessageToolbar) == 0 {
      return Vec::new();
   }
   // Cloned, since asking a plugin whether its button shows may change them.
   let actions = ACTIONS
      .read()
      .unwrap_or_else(PoisonError::into_inner)
      .clone();
   let target = Target::Message {
      id:      message,
      channel: crate::rows::channel(message).unwrap_or_default(),
   };
   actions
      .iter()
      .filter(|action| action.kind == MenuTarget::MessageToolbar && action.parent.is_none())
      .filter(|action| is_action_visible(action, target))
      .filter_map(|action| {
         Some(ToolbarButton {
            action: action.id,
            label:  action.label.clone(),
            icon:   map_icon(action.icon.as_deref()).or_else(|| map_icon(None))?,
            token:  register_click(PendingClick {
               action: action.id,
               target,
            }),
         })
      })
      .collect()
}

/// Message `message_id` as the menu or Phoenix's cache has it, or only its
/// ids when neither does.
fn message_json(message_id: u64, channel_id: u64) -> String {
   menu_message(message_id)
      .or_else(|| crate::rows::json(message_id).map(|json| json.to_string()))
      .unwrap_or_else(|| {
         #[derive(serde::Serialize)]
         struct Ids {
            id:         String,
            channel_id: String,
         }
         serde_json::to_string(&Ids {
            id:         message_id.to_string(),
            channel_id: channel_id.to_string(),
         })
         .unwrap_or_default()
      })
}

/// Mana's icon names in id order, from [`icon_names`].
static ICON_NAMES: OnceLock<Vec<String>> = OnceLock::new();

/// `icon`'s name in the running build's Mana set, as [`map_icon`] reads it.
pub fn mana_name(icon: &str) -> Option<&'static str> {
   let id = map_icon(Some(icon))?;
   ICON_NAMES.get()?.get(usize::from(id)).map(String::as_str)
}

/// A plugin's icon as a Mana icon id: `res://ic_mana_angle_brackets` is
/// `AngleBrackets`. Without an icon, the puzzle piece mobile shows too.
pub fn map_icon(icon: Option<&str>) -> Option<u16> {
   let Some(names) = ICON_NAMES.get() else {
      return legacy_icon(icon?);
   };
   let id = |name: &str| {
      names
         .binary_search_by(|probe| probe.as_str().cmp(name))
         .ok()
         .and_then(|at| u16::try_from(at).ok())
   };
   let Some(icon) = icon else {
      return id("PuzzlePiecePlus");
   };
   let snake = icon.rsplit('/').next().unwrap_or(icon);
   let snake = snake.strip_prefix("ic_mana_").unwrap_or(snake);
   let camel: String = snake
      .split('_')
      .map(|word| {
         let mut chars = word.chars();
         chars.next().map_or_else(String::new, |first| {
            first.to_ascii_uppercase().to_string() + chars.as_str()
         })
      })
      .collect();
   id(&camel)
      .or_else(|| id(alias(snake)?))
      .or_else(|| id("PuzzlePiecePlus"))
}

/// The icon Mana names differently from mobile's drawable.
fn alias(icon: &str) -> Option<&'static str> {
   if icon.contains("delete") || icon.contains("trash") {
      Some("Trash")
   } else if icon.contains("copy_id") {
      Some("Id")
   } else if icon.contains("link") {
      Some("Link")
   } else if icon.contains("copy") || icon.contains("code") {
      Some("Copy")
   } else {
      None
   }
}

/// Mana icon ids seen on 2026-11 Windows builds, for a build whose icon table
/// isn't found.
fn legacy_icon(icon: &str) -> Option<u16> {
   if icon.contains("delete") || icon.contains("trash") {
      Some(0x280)
   } else if icon.contains("copy_id") || icon.contains("id") {
      Some(0x15B)
   } else if icon.contains("link") {
      Some(0x177)
   } else if icon.contains("copy") || icon.contains("angle_brackets") || icon.contains("code") {
      Some(0x099)
   } else {
      None
   }
}

/// Locates and hooks `MessageContextMenu` from `DllMain`.
pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   match crate::located::get("menu::icon_names", || icon_names(image)) {
      Ok(names) => {
         let _ = ICON_NAMES.set(names);
      },
      Err(err) => log::warn!("desktop context menu: {err}, menu icons from the built-in list"),
   }
   if !crate::X86_CODE {
      #[cfg(arm64_desktop)]
      arm64::install(image, ix);
      return;
   }
   let menu = match crate::located::MESSAGE_CONTEXT_MENU.get(ix) {
      Ok(menu) => menu,
      Err(err) => {
         log::warn!("desktop context menu: {err}, skipping");
         return;
      },
   };

   // SAFETY: runs from `prepare` before Discord threads execute;
   // `build_context_menu_detour` matches `MessageContextMenu`'s 8-arg sret ABI.
   let Some(orig_build) = (unsafe {
      crate::hook::<BuildMenuFn>(
         image,
         menu.build_fn,
         build_context_menu_detour as *const () as usize,
         "desktop context menu: hook failed",
      )
   }) else {
      return;
   };

   // SAFETY: every address was validated by `menu::message_context_menu`.
   let syms = unsafe {
      MenuSymbols {
         orig_build:        Some(orig_build),
         msg_ptr_offset:    menu.message,
         msg_id_offset:     menu.message_id_offset,
         channel_id_offset: menu.message_channel_offset,
         props_new:         std::mem::transmute::<usize, PropsNewFn>(menu.props_new),
         with_id:           std::mem::transmute::<usize, WithIdFn>(menu.with_id),
         with_icon:         std::mem::transmute::<usize, WithIconFn>(menu.with_icon),
         with_color:        menu
            .with_color
            .map(|func| std::mem::transmute::<usize, WithColorFn>(func)),
         vec_push:          VecPusher::new(menu.vec_push),
         separator_tag:     Some(layout::MENU_ITEM_SEPARATOR_TAG),
         layout:            menu.layout,
         id_offset:         None,
         label_offset:      None,
         submenu:           submenu(ix),
      }
   };
   let syms = MenuSymbols {
      id_offset: inline_id_offset(&syms),
      label_offset: label_offset(&syms),
      ..syms
   };
   let _ = MENU_SYMS.set(syms);
   log::info!(
      "desktop context menu: hooked MessageContextMenu @ {:#x} (msg +{:#x}, id +{:#x}, ch +{:#x}) \
       {:x?}",
      menu.build_fn,
      menu.message,
      menu.message_id_offset,
      menu.message_channel_offset,
      menu.layout,
   );
   install_target_menus(image, ix);
   install_status_menu(image, ix);
   #[cfg(x86_desktop)]
   install_dropdown(image, ix);
   install_search_menu(image, ix);
}

/// Hooks the menu message search results open, which gets the message menu's
/// plugin rows. Its rows are the message menu's `MenuItem`s, so the message
/// menu's constructors make them.
fn install_search_menu(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let menu = match crate::located::SEARCH_RESULT_MENU.get(ix) {
      Ok(menu) => menu,
      Err(err) => {
         log::warn!("desktop context menu: {err}, no rows on search results");
         return;
      },
   };
   // SAFETY: runs from `prepare` before Discord threads execute; the builder
   // returns `Vec<MenuItem>` through its return slot and takes at most eight
   // arguments, which `menu::search_result_menu` checked, and the detour
   // forwards all eight.
   if let Some(orig) = unsafe {
      crate::hook::<BuildMenuFn>(
         image,
         menu.build,
         search_menu_detour as *const () as usize,
         "desktop context menu: search result menu hook failed",
      )
   } {
      let _ = SEARCH_MENU.set((orig, menu.message_id_offset));
      log::info!(
         "desktop context menu: hooked the search result menu @ {:#x} (id +{:#x})",
         menu.build,
         menu.message_id_offset,
      );
   }
}

#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn search_menu_detour(
   sret: *mut RawMenuVec,
   message: *const c_void,
   a2: usize,
   a3: usize,
   s0: u64,
   s1: u64,
   s2: u64,
   s3: u64,
) -> *mut RawMenuVec {
   let Some(&(orig, id_at)) = SEARCH_MENU.get() else {
      return sret;
   };
   // Read before the builder runs, which may drop the message.
   let target = MENU_SYMS
      .get()
      .filter(|_| active(MenuTarget::Message) > 0 && !message.is_null())
      .and_then(|syms| {
         let message = message.cast::<u8>();
         // SAFETY: `message` is the live `Message` the result is for; both
         // offsets were decoded from builders that read them off it.
         let (id, channel) = unsafe {
            let id = message.add(id_at).cast::<u64>().read_unaligned();
            if id == 0 {
               return None;
            }
            remember_message(message, id);
            let channel = message
               .add(syms.channel_id_offset)
               .cast::<u64>()
               .read_unaligned();
            (id, channel)
         };
         Some((syms, Target::Message { id, channel }))
      });
   // SAFETY: forwards all arguments verbatim to the original menu builder.
   let out = unsafe { orig(sret, message, a2, a3, s0, s1, s2, s3) };
   if let Some((syms, target)) = target
      && !sret.is_null()
   {
      let _ = std::panic::catch_unwind(|| add_rows(syms, sret, target));
   }
   out
}

#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn build_context_menu_detour(
   sret: *mut RawMenuVec,
   input: *const c_void,
   a2: usize,
   a3: usize,
   s0: u64,
   s1: u64,
   s2: u64,
   s3: u64,
) -> *mut RawMenuVec {
   let Some(syms) = MENU_SYMS.get() else {
      return sret;
   };

   // Read `message_id` and `channel_id` BEFORE calling `orig_build`, because
   // `MessageContextMenu` takes `input` by value and drops it before returning.
   let wanted = active(MenuTarget::Message) > 0 || double_click::pending();
   let (message_id, channel_id) = if wanted && !input.is_null() {
      // SAFETY: `input` is a live `MessageContextMenuInput`; offsets were
      // decoded from `MessageContextMenu` and its permission check callee.
      unsafe {
         let bytes = input.cast::<u8>();
         let mid = bytes.add(syms.msg_id_offset).cast::<u64>().read_unaligned();
         let msg_ptr = bytes
            .add(syms.msg_ptr_offset)
            .cast::<*const u8>()
            .read_unaligned();
         let cid = if msg_ptr.is_null() {
            0
         } else {
            remember_message(msg_ptr, mid);
            msg_ptr
               .add(syms.channel_id_offset)
               .cast::<u64>()
               .read_unaligned()
         };
         (mid, cid)
      }
   } else {
      (0, 0)
   };

   let Some(orig_build) = syms.orig_build else {
      return sret;
   };
   // SAFETY: forwards all arguments verbatim to the original menu builder.
   let out = unsafe { orig_build(sret, input, a2, a3, s0, s1, s2, s3) };

   if !sret.is_null()
      && let Some(press) = double_click::take_press(message_id)
      && std::panic::catch_unwind(|| press_item(syms, sret, &press.item, press.window, press.app))
         .unwrap_or(false)
   {
      double_click::pressed(message_id);
      return out;
   }
   if !sret.is_null() && double_click::hidden(message_id) {
      // SAFETY: `sret` is the builder's `Vec<MenuItem>`; see `press_item`.
      unsafe { (*sret).len = 0 };
      return out;
   }

   if message_id == 0 || sret.is_null() || active(MenuTarget::Message) == 0 {
      return out;
   }

   let _ = std::panic::catch_unwind(|| {
      add_rows(syms, sret, Target::Message {
         id:      message_id,
         channel: channel_id,
      });
   });
   out
}

/// Hooks the menus on a person, a channel, a server and a folder, which need
/// the message menu's item constructors, so this runs after them.
fn install_target_menus(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let menus = match crate::located::TARGET_MENUS.get(ix) {
      Ok(menus) => menus,
      Err(err) => {
         log::warn!("desktop context menu: {err}, no rows on people or channels");
         return;
      },
   };
   let folder = menus.folder.as_ref();
   let menus = [
      ("person", &menus.user),
      ("channel", &menus.channel),
      ("server", &menus.guild),
      ("group dm", &menus.group_dm),
   ]
   .map(|(what, menu)| {
      menu
         .as_ref()
         .inspect_err(|err| log::warn!("desktop context menu: no rows on the {what} menu: {err}"))
         .ok()
         .map(|menu| (what, *menu))
   });
   // The rows steps come first: without one a builder's detour has nothing to
   // append to. Windows shares one or two steps across the three menus while
   // Linux can compile one per menu, and ShadowHook refuses a second hook on
   // one address, so each distinct step is hooked once.
   let mut unique = menus.iter().flatten().map(|(_, menu)| menu.rows).collect::<Vec<_>>();
   unique.sort_unstable();
   unique.dedup();
   let row_detours = [
      rows_detour::<0> as *const () as usize,
      rows_detour::<1> as *const () as usize,
      rows_detour::<2> as *const () as usize,
      rows_detour::<3> as *const () as usize,
   ];
   let mut hooked_rows = Vec::with_capacity(unique.len());
   let items_of = |step: usize| {
      menus
         .iter()
         .flatten()
         .find(|(_, menu)| menu.rows == step)
         .and_then(|(_, menu)| menu.items)
   };
   for (slot, &step) in unique.iter().enumerate() {
      if let Some(items) = items_of(step) {
         let Some(rows) = item_rows(image, Some(slot), &items) else {
            continue;
         };
         let _ = ROWS_ITEMS[slot].set(rows);
      }
      // SAFETY: runs from `prepare` before Discord threads execute; the detour
      // matches the step's sret ABI and forwards every argument.
      if let Some(rows) = unsafe {
         crate::hook_sret::<MenuRowsFn>(
            image,
            step,
            row_detours[slot],
            "desktop context menu: menu rows hook failed",
         )
      } {
         let _ = ROWS_ORIG[slot].set(rows);
         hooked_rows.push((step, slot));
      }
   }
   let builder_detours = [
      target_detour::<0> as *const () as usize,
      target_detour::<1> as *const () as usize,
      target_detour::<2> as *const () as usize,
      target_detour::<3> as *const () as usize,
      target_detour::<4> as *const () as usize,
   ];
   let hook = |kind: usize, what: &str, build: usize, id_arg, rows| {
      // SAFETY: installed before Discord threads run. The locator checked
      // that the builder fits the eight arguments the detour forwards.
      if let Some(orig) = unsafe {
         crate::hook_sret::<BuildTargetFn>(
            image,
            build,
            builder_detours[kind],
            &format!("desktop context menu: {what} menu hook failed"),
         )
      } {
         let _ = TARGET_ORIG[kind].set(Builder {
            build: orig,
            id_arg,
            rows,
         });
         log::info!("desktop context menu: hooked the {what} menu @ {build:#x}");
      }
   };
   for (kind, menu) in menus.into_iter().enumerate() {
      if let Some((what, menu)) = menu
         && let Some(&(_, slot)) = hooked_rows.iter().find(|&&(addr, _)| addr == menu.rows)
      {
         hook(kind, what, menu.build, menu.id_arg, BuilderRows::Step(slot));
      }
   }
   if let Ok(Some(menu)) =
      folder.inspect_err(|err| log::warn!("desktop context menu: no folder menu: {err}"))
      && let Some(rows) = item_rows(image, None, &menu.items)
   {
      hook(
         4,
         "folder",
         menu.build,
         menu.id_arg,
         BuilderRows::Returned(rows),
      );
   }
}

/// Hooks what [`ItemMenu`] rows need to be clicked and opened.
fn item_rows(image: &Image<'static>, slot: Option<usize>, items: &ItemMenu) -> Option<ItemRows> {
   let new = crate::sret_wrap(items.new).ok()?;
   let text = crate::sret_wrap(items.text).ok()?;
   if !hook_select(image, items) {
      return None;
   }
   let submenu = items
      .style
      .submenu
      .filter(|submenu| slot.is_some_and(|slot| hook_submenu(image, slot, submenu.build)));
   let menu = ItemMenu {
      new,
      text,
      style: ItemStyle {
         submenu,
         ..items.style
      },
      ..*items
   };
   Some(ItemRows {
      label_offset: item_label_offset(&menu),
      menu,
      icons: false,
   })
}

/// Hooks the menu under a server's name, which shows the server's rows too. It
/// needs the item type of the right-click menu, so this runs after that one.
#[cfg(x86_desktop)]
fn install_dropdown(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let Some(rows) = ROWS_ITEMS.iter().find_map(OnceLock::get) else {
      return;
   };
   let dropdown = match crate::located::SERVER_DROPDOWN.get(ix) {
      Ok(dropdown) => dropdown,
      Err(err) => {
         log::warn!("desktop context menu: {err}, no rows under the server's name");
         return;
      },
   };
   // SAFETY: runs from `prepare` before Discord threads execute; `sigs`
   // checked both functions take the arguments the detours forward.
   unsafe {
      let Some(click) = crate::hook::<DropdownClickFn>(
         image,
         dropdown.click,
         dropdown_click_detour as *const () as usize,
         "desktop context menu: server dropdown click hook failed",
      ) else {
         return;
      };
      let _ = DROPDOWN_CLICK_ORIG.set(click);
      let _ = DROPDOWN_ROWS.set(ItemRows {
         menu:         ItemMenu {
            // Its submenus come from a handler of their own, so the rows of
            // ours go flat.
            style: ItemStyle {
               submenu: None,
               ..rows.menu.style
            },
            ..rows.menu
         },
         label_offset: rows.label_offset,
         icons:        true,
      });
      if let Some(items) = crate::hook_sret::<DropdownItemsFn>(
         image,
         dropdown.items,
         dropdown_items_detour as *const () as usize,
         "desktop context menu: server dropdown hook failed",
      ) {
         let _ = DROPDOWN_ITEMS_ORIG.set(items);
      }
   }
}

#[cfg(x86_desktop)]
unsafe extern "C" fn dropdown_items_detour(
   out: *mut RawMenuVec,
   cx: *const c_void,
   guild: u64,
   kinds: *const c_void,
   len: usize,
) -> *mut RawMenuVec {
   let (Some(&items), Some(rows)) = (DROPDOWN_ITEMS_ORIG.get(), DROPDOWN_ROWS.get()) else {
      return out;
   };
   // SAFETY: forwards all arguments verbatim to Discord's function.
   let out = unsafe { items(out, cx, guild, kinds, len) };
   if active(MenuTarget::Guild) > 0 {
      let _ = std::panic::catch_unwind(|| add_rows(rows, out, Target::Guild(guild)));
   }
   out
}

#[cfg(x86_desktop)]
unsafe extern "C" fn dropdown_click_detour(handler: *const c_void, id: *const u8, cx: *mut c_void) {
   // SAFETY: Discord passes the clicked row's id.
   if let Some(click) = unsafe { item_click(id) } {
      let _ = ensure_worker().send(click);
   } else if let Some(&click) = DROPDOWN_CLICK_ORIG.get() {
      // SAFETY: forwards all arguments verbatim to Discord's handler.
      unsafe { click(handler, id, cx) };
   }
}

/// Hooks the handler `items`' rows get their clicks from, once per handler:
/// `ShadowHook` refuses a second hook on one address.
fn hook_select(image: &Image<'static>, items: &ItemMenu) -> bool {
   if SELECT_ORIG
      .iter()
      .any(|slot| slot.get().is_some_and(|held| held.0 == items.select))
   {
      return true;
   }
   let detours = [
      select_detour::<0> as *const () as usize,
      select_detour::<1> as *const () as usize,
   ];
   let Some(slot) = SELECT_ORIG.iter().position(|slot| slot.get().is_none()) else {
      return false;
   };
   // SAFETY: runs from `prepare` before Discord threads execute; the detour
   // forwards every argument the handler reads.
   let Some(select) = (unsafe {
      crate::hook_sret::<ItemSelectFn>(
         image,
         items.select,
         detours[slot],
         "desktop context menu: menu click hook failed",
      )
   }) else {
      return false;
   };
   SELECT_ORIG[slot]
      .set((items.select, select, items.action_tag))
      .is_ok()
}

/// Hooks the builder open [`ItemMenu`] submenus get their rows from, once.
fn hook_submenu(image: &Image<'static>, slot: usize, build: usize) -> bool {
   if let Some((_, installed)) = ITEM_SUBMENU_ORIG.get() {
      return *installed == slot;
   }
   // SAFETY: runs from `prepare` before Discord threads execute; the detour
   // forwards every argument the builder reads.
   let Some(submenu) = (unsafe {
      crate::hook_sret::<ItemSubmenuFn>(
         image,
         build,
         item_submenu_detour as *const () as usize,
         "desktop context menu: server menu submenu hook failed",
      )
   }) else {
      return false;
   };
   ITEM_SUBMENU_ORIG.set((submenu, slot)).is_ok()
}

unsafe extern "C" fn target_detour<const KIND: usize>(
   sret: *mut c_void,
   a1: u64,
   a2: usize,
   a3: usize,
   s0: u64,
   s1: u64,
   s2: u64,
   s3: u64,
) -> *mut c_void {
   let Some(builder) = TARGET_ORIG[KIND].get() else {
      return sret;
   };
   let id = match builder.id_arg {
      1 => a2 as u64,
      2 => a3 as u64,
      _ => a1,
   };
   let target = match KIND {
      0 => Target::User(id),
      1 | 3 => Target::Channel(id),
      4 => Target::Folder(id),
      _ => Target::Guild(id),
   };
   let wanted = active(target.kind()) > 0;
   let held = BUILDING.replace(match builder.rows {
      BuilderRows::Step(slot) if wanted => Some((slot, target)),
      _ => None,
   });
   // SAFETY: forwards all arguments verbatim to the original builder.
   let out = unsafe { (builder.build)(sret, a1, a2, a3, s0, s1, s2, s3) };
   BUILDING.set(held);
   if wanted
      && !sret.is_null()
      && let BuilderRows::Returned(rows) = &builder.rows
   {
      let _ = std::panic::catch_unwind(|| add_rows(rows, sret.cast(), target));
   }
   out
}

/// The account panel's status dropdown builder, `fn(out, open, id, len,
/// items: &Rc<Vec<MenuItem>>, cx)`.
type StatusMenuFn =
   unsafe extern "C" fn(*mut c_void, usize, *const u8, usize, *mut *mut c_void, usize) -> *mut c_void;

static STATUS_ORIG: OnceLock<StatusMenuFn> = OnceLock::new();
/// The id the account panel gives the dropdown where you set your status.
const STATUS_MENU_ID: &[u8] = b"account-status";

/// Hooks the dropdown the account panel opens to set a status, so plugin
/// rows show under Invisible. Its items reach it in an `Rc` only it holds.
fn install_status_menu(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   // The builder is located on the Windows and Linux x86-64 builds alone, which
   // is where `sigscan check` runs its locator.
   if !crate::X86_CODE || cfg!(target_os = "macos") {
      log::info!("desktop context menu: no rows in the status menu on this platform");
      return;
   }
   if MENU_SYMS.get().is_none() {
      return;
   }
   let build = match crate::located::STATUS_MENU.get(ix) {
      Ok(build) => build,
      Err(err) => {
         log::warn!("desktop context menu: {err}, no rows in the status menu");
         return;
      },
   };
   let detour = status_menu_detour as *const () as usize;
   // SAFETY: runs before Discord's threads, `build` is the located builder, and
   // the detour has its ABI.
   let hooked = unsafe { crate::hook::<StatusMenuFn>(image, build, detour, "status menu") };
   if let Some(original) = hooked {
      let _ = STATUS_ORIG.set(original);
      log::info!("desktop context menu: hooked the status menu @ {build:#x}");
   }
}

/// `Rc`'s allocation: the counts, then the value.
#[repr(C)]
struct RcBox {
   strong: usize,
   weak:   usize,
   value:  RawMenuVec,
}

/// Pushes the plugins' status rows into the statuses' items, then builds
/// the dropdown as Discord would.
unsafe extern "C" fn status_menu_detour(
   out: *mut c_void,
   open: usize,
   id: *const u8,
   len: usize,
   items: *mut *mut c_void,
   cx: usize,
) -> *mut c_void {
   let original = *STATUS_ORIG
      .get()
      .expect("status_menu_detour only runs after STATUS_ORIG is set");
   // The same builder makes the account panel's other dropdowns, like the
   // account switcher, whose rows would get the status rows too.
   // SAFETY: `id` and `len` are the menu's id string, which the panel passes
   // from a static.
   let is_status = !id.is_null() && unsafe { std::slice::from_raw_parts(id, len) } == STATUS_MENU_ID;
   if is_status
      && !items.is_null()
      && active(MenuTarget::Status) > 0
      && let Some(syms) = MENU_SYMS.get()
   {
      let _ = std::panic::catch_unwind(|| {
         // SAFETY: `items` points at the `Rc` the panel just made of the
         // statuses' items, which nothing else holds yet.
         let rc = unsafe { *items }.cast::<RcBox>();
         if rc.is_null() || unsafe { (*rc).strong } != 1 || unsafe { (*rc).weak } != 1 {
            return;
         }
         // The rows are about you, so there are none while nobody is known
         // to be signed in.
         let Some(me) = phoenix_runtime::account::current_user() else {
            log::warn!("desktop context menu: no account yet, no rows in the status menu");
            return;
         };
         // SAFETY: as above; the vec is the `Rc`'s value, ours to grow.
         add_rows(syms, unsafe { &raw mut (*rc).value }, Target::Status(me));
      });
   }
   // SAFETY: forwards every argument to the original builder.
   unsafe { original(out, open, id, len, items, cx) }
}

/// Appends the plugin rows to the items a builder just finished, which is the
/// last moment they are still a `Vec<MenuItem>`.
unsafe extern "C" fn rows_detour<const SLOT: usize>(
   sret: *mut c_void,
   items: *mut RawMenuVec,
   a2: usize,
   a3: usize,
   s0: u64,
   s1: u64,
   s2: u64,
   s3: u64,
) -> *mut c_void {
   let Some(&rows) = ROWS_ORIG[SLOT].get() else {
      return sret;
   };
   if !items.is_null()
      && let Some((expected, target)) = BUILDING.get()
      && expected == SLOT
   {
      BUILDING.set(None);
      let _ = std::panic::catch_unwind(|| {
         if let Some(menu) = ROWS_ITEMS[SLOT].get() {
            add_rows(menu, items, target);
         } else if let Some(menu) = MENU_SYMS.get() {
            add_rows(menu, items, target);
         }
      });
   }
   // SAFETY: forwards all arguments verbatim to the original rows step.
   unsafe { rows(sret, items, a2, a3, s0, s1, s2, s3) }
}

/// The JSON of the message the last menu opened on, read from Discord's memory
/// while the menu's input still holds it.
static MENU_MESSAGE: Mutex<Option<(u64, std::time::Instant, String)>> = Mutex::new(None);
/// GPUI rebuilds an open menu every frame, so its message is serialized again
/// only past this age, which still catches an edit before the next menu.
const MENU_MESSAGE_FRESH: std::time::Duration = std::time::Duration::from_millis(500);

/// Serializes the message at `message` for the menu built for it.
///
/// # Safety
///
/// `message` points to the live `Message` the menu is built for.
unsafe fn remember_message(message: *const u8, id: u64) {
   if MENU_MESSAGE
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .as_ref()
      .is_some_and(|(held, at, _)| *held == id && at.elapsed() < MENU_MESSAGE_FRESH)
   {
      return;
   }
   // SAFETY: the caller's `message` is live for this call.
   if let Some(json) = unsafe { crate::message::json(message, id) } {
      *MENU_MESSAGE.lock().unwrap_or_else(PoisonError::into_inner) =
         Some((id, std::time::Instant::now(), json));
   }
}

/// The JSON of message `id`, when the last menu was opened on it.
pub fn menu_message(id: u64) -> Option<String> {
   MENU_MESSAGE
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .as_ref()
      .filter(|(held, ..)| *held == id)
      .map(|(.., json)| json.clone())
}

/// GPUI rebuilds an open menu every frame, so cached visibility and submenu
/// labels are reused across frames for this window without re-querying the
/// guest on every frame.
const ASKED_FRESH: std::time::Duration = std::time::Duration::from_millis(500);

/// Hard cap on cached `(action_id, target_id)` entries.
const ASKED_MAX: usize = 256;

/// Short-lived cache keyed by `(action_id, target_id)` with an invalidation
/// epoch so an unlocked guest call that raced with a click or action change
/// cannot write stale state back.
struct MenuCache<V> {
   epoch: u64,
   map:   HashMap<(u64, u64), (V, std::time::Instant)>,
}

impl<V> MenuCache<V> {
   fn new() -> Self {
      Self {
         epoch: 0,
         map:   HashMap::new(),
      }
   }

   fn clear(&mut self) {
      self.epoch = self.epoch.wrapping_add(1);
      self.map.clear();
   }

   fn invalidate_target(&mut self, target_id: u64) {
      self.epoch = self.epoch.wrapping_add(1);
      self.map.retain(|key, _| key.1 != target_id);
   }

   fn fresh(&self, key: &(u64, u64), now: std::time::Instant) -> Option<&V> {
      self
         .map
         .get(key)
         .filter(|(_, at)| now.duration_since(*at) < ASKED_FRESH)
         .map(|(val, _)| val)
   }

   fn insert_if_current(
      &mut self,
      epoch: u64,
      key: (u64, u64),
      value: V,
      now: std::time::Instant,
   ) {
      if self.epoch != epoch {
         return;
      }
      if self.map.len() >= ASKED_MAX {
         self
            .map
            .retain(|_, (_, at)| now.duration_since(*at) < ASKED_FRESH);
         if self.map.len() >= ASKED_MAX
            && let Some(oldest) = self
               .map
               .iter()
               .min_by_key(|(_, (_, at))| *at)
               .map(|(key, _)| *key)
         {
            self.map.remove(&oldest);
         }
      }
      self.map.insert(key, (value, now));
   }
}

/// What a conditional row last answered for the thing a menu is on.
static ASKED: LazyLock<Mutex<MenuCache<bool>>> = LazyLock::new(|| Mutex::new(MenuCache::new()));

/// Whether `action`'s row shows, caching the answer across frame rebuilds.
///
/// If the guest engine is busy or trapped (`None`), an already-cached answer
/// for this target stands so an open menu row does not flicker, while an
/// uncached conditional row stays hidden until its predicate approves it.
fn shown(action: u64, target: Target, ask: impl FnOnce() -> Option<bool>) -> bool {
   let key = (action, target.id());
   let now = std::time::Instant::now();
   let epoch = {
      let held = ASKED.lock().unwrap_or_else(PoisonError::into_inner);
      if let Some(&answer) = held.fresh(&key, now) {
         return answer;
      }
      held.epoch
   };
   // The guest call runs without the lock so another menu or worker click does
   // not wait on it.
   let fresh = ask();
   let mut held = ASKED.lock().unwrap_or_else(PoisonError::into_inner);
   let Some(answer) = fresh else {
      return held.map.get(&key).is_some_and(|(answer, _)| *answer);
   };
   held.insert_if_current(epoch, key, answer, now);
   answer
}

/// Whether `action`, a row or a submenu row, shows on `target`'s menu.
fn is_action_visible(action: &ActionMeta, target: Target) -> bool {
   if !action.has_visible {
      return true;
   }
   let kind = target.kind();
   match (action.owner, target) {
      (Owner::Wasm { action: id, .. }, Target::Message { id: message, channel }) => {
         shown(action.id, target, || {
            phoenix_runtime::wasm_action_asked(id, &message_json(message, channel))
         })
      },
      (Owner::Wasm { action: id, .. }, _) => {
         shown(action.id, target, || {
            phoenix_runtime::wasm_menu_asked(id, kind, target.id())
         })
      },
      (Owner::Tab(_), _) => true,
      (Owner::Js, Target::Message { id, channel }) => shown(action.id, target, || {
         phoenix_runtime::try_engine().map(|engine| {
            crate::js::ui::check_action_visible(&engine, action.id, id, channel)
         })
      }),
      (Owner::Js, _) => shown(action.id, target, || {
         phoenix_runtime::try_engine().map(|engine| {
            crate::js::ui::check_menu_visible(&engine, action.id, kind, target.id())
         })
      }),
   }
}

/// The actions registered for `target`'s menu, and the top-level ones it
/// shows.
fn menu_actions(target: Target) -> (Vec<ActionMeta>, Vec<ActionMeta>) {
   let kind = target.kind();
   let actions: Vec<ActionMeta> = ACTIONS.read().map_or_else(
      |_| Vec::new(),
      |guard| {
         guard
            .iter()
            .filter(|action| action.kind == kind)
            .cloned()
            .collect()
      },
   );
   if actions.is_empty() {
      return (actions, Vec::new());
   }

   let visible = actions
      .iter()
      .filter(|action| action.parent.is_none())
      .filter(|action| is_action_visible(action, target))
      .cloned()
      .collect();
   (actions, visible)
}

/// One menu item type: how a plugin's rows are made as it, and Discord's read.
trait Rows {
   fn size(&self) -> usize;
   fn pusher(&self) -> VecPusher;
   /// The first word of a separator, `None` when it doesn't decode.
   fn separator(&self) -> Option<u64>;
   /// Where `item`, no separator, holds its label.
   fn label_at(&self, item: &[u8]) -> Option<usize>;
   fn item(&self, action: &ActionMeta, target: Target) -> Option<RawMenuItem>;
   /// `action` as a submenu, `None` on a build without one to copy.
   fn submenu(&self, action: &ActionMeta, target: Target) -> Option<RawMenuItem>;

   fn is_separator(&self, item: &[u8]) -> bool {
      self
         .separator()
         .is_some_and(|tag| item.starts_with(&tag.to_ne_bytes()))
   }

   fn label(&self, item: &[u8]) -> Option<String> {
      if self.is_separator(item) {
         return None;
      }
      let at = self.label_at(item)?;
      let string = item.get(at..at + size_of::<SharedString>())?;
      // SAFETY: `string` is a `SharedString`'s 24 bytes.
      let (text, len) = unsafe { SharedString::text_at(string.as_ptr()) }?;
      if len > LABEL_MAX {
         return None;
      }
      String::from_utf8(Os::read_memory(text.addr(), len)?).ok()
   }
}

impl Rows for MenuSymbols {
   fn size(&self) -> usize {
      self.layout.size
   }

   fn pusher(&self) -> VecPusher {
      self.vec_push
   }

   fn separator(&self) -> Option<u64> {
      self.separator_tag
   }

   fn label_at(&self, item: &[u8]) -> Option<usize> {
      let props = if item.starts_with(&self.layout.action_tag.to_ne_bytes()) {
         self.layout.props
      } else {
         // "Mute Channel", a submenu that also takes a click, keeps its props
         // where the plain one does.
         self.submenu?.props
      };
      Some(props + self.label_offset?)
   }

   fn item(&self, action: &ActionMeta, target: Target) -> Option<RawMenuItem> {
      action_item(self, action, target)
   }

   fn submenu(&self, action: &ActionMeta, target: Target) -> Option<RawMenuItem> {
      submenu_item(self, &self.submenu?, action, target)
   }
}

impl Rows for ItemRows {
   fn size(&self) -> usize {
      self.menu.size
   }

   fn pusher(&self) -> VecPusher {
      // SAFETY: `sigs` found it as the push of this `Vec`.
      unsafe { VecPusher::new(self.menu.push) }
   }

   fn separator(&self) -> Option<u64> {
      self.menu.style.separator
   }

   fn label_at(&self, _item: &[u8]) -> Option<usize> {
      self.label_offset
   }

   fn item(&self, action: &ActionMeta, _target: Target) -> Option<RawMenuItem> {
      Some(menu_item(self, action))
   }

   fn submenu(&self, action: &ActionMeta, _target: Target) -> Option<RawMenuItem> {
      let flag = self.menu.style.submenu?.flag;
      let mut row = menu_item(self, action);
      row.put(flag, true);
      Some(row)
   }
}

/// Past any label of Discord's.
const LABEL_MAX: usize = 256;

/// Adds `target`'s plugin rows to the menu `vec`, each where it asked to be.
/// The rest go last, under a separator of their own.
fn add_rows(menu: &impl Rows, vec: *mut RawMenuVec, target: Target) {
   let (actions, visible) = menu_actions(target);
   if visible.is_empty() {
      return;
   }
   if matches!(target, Target::Guild(_) | Target::Folder(_)) {
      ITEM_IDS.lock().unwrap_or_else(PoisonError::into_inner).begin(target, &actions);
   }
   let mut placed = Vec::new();
   let mut rest = Vec::new();
   for action in &visible {
      let mut children = actions
         .iter()
         .filter(|child| child.parent == Some(action.id))
         .cloned()
         .collect::<Vec<_>>();
      let rows = if children.is_empty() {
         menu.item(action, target).into_iter().collect()
      } else if !children.iter().any(|child| is_action_visible(child, target)) {
         continue;
      } else if let Some(row) = menu.submenu(action, target) {
         vec![row]
      } else {
         // Without one of Discord's submenus to copy, the children go flat.
         submenu_rows(&mut children, PendingSubmenu {
            parent: action.id,
            target,
         });
         children
            .iter()
            .filter_map(|child| menu.item(child, target))
            .collect::<Vec<_>>()
      };
      // SAFETY: `vec` is the live `Vec` of the menu's items, untouched so far.
      let items =
         unsafe { std::slice::from_raw_parts((*vec).ptr.cast::<u8>(), (*vec).len * menu.size()) };
      match action.place.and_then(|place| position(menu, items, place)) {
         Some(at) => placed.push((at, rows)),
         None => rest.extend(rows),
      }
   }

   let push = menu.pusher();
   // SAFETY: `vec` is live, and `push` moves one item, which fits `row`.
   let add = |row: &mut RawMenuItem| unsafe { push.push(vec.cast(), row.as_mut_ptr()) };
   // SAFETY: `vec` is live.
   let has_rows = unsafe { (*vec).len > 0 };
   if has_rows
      && !rest.is_empty()
      && let Some(tag) = menu.separator()
   {
      let mut separator = RawMenuItem::zeroed();
      separator.put(0, tag);
      add(&mut separator);
   }
   rest.iter_mut().for_each(add);
   // From the last place up, so the places before it stay right.
   placed.sort_by_key(|(at, _)| *at);
   for (at, mut rows) in placed.into_iter().rev() {
      for row in rows.iter_mut().rev() {
         add(row);
         // SAFETY: the items are plain values `size` bytes apart that Rust
         // moves by copying, and `at` was in the menu before it grew.
         let items = unsafe {
            std::slice::from_raw_parts_mut((*vec).ptr.cast::<u8>(), (*vec).len * menu.size())
         };
         items[at * menu.size()..].rotate_right(menu.size());
      }
   }
}

/// Where in `items` a row placed at `place` goes, `None` when the menu lacks
/// the row it goes by.
fn position(menu: &impl Rows, items: &[u8], place: RowPlace) -> Option<usize> {
   let names = place.by.iter().map(Label::text).collect::<Vec<_>>();
   let items = items.chunks_exact(menu.size()).collect::<Vec<_>>();
   let at = items
      .iter()
      .position(|item| menu.label(item).is_some_and(|label| names.contains(&label)))?;
   Some(match place.side {
      MenuSide::Before => at,
      MenuSide::With if menu.separator().is_some() => {
         let rest = &items[at..];
         at + rest
            .iter()
            .position(|item| menu.is_separator(item))
            .unwrap_or(rest.len())
      },
      MenuSide::After | MenuSide::With => at + 1,
   })
}

/// Where a plugin's row goes.
#[derive(Clone, Copy, Debug)]
pub struct RowPlace {
   side: MenuSide,
   /// Every label the row it goes by can have.
   by:   &'static [Label],
}

impl RowPlace {
   /// `None` for a row no menu is known to have.
   pub fn new(side: MenuSide, row: &str) -> Option<Self> {
      let (_, by) = ROWS.iter().find(|(name, _)| *name == row)?;
      Some(Self { side, by })
   }
}

/// One of Discord's texts.
#[derive(Debug)]
struct Label {
   key:     &'static str,
   /// The `xxh64` of `key`, which translations are looked up by.
   hash:    u64,
   english: &'static str,
}

const fn label(key: &'static str, hash: u64, english: &'static str) -> Label {
   Label { key, hash, english }
}

/// Discord's rows by the names `action.place` takes. Few have an id, so they
/// are told apart by label.
const ROWS: &[(&str, &[Label])] = &[
   ("mark-read", &[
      label("MARK_AS_READ", 0xF014_962C_716C_A47B, "Mark As Read"),
      label(
         "SERVER_FOLDER_MARK_AS_READ",
         0xFE28_BE0B_24D1_1CB6,
         "Mark Folder As Read",
      ),
   ]),
   ("mute", &[
      label(
         "MUTE_CHANNEL_GENERIC",
         0x3D16_139C_4491_B7B5,
         "Mute Channel",
      ),
      label(
         "UNMUTE_CHANNEL_GENERIC",
         0x4DBA_00E8_999F_8739,
         "Unmute Channel",
      ),
      label("MUTE_CATEGORY", 0xF325_2162_8302_D3A4, "Mute Category"),
      label("UNMUTE_CATEGORY", 0xB8C7_0064_7881_56A2, "Unmute Category"),
      label(
         "MUTE_CONVERSATION",
         0xBDCA_B7AB_68E4_ED2C,
         "Mute Conversation",
      ),
      label(
         "UNMUTE_CONVERSATION",
         0xF5D8_BA66_7EF9_9FB3,
         "Unmute Conversation",
      ),
      label("MUTE_SERVER", 0x3A4F_64FF_ECE9_1CBD, "Mute Server"),
      label("UNMUTE_SERVER", 0xB2A8_532A_4C01_ED0D, "Unmute Server"),
   ]),
   ("privacy", &[label(
      "PRIVACY_SETTINGS",
      0xE213_A885_02A2_AC05,
      "Privacy Settings",
   )]),
   ("roles", &[label(
      "ROLES_LIST",
      0x8319_6182_A234_2B3C,
      "Roles",
   )]),
   ("close-dm", &[label(
      "CLOSE_DM",
      0xF6E6_C87E_73E0_CB8E,
      "Close DM",
   )]),
   ("leave-group", &[label(
      "LEAVE_GROUP_DM",
      0x9EC3_072C_A2B8_A0DB,
      "Leave Group",
   )]),
   ("copy-text", &[label(
      "COPY_TEXT",
      0xB51C_7C4D_EC83_B126,
      "Copy Text",
   )]),
   ("copy-link", &[label(
      "COPY_MESSAGE_LINK",
      0x0046_5A83_3E79_BB5E,
      "Copy Message Link",
   )]),
   ("delete", &[
      label("DELETE_MESSAGE", 0xEE89_F2BF_0F2A_03C7, "Delete Message"),
      label("DELETE_FOLDER", 0x6AB4_EF83_2317_6B52, "Delete Folder"),
   ]),
];

impl Label {
   /// The text in the language Discord shows, asked for again now and then
   /// since the language can change.
   fn text(&self) -> String {
      const FRESH: std::time::Duration = std::time::Duration::from_secs(10);
      static TEXTS: LazyLock<Mutex<HashMap<u64, (String, std::time::Instant)>>> =
         LazyLock::new(|| Mutex::new(HashMap::new()));

      let mut texts = TEXTS.lock().unwrap_or_else(PoisonError::into_inner);
      if let Some((text, at)) = texts.get(&self.hash)
         && at.elapsed() < FRESH
      {
         return text.clone();
      }
      let text = crate::settings::translated(self.key, self.hash, self.english)
         .unwrap_or_else(|| self.english.to_owned());
      texts.insert(self.hash, (text.clone(), std::time::Instant::now()));
      text
   }
}

/// `action`'s row as an [`ItemMenu`] item. Its id carries a click token,
/// which [`select_detour`] turns into the row's handler.
fn menu_item(rows: &ItemRows, action: &ActionMeta) -> RawMenuItem {
   let layout = &rows.menu;
   let token = ITEM_IDS.lock().unwrap_or_else(PoisonError::into_inner).token(action.id);
   let id = format!("{ITEM_ID}{token}");
   let mut label: Text = [0; 3];
   let mut item = RawMenuItem::zeroed();
   // SAFETY: `sigs` found both as functions of these shapes. `text` fills the
   // 24-byte `label` from the string, and `new` takes it and builds a
   // `layout.size`-byte item in `item`, which `SCRATCH_CAP` fits.
   unsafe {
      let new = std::mem::transmute::<usize, ItemNewFn>(layout.new);
      let text = std::mem::transmute::<usize, TextFn>(layout.text);
      text(&raw mut label, action.label.as_ptr(), action.label.len());
      new(&raw mut item, id.as_ptr(), id.len(), &raw const label);
   }
   let icon = if action.place.is_none() {
      row_icon(action)
   } else if rows.icons {
      map_icon(action.icon.as_deref())
   } else {
      None
   };
   if let (Some(at), Some(icon)) = (layout.style.icon, icon) {
      item.put(at, icon);
   }
   if let Some(at) = layout.style.color
      && action.danger
   {
      item.put(at, ITEM_DANGER);
   }
   item
}

/// The icon `action`'s row draws. Outside the message menu few of Discord's own
/// rows carry one, and no submenu row does, so a row without one there gets
/// none rather than the puzzle piece.
fn row_icon(action: &ActionMeta) -> Option<u16> {
   let among_bare = action.place.is_some() && action.kind != MenuTarget::Message;
   if action.icon.is_none() && (action.parent.is_some() || among_bare) {
      return None;
   }
   map_icon(action.icon.as_deref())
}

/// The click token in `id`, when it is of a row [`menu_item`] made.
///
/// # Safety
///
/// `id` points to a row's 24-byte id, whose first byte is its length when
/// `smol_str` keeps it inline, as every id `menu_item` makes is.
unsafe fn item_click(id: *const u8) -> Option<PendingClick> {
   // SAFETY: `id` is readable for 24 bytes, and the slice starts after the
   // first and is shorter than that.
   let text = unsafe {
      let len = usize::from(*id);
      (len < size_of::<Text>()).then(|| std::slice::from_raw_parts(id.add(1), len))?
   };
   let token = std::str::from_utf8(text)
      .ok()?
      .strip_prefix(ITEM_ID)?
      .parse()
      .ok()?;
   ITEM_IDS
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .click(token)
}

/// Answers the submenu of a row [`menu_item`] made with the row's
/// children, and every other one with Discord's.
unsafe extern "C" fn item_submenu_detour(
   out: *mut RawMenuVec,
   handler: *const c_void,
   id: *const u8,
   a3: usize,
   s0: u64,
   s1: u64,
   s2: u64,
   s3: u64,
) -> *mut RawMenuVec {
   let Some(&(submenu, slot)) = ITEM_SUBMENU_ORIG.get() else {
      return out;
   };
   // SAFETY: Discord passes the id of the row whose submenu is open.
   let click = unsafe { item_click(id) };
   if let Some(click) = click
      && let Some(rows) = ROWS_ITEMS[slot].get()
   {
      // SAFETY: `out` is the builder's return slot.
      unsafe { out.write(RawMenuVec::EMPTY) };
      let _ = std::panic::catch_unwind(|| {
         let mut children = children_of(click.action);
         submenu_rows(&mut children, PendingSubmenu {
            parent: click.action,
            target: click.target,
         });
         let push = rows.pusher();
         for child in &children {
            let mut row = menu_item(rows, child);
            // SAFETY: `push` moves one item, which fits `row`, into the
            // `Vec` written above.
            unsafe { push.push(out.cast(), row.as_mut_ptr()) };
         }
      });
      return out;
   }
   // SAFETY: forwards all arguments verbatim to Discord's builder.
   unsafe { submenu(out, handler, id, a3, s0, s1, s2, s3) }
}

/// Answers a row [`menu_item`] made with its own click handler, and
/// every other row with Discord's.
unsafe extern "C" fn select_detour<const SLOT: usize>(
   out: *mut [usize; 3],
   handler: *const c_void,
   id: *const u8,
   a3: usize,
   s0: u64,
   s1: u64,
   s2: u64,
   s3: u64,
) -> *mut [usize; 3] {
   let Some(&(_, select, tag)) = SELECT_ORIG[SLOT].get() else {
      return out;
   };
   // SAFETY: Discord passes the clicked row's id.
   let click = unsafe { item_click(id) };
   if let Some(click) = click
      && let Some(rc) = gpui::alloc_rc_u64(register_click(click))
   {
      // SAFETY: `out` is the handler's return slot, which holds the tag and an
      // `Rc<dyn Fn>`.
      unsafe {
         out.write([
            usize::try_from(tag).unwrap_or_default(),
            rc as usize,
            (&raw const MENU_ACTION_VTBL) as usize,
         ]);
      }
      return out;
   }
   // SAFETY: forwards all arguments verbatim to Discord's handler.
   unsafe { select(out, handler, id, a3, s0, s1, s2, s3) }
}

/// Fills in the props, id, icon and danger color of `item`, whose variant
/// fields are set.
fn finish_item(
   syms: &MenuSymbols,
   mut item: RawMenuItem,
   props: usize,
   action: &ActionMeta,
) -> RawMenuItem {
   let label_ss = SharedString::from_str(&action.label);
   let id_str = gpui::intern_str(&format!("sunbird-msg-action-{}", action.id));
   // SAFETY: `props_new` fills `props_size` bytes at `props`, inside the item;
   // the builders take the item by value and return it through buffers that
   // fit it.
   unsafe {
      (syms.props_new)(item.as_mut_ptr().add(props), &raw const label_ss, 0, 0);

      let mut next = RawMenuItem::zeroed();
      (syms.with_id)(&raw mut next, &raw mut item, id_str.as_ptr(), id_str.len());
      let mut item = next;

      if let Some(icon_id) = row_icon(action) {
         let mut next = RawMenuItem::zeroed();
         (syms.with_icon)(&raw mut next, &raw mut item, icon_id);
         item = next;
      }

      if action.danger
         && let Some(with_color) = syms.with_color
      {
         let mut next = RawMenuItem::zeroed();
         with_color(&raw mut next, &raw mut item, 2);
         item = next;
      }
      item
   }
}

/// A native `MenuItem::Action` with our `Rc<dyn Fn>` click handler, at the
/// offsets `sigs` decoded.
fn action_item(syms: &MenuSymbols, action: &ActionMeta, target: Target) -> Option<RawMenuItem> {
   let token = register_click(PendingClick {
      action: action.id,
      target,
   });
   let rc_ptr = gpui::alloc_rc_u64(token)
      .or_else(|| (!crate::X86_CODE).then(|| gpui::pinned_rc_u64(token)))?;
   let at = &syms.layout;
   let mut item = RawMenuItem::zeroed();
   item.put(0, at.action_tag);
   // The status dropdown's own rows carry 1 here, and it calls no handler
   // under 0, which context menus use.
   item.put(at.on_click_tag, u64::from(matches!(target, Target::Status(_))));
   item.put(at.on_click, rc_ptr);
   item.put(at.on_click + 8, &raw const MENU_ACTION_VTBL);
   Some(finish_item(syms, item, at.props, action))
}

/// The layout plugin submenus copy, with [`SUBMENU_VTBL`] set up for it.
fn submenu(ix: &crate::located::LazyIndex<'_>) -> Option<SubmenuLayout> {
   let layout = crate::located::SUBMENU
      .get(ix)
      .inspect_err(|err| log::warn!("desktop context menu: {err}, submenus show inline"))
      .ok()?;
   let build = build_submenu as *const () as usize;
   let Some(call) = (if crate::X86_CODE {
      Some(build)
   } else {
      phoenix_hook::image::sret_callee(build)
   }) else {
      log::warn!("desktop context menu: no memory for the submenu thunk, submenus show inline");
      return None;
   };
   let call = ptr::with_exposed_provenance::<c_void>(call);
   SUBMENU_VTBL.get_or_init(|| {
      RcFnVtbl {
         drop_in_place: ptr::null(),
         size: size_of::<u64>(),
         align: align_of::<u64>(),
         call_once: call,
         call_mut: call,
         call,
         extra: ptr::null(),
      }
   });
   Some(layout)
}

/// A native submenu whose builder lists `action`'s children when it opens.
fn submenu_item(
   syms: &MenuSymbols,
   submenu: &SubmenuLayout,
   action: &ActionMeta,
   target: Target,
) -> Option<RawMenuItem> {
   let vtbl = SUBMENU_VTBL.get()?;
   if submenu.props_size != syms.layout.props_size {
      return None;
   }
   let token = SUBMENUS
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .insert(PendingSubmenu {
         parent: action.id,
         target,
      });
   let rc_ptr = gpui::alloc_rc_u64(token)
      .or_else(|| (!crate::X86_CODE).then(|| gpui::pinned_rc_u64(token)))?;
   let mut item = RawMenuItem::zeroed();
   item.put(0, submenu.tag);
   item.put(submenu.builder, rc_ptr);
   item.put(submenu.builder + 8, ptr::from_ref(vtbl));
   if matches!(target, Target::Status(_)) {
      // The status dropdown's own submenus (Idle, Do Not Disturb, Invisible)
      // carry a click handler past the builder, `Some` under 1, and it keeps
      // only those open as the pointer moves into them.
      let click = register_click(PendingClick {
         action: action.id,
         target,
      });
      let click = gpui::alloc_rc_u64(click)
         .or_else(|| (!crate::X86_CODE).then(|| gpui::pinned_rc_u64(click)))?;
      item.put(submenu.kind, 1u64);
      item.put(submenu.kind + 8, click);
      item.put(submenu.kind + 16, &raw const MENU_ACTION_VTBL);
   } else {
      item.put(submenu.kind, submenu.kind_value);
   }
   Some(finish_item(syms, item, submenu.props, action))
}

/// A submenu's rows as the plugin labels them now, by parent row and the id
/// of the thing the menu is on.
static LABELS: LazyLock<Mutex<MenuCache<Vec<ChoiceSpec>>>> =
   LazyLock::new(|| Mutex::new(MenuCache::new()));

/// A submenu's rows as they show: relabeled, then without those whose
/// `visible` says no, so a relabel answer still lines up with every row.
fn submenu_rows(children: &mut Vec<ActionMeta>, pending: PendingSubmenu) {
   relabel(children, pending);
   children.retain(|child| is_action_visible(child, pending.target));
}

/// Gives `children` the labels the plugin would write for the thing this menu
/// is on, so a row can read "Unfavorite" rather than "Favorite".
///
/// Discord rebuilds an open submenu as often as an open menu, so the answer
/// is kept briefly the way [`shown`] keeps its own, and the rows the plugin
/// registered stand whenever it answers nothing, answers an empty list, or
/// answers a list of another length.
fn relabel(children: &mut [ActionMeta], pending: PendingSubmenu) {
   let (target, key) = (pending.target, (pending.parent, pending.target.id()));
   if matches!(target, Target::Message { .. }) {
      return;
   }
   let Some(owner) = children.first().map(|child| child.owner) else {
      return;
   };
   let now = std::time::Instant::now();
   let epoch = {
      let held = LABELS.lock().unwrap_or_else(PoisonError::into_inner);
      if let Some(rows) = held.fresh(&key, now) {
         apply_relabel(children, rows);
         return;
      }
      held.epoch
   };
   // The guest call runs without the lock so another menu or worker click does
   // not wait on it.
   let fresh = ask_children(owner, pending.parent, target);
   let rows = {
      let mut held = LABELS.lock().unwrap_or_else(PoisonError::into_inner);
      if let Some(rows) = fresh {
         held.insert_if_current(epoch, key, rows.clone(), now);
         rows
      } else if let Some((cached, _)) = held.map.get(&key) {
         cached.clone()
      } else {
         return;
      }
   };
   apply_relabel(children, &rows);
}

fn apply_relabel(children: &mut [ActionMeta], rows: &[ChoiceSpec]) {
   if rows.len() != children.len() {
      return;
   }
   for (child, row) in children.iter_mut().zip(rows) {
      child.label.clone_from(&row.label);
      child.icon = match &row.icon {
         Some(IconSpec::Mana(name)) => Some(name.clone()),
         Some(IconSpec::Svg(_) | IconSpec::Url(_)) | None => None,
      };
      child.danger = row.danger;
   }
}

/// Asks whichever engine registered a submenu's rows what they should say.
/// `parent` is the row the submenu hangs off, which is how the JS registry
/// knows it, while a wasm row carries its own plugin side id.
fn ask_children(owner: Owner, parent: u64, target: Target) -> Option<Vec<ChoiceSpec>> {
   match owner {
      Owner::Wasm { action, .. } => {
         phoenix_runtime::wasm_menu_children(action, target.kind(), target.id())
      },
      Owner::Js => {
         let engine = phoenix_runtime::try_engine()?;
         crate::js::ui::menu_children(&engine, parent, target.kind(), target.id())
      },
      Owner::Tab(_) => None,
   }
}

/// The rows registered under row `parent`, in order.
fn children_of(parent: u64) -> Vec<ActionMeta> {
   ACTIONS.read().map_or_else(
      |_| Vec::new(),
      |guard| {
         guard
            .iter()
            .filter(|child| child.parent == Some(parent))
            .cloned()
            .collect()
      },
   )
}

/// A plugin submenu's builder, `fn(&self) -> Vec<MenuItem>`, which Discord
/// runs when the submenu opens.
unsafe extern "C" fn build_submenu(out: *mut RawMenuVec, data: *const u64) -> *mut RawMenuVec {
   if out.is_null() {
      return out;
   }
   // SAFETY: Discord passes the return slot, written before anything else.
   unsafe { out.write(RawMenuVec::EMPTY) };
   let _ = std::panic::catch_unwind(|| {
      let (Some(syms), false) = (MENU_SYMS.get(), data.is_null()) else {
         return;
      };
      // SAFETY: `data` points to the token `alloc_rc_u64` stored.
      let token = unsafe { ptr::read_unaligned(data) };
      let Some(pending) = SUBMENUS
         .lock()
         .unwrap_or_else(PoisonError::into_inner)
         .map
         .get(&token)
         .copied()
      else {
         return;
      };
      let mut children = children_of(pending.parent);
      submenu_rows(&mut children, pending);
      for child in &children {
         if let Some(mut item) = action_item(syms, child, pending.target) {
            // SAFETY: `out` is the empty `Vec<MenuItem>` written above, grown
            // by Discord's own push.
            unsafe { syms.vec_push.push(out.cast(), item.as_mut_ptr()) };
         }
      }
   });
   out
}

/// `MessageContextMenu` on macOS, arm64
/// ([`phoenix_sigs::locate::menu::message_context_menu`]).
///
/// The builder takes `x0` input, `x1` the context the item constructors take,
/// `x2`..`x5` and `d0`, and returns `Vec<MenuItem>` through `x8`, which a
/// Rust `extern "C"` function returning a 24-byte struct does too, so the
/// detour is native. The item constructors take their result slot in `x8`
/// and are called through `image::sret_caller` thunks, so
/// [`add_rows`] calls them the x86 way.
#[cfg(arm64_desktop)]
mod arm64 {
   use std::{
      ffi::c_void,
      sync::OnceLock,
   };

   use phoenix_hook::image::{
      Image,
      sret_caller,
   };
   use phoenix_runtime::MenuTarget;

   use super::{
      MENU_SYMS,
      MenuSymbols,
      RawMenuVec,
      Target,
      VecPusher,
      active,
      add_rows,
   };

   type BuildFn = unsafe extern "C" fn(
      input: *const c_void,
      a1: usize,
      a2: usize,
      a3: usize,
      a4: usize,
      a5: usize,
      a6: usize,
      a7: usize,
      f0: f64,
      f1: f64,
      f2: f64,
      f3: f64,
   ) -> RawMenuVec;

   static ORIG: OnceLock<BuildFn> = OnceLock::new();
   static IDS: OnceLock<(usize, usize, usize)> = OnceLock::new();

   /// Discord ids are snowflakes: a millisecond timestamp past 2015 in the top
   /// 42 bits, so anything far smaller or in the future isn't one.
   fn snowflake(value: u64) -> bool {
      (1 << 32..1 << 63).contains(&value)
   }

   pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
      let menu = match crate::located::MESSAGE_CONTEXT_MENU.get(ix) {
         Ok(menu) => menu,
         Err(err) => {
            log::warn!("desktop context menu: {err}, skipping");
            return;
         },
      };
      let thunks = (
         sret_caller(menu.props_new),
         sret_caller(menu.with_id),
         sret_caller(menu.with_icon),
      );
      let (Some(props_new), Some(with_id), Some(with_icon)) = thunks else {
         log::warn!("desktop context menu: no memory for the constructor thunks");
         return;
      };
      // SAFETY: runs from `prepare` before Discord's threads; `detour` has the
      // builder's arm64 signature.
      let Some(orig) = (unsafe {
         crate::hook::<BuildFn>(
            image,
            menu.build_fn,
            detour as *const () as usize,
            "desktop context menu: hook failed",
         )
      }) else {
         return;
      };
      let _ = ORIG.set(orig);
      // SAFETY: the thunks take the constructors' arguments the x86 way, result
      // slot first, and `vec_push` is plain.
      let mut syms = unsafe {
         MenuSymbols {
            orig_build:        None,
            msg_ptr_offset:    0,
            msg_id_offset:     menu.message_id_offset,
            channel_id_offset: menu.channel_id_offset,
            props_new:         std::mem::transmute::<usize, super::PropsNewFn>(props_new),
            with_id:           std::mem::transmute::<usize, super::WithIdFn>(with_id),
            with_icon:         std::mem::transmute::<usize, super::WithIconFn>(with_icon),
            with_color:        menu
               .with_color
               .and_then(sret_caller)
               .map(|func| std::mem::transmute::<usize, super::WithColorFn>(func)),
            vec_push:          VecPusher::new(menu.vec_push),
            separator_tag:     menu.separator_tag,
            layout:            menu.layout,
            id_offset:         None,
            label_offset:      None,
            submenu:           super::submenu(ix),
         }
      };
      syms.id_offset = super::inline_id_offset(&syms);
      syms.label_offset = super::label_offset(&syms);
      let _ = MENU_SYMS.set(syms);
      let _ = IDS.set((menu.message_id_offset, menu.channel_id_offset, menu.message));
      log::info!("desktop context menu: hooked MessageContextMenu {menu:x?}");
      super::install_target_menus(image, ix);
      super::install_status_menu(image, ix);
      #[cfg(x86_desktop)]
      super::install_dropdown(image, ix);
   }

   unsafe extern "C" fn detour(
      input: *const c_void,
      a1: usize,
      a2: usize,
      a3: usize,
      a4: usize,
      a5: usize,
      a6: usize,
      a7: usize,
      f0: f64,
      f1: f64,
      f2: f64,
      f3: f64,
   ) -> RawMenuVec {
      let orig = *ORIG.get().expect("the detour only runs once ORIG is set");
      let active = active(MenuTarget::Message) > 0;
      let wanted = active || crate::double_click::pending();
      // The input is consumed by the builder, so its ids are read first.
      let ids = match (IDS.get(), input.is_null(), wanted) {
         (Some(&(id_at, channel_at, message_at)), false, true) => {
            // SAFETY: `input` is the live `MessageContextMenu` input, whose
            // ids and `&Message` the builder loads from these offsets.
            let (id, channel, message) = unsafe {
               (
                  input.byte_add(id_at).cast::<u64>().read_unaligned(),
                  input.byte_add(channel_at).cast::<u64>().read_unaligned(),
                  input
                     .byte_add(message_at)
                     .cast::<*const u8>()
                     .read_unaligned(),
               )
            };
            if active && snowflake(id) && !message.is_null() {
               // SAFETY: the input holds the live `&Message` the menu is for.
               unsafe { super::remember_message(message, id) };
            }
            (snowflake(id) && snowflake(channel)).then_some((id, channel))
         },
         _ => None,
      };
      // SAFETY: forwards every register to the original builder.
      let mut out = unsafe { orig(input, a1, a2, a3, a4, a5, a6, a7, f0, f1, f2, f3) };
      if let (Some((message, channel)), Some(syms)) = (ids, MENU_SYMS.get()) {
         if let Some(press) = crate::double_click::take_press(message)
            && std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
               super::press_item(syms, &raw mut out, &press.item, press.window, press.app)
            }))
            .unwrap_or(false)
         {
            crate::double_click::pressed(message);
            return out;
         }
         if crate::double_click::hidden(message) {
            out.len = 0;
            return out;
         }
         if active {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
               add_rows(syms, &raw mut out, Target::Message {
                  id:      message,
                  channel,
               });
            }));
         }
      }
      out
   }
}

/// Finds where `with_id` stores a short id by giving one to a blank action
/// item. The id moves with the item's variant.
fn inline_id_offset(syms: &MenuSymbols) -> Option<usize> {
   const PROBE: &[u8] = b"zq";
   let mut blank = RawMenuItem::zeroed();
   blank.put(0, syms.layout.action_tag);
   let mut named = RawMenuItem::zeroed();
   // SAFETY: `with_id` reads one item and writes one into buffers that fit
   // it. A two-byte id stays inline, so `named` owns nothing to free.
   unsafe { (syms.with_id)(&raw mut named, &raw mut blank, PROBE.as_ptr(), PROBE.len()) };
   // SAFETY: `named` is `SCRATCH_CAP` bytes, which `layout.size` fits.
   let bytes = unsafe { std::slice::from_raw_parts(named.as_mut_ptr(), syms.layout.size) };
   inline_at(bytes, PROBE)
}

/// Where `bytes` hold `text` inline, its length byte first.
fn inline_at(bytes: &[u8], text: &[u8]) -> Option<usize> {
   bytes
      .windows(text.len() + 1)
      .position(|window| usize::from(window[0]) == text.len() && &window[1..] == text)
}

/// Finds where `props_new` stores its label by giving it one.
fn label_offset(syms: &MenuSymbols) -> Option<usize> {
   const PROBE: &str = "zq";
   let label = SharedString::from_static(PROBE);
   let mut props = RawMenuItem::zeroed();
   // SAFETY: `props_new` fills `props_size` bytes, which fit `props`. A
   // static label owns nothing to free.
   unsafe { (syms.props_new)(props.as_mut_ptr(), &raw const label, 0, 0) };
   let text = PROBE.as_ptr().addr().to_ne_bytes();
   let (words, _) = props.bytes()[..syms.layout.props_size].as_chunks::<8>();
   let at = words
      .iter()
      .position(|word| *word == text)?
      .checked_sub(1)?
      * 8;
   (props.bytes()[at] == SharedString::STATIC).then_some(at)
}

/// Finds where an [`ItemMenu`] item stores its label by giving it one.
fn item_label_offset(menu: &ItemMenu) -> Option<usize> {
   const PROBE: &[u8] = b"zq";
   let mut label: Text = [0; 3];
   let mut item = RawMenuItem::zeroed();
   // SAFETY: as in `menu_item`. A one-byte id and a two-byte label stay
   // inline, so `item` owns nothing to free.
   unsafe {
      let new = std::mem::transmute::<usize, ItemNewFn>(menu.new);
      let text = std::mem::transmute::<usize, TextFn>(menu.text);
      text(&raw mut label, PROBE.as_ptr(), PROBE.len());
      new(&raw mut item, b"-".as_ptr(), 1, &raw const label);
   }
   inline_at(&item.bytes()[..menu.size], PROBE)
}

/// Runs the click handler of the item with id `id` in the menu `vec`, with
/// the click's window and app, and empties the menu so it never shows.
/// Whether it pressed.
fn press_item(
   syms: &MenuSymbols,
   vec: *mut RawMenuVec,
   id: &str,
   window: *mut c_void,
   app: *mut c_void,
) -> bool {
   type CallFn = unsafe extern "C" fn(*const u8, *const u8, *mut c_void, *mut c_void);

   let (Some(id_at), Ok(len)) = (syms.id_offset, u8::try_from(id.len())) else {
      return false;
   };
   let at = &syms.layout;
   // SAFETY: `vec` is the `Vec<MenuItem>` the builder just returned, items
   // `at.size` bytes apart.
   let items = unsafe { std::slice::from_raw_parts((*vec).ptr.cast::<u8>(), (*vec).len * at.size) };
   let Some(item) = items.chunks_exact(at.size).find(|item| {
      item.get(id_at) == Some(&len)
         && item.get(id_at + 1..id_at + 1 + id.len()) == Some(id.as_bytes())
   }) else {
      log::warn!("double click: the menu has no {id:?}");
      return false;
   };
   let word = |offset: usize| {
      item.get(offset..offset + 8).map_or(0, |bytes| {
         usize::from_le_bytes(bytes.try_into().unwrap_or_default())
      })
   };
   let (rc, vtbl) = (word(at.on_click), word(at.on_click + 8) as *const RcFnVtbl);
   if word(0) as u64 != at.action_tag || word(at.on_click_tag) != 0 || rc == 0 || vtbl.is_null() {
      return false;
   }
   // The handler takes the app behind one more pointer than the builder gets
   // it, and no event. Passing the builder's app directly segfaults.
   let mut app = app;
   // SAFETY: an `Rc<dyn Fn>` Discord built, whose value follows the two counts
   // at the vtable's alignment.
   unsafe {
      let align = (*vtbl).align.max(1);
      let value = (rc + 16usize.div_ceil(align) * align) as *const u8;
      let call = std::mem::transmute::<*const c_void, CallFn>((*vtbl).call);
      call(value, ptr::null(), window, (&raw mut app).cast());
   }
   // Discord already draws the menu it is building, so a press alone left it
   // open for a moment. An empty menu draws nothing.
   // ponytail: leaks the items (their handlers and labels), a few hundred
   // bytes per double click; drop them through Discord's `Vec<MenuItem>` drop
   // if that ever matters.
   // SAFETY: `vec` is the builder's `Vec<MenuItem>`, whose items stay allocated.
   unsafe { (*vec).len = 0 };
   true
}

#[cfg(test)]
mod tests {
   use super::*;

   #[test]
   fn a_row_rebuilt_every_frame_keeps_its_click_token() {
      let mut table = ClickTable {
         order: VecDeque::new(),
         map:   HashMap::new(),
      };
      let row = PendingClick {
         action: 7,
         target: Target::Status(1),
      };
      let token = table.insert(row);
      for n in 0..MAX_PENDING_CLICKS as u64 * 2 {
         assert_eq!(table.insert(row), token);
         table.insert(PendingClick {
            action: 8 + n % 9,
            target: Target::Status(1),
         });
      }
      assert_eq!(table.map.get(&token).copied(), Some(row));
      assert!(table.order.len() <= MAX_PENDING_CLICKS);
   }

   #[test]
   fn rebuilding_a_large_menu_keeps_its_parent_and_switching_servers_expires_it() {
      let mut ids = ItemIds::default();
      let target = Target::Guild(42);
      ids.begin(target, &[]);
      let parent = ids.token(1);
      for action in 2..=u64::try_from(MAX_PENDING_CLICKS).unwrap() + 1 {
         ids.token(action);
      }
      assert_eq!(parent, ids.token(1));
      assert_eq!(
         ids.click(parent),
         Some(PendingClick { action: 1, target })
      );
      ids.begin(Target::Guild(43), &[]);
      assert!(ids.click(parent).is_none());
      let server = ids.token(1);
      ids.begin(Target::Folder(43), &[]);
      assert!(ids.click(server).is_none());
      let row = ids.token(1);
      assert_eq!(
         ids.click(row).map(|click| click.target),
         Some(Target::Folder(43))
      );
   }
}
