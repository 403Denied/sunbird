use phoenix_runtime::Decoration;
use plugin_harness::{
   App,
   Channel,
   Event,
   Host,
   Message,
   Server,
   scenario,
};
use serde::Serialize;

const TRANSLATE: &str = "https://translate-pa.googleapis.com/v1/translate";
const LANGUAGES: &str = "https://translate-pa.googleapis.com/v1/supportedLanguages";
const KAGI: &str = "https://translate.kagi.com/api/translate";

/// Google's answer to a translation.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Translated {
   translation:     &'static str,
   source_language: &'static str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Languages {
   source_languages: [Language; 2],
}

#[derive(Serialize)]
struct Language {
   language: &'static str,
   name:     &'static str,
}

fn google(app: &App, translation: &'static str, source_language: &'static str) {
   app.web(TRANSLATE, 200, &Translated {
      translation,
      source_language,
   });
   app.web(LANGUAGES, 200, &Languages {
      source_languages: [
         Language {
            language: "es",
            name:     "Spanish",
         },
         Language {
            language: "en",
            name:     "English",
         },
      ],
   });
}

/// Kagi's answer to a translation.
#[derive(Serialize)]
struct KagiTranslated {
   translation:       &'static str,
   detected_language: Detected,
}

#[derive(Serialize)]
struct Detected {
   iso:   &'static str,
   label: &'static str,
}

fn kagi(app: &App, status: u16) {
   app.setting("service").pick("kagi");
   app.setting("kagiToken").text("synthetic-token");
   app.web(KAGI, status, &KagiTranslated {
      translation:       "hi there",
      detected_language: Detected {
         iso:   "es",
         label: "Español",
      },
   });
}

fn under(app: &App, message: u64) -> Vec<String> {
   app.decorations(Decoration::MessageContent, message)
      .iter()
      .map(|drawn| drawn.text())
      .collect()
}

scenario!(shows_only_on_a_message_with_text, |app| {
   let row = app.action();
   assert!(row.shown_on(&Message::new(900).saying("hola")));
   assert!(!row.shown_on(&Message::new(901)));
});

scenario!(draws_the_translation_under_the_message, |app| {
   google(app, "hello", "es");

   app.action().press(&Message::new(900).saying("hola"));

   assert_eq!(under(app, 900), ["hello (Spanish)"]);
});

scenario!(translates_from_the_toolbar_while_the_setting_is_on, |app| {
   google(app, "hello", "es");
   assert!(app.message_buttons().is_empty());

   app.setting("hoverButton").switch(true);

   if matches!(app.host(), Host::Android | Host::Ios) {
      assert!(app.message_buttons().is_empty());
      app.action().press(&Message::new(900).saying("hola"));
   } else {
      let buttons = app.message_buttons();
      let [button] = &buttons[..] else {
         panic!("{} toolbar buttons", buttons.len());
      };
      assert!(!button.shown_on(&Message::new(901)));
      let message = Message::new(900).saying("hola");
      assert!(button.shown_on(&message));
      button.press(&message);
   }
   assert_eq!(under(app, 900), ["hello (Spanish)"]);

   app.setting("hoverButton").switch(false);
   assert!(app.message_buttons().is_empty());
});

scenario!(says_when_the_message_is_in_the_target_language, |app| {
   google(app, "hello", "en");

   app.action().press(&Message::new(900).saying("hello"));

   assert_eq!(under(app, 900), ["Already in English"]);
});

scenario!(says_when_google_fails, |app| {
   app.web(TRANSLATE, 500, &());

   app.action().press(&Message::new(900).saying("hola"));

   assert_eq!(under(app, 900), ["Translation failed: Google answered 500"]);
});

scenario!(says_already_in_a_regional_variant_of_the_target, |app| {
   google(app, "¡hola!", "es-419");
   app.setting("target").text("es");

   app.action().press(&Message::new(900).saying("hola"));

   assert_eq!(under(app, 900), ["Already in Spanish"]);
});

/// Whether the client has menus on servers and channels; phones list them in
/// the settings instead.
fn has_menus(app: &App) -> bool {
   !matches!(app.host(), Host::Android | Host::Ios)
}

/// Presses `label` in the menu on `channel`, or on a phone edits the
/// Channels setting the way that row does.
fn on_channel(app: &App, label: &str, channel: Channel) {
   if !has_menus(app) {
      let list = if label == STOP { String::new() } else { channel.id().to_string() };
      app.setting("channels").text(&list);
      return;
   }
   let rows = app.channel_actions();
   let row = rows
      .iter()
      .find(|row| row.label() == label)
      .unwrap_or_else(|| panic!("no channel menu row {label}"));
   assert!(row.shown_on(channel), "{label} shows on the channel");
   row.press(channel);
}

/// Presses `label` in the menu on `server`, or on a phone edits the Servers
/// setting the way that row does.
fn on_server(app: &App, label: &str, server: Server) {
   if !has_menus(app) {
      let list = if label == STOP { String::new() } else { server.id().to_string() };
      app.setting("servers").text(&list);
      return;
   }
   let rows = app.server_actions();
   let row = rows
      .iter()
      .find(|row| row.label() == label)
      .unwrap_or_else(|| panic!("no server menu row {label}"));
   assert!(row.shown_on(server), "{label} shows on the server");
   row.press(server);
}

const TRANSLATE_NEW: &str = "Translate new messages";
const STOP: &str = "Stop translating new messages";

