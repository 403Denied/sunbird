//! Discord's `hosted::color::ColorSwatches`: a row of preset swatches beside a
//! custom one, whose popout draws what the caller hands it.
//!
//! The store page builds the hosted control from a literal id. Since 101652
//! folder settings build a different component. Follow the hosted type back
//! to the clips editor for its setters and the custom picker popout.

use crate::{
   Found,
   index::{
      Func,
      Index,
      Isa,
      Op,
      Reg,
      Value,
      flow::Val,
   },
   locate::{
      arg_offset,
      hosted::{
         anchored_calls,
         anchored_new,
         extent,
         inlined,
      },
      regs_of,
      seeded_steps,
   },
};

const ANCHOR: &[u8] = b"store-page-color";
/// The most bytes a builder setting a plain field runs to, 0x24 on Windows.
const MOST_SETTER: usize = 0x40;
/// The clips editor's popout builder reaches 0x2a3 on Linux.
const MOST_BUILDER: usize = 0x400;
/// `div.child(swatches)` passes the value to its typed element converter.
const MOST_WRAP: usize = 0x200;
/// A closure field is an `Rc` followed by its vtable.
const CLOSURE: usize = 16;
/// The custom color is an `Option<u32>`: its tag, then the color.
const CUSTOM: usize = 8;

/// Discord's `ColorSwatches` builders and fields. Each builder takes its
/// return slot first.
#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
pub struct ColorSwatches {
   /// `new(sret, id, default, &Vec<u32>, value)`, moving in the presets.
   /// Each color is 0xRRGGBB.
   pub new:        usize,
   /// The id moves in as a `SharedString` instead of a static string slice.
   pub shared_id:  bool,
   /// `into_any_element(sret, &self, &Location)`.
   pub into_any:   usize,
   pub size:       usize,
   /// `bool`, which the clips editor sets right after `new`.
   pub flag:       usize,
   /// `Option<u32>`, tag then color: what the custom swatch shows, which the
   /// folder settings set when the picked color isn't a preset.
   pub custom:     usize,
   /// `Option<Rc<dyn Fn(u32, &mut Window, &mut App)>>`, called with a picked
   /// swatch's color.
   pub on_change:  usize,
   /// `Rc<dyn Fn(&mut Window, &mut App) -> AnyElement>`, what the custom
   /// swatch's popout draws, then an `Option<Rc<dyn Fn(bool, &mut Window, &mut
   /// App)>>` told when the popout opens and closes.
   pub popout:     usize,
   pub on_open:    usize,
   /// `bool` set with `popout`.
   pub has_popout: usize,
}

/// The builders, or `None` on a build that inlines `new`.
pub fn color_swatches(ix: &Index<'_>) -> Found<Option<ColorSwatches>> {
   let (page, hit, calls) = anchored_calls(ix, ANCHOR)?;
   if inlined(ix, &page, hit) {
      return Ok(None);
   }
   let new = anchored_new(&calls, hit, ANCHOR)?;
   let (into_any, size) = crate::locate::fields::into_any(ix, "color::ColorSwatches")?;
   let inner = extent(ix, new, 8)?;
   let shared_id = inner != size;
   if shared_id && (inner > size || !matches!(ix.isa, Isa::X86_64 { win64: true })) {
      return Err("ColorSwatches constructor and element sizes differ".to_owned());
   }
   let (picker, ..) = anchored_calls(ix, b"clips-editor-custom-color-picker")?;
   let mut found = Vec::new();
   for wrap in ix.func(into_any)?.flat_callers() {
      if wrap.size() > MOST_WRAP {
         continue;
      }
      for page in wrap.flat_callers() {
         let callees = page
            .steps()
            .into_iter()
            .filter_map(|step| {
               match step.op {
                  Op::Call(callee) => Some(callee),
                  _ => None,
               }
            })
            .take_while(|&callee| callee != wrap.start)
            .collect::<Vec<_>>();
         let near = &callees[callees.len().saturating_sub(42)..];
         if let Some(fields) = fields(ix, near, size)
            && let Some(actions) = closures(ix, near, picker.start)
         {
            let constructor = if shared_id {
               hosted_new(ix, near, inner, size)?
            } else {
               new
            };
            found.push((constructor, fields, actions));
         }
      }
   }
   let (new, (flag, custom), (on_change, popout, on_open, has_popout)) =
      crate::only(found, "ColorSwatches setters")?;
   let mut spans = [
      (flag, 1),
      (custom, CUSTOM),
      (on_change, CLOSURE),
      (popout, CLOSURE),
      (on_open, CLOSURE),
      (has_popout, 1),
   ];
   spans.sort_unstable();
   let mut end = 0;
   for (at, width) in spans {
      if at < end || at.checked_add(width).is_none_or(|to| to > size) {
         return Err(format!(
            "invalid swatch field at {at:#x} in {size:#x} bytes"
         ));
      }
      end = at + width;
   }
   Ok(Some(ColorSwatches {
      new,
      shared_id,
      into_any,
      size,
      flag,
      custom,
      on_change,
      popout,
      on_open,
      has_popout,
   }))
}

