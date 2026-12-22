//! Discord's own hosted components for wasm plugin pages, built through the
//! builders `phoenix_sigs::locate::hosted` reads off Discord's call sites. A
//! component a build lacks stays unavailable: nothing imitates it.

use std::{
   ffi::c_void,
   mem::MaybeUninit,
   sync::OnceLock,
};

use phoenix_sigs::{
   layout,
   locate::hosted::{
      badge::{
         self,
         TextBadge,
      },
      checkbox::{
         self,
         Checkbox,
      },
      color::{
         self,
         ColorPicker,
      },
      progress::{
         self,
         Progress,
      },
      radio::{
         self,
         Radio,
      },
      segmented::{
         self,
         Segmented,
      },
      slider::{
         self,
         Slider,
         StateLayout,
      },
      swatches::{
         self,
         ColorSwatches,
      },
   },
};

use super::{
   ElementIdBuf,
   RawAnyElement,
   RcFnVtbl,
   SYMBOLS,
   SharedString,
   Scratch,
   alloc_rc_u64,
   host_alloc,
   intern,
};
use crate::sret_wrap;

type Raw = Scratch<{ layout::SCRATCH_CAP }>;
/// A `Vec`: capacity, pointer, length.
type RawVec = [usize; 3];

/// `new(sret, id ptr, id len)`.
type NewFn = unsafe extern "C" fn(*mut Raw, *const u8, usize) -> *mut Raw;
/// `SegmentedOption::new(sret, value ptr, value len, label ptr, label len)`.
type OptionNewFn = unsafe extern "C" fn(*mut u8, *const u8, usize, *const u8, usize) -> *mut u8;
/// A setter taking a `&'static str`, moving `self` into the return slot.
type StrSetterFn = unsafe extern "C" fn(*mut Raw, *mut Raw, *const u8, usize) -> *mut Raw;
type IntoAnyFn =
   unsafe extern "C" fn(*mut RawAnyElement, *mut Raw, *const c_void) -> *mut RawAnyElement;

struct SegmentedSymbols {
   new:         NewFn,
   option_new:  OptionNewFn,
   value:       StrSetterFn,
   into_any:    IntoAnyFn,
   options:     usize,
   option_size: usize,
   on_change:   usize,
}

static SEGMENTED: OnceLock<SegmentedSymbols> = OnceLock::new();

/// `ProgressBar::new(sret, id ptr, id len, &label, &Location)`.
type ProgressNewFn =
   unsafe extern "C" fn(*mut Raw, *const u8, usize, *mut SharedString, *const c_void) -> *mut Raw;

struct ProgressSymbols {
   new:          ProgressNewFn,
   into_any:     IntoAnyFn,
   value:        usize,
   min:          usize,
   max:          usize,
   size_variant: usize,
}

static PROGRESS: OnceLock<ProgressSymbols> = OnceLock::new();

/// The bar height Discord's dialogs pick, the second smallest of four (the
/// native survey and Send Feedback).
const DIALOG_BAR: u8 = 1;

/// `RadioGroup::new(sret, &ElementId)`, moving the id in.
type RadioNewFn = unsafe extern "C" fn(*mut Raw, *mut ElementIdBuf) -> *mut Raw;
/// `RadioOption::new(sret, &String value, &String label)`, moving both in.
type RadioOptionNewFn = unsafe extern "C" fn(*mut u8, *mut RawVec, *mut RawVec) -> *mut u8;
/// `RadioGroup::value(sret, self, &Option<String>)`.
type RadioValueFn = unsafe extern "C" fn(*mut Raw, *mut Raw, *mut RawVec) -> *mut Raw;

struct RadioSymbols {
   id:          radio::IdLayout,
   new:         RadioNewFn,
   option_new:  RadioOptionNewFn,
   value:       RadioValueFn,
   into_any:    IntoAnyFn,
   options:     usize,
   option_size: usize,
   on_change:   usize,
}

static RADIO: OnceLock<RadioSymbols> = OnceLock::new();

/// `Checkbox::new(sret, id ptr, id len, &label, checked)`.
type CheckboxNewFn =
   unsafe extern "C" fn(*mut Raw, *const u8, usize, *mut SharedString, bool) -> *mut Raw;

struct CheckboxSymbols {
   new:       CheckboxNewFn,
   into_any:  IntoAnyFn,
   on_change: usize,
   flag:      usize,
}

static CHECKBOX: OnceLock<CheckboxSymbols> = OnceLock::new();

/// `TextBadge::new(sret, &text)`.
type BadgeNewFn = unsafe extern "C" fn(*mut Raw, *mut SharedString) -> *mut Raw;

struct BadgeSymbols {
   new:        BadgeNewFn,
   into_any:   IntoAnyFn,
   background: usize,
}

static BADGE: OnceLock<BadgeSymbols> = OnceLock::new();

/// `new(sret, id ptr, id len, &Entity<State>)` for sliders and color pickers.
type WithStateFn = unsafe extern "C" fn(*mut Raw, *const u8, usize, *const c_void) -> *mut Raw;
/// `cx.new(sret, &mut App, &f32)`, a new `Entity<SliderState>`.
type SliderStateNewFn = unsafe extern "C" fn(*mut c_void, *mut c_void, *const f32) -> *mut c_void;

