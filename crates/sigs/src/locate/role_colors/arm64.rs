//! The names without a role color as macOS builds draw them.
//!
//! The current build inlines the lookup of a text position's style into the
//! chat layout and most painters, so mentions are told from the markup itself,
//! which every one of them takes first. The outliner moves argument setup into
//! shared stubs, so these read [`Func::flat_steps`] with the registers each
//! step sees.

use phoenix_hook::arm64::Insn;

use super::{
   DialogName,
   ID_NUMBER,
   PUSH_REACH,
   STYLE_AT_SIZE,
   VoiceName,
   callees,
};
use crate::{
   Found,
   index::{
      Func,
      Index,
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
   locate::{
      arg_offset,
      entry_hookable,
      framed_steps,
      regs_of,
      seeded_steps,
   },
   only,
};

/// The most a painter's choice of a mention's color spans.
const COLOR_SIZE: usize = 0x200;
/// How many instructions before a call its arguments are set up in.
const ARGS_REACH: usize = 12;

/// Where markup keeps the styles and links of its text.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct MentionRuns {
   /// The chat layout and the painters, which all take `&Markup` first.
   pub readers: Vec<usize>,
   /// Where markup keeps its runs' pointer, with their count 8 bytes on.
   pub runs:    isize,
   /// The size of a run, which opens with the length of its text.
   pub run:     usize,
   /// Where a run keeps its style's mention tag: -1 for none, 2 for a plain
   /// one, and 0 for one in a role's color.
   pub tag:     isize,
   /// Where a run keeps that color, `0xRRGGBB`.
   pub color:   isize,
   /// Where markup keeps its links' pointer, with their count 8 bytes on.
   pub links:   isize,
   /// The size of a link, which opens with the range of text it covers.
   pub link:    usize,
   /// Where a link keeps its kind, with a user's id 8 bytes on.
   pub kind:    isize,
   /// The kind of a user mention.
   pub user:    u64,
}

/// [`MentionRuns`], from the painters, the style lookup some of them still
/// call and the builder of the markup.
pub fn mention_runs(ix: &Index<'_>) -> Found<MentionRuns> {
   let layout = ix
      .literal(b"mention-pill")
      .and(&ix.literal(b"role-mention-dot"))
      .one("the chat layout")?;
   let painters = ix
      .source("chat-timeline-view/src/text.rs")
      .iter()
      .copied()
      .collect::<Vec<_>>();
   let called = callees(ix, &painters);
   let (runs, run, style) = only(
      called
         .iter()
         .filter_map(|func| run_list(ix, func))
         .collect(),
      "the runs of markup",
   )?;
   let builder = ix
      .literal(b"unknown-game")
      .and(&ix.literal(b"@everyone"))
      .one("the markup builder")?;
   let (push, tag, user) = user_link(ix, &builder)?;
   let (links, link, kind) =
      link_list(ix, &ix.func(push)?).ok_or("the link push does not append a range and its link")?;
   let color = only(
      callees(ix, &called)
         .iter()
         .chain(&called)
         .filter_map(|func| role_color(ix, func, tag))
         .collect(),
      "a mention's role color",
   )?;
   if !reads_markup(ix, &layout, runs) {
      return Err("the chat layout reads no runs of its first argument".to_owned());
   }
   let readers = std::iter::once(&layout)
      .chain(painters.iter().filter(|func| reads_markup(ix, func, runs)))
      .map(|func| func.start)
      .collect::<Vec<_>>();
   for &reader in &readers {
      entry_hookable(ix, reader)?;
   }
   Ok(MentionRuns {
      readers,
      runs,
      run,
      tag: style + tag,
      color: style + color,
      links,
      link,
      kind,
      user,
   })
}

/// Whether `func` loads the pointer at `runs` in its first argument.
fn reads_markup(ix: &Index<'_>, func: &Func<'_>, runs: isize) -> bool {
   let mut reads = false;
   flow::follow(ix.isa, &framed_steps(func), 0, |step, holds| {
      reads |= matches!(
         step.op,
         Op::Load { base, offset, size: 8, .. } | Op::LoadPair { base, offset, size: 8, .. }
            if offset == runs && holds(base)
      );
   });
   reads
}

