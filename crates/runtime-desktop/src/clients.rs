//! Each libdiscord client `Client::new` builds, one per signed-in account,
//! kept so a plugin's request goes out with the session of the account in
//! front and never another's.

use std::{
   ffi::c_void,
   ops::RangeInclusive,
   sync::{
      Mutex,
      OnceLock,
      PoisonError,
      atomic::{
         AtomicUsize,
         Ordering,
      },
   },
};

use phoenix_hook::image::Image;
use phoenix_sigs::locate::http;

/// `Client::new`'s future poll, Rust ABI.
type ClientPollFn = unsafe fn(*mut u8, *mut c_void) -> ClientPoll;

/// `Poll<Result<Client, E>>` in two registers: the variant, then the
/// client's `Arc` or the error.
#[repr(C)]
#[derive(Clone, Copy)]
struct ClientPoll {
   variant: usize,
   value:   usize,
}

const CLIENT_OK: usize = 0;

static ORIG_CLIENT_POLL: OnceLock<ClientPollFn> = OnceLock::new();
/// Every client seen, each holding one strong count.
static KEPT: Mutex<Vec<usize>> = Mutex::new(Vec::new());
/// Every store a gateway handler got, by address.
static STORES: Mutex<Vec<usize>> = Mutex::new(Vec::new());

pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   match crate::located::get("http::client_new", || http::client_new(ix)) {
      // SAFETY: runs from `prepare` before Discord builds a client, and
      // `client_poll_detour` has the poll's Rust-ABI signature.
      Ok(poll) => {
         if let Some(orig) = unsafe {
            crate::hook::<ClientPollFn>(
               image,
               poll,
               client_poll_detour as *const () as usize,
               "clients: Client::new hook failed",
            )
         } {
            let _ = ORIG_CLIENT_POLL.set(orig);
         }
      },
      Err(err) => log::warn!("clients: {err}"),
   }
}

unsafe fn client_poll_detour(future: *mut u8, cx: *mut c_void) -> ClientPoll {
   let orig = *ORIG_CLIENT_POLL
      .get()
      .expect("the detour only runs once ORIG_CLIENT_POLL is set");
   // SAFETY: forwards the poll's arguments.
   let polled = unsafe { orig(future, cx) };
   if polled.variant == CLIENT_OK && polled.value != 0 {
      keep(polled.value);
      log::info!("clients: a client is ready");
   }
   polled
}

/// Keeps `arc` alive with one strong count, the first time it is seen.
fn keep(arc: usize) {
   let mut kept = KEPT.lock().unwrap_or_else(PoisonError::into_inner);
   if !kept.contains(&arc) {
      // ponytail: each client keeps one strong count for the app's life, one
      // per account login, so it never adds up.
      // SAFETY: `arc` is a live client `Arc`, whose strong count is its first
      // word.
      unsafe { (*(arc as *const AtomicUsize)).fetch_add(1, Ordering::Relaxed) };
      kept.push(arc);
   }
}

/// Notes the store a gateway handler got, for [`store_of`].
pub fn note_store(store: usize) {
   let mut stores = STORES.lock().unwrap_or_else(PoisonError::into_inner);
   if !stores.contains(&store) {
      stores.push(store);
   }
}

/// Whether Discord's clients are kept as they come up, so their own memory
/// can say which credential each account signs in with.
pub fn kept() -> bool {
   ORIG_CLIENT_POLL.get().is_some()
}

/// The client of the account in front, which a local write such as a setting
/// change applies to, or the only client kept when Discord has not named one.
///
/// Multiple accounts without a matching client return none rather than risk
/// changing another account's settings.
pub fn for_front() -> Option<usize> {
   let kept = KEPT.lock().unwrap_or_else(PoisonError::into_inner).clone();
   let front = phoenix_runtime::state()
      .and_then(|state| phoenix_runtime::store::front_account(&state.files_dir()))
      .and_then(|id| id.parse::<u64>().ok());
   if let Some(user) = front
      && let Some(arc) = kept
         .iter()
         .copied()
         .find(|&arc| !credentials_in(arc, user).is_empty())
   {
      return Some(arc);
   }
   (kept.len() == 1).then(|| kept[0])
}

