//! Edits run while the active window renders the selected channel's message
//! box.

use std::{
   cell::Cell,
   ffi::c_void,
   ptr,
   sync::{
      Mutex,
      OnceLock,
      PoisonError,
      atomic::{
         AtomicU64,
         AtomicUsize,
         Ordering,
      },
      mpsc,
   },
   thread::{
      self,
      ThreadId,
   },
   time::Duration,
};

use phoenix_hook::image::Image;
use phoenix_runtime::{
   Platform,
   UiRefusal,
};
use phoenix_sigs::locate::gpui::composer_input::{
   ComposerInput,
   Insert,
};

use crate::{
   Desktop,
   gpui::RawAnyElement,
   located,
};

thread_local! {
   pub(super) static FIELD_DRAWN: Cell<bool> = const { Cell::new(false) };
   /// Whether this thread is inside the message box's own render.
   static IN_FIELD: Cell<bool> = const { Cell::new(false) };
   /// Whether the bar drew its suggestion list, which takes Enter.
   #[cfg(any(x86_desktop, target_os = "macos"))]
   pub(super) static LIST_DRAWN: Cell<bool> = const { Cell::new(false) };
}

/// The message box render's arguments match the button row's: pane, channel,
/// one more, Window and Context, with the element returned through its slot.
type RenderFn = unsafe extern "C" fn(usize, usize, usize, usize, usize) -> RawAnyElement;

static INPUT: OnceLock<ComposerInput> = OnceLock::new();
static ORIG_FIELD: OnceLock<RenderFn> = OnceLock::new();
static UI_THREAD: OnceLock<ThreadId> = OnceLock::new();
static PENDING: Mutex<Vec<Request>> = Mutex::new(Vec::new());
static NEXT: AtomicU64 = AtomicU64::new(0);
/// The channel whose message box the active window drew last, 0 before one
/// is drawn. Linux and macOS read the store without its WAL, where the
/// `selected` row lags until Phoenix checkpoints.
static DRAWN: AtomicU64 = AtomicU64::new(0);
/// The pane that message box is in, by address.
static PANE: AtomicUsize = AtomicUsize::new(0);

struct Request {
   id:      u64,
   channel: u64,
   action:  Action,
}

enum Action {
   /// Answered only when the box may be taken for the account in front's.
   Read {
      front: Option<u64>,
      done:  mpsc::Sender<String>,
   },
   Insert {
      text:  String,
      focus: bool,
      done:  mpsc::Sender<()>,
   },
}

pub(super) fn install(image: &Image<'static>, ix: &located::LazyIndex<'_>) {
   let input = match located::COMPOSER_INPUT.get(ix) {
      Ok(input) => input,
      Err(err) => {
         log::warn!("composer insertion: {err}");
         return;
      },
   };
   if let Some(field) = input.field {
      // SAFETY: runs from `prepare` before Discord's threads, and the
      // locator checked the render's Window and Context slots.
      let Some(orig) = (unsafe {
         crate::hook::<RenderFn>(
            image,
            field,
            field_detour as *const () as usize,
            "composer insertion: message box hook failed",
         )
      }) else {
         return;
      };
      let _ = ORIG_FIELD.set(orig);
   }
   let _ = INPUT.set(input);
}

/// Whether the message box is drawn inside its own render, which the button
/// row's render then leaves to [`field_detour`].
pub(super) fn in_field() -> bool {
   IN_FIELD.get()
}

/// Whether the button row's render draws the message box with its channel.
pub(super) fn bar_draws_field() -> bool {
   INPUT.get().is_some_and(|input| input.field.is_none())
}

unsafe extern "C" fn field_detour(
   a0: usize,
   a1: usize,
   a2: usize,
   a3: usize,
   a4: usize,
) -> RawAnyElement {
   let orig = *ORIG_FIELD
      .get()
      .expect("the detour only runs once ORIG_FIELD is set");
   let in_field = IN_FIELD.replace(true);
   let previous_field = FIELD_DRAWN.replace(false);
   #[cfg(any(x86_desktop, target_os = "macos"))]
   let previous_list = LIST_DRAWN.replace(false);
   // SAFETY: forwards every argument to the render.
   let out = unsafe { orig(a0, a1, a2, a3, a4) };
   IN_FIELD.set(in_field);
   if FIELD_DRAWN.replace(previous_field) {
      // SAFETY: the render has released its child borrows. Its pane,
      // Window and Context stay live until this detour returns.
      unsafe { apply(a0, a1, a3, a4) };
   }
   #[cfg(any(x86_desktop, target_os = "macos"))]
   LIST_DRAWN.set(previous_list);
   out
}

