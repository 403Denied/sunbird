//! `READY`, which Phoenix's session parses itself and never passes through the
//! registry. Plugin hooks rewrite its JSON where the session's handler first
//! reads it from the gateway frame, as Android does from the host's `@ws`
//! events.
//!
//! The frame's text accessors answer with the rewritten JSON from then on,
//! since Phoenix reads the text through them again after the parse (to hydrate
//! guilds from the spans the parse recorded in it, and to check that the parse
//! read that same text), and a rewrite only some of those reads see sends the
//! gateway into a reconnect loop.
//!
//! `READY_SUPPLEMENTAL` passes the registry by too, so its parse is hooked to
//! read the friend presences in it and run plugin `after` hooks on it.

use std::{
   cell::Cell,
   hash::{
      DefaultHasher,
      Hasher,
   },
   sync::{
      Mutex,
      OnceLock,
      PoisonError,
   },
};

use phoenix_hook::image::Image;
use phoenix_runtime::gateway;
use phoenix_sigs::locate::ready;

/// The session's READY handler, a future's poll `fn(out, self, cx) -> out`.
type HandlerFn = unsafe extern "C" fn(*mut u8, usize, usize, usize) -> *mut u8;
/// `serde_json::from_slice::<ReadySupplemental>`, `fn(out, ptr, len) -> out`.
type SupplementalFn = unsafe extern "C" fn(*mut u8, *const u8, usize) -> *mut u8;
/// Both text accessors borrow one frame and return a Rust string slice
/// in registers on Win64 and System V alike.
type SourceFn = unsafe fn(*const u8) -> (*const u8, usize);

/// Largest READY rewritten. Above it Phoenix streams READY in entries, which
/// no rewrite has been tried on.
const TEXT_MAX: usize = 2 * 1024 * 1024;
/// How many rewritten READYs stay alive, so a hydration of the previous one
/// still reading its JSON never reads freed memory.
const KEPT: usize = 2;

static HANDLER: OnceLock<HandlerFn> = OnceLock::new();
static SUPPLEMENTAL: OnceLock<SupplementalFn> = OnceLock::new();
static SOURCE: OnceLock<SourceFn> = OnceLock::new();
static DISPATCH: OnceLock<SourceFn> = OnceLock::new();
/// The last rewritten READYs, newest last.
static REWRITTEN: Mutex<Vec<Rewrite>> = Mutex::new(Vec::new());
/// The last READY text plugin hooks saw, so the handler's later reads of the
/// same frame don't run them again when they kept it as it was.
static SEEN: Mutex<Option<Text>> = Mutex::new(None);

thread_local! {
   /// Whether this thread is inside the READY handler, whose frame reads are
   /// READY's.
   static IN_HANDLER: Cell<bool> = const { Cell::new(false) };
}

/// A reused buffer can keep its length and both ends while changing a
/// field in the middle. Fingerprint the whole slice without retaining it.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Text {
   at:          (usize, usize),
   fingerprint: u64,
}

impl Text {
   fn of(text: &[u8]) -> Self {
      let mut hasher = DefaultHasher::new();
      hasher.write(text);
      Self {
         at:          (text.as_ptr() as usize, text.len()),
         fingerprint: hasher.finish(),
      }
   }
}

/// A READY's rewritten JSON and the original text its frame still holds.
struct Rewrite {
   from: Text,
   json: String,
}

