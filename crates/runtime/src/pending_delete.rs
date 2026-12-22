//! Keeps your own deleted message on screen when a plugin's `MESSAGE_DELETE`
//! hook drops its delete, as `message-logger` does.
//!
//! Desktop hides the row when recording a pending delete. Android keeps it
//! until confirmation, so leave its record intact for replay after a restart.
//! Both clients bypass the gateway when removing the confirmed message.

use std::{
   ffi::c_void,
   sync::OnceLock,
};

use phoenix_sigs::locate::pending::{
   PendingDelete,
   Replay,
};

/// `(store, channel, message, action) -> (tag, id)`. Rust returns the pair in
/// the first two return registers on every 64-bit platform, which a C return
/// of a 16-byte struct does not on Windows.
type RecordFn = unsafe extern "Rust" fn(*mut c_void, u64, u64, *mut u64) -> (u64, u64);
type RemoveFn = unsafe extern "C" fn(*mut c_void, u64, u64);

static RECORD: OnceLock<RecordFn> = OnceLock::new();
static REMOVE: OnceLock<RemoveFn> = OnceLock::new();
static REPLAY_REMOVE: OnceLock<RemoveFn> = OnceLock::new();

/// The first word of a delete's action, which an edit fills with its text.
const DELETE: u64 = u64::MAX;

/// Hooks what `found` holds through `attach`, which points a function at a
/// detour and returns its trampoline, or logs why it could not.
///
/// # Safety
///
/// `found` is of the running 64-bit client, and `attach` returns code that
/// runs its target's original body.
pub unsafe fn install(found: &PendingDelete, attach: impl Fn(usize, usize) -> Option<usize>) {
   if !cfg!(target_os = "android")
      && let Some(record) = attach(found.record, record_detour as *const () as usize)
   {
      // SAFETY: the trampoline runs the record, which has this ABI.
      let _ = RECORD.set(unsafe { std::mem::transmute::<usize, RecordFn>(record) });
   }
   let removals = [
      (Some(found.remove), remove_detour as *const (), &REMOVE),
      (
         match found.replay {
            Replay::Copy(at) => Some(at),
            Replay::Shared | Replay::Inline(_) => None,
         },
         replay_remove_detour as *const (),
         &REPLAY_REMOVE,
      ),
   ];
   for (target, detour, original) in removals {
      if let Some(remove) = target.and_then(|target| attach(target, detour as usize)) {
         // SAFETY: as above, for the removal or its copy.
         let _ = original.set(unsafe { std::mem::transmute::<usize, RemoveFn>(remove) });
      }
   }
   log::info!(
      "pending delete: hooked record @ {:#x} ({}) and removal @ {:#x} ({})",
      found.record,
      RECORD.get().is_some(),
      found.remove,
      REMOVE.get().is_some()
   );
}

/// Whether a plugin keeps the message, so the client must not take it off.
fn kept(channel: u64, message: u64) -> bool {
   channel != 0
      && message != 0
      && std::panic::catch_unwind(|| crate::gateway::check_optimistic_delete(channel, message))
         .unwrap_or(false)
}

unsafe extern "Rust" fn record_detour(
   store: *mut c_void,
   channel: u64,
   message: u64,
   action: *mut u64,
) -> (u64, u64) {
   // SAFETY: `action` is the caller's live action, whose first word tells a
   // delete apart.
   let delete = !action.is_null() && unsafe { action.read_unaligned() } == DELETE;
   if delete && kept(channel, message) {
      // Tag 0 is what the record returns when its feature is off, after
      // dropping the action, and a delete's action holds nothing to drop.
      return (0, 0);
   }
   // SAFETY: forwards the record's own arguments.
   unsafe { RECORD.wait()(store, channel, message, action) }
}

unsafe extern "C" fn remove_detour(store: *mut c_void, channel: u64, message: u64) {
   if !kept(channel, message) {
      // SAFETY: forwards the removal's own arguments.
      unsafe { REMOVE.wait()(store, channel, message) }
   }
}

unsafe extern "C" fn replay_remove_detour(store: *mut c_void, channel: u64, message: u64) {
   if !kept(channel, message) {
      // SAFETY: forwards the removal's own arguments.
      unsafe { REPLAY_REMOVE.wait()(store, channel, message) }
   }
}

#[cfg(all(windows, target_arch = "x86_64"))]
pub use inline::install_replay;

#[cfg(all(windows, target_arch = "x86_64"))]
mod inline {
   use std::{
      cell::Cell,
      ffi::c_void,
      sync::{
         OnceLock,
         atomic::{
            AtomicBool,
            Ordering,
         },
      },
   };

   use phoenix_sigs::locate::pending::ReplaySite;

   use super::{
      RECORD,
      REMOVE,
      RemoveFn,
      kept,
   };

