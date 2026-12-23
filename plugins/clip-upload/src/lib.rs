//! `/clip` sends an MP4 as a Discord clip: it reserves an upload, puts the file
//! there, then posts the message that uses it.

use std::{
   cell::RefCell,
   collections::VecDeque,
};

use sunbird::plugin::{
   commands::{
      Command,
      CommandOption,
      CommandShape,
      File,
      Invocation,
      OptionKind,
      OptionValue,
      Outcome,
      declare_command,
   },
   discord::Response,
   discord_write::{
      Write,
      WriteMethod,
      send,
   },
   host::{
      current_user,
      defer,
      now,
   },
   http::{
      Method,
      Request,
      fetch,
   },
   log::{
      Level,
      write as log_write,
   },
   types::Place,
   ui::toast,
};

/// What the host's file picker stops at.
const LARGEST_MIB: usize = 25;
/// Discord's clip `uuid` box: 24-byte big-endian size (`0x18`), `"uuid"`, and
/// `a1c85299-3346-4db8-88f0-83f57a75a5ef`. Discord's own uploader strips any
/// local metadata after the UUID and sends this 24-byte box at the end of the
/// MP4.
const MARKER: &[u8; 24] =
   b"\x00\x00\x00\x18uuid\xA1\xC8\x52\x99\x33\x46\x4D\xB8\x88\xF0\x83\xF5\x7A\x75\xA5\xEF";
/// The 16-byte clip UUID inside [`MARKER`].
const CLIP_UUID: &[u8; 16] = b"\xA1\xC8\x52\x99\x33\x46\x4D\xB8\x88\xF0\x83\xF5\x7A\x75\xA5\xEF";
/// What the upload is reserved as, which the PUT has to repeat.
const MP4: &str = "video/mp4";

#[derive(sunbird_sdk::ToJson)]
struct Reservation<'a> {
   files: Vec<Reserved<'a>>,
}

#[derive(sunbird_sdk::ToJson)]
struct Reserved<'a> {
   filename:              &'a str,
   file_size:             usize,
   is_clip:               bool,
   original_content_type: &'a str,
}

#[derive(sunbird_sdk::FromJson)]
struct Slots {
   attachments: Vec<Slot>,
}

/// Where Discord takes a reserved upload, and its name for it.
#[derive(sunbird_sdk::FromJson)]
struct Slot {
   upload_url:      String,
   upload_filename: String,
}

#[derive(sunbird_sdk::ToJson)]
struct Message<'a> {
   content:     &'a str,
   attachments: Vec<Clip<'a>>,
}

#[derive(sunbird_sdk::ToJson)]
struct Clip<'a> {
   id:                   &'a str,
   filename:             &'a str,
   uploaded_filename:    &'a str,
   #[json(skip_if_none)]
   title:                Option<String>,
   is_clip:              bool,
   clip_created_at:      String,
   clip_participant_ids: Vec<String>,
}

#[derive(sunbird_sdk::FromJson)]
struct Refusal {
   code:    u32,
   message: String,
}

/// A file for `channel`, sent as account `me`.
struct Picked {
   file:    File,
   title:   Option<String>,
   channel: u64,
   me:      u64,
}

thread_local! {
   static COMMAND: RefCell<Option<Command>> = const { RefCell::new(None) };
   /// What `deferred` has yet to send.
   static PICKED: RefCell<VecDeque<Picked>> = const { RefCell::new(VecDeque::new()) };
   /// The accounts a clip is uploading for. An upload outlasts a switch to
   /// another account, which can send its own meanwhile.
   static UPLOADING: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
}

/// Whether `bytes` start with the `ftyp` box of an MP4. QuickTime movies and
/// HEIC photos start with one too, naming other brands.
fn is_mp4(bytes: &[u8]) -> bool {
   bytes
      .first_chunk()
      .and_then(|size| bytes.get(4..u32::from_be_bytes(*size) as usize))
      .and_then(|ftyp| ftyp.strip_prefix(b"ftyp"))
      .is_some_and(|brands| {
         // The second word is a version.
         brands
            .as_chunks::<4>()
            .0
            .iter()
            .enumerate()
            .any(|(at, brand)| {
               at != 1
                  && (brand.starts_with(b"iso")
                     || brand.starts_with(b"mp4")
                     || brand == b"avc1"
                     || brand == b"M4V ")
            })
      })
}