/// `(runs, run, style)` when `func` is the lookup of a position's style in its
/// first argument: a short loop that keeps its cursor at a run's style, reads
/// the length before it and steps by a run.
fn run_list(ix: &Index<'_>, func: &Func<'_>) -> Option<(isize, usize, isize)> {
   if func.size() > STYLE_AT_SIZE || func.calls().len() > 1 {
      return None;
   }
   let steps = seeded_steps(ix, func.flat_steps(), &[(0, 0)]);
   let regs = regs_of(ix, &steps);
   let (cursor, run) = steps.iter().find_map(|step| {
      match step.op {
         Op::Offset { reg, base, offset } if reg == base && offset > 0x20 => {
            Some((reg, usize::try_from(offset).ok()?))
         },
         _ => None,
      }
   })?;
   let style = steps.iter().find_map(|step| {
      match step.op {
         Op::Load {
            base,
            offset,
            size: 8,
            ..
         } if base == cursor && offset < 0 => Some(-offset),
         _ => None,
      }
   })?;
   let runs = steps
      .iter()
      .zip(&regs)
      .filter_map(|(step, regs)| {
         let (Op::Load {
            base,
            offset,
            size: 8,
            ..
         }
         | Op::LoadPair {
            base,
            offset,
            size: 8,
            ..
         }) = step.op
         else {
            return None;
         };
         Some(arg_offset(regs[usize::from(base)])? + offset)
      })
      .min()?;
   Some((runs, run, style))
}

/// Where a style keeps a role's color, when `func` picks the color of text by
/// the mention at `tag`: none is -1, the ones below 2 share an arm, and that
/// arm hands the color to the palette third.
fn role_color(ix: &Index<'_>, func: &Func<'_>, tag: isize) -> Option<isize> {
   /// How many instructions past the first test 2 is subtracted.
   const SUBTRACT: usize = 6;
   if func.size() > COLOR_SIZE {
      return None;
   }
   let color = ix.isa.slot_arg(2)?;
   let steps = func.flat_steps();
   let (at, style, reg) = steps.windows(2).enumerate().find_map(|(at, pair)| {
      match (pair[0].op, pair[1].op) {
         (
            Op::Load {
               reg,
               base,
               offset,
               size: 4,
            },
            Op::Cmp { reg: tested, value },
         ) if offset == tag && reg == tested && value == u64::from(u32::MAX) => {
            Some((at, base, reg))
         },
         _ => None,
      }
   })?;
   steps[at..]
      .iter()
      .take(SUBTRACT)
      .find(|step| subtracts(step, reg, 2))?;
   steps[at..]
      .iter()
      .take_while(|step| !flow::calls(step))
      .find_map(|step| {
         match step.op {
            Op::Load {
               reg,
               base,
               offset,
               size: 4,
            } if reg == color && base == style => Some(offset),
            _ => None,
         }
      })
}

/// Whether `step` is `sub wN, w<reg>, #imm`.
fn subtracts(step: &Step, reg: Reg, imm: u32) -> bool {
   matches!(
      step.native,
      Native::Arm64(Insn::Other(word))
         if word & 0xFFFF_FFE0 == 0x5100_0000 | imm << 10 | u32::from(reg) << 5
   )
}

/// `(address, size, value)` of each word `step` stores into the frame.
fn stores(step: &Step, regs: &Regs) -> Vec<(isize, u8, Val)> {
   let of = |reg: Reg| {
      // `xzr` shares its number with `sp`.
      if reg == 31 {
         Val::Imm(0)
      } else {
         regs[usize::from(reg)]
      }
   };
   match step.op {
      Op::Store {
         value: Value::Reg(value),
         base,
         offset,
         size,
      } => {
         match regs[usize::from(base)] {
            Val::Stack(at) => vec![(at + offset, size, of(value))],
            _ => Vec::new(),
         }
      },
      Op::StorePair {
         values: [first, second],
         base,
         offset,
         size,
      } => {
         match regs[usize::from(base)] {
            Val::Stack(at) => {
               vec![
                  (at + offset, size, of(first)),
                  (at + offset + isize::from(size), size, of(second)),
               ]
            },
            _ => Vec::new(),
         }
      },
      _ => Vec::new(),
   }
}

