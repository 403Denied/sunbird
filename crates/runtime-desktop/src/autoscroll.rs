//! Middle-click autoscroll, for the `middle-click-autoscroll` tweak.
//!
//! A middle press that nothing in Discord takes anchors a scroll: each frame
//! after it, the box under the anchor scrolls toward the pointer, faster the
//! further the pointer is from the anchor. Releasing the button after moving
//! past the dead zone stops it, as does any press, wheel turn or key after a
//! plain click, which is how Chromium and Firefox behave.
//!
//! The frames come from GPUI's next-frame queue, which runs before a frame
//! draws with the window and app it hands input to: GPUI's own touch momentum
//! scrolls from there too. Each frame queues `request_animation_frame`'s
//! closure ([`phoenix_sigs::locate::gpui::next_frame`]) for an entity no view
//! has, and the closure's detour dispatches a pixel scroll at the anchor in
//! place of notifying it.

use std::{
   ffi::c_void,
   sync::{
      Mutex,
      OnceLock,
      PoisonError,
      atomic::{
         AtomicBool,
         AtomicU8,
         Ordering,
      },
   },
   time::{
      Duration,
      Instant,
   },
};

use phoenix_hook::image::Image;
use phoenix_sigs::locate::gpui::{
   NextFrame,
   POINTER_INPUT,
};

use crate::gpui_shortcuts::Dispatch;

/// `fn(&Window, generation, idx)`.
type ScheduleFn = unsafe extern "C" fn(*mut c_void, u32, u32);
/// `call_once(*mut closure, &mut Window, &mut App)`.
type CallOnceFn = unsafe extern "C" fn(*mut u8, *mut c_void, *mut c_void);

/// The entity our frames name. Slot map versions start at 1, so no entity has
/// generation 0.
const TICK: (u32, u32) = (0, 0x5342_5244);

/// How far the pointer moves from the anchor before anything scrolls, in px.
const DEAD_ZONE: f32 = 12.0;
/// Scroll speed in px per second for `d` px past the dead zone:
/// `SCALE * d^POWER`, at most `FASTEST`.
const SCALE: f32 = 4.0;
const POWER: f32 = 1.25;
const FASTEST: f32 = 8000.0;
/// The longest step a late frame takes, so a stall does not jump.
const LONGEST_STEP: f32 = 0.05;
/// Bytes enough for any `PlatformInput`.
const EVENT_BYTES: usize = 0x100;

struct Hooked {
   schedule:  ScheduleFn,
   call_once: CallOnceFn,
}

static HOOKED: OnceLock<Hooked> = OnceLock::new();
static DISPATCH: OnceLock<Dispatch> = OnceLock::new();
static ON: AtomicBool = AtomicBool::new(false);
static HOLDERS: Mutex<usize> = Mutex::new(0);

/// One scroll from the press that anchors it to the input that ends it.
struct Scroll {
   window:  usize,
   anchor:  [f32; 2],
   pointer: [f32; 2],
   /// The middle button is still down from the press that started it.
   held:    bool,
   /// The pointer left the dead zone while the button was held, so letting go
   /// of it stops.
   dragged: bool,
   stepped: Instant,
}

static SCROLL: Mutex<Option<Scroll>> = Mutex::new(None);

/// Each window runs only its own callbacks. A canceled scroll can still have
/// a frame pending when the user starts scrolling in another window.
static QUEUED: Mutex<PendingFrames> = Mutex::new(PendingFrames(Vec::new()));

struct PendingFrames(Vec<(usize, Instant)>);

const QUEUE_LAPSE: Duration = Duration::from_millis(500);

impl PendingFrames {
   fn reserve(&mut self, window: usize, now: Instant) -> bool {
      // A closed window drops its queue without running the callback.
      self
         .0
         .retain(|&(_, at)| now.duration_since(at) < QUEUE_LAPSE);
      if self.0.iter().any(|&(owner, _)| owner == window) {
         return false;
      }
      self.0.push((window, now));
      true
   }

