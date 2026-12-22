use std::cell::RefCell;

use exports::sunbird::plugin::ui_handler::Event;
use sunbird::plugin::{
   types::{
      Icon,
      Place,
   },
   ui::{
      Button,
      ButtonStyle,
      Component,
      Mounted,
      Node,
      mount,
      record_voice_message,
      toast,
   },
};
use sunbird_sdk::Slot;

// A microphone, filling the chat bar's 20px box.
const GLYPH: &str = concat!(
   r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path fill="#000" d=""##,
   "M12 2a4 4 0 0 0-4 4v5a4 4 0 0 0 8 0V6a4 4 0 0 0-4-4Z",
   "M5 10a1 1 0 0 1 1 1 6 6 0 0 0 12 0 1 1 0 1 1 2 0 8 8 0 0 1-7 7.94V21h2a1 1 0 1 1 0 2H9a1 1 0 1 1 ",
   "0-2h2v-2.06A8 8 0 0 1 4 11a1 1 0 0 1 1-1Z",
   r##""/></svg>"##,
);

thread_local! {
   static BUTTON: RefCell<Option<(Node, Mounted)>> = const { RefCell::new(None) };
}

struct VoiceMessageButton;

#[sunbird_sdk::plugin(
   grants: [],
   description: "Puts Record Voice Message in the chat bar on Windows and Linux, where Discord keeps it in the + menu",
   version: "1.0.0",
   platform: ["windows-x86_64", "linux-x86_64"],
   min_sunbird: "2026.12.23.2200",
   author: "DarkPhilosophy",
)]
impl Plugin for VoiceMessageButton {
   async fn init() -> Result<(), String> {
      let button = Node::create(
         0,
         &Component::Button(Button {
            label:    "Record voice message".to_owned(),
            icon:     Some(Icon::Svg(GLYPH.to_owned())),
            style:    ButtonStyle::Icon,
            active:   false,
            disabled: false,
         }),
      )?;
      let mounted = mount(Slot::ComposerActions.name(), &button)
         .map_err(|err| format!("no composer button: {}", err.name()))?;
      BUTTON.set(Some((button, mounted)));
      Ok(())
   }

   async fn ui_event(_tag: u32, event: Event, place: Place) {
      if !matches!(event, Event::Press) {
         return;
      }
      let opened = place.channel.map(record_voice_message);
      if !matches!(opened, Some(Ok(()))) {
         toast("Discord can't record here");
      }
   }
}
