//! The client's own delete, hooked so a plugin can keep the message's row in
//! place ([`phoenix_runtime::pending_delete`]).

use std::ptr::NonNull;

use phoenix_hook::{
   Hook,
   Inline,
};
use phoenix_sigs::locate::{
   Family,
   pending,
};

pub fn install() {
   let Some(state) = phoenix_runtime::state() else {
      return;
   };
   let found = match crate::located::get("pending_delete", &state.image, true, |ix| {
      pending::pending_delete(ix, Family::Mobile)
   }) {
      Ok(found) => found,
      Err(err) => {
         log::warn!("pending delete: {err}, your own deleted messages leave the screen");
         return;
      },
   };
   let attach = |target: usize, detour: usize| {
      let target = NonNull::new(target as *mut _)?;
      let detour = NonNull::new(detour as *mut _)?;
      // SAFETY: the index found the start of the function, and the detour has
      // its ABI.
      unsafe { Inline::attach(target, detour) }
         .inspect_err(|err| log::warn!("pending delete: {err}"))
         .ok()
         .map(|hook| hook.original().as_ptr() as usize)
   };
   // SAFETY: `found` is of the running client, and `attach` returns the
   // trampoline, which stays since dropping a hook leaves it in place.
   unsafe { phoenix_runtime::pending_delete::install(&found, attach) };
}
