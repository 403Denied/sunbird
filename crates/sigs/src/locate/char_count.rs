//! Locates the message box's character count state for `always-char-count`.
//!
//! The chat bar asks one function for the count it draws under the message
//! box: `fn(out, text: &str, limit) -> CharCount`. It returns `None` (tag 2)
//! unless the text is over the limit, or within a tenth of it while an
//! experiment that is off shows that, and compares the limit with the free
//! 2000 (2001 from 2.0.101321) to tell Nitro's apart. A sibling builds the
//! count Discord shows for every text, `limit` minus the text's length,
//! through the same length call, and its stores give where the count keeps
//! the characters left, the limit and the length, which moved between builds.
//! Asking the sibling whenever the first returns `None` draws the count all
//! the time. The count's element, the function that loads `length-count`,
//! writes the number with `fn(value, buf, 19) -> &str` into a 19-byte buffer,
//! and that call can write `used/limit` instead.

use crate::{
   Found,
   index::{
      Func,
      Index,
      Isa,
      Op,
      Step,
      Value,
      flow::{
         Val,
         walk,
      },
   },
};

/// The free 2000 characters and one over them, which the state compares the
/// limit with.
const FREE: [u64; 2] = [2000, 2001];
/// Steps from the state's start that reach its compare with [`FREE`]
/// (about 30 on Windows x86-64).
const STATE_REACH: usize = 60;
/// Upper bound on the sibling's size (66 bytes on Windows x86-64).
const MOST: usize = 0x60;
/// The digit buffer's size, a `u64`'s 20 digits less one as Discord sizes it.
const DIGITS: u64 = 0x13;

/// The count state and the sibling that always shows a count, both
/// `fn(out, ptr, len, limit) -> out`, and the call writing the count's digits.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CharCount {
   pub state:  usize,
   pub always: usize,
   /// Byte offsets in the count of the characters left, the limit and the
   /// text's length.
   pub left:   usize,
   pub limit:  usize,
   pub used:   usize,
   /// One call per count element, every one to the same formatter.
   pub digits: Vec<usize>,
}

/// Where a count keeps its words, as [`CharCount`]'s offsets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Layout {
   left:  usize,
   limit: usize,
   used:  usize,
}

pub fn char_count(ix: &Index<'_>) -> Found<CharCount> {
   if ix.isa == Isa::Aarch64 {
      return Err("arm64 not supported yet".to_owned());
   }
   let limit = ix.isa.arg(3).ok_or("no fourth argument register")?;
   // From 2.0.101652 a few siblings compare the length with 2001 too; only the
   // state compares the limit, the fourth argument kept in a register.
   let states = ix.heads(STATE_REACH, |steps| {
      let kept: Vec<_> = steps
         .iter()
         .filter_map(|step| {
            match step.op {
               Op::Move { dst, src } if src == limit => Some(dst),
               _ => None,
            }
         })
         .collect();
      steps.iter().any(|step| {
         matches!(step.op, Op::Cmp { reg, value } if FREE.contains(&value) && kept.contains(&reg))
      })
   });
   let found: Vec<(usize, (usize, Layout))> = states
      .iter()
      .filter_map(|state| Some((state.start, always_for(ix, state)?)))
      .collect();
   let (state, (always, layout)) =
      crate::only(found, "character count state and its always shown sibling")?;
   let digits = digit_sites(ix.isa, ix.literal(b"length-count").iter().map(Func::steps))?;
   Ok(CharCount {
      state,
      always,
      left: layout.left,
      limit: layout.limit,
      used: layout.used,
      digits,
   })
}

/// On Windows x64 a 19-byte string can pass the same length. The formatter
/// takes a local output buffer as its second argument and the size must reach
/// the call.
fn digit_sites(isa: Isa, elements: impl IntoIterator<Item = Vec<Step>>) -> Found<Vec<usize>> {
   let win64 = matches!(isa, Isa::X86_64 { win64: true });
   let buf = isa.arg(1).ok_or("no second argument register")?;
   let third = isa.arg(2).ok_or("no third argument register")?;
   let mut sites = Vec::new();
   for steps in elements {
      walk(isa, &steps, |at, step, regs| {
         if let Op::Call(target) = step.op
            && steps[at.saturating_sub(3)..at]
               .iter()
               .any(|before| matches!(before.op, Op::Imm { reg, value: DIGITS } if reg == third))
            && (!win64
               || (matches!(regs[usize::from(buf)], Val::Stack(_))
                  && regs[usize::from(third)] == Val::Imm(DIGITS)))
         {
            sites.push((target, step.at));
         }
      });
   }
   sites.sort_unstable();
   sites.dedup();
   crate::only(
      sites.iter().map(|&(target, _)| target).collect(),
      "character count digits formatter",
   )?;
   Ok(sites.into_iter().map(|(_, site)| site).collect())
}