/// `ms` since the Unix epoch as Discord's client writes a time, like
/// `2026-01-02T03:04:05.678Z`.
fn timestamp(ms: u64) -> String {
   let seconds = ms / 1000;
   // Days to a civil date, after Howard Hinnant's `civil_from_days`.
   let days = seconds / 86_400 + 719_468;
   let (era, day_of_era) = (days / 146_097, days % 146_097);
   let year_of_era =
      (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
   let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
   let shifted = (5 * day_of_year + 2) / 153;
   let day_of_month = day_of_year - (153 * shifted + 2) / 5 + 1;
   let month = if shifted < 10 {
      shifted + 3
   } else {
      shifted - 9
   };
   let year = year_of_era + era * 400 + u64::from(month <= 2);
   format!(
      "{year:04}-{month:02}-{day_of_month:02}T{:02}:{:02}:{:02}.{:03}Z",
      seconds / 3600 % 24,
      seconds / 60 % 60,
      seconds % 60,
      ms % 1000
   )
}

/// `text` as one segment of a path.
fn segment(text: &str) -> String {
   text
      .bytes()
      .map(|byte| {
         if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            char::from(byte).to_string()
         } else {
            format!("%{byte:02X}")
         }
      })
      .collect()
}

/// The body of an answer that took the request, else why Discord didn't.
fn accepted(response: Response) -> Result<String, String> {
   if (200..300).contains(&response.status) {
      return Ok(response.body);
   }
   Err(match Refusal::parse(&response.body) {
      Some(Refusal { code: 50174, .. }) => {
         "Discord says this is not a valid clip. Re-encode it to H.264 video with AAC audio and \
          try again"
            .to_owned()
      },
      Some(Refusal { code: 40005, .. }) => {
         "The file is over Discord's own size limit for you here".to_owned()
      },
      Some(Refusal {
         code: 50001 | 50013,
         ..
      }) => "You aren't allowed to send files in this channel".to_owned(),
      Some(refusal) => format!("Discord refused the clip: {}", refusal.message),
      None => format!("Discord refused the clip ({})", response.status),
   })
}

/// Marks the account in front as uploading and returns it, else says why `file`
/// can't go out.
fn start(file: &File) -> Result<u64, String> {
   let me = current_user().ok_or("Discord has not signed in yet")?;
   if file.bytes.len() > LARGEST_MIB << 20 {
      return Err(format!(
         "{} is over {LARGEST_MIB} MiB, the most /clip takes",
         file.filename
      ));
   }
   if !is_mp4(&file.bytes) {
      return Err(format!("{} is not an MP4", file.filename));
   }
   if UPLOADING.with_borrow(|uploading| uploading.contains(&me)) {
      return Err("A clip is still uploading, so this one was not sent".to_owned());
   }
   UPLOADING.with_borrow_mut(|uploading| uploading.push(me));
   Ok(me)
}

/// Has Discord reserve an upload for `file`.
async fn reserve(file: &File, channel: u64) -> Result<Slot, String> {
   let reservation = Reservation {
      files: vec![Reserved {
         filename:              &file.filename,
         file_size:             file.bytes.len(),
         is_clip:               true,
         original_content_type: MP4,
      }],
   };
   let slots = send(Write {
      method: WriteMethod::Post,
      path:   format!("/channels/{channel}/attachments"),
      body:   Some(reservation.to_json()),
   })
   .await
   .map_err(|_| "Could not reach Discord".to_owned())
   .and_then(accepted)?;
   Slots::parse(&slots)
      .and_then(|slots| slots.attachments.into_iter().next())
      .ok_or_else(|| "Discord gave the clip no place to upload to".to_owned())
}