/// What `steps[from..to]` last store at `at` in the frame, `size` bytes wide.
fn stored(
   steps: &[Step],
   regs: &[Regs],
   from: usize,
   to: usize,
   at: isize,
   size: u8,
) -> Option<Val> {
   (from..to).rev().find_map(|i| {
      stores(&steps[i], &regs[i])
         .into_iter()
         .find(|&(slot, wide, _)| slot == at && wide == size)
         .map(|(.., value)| value)
   })
}

/// Whether `step` calls a leaf, such as the outlined copy of a style's flags
/// that is too long for [`Func::flat_steps`] to inline.
fn fills_frame(ix: &Index<'_>, step: &Step) -> bool {
   const LONGEST: usize = 0xC0;
   matches!(step.op, Op::Call(target) if ix
      .function(target)
      .is_some_and(|func| func.size() <= LONGEST && !func.steps().iter().any(flow::calls)))
}

/// `(push, tag, kind)` of the builder's user mentions: a style with a plain
/// mention's tag, pushed with a link that is a kind followed by an id. The
/// other plain mentions' links keep a constant or a string there, or look a
/// name up before the push.
fn user_link(ix: &Index<'_>, builder: &Func<'_>) -> Found<(usize, isize, u64)> {
   const PLAIN: Val = Val::Imm(2);
   let steps = framed_steps(builder);
   let regs = regs_of(ix, &steps);
   let mut found = Vec::new();
   for at in 0..steps.len() {
      let Some(&(slot, ..)) = stores(&steps[at], &regs[at])
         .iter()
         .find(|&&(_, size, value)| size == 4 && value == PLAIN)
      else {
         continue;
      };
      let Some(call) = (at..steps.len().min(at + PUSH_REACH))
         .find(|&i| flow::calls(&steps[i]) && !fills_frame(ix, &steps[i]))
      else {
         continue;
      };
      // The text's pointer and length come between the list and these.
      let (Some(push), Val::Stack(style), Val::Stack(link)) =
         (builder.callee(&steps[call]), regs[call][3], regs[call][4])
      else {
         continue;
      };
      let word = |offset: isize| {
         stored(
            &steps,
            &regs,
            at.saturating_sub(ARGS_REACH),
            call,
            link + offset,
            8,
         )
      };
      if let (Some(Val::Imm(kind)), Some(id)) = (word(0), word(8))
         && !matches!(id, Val::Imm(_))
         && slot > style
      {
         found.push((push, slot - style, kind));
      }
   }
   only(found, "the builder's user mention")
}

/// `(links, link, kind)` from the push of a link: the list's pointer field,
/// the record's size, and the link's place after the range in it.
fn link_list(ix: &Index<'_>, push: &Func<'_>) -> Option<(isize, usize, isize)> {
   let steps = seeded_steps(ix, push.flat_steps(), &[(0, 0)]);
   let regs = regs_of(ix, &steps);
   let field = |at: usize, base: Reg, offset: isize| {
      arg_offset(regs[at][usize::from(base)]).map(|field| field + offset)
   };
   // The count goes up last.
   let count = (0..steps.len()).rev().find_map(|at| {
      match steps[at].op {
         Op::Store {
            base,
            offset,
            size: 8,
            ..
         } => field(at, base, offset),
         _ => None,
      }
   })?;
   let links = count - 8;
   let loaded = (0..steps.len()).find(|&at| {
      matches!(steps[at].op, Op::Load { base, offset, size: 8, .. } if field(at, base, offset) == Some(links))
   })?;
   let link = steps[loaded..].iter().find_map(|step| {
      match step.op {
         Op::Imm { value, .. } => usize::try_from(value).ok(),
         _ => None,
      }
   })?;
   // The record is the range and then the link, copied in from the fifth
   // argument.
   let range = steps[..loaded].iter().rev().find_map(|step| {
      match step.op {
         Op::StorePair {
            base,
            offset,
            size: 8,
            ..
         } if base == ix.isa.sp() => Some(offset),
         _ => None,
      }
   })?;
   let copied = steps[..loaded].iter().find_map(|step| {
      match step.op {
         Op::VecStorePair {
            base,
            offset,
            size: 16,
            ..
         } if base == ix.isa.sp() => Some(offset),
         _ => None,
      }
   })?;
   (link >= 0x20 && copied == range + 0x10).then_some((links, link, copied - range))
}

