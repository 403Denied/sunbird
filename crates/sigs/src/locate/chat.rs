//! The chat pane's message commands (reply, edit), which the message menu's
//! items and the row's hover buttons run.

use phoenix_hook::arm64::Insn;

use crate::{
   Found,
   index::{
      Func,
      Index,
      Isa,
      Native,
      Op,
      Step,
      flow::Val,
   },
   one,
};

/// The menu items' handlers for one command each, and the pane's type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PaneCommands {
   /// `fn(pane: &WeakEntity<ChatPaneView>, app: &&mut App, message_id: &u64,
   /// window: &mut Window)`, which upgrades the pane and runs the command
   /// in its update.
   pub reply:     usize,
   pub edit:      usize,
   /// `TypeId::of::<ChatPaneView>()`, which every pane handle carries.
   pub pane_type: [u8; 16],
}

/// `MessageCommand` numbers, as `chat/message_command.rs` matches them.
const REPLY: u64 = 0;
const EDIT: u64 = 1;
const DELETE: u64 = 12;

/// `chat/message_command.rs` runs a command on the pane.
///
/// 100825 files that function under `chat.rs` and only its callees under
/// `message_command.rs`. Its one caller is the runner, and the runner's
/// busiest caller the shim every menu item's update callback calls with the
/// command in `edx`:
///
/// ```text
/// callback: ..; pcmpeqb xmm0, [pane TypeId]; ..; mov dl, command; call shim
/// thunk:    jmp callback          (the callback's vtable `call_once`)
/// handler:  ..; lea rax, [vtable]; ..; call update_entity
/// ```
pub fn pane_commands(ix: &Index<'_>) -> Found<PaneCommands> {
   let (runner, shim) = command_runner(ix)?;
   let both = |via: usize| {
      Ok::<_, String>((
         command_callback(ix, via, REPLY, b"reply")?,
         command_callback(ix, via, EDIT, b"edit")?,
      ))
   };
   // 101557 inlines the shim, so each callback calls the runner itself.
   let (reply, edit) = both(shim.start).or_else(|err| both(runner.start).map_err(|_| err))?;
   let pane_type = pane_type(ix, &edit)?;
   if pane_type != self::pane_type(ix, &reply)? {
      return Err("reply and edit check different pane types".to_owned());
   }
   let (reply, edit) = (handler(ix, &reply)?, handler(ix, &edit)?);
   // The numbers are the enum's order, so the menu's own items confirm them.
   for (id, handler) in [(&b"reply"[..], reply), (b"edit", edit)] {
      if !menu_item_runs(ix, id, handler) {
         return Err(format!(
            "the menu's {:?} item does not run {handler:#x}",
            String::from_utf8_lossy(id)
         ));
      }
   }
   Ok(PaneCommands {
      reply,
      edit,
      pane_type,
   })
}

/// The handler of "Record Voice Message" in the message box's `+` menu.
///
/// It is `fn(pane: &WeakEntity<ChatPaneView>, app: &&mut App, channel_id:
/// &u64, window: &mut Window)`, the shape of [`PaneCommands`]' handlers.
///
/// The menu's builder constructs the item, then names it by its id. The
/// closure's vtable is loaded a few small calls below the constructor:
///
/// ```text
/// call item_ctor; ..; lea rdx, ["record-voice-message"]; mov ecx, 14h; call with_id
/// ```
pub fn record_voice(ix: &Index<'_>) -> Found<usize> {
   const ID: &[u8] = b"record-voice-message";
   /// Calls before the id's load among which the constructor is.
   const CALLS: usize = 3;
   const DEPTH: usize = 3;
   const SMALL: usize = 0x200;
   let ids = ix.text(ID);
   let views = ix.text(b"discord_desktop_chat::chat::pane::ChatPaneView");
   let loads = |func: &Func<'_>, targets: &[usize]| {
      func
         .flat_steps()
         .iter()
         .any(|step| matches!(step.op, Op::Addr { target, .. } if targets.contains(&target)))
   };
   let mut level = Vec::new();
   for builder in ix.literal(ID) {
      let steps = builder.flat_steps();
      for (at, _) in steps
         .iter()
         .enumerate()
         .filter(|(_, step)| matches!(step.op, Op::Addr { target, .. } if ids.contains(&target)))
      {
         level.extend(
            steps[..at]
               .iter()
               .rev()
               .filter_map(|step| builder.callee(step))
               .take(CALLS),
         );
      }
   }
   let mut found = Vec::new();
   for _ in 0..DEPTH {
      let mut next = Vec::new();
      for func in level
         .iter()
         .filter_map(|&start| ix.function(start))
         .filter(|func| func.size() <= SMALL)
      {
         for step in &func.flat_steps() {
            next.extend(func.callee(step));
            let Op::Addr { target: vtable, .. } = step.op else {
               continue;
            };
            found.extend(closure_calls(ix, vtable).filter(|handler| loads(handler, &views)));
         }
      }
      level = next;
   }
   let mut found = found
      .iter()
      .map(|handler| handler.start)
      .filter(|&handler| menu_item_runs(ix, ID, handler))
      .collect::<Vec<_>>();
   found.sort_unstable();
   found.dedup();
   one("the voice message recorder's handler", &found)
}

