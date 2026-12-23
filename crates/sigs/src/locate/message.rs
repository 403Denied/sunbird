//! The chat's message rows: `MessageRow::render`, the body builder it calls,
//! and the fields their arguments keep the message in.

use std::ops::Range;

use phoenix_hook::arm64::Insn;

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
      Value,
      flow,
   },
};

/// Where a row or a message keeps a field the locators read.
const FIELD: Range<isize> = 0x100..0x2000;

/// How far before a `message-content-` load its id argument is formed. The
/// `&message.id` helper on Linux branches between two templates in between.
const ARG_REACH: usize = 32;

/// `MessageRow::render`, and both paths from its row to the message id.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct MessageRow {
   pub func:       usize,
   /// `row + id` holds the row's own copy of the id.
   pub id:         usize,
   /// `row + rc` holds the message's `Rc`.
   pub rc:         usize,
   /// The message inside the `Rc` allocation.
   pub value:      usize,
   /// `message + message_id` holds the id.
   pub message_id: usize,
   /// Whether `func` hands back an `AnyElement`, which the runtime may wrap.
   /// The row's helper, which `func` falls back to when no render is found,
   /// builds the row's own 0x260-byte element in place instead.
   pub any_element: bool,
   pub redraw:      Option<super::gpui::RenderArgs>,
}

/// The one caller of every helper formatting `message-content-{id}`. One
/// helper takes the row, opens with `message = row.rc + value` and formats
/// `&row.id`. The others take the message and format `&message.id`.
pub fn message_row(ix: &Index<'_>) -> Found<MessageRow> {
   const NEEDLE: &[u8] = b"\x10message-content-";
   let templates = ix.text(NEEDLE);
   // Flattened: arm64 ELF builds form the field address inside outlined
   // stubs. From build 101557 another view formats an id copied to its own
   // stack, which no field of a row or message holds.
   let helpers = ix
      .literal(NEEDLE)
      .iter()
      .filter_map(|helper| {
         let steps = helper.flat_steps();
         Some((*helper, formatted(ix, &steps, &templates)?, steps))
      })
      .collect::<Vec<_>>();
   if helpers.len() < 2 {
      return Err(format!(
         "{} message-content helpers format a field",
         helpers.len()
      ));
   }
   let common = helpers
      .iter()
      .map(|(helper, ..)| helper.callers())
      .reduce(|common, parents| common.and(&parents))
      .ok_or("no message-content helper")?;

   let (mut row, mut message, mut inlined) = (None, None, None);
   for (helper, id, steps) in &helpers {
      let id = *id;
      match (rc_deref(ix, steps), row) {
         (Some(path), None) => {
            row = Some((id, path));
            inlined = Some(*helper);
         },
         (Some(_), Some(_)) => return Err("two helpers take the row".to_owned()),
         (None, _) if message.is_some_and(|known| known != id) => {
            return Err("the message helpers format different fields".to_owned());
         },
         (None, _) => message = Some(id),
      }
   }
   let (id, (rc, value)) = row.ok_or("no message-content helper takes the row")?;
   // The render alone loads the visit id template. Build 2383 reaches the
   // helpers only through a function pointer, and 2.0.3 through a closure
   // that becomes their one common caller, so that caller is a fallback.
   let render = ix
      .literal(b"chat-visit-")
      .one("MessageRow::render")
      .or_else(|err| common.one("MessageRow::render").map_err(|_| err));
   let (func, any_element, redraw) = match render {
      Ok(func) => (func.start, true, super::gpui::render_args(ix, &func)),
      // Then only a table of renderers reaches the row's helper.
      Err(err) => {
         let helper = inlined
            .filter(|helper| helper.callers().is_empty() && takes_row(ix, helper, rc))
            .ok_or(err)?;
         (helper.start, false, None)
      },
   };
   Ok(MessageRow {
      func,
      id,
      rc,
      value,
      message_id: message.ok_or("no message-content helper takes the message")?,
      any_element,
      redraw,
   })
}

