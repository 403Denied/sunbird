//! The markup layout as arm64 builds it. `style_at`, `role_color`, `shade`
//! and `apply_hover` return through `x8`, and the outliner moves most of the
//! frame addresses into shared stubs, so these read [`Func::flat_steps`] with
//! the registers each step sees.
//!
//! ```text
//! bl stub (x8 = sp+style); mov x0, x21; mov x1, x19; bl style_at
//! ldp x19, x9, [x21, #links]; ..
//! loop: ldr x10, [x19, #start]; cmp x10, x8; b.hi next
//! ldr x10, [x19, #end]; cmp x28, x10; b.ls found
//! next: add x19, x19, #size; ..
//! ```
//!
//! The layout passes `role_color` a field of a context it keeps in its frame:
//!
//! ```text
//! ldr w2, [sp, #style+color]; bl stub (x8 = sp+rgb)
//! ldr x9, [sp, #cx]; add x0, x9, #cx_offset; mov w1, #1; bl role_color
//! ldr w8, [sp, #rgb]; cbz w8, other; ..; x8 = sp+hover+shade; mov w1, #1; bl shade
//! str wzr, [sp, #hover]; strb wzr, [x25, #flag]
//! ..; add x1, x1, #hover; bl apply_hover
//! ```

use phoenix_hook::arm64::Insn;

use super::{
   ARGS_REACH,
   COLOR_FN_MOST,
   DISCORD_BLUE,
   HOVER_REACH,
   LINKS_REACH,
   Links,
   MENTION_PILL,
   MentionHover,
   MentionStyle,
   ROLE_DOT,
   SITE_REACH,
   STYLE_AT_MOST,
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
      Value,
      flow::{
         self,
         Regs,
         Val,
      },
   },
};

/// Instructions from the kind's test to the subtraction of `plain` (2 on
/// macOS 2.0.101321).
const SUB_REACH: usize = 4;
/// Instructions after `shade` that clear the hover's tag and flag.
const CLEAR_REACH: usize = 4;

