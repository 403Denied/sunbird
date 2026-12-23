//! User mentions in messages on macOS. The current build looks a text
//! position's style up inline, so there is no one function to answer for a
//! mention. A user's mention becomes a role's in the markup itself instead, as
//! the chat layout or a painter is about to read it.

use std::sync::{
   OnceLock,
   atomic::{
      AtomicBool,
      AtomicU32,
      Ordering,
   },
};

use phoenix_hook::{
   arm64::{
      self,
      Regs,
   },
   image::Image,
};
use phoenix_runtime::RoleColorPlace;
use phoenix_sigs::locate::role_colors::{
   self,
   MentionRuns,
};

/// The tags of a style's mention.
const ROLE: u32 = 0;
const PLAIN: u32 = 2;
/// More runs or links than any message has.
const MOST: usize = 16_384;

struct Hook {
   found:    MentionRuns,
   _readers: Vec<phoenix_hook::Observed>,
}

static HOOK: OnceLock<Hook> = OnceLock::new();
/// Whether a mention was ever colored, so markup may need putting back.
static COLORED: AtomicBool = AtomicBool::new(false);

pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let found = match crate::located::get("role_colors::mention_runs", || {
      role_colors::mention_runs(ix)
   }) {
      Ok(found) => found,
      Err(err) => {
         log::warn!("role colors: {err}, mentions keep their color");
         return;
      },
   };
   let mut readers = Vec::with_capacity(found.readers.len());
   for &reader in &found.readers {
      // SAFETY: the locator found each reader's entry, whose call the observer
      // leaves as it is.
      match unsafe { arm64::observe(image, reader, reading, 0) } {
         Ok(observed) => readers.push(observed),
         Err(err) => {
            log::warn!("role colors: mention hook failed: {err}");
            // The first is the chat layout, which draws the messages.
            if readers.is_empty() {
               return;
            }
         },
      }
   }
   log::info!("role colors: hooked {} readers of mentions", readers.len());
   let _ = HOOK.set(Hook {
      found,
      _readers: readers,
   });
}

pub fn ready() -> bool {
   HOOK.get().is_some()
}

extern "C" fn reading(_: usize, regs: &Regs) {
   let Some(hook) = HOOK.get() else {
      return;
   };
   let shown = super::shows(RoleColorPlace::Mentions);
   if !shown && !COLORED.load(Ordering::Acquire) {
      return;
   }
   let message = crate::accessories::current_rendering_message_id();
   if shown && message == 0 {
      return;
   }
   let color = |user| {
      shown
         .then(|| super::Label::Mention(message, user).color())
         .flatten()
         .map(|color| super::mention(color, message))
   };
   let Ok(markup) = usize::try_from(regs.x[0]) else {
      return;
   };
   // SAFETY: the locator found that every reader takes live markup first, and
   // where markup keeps its runs and links.
   unsafe {
      recolor(
         &hook.found,
         std::ptr::with_exposed_provenance(markup),
         color,
      );
   }
}

/// Gives the user mentions of `markup` the color `color` has for each user, as
/// a role's mention, and makes the ones it has none for plain.
///
/// # Safety
///
/// `markup` is live and laid out as `found` says.
unsafe fn recolor(found: &MentionRuns, markup: *const u8, color: impl Fn(u64) -> Option<u32>) {
   // SAFETY: forwarded from the caller. Both are live `Vec`s, whose pointer
   // and count the locator decoded from Discord's own reads of them.
   let (runs, links) = unsafe {
      (
         records(markup, found.runs, found.run),
         records(markup, found.links, found.link),
      )
   };
   if links.len() == 0 {
      return;
   }
   let mut at = 0_usize;
   for run in runs {
      // SAFETY: a run opens with the length of its text, and keeps the two
      // aligned words of its mention inside its `found.run` bytes. Views are
      // laid out and painted on one thread.
      let (len, tag, rgb) = unsafe {
         (
            run.cast::<usize>().read_unaligned(),
            AtomicU32::from_ptr(run.offset(found.tag).cast_mut().cast()),
            AtomicU32::from_ptr(run.offset(found.color).cast_mut().cast()),
         )
      };
      let start = at;
      at = at.saturating_add(len);
      let own = tag.load(Ordering::Relaxed);
      if !matches!(own, ROLE | PLAIN) {
         continue;
      }
      // SAFETY: as for the links above.
      let Some(user) = links
         .clone()
         .find_map(|link| unsafe { user_over(found, link, start, at) })
      else {
         continue;
      };
      if let Some(color) = color(user) {
         COLORED.store(true, Ordering::Release);
         rgb.store(color, Ordering::Relaxed);
         tag.store(ROLE, Ordering::Release);
      } else if own == ROLE {
         tag.store(PLAIN, Ordering::Release);
      }
   }
}