struct SliderSymbols {
   new:       WithStateFn,
   into_any:  IntoAnyFn,
   state_new: SliderStateNewFn,
   marks:     usize,
   percent:   usize,
   no_bubble: usize,
   state:     StateLayout,
}

static SLIDER: OnceLock<SliderSymbols> = OnceLock::new();

/// `cx.new(sret, &mut App, &String, &mut Window)`, a new
/// `Entity<ColorPickerState>` at the hex color the `String` spells.
type ColorStateNewFn =
   unsafe extern "C" fn(*mut c_void, *mut c_void, *const RawVec, *mut c_void) -> *mut c_void;

struct ColorPickerSymbols {
   new:       WithStateFn,
   into_any:  IntoAnyFn,
   state_new: ColorStateNewFn,
   inline:    usize,
   state:     color::StateLayout,
}

static COLOR_PICKER: OnceLock<ColorPickerSymbols> = OnceLock::new();

type SwatchesNewFn =
   unsafe extern "C" fn(*mut Raw, *const u8, usize, u32, *mut RawVec, u32) -> *mut Raw;
type SharedNewFn =
   unsafe extern "C" fn(*mut Raw, *mut SharedString, u32, *mut RawVec, u32) -> *mut Raw;

enum SwatchesNew {
   Static(SwatchesNewFn),
   Shared(SharedNewFn),
}

struct SwatchesSymbols {
   new:        SwatchesNew,
   into_any:   IntoAnyFn,
   flag:       usize,
   custom:     usize,
   on_change:  usize,
   popout:     usize,
   on_open:    usize,
   has_popout: usize,
}

static COLOR_SWATCHES: OnceLock<SwatchesSymbols> = OnceLock::new();

/// Resolves the hosted components, after [`super::locate`].
pub fn locate(ix: &crate::located::LazyIndex<'_>) {
   locate_segmented(ix);
   locate_progress(ix);
   locate_radio(ix);
   locate_checkbox(ix);
   locate_badge(ix);
   locate_slider(ix);
   locate_color_picker(ix);
   locate_color_swatches(ix);
}

fn locate_color_picker(ix: &crate::located::LazyIndex<'_>) {
   let located =
      crate::located::get("hosted::color_picker", || color::color_picker(ix)).and_then(|found| {
         found
            .map(|c| {
               Ok(ColorPicker {
                  new: sret_wrap(c.new)?,
                  into_any: sret_wrap(c.into_any)?,
                  state_new: sret_wrap(c.state_new)?,
                  ..c
               })
            })
            .transpose()
      });
   let Some(found) = usable("ColorPicker", located, |found| found.size) else {
      return;
   };
   // SAFETY: decoded from the role color picker and the `cx.new`
   // calls making its state, which use these Rust-ABI signatures.
   let symbols = unsafe {
      ColorPickerSymbols {
         new:       std::mem::transmute::<usize, WithStateFn>(found.new),
         into_any:  std::mem::transmute::<usize, IntoAnyFn>(found.into_any),
         state_new: std::mem::transmute::<usize, ColorStateNewFn>(found.state_new),
         inline:    found.inline,
         state:     found.state,
      }
   };
   let _ = COLOR_PICKER.set(symbols);
   log::info!("desktop gpui: resolved ColorPicker builders {found:x?}");
}

/// Whether this build has a `ColorPicker` to build.
pub fn has_color_picker() -> bool {
   COLOR_PICKER.get().is_some()
}

/// Where `ColorPickerState` keeps its color.
fn color_picker_state() -> Option<color::StateLayout> {
   COLOR_PICKER.get().map(|found| found.state)
}

/// A new `Entity<ColorPickerState>` at `rgb` (0xRRGGBB), written into `out`
/// (32 bytes).
///
/// # Safety
///
/// On the GPUI main thread with that frame's live `app` and `window`, `out`
/// valid for an entity handle.
pub unsafe fn new_color_picker_state(
   out: *mut c_void,
   app: *mut c_void,
   window: *mut c_void,
   rgb: u32,
) -> bool {
   let Some(found) = COLOR_PICKER.get() else {
      return false;
   };
   let hex = format!("{:06x}", rgb & 0xFF_FFFF);
   let text: RawVec = [hex.len(), hex.as_ptr() as usize, hex.len()];
   // SAFETY: as this function's; the closure only reads the `String`'s
   // pointer and length, and the state formats a hex of its own.
   unsafe { (found.state_new)(out, app, &raw const text, window) };
   true
}

/// Discord's `ColorPicker` drawing `state`, laid out as on its settings
/// pages.
///
/// # Safety
///
/// `state` is a live `Entity<ColorPickerState>` handle, which `new` clones.
pub unsafe fn color_picker(id: &str, state: *const c_void) -> Option<RawAnyElement> {
   let found = COLOR_PICKER.get()?;
   let sym = SYMBOLS.get()?;
   let id = intern(id);
   let mut raw = Raw::zeroed();
   // SAFETY: `new` builds into a buffer `locate_color_picker` checked fits it
   // and clones `state`.
   unsafe { (found.new)(&raw mut raw, id.as_ptr(), id.len(), state) };
   // Without its own surface, page text shows through the hex field in a popout.
   raw.put(found.inline, true);
   let mut out = MaybeUninit::<RawAnyElement>::uninit();
   // SAFETY: moves the picker into a 32-byte `AnyElement`.
   unsafe {
      (found.into_any)(out.as_mut_ptr(), &raw mut raw, sym.caller_loc);
      Some(out.assume_init())
   }
}

