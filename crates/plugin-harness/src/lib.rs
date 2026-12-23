//! Runs built wasm plugins with no Discord.
//!
//! The runtime starts on the stand-in, which plays one Discord build's
//! gateway, and on a platform that records every call and refuses the ones
//! the client it stands in for lacks. [`Session`] is one plugin started that
//! way, and [`App`] drives one as a user would for a plugin's own tests,
//! written with [`scenario!`] in `tests/plugins/<name>.rs`.

mod app;
mod cache;
mod discord;
mod go_live;
mod live;
mod probe;
mod recorder;
mod session;

pub use app::{
   Action,
   Api,
   App,
   Banner,
   Button,
   Change,
   Channel,
   ChannelAction,
   Draft,
   Event,
   Keys,
   MediaButton,
   Message,
   Method,
   Panel,
   Posted,
   Preview,
   Read,
   Received,
   Routine,
   Server,
   ServerAction,
   User,
   UserAction,
   run,
   run_with_settings,
   run_with_storage,
};
pub use discord::Device;
pub use go_live::Stream;
pub use live::{
   Live,
   Microcord,
};
pub use phoenix_runtime::HeldKeys;
pub use probe::{
   Report,
   buttons,
   canary,
   probe,
};
pub use phoenix_runtime::{
   DmChannelMove,
   DmListLayoutSpec,
   DmSectionEvent,
   DmSectionMove,
   DmSectionOrder,
   DmSectionSpec,
};
pub use recorder::Host;
pub use session::{
   Error,
   Paths,
   Session,
};

/// A request as it left a plugin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawRequest {
   pub method:  String,
   /// A URL, or a path of Discord's API.
   pub url:     String,
   pub headers: Vec<(String, String)>,
   pub body:    Vec<u8>,
}

/// A test of the plugin the enclosing module is named after.
///
/// Module `quick_delete` tests `quick-delete`. The body gets the [`App`] the
/// plugin has started in and runs once as each client the plugin supports,
/// each time in a process of its own.
///
/// ```ignore
/// scenario!(shows_on_my_own_messages, |app| {
///    assert!(app.action("Quick Delete").shown_on(&Message::new(1).by(app.me())));
/// });
/// ```
#[macro_export]
macro_rules! scenario {
   ($name:ident, | $app:ident | $body:block) => {
      $crate::scenario!($name, storage = None, |$app| $body);
   };
   ($name:ident, storage = $storage:expr, | $app:ident | $body:block) => {
      $crate::scenario!($name, storage = $storage, settings = &[], |$app| $body);
   };
   ($name:ident, storage = $storage:expr, settings = $settings:expr, | $app:ident | $body:block) => {
      #[test]
      fn $name() {
         $crate::run_with_settings(
            concat!(module_path!(), "::", stringify!($name)),
            $storage,
            $settings,
            |$app: &$crate::App| $body,
         );
      }
   };
}
