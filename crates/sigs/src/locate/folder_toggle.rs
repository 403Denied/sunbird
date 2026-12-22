//! What opens and closes the server list's folders as Discord's own arrow
//! keys do, and which server the list shows as selected.
//!
//! Discord keeps the open folders in a device preference, not in the
//! account's settings, and `Rail` keeps a copy it reloads after each change.
//! A click on a folder flips it through a setter that also reports the click
//! to analytics. The arrow keys set it without reporting a click, either
//! through a sibling or through the click's first callee.

use std::collections::{
   BTreeSet,
   HashMap,
};

use iced_x86::{
   Decoder,
   DecoderOptions,
   Mnemonic,
   OpKind,
   Register,
};
use phoenix_hook::arm64::Insn;

use super::rail::{
   self,
   Folders,
};
use crate::{
   Found,
   index::{
      Func,
      Index,
      Isa,
      Native,
      Op,
      Reg,
      Step,
      flow,
   },
   only,
};

/// How many steps before an id's load the drawer loads its tag.
const PAIR_REACH: usize = 6;
/// The most a folder click's listener spans, as built: the open check, the
/// store, the flip, the reload and `cx.notify()`.
const CLICK_SIZE: usize = 0x100;

/// Opening and closing a folder through Discord's own code.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct FolderToggle {
   /// `fn(&Context<Rail>) -> &T`, which looks up what the preferences hang
   /// off for the rail's window.
   pub client:   usize,
   /// How the preferences come from what `client` returned.
   pub store:    Store,
   /// `fn(&Store, folder: u64, open: bool)`, which saves the folder open or
   /// closed.
   pub set_open: usize,
   /// `fn(&mut Rail, &mut Context<Rail>)`, which reads the open folders back
   /// into `Rail`.
   pub reload:   usize,
}

/// The preferences, from what [`FolderToggle::client`] returned.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Store {
   /// `fn(&T) -> &Store`.
   Call(usize),
   /// A field of `T`, where macOS inlines the accessor.
   Field(isize),
}

/// Where `Rail` keeps the selected server.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct Selected {
   /// An `Option<u64>`: its tag, nonzero for `Some`, and the server's id 8
   /// bytes on.
   pub tag:      isize,
   /// Where a folder's server, a tile's `Arc<Guild>`, keeps its id.
   pub guild_id: isize,
}

/// [`FolderToggle`], from the listener a folder's click runs.
///
/// The listener asks `contains(&rail.open, &id)`, then calls `client(cx)`,
/// gets the store from it, calls the click's setter and `reload(rail, cx)`,
/// and tail calls `cx.notify()`. `reload` opens with the same `client` call and
/// store. The arrow keys call the same setter directly on recent Windows
/// builds, or a sibling without the analytics report on earlier ones.
pub fn folder_toggle(ix: &Index<'_>) -> Found<FolderToggle> {
   let folders = rail::folders(ix)?;
   let (Some(set), Some(rail_reg)) = (ix.isa.arg(0), ix.isa.arg(1)) else {
      return Err("no registers for the folder click's arguments".to_owned());
   };
   let clicks = ix
      .func(folders.contains)?
      .flat_callers()
      .iter()
      .filter(|func| func.size() <= CLICK_SIZE)
      .filter_map(|func| click(ix, func, &folders, set, rail_reg))
      .collect::<Vec<_>>();
   let (client, flip, reload) = only(clicks, "the folder click")?;
   let store = store(ix, reload, client)?;
   let set_open =
      direct_setter(ix, client, store, flip, reload).map_or_else(|| sibling(ix, flip), Ok)?;
   Ok(FolderToggle {
      client,
      store,
      set_open,
      reload,
   })
}

/// `(client, flip, reload)` when `func` is a folder click's listener: the
/// reload is the callee that opens with the click's own second call, and the
/// flip the call before it.
fn click(
   ix: &Index<'_>,
   func: &Func<'_>,
   folders: &Folders,
   set: Reg,
   rail_reg: Reg,
) -> Option<(usize, usize, usize)> {
   let calls = func.calls();
   if calls.first() != Some(&folders.contains) || !(4..=6).contains(&calls.len()) {
      return None;
   }
   let steps = func.flat_steps();
   let first = steps.iter().position(flow::calls)?;
   let asks_open = steps[..first].iter().any(|step| {
      step.op
         == Op::Offset {
            reg:    set,
            base:   rail_reg,
            offset: folders.open,
         }
   });
   if !asks_open {
      return None;
   }
   let client = calls[1];
   let at = (3..calls.len()).find(|&at| {
      ix.func(calls[at])
         .is_ok_and(|callee| callee.calls().first() == Some(&client))
   })?;
   Some((client, calls[at - 1], calls[at]))
}