/// [`VoiceName`], from the row's call that picks the color of the box around
/// the name and the element ID and person it makes after it. Its slots are
/// offsets from the `&State` that call takes.
pub fn voice_name(ix: &Index<'_>) -> Found<VoiceName> {
   const NAME: &[u8] = b"voice-user-name-leaf";
   /// How far past the pick the row hands the person on.
   const PERSON_REACH: usize = 120;
   let mut found = Vec::new();
   // A newer build draws the name in a second row, which picks no color.
   for row in ix.literal(NAME).iter() {
      let steps = framed_steps(row);
      let regs = regs_of(ix, &steps);
      for call in 0..steps.len() {
         let Some(callee) = row
            .callee(&steps[call])
            .filter(|&callee| picks_color(ix, callee))
         else {
            continue;
         };
         let Val::Stack(state) = regs[call][1] else {
            continue;
         };
         let from = call.saturating_sub(ARGS_REACH * 2);
         let (Some(Val::Stack(_)), Some(Val::Stack(color))) = (
            stored(&steps, &regs, from, call, state, 8),
            stored(&steps, &regs, from, call, state + 8, 8),
         ) else {
            continue;
         };
         let to = steps.len().min(call + PERSON_REACH);
         let Some((server, guild)) = person(&steps, &regs, call + 1, to, color) else {
            continue;
         };
         let Some(user) = id_number(ix, &steps, &regs, NAME, call + 1, to) else {
            continue;
         };
         found.push((
            steps[call].at,
            callee,
            [color, server, guild, user].map(|slot| slot - state),
         ));
      }
   }
   let (site, callee, [color, server, guild, user]) =
      only(found, "the box of the voice user's name")?;
   hookable_call(ix, site, callee)?;
   Ok(VoiceName {
      site,
      color,
      server,
      guild,
      user,
   })
}

/// Whether `func` tests the bool its state first points at.
fn picks_color(ix: &Index<'_>, func: usize) -> bool {
   /// How far in it does so.
   const HEAD: usize = 24;
   let Ok(func) = ix.func(func) else {
      return false;
   };
   let steps = seeded_steps(ix, func.flat_steps(), &[(1, 0)]);
   steps
      .iter()
      .zip(&regs_of(ix, &steps))
      .take(HEAD)
      .zip(steps.iter().skip(1))
      .any(|((step, regs), next)| {
         matches!(
            (step.op, next.op),
            (
               Op::Load { reg, base, offset, size: 8 },
               Op::Load { base: tested, offset: 0, size: 1, .. },
            ) if tested == reg
               && arg_offset(regs[usize::from(base)]).map(|at| at + offset) == Some(0)
         )
      })
}

