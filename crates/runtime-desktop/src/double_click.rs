//! Clicks on message rows, for `phoenix.ui.onEvent("rowClick")` and
//! `phoenix.ui.onEvent("rowDoubleTap")`.
//! A handler that calls `ev.press(action)` turns the click into the right
//! click that opens the row's menu, and the menu presses that item for it.

use std::{
   cell::{
      Cell,
      RefCell,
   },
   ffi::c_void,
   ptr,
   sync::{
      Mutex,
      PoisonError,
      atomic::{
         AtomicBool,
         Ordering,
      },
   },
   time::{
      Duration,
      Instant,
   },
};

use phoenix_runtime::{
   Gesture,
   HeldKeys,
};

use crate::{
   gpui::{
      self,
      RawAnyElement,
      RcFnVtbl,
   },
   modal,
   os::{
      DesktopOs,
      Os,
   },
};

/// `gpui::MouseDownEvent`, measured on build 2233: `click_count` and the
/// `MouseButton` byte, where `Left` is 2 and `Right` 3 past the two
/// `Navigate` niches.
const CLICK_COUNT: usize = 0x8;
pub const BUTTON: usize = 0x10;
pub const LEFT: u8 = 2;
pub const RIGHT: u8 = 3;
const MIDDLE: u8 = 4;
const PRESS_WINDOW: Duration = Duration::from_secs(2);

/// Whether a mouse-down event came from the button that works a control,
/// for a press that would change a value. Only the right and middle bytes
/// are refused, so an event whose layout moved on a later build keeps
/// answering presses instead of refusing every one.
pub const fn primary_press(event: *const c_void) -> bool {
   if event.is_null() {
      return true;
   }
   // SAFETY: GPUI passes the live `MouseDownEvent`, which outlives the
   // dispatch this reads one byte of.
   let button = unsafe { event.cast::<u8>().add(BUTTON).read() };
   button != RIGHT && button != MIDDLE
}

/// Where in the window a mouse-down event happened, in GPUI's pixels:
/// `position` comes first, ahead of `click_count`.
pub fn press_position(event: *const c_void) -> Option<(f32, f32)> {
   if event.is_null() {
      return None;
   }
   // SAFETY: as in [`primary_press`], reading the two `f32`s before
   // `click_count`.
   let [x, y] = unsafe { event.cast::<[f32; 2]>().read_unaligned() };
   (x.is_finite() && y.is_finite() && x >= 0.0 && y >= 0.0).then_some((x, y))
}

/// Whether a mouse-down event came from the right button.
pub const fn right_press(event: *const c_void) -> bool {
   // SAFETY: as in [`primary_press`].
   !event.is_null() && unsafe { event.cast::<u8>().add(BUTTON).read() } == RIGHT
}

static ACTIVE: AtomicBool = AtomicBool::new(false);
static CLICKS: AtomicBool = AtomicBool::new(false);
static WASM_ACTIVE: AtomicBool = AtomicBool::new(false);
static WASM_CLICKS: AtomicBool = AtomicBool::new(false);
thread_local! {
   // A child such as the edit box can keep a press from bubbling to the row.
   static PRESSED_ROW: Cell<Option<(usize, u64)>> = const { Cell::new(None) };
   /// The decorator whose drawing the press now bubbling landed on. A row's
   /// listener hears the press after the ones on what the row holds.
   static PRESSED_DECORATION: Cell<Option<u64>> = const { Cell::new(None) };
}

static DECORATION_PRESS_VTBL: RcFnVtbl = RcFnVtbl::zst(decoration_press as *const c_void);

/// An icon a decorator drew in a message's header. Headers are Discord's own
/// nodes, which take no listener, so the icon's node gets a fill no one can
/// see that names its slot here, and painting that fill tells where it is.
#[derive(Clone, Copy, PartialEq, Debug)]
struct HeaderIcon {
   message: u64,
   owner:   u64,
   /// `x`, `y`, width and height in the window, once painted.
   bounds:  Option<[f32; 4]>,
}

#[derive(Default)]
struct HeaderIcons {
   list: Vec<HeaderIcon>,
   next: usize,
}

/// Header icons kept at once, more than a window shows.
const HEADER_ICONS: usize = 1024;
/// The saturation and lightness of the fill, which no theme uses.
const FILL_MARK: [f32; 2] = [0.514_159_2, 0.271_828_2];
/// Rounds to nothing on screen, and is no zero, which GPUI would not paint.
const FILL_ALPHA: f32 = 1.0 / 2048.0;

