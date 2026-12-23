use phoenix_runtime::{
   CommandOutcome,
   arguments::{
      Argument,
      Attachment,
      Value,
   },
};
use plugin_harness::{
   Api,
   App,
   Channel,
   Method,
   RawRequest,
   scenario,
};
use serde_json::json;

const UPLOAD: &str = "https://uploads.example/6a08e58a/clip.mp4?upload_id=secret";
const UPLOADED: &str = "6a08e58a/clip.mp4";
/// What Discord knows a clip's file by: a 24-byte ISO BMFF `uuid` box
/// containing `a1c85299-3346-4db8-88f0-83f57a75a5ef`.
const MARKER: [u8; 24] = [
   0x00, 0x00, 0x00, 0x18, 0x75, 0x75, 0x69, 0x64, 0xA1, 0xC8, 0x52, 0x99, 0x33, 0x46, 0x4D, 0xB8,
   0x88, 0xF0, 0x83, 0xF5, 0x7A, 0x75, 0xA5, 0xEF,
];
const CAP: usize = 25 << 20;
/// What the user reads as an upload starts.
const UPLOADING: &str = "Uploading clip.mp4";

/// The start of a file whose `ftyp` box names `brand`.
fn video(brand: &str) -> Vec<u8> {
   format!("\0\0\0\u{14}ftyp{brand}\0\0\u{2}\0{brand}\0\0\0\u{8}mdat").into_bytes()
}

/// What `/clip` runs with: a file holding `bytes`, and `title` when there is
/// one.
fn picked(bytes: Vec<u8>, title: Option<&str>) -> Vec<Argument> {
   let mut picked = vec![Argument {
      name:  "clip".to_owned(),
      value: Value::Attachment(Attachment {
         filename: "clip.mp4".to_owned(),
         content_type: "video/mp4".to_owned(),
         bytes,
      }),
   }];
   picked.extend(title.map(|title| {
      Argument {
         name:  "title".to_owned(),
         value: Value::Text(title.to_owned()),
      }
   }));
   picked
}

fn clip(app: &App, bytes: Vec<u8>, title: Option<&str>) {
   assert_eq!(
      app.command_with("clip", picked(bytes, title)),
      CommandOutcome::Nothing
   );
}

fn reservation(channel: Channel) -> Api {
   Api::Other {
      method: Method::Post,
      path:   format!("/channels/{}/attachments", channel.id()),
   }
}

const fn message(channel: Channel) -> Api {
   Api::SendMessage {
      channel: channel.id(),
      content: String::new(),
   }
}

/// An open channel where Discord takes the reservation and nothing else.
fn reserving(app: &App) -> Channel {
   let channel = app.server().channel().open();
   app.reply_with(
      reservation(channel),
      200,
      &json!({"attachments": [{"id": null, "upload_url": UPLOAD, "upload_filename": UPLOADED}]}),
   );
   channel
}

/// An open channel where Discord takes the reservation and the message, and
/// its storage answers the upload with `put`.
fn accepting(app: &App, put: u16) -> Channel {
   let channel = reserving(app);
   app.web(UPLOAD, put, &"");
   app.reply(message(channel), 200);
   channel
}

/// Each request's method and where it went.
fn sent(app: &App) -> Vec<(String, String)> {
   app.raw_requests()
      .into_iter()
      .map(|request| (request.method, request.url))
      .collect()
}

/// What a clip that failed once its upload was reserved leaves behind: no
/// message, and the upload deleted.
fn cleaned_up(channel: Channel) -> [(String, String); 3] {
   [
      ("POST", format!("/channels/{}/attachments", channel.id())),
      ("PUT", UPLOAD.to_owned()),
      ("DELETE", "/attachments/6a08e58a%2Fclip.mp4".to_owned()),
   ]
   .map(|(method, url)| (method.to_owned(), url))
}

fn body(request: &RawRequest) -> serde_json::Value {
   serde_json::from_slice(&request.body).expect("Discord gets JSON")
}