/// The records of `size` bytes in the `Vec` whose pointer is `at` bytes into
/// `markup`.
///
/// # Safety
///
/// `markup` is live and keeps that pointer there, with the count after it.
unsafe fn records(
   markup: *const u8,
   at: isize,
   size: usize,
) -> impl ExactSizeIterator<Item = *const u8> + Clone {
   // SAFETY: forwarded from the caller.
   let [first, count] = unsafe { markup.offset(at).cast::<[usize; 2]>().read_unaligned() };
   let count = if first == 0 || count > MOST { 0 } else { count };
   let first = std::ptr::with_exposed_provenance::<u8>(first);
   (0..count).map(move |i| first.wrapping_add(i * size))
}

/// The user whose mention `link` is, when it covers all of `start..end`.
///
/// # Safety
///
/// `link` is a live link of the markup `found` describes.
unsafe fn user_over(found: &MentionRuns, link: *const u8, start: usize, end: usize) -> Option<u64> {
   // SAFETY: a link is a range, a kind and what the kind carries.
   unsafe {
      let [from, to] = link.cast::<[usize; 2]>().read_unaligned();
      if start < from || end > to {
         return None;
      }
      let [kind, id] = link.offset(found.kind).cast::<[u64; 2]>().read_unaligned();
      (kind == found.user).then_some(id)
   }
}

#[cfg(test)]
mod tests {
   use std::sync::atomic::AtomicU64;

   use super::*;

   const FOUND: MentionRuns = MentionRuns {
      readers: Vec::new(),
      runs:    0,
      run:     24,
      tag:     8,
      color:   12,
      links:   16,
      link:    32,
      kind:    16,
      user:    6,
   };

   #[test]
   fn user_mentions_become_role_mentions_and_back() {
      const NONE: u32 = u32::MAX;
      let word = |tag: u32, color: u32| u64::from(tag) | u64::from(color) << 32;
      // Plain text, a user's mention, a channel's and one of a user without a
      // color, then a run that runs past its link.
      let runs = [
         [5_u64, word(NONE, 0), 0],
         [4, word(PLAIN, 0), 0],
         [3, word(PLAIN, 0), 0],
         [4, word(PLAIN, 0), 0],
         [6, word(PLAIN, 0), 0],
      ]
      .map(|run| run.map(AtomicU64::new));
      let links = [[5_u64, 9, 6, 70], [9, 12, 3, 70], [12, 16, 6, 71], [
         16, 20, 6, 70,
      ]];
      let markup = [
         runs.as_ptr().expose_provenance(),
         runs.len(),
         links.as_ptr().expose_provenance(),
         links.len(),
      ];
      let tags = || runs.each_ref().map(|run| run[1].load(Ordering::Relaxed));
      let plain = [NONE, PLAIN, PLAIN, PLAIN, PLAIN].map(|tag| word(tag, 0));

      // SAFETY: `markup` is laid out as `FOUND` says.
      unsafe {
         recolor(&FOUND, markup.as_ptr().cast(), |user| {
            (user == 70).then_some(0x12_3456)
         });
      }
      let mut colored = plain;
      colored[1] = word(ROLE, 0x12_3456);
      assert_eq!(tags(), colored);

      // SAFETY: as above.
      unsafe { recolor(&FOUND, markup.as_ptr().cast(), |_| None) };
      colored[1] = word(PLAIN, 0x12_3456);
      assert_eq!(tags(), colored);
   }
}
