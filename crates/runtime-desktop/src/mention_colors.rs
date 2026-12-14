//! Colors user mentions in message bodies with the colors message accessories
//! give them (`mentionColors`), through Discord's markup run style copy
//! ([`phoenix_sigs::locate::mention_color`]).
//!
//! Discord draws a mention of a colored role in that role's color and every
//! other mention in the theme's mention colors. After the style copy, a user
//! mention run whose link names a user a plugin colored becomes a colored role
//! run, so Discord draws its pill in that color, and still falls back to the
//! theme colors when the user turned role colors off.

use std::sync::OnceLock;

use phoenix_hook::image::Image;
use phoenix_sigs::locate::mention_color::{
   self,
   MentionStyle,
};

/// `fn(out: &mut Style, tree: &Tree, offset: usize) -> &mut Style`.
type StyleAtFn = unsafe extern "C" fn(*mut u8, *const u8, usize) -> *mut u8;

static STYLE_AT: OnceLock<StyleAtFn> = OnceLock::new();
static FOUND: OnceLock<MentionStyle> = OnceLock::new();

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
   let _ = FOUND.set(found);
   let detour = style_at_detour as *const () as usize;
   // SAFETY: runs before Discord's threads; `detour` has the style copy's ABI.
   // Only the markup layout's call is hooked, since other surfaces share the
   // copy.
   if let Some(orig) =
      unsafe { crate::hook_call::<StyleAtFn>(image, found.site, detour, "mention colors") }
   {
      let _ = STYLE_AT.set(orig);
      log::info!("mention colors: hooked style copy @ {:#x}", found.site);
   }
}

unsafe extern "C" fn style_at_detour(out: *mut u8, tree: *const u8, offset: usize) -> *mut u8 {
   // SAFETY: forwards to Discord's style copy with its own arguments.
   let ret = unsafe { STYLE_AT.wait()(out, tree, offset) };
   if let Some(found) = FOUND.get() {
      // SAFETY: `out` now holds the copied style and `tree` is the body tree
      // Discord passed, both laid out as the locator found.
      unsafe { recolor(found, out, tree, offset) };
   }
   ret
}

/// Turns the plain mention run at `offset` into a colored role run when its
/// link names a user that a message accessory colors.
///
/// # Safety
///
/// `out` is the style the copy just wrote and `tree` the tree it read, with the
/// fields at the offsets in `found`.
unsafe fn recolor(found: &MentionStyle, out: *mut u8, tree: *const u8, offset: usize) {
   let message = crate::accessories::current_rendering_message_id();
   if message == 0 || !crate::accessories::active() {
      return;
   }
   // SAFETY: the kind is a u32 inside the copied style.
   let kind = unsafe { out.add(found.kind).cast::<u32>().read_unaligned() };
   if kind != found.plain {
      return;
   }
   // SAFETY: the links Vec's pointer and length sit in the tree.
   let (links, count) = unsafe {
      (
         tree.add(found.links).cast::<*const u8>().read_unaligned(),
         tree.add(found.links + 8).cast::<usize>().read_unaligned(),
      )
   };
   if links.is_null() || found.link_size < 8 {
      return;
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
      return;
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
      return;
   };
   let rgb = color & 0x00FF_FFFF;
   // Discord treats a role color of 0 as none, so black keeps its own colors.
   if rgb == 0 {
      return;
   }
   // SAFETY: both fields are u32s inside the copied style.
   unsafe {
      out.add(found.kind)
         .cast::<u32>()
         .write_unaligned(found.colored);
      out.add(found.color).cast::<u32>().write_unaligned(rgb);
   }
}
