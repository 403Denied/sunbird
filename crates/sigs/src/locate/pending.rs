//! Phoenix's pending message actions, which delete your own message on desktop
//! since 2498 and on Android.
//!
//! Desktop hides the row when recording the pending delete. Android keeps it
//! until the server confirms the delete. Both remove it outside the gateway,
//! including when replaying pending actions at startup.

use std::fmt;

use super::Family;
use crate::{
   Found,
   index::{
      Func,
      Index,
   },
};

const KEY: &[u8] = b"libdiscord.pending_message_actions";
/// What the save logs. Its load logs nothing of the kind.
const SAVE: &[u8] = b"pending message actions";
/// The routes every call to [`PendingDelete::record`] builds its request from.
const ENDPOINTS: &str = "http/src/endpoints.rs";
/// The client's message operations, which remove a deleted message.
const MESSAGES: &str = "client/src/ops/messages.rs";
/// The startup replay of actions a previous run left pending.
const REFUSED: &[u8] = b"a pending message edit or delete was refused";

/// The functions a delete of your own message runs.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PendingDelete {
   /// `fn(store, channel: u64, message: u64, action: *mut Action) -> (tag,
   /// id)`, Rust's pair return in the first two return registers. It owns
   /// `*action`, whose first word is `-1` for a delete, and returns tag `0`
   /// when it recorded nothing, which every caller handles.
   pub record: usize,
   /// `fn(store, channel: u64, message: u64)`, which takes a confirmed
   /// delete's message out of the store. Startup may inline it.
   pub remove: usize,
   pub replay: Replay,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Replay {
   /// Startup calls the normal removal.
   Shared,
   /// A copy with the same signature, called only at startup.
   Copy(usize),
   /// Win64 inlines the removal in the replay.
   Inline(Vec<ReplaySite>),
}

/// Two calls in one replay arm. The helpers themselves have other callers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ReplaySite {
   pub stored: usize,
   pub cached: usize,
}

impl fmt::Display for PendingDelete {
   fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
      write!(f, "record {:#x}, remove {:#x}", self.record, self.remove)?;
      match &self.replay {
         Replay::Shared => Ok(()),
         Replay::Copy(copy) => write!(f, " (replay copy {copy:#x})"),
         Replay::Inline(sites) => write!(f, " ({} inline replay pairs)", sites.len()),
      }
   }
}

/// Locates [`PendingDelete`].
///
/// The action list's load and save are the two functions that name its
/// storage key, directly or through a stored `&str` (Windows), the save also
/// naming the list in its log. `record` is the one function calling both that
/// calls no other such function (the others resolve actions by id through a
/// shared helper), whose callers build a request from `http/src/endpoints.rs`
/// (all but one async body on macOS from 2.0.101056) and none of which is
/// such a function. The removal is shared by startup replay and the normal
/// confirm path, sometimes wrapped or inlined.
pub fn pending_delete(ix: &Index<'_>, family: Family) -> Found<PendingDelete> {
   let record = record_action(ix)?;
   let replay = ix.literal(REFUSED).one("pending action replay")?;
   let replayed = replay.calls();
   let mut steps = record
      .flat_callers()
      .iter()
      .flat_map(Func::calls)
      .collect::<Vec<_>>();
   steps.sort_unstable();
   steps.dedup();
   let messages = ix
      .source(MESSAGES)
      .iter()
      .map(|func| func.start)
      .collect::<Vec<_>>();
   // Every candidate is a message operation called by the startup replay.
   // Prefer the ordinary two-caller shape over the platform-specific forms.
   let mut direct = Vec::new();
   let mut alternate = Vec::new();
   for &callee in &replayed {
      if !messages.contains(&callee) {
         continue;
      }
      let Ok(func) = ix.func(callee) else { continue };
      let callers = func.callers();
      if !callers.iter().any(|caller| caller.start == replay.start) {
         continue;
      }
      let others = || callers.iter().filter(|caller| caller.start != replay.start);
      if !others().any(|caller| steps.contains(&caller.start)) {
         continue;
      }
      let outside = others().any(|caller| !steps.contains(&caller.start));
      if callers.len() == 2 && !outside {
         direct.push(callee);
      } else if family == Family::Desktop && outside {
         // macOS x86-64 inlines the wrapper into other confirm paths.
         alternate.push(callee);
      } else if family == Family::Mobile && !outside {
         // Android has one wrapper outside messages.rs, in the record flow.
         let mut wrappers = callers
            .iter()
            .filter(|caller| !messages.contains(&caller.start));
         if wrappers
            .next()
            .is_some_and(|wrapper| steps.contains(&wrapper.start))
            && wrappers.next().is_none()
         {
            alternate.push(callee);
         }
      }
   }
   let mut removes = if direct.is_empty() { alternate } else { direct };
   removes.sort_unstable();
   removes.dedup();
   #[cfg(desktop_locators)]
   if removes.is_empty()
      && family == Family::Desktop
      && ix.isa == (crate::index::Isa::X86_64 { win64: true })
   {
      let remove = inlined_replay(ix, &record, &replayed, &messages, &steps)?;
      let sites = replay_sites(ix, &replay, &ix.func(remove)?.calls())
         .ok_or("unrecognized pending delete replay calls")?;
      return Ok(PendingDelete {
         record: record.start,
         remove,
         replay: Replay::Inline(sites),
      });
   }
   let [remove] = removes[..] else {
      return Err(format!(
         "pending delete removal matched {} times",
         removes.len()
      ));
   };
   let replay_remove = replay_copy(ix, &replay, &replayed, &messages, remove)?;
   Ok(PendingDelete {
      record: record.start,
      remove,
      replay: replay_remove.map_or(Replay::Shared, Replay::Copy),
   })
}

