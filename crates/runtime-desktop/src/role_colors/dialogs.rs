//! Reaction and poll rows both ask for an avatar before laying out the name.
//! Keep only the resolved color between those two calls. Newer builds no
//! longer keep a reference to the person by the time they lay out the name.

use std::{
   cell::Cell,
   ffi::c_void,
   sync::OnceLock,
};

use phoenix_hook::image::Image;
use phoenix_runtime::RoleColorPlace;
use phoenix_sigs::{
   Found,
   locate::role_colors::{
      self,
      DialogName,
   },
};

type Avatar = unsafe extern "C" fn(*mut c_void, *const u8, u64, u64, *mut c_void) -> *mut c_void;
type Line = unsafe extern "C" fn(*mut c_void) -> *mut c_void;
type TextColor = unsafe extern "C" fn(*mut c_void, u32) -> *mut c_void;

pub struct Dialog {
   place:  RoleColorPlace,
   avatar: OnceLock<(Avatar, Option<isize>)>,
   line:   OnceLock<(Line, TextColor)>,
}
pub static REACTORS: Dialog = Dialog::new(RoleColorPlace::Reactors);
pub static VOTERS: Dialog = Dialog::new(RoleColorPlace::PollVoters);

thread_local! {
   static REACTOR: Cell<Option<u32>> = const { Cell::new(None) };
   static VOTER: Cell<Option<u32>> = const { Cell::new(None) };
}

pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let Ok(text) = crate::located::HEADER_TEXT.get(ix) else {
      return;
   };
   let reactor = crate::located::get("role_colors::reactor_name", || {
      role_colors::reactor_name(ix)
   });
   let voter = crate::located::get("role_colors::voter_name", || role_colors::voter_name(ix));
   let reactor = REACTORS.install(image, reactor, avatar::<false>);
   let voter = VOTERS.install(image, voter, avatar::<true>);
   let names = [
      reactor.map(|site| (&REACTORS, site, name::<false> as Line)),
      voter.map(|site| (&VOTERS, site, name::<true> as Line)),
   ];
   // SAFETY: the single-line setter and the header color setter take the same
   // text node, and both are calls in the rows, located before any view
   // renders.
   unsafe {
      let color = std::mem::transmute::<usize, TextColor>(text.color);
      hook_names(image, &names, color);
   }
}

/// Hooks each row's call of the single-line setter.
///
/// # Safety
///
/// Each site is such a call, and `color` takes the setter's node.
#[cfg(x86_desktop)]
unsafe fn hook_names(
   image: &Image<'static>,
   names: &[Option<(&Dialog, usize, Line)>],
   color: TextColor,
) {
   for &(row, site, line) in names.iter().flatten() {
      // SAFETY: forwarded from the caller.
      if let Some(orig) =
         unsafe { crate::hook_call::<Line>(image, site, line as usize, "dialog name") }
      {
         let _ = row.line.set((orig, color));
      }
   }
}

/// Hooks each row's call of the single-line setter. Both reach the one entry,
/// which takes a single hook.
///
/// # Safety
///
/// Each site is such a call, and `color` takes the setter's node.
#[cfg(target_arch = "aarch64")]
unsafe fn hook_names(
   image: &Image<'static>,
   names: &[Option<(&Dialog, usize, Line)>],
   color: TextColor,
) {
   let calls = names
      .iter()
      .flatten()
      .map(|&(_, site, line)| (site, line as usize))
      .collect::<Vec<_>>();
   if calls.is_empty() {
      return;
   }
   // SAFETY: forwarded from the caller.
   if let Some(orig) = unsafe { crate::typed::<Line>(image.hook_calls(&calls), "dialog names") } {
      for (row, ..) in names.iter().flatten() {
         let _ = row.line.set((orig, color));
      }
   }
}

impl Dialog {
   const fn new(place: RoleColorPlace) -> Self {
      Self {
         place,
         avatar: OnceLock::new(),
         line: OnceLock::new(),
      }
   }

   pub fn ready(&self) -> bool {
      self.line.get().is_some()
   }

   /// Hooks the row's avatar and returns the call that lays out its name.
   fn install(
      &self,
      image: &Image<'static>,
      found: Found<DialogName>,
      avatar: Avatar,
   ) -> Option<usize> {
      let found = match found {
         Ok(found) => found,
         Err(err) => {
            log::warn!("role colors: {err}");
            return None;
         },
      };
      // SAFETY: a call in this row, located before any view renders. The avatar
      // receives the person and the optional guild.
      let orig = unsafe {
         super::hook_sret_call::<Avatar>(image, found.avatar, avatar as usize, "dialog avatar")
      }?;
      let _ = self.avatar.set((orig, found.user));
      Some(found.site)
   }
}

fn dialog<const POLL: bool>() -> (
   &'static Dialog,
   &'static std::thread::LocalKey<Cell<Option<u32>>>,
) {
   if POLL {
      (&VOTERS, &VOTER)
   } else {
      (&REACTORS, &REACTOR)
   }
}

unsafe extern "C" fn avatar<const POLL: bool>(
   out: *mut c_void,
   person: *const u8,
   some: u64,
   guild: u64,
   cx: *mut c_void,
) -> *mut c_void {
   let (row, pending) = dialog::<POLL>();
   let (original, user) = row.avatar.wait();
   let color = if some == 1 && super::shows(row.place) && !person.is_null() {
      let user = user.map_or(person.addr() as u64, |at| {
         // SAFETY: the same user field the avatar call reads from its second
         // argument.
         unsafe { person.offset(at).cast::<u64>().read_unaligned() }
      });
      super::member_color(guild, user)
   } else {
      None
   };
   // SAFETY: forwarded unchanged.
   let result = unsafe { original(out, person, some, guild, cx) };
   pending.set(color);
   result
}

unsafe extern "C" fn name<const POLL: bool>(node: *mut c_void) -> *mut c_void {
   let (row, pending) = dialog::<POLL>();
   let (original, set) = row.line.wait();
   let color = pending.take();
   // SAFETY: the node belongs to this call and both setters return it.
   unsafe {
      let node = original(node);
      if let Some(rgb) = color
         && super::shows(row.place)
      {
         return set(node, rgb);
      }
      node
   }
}
