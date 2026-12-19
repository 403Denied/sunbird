//! Colors user mentions in message bodies with the colors message accessories
//! give them (`mentionColors`), through Discord's markup run style copy
//! ([`phoenix_sigs::locate::mention_color`]).
//!
//! Discord draws a mention of a colored role in that role's color and every
//! other mention in the theme's mention colors. After the style copy, a user
//! mention run whose link names a user a plugin colored becomes a colored role
//! run, so Discord draws its pill in that color, and still falls back to the
//! theme colors when the user turned role colors off.
//!
//! Discord hovers every mention but a role's with a dot in a fixed blue, so
//! the layout's hover for a run recolored here is swapped for the shade of its
//! color that a role mention with a dot hovers in.

#[cfg(arm64_desktop)]
use std::sync::atomic::{
   AtomicUsize,
   Ordering,
};
use std::{
   cell::Cell,
   sync::OnceLock,
};

use phoenix_hook::image::Image;
use phoenix_sigs::locate::mention_color::{
   self,
   MentionHover,
   MentionStyle,
};

/// `fn(out: &mut Style, tree: &Tree, offset: usize) -> &mut Style`.
type StyleAtFn = unsafe extern "C" fn(*mut u8, *const u8, usize) -> *mut u8;

/// `fn(element, built, hover: &Hover) -> element`, applying a run's hover.
type ApplyHoverFn = unsafe extern "C" fn(*mut u8, *mut u8, *mut u8) -> *mut u8;
/// `fn(out: &mut Option<Hsla>, cx, 1, 0xRRGGBB) -> out`.
type RoleColorFn = unsafe extern "C" fn(*mut u8, *const u8, u32, u32) -> *mut u8;
/// `fn(out: &mut Hsla, color: &Hsla, true) -> out`.
type ShadeFn = unsafe extern "C" fn(*mut u8, *const u8, bool) -> *mut u8;

static STYLE_AT: OnceLock<StyleAtFn> = OnceLock::new();
static FOUND: OnceLock<MentionStyle> = OnceLock::new();
static APPLY_HOVER: OnceLock<(ApplyHoverFn, MentionHover)> = OnceLock::new();

std::thread_local! {
   /// The style copy the layout on this thread last recolored, until the next
   /// copy into the same place, which the run's hover reads after it.
   static RECOLORED: Cell<usize> = const { Cell::new(0) };
}

/// Discord's `Hsla`, four `f32`s it reads aligned.
#[repr(C, align(16))]
struct Hsla([u8; 16]);

/// Links one body is searched through, so a broken tree cannot stall a frame.
const MAX_LINKS: usize = 4096;

pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let found = match crate::located::get("mention_color::mention_style", || {
      mention_color::mention_style(ix)
   }) {
      Ok(found) => found,
      Err(err) => {
         log::warn!("mention colors: {err}");
         return;
      },
   };
   let hover = match crate::located::get("mention_color::mention_hover", || {
      mention_color::mention_hover(ix, &found)
   }) {
      Ok(hover) => hover,
      Err(err) => {
         log::warn!("mention colors: {err}");
         return;
      },
   };
   let Some((style_at, apply_hover)) = hook(image, &found, &hover) else {
      return;
   };
   let _ = STYLE_AT.set(style_at);
   let _ = APPLY_HOVER.set((apply_hover, hover));
   let _ = FOUND.set(found);
   log::info!(
      "mention colors: hooked style copy @ {:#x}, hover @ {:#x}",
      found.site,
      hover.site
   );
}

/// Hooks the layout's calls to the style copy and the hover, returning their
/// originals.
#[cfg(x86_desktop)]
fn hook(
   image: &Image<'static>,
   found: &MentionStyle,
   hover: &MentionHover,
) -> Option<(StyleAtFn, ApplyHoverFn)> {
   // A recolored run without its hover would hover in Discord's blue, so both
   // calls are hooked or neither. Only the markup layout's calls are, since
   // other surfaces share the style copy.
   let calls = [
      (found.site, style_at_detour as *const () as usize),
      (hover.site, apply_hover_detour as *const () as usize),
   ];
   // SAFETY: runs before Discord's threads; each detour takes its call's
   // arguments.
   let [style_at, apply_hover] = unsafe { crate::hook_calls(image, calls, &[], "mention colors") }?;
   // SAFETY: the calls' own targets, with the ABIs the locator matched at
   // them.
   Some(unsafe {
      (
         std::mem::transmute::<usize, StyleAtFn>(style_at),
         std::mem::transmute::<usize, ApplyHoverFn>(apply_hover),
      )
   })
}

/// Return addresses of the layout's own calls, which arm64 hooks at the
/// callees' entries since it has no call-site hook.
#[cfg(arm64_desktop)]
static STYLE_AT_RETURN: AtomicUsize = AtomicUsize::new(0);
#[cfg(arm64_desktop)]
static HOVER_RETURN: AtomicUsize = AtomicUsize::new(0);

