//! Message timestamps in a plugin's formats, for `appearance.set-timestamps`.
//!
//! Rows never format time while drawing: a builder fills the view both
//! headers draw with a header `String` and a tooltip `SmolStr`, which they
//! clone. A detour replaces the two once the builder returns, so `<t:..>`
//! timestamps in message text, formatted by the same code elsewhere, stay
//! Discord's.

use std::{
   sync::{
      Arc,
      Mutex,
      OnceLock,
      PoisonError,
      atomic::{
         AtomicUsize,
         Ordering,
         fence,
      },
   },
   time::{
      SystemTime,
      UNIX_EPOCH,
   },
};

use phoenix_hook::image::Image;
use phoenix_runtime::{
   markup::local_offset,
   timestamps::Timestamps,
};
use phoenix_sigs::locate::message::{
   self,
   MessageTimes,
};

use crate::gpui::SharedString;

/// `fn(view: sret, row, ..)`, nine words on every build the locator passes
/// ([`message::TIME_ARGS`]), the slot first.
type BuildFn =
   unsafe extern "C" fn(*mut u8, usize, usize, usize, usize, usize, usize, usize, usize) -> *mut u8;

static ORIGINAL: OnceLock<(BuildFn, MessageTimes)> = OnceLock::new();
/// The formats showing and the id of the look that set them.
static FORMATS: Mutex<Option<(u64, Arc<Timestamps>)>> = Mutex::new(None);

/// Milliseconds from the Unix epoch to Discord's, where snowflakes count from.
const DISCORD_EPOCH: u64 = 1_420_070_400_000;

/// Hooks the builder from [`crate::prepare`].
pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   const WHAT: &str = "timestamps: builder hook failed";
   let found = crate::located::get("message::message_times", || {
      let row = crate::located::MESSAGE_ROW.get(ix)?;
      let body = crate::located::get("message::message_body", || {
         message::message_body(ix, row.func)
      })?;
      message::message_times(ix, &row, &body)
   });
   let found = match found {
      Ok(found) => found,
      Err(err) => {
         log::warn!("timestamps: {err}, Discord's stay");
         return;
      },
   };
   let detour = build as *const () as usize;
   // SAFETY: runs before Discord's threads, and `build` takes and forwards
   // every word the builder reads, the slot first (moved from `x8` and with
   // `x7` passed on the stack on arm64).
   #[cfg(arm64_desktop)]
   let original =
      unsafe { crate::typed::<BuildFn>(image.hook_sret_entry_full(found.func, detour), WHAT) };
   // SAFETY: as above.
   #[cfg(not(arm64_desktop))]
   let original = unsafe { crate::hook::<BuildFn>(image, found.func, detour, WHAT) };
   if let Some(original) = original {
      let _ = ORIGINAL.set((original, found));
      log::info!(
         "timestamps: hooked the message view builder @ {:#x}",
         found.func
      );
   }
}

/// Shows `formats` for the look `id` until [`release`] or a newer set.
pub fn set(id: u64, formats: Timestamps) -> bool {
   // The header's `String` comes from Discord's allocator and the tooltip's
   // `Arc<str>` from GPUI's, and the old ones go back through `dealloc`.
   if ORIGINAL.get().is_none()
      || crate::gpui::alloc_or_oom_addr().is_none()
      || !matches!(crate::discord::host_allocator(), (Some(_), Some(_)))
   {
      return false;
   }
   *FORMATS.lock().unwrap_or_else(PoisonError::into_inner) = Some((id, Arc::new(formats)));
   crate::accessories::redraw();
   true
}

/// Brings Discord's timestamps back if the look `id` set the ones showing.
pub fn release(id: u64) {
   let mut formats = FORMATS.lock().unwrap_or_else(PoisonError::into_inner);
   if formats.as_ref().is_some_and(|(owner, _)| *owner == id) {
      *formats = None;
      drop(formats);
      crate::accessories::redraw();
   }
}

