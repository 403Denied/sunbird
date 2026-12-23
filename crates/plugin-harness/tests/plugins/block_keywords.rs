use plugin_harness::{
   Event,
   Message,
   scenario,
};

scenario!(keeps_a_message_with_a_blocked_word_from_discord, |app| {
   app.setting("blockedWords").text("spoiler\nleak");

   let blocked = Message::new(900).saying("Huge SPOILER ahead");
   let fine = Message::new(901).saying("nothing to see");

   assert!(app.receive(Event::MessageCreate, &blocked).is_none());
   assert!(app.receive(Event::MessageCreate, &fine).is_some());
});

scenario!(matches_case_when_set_to, |app| {
   app.setting("blockedWords").text("spoiler");
   app.setting("caseSensitive").switch(true);

   let shouted = Message::new(900).saying("Huge SPOILER ahead");

   assert!(app.receive(Event::MessageCreate, &shouted).is_some());
});

scenario!(reads_the_words_as_regexes_when_set_to, |app| {
   app.setting("useRegex").switch(true);
   app.setting("blockedWords").text("sp[o0]iler");

   let blocked = Message::new(900).saying("sp0iler");

   assert!(app.receive(Event::MessageCreate, &blocked).is_none());
});

scenario!(never_hides_the_accounts_own_message, |app| {
   app.setting("blockedWords").text("spoiler");

   let mine = Message::new(900).by(app.me()).saying("spoiler ahead");

   assert!(app.receive(Event::MessageCreate, &mine).is_some());
});

scenario!(never_hides_own_messages_across_accounts, |app| {
   app.setting("blockedWords").text("spoiler");
   let first = app.me();
   let second = 42;
   let stranger = 99;

   // A second account signing in via READY must not hide the first account's
   // own messages, and switching accounts must keep the new account's sends.
   app.gateway_json(Event::Ready, r#"{"user":{"id":"42"}}"#);
   assert!(app.receive(Event::MessageCreate, &Message::new(900).by(first).saying("spoiler")).is_some());
   assert!(app.receive(Event::MessageCreate, &Message::new(901).by(second).saying("spoiler")).is_some());

   app.accounts(77, false);
   assert!(app.receive(Event::MessageCreate, &Message::new(902).by(77).saying("spoiler")).is_some());
   assert!(app.receive(Event::MessageCreate, &Message::new(903).by(stranger).saying("spoiler")).is_none());
});

scenario!(hides_an_edit_that_adds_a_blocked_word, |app| {
   app.setting("blockedWords").text("spoiler");

   let edit = Message::new(900).saying("edited: spoiler");

   assert!(app.receive(Event::MessageUpdate, &edit).is_none());
});

scenario!(hides_a_message_by_its_preview_title, |app| {
   app.setting("blockedWords").text("spoiler");
   let previewed =
      || Message::new(900).video("https://www.youtube.com/watch?v=abc", "Finale spoiler");

   assert!(app.receive(Event::MessageCreate, &previewed()).is_none());

   app.setting("checkEmbeds").switch(false);
   assert!(app.receive(Event::MessageCreate, &previewed()).is_some());
});

scenario!(blocks_whole_words_taken_literally, |app| {
   app.setting("blockedWords").text("spoiler\na.b");
   let shown = |text: &str| {
      app.receive(Event::MessageCreate, &Message::new(900).saying(text))
         .is_some()
   };

   assert!(!shown("no spoiler!"));
   assert!(shown("spoilers ahead"));
   assert!(shown("nospoiler"));
   assert!(!shown("see a.b"));
   assert!(shown("see axb"));
});

scenario!(splits_words_on_commas_but_not_regexes, |app| {
   let shown = |text: &str| {
      app.receive(Event::MessageCreate, &Message::new(900).saying(text))
         .is_some()
   };

   app.setting("blockedWords").text("spoiler, leak");
   assert!(!shown("a leak"));

   app.setting("useRegex").switch(true);
   app.setting("blockedWords").text("^a{2,4}$");
   assert!(!shown("aaa"));
   assert!(shown("a"));
});

scenario!(warns_once_about_a_broken_regex, |app| {
   app.setting("useRegex").switch(true);
   app.setting("blockedWords").text("sp(oiler\nleak");
   app.setting("checkEmbeds").switch(false);

   assert!(
      app.receive(Event::MessageCreate, &Message::new(900).saying("leak"))
         .is_none()
   );

   app.setting("notifyInvalidRegex").switch(false);
   app.setting("blockedWords").text("sp(oiler\nle[ak");

   assert_eq!(app.toasts(), ["1 blocked regex pattern(s) invalid"]);
});