fn record_action<'ix>(ix: &'ix Index<'ix>) -> Found<Func<'ix>> {
   let keyed = key_users(ix);
   let save = keyed
      .iter()
      .filter(|func| names(ix, func, SAVE))
      .copied()
      .collect::<Vec<_>>();
   let [save] = save[..] else {
      return Err(format!("pending actions save matched {} times", save.len()));
   };
   let load = keyed
      .iter()
      .filter(|func| func.start != save.start)
      .copied()
      .collect::<Vec<_>>();
   let [load] = load[..] else {
      return Err(format!("pending actions load matched {} times", load.len()));
   };
   // Linux arm64 calls through outlined stubs.
   let both = load.flat_callers().and(&save.flat_callers());
   let starts = both.iter().map(|func| func.start).collect::<Vec<_>>();
   let routed = ix
      .source(ENDPOINTS)
      .iter()
      .map(|func| func.start)
      .collect::<Vec<_>>();
   both
      .filter(|func| {
         let callers = func.flat_callers();
         !func.calls().iter().any(|callee| starts.contains(callee))
            && callers.iter().any(|caller| routed.contains(&caller.start))
            && !callers.iter().any(|caller| starts.contains(&caller.start))
      })
      .one("pending action record")
}

/// Windows 2.0.101989 inlines the removal in startup replay. The normal
/// confirmation still calls the messages operation taking store and two IDs.
/// It starts with the same three calls as the replay's delete arm. The edit
/// arm takes a fourth argument and must not be mistaken for the removal.
#[cfg(desktop_locators)]
fn inlined_replay(
   ix: &Index<'_>,
   record: &Func<'_>,
   replayed: &[usize],
   messages: &[usize],
   steps: &[usize],
) -> Found<usize> {
   use crate::locate::{
      abi::{
         Abi,
         Arg::{
            Ptr,
            Scalar,
         },
      },
      stack_arity,
   };

   if stack_arity(ix, record).is_some() {
      return Err("unrecognized pending action layout".to_owned());
   }
   Abi::plain(&[Ptr, Scalar, Scalar, Ptr]).check(ix, "pending record", record.start)?;
   let candidates = steps
      .iter()
      .copied()
      .filter(|at| *at != record.start && messages.contains(at) && !replayed.contains(at))
      .filter_map(|at| ix.func(at).ok())
      .filter(|func| {
         let calls = func.calls();
         if !same_removal(&calls, replayed) || stack_arity(ix, func).is_some() {
            return false;
         }
         let callers = func.callers();
         let direct = record.flat_callers();
         let wrappers = callers
            .iter()
            .filter(|f| steps.contains(&f.start) && messages.contains(&f.start))
            .count();
         wrappers == 2
            && callers.iter().all(|f| {
               messages.contains(&f.start)
                  && (steps.contains(&f.start) || direct.iter().any(|p| p.start == f.start))
            })
            && callers
               .iter()
               .filter(|f| direct.iter().any(|p| p.start == f.start))
               .count()
               >= 2
            && delete_ids(ix, func, calls[1])
      })
      .map(|f| f.start)
      .collect::<Vec<_>>();
   let [remove] = candidates[..] else {
      return Err(format!(
         "inlined pending removal matched {} times",
         candidates.len()
      ));
   };
   Abi::plain(&[Ptr, Scalar, Scalar]).check(ix, "pending removal", remove)?;
   Ok(remove)
}

