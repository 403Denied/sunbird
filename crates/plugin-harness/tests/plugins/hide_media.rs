use std::time::Duration;

use phoenix_runtime::Decoration;
use plugin_harness::{
   Api,
   Event,
   HeldKeys,
   Host,
   Message,
   Read,
   Received,
   scenario,
};

fn post() -> Message {
   Message::new(900)
      .in_channel(500)
      .saying("look")
      .file("photo.png")
      .embed()
}

scenario!(
   startup_hides_a_drawn_message_before_the_cache_catches_up,
   |app| {
      app.turn(false);
      let original = app.receive(Event::MessageCreate, &post()).unwrap();
      assert_eq!(original.files(), ["photo.png"]);
      app.turn(true);
      app.draw_message(&post());
      assert!(app.decorations(Decoration::MessageContent, 900).is_empty());

      if matches!(app.host(), Host::Android | Host::Ios) {
         // Phones have only the cache. No second draw or reload.
         assert!(app.edited().is_none());
         app.cache_message(&post());
         app.elapse(Duration::from_secs(4));
      }
      let hidden = app.edited().expect("the missed message is hidden");
      assert!(hidden.files().is_empty());
      assert!(hidden.titles().is_empty());
      assert_eq!(app.decorations(Decoration::MessageContent, 900).len(), 1);
      app.action_labeled("Show media")
         .press(&Message::new(900).in_channel(500).saying("look"));
      assert_eq!(app.edited().unwrap().files(), ["photo.png"]);

      app.cache_message(&post());
      assert!(app.decorations(Decoration::MessageContent, 900).is_empty());
      if !matches!(app.host(), Host::Android | Host::Ios) {
         app.elapse(Duration::from_secs(4));
      }
      assert!(app.edited().is_none());
      assert!(app.decorations(Decoration::MessageContent, 900).is_empty());
      assert!(app.requests().is_empty());
   }
);

scenario!(startup_hides_a_late_cache_row_without_a_draw, |app| {
   app.turn(false);
   app.gateway(Event::MessageCreate, &post());
   app.turn(true);
   assert!(app.edited().is_none());

   app.cache_message(&post());
   app.elapse(Duration::from_secs(4));
   let hidden = app
      .edited()
      .expect("late SQLite row is hidden without a draw");
   assert_eq!(hidden.content(), "look");
   assert!(hidden.files().is_empty());
   assert_eq!(app.decorations(Decoration::MessageContent, 900).len(), 1);
   assert!(app.edited().is_none());
});

scenario!(
   reads_cached_media_in_batches_and_never_queries_per_draw,
   |app| {
      app.turn(false);
      for id in 1..=65 {
         app.cache_message(&Message::new(id).in_channel(500).file("photo.png"));
      }
      let before = app.message_queries();
      app.turn(true);
      // One pass for keys, then batches of 64 and 1, which Discord takes
      // eight messages at a time.
      for _ in 0..9 {
         assert!(app.edited().unwrap().files().is_empty());
      }
      // The delayed cache flush check reads the keys again. On a busy
      // builder it can run before the first draw, so include it every time.
      app.wait_until("the cache recheck", |app| app.message_queries() - before >= 4);
      for id in [1, 2, 65] {
         assert_eq!(app.decorations(Decoration::MessageContent, id).len(), 1);
      }
      for id in 66..80 {
         assert!(app.decorations(Decoration::MessageContent, id).is_empty());
      }
      assert_eq!(app.message_queries() - before, 4);
   }
);

scenario!(prefers_a_drawn_edit_over_an_older_cache_row, |app| {
   app.turn(false);
   app.cache_message(&post());
   app.draw_message(&post().saying("edited"));
   app.turn(true);
   let hidden = app.edited().unwrap();
   assert!(hidden.files().is_empty());
   if matches!(app.host(), Host::Android | Host::Ios) {
      assert_eq!(hidden.content(), "look");
   } else {
      assert_eq!(hidden.content(), "edited");
   }
});

scenario!(startup_hides_a_file_whose_link_unfurled_alone, |app| {
   app.turn(false);
   app.gateway(Event::MessageCreate, &post());
   app.turn(true);
   assert!(app.edited().is_none());

   // Discord sends the unfurled preview on its own, without the file.
   app.gateway_json(
      Event::MessageUpdate,
      r#"{"id":"900","channel_id":"500","embeds":[{"url":"https://example.com/"}]}"#,
   );
   app.cache_message(&post());
   app.elapse(Duration::from_secs(4));
   let hidden = app.edited().expect("the file is hidden too");
   assert!(hidden.files().is_empty());
   assert!(hidden.titles().is_empty());
});

