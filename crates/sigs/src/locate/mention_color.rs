//! The span style chat markup reads for each run of a message's text, which
//! `runtime-desktop` rewrites so a user mention draws in a color the way a
//! role mention with a colored role does.
//!
//! `chat/tree.rs` lays a message's markup out (the one function loading both
//! the `"mention-pill"` and `"role-mention-dot"` ids). For each run it copies
//! the run's style out of the tree with `style_at(out, tree, offset)`, then
//! walks the tree's links `Vec` (mentions, URLs) for the one whose range holds
//! the run:
//!
//! ```text
//! mov rdx, r14; mov r8, rsi; call style_at
//! ..; mov rbx, [r14+links]; imul rcx, [r14+links+8], size
//! loop: ..; cmp [rbx+start], rax; ja next; cmp rsi, [rbx+end]; jbe found
//! ```
//!
//! The markup's text and background colors (`chat/markup/style.rs`) switch on
//! the style's mention kind, a `u32`: `u32::MAX` for no mention, `plain` for a
//! mention in the theme's mention colors, and below `plain` or at `plain + 1`
//! for a role mention, colored from the role's `0xRRGGBB` passed as the
//! fourth argument (kinds below `plain` also draw the role's dot):
//!
//! ```text
//! mov eax, [style+kind]; cmp eax, -1; je none; sub eax, plain
//! ..; mov r9d, [style+color]; ..; mov r8d, 1; call role_color
//! ```

use iced_x86::{
   Instruction,
   InstructionInfoFactory,
   InstructionInfoOptions,
   Mnemonic,
   OpAccess,
   OpKind,
   Register,
};

use crate::{
   Found,
   index::{
      Func,
      Index,
      Isa,
      Reg,
   },
};

/// The id of a mention's pill, which only the markup tree's layout loads.
const MENTION_PILL: &[u8] = b"mention-pill";
/// The id of a role mention's dot, loaded by the same layout.
const ROLE_DOT: &[u8] = b"role-mention-dot";
/// Larger than `style_at`, which is 0x6a bytes on Windows 2.0.100825.
const STYLE_AT_MOST: usize = 0x100;
/// Larger than the color functions switching on the kind (0x157 and 0x193
/// bytes on Windows 2.0.100825).
const COLOR_FN_MOST: usize = 0x400;
/// Instructions after the call to `style_at` that reach the links' loop (34
/// on Windows 2.0.100825).
const LINKS_REACH: usize = 48;
/// Instructions before the call that set up its arguments.
const ARGS_REACH: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MentionStyle {
   /// `style_at(out, tree, offset) -> out`, copying a run's style. Other
   /// markup surfaces share it, so only `site` is hooked.
   pub style_at:   usize,
   /// The layout's call to `style_at` for the run it lays out.
   pub site:       usize,
   /// Offset of the style's mention kind, a `u32`.
   pub kind:       usize,
   /// The kind of a mention in the theme's mention colors.
   pub plain:      u32,
   /// The kind of a mention colored from `color`, without a role's dot.
   pub colored:    u32,
   /// Offset of the style's mention color, `0xRRGGBB` as a `u32`, zero for
   /// none.
   pub color:      usize,
   /// Offset of the tree's links `Vec` pointer, its length the next word.
   pub links:      usize,
   /// Size of one link.
   pub link_size:  usize,
   /// Offsets in a link of its range's start and end, text offsets as words.
   pub link_start: usize,
   pub link_end:   usize,
}