/// How `reload` gets the store from `client`'s return: a call taking it, or
/// an offset added to it before the next call.
fn store(ix: &Index<'_>, reload: usize, client: usize) -> Found<Store> {
   let steps = ix.func(reload)?.flat_steps();
   let ret = ix.isa.ret();
   let after = steps
      .iter()
      .position(|step| step.op == Op::Call(client))
      .ok_or_else(|| format!("the folder reload {reload:#x} never calls {client:#x}"))?;
   for step in &steps[after + 1..] {
      match step.op {
         Op::Offset { reg, base, offset } if reg == ret && base == ret => {
            return Ok(Store::Field(offset));
         },
         Op::Call(target) => return Ok(Store::Call(target)),
         _ if step.writes & 1 << ret != 0 => break,
         _ => {},
      }
   }
   Err(format!(
      "the folder reload {reload:#x} takes nothing from {client:#x}'s return"
   ))
}

/// On Windows 2.0.101989, the click inverts the open bit, calls the setter,
/// then reports the click. Both arrow keys call the setter directly between
/// the very same store lookup and reload.
fn direct_setter(
   ix: &Index<'_>,
   client: usize,
   store: Store,
   flip: usize,
   reload: usize,
) -> Option<usize> {
   let (Isa::X86_64 { win64: true }, Store::Call(store)) = (ix.isa, store) else {
      return None;
   };
   let click = ix.func(flip).ok()?;
   let [setter, report] = *click.calls().as_slice() else {
      return None;
   };
   let target = ix.func(setter).ok()?;
   if setter == report || super::stack_arity(ix, &target).is_some() {
      return None;
   }
   target
      .callers()
      .iter()
      .filter(|caller| caller.start != flip)
      .any(|caller| {
         let ops = caller
            .steps()
            .into_iter()
            .filter(|step| !matches!(step.native, Native::X86(Mnemonic::Nop)))
            .map(|step| step.op)
            .collect::<Vec<_>>();
         arrow_keys(&ops, [client, store, setter, reload])
      })
      .then_some(setter)
}

/// Check both values of the third argument in the same key handler. Win64
/// passes the store in RCX from RAX, the folder ID in RDX and the bit in R8.
fn arrow_keys(ops: &[Op], calls: [usize; 4]) -> bool {
   let [client, store, setter, reload] = calls.map(Op::Call);
   let returned = Op::Move { dst: 1, src: 0 };
   let mut seen = [false; 2];
   for w in ops.windows(10) {
      if w[0] == client
         && w[1] == returned
         && w[2] == store
         && w[3] == returned
         && matches!(w[4], Op::Move { dst: 2, .. })
         && let Op::Imm {
            reg: 8,
            value: bit @ 0..=1,
         } = w[5]
         && w[6] == setter
         && matches!(w[7], Op::Load {
            reg: 1,
            size: 8,
            ..
         })
         && matches!(w[8], Op::Load {
            reg: 2,
            size: 8,
            ..
         })
         && w[9] == reload
      {
         seen[usize::from(bit == 1)] = true;
      }
   }
   seen == [true; 2]
}

/// The function that calls every one of `flip`'s callees but one.
fn sibling(ix: &Index<'_>, flip: usize) -> Found<usize> {
   let callees = |func: &Func<'_>| func.calls().into_iter().collect::<BTreeSet<_>>();
   let flips = callees(&ix.func(flip)?);
   let first = ix.func(flip)?.call(0)?;
   let found = first
      .flat_callers()
      .iter()
      .filter(|func| func.start != flip)
      .filter(|func| {
         let calls = callees(func);
         calls.is_subset(&flips) && flips.difference(&calls).count() == 1
      })
      .map(|func| func.start)
      .collect::<Vec<_>>();
   only(found, "the folder setter beside the click's")
}

/// [`Selected`], from the folder drawer, which tells whether one of a
/// folder's servers is the selected one: it loads the selected id from `Rail`
/// beside its tag, then compares each server's id with it.
pub fn selected(ix: &Index<'_>) -> Found<Selected> {
   rail::folders(ix)?;
   let drawer = rail::loader(ix, rail::FOLDER)?;
   let this = ix
      .isa
      .slot_arg(0)
      .ok_or("no register for the folder drawer's Rail")?;
   let steps = ix.func(drawer)?.flat_steps();
   let rails = rail::holding(ix.isa, &steps, this);
   let through = |at: usize, base: Reg| rails[at] & 1 << base != 0;
   let field = |at: usize| {
      match steps[at].op {
         Op::Load {
            reg,
            base,
            offset,
            size: 8,
         } if through(at, base) => Some((reg, offset)),
         _ => None,
      }
   };
   // Registers holding an id loaded just after its tag, by the id's field.
   // Branches the walk cannot tell apart reuse the registers, so only another
   // such pair replaces one.
   let mut ids = HashMap::<Reg, isize>::new();
   let mut found = Vec::new();
   for (at, step) in steps.iter().enumerate() {
      if let Some((reg, offset)) = compared(ix, &steps, at)
         && let Some(&id) = ids.get(&reg)
         && !base_of(ix, step).is_some_and(|base| through(at, base))
      {
         found.push((id, offset));
      }
      if let Some((reg, offset)) = field(at)
         && (at.saturating_sub(PAIR_REACH)..at)
            .any(|before| field(before).is_some_and(|(tag, at)| tag != reg && at == offset - 8))
      {
         ids.insert(reg, offset);
      }
   }
   let (id, guild_id) = only(found, "the folder drawer's selected server check")?;
   let tag = id - 8;
   Ok(Selected { tag, guild_id })
}