/// Whether `render` reads `row.rc` straight off the row, its first argument
/// besides the hidden return pointer, as `MessageRow::render` does.
fn takes_row(ix: &Index<'_>, render: &Func<'_>, rc: usize) -> bool {
   const HEAD: usize = 64;
   let (Some(row), Ok(rc)) = (ix.isa.slot_arg(0), isize::try_from(rc)) else {
      return false;
   };
   render.flat_steps().iter().take(HEAD).any(|step| {
      matches!(step.op, Op::Load { base, offset, size: 8, .. } if base == row && offset == rc)
   })
}

/// The stack pointer and the frame pointers the prologue sets from it, like
/// Win64's `lea rbp, [rsp + n]` and arm64's `add x29, sp, #n`.
pub(crate) fn frame(ix: &Index<'_>, steps: &[Step]) -> Vec<Reg> {
   const PROLOGUE: usize = 16;
   let sp = ix.isa.sp();
   let mut regs = vec![sp];
   regs.extend(steps.iter().take(PROLOGUE).filter_map(|step| {
      match step.op {
         Op::Offset { reg, base, .. }
         | Op::Move {
            dst: reg,
            src: base,
         } if base == sp => Some(reg),
         _ => None,
      }
   }));
   regs
}

/// The field whose address is formed last before a load of `templates`.
fn formatted(ix: &Index<'_>, steps: &[Step], templates: &[usize]) -> Option<usize> {
   let frame = frame(ix, steps);
   steps
      .iter()
      .enumerate()
      .filter(|(_, step)| matches!(step.op, Op::Addr { target, .. } if templates.contains(&target)))
      .find_map(|(at, _)| {
         steps[at.saturating_sub(ARG_REACH)..at]
            .iter()
            .rev()
            .find_map(|step| {
               match step.op {
                  Op::Offset { base, offset, .. }
                     if !frame.contains(&base) && FIELD.contains(&offset) =>
                  {
                     usize::try_from(offset).ok()
                  },
                  _ => None,
               }
            })
      })
}

/// `(rc, value)` from a head that loads `row.rc` and takes `value` past the
/// pointer within twelve instructions (arm64 ELF builds put an outlined
/// stub's register moves in between, and Windows arm64 2.0.100825 nine steps
/// spilling its arguments and setting drop flags).
fn rc_deref(ix: &Index<'_>, steps: &[Step]) -> Option<(usize, usize)> {
   const HEAD: usize = 64;
   const NEXT: usize = 12;
   let frame = frame(ix, steps);
   let head = &steps[..steps.len().min(HEAD)];
   head.iter().enumerate().find_map(|(at, step)| {
      let Op::Load {
         reg,
         base,
         offset: rc,
         size: 8,
      } = step.op
      else {
         return None;
      };
      if frame.contains(&base) || !FIELD.contains(&rc) {
         return None;
      }
      // macOS inlines a thunk that loads `[[x0] + rc]`, a field of another
      // object than the row.
      let chased = head[..at]
         .iter()
         .rev()
         .find(|prev| prev.writes & (1 << base) != 0)
         .is_some_and(|prev| matches!(prev.op, Op::Load { .. }));
      if chased {
         return None;
      }
      // Up to the first step that writes `reg` or calls out.
      let mut value = None;
      for next in &head[at + 1..head.len().min(at + 1 + NEXT)] {
         match next.op {
            Op::Offset { base, offset, .. } if base == reg && (1..0x40).contains(&offset) => {
               value = Some(offset);
               break;
            },
            Op::Call(_) | Op::Jump(_) | Op::Ret => break,
            _ if next.writes & (1 << reg) != 0 => break,
            _ => {},
         }
      }
      let value = value?;
      Some((usize::try_from(rc).ok()?, usize::try_from(value).ok()?))
   })
}

/// `build_message_body(&MessageViewData, &mut config, ..)`, and where the
/// message keeps its id and the config its text colors.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct MessageBody {
   pub func:       usize,
   pub message_id: usize,
   /// `&config.row_colors`, a block of `u32` colors.
   pub row_colors: usize,
}

