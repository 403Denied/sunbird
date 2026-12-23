//! Discord's own API requests and their responses for the network panel.
//!
//! Kept in memory only while the debug shell listens. Credential headers
//! (`CREDENTIALS`) and secret bodies are redacted by default on read, and
//! revealed only when a request asks for `unredact=1`.

use std::{
   collections::VecDeque,
   sync::{
      Mutex,
      MutexGuard,
      PoisonError,
      atomic::{
         AtomicU64,
         Ordering,
      },
   },
   time::{
      Duration,
      SystemTime,
      UNIX_EPOCH,
   },
};

use serde::Serialize;

use crate::remote::{
   self,
   Reply,
};

const MAX_ENTRIES: usize = 256;
const MAX_BODY: usize = 128 << 10;

static LOG: Mutex<VecDeque<Exchange>> = Mutex::new(VecDeque::new());
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

struct Exchange {
   id:               u64,
   method:           String,
   api_base:         String,
   /// Under the API base, with the query.
   path:             String,
   /// Unix milliseconds.
   time:             u64,
   request:          Body,
   request_headers:  Vec<Header>,
   response:         Option<Answer>,
   /// `None` where the platform does not read them, as for streamed bodies.
   response_headers: Option<Vec<Header>>,
   /// Sent for a plugin rather than by Discord.
   plugin:           bool,
}

#[derive(Serialize)]
struct ExchangeView<'a> {
   id:               u64,
   method:           &'a str,
   api_base:         &'a str,
   path:             &'a str,
   time:             u64,
   request:          BodyView<'a>,
   request_headers:  Vec<HeaderView<'a>>,
   response:         Option<AnswerView<'a>>,
   response_headers: Option<Vec<HeaderView<'a>>>,
   #[serde(skip_serializing_if = "std::ops::Not::not")]
   plugin:           bool,
}

impl Exchange {
   fn view(&self, unredact: bool) -> ExchangeView<'_> {
      ExchangeView {
         id:               self.id,
         method:           &self.method,
         api_base:         &self.api_base,
         path:             &self.path,
         time:             self.time,
         request:          self.request.view(unredact),
         request_headers:  headers_view(&self.request_headers, unredact),
         response:         self.response.as_ref().map(|answer| answer.view(unredact)),
         response_headers: self
            .response_headers
            .as_deref()
            .map(|headers| headers_view(headers, unredact)),
         plugin:           self.plugin,
      }
   }
}

/// Headers whose values are credentials, matched without case.
const CREDENTIALS: [&str; 4] = ["authorization", "proxy-authorization", "cookie", "set-cookie"];
const MASKED: &str = "[redacted]";

/// A captured header as `(name, value)`.
struct Header(String, String);

/// A header as `[name, value]`, masked unless unredacted.
#[derive(Serialize)]
struct HeaderView<'a>(&'a str, &'a str);

fn headers(pairs: &[(String, String)]) -> Vec<Header> {
   pairs
      .iter()
      .map(|(name, value)| Header(name.clone(), value.clone()))
      .collect()
}

fn is_credential(name: &str) -> bool {
   CREDENTIALS
      .iter()
      .any(|masked| name.eq_ignore_ascii_case(masked))
}

fn headers_view(pairs: &[Header], unredact: bool) -> Vec<HeaderView<'_>> {
   pairs
      .iter()
      .map(|Header(name, value)| {
         HeaderView(
            name,
            if !unredact && is_credential(name) {
               MASKED
            } else {
               value
            },
         )
      })
      .collect()
}

struct Answer {
   status: i32,
   ms:     u64,
   body:   Body,
}

#[derive(Serialize)]
struct AnswerView<'a> {
   status: i32,
   ms:     u64,
   body:   BodyView<'a>,
}

impl Answer {
   fn view(&self, unredact: bool) -> AnswerView<'_> {
      AnswerView {
         status: self.status,
         ms:     self.ms,
         body:   self.body.view(unredact),
      }
   }
}

struct Body {
   size:      usize,
   /// The first [`MAX_BODY`] bytes.
   text:      String,
   /// Whether the body can carry a credential, redacted unless `unredact` is set.
   secret:    bool,
   truncated: bool,
}

#[derive(Serialize)]
struct BodyView<'a> {
   size:      usize,
   /// The first [`MAX_BODY`] bytes, `None` when redacted.
   text:      Option<&'a str>,
   truncated: bool,
}