/// How far into a client's `ArcInner` its session is looked for. 2.0.100825
/// keeps it at 0x338 on Linux.
const SESSION_SPAN: usize = 0x800;
/// A longer string is no credential, which keeps a stray match from reading
/// far.
const MAX_CREDENTIAL: usize = 0x400;
/// How far into a client's `ArcInner` its store's `Arc` is looked for. The
/// build of 2026-12-09 keeps it at 0x7a0 on Linux.
const STORE_SPAN: usize = 0x1000;
/// How far into a store's `ArcInner` the state handlers get can sit: past the
/// two counts and a lock of up to three words. It is 0x20 in that build.
const STATE: RangeInclusive<u64> = 0x10..=0x28;
/// How far into a message box's pane its client's `Arc` is looked for. That
/// build keeps it at 0x90.
const PANE_SPAN: usize = 0x1000;

fn kept_clients() -> Vec<usize> {
   KEPT.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

/// [`keep`] took one count, so a client Discord dropped has only that one left.
fn live(arc: usize) -> bool {
   words(arc, 8).first().is_none_or(|&strong| strong > 1)
}

/// The credentials Discord's clients signed in as `user` hold right now, read
/// from each client's own memory to be compared and dropped, never logged or
/// kept.
///
/// A client keeps its credential as an `Arc<String>` directly followed by the
/// user id it signs in as, so a slot counts only when that user id sits right
/// after it. Nothing assumes where the pair sits, and a build that splits it
/// pairs no credential, so plugin requests get no session rather than another
/// account's.
pub fn credentials_of(user: &str) -> Vec<Vec<u8>> {
   let Ok(user) = user.parse::<u64>() else {
      return Vec::new();
   };
   kept_clients()
      .into_iter()
      .filter(|&arc| live(arc))
      .flat_map(|arc| credentials_in(arc, user))
      .collect()
}

/// Only a single verified client lets an HTTP response name a gateway store.
pub fn only(user: u64) -> bool {
   let kept = KEPT.lock().unwrap_or_else(PoisonError::into_inner);
   matches!(kept.as_slice(), [arc] if !credentials_in(*arc, user).is_empty())
}

/// Whether a live kept client is signed in as `user`.
pub fn runs(user: u64) -> bool {
   kept_clients()
      .into_iter()
      .filter(|&arc| live(arc))
      .any(|arc| !credentials_in(arc, user).is_empty())
}

/// The store gateway handlers get for the client signed in as `user`.
pub fn store_of(user: u64) -> Option<usize> {
   let stores = STORES
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .clone();
   store_among(&kept_clients(), &stores, user)
}

fn store_among(kept: &[usize], stores: &[usize], user: u64) -> Option<usize> {
   let client = signed_in(kept, user)?;
   let [store] = stores_in(client, stores)?[..] else {
      return None;
   };
   kept
      .iter()
      .filter(|&&arc| arc != client && live(arc))
      .all(|&arc| stores_in(arc, stores).is_some_and(|held| !held.contains(&store)))
      .then_some(store)
}

/// Whether the message box pane at `pane` belongs to the client signed in as `user`.
pub fn draws(pane: usize, user: u64) -> bool {
   drawn_by(&kept_clients(), pane, user)
}

fn drawn_by(kept: &[usize], pane: usize, user: u64) -> bool {
   let Some(words) = all_words(pane, PANE_SPAN) else {
      return false;
   };
   let held = kept
      .iter()
      .copied()
      .filter(|&arc| live(arc) && words.contains(&(arc as u64)))
      .collect::<Vec<_>>();
   matches!(held[..], [client] if signed_in(kept, user) == Some(client))
}

/// Whether the text in `pane` may be taken for `user`, the account in front.
pub fn reads_as(pane: usize, user: Option<u64>) -> bool {
   let stores = STORES.lock().unwrap_or_else(PoisonError::into_inner).len();
   read_by(&kept_clients(), stores, pane, user)
}

fn read_by(kept: &[usize], stores: usize, pane: usize, user: Option<u64>) -> bool {
   let running = if kept.is_empty() {
      stores
   } else {
      kept.iter().filter(|&&arc| live(arc)).count()
   };
   running < 2 || user.is_some_and(|user| drawn_by(kept, pane, user))
}

/// The live client signed in as `user`, None when that isn't exactly one.
fn signed_in(kept: &[usize], user: u64) -> Option<usize> {
   let mut clients = kept
      .iter()
      .copied()
      .filter(|&arc| live(arc) && !credentials_in(arc, user).is_empty());
   let client = clients.next()?;
   clients.next().is_none().then_some(client)
}

/// The ones of `stores` the client `arc` holds an `Arc` of, None when it
/// can't be read.
fn stores_in(arc: usize, stores: &[usize]) -> Option<Vec<usize>> {
   let words = all_words(arc, STORE_SPAN)?;
   let held = stores
      .iter()
      .copied()
      .filter(|&store| {
         words
            .iter()
            .any(|&word| STATE.contains(&(store as u64).wrapping_sub(word)))
      })
      .collect();
   Some(held)
}

/// [`words`], None when some can't be read: what they hold is unknown, not
/// absent.
fn all_words(at: usize, span: usize) -> Option<Vec<u64>> {
   Some(words(at, span)).filter(|words| words.len() == span / 8)
}

/// The words in the `span` bytes at `at`, as far as they can be read. Reads go
/// through `read_memory`, so a field Discord swaps or frees meanwhile fails the
/// comparison instead of faulting.
fn words(at: usize, span: usize) -> Vec<u64> {
   phoenix_hook::x86::read_memory(at, span)
      .unwrap_or_default()
      .as_chunks::<8>()
      .0
      .iter()
      .map(|word| u64::from_le_bytes(*word))
      .collect()
}

/// The `Arc<String>` beside `user` in the client `arc`.
fn credentials_in(arc: usize, user: u64) -> Vec<Vec<u8>> {
   words(arc, SESSION_SPAN)
      .windows(2)
      .filter(|pair| pair[1] == user)
      .filter_map(|pair| usize::try_from(pair[0]).ok())
      .filter_map(shared_string)
      .collect()
}

/// The bytes of the `String` in the `ArcInner` at `inner`: the strong and
/// weak counts, then `cap`, `ptr` and `len`.
fn shared_string(inner: usize) -> Option<Vec<u8>> {
   if inner == 0 || !inner.is_multiple_of(8) {
      return None;
   }
   let header = phoenix_hook::x86::read_memory(inner, 0x28).filter(|bytes| bytes.len() == 0x28)?;
   let word = |at: usize| {
      header[at..at + 8]
         .try_into()
         .map_or(0, usize::from_le_bytes)
   };
   let (strong, weak, cap, ptr, len) = (word(0), word(8), word(0x10), word(0x18), word(0x20));
   let shaped = (1..=u32::MAX as usize).contains(&strong)
      && (1..=u32::MAX as usize).contains(&weak)
      && ptr != 0
      && (1..=MAX_CREDENTIAL).contains(&len)
      && len <= cap;
   if !shaped {
      return None;
   }
   phoenix_hook::x86::read_memory(ptr, len).filter(|bytes| bytes.len() == len)
}

#[cfg(test)]
mod tests {
   use super::*;

   #[test]
   fn a_credential_counts_only_beside_its_user_id() {
      let credential = std::sync::Arc::new("a-1".to_owned());
      let inner = std::sync::Arc::as_ptr(&credential) as usize - 0x10;
      // A client's words: something else, the credential, then its user id.
      let mut client = vec![0; SESSION_SPAN / 8];
      client[..5].copy_from_slice(&[7, inner, 42, inner, 43]);
      let arc = client.as_ptr() as usize;
      assert_eq!(credentials_in(arc, 42), vec![b"a-1".to_vec()]);
      assert_eq!(credentials_in(arc, 43), vec![b"a-1".to_vec()]);
      assert_eq!(credentials_in(arc, 7), Vec::<Vec<u8>>::new());
      assert_eq!(credentials_in(arc, 1), Vec::<Vec<u8>>::new());
   }

   /// A client's words, signed in as `user` and holding the store whose state
   /// sits at `state`.
   fn client(credential: &std::sync::Arc<String>, user: usize, state: usize) -> Vec<usize> {
      let mut words = vec![0; STORE_SPAN / 8];
      // Discord's count and the one `keep` took.
      words[0] = 2;
      words[0x338 / 8] = std::sync::Arc::as_ptr(credential) as usize - 0x10;
      words[0x340 / 8] = user;
      words[0x7A0 / 8] = state - 0x20;
      words
   }

   #[test]
   fn an_account_runs_on_the_store_its_own_client_holds() {
      let credential = std::sync::Arc::new("a-1".to_owned());
      let (first, second) = (
         client(&credential, 42, 0x5000),
         client(&credential, 43, 0x9000),
      );
      let kept = [first.as_ptr() as usize, second.as_ptr() as usize];
      let seen = [0x5000, 0x9000];
      assert_eq!(store_among(&kept, &seen, 42), Some(0x5000));
      assert_eq!(store_among(&kept, &seen, 43), Some(0x9000));
      assert_eq!(store_among(&kept, &seen, 44), None);
      // The account's own store has had no event yet, and the other's has.
      assert_eq!(store_among(&kept, &[0x9000], 42), None);
   }

   #[test]
   fn an_unclear_store_is_no_accounts() {
      let credential = std::sync::Arc::new("a-1".to_owned());
      let seen = [0x5000, 0x9000];
      let mut both = client(&credential, 42, 0x5000);
      both[0x7B0 / 8] = 0x9000 - 0x20;
      assert_eq!(store_among(&[both.as_ptr() as usize], &seen, 42), None);
      let (first, shared) = (
         client(&credential, 42, 0x5000),
         client(&credential, 43, 0x5000),
      );
      let kept = [first.as_ptr() as usize, shared.as_ptr() as usize];
      assert_eq!(store_among(&kept, &seen, 42), None);
      let twice = client(&credential, 42, 0x9000);
      let kept = [first.as_ptr() as usize, twice.as_ptr() as usize];
      assert_eq!(store_among(&kept, &seen, 42), None);
      // Nothing is mapped this low, so the other client could hold the store.
      let kept = [first.as_ptr() as usize, 8];
      assert_eq!(store_among(&kept, &seen, 42), None);
   }

   #[test]
   fn a_message_box_belongs_to_the_client_its_pane_holds() {
      let credential = std::sync::Arc::new("a-1".to_owned());
      let (first, second) = (
         client(&credential, 42, 0x5000),
         client(&credential, 43, 0x9000),
      );
      let kept = [first.as_ptr() as usize, second.as_ptr() as usize];
      let mut pane = vec![0; PANE_SPAN / 8];
      assert!(!drawn_by(&kept, pane.as_ptr() as usize, 42));
      // Another account's own window, while 42 stays in front.
      pane[0x90 / 8] = kept[1];
      assert!(!drawn_by(&kept, pane.as_ptr() as usize, 42));
      assert!(drawn_by(&kept, pane.as_ptr() as usize, 43));
      pane[0x98 / 8] = kept[0];
      assert!(!drawn_by(&kept, pane.as_ptr() as usize, 43));
      assert!(!drawn_by(&kept, 0, 42));
   }

   #[test]
   fn a_box_is_read_unless_another_running_client_may_own_it() {
      let credential = std::sync::Arc::new("a-1".to_owned());
      let (first, mut second) = (
         client(&credential, 42, 0x5000),
         client(&credential, 43, 0x9000),
      );
      let kept = [first.as_ptr() as usize, second.as_ptr() as usize];
      let mut pane = vec![0; PANE_SPAN / 8];
      let at = pane.as_ptr() as usize;
      // A pane no client can be matched to.
      assert!(read_by(&kept[..1], 1, at, Some(42)));
      assert!(!read_by(&kept, 2, at, Some(42)));

      pane[0x90 / 8] = kept[0];
      assert!(read_by(&kept, 2, at, Some(42)));
      assert!(!read_by(&kept, 2, at, None));
      // 43's own window, while 42 stays in front.
      pane[0x90 / 8] = kept[1];
      assert!(!read_by(&kept, 2, at, Some(42)));

      // 43 signed out, so 42's is the only client running.
      second[0] = 1;
      pane[0x90 / 8] = 0;
      assert!(read_by(&kept, 2, at, Some(42)));
   }

   #[test]
   fn without_the_client_hook_a_box_is_read_for_a_lone_account_only() {
      let pane = vec![0_usize; PANE_SPAN / 8];
      let at = pane.as_ptr() as usize;
      // No event has come yet, then one account's.
      assert!(read_by(&[], 0, at, Some(42)));
      assert!(read_by(&[], 1, at, None));
      assert!(!read_by(&[], 2, at, Some(42)));
      assert!(!read_by(&[], 2, at, None));
   }

   #[test]
   fn signing_out_and_in_again_matches_the_store_anew() {
      let credential = std::sync::Arc::new("a-1".to_owned());
      let mut old = client(&credential, 42, 0x5000);
      let arc = old.as_ptr() as usize;
      assert_eq!(store_among(&[arc], &[0x5000], 42), Some(0x5000));

      // Signed out, the client drops its credential and is still kept.
      old[0x338 / 8] = 0;
      assert_eq!(store_among(&[arc], &[0x5000], 42), None);

      // Added again, the account gets a new client, then its store's first
      // event.
      let new = client(&credential, 42, 0x9000);
      let kept = [arc, new.as_ptr() as usize];
      assert_eq!(store_among(&kept, &[0x5000], 42), None);
      assert_eq!(store_among(&kept, &[0x5000, 0x9000], 42), Some(0x9000));

      // Dropped client (strong == 1) with stale credential does not shadow a new sign-in.
      let mut dropped = client(&credential, 42, 0x5000);
      dropped[0] = 1;
      let kept = [dropped.as_ptr() as usize, new.as_ptr() as usize];
      assert_eq!(store_among(&kept, &[0x5000, 0x9000], 42), Some(0x9000));
   }
}