pub fn insert(desktop: &Desktop, text: &str) -> Result<(), UiRefusal> {
   request(desktop, |done| {
      Action::Insert {
         text: text.to_owned(),
         focus: false,
         done,
      }
   })
}

pub fn text(desktop: &Desktop) -> Option<String> {
   let front = phoenix_runtime::account::current_user();
   request(desktop, |done| Action::Read { front, done }).ok()
}

pub fn located() -> bool {
   INPUT.get().is_some()
}

/// Inserts `text` into `channel`'s message box when it next draws and gives
/// the box the focus, for GPUI's own thread, which [`insert`] refuses since it
/// waits on that draw.
pub fn queue(channel: u64, text: &str) {
   enqueue(channel, Action::Insert {
      text:  text.to_owned(),
      focus: true,
      done:  mpsc::channel().0,
   });
}

/// Whether [`drawn_channel`] follows the open channel.
pub fn tracks_channel() -> bool {
   INPUT.get().is_some()
}

/// [`DRAWN`], once a message box was drawn.
pub fn drawn_channel() -> Option<u64> {
   Some(DRAWN.load(Ordering::Relaxed)).filter(|&channel| channel != 0)
}

/// [`PANE`], 0 before one was drawn. It may have closed since, so only
/// `read_memory` may follow it.
pub fn drawn_pane() -> usize {
   PANE.load(Ordering::Relaxed)
}

fn enqueue(channel: u64, action: Action) -> u64 {
   let id = NEXT.fetch_add(1, Ordering::Relaxed);
   PENDING
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .push(Request {
         id,
         channel,
         action,
      });
   super::buttons::invalidate_composers();
   id
}

fn request<T>(
   desktop: &Desktop,
   make: impl FnOnce(mpsc::Sender<T>) -> Action,
) -> Result<T, UiRefusal> {
   INPUT.get().ok_or(UiRefusal::NotFoundInThisBuild)?;
   if UI_THREAD
      .get()
      .is_none_or(|id| *id == thread::current().id())
   {
      return Err(UiRefusal::Failed);
   }
   let channel = desktop
      .here()
      .channel
      .and_then(|id| id.parse().ok())
      .ok_or(UiRefusal::Failed)?;
   let (done, reply) = mpsc::channel();
   let action = make(done);
   let inserting = matches!(action, Action::Insert { .. });
   let id = enqueue(channel, action);
   if let Ok(value) = reply.recv_timeout(Duration::from_secs(1)) {
      return Ok(value);
   }
   let mut pending = PENDING.lock().unwrap_or_else(PoisonError::into_inner);
   if let Some(index) = pending.iter().position(|request| request.id == id) {
      pending.remove(index);
   } else if inserting {
      // The render claimed this edit. A retry must never insert it twice.
      drop(pending);
      return reply.recv().map_err(|_| UiRefusal::Failed);
   }
   Err(UiRefusal::Failed)
}

/// The host borrows its String and synchronously copies the selected bytes.
#[repr(C)]
struct BorrowedString {
   capacity: usize,
   bytes:    *const u8,
   len:      usize,
}

type BorrowedInsert = unsafe extern "C" fn(*const u8, *mut c_void, *const BorrowedString);

/// The `&mut dyn FnMut` GPUI's entity update calls with the leased state:
/// the `&str` to insert, which the callback takes, the entity, and the flag
/// it sets once it ran.
#[repr(C)]
struct InsertClosure {
   text:   *mut [usize; 2],
   entity: *const u8,
   ran:    *mut bool,
}

type Update = unsafe extern "C" fn(
   *mut c_void,
   *const u8,
   *const u8,
   usize,
   *mut InsertClosure,
   *const c_void,
);