/// Locates the run style copy in the chat markup's layout and the layout of
/// what it copies.
pub fn mention_style(ix: &Index<'_>) -> Found<MentionStyle> {
   if ix.isa == Isa::Aarch64 {
      return Err("arm64 not supported yet".to_owned());
   }
   let tree = ix
      .literal(MENTION_PILL)
      .and(&ix.literal(ROLE_DOT))
      .one("chat markup tree layout")?;
   let code = tree
      .x86_code()
      .ok_or("chat markup tree layout does not decode")?;
   let tree_arg = ix.isa.arg(1).ok_or("no second argument register")?;

   let mut found = Vec::new();
   for (at, insn) in code.iter().enumerate() {
      if insn.mnemonic() != Mnemonic::Call || insn.op0_kind() != OpKind::NearBranch64 {
         continue;
      }
      let Ok(target) = usize::try_from(insn.near_branch_target()) else {
         continue;
      };
      let Some(kind) = ix
         .function(target)
         .and_then(|func| style_at_kind(ix, &func))
      else {
         continue;
      };
      // The tree must outlive the call in a register the call keeps.
      let Some(tree_reg) = moved_into(ix.isa, &code[at.saturating_sub(ARGS_REACH)..at], tree_arg)
         .filter(|&reg| !clobbers(ix.isa, insn, reg))
      else {
         continue;
      };
      let Ok(site) = usize::try_from(insn.ip()) else {
         continue;
      };
      if let Some(links) = links_after(ix.isa, &code[at + 1..], tree_reg) {
         found.push((site, target, kind, links));
      }
   }
   let (site, style_at, kind, links) = crate::only(found, "markup run style copy")?;
   let (plain, color) = kind_switch(ix, &tree, kind)?;
   // `u32::MAX` is no mention, so the kind written for a colored one must stay
   // below it.
   let colored = plain
      .checked_add(1)
      .filter(|&colored| colored != u32::MAX)
      .ok_or("markup mention kinds reach the no-mention kind")?;
   Ok(MentionStyle {
      style_at,
      site,
      kind,
      plain,
      colored,
      color,
      links: links.ptr,
      link_size: links.size,
      link_start: links.start,
      link_end: links.end,
   })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Links {
   ptr:   usize,
   size:  usize,
   start: usize,
   end:   usize,
}

/// `[base + displacement]` of a memory operand without an index, as the
/// base's [`Reg`] and the offset.
fn field(insn: &Instruction) -> Option<(Reg, usize)> {
   if insn.memory_index() != Register::None || insn.memory_base() == Register::RIP {
      return None;
   }
   let base = Reg::try_from(insn.memory_base().full_register().number()).ok()?;
   Some((base, usize::try_from(insn.memory_displacement64()).ok()?))
}

/// Operand `op`'s value when it is an immediate, which `Instruction::immediate`
/// panics on otherwise.
fn immediate(insn: &Instruction, op: u32) -> Option<u64> {
   (op < insn.op_count()
      && matches!(
         insn.op_kind(op),
         OpKind::Immediate8
            | OpKind::Immediate8to32
            | OpKind::Immediate8to64
            | OpKind::Immediate16
            | OpKind::Immediate32
            | OpKind::Immediate32to64
            | OpKind::Immediate64
      ))
   .then(|| insn.immediate(op))
}

fn gpr(register: Register) -> Option<Reg> {
   register
      .is_gpr()
      .then(|| Reg::try_from(register.full_register().number()).ok())
      .flatten()
}

/// The style's kind offset if `func` is `style_at`: a small copy out of an
/// array of the tree (`imul _, [tree + len], size`) that clears the kind to
/// `u32::MAX` (`or dword [out + kind], -1`) when the offset is past the end.
fn style_at_kind(ix: &Index<'_>, func: &Func<'_>) -> Option<usize> {
   if func.size() > STYLE_AT_MOST {
      return None;
   }
   let tree_arg = ix.isa.arg(1)?;
   let code = func.x86_code()?;
   let scales_tree = code.iter().any(|insn| {
      insn.mnemonic() == Mnemonic::Imul
         && insn.op_count() == 3
         && insn.op1_kind() == OpKind::Memory
         && field(insn).is_some_and(|(base, _)| base == tree_arg)
   });
   let copies = code
      .iter()
      .any(|insn| insn.mnemonic() == Mnemonic::Movsb && insn.has_rep_prefix());
   let mut cleared = code.iter().filter(|insn| {
      insn.mnemonic() == Mnemonic::Or
         && insn.op0_kind() == OpKind::Memory
         && insn.memory_size().size() == 4
         && immediate(insn, 1).is_some_and(|value| value & 0xFFFF_FFFF == u64::from(u32::MAX))
   });
   let kind = field(cleared.next()?)?.1;
   (scales_tree && copies && cleared.next().is_none()).then_some(kind)
}

/// The register `code` moves into `arg` last, which the call then takes, when
/// that move is the last write to `arg`.
fn moved_into(isa: Isa, code: &[Instruction], arg: Reg) -> Option<Reg> {
   let insn = code.iter().rev().find(|insn| clobbers(isa, insn, arg))?;
   (insn.mnemonic() == Mnemonic::Mov
      && insn.op0_kind() == OpKind::Register
      && insn.op0_register().is_gpr64()
      && insn.op1_kind() == OpKind::Register)
      .then(|| gpr(insn.op1_register()))
      .flatten()
}

/// Whether `insn` may change `reg`: any write to it, and a call to a
/// caller-saved one.
fn clobbers(isa: Isa, insn: &Instruction, reg: Reg) -> bool {
   if insn.mnemonic() == Mnemonic::Call {
      return isa.caller_saved() & 1 << reg != 0;
   }
   InstructionInfoFactory::new()
      .info_options(insn, InstructionInfoOptions::NO_MEMORY_USAGE)
      .used_registers()
      .iter()
      .any(|used| {
         matches!(
            used.access(),
            OpAccess::Write | OpAccess::CondWrite | OpAccess::ReadWrite | OpAccess::ReadCondWrite
         ) && gpr(used.register()) == Some(reg)
      })
}

/// The links `Vec` of the tree in `tree`, read right after the call: its
/// pointer loaded into a cursor, its length scaled by the link size, then the
/// cursor's range compared with the run's.
fn links_after(isa: Isa, code: &[Instruction], tree: Reg) -> Option<Links> {
   let code = &code[..code.len().min(LINKS_REACH)];
   let (at, len, size) = code.iter().enumerate().find_map(|(at, insn)| {
      let (base, offset) = field(insn)?;
      (insn.mnemonic() == Mnemonic::Imul
         && insn.op_count() == 3
         && insn.op1_kind() == OpKind::Memory
         && base == tree)
         .then(|| Some((at, offset, usize::try_from(immediate(insn, 2)?).ok()?)))
         .flatten()
   })?;
   let ptr = len.checked_sub(8)?;
   if code[..at].iter().any(|insn| clobbers(isa, insn, tree)) {
      return None;
   }
   let (load, cursor) = code[..at].iter().enumerate().find_map(|(i, insn)| {
      (insn.mnemonic() == Mnemonic::Mov
         && insn.op0_kind() == OpKind::Register
         && insn.op0_register().is_gpr64()
         && insn.op1_kind() == OpKind::Memory
         && field(insn) == Some((tree, ptr)))
      .then(|| Some((i, gpr(insn.op0_register())?)))
      .flatten()
   })?;
   let mut compares = code.iter().enumerate().skip(at).filter(|(_, insn)| {
      insn.mnemonic() == Mnemonic::Cmp && field(insn).is_some_and(|(base, _)| base == cursor)
   });
   let ((start_at, start), (end_at, end)) = (compares.next()?, compares.next()?);
   // The cursor still holds the links' pointer at the first compare and the
   // same link at the second.
   if code[load + 1..end_at]
      .iter()
      .any(|insn| clobbers(isa, insn, cursor))
      || start_at > end_at
   {
      return None;
   }
   // `cmp [cursor + start], run_start` then `cmp run_end, [cursor + end]`,
   // each a full word of the link.
   if start.op0_kind() != OpKind::Memory
      || end.op1_kind() != OpKind::Memory
      || start.memory_size().size() != 8
      || end.memory_size().size() != 8
   {
      return None;
   }
   let (start, end) = (field(start)?.1, field(end)?.1);
   // A negative displacement reads as a huge offset, so the sums are checked.
   let fits = |at: usize| at.checked_add(8).is_some_and(|past| past <= size);
   (fits(start) && fits(end) && start != end).then_some(Links {
      ptr,
      size,
      start,
      end,
   })
}

/// The plain mention kind and the color's offset, from the markup color
/// functions the tree's callees call. Text and background colors switch the
/// same way, so every one found must agree.
fn kind_switch(ix: &Index<'_>, tree: &Func<'_>, kind: usize) -> Found<(u32, usize)> {
   let color_arg = ix.isa.arg(3).ok_or("no fourth argument register")?;
   let mut seen = std::collections::HashSet::new();
   let mut found = Vec::new();
   for callee in tree.calls() {
      let Some(callee) = ix.function(callee) else {
         continue;
      };
      for inner in callee.calls() {
         if !seen.insert(inner) {
            continue;
         }
         let Some(func) = ix
            .function(inner)
            .filter(|func| func.size() <= COLOR_FN_MOST)
         else {
            continue;
         };
         if let Some(switch) = func
            .x86_code()
            .and_then(|code| switch(&code, kind, color_arg))
         {
            found.push(switch);
         }
      }
   }
   crate::only(found, "markup mention color switch")
}

/// `mov r32, [style + kind]; cmp r32, -1; ..; sub r32, plain`, then the first
/// `u32` field loaded into the color argument.
fn switch(code: &[Instruction], kind: usize, color_arg: Reg) -> Option<(u32, usize)> {
   let dword_load = |insn: &Instruction| {
      (insn.mnemonic() == Mnemonic::Mov
         && insn.op0_kind() == OpKind::Register
         && insn.op0_register().is_gpr32()
         && insn.op1_kind() == OpKind::Memory)
         .then(|| Some((gpr(insn.op0_register())?, field(insn)?.1)))
         .flatten()
   };
   code.windows(2).enumerate().find_map(|(at, pair)| {
      let (reg, offset) = dword_load(&pair[0])?;
      let none = pair[1].mnemonic() == Mnemonic::Cmp
         && pair[1].op0_kind() == OpKind::Register
         && gpr(pair[1].op0_register()) == Some(reg)
         && immediate(&pair[1], 1).is_some_and(|value| value & 0xFFFF_FFFF == u64::from(u32::MAX));
      if offset != kind || !none {
         return None;
      }
      let rest = &code[at + 2..];
      let (sub_at, plain) = rest.iter().take(4).enumerate().find_map(|(i, insn)| {
         (insn.mnemonic() == Mnemonic::Sub
            && insn.op0_kind() == OpKind::Register
            && gpr(insn.op0_register()) == Some(reg))
         .then(|| Some((i, u32::try_from(immediate(insn, 1)?).ok()?)))
         .flatten()
      })?;
      let color = rest[sub_at..].iter().find_map(|insn| {
         dword_load(insn).and_then(|(to, offset)| (to == color_arg).then_some(offset))
      })?;
      (color != kind && plain > 0).then_some((plain, color))
   })
}