scenario!(translates_new_messages_in_channels_picked_from_their_menu, |app| {
   google(app, "hello", "es");
   let server = app.server();
   let picked = server.channel();
   let other = server.channel();
   on_channel(app, TRANSLATE_NEW, picked);

   app.gateway(
      Event::MessageCreate,
      &Message::new(900)
         .in_server(server)
         .in_channel(picked.id())
         .saying("hola"),
   );
   app.gateway(
      Event::MessageCreate,
      &Message::new(901)
         .in_server(server)
         .in_channel(other.id())
         .saying("hola"),
   );

   assert_eq!(under(app, 900), ["hello (Spanish)"]);
   assert_eq!(under(app, 901), Vec::<String>::new());
});

scenario!(translates_new_messages_in_servers_picked_from_their_menu, |app| {
   google(app, "hello", "es");
   let picked = app.server();
   let other = app.server();
   on_server(app, TRANSLATE_NEW, picked);

   app.gateway(
      Event::MessageCreate,
      &Message::new(902)
         .in_server(picked)
         .in_channel(picked.channel().id())
         .saying("hola"),
   );
   app.gateway(
      Event::MessageCreate,
      &Message::new(905)
         .in_server(other)
         .in_channel(other.channel().id())
         .saying("hola"),
   );

   assert_eq!(under(app, 902), ["hello (Spanish)"]);
   assert_eq!(under(app, 905), Vec::<String>::new());
});

scenario!(stops_translating_a_server_taken_off_from_its_menu, |app| {
   google(app, "hello", "es");
   let server = app.server();
   on_server(app, TRANSLATE_NEW, server);
   assert!(
      app.server_actions()
         .iter()
         .all(|row| row.label() != TRANSLATE_NEW || !row.shown_on(server)),
      "a picked server offers only to stop"
   );

   on_server(app, STOP, server);
   app.gateway(
      Event::MessageCreate,
      &Message::new(906)
         .in_server(server)
         .in_channel(server.channel().id())
         .saying("hola"),
   );

   assert_eq!(under(app, 906), Vec::<String>::new());
});

scenario!(stays_quiet_when_a_picked_channel_fails, |app| {
   app.web(TRANSLATE, 500, &());
   let server = app.server();
   let channel = server.channel();
   on_channel(app, TRANSLATE_NEW, channel);

   app.gateway(
      Event::MessageCreate,
      &Message::new(900)
         .in_server(server)
         .in_channel(channel.id())
         .saying("hola"),
   );

   assert_eq!(under(app, 900), Vec::<String>::new());
});

scenario!(translates_through_kagi_with_a_token, |app| {
   kagi(app, 200);

   app.action().press(&Message::new(900).saying("hola"));

   assert_eq!(under(app, 900), ["hi there (Español)"]);
});

scenario!(says_when_kagi_rejects_the_token, |app| {
   kagi(app, 401);

   app.action().press(&Message::new(900).saying("hola"));

   assert_eq!(under(app, 900), [
      "Translation failed: Kagi rejected the session token"
   ]);
});

scenario!(uses_google_once_kagi_runs_out_of_quota, |app| {
   kagi(app, 429);
   google(app, "hello", "es");

   app.action().press(&Message::new(900).saying("hola"));

   assert_eq!(under(app, 900), ["hello (Spanish)"]);
});

scenario!(uses_google_for_kagi_without_a_token, |app| {
   app.setting("service").pick("kagi");
   google(app, "hello", "es");

   app.action().press(&Message::new(900).saying("hola"));

   assert_eq!(under(app, 900), ["hello (Spanish)"]);
});

scenario!(leaves_new_messages_when_kagi_has_no_token, |app| {
   app.setting("service").pick("kagi");
   let server = app.server();
   on_server(app, TRANSLATE_NEW, server);
   google(app, "hello", "es");

   app.gateway(
      Event::MessageCreate,
      &Message::new(903)
         .in_server(server)
         .in_channel(server.channel().id())
         .saying("hola"),
   );

   assert_eq!(under(app, 903), Vec::<String>::new());
});

scenario!(leaves_new_messages_once_kagi_runs_out_of_quota, |app| {
   kagi(app, 429);
   google(app, "hello", "es");
   let server = app.server();
   let channel = server.channel();
   on_channel(app, TRANSLATE_NEW, channel);

   app.gateway(
      Event::MessageCreate,
      &Message::new(904)
         .in_server(server)
         .in_channel(channel.id())
         .saying("hola"),
   );

   assert_eq!(under(app, 904), Vec::<String>::new());
});

// The menus and the Channels setting edit one list: a channel picked from its
// menu stops when the setting is cleared, and a typed one shows Stop.
scenario!(menus_and_the_setting_edit_the_same_list, |app| {
   google(app, "hello", "es");
   let server = app.server();
   let menu = server.channel();
   let typed = server.channel();
   on_channel(app, TRANSLATE_NEW, menu);
   app.setting("channels").text(&typed.id().to_string());
   if has_menus(app) {
      assert!(
         app.channel_actions()
            .iter()
            .any(|row| row.label() == STOP && row.shown_on(typed)),
         "a typed channel offers to stop"
      );
   }

   for (id, channel) in [(907, menu), (908, typed)] {
      app.gateway(
         Event::MessageCreate,
         &Message::new(id)
            .in_server(server)
            .in_channel(channel.id())
            .saying("hola"),
      );
   }

   assert_eq!(under(app, 907), Vec::<String>::new(), "the setting replaced the list");
   assert_eq!(under(app, 908), ["hello (Spanish)"]);
});