/// The small function that, like `state`, takes the text's length first and
/// stores `Some` (1) into its return slot, with where it puts the count.
fn always_for(ix: &Index<'_>, state: &Func<'_>) -> Option<(usize, Layout)> {
   let length = *state.calls().first()?;
   let siblings: Vec<(usize, Layout)> = ix
      .funcs(ix.call_sites(length))
      .iter()
      .filter(|func| func.start != state.start && func.size() <= MOST && func.calls() == [length])
      .filter_map(|func| Some((func.start, layout(ix, &func.steps())?)))
      .collect();
   (siblings.len() == 1).then(|| siblings[0])
}

/// The count's layout from the sibling's stores after the length call: the
/// length comes back in the return register, the limit is the fourth argument
/// kept across the call, and the characters left is the one other word.
fn layout(ix: &Index<'_>, steps: &[Step]) -> Option<Layout> {
   let call = steps
      .iter()
      .position(|step| matches!(step.op, Op::Call(_)))?;
   let kept = |arg: usize| {
      let arg = ix.isa.arg(arg)?;
      steps[..call].iter().find_map(|step| {
         match step.op {
            Op::Move { dst, src } if src == arg => Some(dst),
            _ => None,
         }
      })
   };
   let (out, limit_reg) = (kept(0)?, kept(3)?);
   let ret = ix.isa.ret();
   let mut tagged = false;
   let (mut left, mut limit, mut used) = (Vec::new(), Vec::new(), Vec::new());
   for step in &steps[call + 1..] {
      let Op::Store {
         value,
         base,
         offset,
         size: 8,
      } = step.op
      else {
         continue;
      };
      if base != out {
         continue;
      }
      let offset = usize::try_from(offset).ok()?;
      match value {
         Value::Imm(1) if offset == 0 => tagged = true,
         Value::Reg(reg) if reg == ret => used.push(offset),
         Value::Reg(reg) if reg == limit_reg => limit.push(offset),
         Value::Reg(_) => left.push(offset),
         Value::Imm(_) => {},
      }
   }
   match (tagged, &left[..], &limit[..], &used[..]) {
      (true, &[left], &[limit], &[used]) => Some(Layout { left, limit, used }),
      _ => None,
   }
}

#[cfg(test)]
mod tests {
   use super::*;
   use crate::index::Native;

   const WIN64: Isa = Isa::X86_64 { win64: true };
   const BUFFER: Op = Op::Offset {
      reg:    2,
      base:   WIN64.sp(),
      offset: 32,
   };
   const SIZE: Op = Op::Imm {
      reg:   8,
      value: DIGITS,
   };

   fn element(ops: &[Op]) -> Vec<Step> {
      ops.iter()
         .enumerate()
         .map(|(at, &op)| {
            Step {
               at,
               len: 1,
               op,
               writeback: None,
               writes: 0,
               native: Native::X86(iced_x86::Mnemonic::Nop),
            }
         })
         .collect()
   }

   #[test]
   fn only_local_buffers_with_a_live_size_match() {
      let literal = Op::Addr {
         reg:    2,
         target: 100,
      };
      let changed = Op::Imm { reg: 8, value: 0 };
      let steps = element(&[
         literal,
         SIZE,
         Op::Call(1),
         BUFFER,
         SIZE,
         changed,
         Op::Call(2),
         BUFFER,
         SIZE,
         Op::Call(3),
         BUFFER,
         SIZE,
         Op::Call(3),
      ]);
      assert_eq!(digit_sites(WIN64, [steps]), Ok(vec![9, 12]));
   }

   #[test]
   fn distinct_formatters_remain_ambiguous() {
      let steps = element(&[BUFFER, SIZE, Op::Call(1), BUFFER, SIZE, Op::Call(2)]);
      assert!(digit_sites(WIN64, [steps]).is_err());
   }
}