/// On Windows 101989 the store page builds the inner control. The clips editor
/// wraps it in the hosted element. Its constructor reads the last word of a
/// `SharedString` and tags the id before the first call, then copies the inner
/// control into the result. The overload taking a whole `ElementId` does neither
/// of those first two steps.
fn hosted_new(ix: &Index<'_>, callees: &[usize], inner: usize, size: usize) -> Found<usize> {
   let id = ix.isa.slot_arg(0).ok_or("no swatch id register")?;
   let len = ix.isa.arg(2).ok_or("no copy length register")?;
   let mut found = Vec::new();
   for &callee in callees {
      let Ok(func) = ix.func(callee) else { continue };
      if func.size() > MOST_BUILDER || extent(ix, callee, 8) != Ok(size) {
         continue;
      }
      let steps = func.steps();
      let before_call = || {
         steps
            .iter()
            .take_while(|step| !crate::index::flow::calls(step))
      };
      if before_call()
         .any(|step| matches!(step.op, Op::Load { base, offset: 16, size: 8, .. } if base == id))
         && before_call().any(|step| {
            matches!(step.op, Op::Store {
               value: Value::Imm(2),
               offset: 0,
               size: 1,
               ..
            })
         })
         && steps.windows(2).any(|pair| {
            matches!(pair[0].op, Op::Imm { reg, value } if reg == len && value == inner as u64)
               && crate::index::flow::calls(&pair[1])
         })
      {
         found.push(callee);
      }
   }
   crate::only(found, "hosted ColorSwatches constructor")
}

/// One setter takes a bool and one takes the tag and value of an optional RGB.
/// Track both the argument order and the swatches they write through.
fn fields(ix: &Index<'_>, callees: &[usize], size: usize) -> Option<(usize, usize)> {
   let isa = ix.isa;
   let args = [
      (isa.slot_arg(0)?, 0),
      (isa.slot_arg(1)?, 1),
      (isa.slot_arg(2)?, 2),
   ];
   let mut flags = Vec::new();
   let mut customs = Vec::new();
   for &callee in callees {
      let Some(func) = ix.func(callee).ok().filter(|f| f.size() <= MOST_SETTER) else {
         continue;
      };
      let steps = seeded_steps(ix, func.steps(), &args);
      if !steps
         .iter()
         .any(|step| matches!(step.op, Op::Imm { value, .. } if value == size as u64))
      {
         continue;
      }
      let mut stores = Vec::new();
      for (step, regs) in steps.iter().zip(regs_of(ix, &steps)) {
         let arg = |reg: Reg| arg_offset(regs[usize::from(reg)]);
         match step.op {
            Op::Store {
               value: Value::Reg(reg),
               base,
               offset,
               size,
            } if arg(base) == Some(0) => {
               stores.push((offset, size, arg(reg)));
            },
            Op::StorePair {
               values: [a, b],
               base,
               offset,
               size: 4,
            } if arg(base) == Some(0) => {
               stores.extend([(offset, 4, arg(a)), (offset + 4, 4, arg(b))]);
            },
            _ => {},
         }
      }
      stores.sort_unstable();
      match stores[..] {
         [(at, 1, Some(1))] => flags.push(at),
         [(at, 4, Some(1)), (color, 4, Some(2))] if color == at + 4 => customs.push(at),
         _ => {},
      }
   }
   let offset = |fields| usize::try_from(crate::only(fields, "swatch field").ok()?).ok();
   Some((offset(flags)?, offset(customs)?))
}