/// What the closure of `vtable` calls from its `call` slot, nothing where
/// `vtable` is none.
fn closure_calls<'ix>(ix: &'ix Index<'_>, vtable: usize) -> impl Iterator<Item = Func<'ix>> {
   const CALL: usize = 0x28;
   let aligned = ix
      .image
      .read_usize(vtable + 0x10)
      .is_some_and(|align| align.is_power_of_two() && align <= 16);
   aligned
      .then(|| ix.image.read_usize(vtable + CALL))
      .flatten()
      .and_then(|call| ix.function(call))
      .into_iter()
      .flat_map(move |call| {
         call
            .flat_steps()
            .iter()
            .filter_map(|step| call.callee(step))
            .filter_map(|callee| ix.function(callee))
            .collect::<Vec<_>>()
      })
}

/// Where every message command runs, with the number Delete has there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DeleteCommand {
   /// `run(pane, command: u8, message id, skip: bool, window, app)`, where
   /// `skip` is Shift held, which deletes without the confirmation.
   pub run:     usize,
   pub command: u8,
}

/// Locates [`DeleteCommand`], once the menu's own Delete confirms its number
/// and its path hands the runner a `skip`.
pub fn delete_command(ix: &Index<'_>) -> Found<DeleteCommand> {
   /// Steps before the call that set its arguments.
   const ARGS: usize = 12;
   let (runner, shim) = command_runner(ix)?;
   let find = |via: usize| command_callback(ix, via, DELETE, b"delete");
   let (via, callback) = match find(shim.start) {
      Ok(callback) => (shim, callback),
      Err(err) => {
         let callback = find(runner.start).map_err(|_| err)?;
         (callback, callback)
      },
   };
   if !menu_item_runs(ix, b"delete", handler(ix, &callback)?) {
      return Err("the menu's delete item does not run the delete command".to_owned());
   }
   let skip = ix.isa.arg(3).ok_or("no fourth argument register")?;
   let steps = via.flat_steps();
   let call = steps
      .iter()
      .position(|step| via.callee(step) == Some(runner.start))
      .ok_or("the delete command does not reach its runner")?;
   if !steps[call.saturating_sub(ARGS)..call]
      .iter()
      .any(|step| step.writes & (1 << skip) != 0)
   {
      return Err("the delete command hands its runner no skip".to_owned());
   }
   Ok(DeleteCommand {
      run:     runner.start,
      command: DELETE.to_le_bytes()[0],
   })
}

/// The function running every message command, and its busiest caller, the
/// shim menu items go through.
fn command_runner<'ix>(ix: &'ix Index<'_>) -> Found<(Func<'ix>, Func<'ix>)> {
   let mut runner = ix
      .source("message_command.rs")
      .iter()
      .flat_map(|func| {
         let callers = func.callers().iter().copied().collect::<Vec<_>>();
         std::iter::once(*func).chain(callers)
      })
      .filter_map(|func| func.callers().one("").ok())
      .filter(|runner| runner.callers().iter().count() >= 2)
      .collect::<Vec<_>>();
   runner.sort_unstable_by_key(|func| func.start);
   runner.dedup_by_key(|func| func.start);
   let [runner] = runner.as_slice() else {
      return Err(format!("message command runners: {runner:?}"));
   };
   let shim = runner
      .callers()
      .iter()
      .max_by_key(|func| func.flat_callers().iter().count())
      .copied()
      .ok_or("message command runner has no callers")?;
   Ok((*runner, shim))
}