#[cfg(desktop_locators)]
fn same_removal(calls: &[usize], replayed: &[usize]) -> bool {
   let [first, remove, notify, finish] = calls else {
      return false;
   };
   // A replay can confirm several actions. All its occurrences of the
   // first helper must lead to the same removal and notification, and at
   // least one whole sequence must include the final update as well.
   let distinct = first != remove
      && first != notify
      && first != finish
      && remove != notify
      && remove != finish
      && notify != finish;
   distinct
      && replayed.windows(4).any(|seq| seq == calls)
      && replayed
         .iter()
         .enumerate()
         .filter(|(_, call)| *call == first)
         .all(|(at, _)| replayed[at..].starts_with(&calls[..3]))
}

/// Only patch complete pairs in the replay itself. A single unfamiliar arm
/// rejects the entire match.
#[cfg(desktop_locators)]
fn replay_sites(ix: &Index<'_>, replay: &Func<'_>, calls: &[usize]) -> Option<Vec<ReplaySite>> {
   use crate::index::Op;

   let &[stored, cached, _, _] = calls else {
      return None;
   };
   if super::stack_arity(ix, &ix.func(stored).ok()?) != Some(6)
      || super::stack_arity(ix, &ix.func(cached).ok()?).is_some()
   {
      return None;
   }
   let steps = replay.steps();
   let mut sites = Vec::new();
   for (i, first) in steps.iter().enumerate() {
      if replay.callee(first) != Some(stored) {
         continue;
      }
      let tail = steps.get(i + 1..)?;
      let next = tail.iter().position(|s| s.op == Op::Call(cached))?;
      let second = &tail[next];
      if first.op != Op::Call(stored)
         || ![first, second]
            .iter()
            .all(|s| s.len == 5 && ix.image.read(s.at, 1) == Some(&[0xE8][..]))
         || !(4..=5).contains(&next)
         || ix.image.read(tail[0].at, 1)? != [0x90]
         || !replay_ids(
            &steps[i.saturating_sub(15)..i]
               .iter()
               .map(|s| s.op)
               .collect::<Vec<_>>(),
            &tail[1..next].iter().map(|s| s.op).collect::<Vec<_>>(),
         )
      {
         return None;
      }
      sites.push(ReplaySite {
         stored: first.at,
         cached: second.at,
      });
   }
   (!sites.is_empty()).then_some(sites)
}

/// The first call borrows two stack IDs, the next passes those same IDs
/// by value. Some arms save the message in a nonvolatile register first.
#[cfg(desktop_locators)]
fn replay_ids(before: &[crate::index::Op], between: &[crate::index::Op]) -> bool {
   use crate::index::{
      Op::{
         Addr,
         Imm,
         Move,
         Offset,
         Store,
      },
      Value,
   };

   let [
      setup @ ..,
      Addr { reg: 0, .. },
      Store {
         value: Value::Reg(0),
         base: 4,
         offset: 40,
         size: 8,
      },
      Offset {
         reg: 0,
         base: 5,
         offset: msg,
      },
      Store {
         value: Value::Reg(0),
         base: 4,
         offset: 32,
         size: 8,
      },
      Offset {
         reg: 2,
         base: 5,
         offset: key_slot,
      },
      Offset {
         reg: 9,
         base: 5,
         offset: chan,
      },
      Imm { reg: 8, value: 1 },
      Move { dst: 1, src: store },
   ] = before
   else {
      return false;
   };
   let [
      flags @ ..,
      Move { dst: 1, src: again },
      Move {
         dst: 2,
         src: channel,
      },
      Move {
         dst: 8,
         src: message,
      },
   ] = between
   else {
      return false;
   };
   if store != again
      || chan.abs_diff(*msg) < 8
      || store == channel
      || store == message
      || channel == message
      || ![store, channel, message]
         .iter()
         .all(|&&r| matches!(r, 3 | 6 | 7 | 12..=15))
   {
      return false;
   }
   // Arms with an extra drop flag set it before both calls.
   if !matches!(
      flags,
      [] | [Store {
         value: Value::Imm(1),
         base: 5,
         size: 1,
         ..
      }]
   ) {
      return false;
   }
   // The three key stores and any drop flag follow the ID spills. An
   // overlapping write would change what the first helper reads by reference.
   for op in setup.iter().rev().take(3 + flags.len()) {
      let Store { offset, size, .. } = op else {
         return false;
      };
      let end = offset.saturating_add(isize::from(*size));
      if [*chan, *msg]
         .into_iter()
         .any(|id| id < end && *offset < id.saturating_add(8))
      {
         return false;
      }
   }
   setup
      .strip_suffix(flags)
      .is_some_and(|stores| replay_stores(stores, [*key_slot, *chan, *msg], [*channel, *message]))
}