pub(super) fn mention_style(ix: &Index<'_>) -> Found<MentionStyle> {
   let tree = tree_layout(ix)?;
   let steps = walked(ix.isa, &tree);
   let tree_arg = ix.isa.arg(0).ok_or("no first argument register")?;
   let mut found = Vec::new();
   for (at, (step, _)) in steps.iter().enumerate() {
      let Some(target) = direct_call(&tree, step) else {
         continue;
      };
      let Some(kind) = ix
         .function(target)
         .and_then(|func| style_at_kind(ix.isa, &func))
      else {
         continue;
      };
      // The tree must outlive the call in a register the call keeps.
      let Some(tree_reg) = moved_into(ix.isa, &steps[at.saturating_sub(ARGS_REACH)..at], tree_arg)
      else {
         continue;
      };
      if let Some(links) = links_after(&steps[at + 1..], tree_reg) {
         found.push((step.at, target, kind, links));
      }
   }
   let (site, style_at, kind, links) = crate::only(found, "markup run style copy")?;
   let ((plain, color), _) = kind_switch(ix, &tree, kind)?;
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

pub(super) fn mention_hover(ix: &Index<'_>, style: &MentionStyle) -> Found<MentionHover> {
   let tree = tree_layout(ix)?;
   let steps = walked(ix.isa, &tree);
   let (_, role_color) = kind_switch(ix, &tree, style.kind)?;
   let slot = ix.isa.slot().ok_or("no return slot register")?;
   // The hooked copy's style, which the detour marks recolored.
   let frames = steps
      .iter()
      .filter(|(step, _)| step.at == style.site)
      .filter_map(|(_, regs)| stack(regs, slot))
      .collect::<Vec<_>>();
   let found = steps
      .iter()
      .enumerate()
      .filter(|(_, (step, _))| direct_call(&tree, step) == Some(role_color))
      .filter_map(|(at, _)| hover_at(ix.isa, &tree, &steps, at, style, &frames, role_color))
      .collect::<Vec<_>>();
   crate::only(found, "markup mention hover")
}

fn tree_layout<'ix>(ix: &'ix Index<'_>) -> Found<Func<'ix>> {
   ix.literal(MENTION_PILL)
      .and(&ix.literal(ROLE_DOT))
      .one("chat markup tree layout")
}

/// Each of `func`'s flat steps with the registers before it.
fn walked(isa: Isa, func: &Func<'_>) -> Vec<(Step, Regs)> {
   let steps = func.flat_steps();
   let mut seen = Vec::with_capacity(steps.len());
   flow::walk(isa, &steps, |_, step, regs| seen.push((*step, *regs)));
   seen
}

/// The target of a `bl` of `func`'s own, whose return address is right after
/// it, unlike a call an outlined stub makes.
fn direct_call(func: &Func<'_>, step: &Step) -> Option<usize> {
   match (step.op, step.native) {
      (Op::Call(target), Native::Arm64(Insn::Bl { .. }))
         if (func.start..func.end).contains(&step.at) =>
      {
         Some(target)
      },
      _ => None,
   }
}

fn stack(regs: &Regs, reg: Reg) -> Option<isize> {
   match regs[usize::from(reg)] {
      Val::Stack(at) => Some(at),
      _ => None,
   }
}

/// The frame offset a load or store at `step` reaches through a base that
/// holds a stack address.
fn frame_access(step: &Step, regs: &Regs) -> Option<isize> {
   let (Op::Load { base, offset, .. } | Op::Store { base, offset, .. }) = step.op else {
      return None;
   };
   stack(regs, base)?.checked_add(offset)
}

/// The kind's offset in the style when `func` is `style_at(tree, offset)`:
/// it reads the tree's runs, copies the run's style into the return slot,
/// and stores `u32::MAX` (no mention) into the slot once, past a run.
fn style_at_kind(isa: Isa, func: &Func<'_>) -> Option<usize> {
   if func.size() > STYLE_AT_MOST {
      return None;
   }
   let slot = isa.slot()?;
   let tree = isa.arg(0)?;
   let mut cleared = Vec::new();
   let mut runs = false;
   let mut copies = false;
   flow::walk(isa, &func.steps(), |_, step, regs| {
      match step.op {
         Op::Store {
            value: Value::Reg(value),
            base,
            offset,
            size: 4,
         } if base == slot && regs[usize::from(value)] == Val::Imm(u64::from(u32::MAX)) => {
            cleared.push(offset);
         },
         Op::LoadPair { base, size: 8, .. } if base == tree => runs = true,
         Op::Move { dst: 0, src } if src == slot => copies = true,
         _ => {},
      }
   });
   let [kind] = cleared[..] else {
      return None;
   };
   (runs && copies)
      .then(|| usize::try_from(kind).ok())
      .flatten()
}

/// The callee-saved register `steps` move into `arg` last.
fn moved_into(isa: Isa, steps: &[(Step, Regs)], arg: Reg) -> Option<Reg> {
   let src = steps.iter().rev().find_map(|(step, _)| {
      match step.op {
         Op::Move { dst, src } if dst == arg => Some(src),
         _ => None,
      }
   })?;
   (isa.caller_saved() & 1 << src == 0 && src < 29).then_some(src)
}

/// The tree's links `Vec` and the range a link holds, from the loop after the
/// copy: the pointer and length loaded as a pair from `tree`, each range word
/// loaded from the cursor and compared, and the cursor stepped by a link.
fn links_after(steps: &[(Step, Regs)], tree: Reg) -> Option<Links> {
   let steps = &steps[..steps.len().min(LINKS_REACH)];
   let (load, cursor, ptr) = steps.iter().enumerate().find_map(|(at, (step, _))| {
      match step.op {
         Op::LoadPair {
            regs: [cursor, _],
            base,
            offset,
            size: 8,
         } if base == tree => Some((at, cursor, offset)),
         _ => None,
      }
   })?;
   if steps[..load]
      .iter()
      .any(|(step, _)| step.writes & 1 << tree != 0)
   {
      return None;
   }
   let range_word = |at: usize| {
      let (step, _) = &steps[at];
      let Op::Load {
         reg,
         base,
         offset,
         size: 8,
      } = step.op
      else {
         return None;
      };
      let next = steps.get(at + 1)?.0.native;
      let Native::Arm64(Insn::CmpReg { rn, rm, .. }) = next else {
         return None;
      };
      (base == cursor && (rn == reg || rm == reg)).then_some(offset)
   };
   let mut compares = (load + 1..steps.len()).filter_map(|at| Some((at, range_word(at)?)));
   let ((_, start), (end_at, end)) = (compares.next()?, compares.next()?);
   if steps[load + 1..end_at]
      .iter()
      .any(|(step, _)| step.writes & 1 << cursor != 0)
   {
      return None;
   }
   let size = steps[end_at..].iter().find_map(|(step, _)| {
      match step.op {
         Op::Offset { reg, base, offset } if reg == cursor && base == cursor => Some(offset),
         _ => None,
      }
   })?;
   let (Ok(ptr), Ok(size), Ok(start), Ok(end)) = (
      usize::try_from(ptr),
      usize::try_from(size),
      usize::try_from(start),
      usize::try_from(end),
   ) else {
      return None;
   };
   let fits = |at: usize| at.checked_add(8).is_some_and(|past| past <= size);
   (fits(start) && fits(end) && start != end).then_some(Links {
      ptr,
      size,
      start,
      end,
   })
}

/// The kind of a mention in the theme's colors, the color's offset and
/// `role_color`, from the markup color function switching on the kind.
fn kind_switch(ix: &Index<'_>, tree: &Func<'_>, kind: usize) -> Found<((u32, usize), usize)> {
   let color_arg = ix.isa.slot_arg(2).ok_or("no third argument register")?;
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
         if let Some(switch) = switch(&func.flat_steps(), kind, color_arg) {
            found.push(switch);
         }
      }
   }
   crate::only(found, "markup mention color switch")
}

