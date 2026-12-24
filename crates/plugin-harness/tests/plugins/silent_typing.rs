use phoenix_runtime::MountSlot;
use plugin_harness::{
   Host,
   Routine,
   scenario,
};

scenario!(keeps_typing_from_discord, |app| {
   assert!(!app.reports(Routine::Typing));
});

scenario!(shows_typing_again_when_switched_off, |app| {
   app.setting("enabled").switch(false);

   assert!(app.reports(Routine::Typing));
});

scenario!(stays_off_after_a_restart_once_switched_off, |app| {
   app.setting("enabled").switch(false);

   app.restart();

   assert!(app.reports(Routine::Typing));
   if !matches!(app.host(), Host::Android | Host::Ios) {
      assert_eq!(
         app.button(MountSlot::ComposerActions).label(),
         "Silent typing (off)"
      );
   }
});

scenario!(toggles_from_the_chat_bar_button, |app| {
   // Phones have no chat bar button.
   if matches!(app.host(), Host::Android | Host::Ios) {
      return;
   }
   let button = || app.button(MountSlot::ComposerActions);
   assert_eq!(button().label(), "Silent typing (on)");

   button().press();

   assert_eq!(button().label(), "Silent typing (off)");
   assert!(app.reports(Routine::Typing));

   button().press();

   assert_eq!(button().label(), "Silent typing (on)");
   assert!(!app.reports(Routine::Typing));
});

scenario!(stays_off_after_a_restart_once_pressed_off, |app| {
   if matches!(app.host(), Host::Android | Host::Ios) {
      return;
   }
   app.button(MountSlot::ComposerActions).press();

   app.restart();

   assert_eq!(
      app.button(MountSlot::ComposerActions).label(),
      "Silent typing (off)"
   );
   assert!(app.reports(Routine::Typing));
});

scenario!(stays_pressed_on_once_the_button_is_hidden, |app| {
   if matches!(app.host(), Host::Android | Host::Ios) {
      return;
   }
   app.setting("enabled").switch(false);
   app.button(MountSlot::ComposerActions).press();
   assert!(!app.reports(Routine::Typing));

   app.setting("show_button").switch(false);

   assert!(!app.reports(Routine::Typing));
});
