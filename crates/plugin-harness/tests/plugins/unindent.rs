use plugin_harness::{
   Event,
   Message,
   Read,
   Received,
   scenario,
};

const HISTORY: Read = Read::Messages { channel: 1 };

scenario!(removes_shared_indentation_from_a_fenced_block, |app| {
   let message =
      Message::new(900).saying("```rust\n    fn main() {\n        println!(\"hi\");\n    }\n```");

   let shown = app
      .receive(Event::MessageCreate, &message)
      .expect("Discord takes the message");

   assert_eq!(
      shown.content(),
      "```rust\nfn main() {\n    println!(\"hi\");\n}\n```"
   );
});

scenario!(leaves_a_block_with_no_shared_indentation_unchanged, |app| {
   let message = Message::new(900).saying("```make\nall:\n\t@echo ok\n```");

   let shown = app
      .receive(Event::MessageCreate, &message)
      .expect("Discord takes the message");

   assert_eq!(shown.content(), "```make\nall:\n\t@echo ok\n```");
});

scenario!(preserves_inner_tabs_after_stripping_shared_spaces, |app| {
   let message = Message::new(900).saying("```make\n  all:\n  \t@echo ok\n```");

   let shown = app
      .receive(Event::MessageCreate, &message)
      .expect("Discord takes the message");

   assert_eq!(shown.content(), "```make\nall:\n\t@echo ok\n```");
});

scenario!(handles_indented_closing_fence_one_liners_and_four_ticks, |app| {
   assert_eq!(
      app.send("```rust\n    let x = 1;\n  ```").as_deref(),
      Some("```rust\nlet x = 1;\n```")
   );
   assert_eq!(
      app.send("```rust\n    x```").as_deref(),
      Some("```rust\nx```")
   );
   assert_eq!(
      app.send("````md\n    ```\n    code\n    ```\n````").as_deref(),
      Some("````md\n```\ncode\n```\n````")
   );
});

scenario!(unindents_edits_and_fetched_message_history, |app| {
   let edit = Message::new(900).saying("```py\n    def f():\n        return 1\n```");
   let updated = app
      .receive(Event::MessageUpdate, &edit)
      .expect("Discord takes the edit");
   assert_eq!(updated.content(), "```py\ndef f():\n    return 1\n```");

   let page = app.reads::<Vec<Received>>(HISTORY, &[edit]);
   assert_eq!(page[0].content(), "```py\ndef f():\n    return 1\n```");
});

scenario!(trims_indentation_from_text_you_send, |app| {
   assert_eq!(
      app.send("```python\n    def f():\n        return 1\n```").as_deref(),
      Some("```python\ndef f():\n    return 1\n```")
   );
});

scenario!(leaves_text_without_fences_unchanged, |app| {
   assert_eq!(app.send("just some text").as_deref(), Some("just some text"));
});
