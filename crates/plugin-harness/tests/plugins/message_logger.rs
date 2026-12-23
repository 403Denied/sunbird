use phoenix_runtime::{
   Chosen,
   Decoration,
};
use plugin_harness::{
   App,
   Event,
   Message,
   scenario,
};

/// What the logger draws under message `id`, wherever this client takes it.
fn under(app: &App, id: u64) -> Vec<String> {
   [
      Decoration::MessageContentMarkup,
      Decoration::MessageContent,
      Decoration::MessageEdits,
   ]
   .into_iter()
   .flat_map(|spot| app.decorations(spot, id))
   .map(|rendered| rendered.text())
   .collect()
}

scenario!(saves_new_edits_and_keeps_unchanged_history, |app| {
   app.setting("keepAcrossRestarts").switch(true);
   for id in [900, 901] {
      let _ = app.receive(Event::MessageCreate, &Message::new(id).saying("first"));
      let _ = app.receive(Event::MessageUpdate, &Message::new(id).saying("second"));
   }
   let _ = app.receive(Event::MessageUpdate, &Message::new(900).saying("third"));
   app.restart();
   let changed = under(app, 900).join("");
   assert!(changed.contains("first") && changed.contains("second"));
   assert!(under(app, 901).iter().any(|text| text.contains("first")));
});

scenario!(keeps_a_message_a_placeholder_reuses_the_id_of, |app| {
   assert!(app.receive(Event::MessageCreate, &Message::new(900).saying("secret")).is_some());

   let placeholder = Message::new(901).saying("** **").nonce(900).silent();
   assert!(app.receive(Event::MessageCreate, &placeholder).is_none());
   assert!(app.receive(Event::MessageDelete, &Message::new(901)).is_none());
   let _ = app.receive(Event::MessageDelete, &Message::new(900));

   assert!(under(app, 900).iter().any(|text| text.starts_with("Silently deleted")));
   assert!(app.toasts().iter().any(|toast| toast.contains("silent delete")));
});

scenario!(drops_a_placeholder_for_a_message_it_never_saw, |app| {
   // A 2018 snowflake, long before the send.
   let placeholder = Message::new(901).saying("*_~`").nonce(100_000_000_000 << 22).silent();
   assert!(app.receive(Event::MessageCreate, &placeholder).is_none());
});

scenario!(keeps_ordinary_and_switched_off_sends, |app| {
   assert!(app.receive(Event::MessageCreate, &Message::new(900).saying("secret")).is_some());
   // Text after a stale nonce is a real message, not a placeholder.
   let old = Message::new(902).saying("hi").nonce(100_000_000_000 << 22).silent();
   assert!(app.receive(Event::MessageCreate, &old).is_some());

   app.setting("blockSilent").switch(false);
   let placeholder = Message::new(901).saying("** **").nonce(900).silent();
   assert!(app.receive(Event::MessageCreate, &placeholder).is_some());
   let _ = app.receive(Event::MessageDelete, &Message::new(900));
   assert!(under(app, 900).iter().all(|text| !text.starts_with("Silently")));
});

// The external plugin pin can still be the JSON-only version during rollout.
fn uses_database() -> bool {
   let logger = phoenix_runtime::plugins()
      .into_iter()
      .find(|plugin| plugin.name == "message-logger")
      .unwrap();
   if logger
      .header
      .version
      .as_deref()
      .is_some_and(|version| version.starts_with("0.4.") || version.starts_with("0.5."))
   {
      return false;
   }
   assert!(logger.permissions.contains(&phoenix_runtime::permissions::Permission::Database));
   true
}

fn legacy() -> String {
   let row = |id: u64, text: &str| {
      serde_json::json!({
         "id": id, "channel": 1, "author": 2, "content": "after", "attachments": [],
         "changes": [{"text": text, "removed": false, "at": 1}],
      })
   };
   serde_json::json!({"history:1": [row(900, "initial")], "history:3": [row(900, "other")]})
      .to_string()
}

scenario!(
   migrates_edit_history_and_expires_old_rows,
   storage = Some(&legacy()),
   settings = &[
      ("keepAcrossRestarts", Chosen::Switch(true)),
      ("daysToKeep", Chosen::Number(0.0))
   ],
   |app| {
      if !uses_database() {
         return;
      }
      assert!(under(app, 900).join("").contains("initial"));
      app.restart();
      assert!(under(app, 900).join("").contains("initial"));
      app.accounts(3, false);
      let other = under(app, 900).join("");
      assert!(other.contains("other") && !other.contains("initial"));
      app.setting("daysToKeep").number(1.0);
      app.setting("daysToKeep").number(0.0);
      app.accounts(1, false);
      app.restart();
      assert!(under(app, 900).is_empty());
   }
);

scenario!(keeps_history_past_the_old_row_and_byte_limits, |app| {
   if !uses_database() {
      return;
   }
   app.setting("keepAcrossRestarts").switch(true);
   app.setting("daysToKeep").number(0.0);
   let text = "x".repeat(1900);
   for id in 1000..1530 {
      let _ = app.receive(Event::MessageCreate, &Message::new(id).saying(&text));
      let _ = app.receive(Event::MessageUpdate, &Message::new(id).saying("changed"));
   }
   app.restart();
   for id in [1000, 1529] {
      assert!(under(app, id).join("").contains(&text));
   }
   app.setting("clearSaved").press();
   app.restart();
   assert!(under(app, 1000).is_empty());
   assert!(under(app, 1150).is_empty());
});

scenario!(turning_off_storage_erases_unloaded_history, |app| {
   app.setting("keepAcrossRestarts").switch(true);
   let _ = app.receive(Event::MessageCreate, &Message::new(900).saying("old"));
   let _ = app.receive(Event::MessageUpdate, &Message::new(900).saying("new"));
   app.restart();
   app.setting("keepAcrossRestarts").switch(false);
   app.restart();
   app.setting("keepAcrossRestarts").switch(true);
   app.restart();
   assert!(under(app, 900).is_empty());
});

scenario!(
   retains_the_original_when_a_legacy_row_is_malformed,
   storage = Some(
      r#"{"history:1":[{"id":900,"content":"one","changes":[{"text":"zero","removed":false,"at":1}],"attachments":[]},{"id":901,"changes":"bad"}]}"#
   ),
   settings = &[
      ("keepAcrossRestarts", Chosen::Switch(true)),
      ("daysToKeep", Chosen::Number(0.0))
   ],
   |app| {
      if !uses_database() {
         return;
      }
      assert!(under(app, 900).is_empty());
      app.restart();
      assert!(under(app, 900).is_empty());
      let path = phoenix_runtime::state()
         .unwrap()
         .storage_path("message-logger");
      let original = std::fs::read_to_string(path).unwrap();
      assert!(original.contains("history:1") && original.contains("zero"));
   }
);

scenario!(an_edit_before_the_first_draw_keeps_older_edits, |app| {
   if !uses_database() {
      return;
   }
   app.setting("keepAcrossRestarts").switch(true);
   let _ = app.receive(Event::MessageCreate, &Message::new(900).saying("first"));
   let _ = app.receive(Event::MessageUpdate, &Message::new(900).saying("second"));
   app.restart();
   let _ = app.receive(Event::MessageUpdate, &Message::new(900).saying("third"));
   app.restart();
   let history = under(app, 900).join("");
   assert!(history.contains("first") && history.contains("second"));
});