/// `ldr wK, [style, #kind]; cmn wK, #1; ..; sub wN, wK, #plain`, then
/// `ldr w2, [style, #color]` reaching a call with the color in place.
fn switch(steps: &[Step], kind: usize, color_arg: Reg) -> Option<((u32, usize), usize)> {
   let none = u64::from(u32::MAX);
   steps.windows(2).enumerate().find_map(|(at, pair)| {
      let Op::Load {
         reg,
         offset,
         size: 4,
         ..
      } = pair[0].op
      else {
         return None;
      };
      if usize::try_from(offset).ok() != Some(kind) || pair[1].op != (Op::Cmp { reg, value: none })
      {
         return None;
      }
      let rest = &steps[at + 2..];
      let (sub_at, plain) = rest
         .iter()
         .take(SUB_REACH)
         .enumerate()
         .find_map(|(i, step)| Some((i, subtracted(step, reg)?)))?;
      let (load_at, color) = rest[sub_at..].iter().enumerate().find_map(|(i, step)| {
         match step.op {
            Op::Load {
               reg,
               offset,
               size: 4,
               ..
            } if reg == color_arg => Some((i, usize::try_from(offset).ok()?)),
            _ => None,
         }
      })?;
      let loaded = &rest[sub_at + load_at + 1..];
      let call = loaded
         .iter()
         .position(|step| matches!(step.op, Op::Call(_)))?;
      if loaded[..call]
         .iter()
         .any(|step| step.writes & 1 << color_arg != 0)
      {
         return None;
      }
      let Op::Call(role_color) = loaded[call].op else {
         return None;
      };
      (color != kind && plain > 0).then_some(((plain, color), role_color))
   })
}

/// The immediate of `sub wN, w<reg>, #imm`, unshifted.
fn subtracted(step: &Step, reg: Reg) -> Option<u32> {
   let Native::Arm64(Insn::Other(word)) = step.native else {
      return None;
   };
   (word & 0xFFC0_0000 == 0x5100_0000 && (word >> 5) & 0x1F == u32::from(reg))
      .then_some((word >> 10) & 0xFFF)
}