fn locate_color_swatches(ix: &crate::located::LazyIndex<'_>) {
   let located = crate::located::get("hosted::color_swatches", || swatches::color_swatches(ix))
      .and_then(|found| {
         found
            .map(|c| {
               Ok(ColorSwatches {
                  new: sret_wrap(c.new)?,
                  into_any: sret_wrap(c.into_any)?,
                  ..c
               })
            })
            .transpose()
      });
   let Some(found) = usable("ColorSwatches", located, |found| found.size) else {
      return;
   };
   // SAFETY: the locator checks the element size and distinguishes the clips
   // editor's SharedString constructor from the store page's static id.
   let symbols = unsafe {
      SwatchesSymbols {
         new:        if found.shared_id {
            SwatchesNew::Shared(std::mem::transmute::<usize, SharedNewFn>(found.new))
         } else {
            SwatchesNew::Static(std::mem::transmute::<usize, SwatchesNewFn>(found.new))
         },
         into_any:   std::mem::transmute::<usize, IntoAnyFn>(found.into_any),
         flag:       found.flag,
         custom:     found.custom,
         on_change:  found.on_change,
         popout:     found.popout,
         on_open:    found.on_open,
         has_popout: found.has_popout,
      }
   };
   let _ = COLOR_SWATCHES.set(symbols);
   log::info!("desktop gpui: resolved ColorSwatches builders {found:x?}");
}

/// Whether this build has `ColorSwatches`, whose custom swatch opens a
/// `ColorPicker`.
pub fn has_color_swatches() -> bool {
   COLOR_SWATCHES.get().is_some() && has_color_picker()
}

/// What a `ColorSwatches` calls: each an `Rc` over an action id, and the
/// vtable calling it.
pub struct SwatchCalls {
   /// `Fn(u32, &mut Window, &mut App)`, with a picked swatch's 0xRRGGBB.
   pub on_change: *const RcFnVtbl,
   /// `Fn(&mut Window, &mut App) -> AnyElement`, what the custom swatch's
   /// popout draws.
   pub popout:    *const RcFnVtbl,
   /// `Fn(bool, &mut Window, &mut App)`, told when the popout opens and
   /// closes.
   pub on_open:   *const RcFnVtbl,
   pub action_id: u64,
}

/// Discord's `ColorSwatches`: a swatch for `default`, one per preset and a
/// custom one, `value` picked, each 0xRRGGBB. The custom swatch shows
/// `value` when it is neither.
pub fn color_swatches(
   id: &str,
   default: u32,
   presets: &[u32],
   value: u32,
   calls: &SwatchCalls,
) -> Option<RawAnyElement> {
   let found = COLOR_SWATCHES.get()?;
   let sym = SYMBOLS.get()?;
   // The swatches own their presets, so Discord's allocator makes them.
   let mut list: RawVec = if presets.is_empty() {
      [0, align_of::<u32>(), 0]
   } else {
      let ptr = host_alloc(size_of_val(presets), align_of::<u32>())?;
      // SAFETY: a fresh allocation of `presets`' size.
      unsafe { ptr.copy_from_nonoverlapping(presets.as_ptr().cast(), size_of_val(presets)) };
      [presets.len(), ptr as usize, presets.len()]
   };
   let id = intern(id);
   let mut raw = Raw::zeroed();
   // SAFETY: `new` builds into a buffer `locate_color_swatches` checked fits
   // it and moves `list` in.
   unsafe {
      match found.new {
         SwatchesNew::Static(new) => {
            new(
               &raw mut raw,
               id.as_ptr(),
               id.len(),
               default,
               &raw mut list,
               value,
            )
         },
         SwatchesNew::Shared(new) => {
            let mut id = SharedString::from_static(id);
            new(&raw mut raw, &raw mut id, default, &raw mut list, value)
         },
      }
   };
   raw.put(found.flag, true);
   if value != default && !presets.contains(&value) {
      raw.put(found.custom, 1u32);
      raw.put(found.custom + 4, value);
   }
   // The defaults are `None`, which own nothing. Each closure is its `Rc`,
   // then its vtable.
   let rc = super::rc_u64(sym, calls.action_id);
   // SAFETY: this fresh allocation is owned by the three closure fields below.
   unsafe { (*rc).strong = 3 };
   for (at, vtbl) in [
      (found.on_change, calls.on_change),
      (found.popout, calls.popout),
      (found.on_open, calls.on_open),
   ] {
      raw.put(at, rc);
      raw.put(at + 8, vtbl);
   }
   raw.put(found.has_popout, true);
   let mut out = MaybeUninit::<RawAnyElement>::uninit();
   // SAFETY: moves the swatches into a 32-byte `AnyElement`.
   unsafe {
      (found.into_any)(out.as_mut_ptr(), &raw mut raw, sym.caller_loc);
      Some(out.assume_init())
   }
}

/// The color the `ColorPickerState` at `state` shows, as 0xRRGGBB.
///
/// # Safety
///
/// `state` is a live `ColorPickerState`.
pub unsafe fn shown_color(state: *const u8) -> Option<u32> {
   let layout = color_picker_state()?;
   // SAFETY: as this function's; hue, saturation and value are three `f32`s.
   let hsv = unsafe { state.add(layout.hsv).cast::<[f32; 3]>().read_unaligned() };
   Some(hsv_to_rgb(hsv))
}

