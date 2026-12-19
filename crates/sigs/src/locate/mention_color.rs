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
//!
//! The layout then builds the run's hover. A role mention with a dot hovers in
//! a shade of its role's color, and every other mention in a fixed blue
//! (`0x5865f2ff`), whatever its kind:
//!
//! ```text
//! mov r14d, [rbp+style+kind]; cmp r14d, -1; je none; cmp r14d, 1; ja other
//! mov r9d, [rbp+style+color]; mov rdx, [rbp+cx]; mov r8d, 1; call role_color
//! cmp dword [rbp+rgb], 1; jne other; ..
//! lea rcx, [rbp+hover+shade]; ..; mov r8b, 1; call shade
//! and dword [rbp+hover], 0; mov byte [rbp+hover+flag], 0
//! ..; lea r8, [rbp+hover]; call apply_hover
//! ```

mod arm64;

use iced_x86::{
   Instruction,
   InstructionInfoFactory,
   InstructionInfoOptions,
   Mnemonic,
   OpAccess,
   OpKind,
   Register,
};
use phoenix_hook::image::Format;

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
/// Instructions from the hover's call to `role_color` past its shade (14 on
/// Windows 2.0.100825).
const HOVER_REACH: usize = 32;
/// Instructions from the hover's call to `role_color` to the call applying the
/// hover (61 on Windows 2.0.100825).
const SITE_REACH: usize = 128;
/// The blue Discord hovers mentions in, `0xRRGGBBAA`.
const DISCORD_BLUE: u32 = 0x5865_F2FF;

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

/// The hover the chat markup's layout gives a run, which `runtime-desktop`
/// turns from Discord's blue into a shade of a colored mention's color.
#[derive(
   Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub struct MentionHover {
   /// The call applying the hover, `apply_hover(element, built, &hover)`.
   pub site:       usize,
   /// `role_color(out: &mut Option<Hsla>, cx, 1, 0xRRGGBB) -> out`, `None`
   /// when the user turned role colors off. The option's tag is a `u32`
   /// (1 for some), the color right after it.
   pub role_color: usize,
   /// `shade(out: &mut Hsla, color: &Hsla, true) -> out`, the hover shade of a
   /// role's color.
   pub shade:      usize,
   /// The run's style, then the pointer `role_color`'s `cx` is read from,
   /// relative to the hover, all in the layout's frame.
   pub style_from: isize,
   pub cx_from:    isize,
   /// Added to that pointer to make `cx`: arm64 builds pass a field of it.
   pub cx_offset:  usize,
   /// In the hover: its tag, a `u32` (0 for a role's shade, 1 for Discord's
   /// blue), the shade's offset and a flag byte the role path clears.
   pub tag_role:   u32,
   pub tag_blue:   u32,
   pub shade_at:   usize,
   pub flag_at:    usize,
}

/// Whether these locators read `ix`'s build: every x86-64 one, and arm64
/// only as macOS builds it, the one arm64 build they were checked on.
#[must_use]
pub fn reads(ix: &Index<'_>) -> bool {
   ix.isa != Isa::Aarch64 || ix.image.format == Format::MachO
}