/// arm64's `role_color` and `shade` return through `x8`, so the hover calls
/// them through thunks taking the slot first.
#[cfg(arm64_desktop)]
static SRET_CALLS: OnceLock<(RoleColorFn, ShadeFn)> = OnceLock::new();

#[cfg(arm64_desktop)]
fn hook(
   image: &Image<'static>,
   found: &MentionStyle,
   hover: &MentionHover,
) -> Option<(StyleAtFn, ApplyHoverFn)> {
   let apply_hover = image
      .read(hover.site, 4)
      .and_then(|bytes| bytes.try_into().ok())
      .map(|word| phoenix_hook::arm64::decode(u32::from_le_bytes(word), hover.site));
   let Some(phoenix_hook::arm64::Insn::Bl {
      target: apply_hover,
   }) = apply_hover
   else {
      log::warn!(
         "mention colors: the hover call @ {:#x} is not a bl",
         hover.site
      );
      return None;
   };
   let (Some(role_color), Some(shade)) = (
      phoenix_hook::image::sret_caller(hover.role_color),
      phoenix_hook::image::sret_caller(hover.shade),
   ) else {
      log::warn!("mention colors: no memory for the color thunks");
      return None;
   };
   // SAFETY: thunks onto the functions the locator matched, taking the slot
   // first as these types do.
   let calls = unsafe {
      (
         std::mem::transmute::<usize, RoleColorFn>(role_color),
         std::mem::transmute::<usize, ShadeFn>(shade),
      )
   };
   let _ = SRET_CALLS.set(calls);
   STYLE_AT_RETURN.store(found.site + 4, Ordering::Release);
   HOVER_RETURN.store(hover.site + 4, Ordering::Release);
   // The hover first: alone it changes nothing, since it only shades runs the
   // style copy's detour recolored.
   // SAFETY: runs before Discord's threads; the detour takes the hover call's
   // slot and two arguments, then the return address.
   let apply_hover = match unsafe {
      image.hook_sret_entry(
         apply_hover,
         apply_hover_detour as *const () as usize,
         Some(3),
      )
   } {
      Ok(original) => original,
      Err(err) => {
         log::warn!("mention colors: hover: {err}");
         return None;
      },
   };
   // SAFETY: as above, for the style copy.
   let style_at = match unsafe {
      image.hook_sret_entry(
         found.style_at,
         style_at_detour as *const () as usize,
         Some(3),
      )
   } {
      Ok(original) => original,
      Err(err) => {
         log::warn!("mention colors: style copy: {err}");
         return None;
      },
   };
   // SAFETY: the hooks' originals behind thunks taking the slot first.
   Some(unsafe {
      (
         std::mem::transmute::<usize, StyleAtFn>(style_at),
         std::mem::transmute::<usize, ApplyHoverFn>(apply_hover),
      )
   })
}

unsafe extern "C" fn apply_hover_detour(
   element: *mut u8,
   built: *mut u8,
   hover: *mut u8,
   ret: usize,
) -> *mut u8 {
   let (orig, found) = APPLY_HOVER.wait();
   #[cfg(arm64_desktop)]
   let ours = ret == HOVER_RETURN.load(Ordering::Acquire);
   #[cfg(not(arm64_desktop))]
   let ours = {
      let _ = ret;
      true
   };
   if ours && !hover.is_null() {
      // SAFETY: `hover` is the run's hover in the layout's frame, which holds
      // the run's style and `cx` at the offsets the locator read.
      unsafe { shade_hover(found, hover) };
   }
   // SAFETY: forwards the call's own arguments.
   unsafe { orig(element, built, hover) }
}

/// Swaps Discord's blue hover of a run recolored here for the shade of its
/// color, as Discord shades a role mention with a dot.
///
/// # Safety
///
/// `hover` is the run's hover in the layout's frame, laid out as in `found`.
unsafe fn shade_hover(found: &MentionHover, hover: *mut u8) {
   let Some(style) = FOUND.get() else {
      return;
   };
   let run = hover.wrapping_offset(found.style_from);
   let recolored = RECOLORED.with(Cell::get);
   if recolored == 0 || run.addr() != recolored {
      return;
   }
   // SAFETY: the hover's tag, the run's style and `cx`'s pointer are in the
   // frame.
   let (tag, rgb, cx) = unsafe {
      (
         hover.cast::<u32>().read_unaligned(),
         run.add(style.color).cast::<u32>().read_unaligned(),
         hover
            .wrapping_offset(found.cx_from)
            .cast::<*const u8>()
            .read_unaligned(),
      )
   };
   if tag != found.tag_blue || rgb == 0 || cx.is_null() {
      return;
   }
   let cx = cx.wrapping_add(found.cx_offset);
   let Some((role_color, shade)) = color_calls(found) else {
      return;
   };
   let mut color = [0u8; 20];
   // SAFETY: `color` has room for the option, `cx` is the layout's own.
   unsafe { role_color(color.as_mut_ptr(), cx, 1, rgb) };
   if color[..4] != 1u32.to_ne_bytes() {
      return;
   }
   let mut hsla = Hsla([0; 16]);
   hsla.0.copy_from_slice(&color[4..]);
   // SAFETY: the shade goes where Discord's role path writes it, and the tag
   // and flag are set as that path sets them.
   unsafe {
      shade(hover.add(found.shade_at), hsla.0.as_ptr(), true);
      hover.cast::<u32>().write_unaligned(found.tag_role);
      hover.add(found.flag_at).write(0);
   }
}