impl HeaderIcons {
   /// The fill for the icon `owner` drew in the header of `message`.
   fn fill(&mut self, message: u64, owner: u64) -> [f32; 4] {
      let known = self
         .list
         .iter()
         .position(|icon| icon.message == message && icon.owner == owner);
      let slot = known.unwrap_or_else(|| {
         let icon = HeaderIcon {
            message,
            owner,
            bounds: None,
         };
         let slot = self.next;
         self.next = (slot + 1) % HEADER_ICONS;
         if let Some(old) = self.list.get_mut(slot) {
            *old = icon;
         } else {
            self.list.push(icon);
         }
         slot
      });
      #[expect(clippy::cast_precision_loss, reason = "a slot is below 1024")]
      let hue = slot as f32 / HEADER_ICONS as f32;
      [hue, FILL_MARK[0], FILL_MARK[1], FILL_ALPHA]
   }

   /// Forgets where the icons in the header of `message` were, as it is drawn
   /// anew, maybe without them.
   fn redrawn(&mut self, message: u64) {
      for icon in &mut self.list {
         if icon.message == message {
            icon.bounds = None;
         }
      }
   }

   /// Notes where a quad filled with `color` is, if it is an icon's.
   fn painted(&mut self, color: [f32; 4], bounds: [f32; 4]) {
      if color[1..3] != FILL_MARK {
         return;
      }
      #[expect(
         clippy::cast_possible_truncation,
         clippy::cast_precision_loss,
         clippy::cast_sign_loss,
         reason = "the hue of a slot, and a cast out of range saturates"
      )]
      let slot = (color[0] * HEADER_ICONS as f32) as usize;
      if let Some(icon) = self.list.get_mut(slot) {
         icon.bounds = Some(bounds);
      }
   }

   /// Whose icon in the header of `message` is at `x`, `y`.
   fn at(&self, message: u64, (x, y): (f32, f32)) -> Option<u64> {
      self
         .list
         .iter()
         .find(|icon| {
            icon.message == message
               && icon.bounds.is_some_and(|[left, top, width, height]| {
                  (left..left + width).contains(&x) && (top..top + height).contains(&y)
               })
         })
         .map(|icon| icon.owner)
   }
}

thread_local! {
   static HEADER_DRAWN: RefCell<HeaderIcons> = RefCell::default();
}

/// Whether a wasm plugin asks about single clicks.
pub fn wasm_clicks() -> bool {
   WASM_CLICKS.load(Ordering::Acquire)
}

/// The fill that has a press on the icon wasm decorator `owner` drew in the
/// header of `message` reach its plugin, while one listens.
pub fn header_icon_fill(message: u64, owner: Option<u64>) -> Option<[f32; 4]> {
   let owner = owner.filter(|_| crate::elements::header_clicks())?;
   HEADER_DRAWN
      .try_with(|icons| icons.borrow_mut().fill(message, owner))
      .ok()
}

/// Notes a painted quad's fill and bounds for [`header_icon_fill`].
pub fn quad_painted(color: [f32; 4], bounds: [f32; 4]) {
   let _ = HEADER_DRAWN.try_with(|icons| icons.borrow_mut().painted(color, bounds));
}

/// Has a press on `div`, which wasm decorator `owner` drew on a message,
/// reach that decorator's plugin alone. The listener is zero-sized, so the
/// id rides in its data pointer, which GPUI never reads or frees.
pub fn listen_decoration(div: &mut crate::gpui::RawDiv, owner: Option<u64>) {
   if let Some(owner) = owner.filter(|_| wasm_clicks()) {
      modal::listen_mouse_down(div, owner as *mut u8, &DECORATION_PRESS_VTBL);
   }
}

/// Rust ABI like the `Fn::call` slot it fills, see `modal::scrim_press`.
unsafe fn decoration_press(
   data: *const u8,
   _event: *mut u8,
   phase: u8,
   hitbox: *const c_void,
   window: *const c_void,
   _app: *mut u8,
) {
   let _ = std::panic::catch_unwind(|| {
      if phase == modal::PHASE_BUBBLE && modal::hovered(hitbox, window) {
         PRESSED_DECORATION.set(Some(data as u64));
      }
   });
}