/// The function `render_row` calls that loads the `message-edited-` template.
///
/// Its head loads the id off the first argument, and the colors' address is
/// taken off the second, or a copy of it reloaded from the stack.
pub fn message_body(ix: &Index<'_>, render_row: usize) -> Found<MessageBody> {
   const HEAD: usize = 0x60;
   const BLOCK: usize = 0x100;
   const COLORS: Range<u64> = 0x80..0x400;
   let (message, config) = (
      ix.isa.arg(0).ok_or("no first argument register")?,
      ix.isa.arg(1).ok_or("no second argument register")?,
   );
   let func = body_builder(ix, render_row)?;
   let flat = func.flat_steps();
   // From build 101557 Linux calls the body through a wrapper that packs its
   // arguments, the message first and the config second, into one struct.
   let packed = packed_args(ix, &func, &flat, config, HEAD);
   // Each read is followed from where its register gets the argument.
   let from = |at: usize| {
      let next = flat
         .iter()
         .position(|step| step.at == at)
         .map_or(0, |at| at + 1);
      &flat[next..]
   };
   let (hooked, message_steps, message, config_steps, config) = match packed {
      Some(Packed {
         wrapper,
         message: (message_at, message),
         config: (config_at, config),
      }) => {
         (
            wrapper.start,
            from(message_at),
            message,
            from(config_at),
            config,
         )
      },
      None => (func.start, &flat[..], message, &flat[..], config),
   };
   let head = &message_steps[..message_steps.len().min(HEAD)];

   let mut fields = Vec::new();
   flow::follow(ix.isa, &without_restores(ix.isa, head), message, |step, holds| {
      if let Op::Load {
         base,
         offset,
         size: 8,
         ..
      } = step.op
         && holds(base)
         && (0x100..0x800).contains(&offset)
      {
         fields.push(offset);
      }
   });
   let message_id = body_id(ix, &flat, &fields)?;

   let mut row_colors = None;
   // arm64 101056 steps a copy of the config with `ldr x8, [x11, #0xc0]!` and
   // takes the colors off the stepped copy.
   let mut stepped = [0_isize; 32];
   flow::follow(
      ix.isa,
      &without_restores(ix.isa, &config_steps[..config_steps.len().min(BLOCK)]),
      config,
      |step, holds| {
         if let Op::Offset { base, offset, .. } = step.op
            && row_colors.is_none()
            && holds(base)
         {
            row_colors = u64::try_from(offset + stepped[usize::from(base)])
               .ok()
               .filter(|offset| COLORS.contains(offset))
               .and_then(|offset| usize::try_from(offset).ok());
         }
         for (reg, by) in stepped.iter_mut().enumerate() {
            if step.writes & 1 << reg != 0 {
               *by = 0;
            }
         }
         if let Some((base, by)) = step.writeback
            && holds(base)
         {
            stepped[usize::from(base)] += by;
         }
      },
   );
   Ok(MessageBody {
      func: hooked,
      message_id,
      row_colors: row_colors.ok_or("message body colors not found")?,
   })
}

/// Newer builders read an optional attachment before the id. Prefer the
/// field also addressed when formatting the edited marker, either as a
/// displacement or an immediate added to the saved message pointer.
fn body_id(ix: &Index<'_>, steps: &[Step], fields: &[isize]) -> Found<usize> {
   let templates = ix.text(b"\x0fmessage-edited-");
   let mut named = Vec::new();
   for (at, step) in steps.iter().enumerate() {
      if matches!(step.op, Op::Addr {target, ..} if templates.contains(&target)) {
         for arg in &steps[at.saturating_sub(ARG_REACH)..at] {
            let offset = match arg.op {
               Op::Offset { offset, .. } => offset,
               Op::Imm { value, .. } => isize::try_from(value).unwrap_or_default(),
               _ => continue,
            };
            if fields.contains(&offset) {
               named.push(offset);
            }
         }
      }
   }
   let offset = match fields {
      [] => return Err("message body id load not found".to_owned()),
      [first, ..] if named.is_empty() => *first,
      _ => crate::only(named, "message body id field")?,
   };
   usize::try_from(offset).map_err(|err| err.to_string())
}