   fn ran(&mut self, window: usize) {
      self.0.retain(|&(owner, _)| owner != window);
   }
}

fn queued() -> std::sync::MutexGuard<'static, PendingFrames> {
   QUEUED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The button whose press ended a scroll, so its release goes nowhere either.
/// `u8::MAX` for none.
static SWALLOW_UP: AtomicU8 = AtomicU8::new(u8::MAX);

fn scroll() -> std::sync::MutexGuard<'static, Option<Scroll>> {
   SCROLL.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Hooks the next-frame closure from [`crate::prepare`], before Discord runs.
/// Takes the input dispatcher's original from `gpui_shortcuts`, which hooks it.
pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let Some(dispatch) = crate::gpui_shortcuts::original() else {
      log::warn!("autoscroll: GPUI's input dispatcher is not hooked");
      return;
   };
   let found: NextFrame = match crate::located::NEXT_FRAME.get(ix) {
      Ok(found) => found,
      Err(err) => {
         log::warn!("autoscroll: {err}");
         return;
      },
   };
   // SAFETY: installed before Discord runs, and the detour has the closure's
   // `call_once` ABI, which the locator traced to `App::notify`.
   let Some(call_once) = (unsafe {
      crate::hook::<CallOnceFn>(
         image,
         found.call_once,
         call_once_detour as *const () as usize,
         "autoscroll",
      )
   }) else {
      return;
   };
   let _ = DISPATCH.set(dispatch);
   let _ = HOOKED.set(Hooked {
      // SAFETY: the locator checked `schedule` boxes this closure from a
      // window and an entity's two halves.
      schedule: unsafe { std::mem::transmute::<usize, ScheduleFn>(found.schedule) },
      call_once,
   });
   log::info!("autoscroll: hooked next frame @ {:#x}", found.call_once);
}

/// Takes a hold, on from the next middle press. False where this build's
/// next-frame closure or input dispatcher was not found.
pub fn acquire() -> bool {
   if HOOKED.get().is_none() || DISPATCH.get().is_none() {
      return false;
   }
   let mut holders = HOLDERS.lock().unwrap_or_else(PoisonError::into_inner);
   *holders += 1;
   ON.store(true, Ordering::Release);
   drop(holders);
   true
}

/// Drops a hold [`acquire`] took; a scroll running stops on its next frame.
pub fn release() {
   let mut holders = HOLDERS.lock().unwrap_or_else(PoisonError::into_inner);
   *holders = holders.saturating_sub(1);
   if *holders == 0 {
      ON.store(false, Ordering::Release);
   }
   drop(holders);
}

/// Reads the `T` at `at` in the event.
///
/// # Safety
///
/// `event` is a live `PlatformInput` of the variant whose field `at` is.
const unsafe fn read<T: Copy>(event: *const u8, at: usize) -> T {
   // SAFETY: forwarded from the caller.
   unsafe { event.add(at).cast::<T>().read_unaligned() }
}