/// The message whose menu a double click pressed, and when: Discord builds a
/// menu again on each frame it draws, so it stays empty for a moment after.
static PRESSED: Mutex<Option<(u64, Instant)>> = Mutex::new(None);
const HIDE_FOR: Duration = Duration::from_secs(1);
static PENDING: Mutex<Option<Pending>> = Mutex::new(None);

struct Pending {
   message: u64,
   item:    String,
   at:      Instant,
   /// The window and app GPUI handed the click, which the menu item's
   /// handler gets.
   window:  usize,
   app:     usize,
}

/// A menu item to press, with the window and app to press it with.
pub struct Press {
   pub item:   String,
   pub window: *mut c_void,
   pub app:    *mut c_void,
}

static ROW_PRESS_VTBL: RcFnVtbl = RcFnVtbl::zst(row_press as *const c_void);

/// Whether JS plugins listen for double clicks and for single clicks.
pub fn set_active(double: bool, single: bool) {
   ACTIVE.store(double, Ordering::Release);
   CLICKS.store(single, Ordering::Release);
}

/// Whether a wasm plugin asks about double clicks.
pub fn set_wasm_active(active: bool) {
   WASM_ACTIVE.store(active, Ordering::Release);
}

/// Whether a wasm plugin asks about single clicks.
pub fn set_wasm_clicks(active: bool) {
   if WASM_CLICKS.swap(active, Ordering::AcqRel) != active {
      // The quad hook that finds header icons comes and goes with it.
      crate::mana_theme::request_apply();
   }
}

pub fn active() -> bool {
   [&ACTIVE, &CLICKS, &WASM_ACTIVE, &WASM_CLICKS]
      .iter()
      .any(|flag| flag.load(Ordering::Acquire))
      || crate::media_actions::active()
}

fn row_json(message: u64) -> String {
   crate::rows::json(message).map_or_else(
      || format!("{{\"id\":\"{message}\"}}"),
      |json| json.to_string(),
   )
}

/// Only a plain row click is broadcast to JS and wasm listeners.
fn clicked(message: u64, held: Option<HeldKeys>, decorator: Option<u64>) -> bool {
   let js = decorator.is_none()
      && CLICKS.load(Ordering::Acquire)
      && phoenix_runtime::engine()
         .is_some_and(|engine| crate::js::ui::row_click(&engine, message, held));
   let wasm = wasm_clicks()
      && phoenix_runtime::wasm_message_click(&row_json(message), decorator);
   js || wasm
}

/// The menu item a wasm plugin picks for a double click on `message`.
fn wasm_item(message: u64, modifiers: phoenix_runtime::TapModifiers) -> Option<String> {
   if !WASM_ACTIVE.load(Ordering::Acquire) {
      return None;
   }
   let item = match phoenix_runtime::wasm_double_tap(&row_json(message), Some(modifiers))? {
      Gesture::Reply => "reply",
      Gesture::Edit => "edit",
   };
   Some(item.to_owned())
}

/// Wraps the row `MessageRow::render` returned in `sret` in a div that
/// listens for presses on message `message`. The listener is zero-sized, so
/// the id rides in its data pointer, which GPUI never reads or frees.
pub fn wrap_row(sret: *mut RawAnyElement, message: u64) {
   // A row can lose its entire header. Keep old hits until the row is
   // rebuilt, then let the next paint supply only the bounds still visible.
   let _ = HEADER_DRAWN.try_with(|icons| icons.borrow_mut().redrawn(message));
   if !active() || message == 0 {
      return;
   }
   let Some(mut div) = gpui::v_stack(0.0) else {
      return;
   };
   // SAFETY: `sret` holds the rendered row, and gets it back or the wrapper.
   let mut row = unsafe { ptr::read(sret) };
   if !gpui::push_any(&mut div, &mut row) {
      // SAFETY: the row was not moved into the div.
      unsafe { ptr::write(sret, row) };
      return;
   }
   modal::listen_mouse_down(&mut div, message as *mut u8, &ROW_PRESS_VTBL);
   gpui::write_any(div, sret);
}

/// The menu item to press on `message`'s menu, when a double click asked for
/// one just now.
///
/// The builder's own arguments are no window, which crashed Discord when the
/// handler wrote to one, so the press carries the click's.
pub fn take_press(message: u64) -> Option<Press> {
   let mut pending = PENDING.lock().unwrap_or_else(PoisonError::into_inner);
   if pending
      .as_ref()
      .is_none_or(|held| held.message != message || held.at.elapsed() > PRESS_WINDOW)
   {
      return None;
   }
   pending.take().map(|held| {
      Press {
         item:   held.item,
         window: held.window as *mut c_void,
         app:    held.app as *mut c_void,
      }
   })
}

