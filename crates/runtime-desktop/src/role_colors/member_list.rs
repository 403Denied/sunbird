//! Role headers in the member list, which Discord draws in one color.

use std::{
   cell::Cell,
   ffi::c_void,
   sync::OnceLock,
};

#[cfg(target_arch = "aarch64")]
use phoenix_hook::arm64::{
   self as entry_hook,
   Regs,
};
use phoenix_hook::image::Image;
#[cfg(x86_desktop)]
use phoenix_hook::x86::{
   self as entry_hook,
   Regs,
};
use phoenix_runtime::RoleColorPlace;
use phoenix_sigs::locate::role_colors::{
   self,
   GROUP_GUILD,
};

type TextColor = unsafe extern "C" fn(*mut c_void, u32) -> *mut c_void;

struct Hook {
   color:   TextColor,
   _header: phoenix_hook::Observed,
}

static HOOK: OnceLock<Hook> = OnceLock::new();

thread_local! {
   /// The color of the role whose header is being built.
   static ROLE: Cell<Option<u32>> = const { Cell::new(None) };
}

pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let found = crate::located::get("role_colors::member_group", || {
      role_colors::member_group(ix, crate::located::HEADER_TEXT.get(ix)?.color)
   });
   let group = match found {
      Ok(found) => found,
      Err(err) => {
         log::warn!("role colors: {err}, role headers keep their color");
         return;
      },
   };
   // SAFETY: the locator found the header's entry, whose call the observer
   // leaves as it is.
   let header = match unsafe { entry_hook::observe(image, group.header, entered, 0) } {
      Ok(header) => header,
      Err(err) => {
         log::warn!("role colors: role header hook failed: {err}");
         return;
      },
   };
   // SAFETY: runs before Discord's threads; the detour has the setter's ABI.
   let color = unsafe {
      super::hook_call::<TextColor>(
         image,
         group.color,
         color_detour as *const () as usize,
         "role colors: role headers",
      )
   };
   if let Some(color) = color {
      let _ = HOOK.set(Hook {
         color,
         _header: header,
      });
      log::info!("role colors: hooked role headers @ {:#x}", group.header);
   }
}

pub fn ready() -> bool {
   HOOK.get().is_some()
}

extern "C" fn entered(_: usize, regs: &Regs) {
   let color = HOOK
      .get()
      .filter(|_| super::shows(RoleColorPlace::MemberList))
      .and_then(|_| {
         // SAFETY: the header opens with a role id's text, or a word for the
         // members in none, and its length. The locator verified the server.
         let (id, guild) = unsafe {
            let arg = |slot| crate::members::entry_arg(regs, slot);
            let len = usize::try_from(arg(1)).ok()?;
            if arg(0) == 0 || !(1..=20).contains(&len) || arg(GROUP_GUILD) != 1 {
               return None;
            }
            let id = std::slice::from_raw_parts(
               std::ptr::with_exposed_provenance::<u8>(usize::try_from(arg(0)).ok()?),
               len,
            );
            (id, arg(GROUP_GUILD + 1))
         };
         let role = std::str::from_utf8(id).ok()?.parse().ok()?;
         super::Label::Role(guild, role).color().map(|color| super::text(color, None))
      });
   ROLE.set(color);
}

unsafe extern "C" fn color_detour(node: *mut c_void, own: u32) -> *mut c_void {
   // SAFETY: the setter's own arguments.
   unsafe { (HOOK.wait().color)(node, ROLE.take().unwrap_or(own)) }
}