/// The loader of the `message-edited-` template that `render_row` calls.
fn body_builder<'ix>(ix: &'ix Index<'_>, render_row: usize) -> Found<Func<'ix>> {
   let called = |func: &Func<'_>| {
      func
         .callers()
         .iter()
         .any(|caller| caller.start == render_row)
   };
   let loaders = ix.literal(b"\x0fmessage-edited-");
   // Build 2383 reaches the builder only through its dispatch table, like the
   // render itself, and 2.0.3 through a wrapper. The builder's helper loads
   // the template too, so the builder is the loader no other loader calls.
   if loaders.iter().any(called) {
      loaders.filter(called).one("message body builder")
   } else {
      // From build 101557 the builder reaches its helper through a
      // function in between.
      const DEPTH: usize = 2;
      let starts = loaders.iter().map(|func| func.start).collect::<Vec<_>>();
      loaders
         .filter(|func| {
            let mut level = func.callers();
            for _ in 0..DEPTH {
               if level.iter().any(|caller| starts.contains(&caller.start)) {
                  return false;
               }
               level = level.callers();
            }
            true
         })
         .one("message body builder")
   }
}

/// A wrapper packing the body's arguments into a struct, and where the body
/// takes each back out, as the step's address and the register it loads.
struct Packed<'ix> {
   wrapper: Func<'ix>,
   message: (usize, Reg),
   config:  (usize, Reg),
}

/// [`Packed`] for `func`, when its one caller packs its arguments.
fn packed_args<'ix>(
   ix: &'ix Index<'_>,
   func: &Func<'ix>,
   flat: &[Step],
   args: Reg,
   head: usize,
) -> Option<Packed<'ix>> {
   let wrapper = func
      .callers()
      .one("")
      .ok()
      .filter(|wrapper| packs_args(ix, wrapper, func.start))?;
   let unpacked = |field: isize| {
      let mut at = None;
      flow::follow(ix.isa, &flat[..flat.len().min(head)], args, |step, holds| {
         if let Op::Load {
            reg,
            base,
            offset,
            size: 8,
         } = step.op
            && at.is_none()
            && offset == field
            && holds(base)
         {
            at = Some((step.at, reg));
         }
      });
      at
   };
   Some(Packed {
      wrapper,
      message: unpacked(0)?,
      config: unpacked(8)?,
   })
}

/// Whether `wrapper` stores its first two arguments 8 bytes apart on its stack
/// and hands their address to `inner` as its second argument.
fn packs_args(ix: &Index<'_>, wrapper: &Func<'_>, inner: usize) -> bool {
   let (Some(first), Some(second)) = (ix.isa.arg(0), ix.isa.arg(1)) else {
      return false;
   };
   let steps = wrapper.flat_steps();
   let regs = crate::locate::regs_of(ix, &steps);
   let stored = |arg: Reg, field: isize| {
      steps.iter().zip(&regs).find_map(|(step, regs)| {
         match step.op {
            Op::Store {
               value: Value::Reg(value),
               base,
               offset,
               size: 8,
            } if value == arg => {
               match regs[usize::from(base)] {
                  flow::Val::Stack(at) => Some(at + offset - field),
                  _ => None,
               }
            },
            _ => None,
         }
      })
   };
   let (Some(start), Some(next)) = (stored(first, 0), stored(second, 8)) else {
      return false;
   };
   start == next
      && steps.iter().zip(&regs).any(|(step, regs)| {
         step.op == Op::Call(inner) && regs[usize::from(second)] == flow::Val::Stack(start)
      })
}

/// The builder of the view [`MessageBody`] draws, and where that view keeps
/// the time text both message headers and the tooltip clone.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct MessageTimes {
   /// `fn(view: sret, row, ..)`, filling the view from the row.
   pub func:       usize,
   /// Integer argument words it reads, the return slot included.
   pub args:       usize,
   /// `view + header`, the calendar text (`Today at 3:04 PM`), a `String`.
   pub header:     usize,
   /// `view + tooltip`, the full date on hover, a `SmolStr`.
   pub tooltip:    usize,
   /// `view + message_id`.
   pub message_id: usize,
}

