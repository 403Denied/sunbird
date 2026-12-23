//! The live message each chat row renders, as JSON from Discord's own
//! serializer ([`crate::message::json`]), for the decorations and plugins that
//! need a message before Phoenix writes it to its store a few seconds later.
//! Both `MessageRow::render` detours (x86 and arm64) report here.

use std::sync::{
   Arc,
   LazyLock,
   PoisonError,
   RwLock,
};

use crate::cache::BoundedCache;

/// Messages kept, about a few screens of chat.
const MAX_MESSAGES: usize = 512;

/// The `Message` allocation a row's JSON was serialized from, and the JSON,
/// `None` where Discord's serializer gave nothing usable.
type Seen = (usize, Option<Arc<str>>);

/// Message id to what its row last rendered.
static LIVE: LazyLock<RwLock<BoundedCache<Seen>>> =
   LazyLock::new(|| RwLock::new(BoundedCache::new(MAX_MESSAGES)));

// TapTap needs the author even when no plugin decorates messages.
fn needs_message() -> bool {
   #[cfg(any(x86_desktop, all(target_os = "macos", target_arch = "aarch64")))]
   if crate::role_colors::reads_rows() {
      return true;
   }
   crate::double_click::active() || crate::accessories::active() || crate::members::HEADERS.active()
}

/// Notes the message a row is about to render. It is serialized once per
/// allocation: an edit replaces the shared `Message`, so a new address means
/// new content.
///
/// # Safety
///
/// `message` points to the live `Message` the row renders, for the call.
pub unsafe fn rendering(message: *const u8, id: u64) {
   #[cfg(all(x86_desktop, any(windows, target_os = "linux")))]
   // SAFETY: the caller's guarantee.
   if let Some(channel) = unsafe { crate::context_menu::channel_of(message) } {
      crate::double_click::pane::note_channel(id, channel);
   }
   if !needs_message() {
      return;
   }
   let at = message.addr();
   if LIVE
      .read()
      .is_ok_and(|live| live.get(id).is_some_and(|(seen, _)| *seen == at))
   {
      return;
   }
   // SAFETY: the caller's guarantee.
   let json: Option<Arc<str>> = unsafe { crate::message::json(message, id) }.map(Into::into);
   LIVE.write()
      .unwrap_or_else(PoisonError::into_inner)
      .insert(id, (at, json.clone()));
   crate::headers::rendered(id, json.as_deref());
}

/// The channel of message `id`, whose row renders or did.
#[cfg(x86_desktop)]
pub fn channel(id: u64) -> Option<u64> {
   #[derive(serde::Deserialize)]
   struct Placed {
      channel_id: String,
   }
   serde_json::from_str::<Placed>(&json(id)?)
      .ok()?
      .channel_id
      .parse()
      .ok()
}

/// The JSON of message `id` as its row last rendered it.
pub fn json(id: u64) -> Option<Arc<str>> {
   LIVE.read().ok()?.get(id)?.1.clone()
}

#[cfg(test)]
mod tests {
   #[test]
   fn double_taps_alone_need_the_message() {
      assert!(!super::needs_message());
      crate::double_click::set_wasm_active(true);
      let needed = super::needs_message();
      crate::double_click::set_wasm_active(false);
      assert!(needed);
   }
}
