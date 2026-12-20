use std::time::Duration;

use phoenix_runtime::Decoration;
use plugin_harness::{
   App,
   Event,
   Host,
   Message,
   scenario,
};

/// Whether `app` is a client whose timeout icon is hooked.
fn on_icon(app: &App) -> bool {
   matches!(app.host(), Host::Linux | Host::Windows)
}

/// What the timeout icon's tooltip says, or the header where it can't.
fn shown(app: &App, message: u64) -> Vec<String> {
   let place = if on_icon(app) {
      Decoration::TimeoutTooltip
   } else {
      Decoration::MessageHeader
   };
   app.decorations(place, message)
      .iter()
      .map(|drawn| drawn.text())
      .collect()
}

scenario!(reads_a_timeout_from_the_cache, |app| {
   let server = app.server();
   let user = app.user();
   server
      .member(user)
      .time_out_until("2099-01-01T00:00:00.000000+00:00");

   let message = Message::new(900).by(user.id()).in_server(server);
   app.gateway(Event::MessageCreate, &message);

   assert_eq!(shown(app, 900).len(), 1);
});

scenario!(leaves_a_member_who_is_not_timed_out_alone, |app| {
   let server = app.server();
   let user = app.user();
   server.member(user);

   let message = Message::new(900).by(user.id()).in_server(server);
   app.gateway(Event::MessageCreate, &message);

   assert_eq!(shown(app, 900), [""; 0]);
});

scenario!(draws_the_time_left, |app| {
   let server = app.server();
   let (hours, day) = (app.user(), app.user());
   server
      .member(hours)
      .time_out_for(Duration::from_secs(3 * 3600 + 20 * 60 + 30));
   server
      .member(day)
      .time_out_for(Duration::from_secs(86_400 + 5 * 60 + 30));

   app.gateway(
      Event::MessageCreate,
      &Message::new(900).by(hours.id()).in_server(server),
   );
   app.gateway(
      Event::MessageCreate,
      &Message::new(901).by(day.id()).in_server(server),
   );

   assert!(shown(app, 900)[0].contains("3h 20m "));
   assert!(shown(app, 901)[0].contains("1d 5m "));
});

scenario!(leaves_a_timeout_that_has_ended, |app| {
   let server = app.server();
   let user = app.user();
   server
      .member(user)
      .time_out_until("2001-01-01T00:00:00.000000+00:00");

   let message = Message::new(900).by(user.id()).in_server(server);
   app.gateway(Event::MessageCreate, &message);

   assert_eq!(shown(app, 900), [""; 0]);
});

scenario!(leaves_a_timed_out_member_alone_elsewhere, |app| {
   let (strict, other) = (app.server(), app.server());
   let user = app.user();
   strict
      .member(user)
      .time_out_until("2099-01-01T00:00:00.000000+00:00");
   other.member(user);

   app.gateway(
      Event::MessageCreate,
      &Message::new(900).by(user.id()).in_server(other),
   );
   app.gateway(Event::MessageCreate, &Message::new(901).by(user.id()));
   app.gateway(
      Event::MessageCreate,
      &Message::new(902).by(user.id()).in_server(strict),
   );

   assert_eq!(shown(app, 902).len(), 1);
   assert_eq!(shown(app, 900), [""; 0]);
   assert_eq!(shown(app, 901), [""; 0]);
});

scenario!(reads_the_author_of_an_edited_message, |app| {
   let server = app.server();
   let user = app.user();
   server
      .member(user)
      .time_out_for(Duration::from_secs(3 * 3600 + 20 * 60 + 30));

   let message = Message::new(900).by(user.id()).in_server(server);
   app.gateway(Event::MessageUpdate, &message);

   assert!(shown(app, 900)[0].contains("3h 20m "));
});

scenario!(words_the_icons_tooltip, |app| {
   if !on_icon(app) {
      return;
   }
   let server = app.server();
   let user = app.user();
   server
      .member(user)
      .time_out_until("2099-01-01T00:00:00.000000+00:00");
   app.gateway(
      Event::MessageCreate,
      &Message::new(900).by(user.id()).in_server(server),
   );
   assert_eq!(app.decorations(Decoration::MessageHeader, 900), []);
   let [text] = &shown(app, 900)[..] else {
      panic!("one tooltip");
   };
   assert!(text.ends_with("remaining in timeout."), "{text}");

   app.setting("displayStyle").pick("inline");
   assert_eq!(shown(app, 900), [""; 0]);
   assert_eq!(app.decorations(Decoration::MessageHeader, 900).len(), 1);
});

scenario!(reads_a_message_from_the_channels_history, |app| {
   let server = app.server();
   let user = app.user();
   server
      .member(user)
      .time_out_until("2099-01-01T00:00:00.000000+00:00");

   let channel = server.channel();
   app.cache_message(&Message::new(900).by(user.id()).in_channel(channel.id()));
   assert_eq!(shown(app, 900).len(), 1);
});

scenario!(believes_the_gateway_over_the_cache, |app| {
   let server = app.server();
   let user = app.user();
   server
      .member(user)
      .time_out_until("2099-01-01T00:00:00.000000+00:00");

   let update = |field: &str| {
      let (server, user) = (server.id(), user.id());
      app.gateway_json(
         Event::GuildMemberUpdate,
         &format!(r#"{{"guild_id":"{server}","user":{{"id":"{user}"}}{field}}}"#),
      );
   };
   let shows = |id: u64| {
      let message = Message::new(id).by(user.id()).in_server(server);
      app.gateway(Event::MessageCreate, &message);
      !shown(app, id).is_empty()
   };

   update(r#","nick":"quiet""#);
   assert!(shows(900));
   update(r#","communication_disabled_until":null"#);
   assert!(!shows(901));
});

scenario!(looks_a_channel_up_again_once_it_is_cached, |app| {
   let server = app.server();
   let user = app.user();
   server
      .member(user)
      .time_out_until("2099-01-01T00:00:00.000000+00:00");

   let next = server.channel().id() + 1;
   app.cache_message(&Message::new(900).by(user.id()).in_channel(next));
   assert_eq!(shown(app, 900), [""; 0]);

   assert_eq!(server.channel().id(), next);
   app.elapse(Duration::from_millis(1500));
   assert_eq!(shown(app, 900).len(), 1);
});