/// Notes that a double click pressed `message`'s menu.
pub fn pressed(message: u64) {
   *PRESSED.lock().unwrap_or_else(PoisonError::into_inner) = Some((message, Instant::now()));
}

/// Whether `message`'s menu was pressed just now, so it should draw nothing.
pub fn hidden(message: u64) -> bool {
   PRESSED
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .is_some_and(|(held, at)| held == message && at.elapsed() < HIDE_FOR)
}

/// Whether a press waits for a menu. An expired one stays until the next
/// double click replaces it, since `take_press` leaves it in place.
pub fn pending() -> bool {
   PENDING
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .as_ref()
      .is_some_and(|held| held.at.elapsed() <= PRESS_WINDOW)
}

/// The chat pane's Reply and Edit, run straight from a double click with the
/// pane the row was drawn in, as the menu's items run them.
pub mod pane {
   use std::{
      collections::HashMap,
      ffi::c_void,
      sync::{
         LazyLock,
         Mutex,
         OnceLock,
         PoisonError,
         atomic::{
            AtomicUsize,
            Ordering,
         },
      },
   };
   #[cfg(any(x86_desktop, target_os = "macos"))]
   use std::time::{
      Duration,
      Instant,
   };

   #[cfg(any(x86_desktop, target_os = "macos"))]
   use phoenix_runtime::{
      Gesture,
      UiRefusal,
   };
   use phoenix_sigs::locate::chat::PaneCommands;

   /// `WeakEntity<ChatPaneView>`: its id, ref counts and type.
   type Handle = [u8; HANDLE];
   const HANDLE: usize = 32;
   const TYPE_AT: usize = 16;
   /// How much of the list's frame to search for the pane's handle.
   const FRAME: usize = 0x1000;
   const MAX_ROWS: usize = 4096;
   /// Channels whose pane is kept, more than anyone has open.
   #[cfg(all(x86_desktop, any(windows, target_os = "linux")))]
   const MAX_CHANNELS: usize = 64;
   /// How far into a row's frame its pane's handle was last found.
   static HANDLE_AT: AtomicUsize = AtomicUsize::new(0);

   type CommandFn =
      unsafe extern "C" fn(*const Handle, *const *mut u8, *const u64, *const c_void) -> usize;

   static COMMANDS: OnceLock<PaneCommands> = OnceLock::new();
   /// The pane each drawn channel is in.
   #[cfg(all(x86_desktop, any(windows, target_os = "linux")))]
   static SHOWN: LazyLock<Mutex<HashMap<u64, Handle>>> =
      LazyLock::new(|| Mutex::new(HashMap::new()));
   /// The handler that opens the voice message recorder in a channel.
   #[cfg(all(x86_desktop, any(windows, target_os = "linux")))]
   static RECORD_VOICE: OnceLock<usize> = OnceLock::new();
   /// The pane each drawn message's row belongs to.
   static PANES: LazyLock<Mutex<HashMap<u64, Handle>>> =
      LazyLock::new(|| Mutex::new(HashMap::new()));
   /// A plugin's command waiting for the next input, since the handler needs
   /// the window and app that GPUI only passes to input listeners.
   #[cfg(any(x86_desktop, target_os = "macos"))]
   static QUEUED: Mutex<Option<Queued>> = Mutex::new(None);
   /// How long a queued command waits, so a mouse move long after the
   /// shortcut doesn't start a reply.
   #[cfg(any(x86_desktop, target_os = "macos"))]
   const QUEUED_FOR: Duration = Duration::from_secs(2);

   #[cfg(any(x86_desktop, target_os = "macos"))]
   struct Queued {
      command: Command,
      at:      Instant,
   }

   #[cfg(any(x86_desktop, target_os = "macos"))]
   #[derive(Clone, Copy)]
   enum Command {
      Gesture { message: u64, gesture: Gesture },
      #[cfg(all(x86_desktop, any(windows, target_os = "linux")))]
      RecordVoice { channel: u64 },
   }