/// The update callback running `command` through `via`.
fn command_callback<'ix>(
   ix: &'ix Index<'_>,
   via: usize,
   command: u64,
   id: &[u8],
) -> Found<Func<'ix>> {
   let mut found = ix
      .func(via)?
      .flat_callers()
      .iter()
      .filter(|func| passes(ix, func, via, command))
      .copied()
      .collect::<Vec<_>>();
   // 101557 also runs reply from a second closure, so the menu's item picks
   // between them.
   if found.len() > 1 {
      found.retain(|func| handler(ix, func).is_ok_and(|run| menu_item_runs(ix, id, run)));
   }
   match found.as_slice() {
      [func] => Ok(*func),
      funcs => Err(format!("message command {command} callbacks: {funcs:?}")),
   }
}

/// Whether some menu builds its item with id `id` around a click handler that
/// calls `handler`.
///
/// The closure's vtable, whose `call` slot calls the handler, is loaded a few
/// small calls below the item's constructor, and the builder names the item
/// right after constructing it, by a literal or through the actions' id
/// function:
///
/// ```text
/// call item_ctor; ..; lea r8, ["reply"]; mov r9d, 5; call with_id
/// call item_ctor; jmp tail; .. tail: mov edi, r13d; call action_id; ..
/// ```
///
/// 2498 builds them in `MessageContextMenu` itself, 100825 in a helper it
/// calls (Windows, macOS) or a closure over `MessageAction`s (Linux).
fn menu_item_runs(ix: &Index<'_>, id: &[u8], handler: usize) -> bool {
   item_sites(ix, handler)
      .iter()
      .any(|(builder, at)| item_id(ix, builder, *at).as_deref() == Some(id))
}

/// The calls to the constructors of items whose click closure calls
/// `handler`, as each builder's flat step index.
fn item_sites<'ix>(ix: &'ix Index<'_>, handler: usize) -> Vec<(Func<'ix>, usize)> {
   const SLOTS: [usize; 3] = [0x18, 0x20, 0x28];
   const DEPTH: usize = 3;
   const SMALL: usize = 0x200;
   let Some(handler) = ix.function(handler) else {
      return Vec::new();
   };
   let mut level = handler
      .callers()
      .iter()
      .flat_map(|call| ix.image.pointers_to(call.start))
      .flat_map(|slot| SLOTS.iter().filter_map(move |&at| slot.checked_sub(at)))
      .flat_map(|vtable| {
         ix.loaders(vtable..vtable + 1)
            .iter()
            .copied()
            .collect::<Vec<_>>()
      })
      .filter(|loader| loader.size() <= SMALL)
      .collect::<Vec<_>>();
   let mut sites = Vec::new();
   for _ in 0..DEPTH {
      let mut next = Vec::new();
      for func in &level {
         for caller in func.callers().iter() {
            if caller.size() <= SMALL {
               next.push(*caller);
               continue;
            }
            let steps = caller.flat_steps();
            sites.extend(
               steps
                  .iter()
                  .enumerate()
                  .filter(|(_, step)| step.op == Op::Call(func.start))
                  .map(|(at, _)| (*caller, at)),
            );
         }
      }
      next.sort_unstable_by_key(|func| func.start);
      next.dedup_by_key(|func| func.start);
      level = next;
   }
   sites.sort_unstable_by_key(|(func, at)| (func.start, *at));
   sites.dedup_by_key(|(func, at)| (func.start, *at));
   sites
}

