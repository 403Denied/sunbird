//! Locates how the chat folds runs of messages into one row, like "3 blocked
//! messages", for `ui.add-message-fold`.
//!
//! One function says which group the message at an index of the list is in, and
//! everything that lays out, scrolls or steps through messages asks it. The
//! row a group is drawn as names it with one call on its kind and length.

use crate::{
   Found,
   index::{
      Func,
      Index,
      Op,
      Step,
      Value,
      flow::{
         self,
         Val,
      },
   },
   locate::{
      off_stack,
      regs_of,
      rows::hookable,
      selectable::holders,
      stack_arity,
   },
   only,
};

const LIST: &str = "discord-desktop-chat/src/chat/list.rs";
/// The folded row's own element ID.
const ROW: &[u8] = b"gates:collapsed";
/// The English of one of the texts a row can have.
const TEXT: &[u8] = b"BLOCKED_MESSAGE_COUNT";
/// The longest the grouping function is believed to be.
const LONGEST: usize = 0x400;
/// Where the group's fields go, and its kind's byte.
const GROUP: [isize; 4] = [0, 8, 0x10, 0x18];
/// The kind of no group.
pub const NONE: u8 = 0xFF;
/// Which argument of the row is its group.
const GATE: usize = 2;
/// The original row takes five arguments.
const ROW_ARGS: usize = 5;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Folds {
   /// `group(out, &[&Message], len, index) -> out`, the group starting at an
   /// index, with its first message's id and its length.
   pub group:    usize,
   /// A message's id.
   pub id:       usize,
   /// The word of a message that is all ones unless it starts something, like
   /// a summary, that a group can't reach across.
   pub start:    usize,
   /// `row(_, _, &group, ..)`.
   pub row:      usize,
   /// Windows 2.0.101989 passes a sixth word to the renderer.
   pub row_six:  bool,
   /// The first message's id in the row's group.
   pub first:    usize,
   /// The row's call of `label(out, kind: u8, count, authors, len) -> out`,
   /// which returns an icon, then the text.
   pub label:    usize,
   /// The calls of `messages(_, _) -> &Messages` by what keeps rows until the
   /// messages change.
   pub kept:     Vec<usize>,
   /// The number of the last change in the messages.
   pub revision: usize,
}

pub fn folds(ix: &Index<'_>) -> Found<Folds> {
   let (group, id, start) = group(ix)?;
   let row = ix.literal(ROW).one("folded messages' row")?;
   let steps = row.steps();
   let texts = ix.literal(TEXT).one("folded messages' text")?.callers();
   let (at, label) = steps
      .iter()
      .enumerate()
      .find(|(_, step)| {
         matches!(step.op, Op::Call(callee) if texts.iter().any(|text| text.start == callee))
      })
      .ok_or("the folded row takes no text")?;
   if !hookable(ix, label) {
      return Err(format!(
         "the folded row's text call at {:#x} can't be hooked",
         label.at
      ));
   }
   // System V passes all of them in registers.
   let on_stack = ix.isa.arg(ROW_ARGS - 1).is_none().then_some(ROW_ARGS);
   let args = stack_arity(ix, &row);
   let row_six = ix.isa == (crate::index::Isa::X86_64 { win64: true }) && args == Some(6);
   if args != on_stack && !row_six {
      return Err(format!("the folded row takes {args:?} arguments"));
   }
   let (kept, revision) = kept(ix, group)?;
   Ok(Folds {
      group,
      id,
      start,
      row: row.start,
      row_six,
      first: first(ix, &steps, at)?,
      label: label.at,
      kept,
      revision,
   })
}

/// The grouping function, and a message's id and start in it.
fn group(ix: &Index<'_>) -> Found<(usize, usize, usize)> {
   let callees = ix
      .source(LIST)
      .iter()
      .flat_map(Func::calls)
      .collect::<std::collections::BTreeSet<_>>();
   let found = callees
      .into_iter()
      .filter_map(|callee| ix.func(callee).ok())
      .filter(|func| func.end - func.start <= LONGEST)
      .filter_map(|func| {
         let (id, start) = groups(ix, &func.steps())?;
         Some((func.start, id, start))
      })
      .collect();
   only(found, "message grouping")
}

/// The id and start of a message when `steps` fill a group: its first index,
/// that message's id and its length, with the kind last.
fn groups(ix: &Index<'_>, steps: &[Step]) -> Option<(usize, usize)> {
   let out = holders(ix.isa, steps, ix.isa.slot()?);
   let stores = |field: isize, width: u8| {
      steps.iter().enumerate().find_map(|(at, step)| {
         match step.op {
            Op::Store {
               value,
               base,
               offset,
               size,
            } if offset == field && size == width && out[at] & 1 << base != 0 => Some((at, value)),
            _ => None,
         }
      })
   };
   let [_, first, _] = [0, 1, 2].map(|field| stores(GROUP[field], 8));
   stores(GROUP[0], 8)?;
   stores(GROUP[2], 8)?;
   stores(GROUP[3], 1)?;
   let (at, Value::Reg(first)) = first? else {
      return None;
   };
   let id = steps[..at].iter().rev().find_map(|step| {
      match step.op {
         Op::Load {
            reg,
            offset,
            size: 8,
            ..
         } if reg == first => Some(offset),
         _ => None,
      }
   })?;
   let mut starts = steps
      .iter()
      .filter_map(|step| {
         match step.op {
            Op::CmpMem {
               offset,
               size: 8,
               value: u64::MAX,
               ..
            } => Some(offset),
            _ => None,
         }
      })
      .collect::<Vec<_>>();
   // Once going back from the message and once going on.
   let twice = starts.len() >= 2;
   starts.dedup();
   let &[start] = &starts[..] else {
      return None;
   };
   twice.then_some((usize::try_from(id).ok()?, usize::try_from(start).ok()?))
}