   pub fn install(ix: &crate::located::LazyIndex<'_>) {
      match crate::located::PANE_COMMANDS.get(ix) {
         Ok(found) => {
            let _ = COMMANDS.set(found);
         },
         Err(err) => log::warn!("double click: {err}, replies and edits open the menu"),
      }
      #[cfg(all(x86_desktop, any(windows, target_os = "linux")))]
      match crate::located::RECORD_VOICE.get(ix) {
         Ok(found) => {
            let _ = RECORD_VOICE.set(found);
         },
         Err(err) => log::warn!("voice messages: {err}, plugins can't open the recorder"),
      }
   }

   /// Notes the pane drawing `message`'s row, from `frames`: arguments the row
   /// render is handed that point into its list's stack frame, which holds the
   /// pane's handle (0xe0 past the third argument on Windows, 0xb70 on Linux).
   /// Only a handle of the pane's own type counts, so a candidate that is no
   /// pointer at all finds nothing.
   pub fn note(message: u64, frames: &[usize]) {
      let Some(commands) = COMMANDS.get() else {
         return;
      };
      if message == 0 {
         return;
      }
      let found = |frame: usize| -> Option<Handle> {
         // Every row's frame has the handle in one place, so it is looked for
         // there first. A row drawn again can be in a new pane.
         let known = HANDLE_AT.load(Ordering::Relaxed);
         let there = phoenix_hook::x86::read_memory(frame + known, HANDLE)
            .filter(|bytes| bytes.get(TYPE_AT..HANDLE) == Some(&commands.pane_type[..]));
         if let Some(bytes) = there {
            return Handle::try_from(&bytes[..]).ok();
         }
         // A checked read, since how far the frame reaches is not known.
         let bytes = phoenix_hook::x86::read_memory(frame, FRAME)?;
         let at = bytes
            .windows(16)
            .position(|window| window == commands.pane_type)?
            .checked_sub(TYPE_AT)?;
         HANDLE_AT.store(at, Ordering::Relaxed);
         Handle::try_from(bytes.get(at..at + HANDLE)?).ok()
      };
      let Some(handle) = frames
         .iter()
         .filter(|&&frame| frame != 0)
         .find_map(|&frame| found(frame))
      else {
         // The pane of an earlier draw may be gone.
         PANES
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&message);
         return;
      };
      let mut panes = PANES.lock().unwrap_or_else(PoisonError::into_inner);
      if panes.len() >= MAX_ROWS && !panes.contains_key(&message) {
         panes.clear();
      }
      panes.insert(message, handle);
   }

   /// Queues `gesture` on `message` for the next input Discord's window
   /// dispatches, which [`run_queued`] runs it in.
   #[cfg(any(x86_desktop, target_os = "macos"))]
   pub fn queue(message: u64, gesture: Gesture) -> Result<(), UiRefusal> {
      if !crate::gpui_shortcuts::ready() || COMMANDS.get().is_none() {
         return Err(UiRefusal::NotFoundInThisBuild);
      }
      if !PANES
         .lock()
         .unwrap_or_else(PoisonError::into_inner)
         .contains_key(&message)
      {
         return Err(UiRefusal::Failed);
      }
      wait_for_input(Command::Gesture { message, gesture });
      Ok(())
   }

   /// Queues opening the voice message recorder in `channel` for the next
   /// input, as [`queue`] does a gesture.
   #[cfg(all(x86_desktop, any(windows, target_os = "linux")))]
   pub fn queue_voice(channel: u64) -> Result<(), UiRefusal> {
      if !crate::gpui_shortcuts::ready()
         || COMMANDS.get().is_none()
         || RECORD_VOICE.get().is_none()
      {
         return Err(UiRefusal::NotFoundInThisBuild);
      }
      if pane_of(channel).is_none() {
         return Err(UiRefusal::Failed);
      }
      wait_for_input(Command::RecordVoice { channel });
      Ok(())
   }

   #[cfg(any(x86_desktop, target_os = "macos"))]
   fn wait_for_input(command: Command) {
      *QUEUED.lock().unwrap_or_else(PoisonError::into_inner) = Some(Queued {
         command,
         at: Instant::now(),
      });
   }

   /// Notes that the pane which draws `message` shows `channel`.
   #[cfg(all(x86_desktop, any(windows, target_os = "linux")))]
   pub fn note_channel(message: u64, channel: u64) {
      if RECORD_VOICE.get().is_none() {
         return;
      }
      let pane = PANES
         .lock()
         .unwrap_or_else(PoisonError::into_inner)
         .get(&message)
         .copied();
      let Some(pane) = pane else {
         return;
      };
      let mut shown = SHOWN.lock().unwrap_or_else(PoisonError::into_inner);
      if shown.len() >= MAX_CHANNELS
         && !shown.contains_key(&channel)
         && let Some(other) = shown.keys().next().copied()
      {
         shown.remove(&other);
      }
      shown.insert(channel, pane);
   }

   /// The pane that last drew a message of `channel`.
   #[cfg(all(x86_desktop, any(windows, target_os = "linux")))]
   fn pane_of(channel: u64) -> Option<Handle> {
      SHOWN
         .lock()
         .unwrap_or_else(PoisonError::into_inner)
         .get(&channel)
         .copied()
   }

   /// Runs the queued command, from the input dispatch of `window` and `app`
   /// once it returns.
   #[cfg(any(x86_desktop, target_os = "macos"))]
   pub fn run_queued(window: *const c_void, app: *mut u8) {
      let queued = QUEUED.lock().unwrap_or_else(PoisonError::into_inner).take();
      let Some(queued) = queued.filter(|queued| queued.at.elapsed() <= QUEUED_FOR) else {
         return;
      };
      match queued.command {
         Command::Gesture { message, gesture } => {
            let item = match gesture {
               Gesture::Reply => "reply",
               Gesture::Edit => "edit",
            };
            if !run(item, message, window, app) {
               log::warn!("start gesture: {message} has no pane any more");
            }
         },
         #[cfg(all(x86_desktop, any(windows, target_os = "linux")))]
         Command::RecordVoice { channel } => {
            let (Some(&handler), Some(pane)) = (RECORD_VOICE.get(), pane_of(channel)) else {
               log::warn!("voice messages: {channel} has no pane any more");
               return;
            };
            call(handler, &pane, channel, window, app);
         },
      }
   }

   /// Runs `item` (`reply` or `edit`) on `message` in its row's pane, with the
   /// click's window and app. Whether it ran.
   pub fn run(item: &str, message: u64, window: *const c_void, app: *mut u8) -> bool {
      let Some(commands) = COMMANDS.get() else {
         return false;
      };
      let handler = match item {
         "reply" => commands.reply,
         "edit" => commands.edit,
         _ => return false,
      };
      let Some(handle) = PANES
         .lock()
         .unwrap_or_else(PoisonError::into_inner)
         .get(&message)
         .copied()
      else {
         return false;
      };
      call(handler, &handle, message, window, app);
      true
   }

   /// Calls a located menu item's `handler` with the message or channel `id`.
   fn call(handler: usize, pane: &Handle, id: u64, window: *const c_void, app: *mut u8) {
      // SAFETY: the handler the menu item calls, `(pane, &app, &id, window)`.
      // It upgrades the pane handle and does nothing once the pane is gone;
      // `pane` is a copy of the row's, which needs no count of its own while
      // the call holds its upgrade.
      unsafe {
         let handler = std::mem::transmute::<usize, CommandFn>(handler);
         handler(
            std::ptr::from_ref(pane),
            &raw const app,
            &raw const id,
            window,
         );
      }
   }
}