/// Locates [`MessageTimes`].
///
/// The builder formats `message-content-{id}` for the row, takes the row's
/// message `Rc` and id, stores the id at `view.message_id`, and formats the
/// times in this order: the calendar header, then the full date (style `F`)
/// that its next call turns into a `SmolStr`. Each result lands in a frame
/// slot that is copied into the view at the end, whose third word moves
/// through a general register on every build (the first two through vector
/// registers on x86-64).
pub fn message_times(ix: &Index<'_>, row: &MessageRow, body: &MessageBody) -> Found<MessageTimes> {
   const NEEDLE: &[u8] = b"\x10message-content-";
   let found = ix
      .literal(NEEDLE)
      .iter()
      .filter_map(|func| times(ix, func, row, body))
      .collect::<Vec<_>>();
   let [times] = found.as_slice() else {
      return Err(format!("{} message time builders", found.len()));
   };
   // On arm64 that is the slot and `x0` to `x7`, all the sret thunks carry.
   if times.args > TIME_ARGS {
      return Err(format!(
         "the message time builder at {:#x} reads {} argument words",
         times.func, times.args
      ));
   }
   Ok(*times)
}

/// Argument words a detour of [`MessageTimes::func`] forwards, the slot
/// included.
pub const TIME_ARGS: usize = 9;

struct ViewStores {
   stores:    Vec<(usize, Reg, isize)>,
   stored_id: Option<usize>,
}

/// The 8-byte stores into the returned view, as each step's index, the
/// register stored and the view's offset, plus the unique view offset where
/// `row.id` is stored when dataflow tracks it.
fn view_stores(isa: Isa, steps: &[Step], row: &MessageRow) -> Option<ViewStores> {
   let (mut rc, mut id_loads) = (false, Vec::<(usize, Reg)>::new());
   let mut index = 0;
   flow::follow(isa, steps, isa.slot_arg(0)?, |step, holds| {
      if let Op::Load {
         reg,
         base,
         offset,
         size: 8,
      } = step.op
         && holds(base)
      {
         rc |= usize::try_from(offset) == Ok(row.rc);
         if usize::try_from(offset) == Ok(row.id) {
            id_loads.push((index, reg));
         }
      }
      index += 1;
   });
   if !rc || id_loads.is_empty() {
      return None;
   }
   let mut stores = Vec::<(usize, Reg, isize)>::new();
   let mut index = 0;
   flow::follow(isa, steps, isa.sret(), |step, holds| {
      match step.op {
         Op::Store {
            value: Value::Reg(value),
            base,
            offset,
            size: 8,
         } if holds(base) => stores.push((index, value, offset)),
         Op::StorePair {
            values: [first, second],
            base,
            offset,
            size: 8,
         } if holds(base) => stores.extend([(index, first, offset), (index, second, offset + 8)]),
         _ => {},
      }
      index += 1;
   });
   let mut stored_ids = Vec::<usize>::new();
   for (load_at, load_reg) in id_loads {
      let mut at = load_at + 1;
      flow::follow(isa, &steps[load_at + 1..], load_reg, |_, holds| {
         for &(_, value, offset) in stores.iter().filter(|&&(index, ..)| index == at) {
            if holds(value)
               && let Ok(offset) = usize::try_from(offset)
            {
               stored_ids.push(offset);
            }
         }
         at += 1;
      });
   }
   stored_ids.sort_unstable();
   stored_ids.dedup();
   let stored_id = match stored_ids.as_slice() {
      [only] => Some(*only),
      _ => None,
   };
   Some(ViewStores { stores, stored_id })
}