/// The calls by which the users of `group` get the messages whose revision
/// they store beside what they computed, and that revision.
fn kept(ix: &Index<'_>, group: usize) -> Found<(Vec<usize>, usize)> {
   let mut found = Vec::new();
   for user in ix.source(LIST).iter() {
      let steps = user.steps();
      if !steps.iter().any(|step| step.op == Op::Call(group)) {
         continue;
      }
      let regs = regs_of(ix, &steps);
      for (at, call) in steps.iter().enumerate() {
         let Op::Call(callee) = call.op else {
            continue;
         };
         let mut step_at = at + 1;
         flow::follow(ix.isa, &steps[at + 1..], ix.isa.ret(), |step, holds| {
            if let Op::Load {
               reg,
               base,
               offset,
               size: 8,
            } = step.op
               && holds(base)
               && stored(ix, &steps[step_at + 1..], &regs[step_at + 1..], reg)
            {
               found.push((callee, offset, call.at));
            }
            step_at += 1;
         });
      }
   }
   // Count independent reads. Newer builds read the revision twice from
   // the same result, older builds read it at two separate call sites.
   let all = found.clone();
   found.retain(|(callee, offset, _)| {
      all.iter()
         .filter(|other| (other.0, other.1) == (*callee, *offset))
         .nth(1)
         .is_some()
   });
   let mut sites = found.iter().map(|&(.., site)| site).collect::<Vec<_>>();
   sites.sort_unstable();
   sites.dedup();
   let mut revisions = found
      .iter()
      .map(|&(callee, offset, _)| (callee, offset))
      .collect::<Vec<_>>();
   revisions.dedup();
   let (_, revision) = only(revisions, "messages' revision")?;
   if let Some(site) = sites.iter().find(|&&site| {
      !ix.function(site).is_some_and(|func| {
         func
            .steps()
            .iter()
            .any(|step| step.at == site && hookable(ix, step))
      })
   }) {
      return Err(format!("the messages' call at {site:#x} can't be hooked"));
   }
   Ok((
      sites,
      usize::try_from(revision).map_err(|err| err.to_string())?,
   ))
}

/// Whether `steps` store what `reg` holds elsewhere than in their frame.
fn stored(ix: &Index<'_>, steps: &[Step], regs: &[flow::Regs], reg: crate::index::Reg) -> bool {
   let (mut at, mut found) = (0, false);
   flow::follow(ix.isa, steps, reg, |step, holds| {
      found |= matches!(
         step.op,
         Op::Store { value: Value::Reg(value), base, size: 8, .. }
            if holds(value) && off_stack(ix, &regs[at], base)
      );
      at += 1;
   });
   found
}

/// The first message's id in the row's group: the word of it that goes, after
/// a name, into an element ID.
fn first(ix: &Index<'_>, steps: &[Step], label: usize) -> Found<usize> {
   let gate = ix.isa.arg(GATE).ok_or("no argument registers")?;
   let [length, number] = [2, 3].map(|arg| ix.isa.arg(arg));
   let (length, number) = length.zip(number).ok_or("no argument registers")?;
   let held = holders(ix.isa, steps, gate);
   let regs = regs_of(ix, steps);
   let found: Vec<_> = steps[..label]
      .iter()
      .enumerate()
      .filter_map(|(at, step)| {
         let Op::Load {
            reg,
            base,
            offset,
            size: 8,
         } = step.op
         else {
            return None;
         };
         if held[at] & 1 << base == 0 {
            return None;
         }
         let mut named = false;
         let mut step_at = at + 1;
         flow::follow(ix.isa, &steps[at + 1..], reg, |step, holds| {
            named |= matches!(step.op, Op::Call(_))
               && holds(number)
               && matches!(regs[step_at][usize::from(length)], Val::Imm(_));
            step_at += 1;
         });
         named.then_some(offset)
      })
      .collect();
   if found.is_empty() {
      // In the newer row the element id is built after the label. The
      // authors slice is followed by the id, count, kind and expanded flag.
      let mut fields = Vec::new();
      for (step, mask) in steps[..label].iter().zip(held) {
         if let Op::Load {
            base, offset, size, ..
         } = step.op
            && mask & (1 << base) != 0
         {
            fields.push((offset, size));
         }
      }
      fields.sort_unstable();
      fields.dedup();
      if let [
         (a, 8),
         (b, 8),
         (id, 8),
         (count, 8),
         (kind, 1),
         (expanded, 1),
      ] = fields[..]
         && a == 0
         && b == a + 8
         && id == b + 8
         && count == id + 8
         && kind == count + 8
         && expanded == kind + 1
      {
         return usize::try_from(id).map_err(|err| err.to_string());
      }
   }
   usize::try_from(only(found, "folded row's first message")?).map_err(|err| err.to_string())
}