/// Hooks the session's READY handler and the frame text accessor it reads
/// READY through from [`crate::prepare`], once the registry is read and before
/// Discord's threads run.
pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   install_supplemental(image, ix);
   let found = crate::located::get("ready::ready_source", || {
      let handler = gateway::original_handler("READY").ok_or("no READY handler")?;
      let parse = ready::ready_parse(ix, handler)?;
      ready::ready_source(ix, &parse)
   });
   let source = match found {
      Ok(source) => source,
      Err(err) => {
         log::warn!("ready: {err}, READY hooks stay off");
         return;
      },
   };
   // Install the later read first. Until the poll is hooked there are no
   // replacements to return, even if a subsequent install fails.
   if let Some(dispatch) = source.dispatch {
      // SAFETY: before Discord starts, both accessors take one reference
      // and return a Rust string slice in the same registers.
      let Some(original) = (unsafe {
         crate::hook::<SourceFn>(
            image,
            dispatch,
            dispatch_text as *const () as usize,
            "ready",
         )
      }) else {
         return;
      };
      let _ = DISPATCH.set(original);
   }
   // SAFETY: runs before Discord's threads, and the detour has the accessor's
   // Rust ABI.
   let Some(original) = (unsafe {
      crate::hook::<SourceFn>(
         image,
         source.text,
         source_text as *const () as usize,
         "ready",
      )
   }) else {
      return;
   };
   let _ = SOURCE.set(original);
   // SAFETY: as above, for the handler's ABI with its return slot first, and
   // the detour passes on every argument register the poll may read.
   if let Some(original) = unsafe {
      crate::hook_sret::<HandlerFn>(
         image,
         source.handler,
         handler_ready as *const () as usize,
         "ready",
      )
   } {
      let _ = HANDLER.set(original);
      log::info!(
         "ready: hooked the handler @ {:#x} and the frame text @ {:#x}",
         source.handler,
         source.text
      );
   }
}

/// The JSON standing in for the frame text at `ptr`, if it was rewritten.
fn swapped(ptr: *const u8, len: usize) -> Option<(*const u8, usize)> {
   REWRITTEN
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .iter()
      .rev()
      .find(|rewrite| {
         // SAFETY: Phoenix's accessor just returned this text from a live
         // frame.
         rewrite.from.at == (ptr as usize, len)
            && rewrite.from == Text::of(unsafe { std::slice::from_raw_parts(ptr, len) })
      })
      .map(|rewrite| (rewrite.json.as_ptr(), rewrite.json.len()))
}

/// Runs plugin hooks on READY's text at `ptr` once, and keeps their JSON for
/// every later read of its frame.
fn rewrite(ptr: *const u8, len: usize) -> Option<(*const u8, usize)> {
   let event = gateway::event("READY")?;
   if ptr.is_null() || !gateway::listened(event) {
      return None;
   }
   // SAFETY: Phoenix's accessor just returned this text from a live frame.
   let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
   let text = Text::of(bytes);
   {
      let mut seen = SEEN.lock().unwrap_or_else(PoisonError::into_inner);
      if seen.as_ref() == Some(&text) {
         return None;
      }
      *seen = Some(text);
   }
   let original = std::str::from_utf8(bytes).ok()?;
   if len > TEXT_MAX {
      log::warn!("ready: READY of {} KB passes unrewritten", len / 1024);
      gateway::observe(event, original);
      return None;
   }
   let json = gateway::intercept(event, original)?;
   log::info!("ready: READY rewritten ({} KB)", len / 1024);
   let at = (json.as_ptr(), json.len());
   let mut kept = REWRITTEN.lock().unwrap_or_else(PoisonError::into_inner);
   kept.push(Rewrite { from: text, json });
   let stale = kept.len().saturating_sub(KEPT);
   kept.drain(..stale);
   drop(kept);
   Some(at)
}

extern "C" fn handler_ready(out: *mut u8, this: usize, cx: usize, rest: usize) -> *mut u8 {
   // The jump is written just before `HANDLER` is set, all before Discord
   // runs.
   let original = *HANDLER.wait();
   let outer = IN_HANDLER.replace(true);
   // SAFETY: the trampoline runs the original poll with Phoenix's arguments.
   let polled = unsafe { original(out, this, cx, rest) };
   IN_HANDLER.set(outer);
   polled
}