impl Body {
   fn of(path: &str, bytes: &[u8]) -> Self {
      let kept = &bytes[..bytes.len().min(MAX_BODY)];
      let text = String::from_utf8_lossy(kept).into_owned();
      let is_secret = secret(path, &text);
      Self {
         size:      bytes.len(),
         text,
         secret:    is_secret,
         truncated: kept.len() < bytes.len(),
      }
   }

   fn view(&self, unredact: bool) -> BodyView<'_> {
      BodyView {
         size:      self.size,
         text:      (unredact || !self.secret).then_some(self.text.as_str()),
         truncated: self.truncated,
      }
   }
}

/// Logins, MFA and `OAuth2` grants, and any body with a token or password
/// field (like a password change and its reply, which holds the new token, or
/// the connections list, which holds each linked account's access token).
// ponytail: key match on compact JSON, misses a credential under another name.
pub(crate) fn secret(path: &str, text: &str) -> bool {
   path.starts_with("/auth/")
      || path.starts_with("/oauth2/")
      || ["\"token\"", "\"password\"", "\"access_token\""]
         .iter()
         .any(|key| text.contains(key))
}

#[derive(Serialize)]
struct Summary<'a> {
   id:     u64,
   method: &'a str,
   path:   &'a str,
   time:   u64,
   status: Option<i32>,
   ms:     Option<u64>,
   size:   Option<usize>,
   #[serde(skip_serializing_if = "std::ops::Not::not")]
   plugin: bool,
}

fn log() -> MutexGuard<'static, VecDeque<Exchange>> {
   LOG.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Logs a request to `url` while the debug shell listens, returning its id
/// for [`finish`].
pub fn start(method: &str, url: &str, sent: &[(String, String)], body: &[u8]) -> Option<u64> {
   if !remote::listening() {
      return None;
   }
   let path = crate::discord::api_path(url)?;
   let base = url.strip_suffix(path)?;
   // Never retain URL credentials or a query containing an API-looking path.
   if base.contains(['@', '?', '#']) {
      return None;
   }
   let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
   let time = SystemTime::now()
      .duration_since(UNIX_EPOCH)
      .map_or(0, |since| {
         u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
      });
   let entry = Exchange {
      id,
      method: method.to_owned(),
      api_base: base.to_owned(),
      path: path.to_owned(),
      time,
      request: Body::of(path, body),
      request_headers: headers(sent),
      response: None,
      response_headers: None,
      plugin: false,
   };
   let mut log = log();
   if log.len() == MAX_ENTRIES {
      log.pop_front();
   }
   log.push_back(entry);
   drop(log);
   Some(id)
}

/// Marks request `id` as one a plugin sent, unless it left the log.
pub fn sent_for_plugin(id: u64) {
   let mut log = log();
   if let Some(entry) = log.iter_mut().rev().find(|entry| entry.id == id) {
      entry.plugin = true;
   }
}

/// Adds the response to request `id`, unless it left the log.
pub fn finish(id: u64, status: i32, body: &[u8], took: Duration) {
   let mut log = log();
   if let Some(entry) = log.iter_mut().rev().find(|entry| entry.id == id) {
      entry.response = Some(Answer {
         status,
         ms: u64::try_from(took.as_millis()).unwrap_or(u64::MAX),
         body: Body::of(&entry.path, body),
      });
   }
}

/// Adds the response headers to request `id`, unless it left the log.
pub fn response_headers(id: u64, received: &[(String, String)]) {
   let mut log = log();
   if let Some(entry) = log.iter_mut().rev().find(|entry| entry.id == id) {
      entry.response_headers = Some(headers(received));
   }
}

pub fn clear() {
   log().clear();
}

/// Every logged request without bodies, newest first.
#[must_use]
pub fn list() -> Reply {
   let log = log();
   remote::ok_json(
      &log
         .iter()
         .rev()
         .map(|entry| {
            Summary {
               id:     entry.id,
               method: &entry.method,
               path:   &entry.path,
               time:   entry.time,
               status: entry.response.as_ref().map(|answer| answer.status),
               ms:     entry.response.as_ref().map(|answer| answer.ms),
               size:   entry.response.as_ref().map(|answer| answer.body.size),
               plugin: entry.plugin,
            }
         })
         .collect::<Vec<_>>(),
   )
}

/// One logged request with its bodies, redacting credentials unless `unredact`.
#[must_use]
pub fn entry(id: &str, unredact: bool) -> Reply {
   let log = log();
   id.parse::<u64>()
      .ok()
      .and_then(|id| log.iter().find(|entry| entry.id == id))
      .map_or_else(
         || remote::err("404 Not Found", "no such request in the log"),
         |entry| remote::ok_json(&entry.view(unredact)),
      )
}