unsafe extern "C" fn build(
   view: *mut u8,
   a0: usize,
   a1: usize,
   a2: usize,
   a3: usize,
   a4: usize,
   a5: usize,
   a6: usize,
   a7: usize,
) -> *mut u8 {
   // The jump is written just before `ORIGINAL` is set, all before Discord
   // runs.
   let (original, found) = *ORIGINAL.wait();
   // SAFETY: the trampoline runs the builder with Discord's own arguments.
   let returned = unsafe { original(view, a0, a1, a2, a3, a4, a5, a6, a7) };
   let formats = FORMATS
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .as_ref()
      .map(|(_, formats)| Arc::clone(formats));
   if let Some(formats) = formats {
      // SAFETY: `view` is the view the builder just filled, laid out as
      // `found` says, which its caller reads only once this returns.
      unsafe { rewrite(view, &found, &formats) };
   }
   returned
}

/// Writes `formats` over the view's header and tooltip.
///
/// # Safety
///
/// `view` is a live view laid out as `found` says.
#[expect(
   clippy::cast_ptr_alignment,
   reason = "the view's fields are word aligned"
)]
unsafe fn rewrite(view: *mut u8, found: &MessageTimes, formats: &Timestamps) {
   /// Earliest plausible message timestamp (April 2015, before Discord launched).
   /// Guards against non-snowflake words (such as heap addresses) formatting as 1/1/15.
   const EARLIEST_SECS: i64 = 1_430_000_000;
   // SAFETY: the id is a `u64` field of the view.
   let id = unsafe { view.add(found.message_id).cast::<u64>().read_unaligned() };
   let now = SystemTime::now()
      .duration_since(UNIX_EPOCH)
      .ok()
      .and_then(|now| i64::try_from(now.as_secs()).ok());
   let (Some(now), Ok(secs)) = (
      now,
      i64::try_from(((id >> 22) + DISCORD_EPOCH) / 1000),
   ) else {
      return;
   };
   if secs < EARLIEST_SECS {
      return;
   }
   if let Some(text) = formats.header(secs, now, local_offset) {
      // SAFETY: the header is a `String` field of the view.
      unsafe { crate::builtins::replace_string(view.add(found.header), &text) };
   }
   let (Some(text), (_, Some(dealloc))) = (
      formats.tooltip(secs, local_offset),
      crate::discord::host_allocator(),
   ) else {
      return;
   };
   // `smol_str` lays a `SmolStr` out as GPUI's `SharedString`, tags included.
   // SAFETY: the tooltip is a `SmolStr` field of the view, which now owns the
   // new one, and the old one is dropped once.
   unsafe {
      let field = view.add(found.tooltip).cast::<SharedString>();
      let old = field.replace(SharedString::from_str(&text));
      drop_arc_str(&old, dealloc);
   }
}

/// Drops `old` the way `Arc<str>` does when it holds one.
///
/// # Safety
///
/// `old` was a live `SmolStr` of Discord's, dropped once.
#[expect(clippy::cast_ptr_alignment, reason = "an `ArcInner` is aligned to 8")]
unsafe fn drop_arc_str(old: &SharedString, dealloc: crate::discord::HostDeallocFn) {
   if old.tag != SharedString::ARC {
      return;
   }
   let inner = old.ptr.cast_mut();
   // SAFETY: a heap `SmolStr` points at its `ArcInner`, whose two counts lead.
   let (strong, weak) = unsafe {
      (
         &*inner.cast::<AtomicUsize>(),
         &*inner.add(8).cast::<AtomicUsize>(),
      )
   };
   if strong.fetch_sub(1, Ordering::Release) != 1 {
      return;
   }
   fence(Ordering::Acquire);
   if weak.fetch_sub(1, Ordering::Release) != 1 {
      return;
   }
   fence(Ordering::Acquire);
   // SAFETY: the last count is gone, and Discord's allocator gave `inner` out
   // with `ArcInner<str>`'s layout.
   unsafe { dealloc(inner, (16 + old.len).next_multiple_of(8), 8) };
}