/// A single callback handles clicks. A second builder installs the picker
/// renderer and the open/close listener together. macOS wraps the renderer.
fn closures(
   ix: &Index<'_>,
   callees: &[usize],
   picker: usize,
) -> Option<(usize, usize, usize, usize)> {
   let renders = |f| f == picker || ix.func(f).is_ok_and(|func| func.calls().contains(&picker));
   let mut single = Vec::new();
   let mut paired = Vec::new();
   for &callee in callees {
      let Ok(func) = ix.func(callee) else {
         continue;
      };
      if !(MOST_SETTER..=MOST_BUILDER).contains(&func.size()) {
         continue;
      }
      let (tables, flags) = boxed(ix, &func);
      match (&tables[..], &flags[..]) {
         ([(at, _)], []) => single.push(*at),
         ([(a, f), (b, g)], [flag]) if renders(*f) != renders(*g) => {
            paired.push(if renders(*f) {
               (*a, *b, *flag)
            } else {
               (*b, *a, *flag)
            });
         },
         _ => {},
      }
   }
   let (popover, open, flag) = crate::only(paired, "custom swatch popout").ok()?;
   single.retain(|&at| at != open && at != popover);
   let change = crate::only(single, "swatch click").ok()?;
   Some((change, popover, open, flag))
}

/// The vtable follows the closure data. Windows spills the swatches across
/// allocation calls. The popout flag can be set in the return slot.
fn boxed(ix: &Index<'_>, func: &Func<'_>) -> (Vec<(usize, usize)>, Vec<usize>) {
   let steps = func.flat_steps();
   let regs = regs_of(ix, &steps);
   let mut data = Vec::new();
   let mut tables = Vec::new();
   let mut flags = Vec::new();
   for arg in [ix.isa.slot_arg(0), ix.isa.slot()].into_iter().flatten() {
      let mut inputs = regs.iter();
      crate::index::flow::follow(ix.isa, &steps, arg, |step, holds| {
         let Some(regs) = inputs.next() else { return };
         let mut word = |offset: isize, value, size| {
            let Ok(offset) = usize::try_from(offset) else {
               return;
            };
            let value = match value {
               Value::Imm(imm) => Val::Imm(imm),
               Value::Reg(reg) => regs[usize::from(reg)],
            };
            match (value, size) {
               (Val::Imm(1), 1) => flags.push(offset),
               (Val::Addr(vt), 8) => {
                  if let Some(at) = offset.checked_sub(8)
                     && let Some(call) = ix.image.read_usize(vt + 0x28)
                     && ix.func(call).is_ok()
                  {
                     tables.push((at, call));
                  }
               },
               (_, 8) => data.push(offset),
               _ => {},
            }
         };
         match step.op {
            Op::Store {
               value,
               base,
               offset,
               size,
            } if holds(base) => word(offset, value, size),
            Op::StorePair {
               values: [a, b],
               base,
               offset,
               size,
            } if holds(base) => {
               word(offset, Value::Reg(a), size);
               word(offset + isize::from(size), Value::Reg(b), size);
            },
            _ => {},
         }
      });
   }
   tables.retain(|(at, _)| data.contains(at));
   tables.sort_unstable();
   tables.dedup();
   flags.sort_unstable();
   flags.dedup();
   (tables, flags)
}