/// Ensures `bytes` contains Discord's top-level clip `uuid` box. Strips any
/// trailing metadata payload from an existing trailing clip box so it matches
/// Discord's own uploader.
fn stamp_mp4(bytes: &mut Vec<u8>) {
   let mut at = 0usize;
   while let Some(header) = bytes.get(at..at + 8) {
      let raw_size = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);
      let kind = &header[4..8];
      let (box_len, header_len) = match raw_size {
         0 => {
            if kind == b"uuid" && bytes.get(at + 8..at + 24) == Some(CLIP_UUID.as_slice()) {
               bytes.truncate(at);
               break;
            }
            // A real top-level box extending to EOF would swallow an appended
            // marker unless its length is fixed first.
            if kind.iter().all(u8::is_ascii_graphic)
               && let Ok(len) = u32::try_from(bytes.len() - at)
            {
               bytes[at..at + 4].copy_from_slice(&len.to_be_bytes());
            }
            break;
         },
         1 => {
            let Some(ext) = bytes.get(at + 8..at + 16) else {
               break;
            };
            let ext_len = u64::from_be_bytes([
               ext[0], ext[1], ext[2], ext[3], ext[4], ext[5], ext[6], ext[7],
            ]);
            let Ok(len) = usize::try_from(ext_len) else {
               break;
            };
            (len, 16usize)
         },
         size => (size as usize, 8usize),
      };
      let Some(end) = at.checked_add(box_len) else {
         break;
      };
      if box_len < header_len || end > bytes.len() {
         break;
      }
      if kind == b"uuid"
         && bytes.get(at + header_len..at + header_len + 16) == Some(CLIP_UUID.as_slice())
      {
         if end == bytes.len() && box_len == MARKER.len() && header_len == 8 {
            return;
         }
         if end == bytes.len() {
            bytes.truncate(at);
            break;
         }
         return;
      }
      at = end;
   }
   if !bytes.ends_with(MARKER) {
      // Growing the usual way doubles it, and a plugin's memory never shrinks.
      bytes.reserve_exact(MARKER.len());
      bytes.extend_from_slice(MARKER);
   }
}

/// Sends a clip [`start`] let through, telling the user when the upload starts
/// and what went wrong.
async fn send_clip(picked: Picked) {
   let Picked {
      mut file,
      title,
      channel,
      me,
   } = picked;
   stamp_mp4(&mut file.bytes);
   let (sent, slot) = match reserve(&file, channel).await {
      Ok(slot) => {
         toast(&format!("Uploading {}", file.filename));
         let sent = deliver(file, title, &slot, channel, me).await;
         (sent, Some(slot))
      },
      Err(why) => (Err(why), None),
   };
   UPLOADING.with_borrow_mut(|uploading| uploading.retain(|&account| account != me));
   let Err(why) = sent else {
      return;
   };
   // Told before the cleanup, which a dead network can hold for 30 seconds.
   toast(&why);
   // Never send cleanup for account `me` through a different account's session.
   if let Some(slot) = slot
      && current_user() == Some(me)
   {
      // An upload no message uses is the client's to delete
      // (<https://docs.discord.food/topics/cloud-uploads#delete-attachment>).
      match send(Write {
         method: WriteMethod::Delete,
         path:   format!("/attachments/{}", segment(&slot.upload_filename)),
         body:   None,
      })
      .await
      {
         Ok(response) if (200..300).contains(&response.status) || response.status == 404 => {},
         Ok(response) => {
            log_write(
               Level::Warn,
               &format!(
                  "clip-upload: failed to delete unused upload (status {})",
                  response.status
               ),
            );
         },
         Err(_) => {
            log_write(
               Level::Warn,
               "clip-upload: failed to delete unused upload (request failed)",
            );
         },
      }
   }
}