/// Match the key and both initialized stack slots against the call arguments.
#[cfg(desktop_locators)]
fn replay_stores(
   setup: &[crate::index::Op],
   [key_slot, chan, msg]: [isize; 3],
   [channel, message]: [crate::index::Reg; 2],
) -> bool {
   use crate::index::{
      Op::{
         Move,
         Store,
      },
      Value,
   };

   let [
      ids @ ..,
      Store {
         value: Value::Imm(1),
         base: 5,
         offset: tag,
         size: 1,
      },
      Store {
         value: Value::Reg(key),
         base: 5,
         offset: key_id,
         size: 8,
      },
      Store {
         value: Value::Imm(11),
         base: 5,
         offset: kind,
         size: 1,
      },
   ] = setup
   else {
      return false;
   };
   let [
      rest @ ..,
      Store {
         value: Value::Reg(id),
         base: 5,
         offset,
         size: 8,
      },
   ] = ids
   else {
      return false;
   };
   if *key != channel
      || *offset != msg
      || *tag != key_slot
      || *key_id != tag + 8
      || *kind != tag + 24
   {
      return false;
   }
   let rest = if *id == message {
      rest
   } else if let [rest @ .., Move { dst, src }] = rest
      && *dst == message
      && src == id
   {
      rest
   } else {
      return false;
   };
   matches!(rest.last(), Some(Store { value: Value::Reg(r), base: 5, offset, size: 8 })
      if *r == channel && *offset == chan)
}

/// The second call forwards the store and both IDs unmodified.
#[cfg(desktop_locators)]
fn delete_ids(ix: &Index<'_>, func: &Func<'_>, remove: usize) -> bool {
   use crate::index::{
      Op,
      flow,
   };
   let steps = func.flat_steps();
   (0..3).all(|index| {
      let Some(arg) = ix.isa.arg(index) else {
         return false;
      };
      let mut forwarded = false;
      flow::follow(ix.isa, &steps, arg, |step, holds| {
         if step.op == Op::Call(remove) {
            forwarded = holds(arg);
         }
      });
      forwarded
   })
}

/// The replayed `messages.rs` function only the replay calls whose calls are
/// `remove`'s with at most one left out, a second copy of the removal, or
/// `None` when no function is.
fn replay_copy(
   ix: &Index<'_>,
   replay: &Func<'_>,
   replayed: &[usize],
   messages: &[usize],
   remove: usize,
) -> Found<Option<usize>> {
   let calls = ix.func(remove)?.calls();
   let mut copies = replayed
      .iter()
      .copied()
      .filter(|&callee| callee != remove && messages.contains(&callee))
      .filter(|&callee| {
         ix.func(callee).is_ok_and(|func| {
            let theirs = func.calls();
            func
               .callers()
               .iter()
               .all(|caller| caller.start == replay.start)
               && theirs.len() + 1 >= calls.len()
               && theirs.iter().all(|call| calls.contains(call))
         })
      })
      .collect::<Vec<_>>();
   copies.sort_unstable();
   copies.dedup();
   match copies[..] {
      [] => Ok(None),
      [copy] => Ok(Some(copy)),
      _ => {
         Err(format!(
            "pending delete removal has {} replay copies",
            copies.len()
         ))
      },
   }
}

