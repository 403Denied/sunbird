//! Runs of messages plugins fold into one row, for `ui.add-message-fold`.
//!
//! Discord folds blocked messages itself: one function says which group a
//! message is in, and the row a group gets is opened and closed by its first
//! message's id. So a plugin's messages become a group of their own there, and
//! only the row's text is the plugin's. The list keeps its rows until the
//! revision of the channel's messages moves on, so a changed fold moves it.

use std::{
   cell::{
      Cell,
      RefCell,
   },
   collections::{
      HashMap,
      HashSet,
   },
   ffi::c_void,
   mem::MaybeUninit,
   sync::{
      OnceLock,
      PoisonError,
      RwLock,
      atomic::{
         AtomicBool,
         AtomicU64,
         AtomicUsize,
         Ordering,
      },
   },
};

use phoenix_hook::image::Image;
use phoenix_runtime::{
   MessageFold,
   UiRefusal,
};
use phoenix_sigs::locate::folds::{
   Folds,
   NONE,
};

use crate::gpui::SharedString;

/// The kind Discord gives blocked messages, whose icon the row gets.
const BLOCKED: u8 = 1;

/// What the grouping function fills, only its kind for no group.
#[repr(C)]
struct Group {
   start: usize,
   first: u64,
   count: usize,
   kind:  u8,
}

#[repr(C)]
struct Label {
   icon: u16,
   text: SharedString,
}

type Message = *const u8;
type GroupFn = unsafe extern "C" fn(*mut Group, *const Message, usize, usize) -> *mut Group;
/// Preserve every trailing word, including unspecified bits of narrow integers.
type Word = MaybeUninit<usize>;
type RowFn = unsafe extern "C" fn(*mut c_void, *mut c_void, *const u8, Word, Word) -> *mut c_void;
type WideRowFn =
   unsafe extern "C" fn(*mut c_void, *mut c_void, *const u8, Word, Word, Word) -> *mut c_void;
type LabelFn = unsafe extern "C" fn(*mut Label, u8, usize, *const c_void, usize) -> *mut Label;

/// Two-register return (`RAX:RDX` on x86-64). Builds through 101321 return
/// only `list` in `RAX`; 101652+ returns `Option<&dyn Any>` as `(list, vtable)`
/// in `RAX:RDX`, with a null `list` for `None`. `owner` stays `MaybeUninit`
/// because single-pointer builds and `None` returns leave `RDX` unspecified.
#[repr(C)]
#[derive(Clone, Copy)]
struct Messages {
   list:  *mut u64,
   owner: std::mem::MaybeUninit<*const c_void>,
}

/// Forwarded as three register-sized `MaybeUninit<usize>` words with the Rust
/// ABI so 2-argument builds keep all 64 bits of their second pointer argument
/// intact (with an unspecified third register) while 3-argument builds
/// (`store`, `key`, `index`) keep all three arguments and the `RAX:RDX` return
/// pair intact on Windows and Linux x86-64.
type MessagesFn = unsafe fn(
   std::mem::MaybeUninit<usize>,
   std::mem::MaybeUninit<usize>,
   std::mem::MaybeUninit<usize>,
) -> Messages;

/// How many entries [`TOLD`] and [`NATIVE`] hold before they start over, which
/// costs a layout or a label until the next one.
const MAX_KEPT: usize = 4096;

/// Where a plugin's text takes the number of messages.
const COUNT: &str = "{count}";

struct Fold {
   own:      MessageFold,
   messages: HashSet<u64>,
}

static FOUND: OnceLock<Folds> = OnceLock::new();
static GROUP: OnceLock<GroupFn> = OnceLock::new();
static ROW: OnceLock<RowFn> = OnceLock::new();
static WIDE_ROW: OnceLock<WideRowFn> = OnceLock::new();
static LABEL: OnceLock<LabelFn> = OnceLock::new();
static MESSAGES: OnceLock<MessagesFn> = OnceLock::new();
static FOLDS: RwLock<Vec<Fold>> = RwLock::new(Vec::new());
/// Whether any message is folded, read for every message laid out.
static ACTIVE: AtomicBool = AtomicBool::new(false);
/// How many times the folds changed.
static CHANGES: AtomicU64 = AtomicU64::new(0);

thread_local! {
   /// The first message of the group whose row is being built.
   static DRAWN: Cell<Option<u64>> = const { Cell::new(None) };
   /// The changes each channel's messages were last told of, by address. One
   /// reused for another channel's costs a layout at most.
   static TOLD: RefCell<HashMap<usize, u64>> = RefCell::new(HashMap::new());
   /// The first messages of Discord's own groups, whose rows keep its text.
   static NATIVE: RefCell<HashSet<u64>> = RefCell::new(HashSet::new());
}

pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let found = match crate::located::FOLDS.get(ix) {
      Ok(found) => found,
      Err(err) => {
         log::warn!("message folds: {err}, plugins fold no messages");
         return;
      },
   };
   let found = FOUND.get_or_init(|| found);
   // SAFETY: runs from `prepare` before Discord's threads; the locator checked
   // each function's arguments against these types, and each detour waits for
   // its original before forwarding.
   let label = unsafe {
      crate::hook_call::<LabelFn>(
         image,
         found.label,
         label as *const () as usize,
         "folded messages' text",
      )
   };
   if let Some(label) = label {
      let _ = LABEL.set(label);
   }
   // SAFETY: use the exact number of words reported by the renderer.
   let row_installed = unsafe {
      if found.row_six {
         crate::hook::<WideRowFn>(
            image,
            found.row,
            wide_row as *const () as usize,
            "folded messages' row",
         )
         .is_some_and(|orig| WIDE_ROW.set(orig).is_ok())
      } else {
         crate::hook::<RowFn>(
            image,
            found.row,
            row as *const () as usize,
            "folded messages' row",
         )
         .is_some_and(|orig| ROW.set(orig).is_ok())
      }
   };
   if !row_installed {
      return;
   }
   for &site in &found.kept {
      // SAFETY: as above, every one of them calling the same function.
      if let Some(messages) = unsafe {
         crate::hook_call::<MessagesFn>(
            image,
            site,
            messages as *const () as usize,
            "channel's messages",
         )
      } {
         let _ = MESSAGES.set(messages);
      }
   }
   if LABEL.get().is_none() || MESSAGES.get().is_none() {
      return;
   }
   // SAFETY: as above.
   if let Some(group) = unsafe {
      crate::hook::<GroupFn>(
         image,
         found.group,
         group as *const () as usize,
         "message grouping",
      )
   } {
      let _ = GROUP.set(group);
      log::info!("message folds: hooked @ {:#x}", found.group);
   }
}

pub fn added(fold: MessageFold) -> Result<(), UiRefusal> {
   if GROUP.get().is_none() || crate::discord::host_allocator().1.is_none() {
      return Err(UiRefusal::NotFoundInThisBuild);
   }
   FOLDS
      .write()
      .unwrap_or_else(PoisonError::into_inner)
      .push(Fold {
         own:      fold,
         messages: HashSet::new(),
      });
   Ok(())
}

pub fn updated(id: u64, messages: Vec<u64>) {
   change(|folds| {
      if let Some(fold) = folds.iter_mut().find(|fold| fold.own.id == id) {
         fold.messages = messages.into_iter().collect();
      }
   });
}

pub fn removed(id: u64) {
   change(|folds| folds.retain(|fold| fold.own.id != id));
}

fn change(with: impl FnOnce(&mut Vec<Fold>)) {
   let mut folds = FOLDS.write().unwrap_or_else(PoisonError::into_inner);
   with(&mut folds);
   ACTIVE.store(
      folds.iter().any(|fold| !fold.messages.is_empty()),
      Ordering::Release,
   );
   drop(folds);
   CHANGES.fetch_add(1, Ordering::Release);
   crate::accessories::invalidate_discord_windows();
}

unsafe fn messages(
   arg0: std::mem::MaybeUninit<usize>,
   arg1: std::mem::MaybeUninit<usize>,
   arg2: std::mem::MaybeUninit<usize>,
) -> Messages {
   // SAFETY: forwards Discord's arguments.
   let messages = unsafe { (MESSAGES.wait())(arg0, arg1, arg2) };
   let changes = CHANGES.load(Ordering::Acquire);
   if changes > 0
      && !messages.list.is_null()
      && let Some(found) = FOUND.get()
      && TOLD.with_borrow_mut(|told| {
         if told.len() >= MAX_KEPT {
            told.clear();
         }
         told.insert(messages.list.addr(), changes)
      }) != Some(changes)
   {
      // SAFETY: Discord's own messages, whose revision the locator read off
      // this call, and which only this thread touches.
      unsafe {
         let revision = messages.list.byte_add(found.revision);
         revision.write_unaligned(revision.read_unaligned().wrapping_add(1));
      }
   }
   messages
}

unsafe extern "C" fn group(
   out: *mut Group,
   messages: *const Message,
   len: usize,
   index: usize,
) -> *mut Group {
   let original = *GROUP.wait();
   // SAFETY: forwards Discord's arguments.
   let ret = unsafe { original(out, messages, len, index) };
   if ACTIVE.load(Ordering::Acquire) && index < len {
      let _ = std::panic::catch_unwind(|| {
         // SAFETY: the original set the kind in Discord's slot, and the first
         // message of a group.
         let native = unsafe { ((*out).kind != NONE).then(|| (*out).first) };
         if let Some(first) = native {
            NATIVE.with_borrow_mut(|native| {
               if native.len() >= MAX_KEPT {
                  native.clear();
               }
               native.insert(first);
            });
            return;
         }
         // SAFETY: Discord's list of `len` live messages, at `index` of which
         // it just read.
         if let Some(found) = unsafe { folded(original, messages, len, index) } {
            NATIVE.with_borrow_mut(|native| native.remove(&found.first));
            // SAFETY: the slot holds a whole group, and nothing in it drops.
            unsafe { out.write(found) };
         }
      });
   }
   ret
}