/// Shows `rgb` (0xRRGGBB) in the `ColorPickerState` at `state`, as its hex box
/// would on reading it: hue, saturation and value, the parsed bytes, and the
/// box's text, spelled with or without `#` as the state spells it.
///
/// The text goes in first, since only it can fail: on `false` the state still
/// shows its old color, whole.
///
/// # Safety
///
/// `state` is a live `ColorPickerState`, on the GPUI main thread outside its
/// own updates.
#[must_use]
pub unsafe fn show_color(state: *mut u8, rgb: u32) -> bool {
   let Some(layout) = color_picker_state() else {
      return false;
   };
   let [_, r, g, b] = rgb.to_be_bytes();
   // SAFETY: as this function's, for the state's fields `layout` names. Its
   // text is a `String` on Discord's heap, which only Discord's allocator
   // grows or frees.
   unsafe {
      let text = state.add(layout.text);
      let [cap, ptr, len] = text.cast::<RawVec>().read_unaligned();
      let ptr = ptr as *mut u8;
      // A `String` that doesn't read as one is left alone.
      if len > cap || isize::try_from(cap).is_err() || (cap > 0 && ptr.is_null()) {
         return false;
      }
      let hex = if len > 0 && *ptr == b'#' {
         format!("#{:06X}", rgb & 0xFF_FFFF)
      } else {
         format!("{:06x}", rgb & 0xFF_FFFF)
      };
      if cap >= hex.len() {
         std::ptr::copy_nonoverlapping(hex.as_ptr(), ptr, hex.len());
         text
            .cast::<RawVec>()
            .write_unaligned([cap, ptr as usize, hex.len()]);
      } else if !crate::builtins::replace_string(text, &hex) {
         return false;
      }
      state
         .add(layout.hsv)
         .cast::<[f32; 3]>()
         .write_unaligned(rgb_to_hsv(rgb));
      if let Some(at) = layout.rgb {
         state.add(at).cast::<[u8; 3]>().write_unaligned([r, g, b]);
      }
   }
   true
}

/// The color `ColorPickerState` shows, from its hue (degrees), saturation and
/// value, rounded to 0xRRGGBB as Discord's own hex box does.
#[must_use]
#[expect(
   clippy::cast_possible_truncation,
   clippy::cast_sign_loss,
   reason = "truncates the sector like Discord, and each channel is clamped to a byte"
)]
pub fn hsv_to_rgb([hue, saturation, value]: [f32; 3]) -> u32 {
   let chroma = saturation * value;
   let sector = (hue % 360.0) / 60.0;
   let x = (1.0 - ((sector % 2.0) - 1.0).abs()) * chroma;
   let rest = value - chroma;
   // Negative hues fall in the first sector and 6 or more in the last.
   let (r, g, b) = match sector as i32 {
      ..=0 => (chroma, x, 0.0),
      1 => (x, chroma, 0.0),
      2 => (0.0, chroma, x),
      3 => (0.0, x, chroma),
      4 => (x, 0.0, chroma),
      _ => (chroma, 0.0, x),
   };
   let byte = |channel: f32| ((channel + rest) * 255.0).round().clamp(0.0, 255.0) as u32;
   byte(r) << 16 | byte(g) << 8 | byte(b)
}

/// The hue (degrees), saturation and value `ColorPickerState` keeps for `rgb`
/// (0xRRGGBB), worked out as Discord does when its hex box parses one.
#[must_use]
#[expect(
   clippy::float_cmp,
   reason = "finds the channel the maximum is, as Discord does"
)]
pub fn rgb_to_hsv(rgb: u32) -> [f32; 3] {
   let [_, r, g, b] = rgb.to_be_bytes().map(|byte| f32::from(byte) / 255.0);
   let max = r.max(g).max(b);
   let min = r.min(g).min(b);
   let delta = max - min;
   let hue = if delta == 0.0 {
      0.0
   } else if max == r {
      let sector = ((g - b) / delta) % 6.0;
      (if sector < 0.0 { sector + 6.0 } else { sector }) * 60.0
   } else if max == g {
      ((b - r) / delta + 2.0) * 60.0
   } else {
      ((r - g) / delta + 4.0) * 60.0
   };
   let saturation = if max == 0.0 { 0.0 } else { delta / max };
   [hue, saturation, max]
}

fn locate_slider(ix: &crate::located::LazyIndex<'_>) {
   let located = crate::located::get("hosted::slider", || slider::slider(ix)).and_then(|found| {
      found
         .map(|s| {
            Ok(Slider {
               new: sret_wrap(s.new)?,
               into_any: sret_wrap(s.into_any)?,
               state_new: sret_wrap(s.state_new)?,
               ..s
            })
         })
         .transpose()
   });
   let Some(found) = usable("Slider", located, |found| found.size) else {
      return;
   };
   // SAFETY: decoded from the theme menu's saturation slider and the
   // `cx.new` calls making its state, which use these Rust-ABI signatures.
   let symbols = unsafe {
      SliderSymbols {
         new:       std::mem::transmute::<usize, WithStateFn>(found.new),
         into_any:  std::mem::transmute::<usize, IntoAnyFn>(found.into_any),
         state_new: std::mem::transmute::<usize, SliderStateNewFn>(found.state_new),
         marks:     found.marks,
         percent:   found.percent,
         no_bubble: found.no_bubble,
         state:     found.state,
      }
   };
   let _ = SLIDER.set(symbols);
   log::info!("desktop gpui: resolved Slider builders {found:x?}");
}