/// The slots of the server's tag and id in the person that the first call in
/// `steps[from..to]` with `color` in its fourth argument takes there.
fn person(
   steps: &[Step],
   regs: &[Regs],
   from: usize,
   to: usize,
   color: isize,
) -> Option<(isize, isize)> {
   (from..to)
      .filter(|&at| flow::calls(&steps[at]))
      .find_map(|call| {
         let Val::Stack(person) = regs[call][3] else {
            return None;
         };
         let slot = |at: isize| {
            match stored(steps, regs, from, call, person + at, 8) {
               Some(Val::Spilled { slot, bias: 0 }) => Some(slot),
               _ => None,
            }
         };
         let colored = (from..call).any(|at| {
            stores(&steps[at], &regs[at])
               .iter()
               .any(|&(at, size, value)| {
                  at > person
                     && size == 4
                     && value
                        == Val::Spilled {
                           slot: color,
                           bias: 0,
                        }
               })
         });
         colored.then(|| Some((slot(0)?, slot(8)?)))?
      })
}

/// The slot of the number in the element ID named `name` that
/// `steps[from..to]` make.
fn id_number(
   ix: &Index<'_>,
   steps: &[Step],
   regs: &[Regs],
   name: &[u8],
   from: usize,
   to: usize,
) -> Option<isize> {
   let id = (from..to).find_map(|at| {
      stores(&steps[at], &regs[at])
         .into_iter()
         .find_map(|(slot, _, value)| {
            matches!(value, Val::Addr(text) if ix.image.read(text, name.len()) == Some(name))
               .then_some(slot)
         })
   })?;
   (from..to).find_map(|at| {
      stores(&steps[at], &regs[at])
         .into_iter()
         .find_map(|(slot, _, value)| {
            match value {
               Val::Spilled {
                  slot: number,
                  bias: 0,
               } if slot == id + ID_NUMBER => Some(number),
               _ => None,
            }
         })
   })
}

/// The voter row's call for the avatar of a server's member, which it makes
/// before it falls back to the one both dialogs share. It takes the same
/// server, and the user's id itself where the other takes the person.
pub fn member_avatar(ix: &Index<'_>, row: &Func<'_>, shared: &DialogName) -> Found<DialogName> {
   let user = shared.user.ok_or("the dialogs share no person")?;
   let steps = row.flat_steps();
   let fallback = steps
      .iter()
      .position(|step| step.at == shared.avatar && flow::calls(step))
      .ok_or("the voter row's avatar call moved")?;
   let mut sources = [0; 3];
   for (arg, source) in (0..).zip(&mut sources) {
      *source = steps[fallback.saturating_sub(ARGS_REACH)..fallback]
         .iter()
         .rev()
         .find(|step| step.writes >> arg & 1 == 1)
         .and_then(|step| {
            match step.op {
               Op::Move { src, .. } => Some(src),
               _ => None,
            }
         })
         .ok_or("the voter's avatar call takes other arguments")?;
   }
   // Whether the call takes the user's id out of the fallback's person, and
   // the same server.
   let same_voter = |call: usize| {
      sources.iter().enumerate().all(|(arg, &source)| {
         let Some(set) = steps[..call]
            .iter()
            .rposition(|step| step.writes >> source & 1 == 1)
         else {
            return false;
         };
         let mut marked = steps[..=set].to_vec();
         marked.extend(seeded_steps(ix, steps[set + 1..].to_vec(), &[(source, 0)]));
         // The mark sits at `set + 1`, ahead of both calls.
         let regs = regs_of(ix, &marked);
         let mark = regs[set + 2][usize::from(source)];
         let Val::Stack(at) = mark else {
            return false;
         };
         let passed = if arg == 0 {
            Val::Spilled {
               slot: at + user,
               bias: 0,
            }
         } else {
            mark
         };
         regs[call + 1][arg] == passed && regs[fallback + 1][arg] == mark
      })
   };
   let calls = (0..fallback)
      .filter(|&call| {
         matches!(steps[call].op, Op::Call(_)) && loads_id(&steps[..call]) && same_voter(call)
      })
      .filter_map(|call| Some((steps[call].at, row.callee(&steps[call])?)))
      .collect();
   let (avatar, callee) = only(calls, "the voter's server avatar")?;
   hookable_call(ix, avatar, callee)?;
   Ok(DialogName {
      avatar,
      user: None,
      ..*shared
   })
}

