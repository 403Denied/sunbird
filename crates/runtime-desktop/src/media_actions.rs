//! Plugin buttons on the images and videos in messages, in a row beside
//! Discord's GIF favorite star, fading and sliding in and out with it.
//!
//! The star's selector knows the media but not its message, so the row a
//! press lands in tells: [`crate::double_click`]'s row listener notes it in
//! the capture phase, which GPUI runs for every listener before the bubble
//! phase the buttons answer in.

use std::{
   ffi::c_void,
   ptr,
   sync::{
      Mutex,
      PoisonError,
      RwLock,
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
   UiRefusal,
   WasmMediaAction,
};

use crate::{
   gpui::{
      self,
      RawAnyElement,
      RcFnVtbl,
   },
   headers::zoom_px,
   modal,
};

const POSITION_ABSOLUTE: u8 = 1;
const CURSOR_POINTING_HAND: u8 = 5;
const ALIGN_CENTER: u8 = 4;
/// Where the row starts: past the star, which sits 6px in and is 32px wide.
/// These, like the star's own, are sizes at 100% zoom, for [`zoomed`].
const TOP_PX: f32 = 6.0;
const LEFT_PX: f32 = 42.0;
const BUTTON_PX: f32 = 32.0;
const PADDING_PX: f32 = 6.0;
const CORNER_PX: f32 = 5.0;
const ICON_PX: f32 = 20.0;
const GAP_PX: f32 = 4.0;
/// How long a row noted for a press stays the press's, well past one
/// dispatch.
const PRESS_WINDOW: Duration = Duration::from_millis(250);
/// The star's own transitions: it fades over the first and slides down its
/// last 16px over the second, both linear.
const FADE: Duration = Duration::from_millis(100);
const SLIDE: Duration = Duration::from_millis(200);
const SLIDE_PX: f32 = 16.0;
/// How many media's buttons are followed at once, and how long one goes
/// undrawn before a change to it counts as made out of sight.
const MAX_FOLLOWED: usize = 64;
const STALE: Duration = Duration::from_millis(500);

/// A message and which of its media, the pair Discord's own hover state names
/// media by.
type Media = (u64, usize);

struct Button {
   action: u64,
   label:  String,
   icon:   Option<&'static str>,
}

static BUTTONS: RwLock<Vec<Button>> = RwLock::new(Vec::new());
static ACTIVE: AtomicBool = AtomicBool::new(false);
static DRAWN: AtomicBool = AtomicBool::new(false);
/// The media whose buttons are in, or on their way in or out.
static FOLLOWED: Mutex<Vec<Followed>> = Mutex::new(Vec::new());
/// The message the row under the last press renders, the press's event and
/// when.
static PRESSED: Mutex<Option<(u64, usize, Instant)>> = Mutex::new(None);

/// Whether a plugin added a button.
pub fn active() -> bool {
   ACTIVE.load(Ordering::Acquire)
}

/// Adds `action`'s button, where everything a drawn button and its press need
/// was found: the star to sit beside, the wrapped row that names the message,
/// and Discord's serializer to read it with.
pub fn added(action: &WasmMediaAction) -> Result<(), UiRefusal> {
   if !crate::favorite_media::ready()
      || !crate::accessories::wraps_chat_rows()
      || !crate::message::ready()
      || !modal::listens()
      || !gpui::located()
      || !gpui::supports_push_any()
   {
      return Err(UiRefusal::NotFoundInThisBuild);
   }
   let mut buttons = BUTTONS.write().unwrap_or_else(PoisonError::into_inner);
   if buttons.len() >= 8 {
      return Err(UiRefusal::Failed);
   }
   buttons.push(Button {
      action: action.id,
      label:  action.row.label.clone(),
      icon:   action.row.icon.as_ref().and_then(crate::icons::path),
   });
   drop(buttons);
   ACTIVE.store(true, Ordering::Release);
   log::info!(
      "media buttons: {} added {:?}",
      action.plugin,
      action.row.label
   );
   Ok(())
}

pub fn removed(action: u64) {
   let mut buttons = BUTTONS.write().unwrap_or_else(PoisonError::into_inner);
   buttons.retain(|button| button.action != action);
   ACTIVE.store(!buttons.is_empty(), Ordering::Release);
}

/// Notes that the press `event` is over the row of `message`.
pub fn note_row(message: u64, event: *const c_void) {
   if active() {
      *PRESSED.lock().unwrap_or_else(PoisonError::into_inner) =
         Some((message, event.addr(), Instant::now()));
   }
}

/// The message the row under press `event` renders.
fn pressed_row(event: *const c_void) -> Option<u64> {
   PRESSED
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .filter(|(_, at, when)| *at == event.addr() && when.elapsed() < PRESS_WINDOW)
      .map(|(message, ..)| message)
}

/// How far the buttons of one media have followed its star.
#[derive(Clone, Copy)]
struct Followed {
   media: Media,
   /// Whether the star is to show, since when, and how opaque and how far
   /// slid in the buttons were then, each from 0 to 1.
   shown: bool,
   since: Instant,
   fade:  f32,
   slide: f32,
   drawn: Instant,
}

impl Followed {
   fn at(&self, now: Instant) -> (f32, f32) {
      let target = if self.shown { 1.0 } else { 0.0 };
      let elapsed = now.saturating_duration_since(self.since).as_secs_f32();
      let toward = |from: f32, over: Duration| {
         (target - from).mul_add((elapsed / over.as_secs_f32()).min(1.0), from)
      };
      (toward(self.fade, FADE), toward(self.slide, SLIDE))
   }

   fn settled(&self, now: Instant) -> bool {
      now.saturating_duration_since(self.since) >= SLIDE
   }

   /// Takes a draw at `now` saying `shown`. Nothing draws while the pointer
   /// rests, so a gap between draws changes nothing by itself, but a change
   /// found after one was made out of sight, where the star starts over
   /// too: buttons to hide are out at once, and buttons to show come in from
   /// nothing, as on a first draw. False when that leaves the buttons out.
   fn redrawn(&mut self, shown: bool, now: Instant) -> bool {
      let unseen = now.saturating_duration_since(self.drawn) >= STALE;
      self.drawn = now;
      if self.shown == shown {
         return true;
      }
      if unseen && !shown {
         return false;
      }
      let (fade, slide) = if unseen { (0.0, 0.0) } else { self.at(now) };
      *self = Self {
         shown,
         since: now,
         fade,
         slide,
         ..*self
      };
      true
   }
}

/// Steps the buttons of `media` toward `shown`, the state the star follows,
/// and returns how opaque and how far slid in they are now, `None` while
/// they are out.
fn follow(media: Media, shown: bool) -> Option<(f32, f32)> {
   let mut followed = FOLLOWED.lock().unwrap_or_else(PoisonError::into_inner);
   let (drawn, moving) = step(&mut followed, media, shown, Instant::now());
   drop(followed);
   if moving {
      // Nothing else draws while the pointer rests: the star's own transition
      // is off under reduced motion, and may have started before this one.
      crate::accessories::redraw();
   }
   drawn
}

/// [`follow`] at `now`, and whether the buttons are still on their way, so
/// another draw must come. The last one asked for finds them arrived.
fn step(
   followed: &mut Vec<Followed>,
   media: Media,
   shown: bool,
   now: Instant,
) -> (Option<(f32, f32)>, bool) {
   let Some(at) = followed.iter().position(|one| one.media == media) else {
      if !shown {
         return (None, false);
      }
      if followed.len() >= MAX_FOLLOWED {
         // The one drawn longest ago makes room.
         let oldest = (0..followed.len()).min_by_key(|&at| followed[at].drawn);
         if let Some(oldest) = oldest {
            followed.swap_remove(oldest);
         }
      }
      followed.push(Followed {
         media,
         shown,
         since: now,
         fade: 0.0,
         slide: 0.0,
         drawn: now,
      });
      return (Some((0.0, 0.0)), true);
   };
   if !followed[at].redrawn(shown, now) {
      followed.swap_remove(at);
      return (None, false);
   }
   let one = followed[at];
   let settled = one.settled(now);
   if settled && !shown {
      followed.swap_remove(at);
      return (None, false);
   }
   (Some(one.at(now)), !settled)
}

/// Puts the buttons beside the star the selector wrote to `out`, an
/// `Option<AnyElement>`, for `media`. The star is transparent until `shown`,
/// the pointer being over the media, and the buttons go with it.
///
/// # Safety
///
/// `out` is the selector's initialized return slot, on the UI thread.
pub unsafe fn decorate(out: *mut u8, media: Media, shown: bool) {
   // SAFETY: `None` is a zero first word, else `out` holds the element.
   if !active() || unsafe { out.cast::<u64>().read_unaligned() } == 0 {
      return;
   }
   let Some((fade, slide)) = follow(media, shown) else {
      return;
   };
   let buttons = BUTTONS.read().unwrap_or_else(PoisonError::into_inner);
   let Some(mut row) = gpui::h_row(zoom_px(GAP_PX), false) else {
      return;
   };
   gpui::style_div(&mut row, |s| {
      s.set(s.at.position, POSITION_ABSOLUTE);
      s.length(
         s.at.inset[0],
         zoomed(SLIDE_PX.mul_add(slide - 1.0, TOP_PX)),
      );
      s.length(s.at.inset[3], zoomed(LEFT_PX));
      s.float(s.at.opacity, fade);
   });
   for button in buttons.iter() {
      if let Some(mut element) = element(button) {
         gpui::push_any(&mut row, &mut element);
      }
   }
   drop(buttons);
   let Some(mut layer) = gpui::raw_div() else {
      return;
   };
   gpui::style_div(&mut layer, |s| {
      s.set(s.at.position, POSITION_ABSOLUTE);
      s.lengths(&s.at.inset, gpui::gpui_px(0.0));
   });
   // SAFETY: the slot holds a live element, moved out here and replaced by
   // the layer that owns it.
   let mut star = unsafe { ptr::read_unaligned(out.cast::<RawAnyElement>()) };
   if !gpui::push_any(&mut layer, &mut star) {
      // SAFETY: the star was not moved, so it goes back.
      unsafe { ptr::write_unaligned(out.cast::<RawAnyElement>(), star) };
      return;
   }
   let layer = gpui::push_div(layer, row);
   gpui::write_any(layer, out.cast());
   if !DRAWN.swap(true, Ordering::Relaxed) {
      log::info!("media buttons: first drawn beside a star");
   }
}

/// The encoded length of `px` as the star scales its own, which leaves out the
/// chat font size that rems carry in a message.
fn zoomed(px: f32) -> u64 {
   gpui::gpui_px(zoom_px(px))
}

fn element(button: &Button) -> Option<RawAnyElement> {
   let mut cell = gpui::raw_div()?;
   gpui::style_div(&mut cell, |s| {
      s.set(s.at.mouse_cursor, CURSOR_POINTING_HAND);
      s.set(s.at.align_items, ALIGN_CENTER);
      s.length(s.at.size[0], zoomed(BUTTON_PX));
      s.length(s.at.size[1], zoomed(BUTTON_PX));
      s.lengths(&s.at.padding, zoomed(PADDING_PX));
      s.lengths(&s.at.corner_radii, zoomed(CORNER_PX));
      s.solid_background(gpui::argb_to_hsla(0xCC00_0000));
   });
   let white = gpui::argb_to_hsla(0xFFFF_FFFF);
   let mut content = button
      .icon
      .and_then(|icon| gpui::svg_any(icon, zoomed(ICON_PX), white))
      .or_else(|| gpui::str_to_any(&button.label))?;
   gpui::push_any(&mut cell, &mut content);
   // The action's id is never 0, so the data pointer is never null.
   modal::listen_mouse_down(&mut cell, button.action as *mut u8, &PRESS_VTBL);
   let id = format!("sunbird-media-action-{}", button.action);
   crate::composer::buttons::with_tooltip(cell, &id, &button.label)
}

/// A press on a button. Zero-sized, so the action rides in the data pointer,
/// which GPUI never reads or frees.
static PRESS_VTBL: RcFnVtbl = RcFnVtbl {
   drop_in_place: noop_drop as *const c_void,
   size:          0,
   align:         1,
   call_once:     press as *const c_void,
   call_mut:      press as *const c_void,
   call:          press as *const c_void,
   extra:         ptr::null(),
};

const unsafe extern "C" fn noop_drop(_data: *mut u8) {}

/// Rust ABI like the `Fn::call` slot it fills, see `modal::scrim_press`.
unsafe fn press(
   data: *const u8,
   event: *mut u8,
   phase: u8,
   hitbox: *const c_void,
   window: *const c_void,
   app: *mut u8,
) {
   let _ = std::panic::catch_unwind(|| {
      if phase != modal::PHASE_BUBBLE
         || !modal::hovered(hitbox, window)
         || !crate::double_click::primary_press(event.cast())
      {
         return;
      }
      let Some(message) = pressed_row(event.cast()) else {
         return;
      };
      // Without the message's own fields a plugin has nothing to act on, so
      // the media keeps the press.
      let Some(json) = crate::rows::json(message) else {
         log::debug!("media buttons: no message for the row pressed on");
         return;
      };
      // The media under the button would open its viewer.
      // SAFETY: `app` is the live `&mut App` GPUI handed this listener.
      unsafe { modal::stop_propagation(app) };
      log::debug!("media buttons: pressed on {message}");
      phoenix_runtime::wasm_media_press(data as u64, &json);
   });
}

#[cfg(test)]
mod tests {
   use super::{
      Duration,
      FADE,
      Followed,
      Instant,
      SLIDE,
      STALE,
      step,
   };

   #[test]
   fn buttons_turn_back_from_where_they_were() {
      let start = Instant::now();
      let mut one = Followed {
         media: (1, 2),
         shown: true,
         since: start,
         fade:  0.0,
         slide: 0.0,
         drawn: start,
      };
      assert_eq!(one.at(start + FADE / 2), (0.5, 0.25));
      assert_eq!(one.at(start + FADE), (1.0, 0.5));
      assert!(!one.settled(start + FADE));
      assert_eq!(one.at(start + SLIDE), (1.0, 1.0));
      assert!(one.settled(start + SLIDE));

      // The pointer leaves with the buttons half way down.
      let left = start + FADE;
      let (fade, slide) = one.at(left);
      one = Followed {
         shown: false,
         since: left,
         fade,
         slide,
         ..one
      };
      assert_eq!(one.at(left + FADE), (0.0, 0.25));
      assert_eq!(one.at(left + SLIDE), (0.0, 0.0));
   }

   fn hovered(start: Instant) -> Followed {
      Followed {
         media: (1, 2),
         shown: true,
         since: start,
         fade:  1.0,
         slide: 1.0,
         drawn: start,
      }
   }

   #[test]
   fn a_resting_pointer_keeps_the_buttons() {
      let start = Instant::now();
      let mut one = hovered(start);
      // Nothing draws while the pointer rests on the media, then it moves.
      let moved = start + STALE * 4;
      assert!(one.redrawn(true, moved));
      assert_eq!(one.at(moved), (1.0, 1.0));
   }

   #[test]
   fn buttons_left_out_of_sight_are_gone_at_once() {
      let start = Instant::now();
      let mut one = hovered(start);
      // The media scrolled away under the pointer and comes back without it.
      assert!(!one.redrawn(false, start + STALE * 4));
      // Left while it draws, they fade out instead.
      let mut one = hovered(start);
      let left = start + STALE / 2;
      assert!(one.redrawn(false, left));
      assert_eq!(one.at(left + FADE / 2), (0.5, 0.75));
   }

   #[test]
   fn buttons_come_in_with_the_star_after_a_gap() {
      let start = Instant::now();
      // The pointer left as the media stopped drawing, the buttons still in.
      let mut one = hovered(start);
      assert!(one.redrawn(false, start));
      // It draws again under the pointer, where the star fades in from
      // nothing, and so do they rather than showing at once.
      let back = start + STALE * 4;
      assert!(one.redrawn(true, back));
      assert_eq!(one.at(back), (0.0, 0.0));
      assert_eq!(one.at(back + FADE), (1.0, 0.5));
   }

   /// How far apart frames are, and two pictures' draws within one.
   const FRAME: Duration = Duration::from_millis(16);
   const NEXT: Duration = Duration::from_millis(2);

   #[test]
   fn the_first_pictures_of_other_messages_leave_the_hovered_one_alone() {
      let start = Instant::now();
      let mut followed = Vec::new();
      let mut frame = start;
      loop {
         let mut moving = false;
         let mut hovered = None;
         for message in 1..=3 {
            let now = frame + NEXT * message;
            let shown = message == 2;
            let (drawn, more) = step(&mut followed, (u64::from(message), 0), shown, now);
            moving |= more;
            if shown {
               hovered = drawn;
            } else {
               assert_eq!(drawn, None);
            }
         }
         // The pointer rests, so only a draw asked for comes.
         if !moving {
            assert_eq!(hovered, Some((1.0, 1.0)));
            break;
         }
         frame += FRAME;
         assert!(frame < start + SLIDE * 2, "still at {hovered:?}");
      }
      assert_eq!(followed.len(), 1);
   }

   #[test]
   fn buttons_ask_for_draws_until_they_are_out() {
      let start = Instant::now();
      let mut followed = vec![hovered(start)];
      let left = start + FRAME;
      assert_eq!(step(&mut followed, (1, 2), false, left), (Some((1.0, 1.0)), true));
      assert_eq!(step(&mut followed, (1, 2), false, left + FADE), (Some((0.0, 0.5)), true));
      assert_eq!(step(&mut followed, (1, 2), false, left + SLIDE), (None, false));
      assert!(followed.is_empty());
   }
}