/// Whether this build has a `Slider` to build.
pub fn has_slider() -> bool {
   SLIDER.get().is_some()
}

/// Where `SliderState` keeps its value, range and step.
pub fn slider_state() -> Option<StateLayout> {
   SLIDER.get().map(|found| found.state)
}

/// A new `Entity<SliderState>` at `value`, written into `out` (32 bytes).
///
/// # Safety
///
/// On the GPUI main thread with that frame's live `app`, `out` valid for an
/// entity handle.
pub unsafe fn new_slider_state(out: *mut c_void, app: *mut c_void, value: f32) -> bool {
   let Some(found) = SLIDER.get() else {
      return false;
   };
   // SAFETY: as this function's; the closure reads only `value`.
   unsafe { (found.state_new)(out, app, &raw const value) };
   true
}

/// Discord's `Slider` drawing `state`, with a tick under the track at each
/// of `marks`.
///
/// # Safety
///
/// `state` is a live `Entity<SliderState>` handle, which `new` clones.
pub unsafe fn slider(
   id: &str,
   state: *const c_void,
   marks: &[(f32, Option<&str>)],
) -> Option<RawAnyElement> {
   let found = SLIDER.get()?;
   let sym = SYMBOLS.get()?;
   let id = intern(id);
   let ticks: RawVec = if marks.is_empty() {
      [0, 8, 0]
   } else {
      let buf = host_alloc(marks.len() * slider::MARK_SIZE, 8)?;
      for (at, &(value, label)) in marks.iter().enumerate() {
         let mark = buf.wrapping_add(at * slider::MARK_SIZE);
         // SAFETY: each mark goes in its own `MARK_SIZE` bytes of `buf`,
         // which Discord's allocator sized for all of them; `None` is the
         // tag byte 0xFF.
         unsafe {
            match label {
               Some(label) => {
                  mark
                     .add(slider::MARK_LABEL)
                     .cast::<SharedString>()
                     .write_unaligned(SharedString::from_str(label));
               },
               None => mark.add(slider::MARK_LABEL).write(0xFF),
            }
            mark
               .add(slider::MARK_VALUE)
               .cast::<f32>()
               .write_unaligned(value);
         }
      }
      [marks.len(), buf as usize, marks.len()]
   };
   let mut raw = Raw::zeroed();
   // SAFETY: `new` builds into a buffer `locate_slider` checked fits it and
   // clones `state`; its `Vec` of marks is still empty, so the marks' `Vec`
   // replaces it without leaking, and Discord's allocator owns `buf`.
   unsafe { (found.new)(&raw mut raw, id.as_ptr(), id.len(), state) };
   raw.put(found.marks, ticks);
   // The bubble reads the value as the plugin set it, not as a percentage,
   // and gives way to labeled marks like Discord's text size slider.
   raw.put(found.percent, false);
   raw.put(
      found.no_bubble,
      marks.iter().any(|(_, label)| label.is_some()),
   );
   let mut out = MaybeUninit::<RawAnyElement>::uninit();
   // SAFETY: moves the slider into a 32-byte `AnyElement`.
   unsafe {
      (found.into_any)(out.as_mut_ptr(), &raw mut raw, sym.caller_loc);
      Some(out.assume_init())
   }
}

fn locate_checkbox(ix: &crate::located::LazyIndex<'_>) {
   let located = crate::located::get("hosted::checkbox", || checkbox::checkbox(ix))
      .and_then(|found| {
         found
            .map(|c| {
               Ok(Checkbox {
                  new: sret_wrap(c.new)?,
                  into_any: sret_wrap(c.into_any)?,
                  ..c
               })
            })
            .transpose()
      });
   let Some(found) = usable("Checkbox", located, |found| found.size) else {
      return;
   };
   // SAFETY: Discord's own checkbox dialogs call them with these Rust-ABI
   // signatures.
   let symbols = unsafe {
      CheckboxSymbols {
         new:       std::mem::transmute::<usize, CheckboxNewFn>(found.new),
         into_any:  std::mem::transmute::<usize, IntoAnyFn>(found.into_any),
         on_change: found.on_change,
         flag:      found.flag,
      }
   };
   let _ = CHECKBOX.set(symbols);
   log::info!("desktop gpui: resolved Checkbox builders {found:x?}");
}

/// Whether this build has a `Checkbox` to build.
pub fn has_checkbox() -> bool {
   CHECKBOX.get().is_some()
}