/// Inserts `text` into the editor `entity` the way the located `insert` does.
///
/// # Safety
///
/// `entity` and `app` are live, on GPUI's thread, with no lease on the
/// entity held.
unsafe fn insert_text(insert: Insert, entity: *const u8, app: *mut c_void, text: &str) -> bool {
   match insert {
      Insert::Borrowed(insert) => {
         let string = BorrowedString {
            capacity: text.len(),
            bytes:    text.as_ptr(),
            len:      text.len(),
         };
         // SAFETY: the located helper borrows the buffer for this call,
         // updates the editor through GPUI and drops its own Context before
         // returning.
         unsafe {
            std::mem::transmute::<usize, BorrowedInsert>(insert)(entity, app, &raw const string);
         }
         true
      },
      Insert::Update {
         update,
         name,
         name_len,
         vtable,
      } => {
         let mut words = [text.as_ptr() as usize, text.len()];
         let mut ran = false;
         let mut closure = InsertClosure {
            text: &raw mut words,
            entity,
            ran: &raw mut ran,
         };
         // SAFETY: the locator checked that the callback behind `vtable`
         // only inserts the closure's `&str`, clones the entity and sets the
         // flag. `name` is the state's type name the update reports panics
         // with.
         unsafe {
            std::mem::transmute::<usize, Update>(update)(
               app,
               entity,
               ptr::with_exposed_provenance(name),
               name_len,
               &raw mut closure,
               ptr::with_exposed_provenance(vtable),
            );
         }
         ran
      },
   }
}

/// # Safety
///
/// Called after the message box was drawn, with this render's pane, channel,
/// Window and Context still live on GPUI's thread.
pub(super) unsafe fn apply(pane: usize, channel: usize, window: usize, cx: usize) {
   let Some(input) = INPUT.get() else { return };
   UI_THREAD.get_or_init(|| thread::current().id());
   let window = ptr::with_exposed_provenance::<*const usize>(window);
   // SAFETY: the located Rc is owned by the live Window. Its two reference
   // counts precede the activation byte, read on the only thread that sets it.
   let active = unsafe {
      let cell = window.byte_add(input.active).read();
      cell.add(2).cast::<u8>().read()
   };
   if active != 1 {
      return;
   }
   DRAWN.store(channel as u64, Ordering::Relaxed);
   PANE.store(pane, Ordering::Relaxed);
   let pane = ptr::with_exposed_provenance::<u8>(pane);
   #[cfg(any(x86_desktop, target_os = "macos"))]
   crate::ctrl_enter::message_box_drawn(
      // SAFETY: the pane owns its editor `Entity`, which opens with its id.
      unsafe { pane.add(input.editor).cast::<u64>().read_unaligned() },
      LIST_DRAWN.get(),
   );
   let requests: Vec<_> = PENDING
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .extract_if(.., |request| {
         request.channel == channel as u64
            && match &request.action {
               Action::Read { front, .. } => crate::clients::reads_as(pane.addr(), *front),
               Action::Insert { .. } => true,
            }
      })
      .map(|request| request.action)
      .collect();
   if requests.is_empty() {
      return;
   }
   let cx = ptr::with_exposed_provenance::<*mut c_void>(cx);
   // SAFETY: the pane owns this editor entity. Its render has returned and
   // released its child leases. The Context still borrows the App.
   let (editor, app) = unsafe { (pane.add(input.editor), cx.read()) };
   // Read once before any edits scheduled for the same draw.
   let text = requests
      .iter()
      .any(|op| matches!(op, Action::Read { .. }))
      .then(|| {
         // SAFETY: the pane still owns this unleased editor on GPUI's thread.
         unsafe { crate::modal::editor_text(app, editor) }
      })
      .flatten();
   let mut focus = false;
   for action in requests {
      match action {
         Action::Read { done, .. } => {
            if let Some(text) = &text {
               let _ = done.send(text.clone());
            }
         },
         Action::Insert {
            text,
            focus: take_focus,
            done,
         } => {
            // SAFETY: as above, on GPUI's thread.
            if unsafe { insert_text(input.insert, editor, app, &text) } {
               focus |= take_focus;
               let _ = done.send(());
            }
         },
      }
   }
   #[cfg(any(x86_desktop, target_os = "macos"))]
   if focus {
      // SAFETY: the live Window this render draws into, on GPUI's thread, and
      // the pane's editor `Entity`, which opens with its id.
      unsafe {
         crate::ctrl_enter::focus(
            window.cast_mut().cast::<u8>(),
            editor.cast::<u64>().read_unaligned(),
         );
      }
   }
   // Linux arm64 has no rich text focus to give.
   #[cfg(not(any(x86_desktop, target_os = "macos")))]
   let _ = focus;
}