/// [`MessageTimes`] when `func` is the builder.
fn times(
   ix: &Index<'_>,
   func: &Func<'_>,
   row: &MessageRow,
   body: &MessageBody,
) -> Option<MessageTimes> {
   const FULL: u64 = b'F' as u64;
   const POINTER: isize = 8;
   const THIRD: isize = 0x10;
   let isa = ix.isa;
   // The row comes first, as does the source of the `String` to `SmolStr` call.
   let (first, sret) = (isa.slot_arg(0)?, isa.sret());
   let steps = super::framed_steps(func);

   let ViewStores { stores, stored_id } = view_stores(isa, &steps, row)?;
   let body_id = isize::try_from(body.message_id).ok()?;
   let direct_id = stores.iter().any(|&(_, _, offset)| offset == body_id);
   // Prefer the view offset where `row.id` is actually stored (Windows 2.0.101989
   // moved `MessageView::message_id` off `MessageBody::message_id`), falling back
   // to `body.message_id` only when the builder writes there directly.
   let message_id = stored_id.or_else(|| direct_id.then_some(body.message_id))?;

   // Calls returning into a frame slot, with the slot of the `String` their
   // source argument points at (from 101652 it is that string's own pointer)
   // and whether an argument register holds the style `F`.
   let mut calls = Vec::<(isize, Option<isize>, bool)>::new();
   // Results copied to another frame slot, with the calls made before.
   let mut moved = Vec::<(usize, isize, isize)>::new();
   let mut copied = Vec::<(isize, isize)>::new();
   flow::walk(isa, &steps, |at, step, regs| {
      let slot = |reg: Reg| {
         match regs[usize::from(reg)] {
            flow::Val::Stack(slot) => Some(slot),
            _ => None,
         }
      };
      if flow::calls(step)
         && let Some(out) = slot(sret)
      {
         let full = (0..8)
            .filter_map(|n| isa.arg(n))
            .any(|reg| regs[usize::from(reg)] == flow::Val::Imm(FULL));
         let from = match regs[usize::from(first)] {
            flow::Val::Spilled { slot, bias: 0 } => Some(slot - POINTER),
            _ => slot(first),
         };
         calls.push((out, from, full));
      }
      if let Op::Store {
         value: Value::Reg(value),
         base,
         offset,
         size: 8,
      } = step.op
         && let Some(to) = slot(base)
         && let flow::Val::Spilled {
            slot: from,
            bias: 0,
         } = regs[usize::from(value)]
      {
         moved.push((calls.len(), from - THIRD, to + offset - THIRD));
      }
      for &(_, value, offset) in stores.iter().filter(|&&(index, ..)| index == at) {
         if let flow::Val::Spilled { slot, bias: 0 } = regs[usize::from(value)] {
            copied.push((slot - THIRD, offset - THIRD));
         }
      }
   });
   let field = |slot: isize| {
      let mut fields = copied
         .iter()
         .filter(|&&(from, _)| from == slot)
         .map(|&(_, to)| to);
      let to = fields.next()?;
      fields.all(|other| other == to).then_some(to)
   };
   // From 101652 the tooltip returns into a slot other calls use too and is
   // moved to its own before the next one.
   let result = |call: usize| {
      let (slot, ..) = calls[call];
      moved
         .iter()
         .filter(|&&(after, from, _)| after == call + 1 && from == slot)
         .find_map(|&(.., to)| field(to))
         .or_else(|| field(slot))
   };
   let (header, tooltip) = time_fields(&calls, result, message_id, direct_id)?;
   let registers = (0..16).take_while(|&n| isa.arg(n).is_some()).count();
   Some(MessageTimes {
      func: func.start,
      // arm64 passes the slot in `x8`, past the argument registers.
      args: super::stack_arity(ix, func).unwrap_or(registers) + usize::from(isa == Isa::Aarch64),
      header,
      tooltip,
      message_id,
   })
}

/// Windows 2.0.101989 has two full date conversions and no separate
/// word store at the id field the body builder reads. Require all
/// complete header and tooltip pairs to agree and leave that field clear.
fn time_fields(
   calls: &[(isize, Option<isize>, bool)],
   result: impl Fn(usize) -> Option<isize>,
   message_id: usize,
   direct_id: bool,
) -> Option<(usize, usize)> {
   const WORD: usize = size_of::<u64>();
   let mut full = calls
      .windows(2)
      .enumerate()
      .filter_map(|(i, pair)| (pair[0].2 && pair[1].1 == Some(pair[0].0)).then_some(i));
   let resolve = |i: usize| {
      Some((
         usize::try_from(result(i.checked_sub(1)?)?).ok()?,
         usize::try_from(result(i + 1)?).ok()?,
      ))
   };
   if direct_id {
      return resolve(full.next()?);
   }
   let mut pairs = full.filter_map(resolve);
   let (header, tooltip) = pairs.next()?;
   if !pairs.all(|other| other == (header, tooltip)) {
      return None;
   }
   // Both String and SmolStr occupy three words.
   let mut fields = [(header, 3 * WORD), (tooltip, 3 * WORD), (message_id, WORD)];
   fields.sort_unstable();
   (fields.iter().all(|&(start, _)| start.is_multiple_of(WORD))
      && fields
         .windows(2)
         .all(|pair| pair[1].0 - pair[0].0 >= pair[0].1))
   .then_some((header, tooltip))
}