/// Discord's `Checkbox` beside `label`, whose `on_change` calls `vtbl` with
/// `action_id` and the new state.
pub fn checkbox(
   id: &str,
   label: &str,
   checked: bool,
   vtbl: *const RcFnVtbl,
   action_id: u64,
) -> Option<RawAnyElement> {
   let boxed = CHECKBOX.get()?;
   let sym = SYMBOLS.get()?;
   let rc_ptr = alloc_rc_u64(action_id)?;
   let id = intern(id);
   let mut label = SharedString::from_str(label);
   let mut raw = Raw::zeroed();
   // SAFETY: `new` builds into a buffer `locate_checkbox` checked fits it and
   // moves `label` in.
   unsafe { (boxed.new)(&raw mut raw, id.as_ptr(), id.len(), &raw mut label, checked) };
   // Discord's dialogs set it right after `new`, as these do.
   raw.put(boxed.flag, 1u8);
   // The default `on_change` is `None`, which owns nothing.
   raw.put(boxed.on_change, rc_ptr);
   raw.put(boxed.on_change + 8, vtbl);
   let mut out = MaybeUninit::<RawAnyElement>::uninit();
   // SAFETY: moves the checkbox into a 32-byte `AnyElement`.
   unsafe {
      (boxed.into_any)(out.as_mut_ptr(), &raw mut raw, sym.caller_loc);
      Some(out.assume_init())
   }
}

fn locate_badge(ix: &crate::located::LazyIndex<'_>) {
   let located = crate::located::get("hosted::badge", || badge::text_badge(ix)).and_then(|found| {
      found
         .map(|b| {
            Ok(TextBadge {
               new: sret_wrap(b.new)?,
               into_any: sret_wrap(b.into_any)?,
               ..b
            })
         })
         .transpose()
   });
   let Some(found) = usable("TextBadge", located, |found| found.size) else {
      return;
   };
   // SAFETY: decoded from Discord's own badges, which call them with these
   // Rust-ABI signatures.
   let symbols = unsafe {
      BadgeSymbols {
         new:        std::mem::transmute::<usize, BadgeNewFn>(found.new),
         into_any:   std::mem::transmute::<usize, IntoAnyFn>(found.into_any),
         background: found.background,
      }
   };
   let _ = BADGE.set(symbols);
   log::info!("desktop gpui: resolved TextBadge builders {found:x?}");
}

/// Whether this build has a `TextBadge` to build.
pub fn has_badge() -> bool {
   BADGE.get().is_some()
}

/// Discord's `TextBadge` reading `text`, filled with `rgba` (0xRRGGBBAA) or
/// the theme's color.
pub fn badge(text: &str, rgba: Option<u32>) -> Option<RawAnyElement> {
   let badge = BADGE.get()?;
   let sym = SYMBOLS.get()?;
   let mut text = SharedString::from_str(text);
   let mut raw = Raw::zeroed();
   // SAFETY: `new` builds into a buffer `locate_badge` checked fits it and
   // moves `text` in.
   unsafe { (badge.new)(&raw mut raw, &raw mut text) };
   // An `Option<u32>`: its tag, then the color. Discord's "New" badge fills
   // it this way in place.
   if let Some(rgba) = rgba {
      raw.put(badge.background, 1u32);
      raw.put(badge.background + 4, rgba);
   }
   let mut out = MaybeUninit::<RawAnyElement>::uninit();
   // SAFETY: moves the badge into a 32-byte `AnyElement`.
   unsafe {
      (badge.into_any)(out.as_mut_ptr(), &raw mut raw, sym.caller_loc);
      Some(out.assume_init())
   }
}

/// `found`, or why there is none, logged under `what`.
fn usable<T>(what: &str, found: Result<Option<T>, String>, size: impl Fn(&T) -> usize) -> Option<T> {
   match found {
      Ok(Some(found)) if size(&found) <= layout::SCRATCH_CAP => Some(found),
      Ok(Some(found)) => {
         log::warn!("desktop gpui: {what} is {:#x} bytes", size(&found));
         None
      },
      Ok(None) => {
         log::info!("desktop gpui: this build has no {what} to build");
         None
      },
      Err(err) => {
         log::warn!("desktop gpui: {err}, no {what}");
         None
      },
   }
}

fn locate_progress(ix: &crate::located::LazyIndex<'_>) {
   let located = crate::located::get("hosted::progress", || progress::progress(ix))
      .and_then(|found| {
         found
            .map(|p| {
               Ok(Progress {
                  new: sret_wrap(p.new)?,
                  into_any: sret_wrap(p.into_any)?,
                  ..p
               })
            })
            .transpose()
      });
   let Some(found) = usable("ProgressBar", located, |found| found.size) else {
      return;
   };
   // SAFETY: decoded from the native survey, which calls them with these
   // Rust-ABI signatures.
   let symbols = unsafe {
      ProgressSymbols {
         new:          std::mem::transmute::<usize, ProgressNewFn>(found.new),
         into_any:     std::mem::transmute::<usize, IntoAnyFn>(found.into_any),
         value:        found.value,
         min:          found.min,
         max:          found.max,
         size_variant: found.size_variant,
      }
   };
   let _ = PROGRESS.set(symbols);
   log::info!("desktop gpui: resolved ProgressBar builders {found:x?}");
}