/// Rust ABI like the `Fn::call` slot it fills, see `modal::scrim_press`. The
/// capture phase reaches this wrapper before the row's own bubble listener,
/// which opens the menu on a right press.
unsafe fn row_press(
   data: *const u8,
   event: *mut u8,
   phase: u8,
   hitbox: *const c_void,
   window: *const c_void,
   app: *mut u8,
) {
   let _ = std::panic::catch_unwind(|| {
      // The buttons on a row's media answer in the bubble phase and learn
      // their message from the row noted here.
      if phase == modal::PHASE_CAPTURE && modal::hovered(hitbox, window) {
         crate::media_actions::note_row(data as u64, event.cast_const().cast());
      }
      // SAFETY: GPUI passes the live `MouseDownEvent`.
      let (count, button) = unsafe {
         (
            event.add(CLICK_COUNT).cast::<u64>().read_unaligned(),
            event.add(BUTTON).read(),
         )
      };
      if button != LEFT {
         return;
      }
      if count == 1 && phase == modal::PHASE_CAPTURE {
         // Capture reaches every row, including when the user clicked outside.
         PRESSED_ROW.set(None);
         PRESSED_DECORATION.set(None);
         return;
      }
      if !modal::hovered(hitbox, window) {
         return;
      }
      let message = data as u64;
      let row = (window as usize, message);
      if count == 1 && phase == modal::PHASE_BUBBLE {
         PRESSED_ROW.set(Some(row));
         let decorator = PRESSED_DECORATION.take().or_else(|| {
            if !crate::elements::header_clicks() {
               return None;
            }
            let at = press_position(event.cast_const().cast())?;
            HEADER_DRAWN.with_borrow(|icons| icons.at(message, at))
         });
         if clicked(message, Os::keys_held(), decorator) {
            // SAFETY: GPUI lends the live App to the listener.
            unsafe { modal::stop_propagation(app) };
         }
         return;
      }
      if count != 2 || phase != modal::PHASE_CAPTURE || PRESSED_ROW.take() != Some(row) {
         return;
      }
      let held = Os::keys_held();
      let modifiers = Os::tap_modifiers();
      let Some(item) = phoenix_runtime::engine()
         .and_then(|engine| crate::js::ui::double_tap(&engine, message, held))
         .or_else(|| wasm_item(message, modifiers))
      else {
         return;
      };
      if pane::run(&item, message, window, app) {
         // The chat pane focuses the message box on a press that bubbles up
         // to it, which would take focus straight back from the editor the
         // edit just opened. Discord's menu items run off the pane, so nothing
         // takes it there.
         // SAFETY: `app` is the live `&mut App` GPUI handed this listener.
         unsafe { modal::stop_propagation(app) };
         return;
      }
      *PENDING.lock().unwrap_or_else(PoisonError::into_inner) = Some(Pending {
         message,
         item,
         at: Instant::now(),
         window: window as usize,
         app: app as usize,
      });
      // SAFETY: the event GPUI hands every listener in turn, on this stack.
      unsafe { event.add(BUTTON).write(RIGHT) };
   });
}