/// Uploads `file` to `slot`, then posts the message that uses it.
async fn deliver(
   file: File,
   title: Option<String>,
   slot: &Slot,
   channel: u64,
   me: u64,
) -> Result<(), String> {
   let put = fetch(Request {
      method:  Method::Put,
      url:     slot.upload_url.clone(),
      headers: vec![("Content-Type".to_owned(), MP4.to_owned())],
      body:    Some(file.bytes),
   })
   .await;
   match put {
      Ok(response) if (200..300).contains(&response.status) => {},
      Ok(response) => {
         return Err(format!(
            "The upload failed ({}), so nothing was sent",
            response.status
         ));
      },
      // The error quotes the upload URL, which lets anyone write to it.
      Err(_) => return Err("The upload failed, so nothing was sent".to_owned()),
   }
   let message = Message {
      content:     "",
      attachments: vec![Clip {
         id: "0",
         filename: &file.filename,
         uploaded_filename: &slot.upload_filename,
         title,
         is_clip: true,
         // The picker hands over no date.
         clip_created_at: timestamp(now()),
         // Only who sends it, since the file doesn't say who else is in it.
         clip_participant_ids: vec![me.to_string()],
      }],
   };
   let body = message.to_json();
   // Requests go out as whichever account is in front right before dispatch.
   if current_user() != Some(me) {
      return Err("You switched accounts during the upload, so nothing was sent".to_owned());
   }
   send(Write {
      method: WriteMethod::Post,
      path:   format!("/channels/{channel}/messages"),
      body:   Some(body),
   })
   .await
   .map_err(|_| {
      "Discord didn't answer, so check whether the clip is there before trying again".to_owned()
   })
   .and_then(accepted)
   .map(drop)
}

struct ClipUpload;

#[sunbird_sdk::plugin(
   platform: "desktop",
   grants: [discord_write, http],
   description: "Sends an MP4 of up to 25 MiB as a Discord clip with /clip, opening a file picker \
                 when run (Desktop)",
   version: "0.1.0",
   // The first release whose commands take files.
   min_sunbird: "2026.12.10.1147",
   author: "DarkPhilosophy",
)]
impl Plugin for ClipUpload {
   async fn init() -> Result<(), String> {
      let command = declare_command(
         0,
         "clip",
         "Opens a file picker to send an MP4 as a clip",
         None,
         &CommandShape::Options(vec![
            CommandOption {
               name: "clip".to_owned(),
               description: format!("An MP4 of up to {LARGEST_MIB} MiB"),
               kind: OptionKind::Attachment,
               required: true,
               ..Default::default()
            },
            CommandOption {
               name: "title".to_owned(),
               description: "Optional clip title (a file picker opens when you send /clip)"
                  .to_owned(),
               max_length: Some(1024),
               ..Default::default()
            },
         ]),
      )
      .map_err(|err| format!("no /clip: {err:?}"))?;
      COMMAND.set(Some(command));
      Ok(())
   }

   async fn invoked(_tag: u32, invocation: Invocation, place: Place) -> Outcome {
      let (mut file, mut title) = (None, None);
      for argument in invocation.arguments {
         match argument.value {
            OptionValue::Attachment(picked) => file = Some(picked),
            OptionValue::Text(typed) => {
               let trimmed = typed.trim();
               if !trimmed.is_empty() {
                  title = Some(trimmed.to_owned());
               }
            },
            _ => {},
         }
      }
      let Some(channel) = place.channel else {
         return Outcome::Reply("Open a channel to send a clip in".to_owned());
      };
      let Some(file) = file else {
         return Outcome::Reply("Pick an MP4 to send as a clip".to_owned());
      };
      // Checked before the command returns: by the time `deferred` runs, the
      // upload that should stop this one may have ended.
      let me = match start(&file) {
         Ok(me) => me,
         Err(why) => return Outcome::Reply(why),
      };
      let picked = Picked {
         file,
         title,
         channel,
         me,
      };
      PICKED.with_borrow_mut(|waiting| waiting.push_back(picked));
      // JavaScript plugins stand still until a command returns, so the upload
      // starts after this one has.
      defer(0, 0);
      Outcome::None
   }

   async fn deferred(_tag: u32, _id: u64) {
      if let Some(picked) = PICKED.with_borrow_mut(VecDeque::pop_front) {
         send_clip(picked).await;
      }
   }
}