/// Whether the first argument after `steps` is a whole user id out of memory.
/// [`Val`] does not tell how much of it a load or a move carries.
fn loads_id(steps: &[Step]) -> bool {
   let mut reg = 0;
   for step in steps.iter().rev() {
      if step.writes >> reg & 1 == 0 {
         continue;
      }
      match step.op {
         Op::Move { .. }
            if matches!(step.native, Native::Arm64(Insn::MovReg { wide: false, .. })) =>
         {
            return false;
         },
         Op::Move { src, .. } => reg = src,
         op => return matches!(op, Op::Load { size: 8, .. } | Op::LoadPair { size: 8, .. }),
      }
   }
   false
}

/// Whether the `bl` at `site` reaches `callee` itself, whose entry a hook of
/// that one call goes through.
pub fn hookable_call(ix: &Index<'_>, site: usize, callee: usize) -> Found<()> {
   let direct = ix.function(site).is_some_and(|func| {
      func
         .steps()
         .iter()
         .any(|step| step.at == site && step.op == Op::Call(callee))
   });
   if !direct {
      return Err(format!("the call at {site:#x} goes through a shared stub"));
   }
   entry_hookable(ix, callee)
}

#[cfg(test)]
mod tests {
   use super::*;
   use crate::index::{
      Isa,
      test_image::{
         BASE,
         macho,
      },
   };

   #[test]
   fn voter_avatar_takes_the_fallbacks_person() {
      const NOP: u32 = 0xD503_201F;
      /// Where the row calls for each avatar.
      const MEMBER: usize = BASE + 8 * 4;
      const SHARED: usize = BASE + 15 * 4;
      const LOAD: u32 = 0xF940_0300; // ldr x0, [x24]
      let row = |between: u32, load: u32, arm: u32| {
         [
            0xAA00_03F3, // mov x19, x0
            0xAA01_03F5, // mov x21, x1
            0xAA02_03F7, // mov x23, x2
            0x9100_4278, // add x24, x19, #16
            between,
            load,
            0xAA15_03E1, // mov x1, x21
            0xAA17_03E2, // mov x2, x23
            0x9400_0009, // bl BASE + 0x44
            0xB400_0060, // cbz x0, BASE + 0x30
            arm,
            0xD65F_03C0, // ret
            0xAA13_03E0, // mov x0, x19
            0xAA15_03E1, // mov x1, x21
            0xAA17_03E2, // mov x2, x23
            0x9400_0002, // bl BASE + 0x44
            0xD65F_03C0, // ret
         ]
      };
      let found = |between, load, arm| {
         // The function both call, too long for an outlined stub.
         let mut words = row(between, load, arm).to_vec();
         words.extend([NOP; 15]);
         words.push(0xD65F_03C0); // ret
         let code = words.iter().flat_map(|word| word.to_le_bytes()).collect();
         let image = macho(code, &[1, 0x44]);
         let ix = Index::new(&image, Isa::Aarch64);
         let shared = DialogName {
            avatar: SHARED,
            user:   Some(16),
            site:   BASE,
         };
         member_avatar(&ix, &ix.func(BASE).unwrap(), &shared).map(|name| name.avatar)
      };
      assert_eq!(found(NOP, LOAD, NOP), Ok(MEMBER));
      // mov x19, x0, in the arm the fallback is not reached through.
      assert_eq!(found(NOP, LOAD, 0xAA00_03F3), Ok(MEMBER));
      // mov x24, x20, over the user's address.
      assert!(found(0xAA14_03F8, LOAD, NOP).is_err());
      // mov x19, x20, over the person.
      assert!(found(0xAA14_03F3, LOAD, NOP).is_err());
      // ldr w0, [x24], half of the id.
      assert!(found(NOP, 0xB940_0300, NOP).is_err());
      // ldr x25, [x24], then mov x0, x25 or mov w0, w25.
      assert_eq!(found(0xF940_0319, 0xAA19_03E0, NOP), Ok(MEMBER));
      assert!(found(0xF940_0319, 0x2A19_03E0, NOP).is_err());
   }
}