/// Sees one input before GPUI does. Returns what to answer the platform with
/// when it handled the input itself, having forwarded or dropped it, and
/// `None` to leave it to the caller.
///
/// # Safety
///
/// The dispatcher's live window, owned input and app, on the UI thread.
pub unsafe fn input(
   window: *mut c_void,
   event: *mut u8,
   app: *mut c_void,
   key_down: u32,
   drop_event: unsafe fn(*mut u8),
) -> Option<(bool, bool)> {
   let layout = POINTER_INPUT;
   let dispatch = *DISPATCH.get()?;
   if event.is_null() {
      return None;
   }
   // SAFETY: every `PlatformInput` starts with its `u32` tag.
   let tag = unsafe { read::<u32>(event, 0) };
   let on = ON.load(Ordering::Acquire);
   if tag == layout.up {
      // SAFETY: a mouse up, with its button byte here.
      let button = unsafe { read::<u8>(event, layout.button) };
      if SWALLOW_UP.load(Ordering::Relaxed) == button {
         SWALLOW_UP.store(u8::MAX, Ordering::Relaxed);
         // SAFETY: we own the input the dispatcher would have dropped.
         unsafe { drop_event(event) };
         return Some((false, true));
      }
      if button == layout.middle {
         let mut running = scroll();
         if let Some(current) = running.as_mut().filter(|current| current.held) {
            current.held = false;
            if current.dragged {
               *running = None;
            }
         }
      }
      return None;
   }
   if tag == layout.down {
      // SAFETY: a mouse down, with its button byte and position here.
      let (button, position) = unsafe {
         (
            read::<u8>(event, layout.button),
            read::<[f32; 2]>(event, layout.press_position),
         )
      };
      if scroll().take().is_some() {
         SWALLOW_UP.store(button, Ordering::Relaxed);
         // SAFETY: we own the input the dispatcher would have dropped.
         unsafe { drop_event(event) };
         return Some((false, true));
      }
      if !on || button != layout.middle {
         return None;
      }
      // Discord sees the press first, and anything that stops it, like a
      // paste of the primary selection, keeps it.
      // SAFETY: forwards the caller's window, input and app.
      let result = unsafe { dispatch(window, event, app) };
      // Discord prevents the default of most presses, so only a press it
      // stops counts as taken.
      if result.0 {
         *scroll() = Some(Scroll {
            window:  window.addr(),
            anchor:  position,
            pointer: position,
            held:    true,
            dragged: false,
            stepped: Instant::now(),
         });
         queue(window);
      }
      return Some(result);
   }
   if tag == layout.moved {
      // SAFETY: a mouse move, with its position here.
      let position = unsafe { read::<[f32; 2]>(event, layout.move_position) };
      if let Some(current) = scroll()
         .as_mut()
         .filter(|current| current.window == window.addr())
      {
         current.pointer = position;
         let [dx, dy] = [
            position[0] - current.anchor[0],
            position[1] - current.anchor[1],
         ];
         if current.held && dx.hypot(dy) > DEAD_ZONE {
            current.dragged = true;
         }
      }
      return None;
   }
   // A wheel turn or a key ends the scroll and goes on to Discord.
   if tag == layout.scroll || tag == key_down {
      scroll().take();
   }
   None
}

/// Queues a frame of ours on `window` unless one is queued.
fn queue(window: *mut c_void) {
   let Some(hooked) = HOOKED.get() else {
      return;
   };
   if !queued().reserve(window.addr(), Instant::now()) {
      return;
   }
   // SAFETY: the UI thread's live window, outside a draw or a next-frame
   // run, so the queue's `RefCell` is free.
   unsafe { (hooked.schedule)(window, TICK.0, TICK.1) };
}

/// Pixels per second for a pointer `offset` px from the anchor on one axis.
fn speed(offset: f32) -> f32 {
   let past = offset.abs() - DEAD_ZONE;
   if past <= 0.0 {
      return 0.0;
   }
   (SCALE * past.powf(POWER)).min(FASTEST).copysign(offset)
}

/// The step a frame `seconds` after the last scrolls, as a wheel delta: GPUI
/// scrolls content down for a positive `y`, so it is the pointer's opposite.
fn step(anchor: [f32; 2], pointer: [f32; 2], seconds: f32) -> [f32; 2] {
   let seconds = seconds.clamp(0.0, LONGEST_STEP);
   [
      -speed(pointer[0] - anchor[0]) * seconds,
      -speed(pointer[1] - anchor[1]) * seconds,
   ]
}