/// `steps` without the loads and pops that put a register back from the slot
/// the prologue saved it in. macOS 100825 and every 101056 return early before
/// reading the id or taking the colors' address, and their epilogue would
/// otherwise end the copy the body keeps of an argument in a callee-saved
/// register.
fn without_restores(isa: Isa, steps: &[Step]) -> Vec<Step> {
   const PROLOGUE: usize = 16;
   let sp = isa.sp();
   let mut saves = Vec::<(Reg, isize)>::new();
   for step in steps.iter().take(PROLOGUE) {
      match step.op {
         Op::Store {
            value: Value::Reg(reg),
            base,
            offset,
            size: 8,
         } if base == sp => saves.push((reg, offset)),
         Op::StorePair {
            values: [first, second],
            base,
            offset,
            size: 8,
         } if base == sp => saves.extend([(first, offset), (second, offset + 8)]),
         _ => {},
      }
   }
   let restores = |step: &Step| {
      // `push imm; pop reg` lowers to `Op::Imm`, which sets a value.
      if matches!(step.writeback, Some((base, 8)) if base == sp) && matches!(step.op, Op::Other) {
         return true;
      }
      match step.op {
         Op::Load {
            reg,
            base,
            offset,
            size: 8,
         } => base == sp && saves.contains(&(reg, offset)),
         Op::LoadPair {
            regs: [first, second],
            base,
            offset,
            size: 8,
         } => {
            base == sp && saves.contains(&(first, offset)) && saves.contains(&(second, offset + 8))
         },
         _ => false,
      }
   };
   steps
      .iter()
      .filter(|step| !restores(step))
      .copied()
      .collect()
}

/// Where callers enter `serialize`. 100825 serializes with a third argument,
/// a flag its one wrapper computes from the message before tail-jumping in
/// with the other two untouched, so that wrapper takes the two arguments
/// [`MessageWriter::serialize`] is called with.
fn entry(ix: &Index<'_>, serialize: &Func<'_>) -> Found<usize> {
   const WRAPPER: usize = 0x20;
   let (Some(first), Some(second), Some(flag)) = (ix.isa.arg(0), ix.isa.arg(1), ix.isa.arg(2))
   else {
      return Err("no argument registers".to_owned());
   };
   let wrappers = serialize
      .callers()
      .filter(|func| {
         let steps = func.steps();
         let Some((last, body)) = steps.split_last() else {
            return false;
         };
         let writes = body.iter().fold(0_u32, |mask, step| mask | step.writes);
         func.size() <= WRAPPER
            && last.op == Op::Jump(serialize.start)
            && !body.iter().any(flow::calls)
            && writes & 1 << flag != 0
            && writes & (1 << first | 1 << second) == 0
      })
      .iter()
      .map(|func| func.start)
      .collect::<Vec<_>>();
   match wrappers.as_slice() {
      [] => Ok(serialize.start),
      [wrapper] => Ok(*wrapper),
      _ => {
         Err(format!(
            "the Message serializer has {} flag wrappers",
            wrappers.len()
         ))
      },
   }
}

/// `<Message as Serialize>::serialize` into a `serde_json` writer.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct MessageWriter {
   /// `fn(&Message, &mut Serializer<&mut Vec<u8>>) -> Option<Box<Error>>`.
   pub serialize:  usize,
   /// The message's id, the first field it writes.
   pub message_id: usize,
}

/// Locates [`MessageWriter`].
///
/// The serializer is the one function loading `"mention_everyone"` whose
/// first strings are `{` and the `id` key, with `channel_id` and `guild_id`
/// keys and no `kind`. It passes `&message.id` in the fourth argument
/// register beside the `id` key.
pub fn message_writer(ix: &Index<'_>) -> Found<MessageWriter> {
   let mut loaders = ix
      .text(b"mention_everyone")
      .into_iter()
      .flat_map(|hit| ix.flat_loaders(hit..hit + 1))
      .collect::<Vec<_>>();
   loaders.sort_unstable_by_key(|func| func.start);
   loaders.dedup_by_key(|func| func.start);
   let found = loaders
      .iter()
      .filter_map(|func| serializer(ix, func))
      .collect::<Vec<_>>();
   let &[(serialize, message_id)] = found.as_slice() else {
      return Err(format!("{} Message serializers", found.len()));
   };
   Ok(MessageWriter {
      serialize: entry(ix, &ix.func(serialize)?)?,
      message_id,
   })
}