/// The register and the field of another that `steps[at]` compares: `cmp
/// [base + offset], reg` on x86, or `ldr t, [base + offset]` then `cmp t,
/// reg` on arm64.
fn compared(ix: &Index<'_>, steps: &[Step], at: usize) -> Option<(Reg, isize)> {
   let step = &steps[at];
   match step.native {
      Native::X86(Mnemonic::Cmp) => {
         let code = ix.image.read(step.at, usize::from(step.len))?;
         let insn = Decoder::with_ip(64, code, step.at as u64, DecoderOptions::NONE).decode();
         let reg = |register: Register| {
            Some(register.full_register())
               .filter(|full| full.is_gpr64() && register.size() == 8)
               .and_then(|full| Reg::try_from(full.number()).ok())
         };
         let (mem, other) = match (insn.op0_kind(), insn.op1_kind()) {
            (OpKind::Memory, OpKind::Register) => (insn.op0_kind(), insn.op1_register()),
            (OpKind::Register, OpKind::Memory) => (insn.op1_kind(), insn.op0_register()),
            _ => return None,
         };
         let offset = isize::try_from(insn.memory_displacement64().cast_signed()).ok()?;
         (mem == OpKind::Memory
            && insn.memory_index() == Register::None
            && insn.memory_base().is_gpr64()
            && offset > 0)
            .then_some(())?;
         Some((reg(other)?, offset))
      },
      Native::Arm64(_) => {
         let Op::Load {
            reg: loaded,
            base,
            offset: offset @ 1..,
            size: 8,
         } = step.op
         else {
            return None;
         };
         // The server is itself a pointer read from the servers vector.
         // A different branch reuses the id register to compare stack slots.
         if !matches!(steps.get(at.checked_sub(1)?)?.op,
            Op::Load { reg, offset: 0, size: 8, .. }
            | Op::LoadIndexed { reg, offset: 0, size: 8, .. } if reg == base)
         {
            return None;
         }
         let Native::Arm64(Insn::CmpReg { rn, rm, wide: true }) = steps.get(at + 1)?.native else {
            return None;
         };
         match (rn == loaded, rm == loaded) {
            (true, false) => Some((rm, offset)),
            (false, true) => Some((rn, offset)),
            _ => None,
         }
      },
      _ => None,
   }
}

/// The base register of the memory `step` reads, for the compare's other
/// side.
fn base_of(ix: &Index<'_>, step: &Step) -> Option<Reg> {
   match step.native {
      Native::X86(_) => {
         let code = ix.image.read(step.at, usize::from(step.len))?;
         let insn = Decoder::with_ip(64, code, step.at as u64, DecoderOptions::NONE).decode();
         Reg::try_from(insn.memory_base().number()).ok()
      },
      _ => {
         match step.op {
            Op::Load { base, .. } => Some(base),
            _ => None,
         }
      },
   }
}

#[cfg(test)]
mod tests {
   use super::{
      Op,
      arrow_keys,
   };

   #[test]
   fn both_arrows_must_use_the_same_store_setter_and_reload() {
      let calls = [1, 2, 3, 4];
      let key = |value| {
         [
            Op::Call(1),
            Op::Move { dst: 1, src: 0 },
            Op::Call(2),
            Op::Move { dst: 1, src: 0 },
            Op::Move { dst: 2, src: 6 },
            Op::Imm { reg: 8, value },
            Op::Call(3),
            Op::Load {
               reg:    1,
               base:   5,
               offset: 8,
               size:   8,
            },
            Op::Load {
               reg:    2,
               base:   5,
               offset: 16,
               size:   8,
            },
            Op::Call(4),
         ]
      };
      let pair = [key(1), key(0)].concat();
      assert!(arrow_keys(&pair, calls));
      assert!(!arrow_keys(&[key(1), key(1)].concat(), calls));
      for at in [2, 3, 4, 5, 6, 9] {
         let mut changed = pair.clone();
         changed[at] = Op::Other;
         assert!(!arrow_keys(&changed, calls));
      }
   }
}