#[cfg(test)]
mod tests {
   use super::*;
   use crate::discord;

   const TOKEN: &str = "mfa.not-a-real-token-but-shaped-like-one";

   fn text(reply: &Reply) -> String {
      String::from_utf8(reply.2.clone()).unwrap()
   }

   #[test]
   fn logs_headers_but_never_credentials() {
      let _shell = remote::testing::hold();
      remote::set_flag(true);
      remote::testing::listen();
      for url in [
         "https://user:pass@example.org/api/v9/test",
         "https://example.org/?next=/api/v9/test",
      ] {
         assert!(start("GET", url, &[], b"").is_none());
      }
      let headers = vec![
         ("Authorization".to_owned(), TOKEN.to_owned()),
         ("X-Super-Properties".to_owned(), "props".to_owned()),
      ];
      let url = "https://discord.com/api/v9/channels/1/messages?limit=50";
      let _ = discord::observe_request("GET", url, &headers, b"");
      let watched = discord::watch_logged("GET", url, &headers, b"{\"q\":1}", None).unwrap();
      discord::log_response_headers(&watched, || {
         vec![
            ("Set-Cookie".to_owned(), TOKEN.to_owned()),
            ("X-RateLimit-Remaining".to_owned(), "4".to_owned()),
         ]
      });
      let (status, _) = discord::run_response_hooks(watched, 200, b"[{\"id\":\"2\"}]".to_vec());
      assert_eq!(status, 200);

      let listed = text(&list());
      assert!(listed.contains("/channels/1/messages?limit=50"), "{listed}");
      let id = serde_json::from_str::<serde_json::Value>(&listed).unwrap()[0]["id"]
         .as_u64()
         .unwrap();
      let detail = text(&entry(&id.to_string(), false));
      let parsed = serde_json::from_str::<serde_json::Value>(&detail).unwrap();
      assert_eq!(parsed["api_base"], "https://discord.com/api/v9");
      assert_eq!(parsed["path"], "/channels/1/messages?limit=50");
      assert_eq!(parsed["request"]["text"], "{\"q\":1}");
      assert_eq!(parsed["response"]["status"], 200);
      assert_eq!(parsed["response"]["body"]["text"], "[{\"id\":\"2\"}]");
      assert_eq!(
         parsed["request_headers"],
         serde_json::json!([["Authorization", MASKED], ["X-Super-Properties", "props"]])
      );
      assert_eq!(
         parsed["response_headers"],
         serde_json::json!([["Set-Cookie", MASKED], ["X-RateLimit-Remaining", "4"]])
      );
      for reply in [listed, detail] {
         assert!(!reply.contains(TOKEN));
      }

      let unredacted = text(&entry(&id.to_string(), true));
      let parsed = serde_json::from_str::<serde_json::Value>(&unredacted).unwrap();
      assert_eq!(
         parsed["request_headers"],
         serde_json::json!([["Authorization", TOKEN], ["X-Super-Properties", "props"]])
      );
      assert_eq!(
         parsed["response_headers"],
         serde_json::json!([["Set-Cookie", TOKEN], ["X-RateLimit-Remaining", "4"]])
      );
   }

   #[test]
   fn withholds_credential_bodies_unless_unredacted() {
      let login = Body::of("/auth/login", b"{\"login\":\"a\"}");
      assert!(login.view(false).text.is_none());
      assert_eq!(login.view(true).text, Some("{\"login\":\"a\"}"));
      assert!(Body::of("/users/@me", b"{\"token\":\"x\"}").view(false).text.is_none());
      assert_eq!(
         Body::of("/users/@me", b"{\"token\":\"x\"}").view(true).text,
         Some("{\"token\":\"x\"}")
      );
      assert!(
         Body::of("/users/@me", b"{\"password\":\"x\"}")
            .view(false)
            .text
            .is_none()
      );
      assert!(
         Body::of("/users/@me/connections", b"[{\"access_token\":\"x\"}]")
            .view(false)
            .text
            .is_none()
      );
      assert_eq!(
         Body::of("/users/@me", b"{\"id\":\"1\"}").view(false).text,
         Some("{\"id\":\"1\"}")
      );
      let big = Body::of("/x", &vec![b'a'; MAX_BODY + 1]);
      assert!(big.truncated);
      assert_eq!(big.size, MAX_BODY + 1);
   }
}
