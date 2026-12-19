use plugin_harness::{
   Change,
   Event,
   scenario,
};

scenario!(times_a_call_from_when_i_join, |app| {
   app.change(Change::SignedIn);
   app.change(Change::Voice {
      user:    app.me(),
      channel: Some(500),
   });

   assert_eq!(app.panel(), None);
   let timer = app.voice_status().expect("the timer is drawn");
   // A slow run can read it a tick late.
   assert!(timer.starts_with("00:0"), "{timer}");
});

scenario!(clears_the_timer_when_i_leave, |app| {
   app.change(Change::SignedIn);
   app.change(Change::Voice {
      user:    app.me(),
      channel: Some(500),
   });
   app.change(Change::Voice {
      user:    app.me(),
      channel: None,
   });

   assert_eq!(app.voice_status(), None);
});

scenario!(ignores_someone_else_joining, |app| {
   let other = app.user();

   app.change(Change::SignedIn);
   app.change(Change::Voice {
      user:    other.id(),
      channel: Some(500),
   });

   assert_eq!(app.voice_status(), None);
});

scenario!(keeps_timing_after_another_account_sends_ready, |app| {
   app.change(Change::SignedIn);
   app.gateway_json(
      Event::Ready,
      r#"{"user":{"id":"42"},"session_id":"other-account"}"#,
   );
   app.change(Change::Voice {
      user:    app.me(),
      channel: Some(500),
   });

   let timer = app.voice_status().expect("the timer is drawn");
   assert!(timer.starts_with("00:0"), "{timer}");

   app.gateway_json(
      Event::VoiceStateUpdate,
      &format!(
         r#"{{"user_id":"{}","channel_id":"500","session_id":"other-device"}}"#,
         app.me()
      ),
   );
   assert_eq!(app.voice_status(), None);
});