/// The id the item constructed at `builder`'s step `at` is named: from the
/// first call after it that is handed a literal id or calls an id function
/// with an action number, following jumps to a shared tail.
fn item_id(ix: &Index<'_>, builder: &Func<'_>, at: usize) -> Option<Vec<u8>> {
   /// Steps before the constructor that set the action number.
   const BEFORE: usize = 16;
   const AFTER: usize = 24;
   let (value, len) = (ix.isa.slot_arg(1)?, ix.isa.slot_arg(2)?);
   let action = ix.isa.arg(0)?;
   let steps = builder.flat_steps();
   let mut path = steps[at.saturating_sub(BEFORE)..=at].to_vec();
   let mut next = at + 1;
   while path.len() < BEFORE + AFTER {
      let Some(step) = steps.get(next) else {
         break;
      };
      match step.op {
         Op::Jump(target) if (builder.start..builder.end).contains(&target) => {
            // 101321 macOS arm64's flat walk lacks the shared tail, and the id comes before it.
            let Some(tail) = steps.iter().position(|step| step.at == target) else {
               break;
            };
            next = tail;
         },
         _ => {
            path.push(*step);
            next += 1;
         },
      }
   }
   let ctor = path.iter().position(|step| step.at == steps[at].at)?;
   let regs = crate::locate::regs_of(ix, &path);
   path
      .iter()
      .enumerate()
      .skip(ctor + 1)
      .find_map(|(index, step)| {
         let Op::Call(callee) = step.op else {
            return None;
         };
         if let (Val::Addr(text), Val::Imm(size)) = (
            regs[index][usize::from(value)],
            regs[index][usize::from(len)],
         ) {
            return ix
               .image
               .read(text, usize::try_from(size).ok()?)
               .map(<[u8]>::to_vec);
         }
         match regs[index][usize::from(action)] {
            Val::Imm(number) => action_id(ix, callee, usize::try_from(number).ok()?),
            _ => None,
         }
      })
}

/// What `func`, an action's id function, returns for action `number`: the
/// `&'static str` the case its jump table picks returns. x86 tables hold each
/// case's offset from the table as an `i32`.
fn action_id(ix: &Index<'_>, func: usize, number: usize) -> Option<Vec<u8>> {
   const CASES: usize = 256;
   const LONGEST: u64 = 64;
   if !matches!(ix.isa, Isa::X86_64 { .. }) {
      return None;
   }
   let func = ix.function(func)?;
   let steps = func.steps();
   let table = steps.iter().enumerate().find_map(|(at, step)| {
      let Op::Addr { reg, target } = step.op else {
         return None;
      };
      steps[at + 1..]
         .iter()
         .take(3)
         .any(|step| {
            matches!(step.op, Op::LoadIndexed { base, scale: 4, size: 4, .. } if base == reg)
         })
         .then_some(target)
   })?;
   if number >= CASES {
      return None;
   }
   let mut case = None;
   for index in 0..=number {
      let offset = i32::from_le_bytes(ix.image.read(table + 4 * index, 4)?.try_into().ok()?);
      let target = table.checked_add_signed(isize::try_from(offset).ok()?)?;
      if !(func.start..func.end).contains(&target) {
         return None;
      }
      case = Some(target);
   }
   let mut block = crate::index::op::decode(ix.image, ix.isa, case?, func.end);
   // macOS x86-64 2.0.101557 jumps from each case to a shared `pop rbp; ret`.
   if let Some(jump) = block.iter().take(8).position(|step| matches!(step.op, Op::Jump(_)))
      && !block[..jump].iter().any(|step| step.op == Op::Ret)
      && let Op::Jump(tail) = block[jump].op
      && (func.start..func.end).contains(&tail)
   {
      block.truncate(jump);
      block.extend(crate::index::op::decode(ix.image, ix.isa, tail, func.end));
   }
   let ret = block.iter().take(8).position(|step| step.op == Op::Ret)?;
   let regs = crate::locate::regs_of(ix, &block[..=ret]);
   // A `&str` comes back in the first two return registers.
   let (Val::Addr(text), Val::Imm(size @ 1..=LONGEST)) = (regs[ret][0], regs[ret][2]) else {
      return None;
   };
   ix.image
      .read(text, usize::try_from(size).ok()?)
      .map(<[u8]>::to_vec)
}

/// Whether `func` calls `shim` with `command` in the second argument. A
/// short arm64 shim is inlined into the flattened steps, which then reach
/// its first instruction in place of the call.
fn passes(ix: &Index<'_>, func: &Func<'_>, shim: usize, command: u64) -> bool {
   let Some(arg) = ix.isa.arg(1) else {
      return false;
   };
   let steps = func.flat_steps();
   steps.iter().enumerate().any(|(at, step)| {
      (step.op == Op::Call(shim) || step.at == shim)
         && steps[..at].iter().rev().take(6).find_map(|step| {
            match step.op {
               Op::Imm { reg, value } if reg == arg => Some(value == command),
               _ if step.writes & (1 << arg) != 0 => Some(false),
               _ => None,
            }
         }) == Some(true)
   })
}