scenario!(
   startup_prefers_live_arrivals_before_during_and_after_the_scan,
   |app| {
      app.turn(false);
      let file = |id| Message::new(id).in_channel(500).file("live.png");
      // A stale cache entry for the first live arrival must not be replayed.
      app.cache_message(&Message::new(901).in_channel(500).file("old.png"));
      let [before, during] = app.enable_during_messages(&file(901), &file(902));
      assert!(before.files().is_empty());
      assert!(during.files().is_empty());
      assert!(app.edited().is_none());
      let after = app.receive(Event::MessageCreate, &file(903)).unwrap();
      assert!(after.files().is_empty());
      for id in 901..=903 {
         assert_eq!(app.decorations(Decoration::MessageContent, id).len(), 1);
      }

      app.action_labeled("Show media")
         .press(&Message::new(901).in_channel(500));
      assert_eq!(app.edited().unwrap().files(), ["live.png"]);
      app.cache_message(&file(902));
      app.cache_message(&file(903));
      app.elapse(Duration::from_secs(4));
      assert!(app.edited().is_none());
      assert!(app.decorations(Decoration::MessageContent, 901).is_empty());
   }
);

scenario!(
   migrates_flag_pairs_before_live_messages_and_only_once,
   storage = Some(r#"{"messages":[["900",12],["901",13],["902",6],["900",12],["903",8]]}"#),
   |app| {
      let hidden = [900, 901, 903];
      for id in hidden {
         assert_eq!(app.decorations(Decoration::MessageContent, id).len(), 1);
         assert!(app.action_labeled("Show media").shown_on(&Message::new(id)));
      }
      app.turn(false);
      let [shown, kept] = app.enable_during_messages(&Message::new(902).file("shown"), &post());
      assert_eq!(shown.files(), ["shown"]);
      assert!(kept.files().is_empty());
      for id in hidden {
         assert_eq!(app.decorations(Decoration::MessageContent, id).len(), 1);
      }

      #[derive(serde::Deserialize)]
      struct Stored {
         records: Vec<Entry>,
      }
      #[derive(serde::Deserialize)]
      struct Entry {
         id: String,
      }
      let path = phoenix_runtime::state().unwrap().storage_path("hide-media");
      let saved: Stored = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
      let mut ids = saved
         .records
         .into_iter()
         .map(|entry| entry.id)
         .collect::<Vec<_>>();
      ids.sort();
      assert_eq!(ids, ["900", "901", "902", "903"]);
      assert!(app.requests().is_empty());
   }
);

scenario!(
   migrates_the_first_hidden_and_shown_lists,
   storage = Some(r#"{"hidden":[900,901],"shown":[902]}"#),
   |app| {
      app.restart();
      app.setting("hideAutomatically").switch(false);
      let kept = app.receive(Event::MessageCreate, &post()).unwrap();
      assert!(kept.files().is_empty());
      assert_eq!(app.decorations(Decoration::MessageContent, 901).len(), 1);
      app.setting("hideAutomatically").switch(true);
      let shown = app
         .receive(Event::MessageCreate, &Message::new(902).file("shown"))
         .unwrap();
      assert_eq!(shown.files(), ["shown"]);
   }
);

scenario!(
   skips_malformed_flag_pairs_without_losing_the_rest,
   storage = Some(
      r#"{"messages":[null,["bad",8],["902"],["903",24],["904",11],["905","bad"],["900",9]]}"#
   ),
   |app| {
      app.restart();
      assert_eq!(app.decorations(Decoration::MessageContent, 900).len(), 1);
      for id in 902..=905 {
         assert!(app.decorations(Decoration::MessageContent, id).is_empty());
      }
   }
);

scenario!(
   restores_a_forward_from_a_record_without_separate_forwarded_flags,
   storage = Some(r#"{"records":[{"id":"900","attachments":true}]}"#),
   |app| {
      let forward = |inner| Message::new(900).in_channel(500).forwarding(inner);
      let bare = forward(Message::new(800)).file("visible");
      assert!(app.action_labeled("Show media").shown_on(&bare));
      app.reply_with(Api::Messages { channel: 500 }, 200, &[forward(
         Message::new(800).file("old"),
      )]);
      app.action_labeled("Show media").press(&bare);
      let shown = app.edited().unwrap();
      assert_eq!(shown.files(), ["visible"]);
      assert_eq!(shown.forwarded()[0].files(), ["old"]);
      app.restart();
      assert!(app.decorations(Decoration::MessageContent, 900).is_empty());
   }
);

scenario!(
   trim_asks_signed_out_caches_only_for_message_ids,
   storage = Some(&format!(
      r#"{{"records":[{}]}}"#,
      (1..3584)
         .map(|id| format!(r#"{{"id":"{id}","attachments":true,"forwarded":[]}}"#))
         .collect::<Vec<_>>()
         .join(",")
   )),
   |app| {
      // The signed-out cache has no value column. Selecting even one body
      // fails the lookup and would protect the absent message too.
      app.signed_out_message(500, 1);
      let next = Message::new(3584).file("new");
      assert!(
         app.receive(Event::MessageCreate, &next)
            .unwrap()
            .files()
            .is_empty()
      );
      assert_eq!(app.decorations(Decoration::MessageContent, 1).len(), 1);
      assert!(app.decorations(Decoration::MessageContent, 2).is_empty());
      assert!(app.requests().is_empty());
   }
);

scenario!(takes_the_media_off_a_new_message, |app| {
   let shown = app
      .receive(Event::MessageCreate, &post())
      .expect("Discord takes the message");

   assert_eq!(shown.files(), [""; 0]);
   assert_eq!(shown.titles(), [""; 0]);
   assert_eq!(shown.content(), "look");
   assert_eq!(app.decorations(Decoration::MessageContent, 900).len(), 1);
});

scenario!(leaves_a_message_without_media, |app| {
   let message = Message::new(900).in_channel(500).saying("hello");

   app.receive(Event::MessageCreate, &message)
      .expect("Discord takes the message");

   assert!(app.decorations(Decoration::MessageContent, 900).is_empty());
});

scenario!(puts_the_media_back_when_asked, |app| {
   let hidden = app
      .receive(Event::MessageCreate, &post())
      .expect("Discord takes the message");
   assert!(hidden.files().is_empty());

   app.action_labeled("Show media")
      .press(&Message::new(900).in_channel(500).saying("look"));

   let restored = app.edited().expect("the media comes back");
   assert_eq!(restored.files(), ["photo.png"]);
   assert_eq!(restored.titles(), [""]);
   assert!(app.decorations(Decoration::MessageContent, 900).is_empty());

   let edited = app
      .receive(Event::MessageUpdate, &post())
      .expect("Discord takes the edit");

   assert_eq!(edited.files(), ["photo.png"]);

   app.action_labeled("Hide media").press(&post());

   let hidden = app.edited().expect("the media goes away");
   assert!(hidden.files().is_empty());
});

scenario!(a_click_on_a_hidden_message_shows_its_media, |app| {
   app.receive(Event::MessageCreate, &post())
      .expect("Discord takes the message");
   let hidden = Message::new(900).in_channel(500).saying("look");

   if matches!(app.host(), Host::Android | Host::Ios) {
      // Phones tell of a tap on the row, not of what in it was tapped.
      assert!(app.click(&hidden, HeldKeys::default()));
   } else {
      // Only its note shows the media: a click on the text is Discord's.
      assert!(!app.click(&hidden, HeldKeys::default()));
      assert!(app.edited().is_none());
      let note = app.decorations(Decoration::MessageContent, 900);
      assert!(app.click_on(&hidden, HeldKeys::default(), Some(note[0].decorator)));
   }

   let shown = app.edited().expect("the media comes back");
   assert_eq!(shown.files(), ["photo.png"]);
   assert!(!app.click(&post(), HeldKeys::default()));
});

scenario!(shows_the_media_on_the_message_as_it_is_now, |app| {
   app.receive(Event::MessageCreate, &post())
      .expect("Discord takes the message");
   let edit = Message::new(900)
      .in_channel(500)
      .saying("edited")
      .file("other.png");
   app.receive(Event::MessageUpdate, &edit)
      .expect("Discord takes the edit");

   // Phoenix's copy, after an edit that left the media alone.
   app.action_labeled("Show media")
      .press(&Message::new(900).in_channel(500).saying("edited twice"));

   let restored = app.edited().expect("the media comes back");
   assert_eq!(restored.content(), "edited twice");
   assert_eq!(restored.files(), ["other.png"]);
   assert_eq!(restored.titles(), [""; 0]);
});

scenario!(has_nothing_to_show_once_an_edit_drops_the_media, |app| {
   app.receive(Event::MessageCreate, &post())
      .expect("Discord takes the message");
   let edit = Message::new(900).in_channel(500).saying("edited");
   app.receive(Event::MessageUpdate, &edit)
      .expect("Discord takes the edit");

   assert!(!app.action_labeled("Show media").shown_on(&edit));
   assert!(app.decorations(Decoration::MessageContent, 900).is_empty());
});

scenario!(offers_show_while_discord_still_holds_no_media, |app| {
   app.receive(Event::MessageCreate, &post())
      .expect("Discord takes the message");
   let hidden = Message::new(900).in_channel(500).saying("look");
   app.action_labeled("Show media").press(&hidden);

   assert!(app.action_labeled("Show media").shown_on(&hidden));
   assert!(!app.action_labeled("Show media").shown_on(&post()));
   assert!(app.action_labeled("Hide media").shown_on(&post()));
});

scenario!(stays_hidden_when_the_media_cannot_come_back, |app| {
   app.receive(Event::MessageCreate, &post())
      .expect("Discord takes the message");
   let hidden = Message::new(900).in_channel(500).saying("look");
   app.restart();
   assert_eq!(app.decorations(Decoration::MessageContent, 900).len(), 1);
   assert!(app.action_labeled("Show media").shown_on(&hidden));

   app.action_labeled("Show media").press(&hidden);

   assert_eq!(app.decorations(Decoration::MessageContent, 900).len(), 1);
   assert!(app.action_labeled("Show media").shown_on(&hidden));
   let again = app
      .receive(Event::MessageUpdate, &post())
      .expect("Discord takes the message");
   assert!(again.files().is_empty());
   assert_eq!(app.decorations(Decoration::MessageContent, 900).len(), 1);
});

scenario!(leaves_the_kinds_that_are_switched_off, |app| {
   app.setting("previews").switch(false);

   let shown = app
      .receive(Event::MessageCreate, &post())
      .expect("Discord takes the message");

   assert!(shown.files().is_empty());
   assert_eq!(shown.titles(), [""]);
});

scenario!(leaves_your_own_media_when_set_to, |app| {
   app.setting("ignoreOwnMessages").switch(true);

   let own = app
      .receive(Event::MessageCreate, &post().by(app.me()))
      .expect("Discord takes the message");

   assert_eq!(own.files(), ["photo.png"]);
});

scenario!(shows_the_media_discord_sends_again_after_a_restart, |app| {
   app.receive(Event::MessageCreate, &post())
      .expect("Discord takes the message");
   app.restart();
   app.reply_with(Api::Messages { channel: 500 }, 200, &[post()]);

   app.action_labeled("Show media")
      .press(&Message::new(900).in_channel(500).saying("look again"));

   let shown = app.edited().expect("the media comes back");
   assert_eq!(shown.content(), "look again");
   assert_eq!(shown.files(), ["photo.png"]);
   assert_eq!(shown.titles(), [""]);
   assert!(app.decorations(Decoration::MessageContent, 900).is_empty());
});

scenario!(hides_and_shows_stickers, |app| {
   let sticker = Message::new(900).in_channel(500).sticker();
   let hidden = app
      .receive(Event::MessageCreate, &sticker)
      .expect("Discord takes the message");
   assert_eq!(hidden.stickers(), 0);

   app.action_labeled("Show media")
      .press(&Message::new(900).in_channel(500));

   assert_eq!(app.edited().expect("the sticker comes back").stickers(), 1);
});

scenario!(hides_and_shows_the_media_of_a_forwarded_message, |app| {
   let forward = || {
      Message::new(900)
         .in_channel(500)
         .forwarding(Message::new(800).file("cat.png"))
   };
   let hidden = app
      .receive(Event::MessageCreate, &forward())
      .expect("Discord takes the message");
   assert!(hidden.forwarded()[0].files().is_empty());

   let bare = Message::new(900)
      .in_channel(500)
      .forwarding(Message::new(800));
   app.action_labeled("Show media").press(&bare);

   let shown = app.edited().expect("the media comes back");
   assert_eq!(shown.forwarded()[0].files(), ["cat.png"]);
});

scenario!(
   a_file_the_message_itself_shows_does_not_bring_back_a_forwarded_one,
   |app| {
      app.receive(
         Event::MessageCreate,
         &Message::new(900)
            .in_channel(500)
            .forwarding(Message::new(800).file("cat.png")),
      )
      .expect("Discord takes the message");
      app.setting("hideAutomatically").switch(false);

      let own_file = Message::new(900)
         .in_channel(500)
         .file("dog.png")
         .forwarding(Message::new(800));
      assert!(app.action_labeled("Show media").shown_on(&own_file));
   }
);

scenario!(
   an_update_of_the_message_alone_keeps_the_forward_hidden,
   |app| {
      app.receive(
         Event::MessageCreate,
         &Message::new(900)
            .in_channel(500)
            .forwarding(Message::new(800).file("cat.png")),
      )
      .expect("Discord takes the message");
      app.setting("hideAutomatically").switch(false);

      // Only the message's own attachments, which say nothing of the forward.
      app.receive(
         Event::MessageUpdate,
         &Message::new(900).in_channel(500).file("dog.png"),
      )
      .expect("Discord takes the update");

      let bare = Message::new(900)
         .in_channel(500)
         .file("dog.png")
         .forwarding(Message::new(800));
      assert!(app.action_labeled("Show media").shown_on(&bare));
   }
);

scenario!(
   keeps_the_forward_to_show_when_only_the_message_lost_media_before,
   |app| {
      app.setting("previews").switch(false);
      let first = app
         .receive(
            Event::MessageCreate,
            &Message::new(900)
               .in_channel(500)
               .file("photo.png")
               .forwarding(Message::new(800).embed()),
         )
         .expect("Discord takes the message");
      assert!(first.files().is_empty());
      app.setting("hideAutomatically").switch(false);
      app.setting("previews").switch(true);

      let held = Message::new(900)
         .in_channel(500)
         .forwarding(Message::new(800).embed());
      app.action_labeled("Hide media").press(&held);
      let hidden = app.edited().expect("the forward's preview goes away");
      assert_eq!(hidden.forwarded()[0].titles(), [""; 0]);

      // No Discord request: both came from what was kept.
      app.action_labeled("Show media").press(
         &Message::new(900)
            .in_channel(500)
            .forwarding(Message::new(800)),
      );
      let shown = app.edited().expect("both come back");
      assert_eq!(shown.files(), ["photo.png"]);
      assert_eq!(shown.forwarded()[0].titles(), [""]);
      assert!(app.requests().is_empty(), "{:?}", app.requests());
   }
);

scenario!(
   offers_show_for_a_hidden_file_beside_a_shown_preview,
   |app| {
      app.setting("previews").switch(false);
      app.receive(Event::MessageCreate, &post())
         .expect("Discord takes the message");
      app.setting("hideAutomatically").switch(false);
      app.setting("previews").switch(true);

      let preview_only = Message::new(900).in_channel(500).saying("look").embed();
      assert!(app.action_labeled("Show media").shown_on(&preview_only));
      assert!(!app.action_labeled("Show media").shown_on(&post()));
   }
);

scenario!(keeps_discords_preview_when_hiding_the_rest, |app| {
   app.setting("attachments").switch(false);
   app.receive(Event::MessageCreate, &post())
      .expect("Discord takes the message");
   app.setting("attachments").switch(true);

   // Phoenix's copy: the file Discord sent, the preview the plugin took.
   let held = Message::new(900)
      .in_channel(500)
      .saying("look")
      .file("photo.png");
   app.action_labeled("Hide media").press(&held);
   assert!(app.edited().expect("the file goes away").files().is_empty());

   app.action_labeled("Show media")
      .press(&Message::new(900).in_channel(500).saying("look"));

   let shown = app.edited().expect("both come back");
   assert_eq!(shown.files(), ["photo.png"]);
   assert_eq!(shown.titles(), [""]);
});

scenario!(says_where_show_is_once_clicks_are_off, |app| {
   app.receive(Event::MessageCreate, &post())
      .expect("Discord takes the message");

   app.setting("clickToShow").switch(false);

   let notes = app.decorations(Decoration::MessageContent, 900);
   assert_eq!(
      notes[0].text(),
      "Media hidden. Show media is in the message menu."
   );
});

scenario!(
   does_not_restore_a_removed_file_beside_a_forwarded_one,
   |app| {
      let with_forward = || {
         Message::new(900)
            .in_channel(500)
            .forwarding(Message::new(800).file("cat.png"))
      };
      app.receive(Event::MessageCreate, &with_forward().file("dog.png"))
         .unwrap();
      app.receive(Event::MessageUpdate, &with_forward()).unwrap();

      app.action_labeled("Show media").press(
         &Message::new(900)
            .in_channel(500)
            .forwarding(Message::new(800)),
      );

      let shown = app.edited().expect("the forward comes back");
      assert!(shown.files().is_empty());
      assert_eq!(shown.forwarded()[0].files(), ["cat.png"]);
      assert!(app.requests().is_empty());
   }
);

scenario!(refetch_restores_only_missing_media, |app| {
   app.setting("previews").switch(false);
   app.receive(Event::MessageCreate, &post()).unwrap();
   app.restart();
   assert!(app.requests().is_empty());
   let request = Api::Messages { channel: 500 };
   app.reply_with(request.clone(), 200, &[post()]);
   let current = Message::new(900)
      .in_channel(500)
      .video("https://example.org", "current");
   app.action_labeled("Show media").press(&current);

   let shown = app.edited().expect("the file comes back");
   assert_eq!(shown.files(), ["photo.png"]);
   assert_eq!(shown.titles(), ["current"]);
   assert_eq!(app.requests(), [request]);
});

scenario!(ignores_a_refetch_for_another_channel, |app| {
   app.receive(Event::MessageCreate, &post()).unwrap();
   app.restart();
   app.reply_with(Api::Messages { channel: 500 }, 200, &[
      post().in_channel(501)
   ]);
   let hidden = Message::new(900).in_channel(500);
   app.action_labeled("Show media").press(&hidden);

   assert!(app.edited().is_none());
   assert!(app.action_labeled("Show media").shown_on(&hidden));
});

scenario!(discards_a_refetch_across_a_text_only_edit, |app| {
   app.receive(Event::MessageCreate, &post()).unwrap();
   app.restart();
   let hidden = Message::new(900).in_channel(500).saying("before");
   app.draw_message(&hidden);
   app.cache_message(&hidden);
   app.reply_with(Api::Messages { channel: 500 }, 200, &[post()]);
   app.edit_before_reply(r#"{"id":"900","channel_id":"500","content":"after"}"#);
   app.action_labeled("Show media").press(&hidden);
   assert!(app.edited().is_none());
   assert!(app.action_labeled("Show media").shown_on(&hidden));
   let edited = hidden.saying("after");
   app.action_labeled("Show media").press(&edited);
   let shown = app.edited().unwrap();
   assert_eq!(shown.content(), "after");
   assert_eq!(shown.files(), ["photo.png"]);
});

scenario!(
   a_duplicate_hide_never_releases_the_last_slot,
   storage = Some(&format!(
      r#"{{"records":[{},{{"id":"4096","choice":"hide","forwarded":[]}}]}}"#,
      (1..4096)
         .map(|id| format!(r#"{{"id":"{id}","attachments":true,"forwarded":[]}}"#))
         .collect::<Vec<_>>()
         .join(",")
   )),
   |app| {
      let file = |id| Message::new(id).in_channel(500).file("photo.png");
      let hide = app.action_labeled("Hide media");
      hide.press(&file(9999));
      hide.press(&file(9999));
      let history: Vec<Received> =
         app.reads(Read::Messages { channel: 500 }, &[file(4096), file(10000)]);
      assert_eq!(history[0].files(), ["photo.png"]);
      assert_eq!(history[1].files(), ["photo.png"]);
      assert!(app.edited().unwrap().files().is_empty());
      assert!(app.edited().is_none());
      assert_eq!(app.decorations(Decoration::MessageContent, 9999).len(), 1);
   }
);

scenario!(links_pass_through_when_click_to_show_is_off, |app| {
   app.receive(Event::MessageCreate, &post()).unwrap();
   let note = app.decorations(Decoration::MessageContent, 900)[0].decorator;
   assert!(phoenix_runtime::wasm_decorator_clicks(note));
   app.setting("clickToShow").switch(false);
   assert!(!phoenix_runtime::wasm_decorator_clicks(note));
   let link = Message::new(900)
      .in_channel(500)
      .saying("https://example.org");
   assert!(!app.click(&link, HeldKeys::default()));
   assert!(app.edited().is_none());
   assert!(app.action_labeled("Show media").shown_on(&link));
});

scenario!(duplicate_hides_queue_one_update, |app| {
   app.setting("hideAutomatically").switch(false);
   let kept = app.receive(Event::MessageCreate, &post()).unwrap();
   assert_eq!(kept.files(), ["photo.png"]);
   let hide = app.action_labeled("Hide media");
   hide.press(&post());
   hide.press(&post());
   assert!(app.decorations(Decoration::MessageContent, 900).is_empty());
   assert!(app.edited().expect("one hide").files().is_empty());
   assert!(app.edited().is_none());
   assert_eq!(app.decorations(Decoration::MessageContent, 900).len(), 1);
});

scenario!(
   offers_show_when_another_account_rejects_the_hide_first,
   |app| {
      app.setting("hideAutomatically").switch(false);
      app.receive(Event::MessageCreate, &post()).unwrap();
      app.action_labeled("Hide media").press(&post());
      app.other_account_typing();
      assert!(app.decorations(Decoration::MessageContent, 900).is_empty());
      assert!(app.edited().unwrap().files().is_empty());

      let hidden = Message::new(900).in_channel(500).saying("look");
      let show = app.action_labeled("Show media");
      assert!(show.shown_on(&hidden));
      show.press(&hidden);
      assert_eq!(app.edited().unwrap().files(), ["photo.png"]);
   }
);

scenario!(turning_off_cancels_a_hide_before_delivery, |app| {
   app.setting("hideAutomatically").switch(false);
   let hide = app.action_labeled("Hide media");
   hide.press(&post());
   app.other_account_typing();
   hide.press(&Message::new(901).in_channel(500).file("next.png"));
   app.turn(false);

   assert!(app.edited().is_none());
   assert!(app.decorations(Decoration::MessageContent, 900).is_empty());
   app.turn(true);
   assert!(app.action_labeled("Hide media").shown_on(&post()));
   assert!(
      !app
         .action_labeled("Show media")
         .shown_on(&Message::new(900))
   );
});

scenario!(hides_history_without_fetching_it_again, |app| {
   let history: Vec<Received> = app.reads(Read::Messages { channel: 500 }, &[post().sticker()]);
   assert!(history[0].files().is_empty());
   assert!(history[0].titles().is_empty());
   assert_eq!(history[0].stickers(), 0);
   assert!(app.requests().is_empty());
   assert!(
      app.action_labeled("Show media")
         .shown_on(&Message::new(900))
   );
});

scenario!(
   keeps_the_current_forwarded_text_when_showing_a_file,
   |app| {
      let forward = |message| Message::new(900).in_channel(500).forwarding(message);
      let original = Message::new(800).saying("before").file("photo.png");
      app.receive(Event::MessageCreate, &forward(original))
         .unwrap();
      app.action_labeled("Show media")
         .press(&forward(Message::new(800).saying("after")));

      let shown = app.edited().unwrap();
      assert_eq!(shown.forwarded()[0].files(), ["photo.png"]);
      assert_eq!(shown.forwarded()[0].content(), "after");
   }
);

scenario!(a_pending_hide_does_not_replace_newer_history, |app| {
   app.setting("hideAutomatically").switch(false);
   app.action_labeled("Hide media").press(&post());
   let newer = Message::new(900).in_channel(500).file("new.png");
   let history: Vec<Received> = app.reads(Read::Messages { channel: 500 }, &[newer]);
   assert!(history[0].files().is_empty());
   app.edited().expect("the queued hide ran");
   app.action_labeled("Show media")
      .press(&Message::new(900).in_channel(500));

   let shown = app.edited().unwrap();
   assert_eq!(shown.files(), ["new.png"]);
   assert!(shown.titles().is_empty());
});

scenario!(the_button_on_the_media_hides_it, |app| {
   let button = app.media_button("Hide media");
   if matches!(app.host(), Host::Android | Host::Ios) {
      assert!(button.is_none(), "phones draw no media buttons");
      return;
   }
   app.receive(Event::MessageCreate, &post())
      .expect("Discord takes the message");
   app.action_labeled("Show media")
      .press(&Message::new(900).in_channel(500).saying("look"));
   assert_eq!(app.edited().expect("the media comes back").files(), [
      "photo.png"
   ]);

   button.expect("desktop draws the button").press(&post());

   let hidden = app.edited().expect("the media goes away");
   assert!(hidden.files().is_empty());
});