   type StoredFn = unsafe extern "C" fn(
      *mut c_void,
      *const c_void,
      usize,
      *const u64,
      *const u64,
      *const c_void,
   );
   static STORED: OnceLock<StoredFn> = OnceLock::new();
   static CACHED: OnceLock<RemoveFn> = OnceLock::new();
   static ACTIVE: AtomicBool = AtomicBool::new(false);

   // A replay arm calls the two helpers consecutively. Ask the plugin once
   // and carry a keep decision only to the matching second call on this thread.
   #[derive(Clone, Copy, PartialEq, Eq)]
   struct Row(*mut c_void, u64, u64);

   thread_local! {
      static KEPT: Cell<Option<Row>> = const { Cell::new(None) };
   }

   /// Installs only the calls the replay owns. On a partial install, every
   /// installed callback still forwards its original arguments unconditionally.
   ///
   /// # Safety
   ///
   /// The sites have been verified for the running Win64 image. Each pair
   /// calls the same two functions. `attach` returns the original target of
   /// a replaced call and runs before the client starts any threads.
   pub unsafe fn install_replay(
      sites: &[ReplaySite],
      attach: impl Fn(usize, usize) -> Option<usize>,
   ) {
      let complete = RECORD.get().is_some()
         && REMOVE.get().is_some()
         && attach_pairs(sites, |site| {
            let Some(first) = attach(site.stored, stored as *const () as usize) else {
               return false;
            };
            // SAFETY: the locator checked both the borrowed IDs and the two
            // stack arguments for every occurrence of the same target.
            STORED.get_or_init(|| unsafe { std::mem::transmute::<usize, StoredFn>(first) });
            let Some(second) = attach(site.cached, cached as *const () as usize) else {
               return false;
            };
            // SAFETY: the second call takes the same IDs by value.
            CACHED.get_or_init(|| unsafe { std::mem::transmute::<usize, RemoveFn>(second) });
            true
         });
      ACTIVE.store(complete, Ordering::Release);
      if complete {
         log::info!("pending delete: installed {} replay pairs", sites.len());
      } else {
         log::warn!("pending delete: could not install all startup replay callbacks");
      }
   }

   fn attach_pairs(sites: &[ReplaySite], attach: impl FnMut(&ReplaySite) -> bool) -> bool {
      !sites.is_empty() && sites.iter().all(attach)
   }

   fn keep_pair(row: Option<Row>, check: impl FnOnce(u64, u64) -> bool) -> bool {
      let keep = row.filter(|row| check(row.1, row.2));
      KEPT.set(keep);
      keep.is_some()
   }

   fn keep_cached(row: Row) -> bool {
      KEPT.take() == Some(row)
   }

   unsafe extern "C" fn stored(
      store: *mut c_void,
      keys: *const c_void,
      count: usize,
      channel: *const u64,
      message: *const u64,
      location: *const c_void,
   ) {
      let row =
         (ACTIVE.load(Ordering::Acquire) && count == 1 && !channel.is_null() && !message.is_null())
            .then(|| {
               // SAFETY: both pointers reference initialized stack slots in the
               // caller, checked against the values forwarded to the next call.
               unsafe { Row(store, channel.read_unaligned(), message.read_unaligned()) }
            });
      if keep_pair(row, kept) {
         return;
      }
      // SAFETY: forwards the first helper's arguments intact.
      unsafe { STORED.wait()(store, keys, count, channel, message, location) }
   }

   unsafe extern "C" fn cached(store: *mut c_void, channel: u64, message: u64) {
      if !keep_cached(Row(store, channel, message)) {
         // SAFETY: forwards the second helper's arguments intact.
         unsafe { CACHED.wait()(store, channel, message) }
      }
   }

   #[cfg(test)]
   mod tests {
      use super::{
         ReplaySite,
         Row,
         attach_pairs,
         keep_cached,
         keep_pair,
      };

      #[test]
      fn one_decision_per_matching_replay_pair() {
         let row = Row(std::ptr::dangling_mut(), 7, 9);
         let drop_delete = |channel, message| (channel, message) == (7, 9);
         assert!(keep_pair(Some(row), drop_delete));
         assert!(keep_cached(row));
         assert!(!keep_cached(row));
         for other in [
            Row(row.0, 8, 9),
            Row(row.0, 7, 10),
            Row(std::ptr::null_mut(), 7, 9),
         ] {
            assert!(keep_pair(Some(row), drop_delete));
            assert!(!keep_cached(other));
            assert!(!keep_cached(row));
         }
         assert!(!keep_pair(Some(row), |_, _| false));
         assert!(!keep_cached(row));
         assert!(!keep_pair(None, drop_delete));
         assert!(!keep_cached(row));
      }

      #[test]
      fn replay_requires_every_pair() {
         let sites = [
            ReplaySite {
               stored: 1,
               cached: 2,
            },
            ReplaySite {
               stored: 3,
               cached: 4,
            },
         ];
         assert!(!attach_pairs(&[], |_| true));
         assert!(!attach_pairs(&sites, |site| site.cached != 4));
         assert!(attach_pairs(&sites, |_| true));
      }
   }
}