/// One frame of a scroll: dispatches its step at the anchor and queues the
/// next frame, or lets the scroll end.
///
/// # Safety
///
/// GPUI's next-frame run on the UI thread, with its live window and app.
unsafe fn frame(window: *mut c_void, app: *mut c_void) {
   queued().ran(window.addr());
   let Some(&dispatch) = DISPATCH.get() else {
      return;
   };
   let mut running = scroll();
   if !ON.load(Ordering::Acquire) {
      *running = None;
   }
   let Some(current) = running
      .as_mut()
      .filter(|current| current.window == window.addr())
   else {
      return;
   };
   let now = Instant::now();
   let seconds = now.duration_since(current.stepped).as_secs_f32();
   current.stepped = now;
   let [dx, dy] = step(current.anchor, current.pointer, seconds);
   let anchor = current.anchor;
   drop(running);
   if dx != 0.0 || dy != 0.0 {
      let layout = POINTER_INPUT;
      let mut event = [0u8; EVENT_BYTES];
      let mut put = |at: usize, bytes: &[u8]| {
         event[at..at + bytes.len()].copy_from_slice(bytes);
      };
      put(0, &layout.scroll.to_ne_bytes());
      // `ScrollDelta::Pixels` is tag 0, already zero.
      put(layout.delta + 4, &dx.to_ne_bytes());
      put(layout.delta + 8, &dy.to_ne_bytes());
      put(layout.scroll_position, &anchor[0].to_ne_bytes());
      put(layout.scroll_position + 4, &anchor[1].to_ne_bytes());
      // `TouchPhase::Moved`; `ScrollSource::Pointer` is 0.
      put(layout.touch_phase, &[1]);
      // SAFETY: a scroll laid out as GPUI reads it, owning nothing, handed to
      // the dispatcher from the next-frame run, where GPUI dispatches its own
      // touch momentum.
      unsafe { dispatch(window, event.as_mut_ptr(), app) };
   }
   if scroll().is_some() {
      queue(window);
   }
}

unsafe extern "C" fn call_once_detour(closure: *mut u8, window: *mut c_void, app: *mut c_void) {
   let hooked = HOOKED.wait();
   // SAFETY: GPUI calls this with the closure `schedule` boxed, which starts
   // with the entity's generation and index.
   let entity = unsafe { (read::<u32>(closure, 0), read::<u32>(closure, 4)) };
   if entity != TICK {
      // SAFETY: the original with GPUI's arguments.
      unsafe { (hooked.call_once)(closure, window, app) };
      return;
   }
   // The closure holds no resources, so skipping the original drops nothing.
   let _ = std::panic::catch_unwind(|| {
      // SAFETY: GPUI runs next-frame closures on the UI thread with the
      // window they were queued on and the app.
      unsafe { frame(window, app) };
   });
}

#[cfg(test)]
mod tests {
   use std::time::{
      Duration,
      Instant,
   };

   use super::{
      DEAD_ZONE,
      FASTEST,
      PendingFrames,
      speed,
      step,
   };

   #[test]
   fn pending_frames_belong_to_their_window() {
      let mut frames = PendingFrames(Vec::new());
      let now = Instant::now();
      assert!(frames.reserve(1, now));
      assert!(frames.reserve(2, now));
      frames.ran(1);
      assert!(!frames.reserve(2, now));
      assert!(frames.reserve(1, now));
      assert!(frames.reserve(2, now + Duration::from_millis(500)));
   }

   #[test]
   fn still_inside_the_dead_zone() {
      assert!(speed(DEAD_ZONE).abs() < f32::EPSILON);
      assert!(speed(-DEAD_ZONE / 2.0).abs() < f32::EPSILON);
      assert_eq!(step([100.0, 100.0], [105.0, 92.0], 0.016), [0.0, 0.0]);
   }

   #[test]
   fn scrolls_toward_the_pointer_faster_further_out() {
      // Below the anchor: content scrolls down, a negative wheel delta.
      let [_, near] = step([0.0, 0.0], [0.0, 40.0], 0.016);
      let [_, far] = step([0.0, 0.0], [0.0, 200.0], 0.016);
      assert!(near < 0.0 && far < near);
      let [right, up] = step([0.0, 0.0], [-80.0, -80.0], 0.016);
      assert!(right > 0.0 && up > 0.0);
   }

   #[test]
   fn caps_speed_and_late_frames() {
      assert!((speed(1.0e6) - FASTEST).abs() < f32::EPSILON);
      assert_eq!(
         step([0.0; 2], [0.0, 500.0], 2.0),
         step([0.0; 2], [0.0, 500.0], 0.05)
      );
   }
}