/// Locates where the chat markup's layout builds a run's hover.
pub fn mention_hover(ix: &Index<'_>, style: &MentionStyle) -> Found<MentionHover> {
   if !reads(ix) {
      return Err("arm64 Windows and Linux not supported yet".to_owned());
   }
   if ix.isa == Isa::Aarch64 {
      return arm64::mention_hover(ix, style);
   }
   let tree = ix
      .literal(MENTION_PILL)
      .and(&ix.literal(ROLE_DOT))
      .one("chat markup tree layout")?;
   let code = tree
      .x86_code()
      .ok_or("chat markup tree layout does not decode")?;
   let (_, role_color) = kind_switch(ix, &tree, style.kind)?;
   let out_arg = ix.isa.arg(0).ok_or("no first argument register")?;
   // The hooked copy's style, which the detour marks recolored.
   let frames = code
      .iter()
      .enumerate()
      .filter(|(_, insn)| usize::try_from(insn.ip()).ok() == Some(style.site))
      .filter_map(|(at, _)| frame_lea(ix.isa, &code[at.saturating_sub(ARGS_REACH)..at], out_arg))
      .collect::<Vec<_>>();
   let found = code
      .iter()
      .enumerate()
      .filter(|(_, insn)| call_target(insn) == Some(role_color))
      .filter_map(|(at, _)| hover_at(ix, &code, at, style, &frames, role_color))
      .collect::<Vec<_>>();
   crate::only(found, "markup mention hover")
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

/// The near call's target.
fn call_target(insn: &Instruction) -> Option<usize> {
   (insn.mnemonic() == Mnemonic::Call && insn.op0_kind() == OpKind::NearBranch64)
      .then(|| usize::try_from(insn.near_branch_target()).ok())
      .flatten()
}

/// `lea arg, [frame + offset]` as the frame and offset, when it is the last
/// write to `arg` in `code`.
fn frame_lea(isa: Isa, code: &[Instruction], arg: Reg) -> Option<(Register, i64)> {
   let insn = code.iter().rev().find(|insn| clobbers(isa, insn, arg))?;
   (insn.mnemonic() == Mnemonic::Lea
      && insn.memory_index() == Register::None
      && insn.memory_base() != Register::RIP)
      .then(|| {
         (
            insn.memory_base(),
            insn.memory_displacement64().cast_signed(),
         )
      })
}

/// `[frame + offset]` that `code` loads into `arg` last, when that load is the
/// last write to `arg`.
fn frame_load(isa: Isa, code: &[Instruction], arg: Reg) -> Option<(Register, i64)> {
   let insn = code.iter().rev().find(|insn| clobbers(isa, insn, arg))?;
   (insn.mnemonic() == Mnemonic::Mov && insn.op0_kind() == OpKind::Register)
      .then(|| frame_field(insn))
      .flatten()
}

/// `[frame + offset]` of a memory operand without an index.
fn frame_field(insn: &Instruction) -> Option<(Register, i64)> {
   (insn.op_count() > 0
      && (0..insn.op_count()).any(|op| insn.op_kind(op) == OpKind::Memory)
      && insn.memory_index() == Register::None
      && insn.memory_base() != Register::RIP)
      .then(|| {
         (
            insn.memory_base(),
            insn.memory_displacement64().cast_signed(),
         )
      })
}

/// The hover built around the call to `role_color` at `at`, when the call
/// takes the color of the hooked style copy into the frame, the frame checks
/// its result and shades its color into a hover, and one call then applies
/// that hover.
fn hover_at(
   ix: &Index<'_>,
   code: &[Instruction],
   at: usize,
   style: &MentionStyle,
   frames: &[(Register, i64)],
   role_color: usize,
) -> Option<MentionHover> {
   let isa = ix.isa;
   let before = &code[at.saturating_sub(ARGS_REACH)..at];
   let (frame, color_at) = frame_load(isa, before, isa.arg(3)?)?;
   let style_at = color_at - i64::try_from(style.color).ok()?;
   if !frames.contains(&(frame, style_at)) {
      return None;
   }
   let (cx_frame, cx_at) = frame_load(isa, before, isa.arg(1)?)?;
   let (rgb_frame, rgb) = frame_lea(isa, before, isa.arg(0)?)?;
   if cx_frame != frame || rgb_frame != frame {
      return None;
   }
   let after = &code[at + 1..code.len().min(at + 1 + HOVER_REACH)];
   let shade_call = after.iter().position(|insn| call_target(insn).is_some())?;
   let shade = call_target(&after[shade_call])?;
   let args = &after[..shade_call];
   // `role_color`'s option is tested for some and its color read, then
   // shaded with `true` into the frame.
   let tested = args.iter().any(|insn| {
      insn.mnemonic() == Mnemonic::Cmp
         && insn.memory_size().size() == 4
         && frame_field(insn) == Some((frame, rgb))
         && immediate(insn, 1) == Some(1)
   });
   let read = args
      .iter()
      .any(|insn| insn.mnemonic() == Mnemonic::Lea && frame_field(insn) == Some((frame, rgb + 4)));
   let flag_arg = isa.arg(2)?;
   let shaded_true = args
      .iter()
      .rev()
      .find(|insn| clobbers(isa, insn, flag_arg))
      .is_some_and(|insn| immediate(insn, 1) == Some(1));
   let (shade_frame, shade_out) = frame_lea(isa, args, isa.arg(0)?)?;
   if !tested || !read || !shaded_true || shade_frame != frame || shade == role_color {
      return None;
   }
   let rest = &after[shade_call + 1..];
   let cleared = |insn: &Instruction, size: usize| {
      (matches!(insn.mnemonic(), Mnemonic::And | Mnemonic::Mov)
         && insn.op0_kind() == OpKind::Memory
         && insn.memory_size().size() == size
         && immediate(insn, 1) == Some(0))
      .then(|| frame_field(insn))
      .flatten()
      .filter(|(base, _)| *base == frame)
      .map(|(_, offset)| offset)
   };
   let hover = rest.iter().take(4).find_map(|insn| cleared(insn, 4))?;
   let flag = rest.iter().take(4).find_map(|insn| cleared(insn, 1))?;
   // The shade and flag lie inside the hover, past its tag.
   if shade_out < hover + 4 || flag <= shade_out + 15 {
      return None;
   }
   let hover_arg = isa.arg(2)?;
   let sites = code[at..]
      .iter()
      .enumerate()
      .take(SITE_REACH)
      .skip(1)
      .filter_map(|(i, insn)| {
         let target = call_target(insn)?;
         (target != role_color
            && target != shade
            && frame_lea(isa, &code[at + i - 1..at + i], hover_arg) == Some((frame, hover)))
         .then(|| usize::try_from(insn.ip()).ok())
         .flatten()
      })
      .collect::<Vec<_>>();
   let [site] = sites[..] else {
      return None;
   };
   let blue = code[at..]
      .iter()
      .take(HOVER_REACH * 2)
      .any(|insn| immediate(insn, 1) == Some(u64::from(DISCORD_BLUE)));
   let from = |offset: i64| isize::try_from(offset - hover).ok();
   blue
      .then(|| {
         Some(MentionHover {
            site,
            role_color,
            shade,
            style_from: from(style_at)?,
            cx_from: from(cx_at)?,
            cx_offset: 0,
            tag_role: 0,
            tag_blue: 1,
            shade_at: usize::try_from(shade_out - hover).ok()?,
            flag_at: usize::try_from(flag - hover).ok()?,
         })
      })
      .flatten()
}

/// Locates the run style copy in the chat markup's layout and the layout of
/// what it copies.
pub fn mention_style(ix: &Index<'_>) -> Found<MentionStyle> {
   if !reads(ix) {
      return Err("arm64 Windows and Linux not supported yet".to_owned());
   }
   if ix.isa == Isa::Aarch64 {
      return arm64::mention_style(ix);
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
   let ((plain, color), _) = kind_switch(ix, &tree, kind)?;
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

/// The plain mention kind and the color's offset, then `role_color`, from the
/// markup color functions the tree's callees call. Text and background colors
/// switch the same way, so every one found must agree.
fn kind_switch(ix: &Index<'_>, tree: &Func<'_>, kind: usize) -> Found<((u32, usize), usize)> {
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
            .and_then(|code| switch(ix.isa, &code, kind, color_arg))
         {
            found.push(switch);
         }
      }
   }
   crate::only(found, "markup mention color switch")
}

/// `mov r32, [style + kind]; cmp r32, -1; ..; sub r32, plain`, then the first
/// `u32` field loaded into the color argument and the call taking it.
fn switch(
   isa: Isa,
   code: &[Instruction],
   kind: usize,
   color_arg: Reg,
) -> Option<((u32, usize), usize)> {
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
      let (load_at, color) = rest[sub_at..].iter().enumerate().find_map(|(i, insn)| {
         dword_load(insn).and_then(|(to, offset)| (to == color_arg).then_some((i, offset)))
      })?;
      let loaded = &rest[sub_at + load_at + 1..];
      let call = loaded.iter().position(|insn| call_target(insn).is_some())?;
      if loaded[..call]
         .iter()
         .any(|insn| clobbers(isa, insn, color_arg))
      {
         return None;
      }
      let role_color = call_target(&loaded[call])?;
      (color != kind && plain > 0).then_some(((plain, color), role_color))
   })
}