fn locate_radio(ix: &crate::located::LazyIndex<'_>) {
   let located = crate::located::get("hosted::radio", || radio::radio(ix)).and_then(|found| {
      found
         .map(|r| {
            Ok(Radio {
               new: sret_wrap(r.new)?,
               option_new: sret_wrap(r.option_new)?,
               value: sret_wrap(r.value)?,
               into_any: sret_wrap(r.into_any)?,
               ..r
            })
         })
         .transpose()
   });
   let Some(found) = usable("RadioGroup", located, |found| found.size) else {
      return;
   };
   if found.id_size > size_of::<ElementIdBuf>() {
      log::warn!("desktop gpui: RadioGroup takes a {:#x}-byte ElementId", found.id_size);
      return;
   }
   // SAFETY: decoded from the report form's radio question, which calls them
   // with these Rust-ABI signatures.
   let symbols = unsafe {
      RadioSymbols {
         id:          found.id,
         new:         std::mem::transmute::<usize, RadioNewFn>(found.new),
         option_new:  std::mem::transmute::<usize, RadioOptionNewFn>(found.option_new),
         value:       std::mem::transmute::<usize, RadioValueFn>(found.value),
         into_any:    std::mem::transmute::<usize, IntoAnyFn>(found.into_any),
         options:     found.options,
         option_size: found.option_size,
         on_change:   found.on_change,
      }
   };
   let _ = RADIO.set(symbols);
   log::info!("desktop gpui: resolved RadioGroup builders {found:x?}");
}

/// Whether this build has a `RadioGroup` to build.
pub fn has_radio() -> bool {
   RADIO.get().is_some()
}

/// `text` as a `String` on Discord's heap, which a builder moving it in
/// frees.
fn host_string(text: &str) -> Option<RawVec> {
   if text.is_empty() {
      return Some([0, 1, 0]);
   }
   let buf = host_alloc(text.len(), 1)?;
   // SAFETY: `buf` holds `text.len()` bytes from Discord's allocator.
   unsafe { std::ptr::copy_nonoverlapping(text.as_ptr(), buf, text.len()) };
   Some([text.len(), buf as usize, text.len()])
}

/// Discord's `RadioGroup` named `name` and `key`, one option per label, showing
/// `chosen`, whose `on_change` calls `vtbl` with `action_id` and the picked
/// option's index as its value. The index is short enough for the
/// `SharedString` Discord hands the closure to hold it inline, so dropping
/// it frees nothing.
pub fn radio(
   name: &'static str,
   key: u64,
   labels: &[&str],
   chosen: Option<usize>,
   vtbl: *const RcFnVtbl,
   action_id: u64,
) -> Option<RawAnyElement> {
   let group = RADIO.get()?;
   let sym = SYMBOLS.get()?;
   let rc_ptr = alloc_rc_u64(action_id)?;
   let options: RawVec = if labels.is_empty() {
      [0, 8, 0]
   } else {
      let buf = host_alloc(labels.len() * group.option_size, 8)?;
      for (at, label) in labels.iter().enumerate() {
         let mut value = host_string(&at.to_string())?;
         let mut label = host_string(label)?;
         // SAFETY: each option goes in its own `option_size` bytes of `buf`,
         // and moves in the two `String`s from Discord's allocator.
         unsafe {
            (group.option_new)(buf.add(at * group.option_size), &raw mut value, &raw mut label);
         }
      }
      [labels.len(), buf as usize, labels.len()]
   };
   let mut a = Raw::zeroed();
   let mut b = Raw::zeroed();
   let mut id = ElementIdBuf::zeroed();
   id.put(group.id.tag_at, group.id.tag);
   id.put(group.id.key, key);
   id.put(group.id.name, SharedString::from_static(name));
   // SAFETY: `new` builds into a buffer `locate_radio` checked fits it and
   // moves the id in. Its options `Vec` is still empty, so the options'
   // replaces it without leaking.
   let control = unsafe {
      (group.new)(&raw mut a, &raw mut id);
      a.put(group.options, options);
      match chosen {
         Some(at) => {
            let mut value = host_string(&at.to_string())?;
            (group.value)(&raw mut b, &raw mut a, &raw mut value);
            &mut b
         },
         None => &mut a,
      }
   };
   // The default `on_change` is `None`, which owns nothing.
   control.put(group.on_change, rc_ptr);
   control.put(group.on_change + 8, vtbl);
   let mut out = MaybeUninit::<RawAnyElement>::uninit();
   // SAFETY: moves the group into a 32-byte `AnyElement`.
   unsafe {
      (group.into_any)(out.as_mut_ptr(), control, sym.caller_loc);
      Some(out.assume_init())
   }
}

/// Whether this build has a `ProgressBar` to build.
pub fn has_progress() -> bool {
   PROGRESS.get().is_some()
}

/// Discord's `ProgressBar`, filled `value` of the way (0 to 1), read out as
/// `label`.
pub fn progress(id: &str, value: f32, label: &str) -> Option<RawAnyElement> {
   let bar = PROGRESS.get()?;
   let sym = SYMBOLS.get()?;
   let id = intern(id);
   let mut label = SharedString::from_str(label);
   let mut raw = Raw::zeroed();
   // SAFETY: `new` builds into a buffer `locate_progress` checked fits it and
   // moves `label` in.
   unsafe { (bar.new)(&raw mut raw, id.as_ptr(), id.len(), &raw mut label, sym.caller_loc) };
   // Discord's own call sites set the range and height in place, which have
   // no setters.
   raw.put(bar.min, 0.0_f32);
   raw.put(bar.max, 1.0_f32);
   raw.put(bar.value, value);
   raw.put(bar.size_variant, DIALOG_BAR);
   let mut out = MaybeUninit::<RawAnyElement>::uninit();
   // SAFETY: moves the bar into a 32-byte `AnyElement`.
   unsafe {
      (bar.into_any)(out.as_mut_ptr(), &raw mut raw, sym.caller_loc);
      Some(out.assume_init())
   }
}