/// `shade`, where it writes and the index in `after` past its call, when
/// `after` tests `role_color`'s option at `rgb` for some and then shades its
/// color with `true` into the frame. The flat steps hold `shade`'s own body
/// (it is short enough to read as an outlined stub), so its call is the first
/// callee entered with those arguments.
fn shade_after(
   isa: Isa,
   tree: &Func<'_>,
   after: &[(Step, Regs)],
   rgb: isize,
   role_color: usize,
) -> Option<(usize, isize, usize)> {
   let slot = isa.slot()?;
   let flag = usize::from(isa.slot_arg(1)?);
   let inside = |at: usize| (tree.start..tree.end).contains(&at);
   let callees = tree
      .calls_at()
      .into_iter()
      .map(|(_, target)| target)
      .collect::<std::collections::HashSet<_>>();
   let call = after.iter().position(|(step, regs)| {
      let entered = direct_call(tree, step)
         .or_else(|| (!inside(step.at) && callees.contains(&step.at)).then_some(step.at));
      entered.is_some_and(|callee| callee != role_color)
         && stack(regs, slot).is_some()
         && regs[flag] == Val::Imm(1)
   })?;
   let (step, regs) = &after[call];
   let tested = after[..call].iter().any(|(step, regs)| {
      matches!(step.op, Op::Load { size: 4, .. }) && frame_access(step, regs) == Some(rgb)
   });
   // Past the call, or past the body where the flat steps hold it.
   let end = after[call + 1..]
      .iter()
      .position(|(step, _)| inside(step.at))?
      + call
      + 1;
   tested.then(|| {
      Some((
         direct_call(tree, step).unwrap_or(step.at),
         stack(regs, slot)?,
         end,
      ))
   })?
}

/// The hover around the `role_color` call at `steps[at]`.
fn hover_at(
   isa: Isa,
   tree: &Func<'_>,
   steps: &[(Step, Regs)],
   at: usize,
   style: &MentionStyle,
   frames: &[isize],
   role_color: usize,
) -> Option<MentionHover> {
   let slot = isa.slot()?;
   let arg = |n: usize| isa.slot_arg(n).map(usize::from);
   let (_, regs) = &steps[at];
   let Val::Spilled {
      slot: color_at,
      bias: 0,
   } = regs[arg(2)?]
   else {
      return None;
   };
   let style_at = color_at.checked_sub_unsigned(style.color)?;
   if !frames.contains(&style_at) || regs[arg(1)?] != Val::Imm(1) {
      return None;
   }
   let Val::Spilled {
      slot: cx_at,
      bias: cx_offset,
   } = regs[arg(0)?]
   else {
      return None;
   };
   let after = &steps[at + 1..steps.len().min(at + 1 + HOVER_REACH)];
   let (shade, shade_out, shade_end) =
      shade_after(isa, tree, after, stack(regs, slot)?, role_color)?;
   let cleared = |size: u8| {
      after[shade_end..]
         .iter()
         .take(CLEAR_REACH)
         .find_map(|(step, regs)| {
            match step.op {
               Op::Store {
                  value,
                  size: stored,
                  ..
               } if stored == size && isa.is_zero(value) => frame_access(step, regs),
               _ => None,
            }
         })
   };
   let hover = cleared(4)?;
   let flag = cleared(1)?;
   // The shade and flag lie inside the hover, past its tag.
   if shade_out < hover + 4 || flag <= shade_out + 15 {
      return None;
   }
   let sites = steps[at..]
      .iter()
      .take(SITE_REACH)
      .skip(1)
      .filter_map(|(step, regs)| {
         let target = direct_call(tree, step)?;
         (target != role_color && target != shade && stack(regs, isa.slot_arg(1)?) == Some(hover))
            .then_some(step.at)
      })
      .collect::<Vec<_>>();
   let [site] = sites[..] else {
      return None;
   };
   let blue = steps[at..].iter().take(HOVER_REACH * 2).any(
      |(step, _)| matches!(step.op, Op::Imm { value, .. } if value == u64::from(DISCORD_BLUE)),
   );
   let from = |offset: isize| offset.checked_sub(hover);
   blue
      .then(|| {
         Some(MentionHover {
            site,
            role_color,
            shade,
            style_from: from(style_at)?,
            cx_from: from(cx_at)?,
            cx_offset: usize::try_from(cx_offset).ok()?,
            tag_role: 0,
            tag_blue: 1,
            shade_at: usize::try_from(shade_out - hover).ok()?,
            flag_at: usize::try_from(flag - hover).ok()?,
         })
      })
      .flatten()
}