scenario!(sends_a_marked_mp4_as_a_clip, |app| {
   let channel = accepting(app, 200);
   let file = video("isom");
   let marked = [&file[..], &MARKER].concat();

   clip(app, file, Some("Ace \"clutch\""));

   let requests = app.raw_requests();
   let [reserve, put, message] = &requests[..] else {
      panic!(
         "not a reservation, an upload and a message: {:?}",
         sent(app)
      );
   };
   assert_eq!(reserve.method, "POST");
   assert_eq!(
      reserve.url,
      format!("/channels/{}/attachments", channel.id())
   );
   assert_eq!(
      body(reserve),
      json!({"files": [{
         "filename": "clip.mp4",
         "file_size": marked.len(),
         "is_clip": true,
         "original_content_type": "video/mp4",
      }]})
   );
   assert_eq!(*put, RawRequest {
      method:  "PUT".to_owned(),
      url:     UPLOAD.to_owned(),
      headers: vec![("Content-Type".to_owned(), "video/mp4".to_owned())],
      body:    marked,
   });
   assert_eq!(message.method, "POST");
   assert_eq!(message.url, format!("/channels/{}/messages", channel.id()));
   let mut posted = body(message);
   let created = posted["attachments"][0]["clip_created_at"].take();
   assert_eq!(
      posted,
      json!({"content": "", "attachments": [{
         "id": "0",
         "filename": "clip.mp4",
         "uploaded_filename": UPLOADED,
         "title": "Ace \"clutch\"",
         "is_clip": true,
         "clip_created_at": null,
         "clip_participant_ids": [app.me().to_string()],
      }]})
   );
   let age = rusqlite::Connection::open_in_memory()
      .unwrap()
      .query_row(
         "SELECT unixepoch() - unixepoch(?1)",
         [created.as_str()],
         |row| row.get::<_, i64>(0),
      )
      .expect("SQLite reads the time");
   assert!((0..60).contains(&age), "{created} is {age} seconds ago");
   assert_eq!(app.toasts(), [UPLOADING]);
});

scenario!(leaves_a_file_with_the_marker_as_it_is, |app| {
   accepting(app, 200);
   let marked = [&video("mp42")[..], &MARKER].concat();

   clip(app, marked.clone(), None);

   let [reserve, put, message] = &app.raw_requests()[..] else {
      panic!(
         "not a reservation, an upload and a message: {:?}",
         sent(app)
      );
   };
   assert_eq!(body(reserve)["files"][0]["file_size"], marked.len());
   assert_eq!(put.body, marked);
   assert_eq!(body(message)["attachments"][0].get("title"), None);
});

scenario!(strips_metadata_from_existing_clip_uuid_box, |app| {
   accepting(app, 200);
   let base = video("mp42");
   let meta = b"{\"id\":\"local-clip\"}";
   let box_len = u32::try_from(24 + meta.len()).unwrap();
   let mut with_meta = base.clone();
   with_meta.extend_from_slice(&box_len.to_be_bytes());
   with_meta.extend_from_slice(&MARKER[4..]);
   with_meta.extend_from_slice(meta);

   clip(app, with_meta, None);

   let expected = [&base[..], &MARKER].concat();
   let [reserve, put, _] = &app.raw_requests()[..] else {
      panic!(
         "not a reservation, an upload and a message: {:?}",
         sent(app)
      );
   };
   assert_eq!(body(reserve)["files"][0]["file_size"], expected.len());
   assert_eq!(put.body, expected);
});

scenario!(
   accepts_avc1_and_m4v_mp4_brands_and_omits_blank_title,
   |app| {
      accepting(app, 200);

      clip(app, video("avc1"), Some("   "));
      clip(app, video("M4V "), None);

      let requests = app.raw_requests();
      assert_eq!(requests.len(), 6);
      assert_eq!(body(&requests[2])["attachments"][0].get("title"), None);
      assert_eq!(body(&requests[5])["attachments"][0].get("title"), None);
   }
);

scenario!(refuses_what_is_no_mp4, |app| {
   accepting(app, 200);
   // An iPhone's movies and photos open with the same box.
   let others = [
      b"\x1A\x45\xDF\xA3 matroska".to_vec(),
      video("qt  "),
      video("heic"),
   ];

   for other in others {
      clip(app, other, None);
   }

   assert_eq!(app.toasts(), ["clip.mp4 is not an MP4"; 3]);
   assert_eq!(sent(app), []);
});

scenario!(takes_a_file_up_to_the_cap, |app| {
   accepting(app, 200);
   let mut file = video("isom");
   file.resize(CAP + 1, 0);

   clip(app, file.clone(), None);
   assert_eq!(app.toasts(), [
      "clip.mp4 is over 25 MiB, the most /clip takes"
   ]);
   assert_eq!(sent(app), []);

   file.truncate(CAP);
   clip(app, file, None);
   assert_eq!(app.toasts()[1..], [UPLOADING]);
   assert_eq!(app.raw_requests()[1].body.len(), CAP + MARKER.len());
});