/// `(func, message_id)` when `func` is the serializer.
fn serializer(ix: &Index<'_>, func: &Func<'_>) -> Option<(usize, usize)> {
   let code = func.flat_steps();
   let loads = code
      .iter()
      .enumerate()
      .filter_map(|(at, step)| {
         match (step.op, step.native) {
            (Op::Addr { .. }, Native::Arm64(insn)) if !matches!(insn, Insn::AddImm { .. }) => None,
            (Op::Addr { target, .. }, _) => Some((at, target)),
            _ => None,
         }
      })
      .collect::<Vec<_>>();
   let strings = loads
      .iter()
      .filter_map(|&(at, target)| Some((at, ix.image.read(target, 16)?)))
      .collect::<Vec<_>>();
   let [(_, open), (id_at, id), ..] = strings.as_slice() else {
      return None;
   };
   let has = |key: &[u8]| strings.iter().any(|(_, text)| text.starts_with(key));
   if !(open.starts_with(b"{")
      && id.starts_with(b"id")
      && has(b"channel_id")
      && has(b"guild_id")
      && !has(b"kind"))
   {
      return None;
   }
   let (moved, base) = message_base(ix, &code)?;
   let value = ix.isa.arg(3)?;
   // x86 forms `&message.id` just before the key, arm64 just after.
   let near = code.get(id_at.saturating_sub(6)..(id_at + 6).min(code.len()))?;
   let field = near.iter().find_map(|step| {
      match step.op {
         Op::Offset {
            reg,
            base: from,
            offset,
         } if reg == value && from == base => usize::try_from(offset).ok(),
         _ => None,
      }
   })?;
   Some((func.start, moved.checked_add(field)?))
}

/// The register the serializer keeps `&Message` in and how far it moved it
/// first: arm64 moves its base once (`ldr xT, [xB, #w]!`), x86 copies the
/// first argument (`mov rbx, rdi`).
fn message_base(ix: &Index<'_>, code: &[Step]) -> Option<(usize, Reg)> {
   let message = ix.isa.arg(0)?;
   code.iter().take(16).find_map(|step| {
      match (step.op, step.native) {
         (
            _,
            Native::Arm64(Insn::Writeback {
               rn,
               imm,
               load: true,
               ..
            }),
         ) => Some((usize::try_from(imm).ok()?, rn)),
         (Op::Move { dst, src }, Native::X86(_)) if src == message => Some((0, dst)),
         _ => None,
      }
   })
}

#[cfg(test)]
mod tests {
   use super::time_fields;

   const CALLS: [(isize, Option<isize>, bool); 6] = [
      (0, None, false),
      (1, None, true),
      (2, Some(1), false),
      (3, None, false),
      (4, None, true),
      (5, Some(4), false),
   ];

   #[test]
   fn only_complete_time_pairs_must_agree() {
      let fields = |first| {
         let results = [first, None, Some(32), Some(8), None, Some(32)];
         time_fields(&CALLS, |i| results[i], 0, false)
      };
      assert_eq!(fields(None), Some((8, 32)));
      assert_eq!(fields(Some(8)), Some((8, 32)));
      assert_eq!(fields(Some(56)), None);
   }

   #[test]
   fn direct_id_keeps_the_first_full_date() {
      let results = [Some(8), None, Some(32), Some(56), None, Some(80)];
      assert_eq!(time_fields(&CALLS, |i| results[i], 0, true), Some((8, 32)));
   }

   #[test]
   fn time_fields_cannot_overlap_each_other_or_the_id() {
      let fields = |id, tooltip| {
         let results = [Some(8), None, Some(tooltip)];
         time_fields(&CALLS[..3], |i| results[i], id, false)
      };
      assert_eq!(fields(0, 24), None);
      assert_eq!(fields(16, 32), None);
      assert_eq!(fields(48, 32), None);
      assert_eq!(fields(0, 33), None);
      assert_eq!(fields(56, 32), Some((8, 32)));
   }
}