/// Phoenix's read of a gateway frame's text, answering with the rewritten JSON
/// for READY's frame.
unsafe fn source_text(frame: *const u8) -> (*const u8, usize) {
   // The jump is written just before `SOURCE` is set, all before Discord runs.
   let original = *SOURCE.wait();
   // SAFETY: the trampoline runs the original accessor on Phoenix's frame.
   let (ptr, len) = unsafe { original(frame) };
   swapped(ptr, len)
      .or_else(|| IN_HANDLER.get().then(|| rewrite(ptr, len)).flatten())
      .unwrap_or((ptr, len))
}

/// Dispatch can read other events too. Only substitute an existing READY
/// replacement, never start a plugin callback from here.
unsafe fn dispatch_text(frame: *const u8) -> (*const u8, usize) {
   let original = *DISPATCH.wait();
   // SAFETY: the trampoline receives the same live frame as the accessor.
   let (ptr, len) = unsafe { original(frame) };
   swapped(ptr, len).unwrap_or((ptr, len))
}

#[test]
fn dispatch_reuses_only_the_frame_that_was_rewritten() {
   const LEN: usize = 135;
   fn original(frame: *const u8) -> (*const u8, usize) {
      (frame, LEN)
   }

   SOURCE.set(original).unwrap();
   DISPATCH.set(original).unwrap();
   let mut frame = [b' '; LEN];
   frame[64..71].copy_from_slice(br#"{"v":1}"#);
   let json = String::from(r#"{"v":22}"#);
   let replacement = (json.as_ptr(), json.len());
   REWRITTEN.lock().unwrap().push(Rewrite {
      from: Text::of(&frame),
      json,
   });
   // SAFETY: both mock accessors borrow this live LEN-byte array.
   unsafe {
      assert_eq!(source_text(frame.as_ptr()), replacement);
      assert_eq!(dispatch_text(frame.as_ptr()), replacement);
      frame[69] = b'3';
      assert_eq!(source_text(frame.as_ptr()), (frame.as_ptr(), frame.len()));
      assert_eq!(dispatch_text(frame.as_ptr()), (frame.as_ptr(), frame.len()));
   }
   REWRITTEN.lock().unwrap().clear();
}

/// Hooks `READY_SUPPLEMENTAL`'s parse, which the session runs on the gateway
/// frame past the registry, for the friend presences in it.
fn install_supplemental(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let found = crate::located::get("ready::supplemental_text", || {
      let handler =
         gateway::original_handler("READY_SUPPLEMENTAL").ok_or("no READY_SUPPLEMENTAL handler")?;
      ready::supplemental_text(ix, handler)
   });
   let parse = match found {
      Ok(parse) => parse,
      Err(err) => {
         log::warn!("ready: {err}, friend presences stay unknown");
         return;
      },
   };
   // SAFETY: runs before Discord's threads, and the detour has the parse's ABI
   // with its return slot first.
   if let Some(original) = unsafe {
      crate::hook_sret::<SupplementalFn>(
         image,
         parse,
         supplemental_parse as *const () as usize,
         "ready supplemental",
      )
   } {
      let _ = SUPPLEMENTAL.set(original);
      log::info!("ready: hooked READY_SUPPLEMENTAL's parse @ {parse:#x}");
   }
}

extern "C" fn supplemental_parse(out: *mut u8, ptr: *const u8, len: usize) -> *mut u8 {
   // The jump is written just before `SUPPLEMENTAL` is set, all before Discord
   // runs.
   let original = *SUPPLEMENTAL.wait();
   if !ptr.is_null() {
      // SAFETY: the parse borrows `len` bytes of text at `ptr` for its call.
      let text = unsafe { std::slice::from_raw_parts(ptr, len) };
      if let Ok(json) = std::str::from_utf8(text) {
         phoenix_runtime::presence::ready_supplemental(json);
         if let Some(event) = gateway::event("READY_SUPPLEMENTAL") {
            gateway::observe(event, json);
         }
      }
   }
   // SAFETY: the trampoline runs the original parse with Phoenix's arguments.
   unsafe { original(out, ptr, len) }
}