/// The 16 bytes the callback compares the pane's type with.
fn pane_type(ix: &Index<'_>, callback: &Func<'_>) -> Found<[u8; 16]> {
   if ix.isa == Isa::Aarch64 {
      return built_type(ix, callback);
   }
   let target = callback
      .steps()
      .iter()
      .find_map(|step| {
         match step.op {
            Op::Global {
               target,
               store: false,
            } => Some(target),
            _ => None,
         }
      })
      .ok_or("pane command callback reads no type")?;
   ix.image
      .read(target, 16)
      .and_then(|bytes| bytes.try_into().ok())
      .ok_or_else(|| "pane type unreadable".to_owned())
}

/// The handler loading the closure vtable whose `call_mut` is `callback`
/// (its `call_once` is a jump to it).
fn handler(ix: &Index<'_>, callback: &Func<'_>) -> Found<usize> {
   const CALL_MUT: usize = 0x20;
   let vtables = ix
      .image
      .pointers_to(callback.start)
      .into_iter()
      .filter_map(|slot| slot.checked_sub(CALL_MUT))
      .filter(|&vtable| {
         ix.image
            .read_usize(vtable + 0x10)
            .is_some_and(|align| align.is_power_of_two() && align <= 16)
      })
      .collect::<Vec<_>>();
   let vtable = match vtables.as_slice() {
      [vtable] => *vtable,
      vtables => return Err(format!("pane command vtables: {vtables:x?}")),
   };
   ix.loaders(vtable..vtable + 1)
      .one("pane command handler")
      .map(|func| func.start)
}

/// The pane type an arm64 callback builds as two `movz` + three `movk`
/// halves, in its own steps or, on 100825, in an outlined stub too long to
/// inline into them. The compare doesn't order them, so the order is the one
/// whose 16 bytes the image also keeps as data.
fn built_type(ix: &Index<'_>, callback: &Func<'_>) -> Found<[u8; 16]> {
   /// The longest stub looked into, 16 instructions.
   const STUB: usize = 0x40;
   let stubs = callback
      .calls()
      .into_iter()
      .filter_map(|callee| ix.function(callee))
      .filter(|stub| stub.size() <= STUB)
      .map(|stub| stub.steps());
   let mut halves = Vec::new();
   for steps in std::iter::once(callback.flat_steps()).chain(stubs) {
      halves.extend(moved_halves(&steps));
   }
   let mut types = Vec::new();
   for &low in &halves {
      for &high in halves.iter().filter(|&&high| high != low) {
         let mut bytes = [0; 16];
         bytes[..8].copy_from_slice(&low.to_le_bytes());
         bytes[8..].copy_from_slice(&high.to_le_bytes());
         if !ix.text(&bytes).is_empty() {
            types.push(bytes);
         }
      }
   }
   types.sort_unstable();
   types.dedup();
   one("pane type", &types)
}

/// The 64-bit values `steps` build with a `movz` and three `movk`s.
fn moved_halves(steps: &[Step]) -> Vec<u64> {
   let mut regs = [(0u64, 0u8); 32];
   let mut halves = Vec::new();
   for step in steps {
      match step.native {
         Native::Arm64(Insn::MovZ {
            rd,
            imm,
            wide: true,
         }) => regs[usize::from(rd)] = (imm, 1),
         Native::Arm64(Insn::MovK {
            rd,
            imm,
            shift,
            wide: true,
         }) => {
            let (value, set) = &mut regs[usize::from(rd)];
            *value = *value & !(0xFFFF << shift) | u64::from(imm) << shift;
            *set += 1;
            if *set == 4 {
               halves.push(*value);
            }
         },
         _ => {
            for (reg, slot) in regs.iter_mut().enumerate() {
               if step.writes & 1 << reg != 0 {
                  *slot = (0, 0);
               }
            }
         },
      }
   }
   halves
}