/// `role_color` and `shade` as the hover calls them, the slot first.
#[cfg(x86_desktop)]
fn color_calls(found: &MentionHover) -> Option<(RoleColorFn, ShadeFn)> {
   // SAFETY: the locator matched both functions' signatures at Discord's own
   // calls; `color` holds an `Option<Hsla>` (a `u32` tag, then the color).
   Some(unsafe {
      (
         std::mem::transmute::<usize, RoleColorFn>(found.role_color),
         std::mem::transmute::<usize, ShadeFn>(found.shade),
      )
   })
}

#[cfg(arm64_desktop)]
fn color_calls(_: &MentionHover) -> Option<(RoleColorFn, ShadeFn)> {
   SRET_CALLS.get().copied()
}

unsafe extern "C" fn style_at_detour(
   out: *mut u8,
   tree: *const u8,
   offset: usize,
   at: usize,
) -> *mut u8 {
   // SAFETY: forwards to Discord's style copy with its own arguments.
   let ret = unsafe { STYLE_AT.wait()(out, tree, offset) };
   #[cfg(arm64_desktop)]
   if at != STYLE_AT_RETURN.load(Ordering::Acquire) {
      return ret;
   }
   #[cfg(not(arm64_desktop))]
   let _ = at;
   // SAFETY: `out` now holds the copied style and `tree` is the body tree
   // Discord passed, both laid out as the locator found.
   let recolored = FOUND
      .get()
      .is_some_and(|found| unsafe { recolor(found, out, tree, offset) });
   RECOLORED.with(|last| {
      if recolored {
         last.set(out.addr());
      } else if last.get() == out.addr() {
         last.set(0);
      }
   });
   ret
}

/// Turns the plain mention run at `offset` into a colored role run when its
/// link names a user that a message accessory colors, returning whether it
/// did.
///
/// # Safety
///
/// `out` is the style the copy just wrote and `tree` the tree it read, with the
/// fields at the offsets in `found`.
unsafe fn recolor(found: &MentionStyle, out: *mut u8, tree: *const u8, offset: usize) -> bool {
   let message = crate::accessories::current_rendering_message_id();
   if message == 0 || !crate::accessories::active() {
      return false;
   }
   // SAFETY: the kind is a u32 inside the copied style.
   let kind = unsafe { out.add(found.kind).cast::<u32>().read_unaligned() };
   if kind != found.plain {
      return false;
   }
   // SAFETY: the links Vec's pointer and length sit in the tree.
   let (links, count) = unsafe {
      (
         tree.add(found.links).cast::<*const u8>().read_unaligned(),
         tree.add(found.links + 8).cast::<usize>().read_unaligned(),
      )
   };
   if links.is_null() || found.link_size < 8 {
      return false;
   }
   let Some(link) = (0..count.min(MAX_LINKS))
      .map(|i| {
         // SAFETY: `i` is below the Vec's length.
         unsafe { links.add(i * found.link_size) }
      })
      .find(|&link| {
         // SAFETY: each link starts with its byte range.
         let (start, end) = unsafe {
            (
               link.add(found.link_start).cast::<usize>().read_unaligned(),
               link.add(found.link_end).cast::<usize>().read_unaligned(),
            )
         };
         (start..end).contains(&offset)
      })
   else {
      return false;
   };
   // The link's action holds the mentioned user's id in one of its words; the
   // range words are offsets, never ids a plugin names.
   let words = (0..found.link_size / 8)
      .map(|i| i * 8)
      .filter(|&at| at != found.link_start && at != found.link_end)
      // SAFETY: every word lies inside the link.
      .map(|at| unsafe { link.add(at).cast::<u64>().read_unaligned() })
      .collect::<Vec<_>>();
   let Some(color) = crate::accessories::mention_color(message, |user| words.contains(&user))
   else {
      return false;
   };
   let rgb = color & 0x00FF_FFFF;
   // Discord treats a role color of 0 as none, so black keeps its own colors.
   if rgb == 0 {
      return false;
   }
   // SAFETY: both fields are u32s inside the copied style.
   unsafe {
      out.add(found.kind)
         .cast::<u32>()
         .write_unaligned(found.colored);
      out.add(found.color).cast::<u32>().write_unaligned(rgb);
   }
   true
}