/// The group of the message at `index` among those of one plugin's fold that
/// Discord has in none of its own.
///
/// # Safety
/// `messages` are `len` live messages and `index` is under `len`.
unsafe fn folded(
   original: GroupFn,
   messages: *const Message,
   len: usize,
   index: usize,
) -> Option<Group> {
   let found = FOUND.get()?;
   // SAFETY: `at` is under `len` in each call below, and the locator read both
   // fields off Discord's own code for these messages.
   let word = |at: usize, offset: usize| unsafe {
      (*messages.add(at))
         .add(offset)
         .cast::<u64>()
         .read_unaligned()
   };
   let id = word(index, found.id);
   let folds = FOLDS.read().unwrap_or_else(PoisonError::into_inner);
   // Of two folds with one message, the first has it.
   let owner = |id: u64| folds.iter().position(|fold| fold.messages.contains(&id));
   let fold = owner(id)?;
   let within = |at: usize| {
      let mut own = std::mem::MaybeUninit::<Group>::uninit();
      owner(word(at, found.id)) == Some(fold)
         // SAFETY: the original always sets the kind.
         && unsafe {
            original(own.as_mut_ptr(), messages, len, at);
            (&raw const (*own.as_ptr()).kind).read() == NONE
         }
   };
   let starts = |at: usize| word(at, found.start) != u64::MAX;
   let mut start = index;
   while start > 0 && !starts(start) && within(start - 1) {
      start -= 1;
   }
   let mut end = index + 1;
   while end < len && !starts(end) && within(end) {
      end += 1;
   }
   drop(folds);
   Some(Group {
      start,
      first: word(start, found.id),
      count: end - start,
      kind: BLOCKED,
   })
}

unsafe extern "C" fn row(
   a0: *mut c_void,
   a1: *mut c_void,
   gate: *const u8,
   a3: Word,
   a4: Word,
) -> *mut c_void {
   // SAFETY: the five-word renderer and its live group.
   unsafe { draw_row(gate, || ROW.wait()(a0, a1, gate, a3, a4)) }
}

unsafe extern "C" fn wide_row(
   a0: *mut c_void,
   a1: *mut c_void,
   gate: *const u8,
   a3: Word,
   a4: Word,
   a5: Word,
) -> *mut c_void {
   // SAFETY: the six-word renderer and its live group.
   unsafe { draw_row(gate, || WIDE_ROW.wait()(a0, a1, gate, a3, a4, a5)) }
}

unsafe fn draw_row(gate: *const u8, render: impl FnOnce() -> *mut c_void) -> *mut c_void {
   let first = ACTIVE
      .load(Ordering::Acquire)
      .then(|| FOUND.get())
      .flatten()
      .map(|found| {
         // SAFETY: the row's group, whose field the locator read off the row.
         unsafe { gate.add(found.first).cast::<u64>().read_unaligned() }
      });
   let outer = DRAWN.replace(first);
   let ret = render();
   DRAWN.set(outer);
   ret
}

unsafe extern "C" fn label(
   out: *mut Label,
   kind: u8,
   count: usize,
   authors: *const c_void,
   len: usize,
) -> *mut Label {
   // SAFETY: forwards Discord's arguments.
   let ret = unsafe { (LABEL.wait())(out, kind, count, authors, len) };
   let text = DRAWN.get().and_then(|first| {
      if NATIVE.with_borrow(|native| native.contains(&first)) {
         return None;
      }
      let folds = FOLDS.read().unwrap_or_else(PoisonError::into_inner);
      let fold = folds.iter().find(|fold| fold.messages.contains(&first))?;
      let text = if count == 1 {
         &fold.own.one
      } else {
         &fold.own.other
      };
      let text = text.replace(COUNT, &count.to_string());
      drop(folds);
      Some(text)
   });
   if let Some(text) = text {
      // SAFETY: the original just made the text, which nothing else holds.
      unsafe {
         let made = (&raw mut (*out).text).replace(SharedString::from_str(&text));
         release(&made);
      }
   }
   ret
}

/// Frees the text of a `SharedString` made by Discord.
///
/// # Safety
/// `text` is not used again.
unsafe fn release(text: &SharedString) {
   let (_, Some(dealloc)) = crate::discord::host_allocator() else {
      return;
   };
   if text.tag != SharedString::ARC {
      return;
   }
   let held = text.ptr.cast_mut();
   // SAFETY: an `Arc<str>` starts with its strong count, aligned as one, and
   // has the layout `SharedString::from_str` gives its own.
   unsafe {
      #[expect(clippy::cast_ptr_alignment, reason = "an `Arc` header is word aligned")]
      let strong = &*held.cast::<AtomicUsize>();
      if strong.fetch_sub(1, Ordering::AcqRel) == 1 {
         dealloc(held, (16 + text.len).next_multiple_of(8), 8);
      }
   }
}