scenario!(says_how_to_fix_what_discord_calls_no_valid_clip, |app| {
   let channel = accepting(app, 200);
   app.reply_with(
      message(channel),
      400,
      &json!({"message": "Not a valid clip", "code": 50174}),
   );

   clip(app, video("isom"), None);

   assert_eq!(app.toasts(), [
      UPLOADING,
      "Discord says this is not a valid clip. Re-encode it to H.264 video with AAC audio and try \
       again"
   ]);
   let mut requests = sent(app);
   assert_eq!(
      requests.remove(2).1,
      format!("/channels/{}/messages", channel.id())
   );
   assert_eq!(requests, cleaned_up(channel));
});

scenario!(sends_no_message_when_the_upload_fails, |app| {
   let channel = accepting(app, 403);

   clip(app, video("isom"), None);

   assert_eq!(app.toasts(), [
      UPLOADING,
      "The upload failed (403), so nothing was sent"
   ]);
   assert_eq!(sent(app), cleaned_up(channel));
});

scenario!(never_shows_the_upload_url, |app| {
   let channel = reserving(app);

   clip(app, video("isom"), None);

   assert_eq!(app.toasts(), [
      UPLOADING,
      "The upload failed, so nothing was sent"
   ]);
   assert_eq!(sent(app), cleaned_up(channel));
});

scenario!(says_when_the_channel_takes_no_files, |app| {
   let channel = accepting(app, 200);
   app.reply_with(
      reservation(channel),
      403,
      &json!({"message": "Missing Permissions", "code": 50013}),
   );

   clip(app, video("isom"), None);

   assert_eq!(app.toasts(), [
      "You aren't allowed to send files in this channel"
   ]);
   assert_eq!(sent(app), cleaned_up(channel)[..1]);
});

scenario!(sends_nothing_as_an_account_switched_to_meanwhile, |app| {
   let channel = accepting(app, 200);
   app.switch_on_fetch(42);

   clip(app, video("isom"), None);

   assert_eq!(app.toasts(), [
      UPLOADING,
      "You switched accounts during the upload, so nothing was sent"
   ]);
   // Neither the message nor cleanup DELETE goes out under the switched account.
   assert_eq!(sent(app), cleaned_up(channel)[..2]);
});

scenario!(says_it_is_uploading_before_the_upload_ends, |app| {
   accepting(app, 200);
   // What this one says comes while the upload is still open.
   app.command_on_fetch("clip", picked(b"no video".to_vec(), None));

   clip(app, video("isom"), None);

   assert_eq!(app.toasts(), [UPLOADING, "clip.mp4 is not an MP4"]);
});

scenario!(takes_no_second_clip_while_one_uploads, |app| {
   accepting(app, 200);
   app.command_on_fetch("clip", picked(video("isom"), None));

   clip(app, video("isom"), None);

   assert_eq!(app.toasts(), [
      UPLOADING,
      "A clip is still uploading, so this one was not sent"
   ]);
   // One clip's reservation, upload and message.
   assert_eq!(sent(app).len(), 3);
});

scenario!(takes_another_clip_however_the_last_one_ended, |app| {
   let goes_out = || {
      let before = sent(app).len();
      clip(app, video("isom"), None);
      assert!(sent(app).len() > before, "{:?}", app.toasts());
   };

   accepting(app, 200);
   goes_out();

   // Each goes out, then fails in a way of its own.
   app.reply(reservation(accepting(app, 200)), 500);
   goes_out();
   accepting(app, 403);
   goes_out();
   app.reply(message(accepting(app, 200)), 400);
   goes_out();
   accepting(app, 200);
   app.switch_on_fetch(42);
   goes_out();

   app.accounts(app.me(), false);
   goes_out();
});

scenario!(lets_an_account_switched_to_send_its_own_meanwhile, |app| {
   accepting(app, 200);
   app.switch_on_fetch(42);
   app.command_on_fetch("clip", picked(video("isom"), None));

   clip(app, video("isom"), None);

   let senders = app
      .raw_requests()
      .iter()
      .filter(|request| request.url.ends_with("/messages"))
      .map(|request| body(request)["attachments"][0]["clip_participant_ids"].take())
      .collect::<Vec<_>>();
   assert_eq!(senders, [json!(["42"])]);
});