#[cfg(test)]
mod tests {
   use super::{
      HEADER_ICONS,
      HeaderIcons,
   };

   #[test]
   fn rebuilding_a_row_without_decorators_forgets_its_header_hits() {
      let hit = |id| super::HEADER_DRAWN.with_borrow(|icons| icons.at(id, (5.0, 5.0)));
      super::HEADER_DRAWN.with_borrow_mut(|icons| {
         for id in [1, 2] {
            let fill = icons.fill(id, 7);
            icons.painted(fill, [0.0, 0.0, 16.0, 16.0]);
         }
      });
      assert_eq!(hit(1), Some(7));
      // Without a client there is no GPUI wrapper to build.
      super::wrap_row(std::ptr::null_mut(), 1);
      assert_eq!(hit(1), None);
      assert_eq!(hit(2), Some(7));
      super::HEADER_DRAWN.take();
   }

   #[test]
   fn a_press_finds_the_header_icon_painted_under_it() {
      let mut icons = HeaderIcons::default();
      let first = icons.fill(1, 7);
      let second = icons.fill(2, 7);
      let neighbor = icons.fill(1, 8);
      icons.painted(neighbor, [34.0, 10.0, 16.0, 16.0]);
      assert_eq!(icons.at(1, (36.0, 15.0)), Some(8));
      assert_eq!(icons.at(1, (15.0, 15.0)), None, "nothing is painted yet");
      icons.painted(first, [10.0, 10.0, 16.0, 16.0]);
      icons.painted(second, [10.0, 50.0, 16.0, 16.0]);
      icons.painted([first[0], 0.5, 0.5, 1.0], [0.0, 0.0, 900.0, 900.0]);
      assert_eq!(icons.at(1, (15.0, 15.0)), Some(7));
      assert_eq!(icons.at(1, (30.0, 15.0)), None, "beside the icon");
      assert_eq!(icons.at(2, (15.0, 15.0)), None, "another message's icon");
      assert_eq!(icons.fill(1, 7), first, "a header drawn again keeps its slot");
      icons.redrawn(1);
      assert_eq!(icons.at(1, (15.0, 15.0)), None, "drawn anew without the icon");
      assert_eq!(icons.at(2, (15.0, 55.0)), Some(7), "the other header stands");
      icons.painted(first, [10.0, 10.0, 16.0, 16.0]);
      assert_eq!(icons.at(1, (15.0, 15.0)), Some(7), "and with it again");

      for message in 0..HEADER_ICONS as u64 {
         icons.fill(100 + message, 7);
      }
      assert_eq!(icons.at(1, (15.0, 15.0)), None, "its slot went to another");
   }
}