/// The functions that load the storage key's first byte or a stored `&str` of
/// it. macOS pools the storage keys, so loads of the key before it fall
/// within a literal's reach of this one.
fn key_users<'ix>(ix: &'ix Index<'ix>) -> Vec<Func<'ix>> {
   let mut found = Vec::new();
   for hit in ix.text(KEY) {
      found.extend(ix.loaders(hit..hit + 1));
      for slot in ix.strs_over(hit) {
         if slot.ptr == hit && slot.len == KEY.len() {
            found.extend(ix.loaders(slot.slot..slot.slot + 1));
         }
      }
   }
   found.sort_unstable_by_key(|func| func.start);
   found.dedup_by_key(|func| func.start);
   found
}

/// Whether `func` loads the literal holding `needle`.
fn names(ix: &Index<'_>, func: &Func<'_>, needle: &[u8]) -> bool {
   ix.literal(needle)
      .iter()
      .any(|named| named.start == func.start)
}

#[cfg(all(test, desktop_locators))]
mod tests {
   use super::{
      replay_ids,
      same_removal,
   };

   #[test]
   fn replay_only_pairs_the_same_store_and_ids() {
      use crate::index::{
         Op::{
            Addr,
            Imm,
            Move,
            Offset,
            Store,
         },
         Value::{
            Imm as Literal,
            Reg,
         },
      };

      let store = |value, base, offset, size| {
         Store {
            value,
            base,
            offset,
            size,
         }
      };
      let save = |reg, offset| store(Reg(reg), 5, offset, 8);
      let mut setup = [
         save(3, 128),
         Move { dst: 14, src: 8 },
         save(8, 160),
         store(Literal(1), 5, 64, 1),
         save(3, 72),
         store(Literal(11), 5, 88, 1),
         Addr {
            reg:    0,
            target: 200,
         },
         store(Reg(0), 4, 40, 8),
         Offset {
            reg:    0,
            base:   5,
            offset: 160,
         },
         store(Reg(0), 4, 32, 8),
         Offset {
            reg:    2,
            base:   5,
            offset: 64,
         },
         Offset {
            reg:    9,
            base:   5,
            offset: 128,
         },
         Imm { reg: 8, value: 1 },
         Move { dst: 1, src: 7 },
      ];
      let args = [Move { dst: 1, src: 7 }, Move { dst: 2, src: 3 }, Move {
         dst: 8,
         src: 14,
      }];
      assert!(replay_ids(&setup, &args));
      for slot in [64, 72, 88, 124, 132] {
         let mut overlap = setup;
         overlap[2] = save(8, slot);
         overlap[8] = Offset {
            reg:    0,
            base:   5,
            offset: slot,
         };
         assert!(!replay_ids(&overlap, &args));
      }
      for (offset, valid) in [(127, true), (128, false), (167, false), (168, true)] {
         let flag = store(Literal(1), 5, offset, 1);
         let mut flagged = setup.to_vec();
         flagged.insert(6, flag);
         let between = [flag, args[0], args[1], args[2]];
         assert_eq!(replay_ids(&flagged, &between), valid);
      }
      let mut changed = args;
      changed[0] = Move { dst: 1, src: 6 };
      assert!(!replay_ids(&setup, &changed));
      setup[2] = save(8, 152);
      assert!(!replay_ids(&setup, &args));
      setup[2] = save(14, 160);
      setup[1] = setup[0];
      assert!(replay_ids(&setup[1..], &args));
      setup[12] = Imm { reg: 8, value: 2 };
      assert!(!replay_ids(&setup, &args));
   }

   #[test]
   fn pending_replays_agree_on_the_removal_sequence() {
      let calls = [1, 2, 3, 4];
      assert!(same_removal(&calls, &[7, 1, 2, 3, 4]));
      assert!(same_removal(&calls, &[1, 2, 3, 9, 1, 2, 3, 4]));
      assert!(!same_removal(&calls, &[1, 2, 9, 1, 2, 3, 4]));
      assert!(!same_removal(&calls, &[1, 3, 2]));
      assert!(!same_removal(&calls, &[1, 2, 3, 1, 2, 3]));
      assert!(!same_removal(&[1, 2, 3], &[1, 2, 3]));
      assert!(!same_removal(&[1, 1, 3, 4], &[1, 1, 3]));
   }
}