fn locate_segmented(ix: &crate::located::LazyIndex<'_>) {
   let located = crate::located::get("hosted::segmented", || segmented::segmented(ix))
      .and_then(|found| {
         found
            .map(|s| {
               Ok(Segmented {
                  new: sret_wrap(s.new)?,
                  option_new: sret_wrap(s.option_new)?,
                  value: sret_wrap(s.value)?,
                  into_any: sret_wrap(s.into_any)?,
                  ..s
               })
            })
            .transpose()
      });
   let Some(found) = usable("SegmentedControl", located, |found| found.size) else {
      return;
   };
   // SAFETY: decoded from the Go Live quality upsell, which calls them with
   // these Rust-ABI signatures.
   let symbols = unsafe {
      SegmentedSymbols {
         new:         std::mem::transmute::<usize, NewFn>(found.new),
         option_new:  std::mem::transmute::<usize, OptionNewFn>(found.option_new),
         value:       std::mem::transmute::<usize, StrSetterFn>(found.value),
         into_any:    std::mem::transmute::<usize, IntoAnyFn>(found.into_any),
         options:     found.options,
         option_size: found.option_size,
         on_change:   found.on_change,
      }
   };
   let _ = SEGMENTED.set(symbols);
   log::info!("desktop gpui: resolved SegmentedControl builders {found:x?}");
}

/// Whether this build has a `SegmentedControl` to build.
pub fn has_segmented() -> bool {
   SEGMENTED.get().is_some()
}

/// Discord's `SegmentedControl` over `labels`, showing `chosen`, whose
/// `on_change` calls `vtbl` with `action_id` and the picked option's index
/// as its value.
pub fn segmented(
   id: &str,
   labels: &[&str],
   chosen: Option<usize>,
   vtbl: *const RcFnVtbl,
   action_id: u64,
) -> Option<RawAnyElement> {
   let seg = SEGMENTED.get()?;
   let sym = SYMBOLS.get()?;
   let rc_ptr = alloc_rc_u64(action_id)?;
   let id = intern(id);
   let options: RawVec = if labels.is_empty() {
      [0, 8, 0]
   } else {
      let buf = host_alloc(labels.len() * seg.option_size, 8)?;
      for (at, label) in labels.iter().enumerate() {
         let value = intern(&at.to_string());
         let label = intern(label);
         // SAFETY: each option goes in its own `option_size` bytes of `buf`,
         // which Discord's allocator sized for all of them.
         unsafe {
            (seg.option_new)(
               buf.add(at * seg.option_size),
               value.as_ptr(),
               value.len(),
               label.as_ptr(),
               label.len(),
            );
         }
      }
      [labels.len(), buf as usize, labels.len()]
   };
   let mut a = Raw::zeroed();
   let mut b = Raw::zeroed();
   // SAFETY: `new` builds into a buffer `locate_segmented` checked fits it,
   // and its `Vec` of options is still empty, so the options' `Vec` replaces
   // it without leaking. Discord's allocator owns `buf`, so the control frees
   // it as its own.
   let control = unsafe {
      (seg.new)(&raw mut a, id.as_ptr(), id.len());
      a.put(seg.options, options);
      match chosen {
         Some(at) => {
            let value = intern(&at.to_string());
            (seg.value)(&raw mut b, &raw mut a, value.as_ptr(), value.len());
            &mut b
         },
         None => &mut a,
      }
   };
   // The default `on_change` is `None`, which owns nothing.
   control.put(seg.on_change, rc_ptr);
   control.put(seg.on_change + 8, vtbl);
   let mut out = MaybeUninit::<RawAnyElement>::uninit();
   // SAFETY: moves the control into a 32-byte `AnyElement`.
   unsafe {
      (seg.into_any)(out.as_mut_ptr(), control, sym.caller_loc);
      Some(out.assume_init())
   }
}

#[cfg(test)]
mod tests {
   use super::{
      hsv_to_rgb,
      rgb_to_hsv,
   };

   #[test]
   fn colors_read_back_as_set() {
      for rgb in (0..=0xFF_FFFF).step_by(7).chain([0xFF_FFFF]) {
         assert_eq!(hsv_to_rgb(rgb_to_hsv(rgb)), rgb, "{rgb:06x}");
      }
   }

   #[test]
   fn hues_go_round_in_degrees() {
      let hsv = |rgb| rgb_to_hsv(rgb).map(f32::to_bits);
      assert_eq!(hsv(0xFF_0000), [0.0_f32, 1.0, 1.0].map(f32::to_bits));
      assert_eq!(hsv(0x00_FF00), [120.0_f32, 1.0, 1.0].map(f32::to_bits));
      assert_eq!(hsv(0x00_00FF), [240.0_f32, 1.0, 1.0].map(f32::to_bits));
      assert_eq!(hsv(0x00_0000), [0.0_f32, 0.0, 0.0].map(f32::to_bits));
      assert_eq!(hsv_to_rgb([360.0, 1.0, 1.0]), 0xFF_0000);
      assert_eq!(hsv_to_rgb([300.0, 1.0, 1.0]), 0xFF_00FF);
      assert_eq!(hsv_to_rgb([0.0, 0.0, 0.5]), 0x80_8080);
   }
}
