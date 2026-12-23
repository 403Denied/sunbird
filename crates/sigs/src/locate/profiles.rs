//! Profile display names and friends widget names.
//!
//! - `identity.rs` (`profile-name` beside `profile-user-info`): shared by
//!   mini-profile popouts, the DM side profile and the full profile modal. Its
//!   display name is a `Node` (`Rc<Node>`), as `headers::append_to_node` takes.
//! - `friends_widget/rows.rs` (`fw-name-{}`): the `Div` holding each friend's
//!   display name.
//!
//! Both are x86-64 call-site hooks. Their renders take the Window as the slot
//! argument after the two the DM row takes, so [`ProfileName::window`] and
//! [`FriendRow::window`] are found the way [`rows::dm_row`] finds its own.

use crate::{
   Found,
   index::{
      Index,
      Isa,
      Op,
      Reg,
      Step,
      Value,
      flow,
   },
   locate::{
      Frame,
      gpui,
      gpui_layout::GpuiLayout,
      header::NodeText,
      rows,
   },
};

/// The call adding the `profile-name` text to its `Rc<Node>`, `(node, child)
/// -> node`, inside the profile identity render.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct ProfileName {
   pub site:         usize,
   /// `Node::items_center(node) -> node`, which centers the icons appended
   /// after the name on its line.
   pub items_center: Option<usize>,
   /// What the slots below are addressed from.
   pub frame:        Frame,
   pub profile:      ProfileAt,
   /// Where the profile keeps its user's id.
   pub user_offset:  usize,
   /// The Window argument's frame slot.
   pub window:       Option<usize>,
}

/// Where the profile identity render keeps its profile pointer at the call.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub enum ProfileAt {
   /// A frame slot, as Windows builds keep it.
   Slot(usize),
   /// A register the callee keeps, as Linux builds keep it.
   Kept(Frame),
}

/// The `Div::child` call adding a friend row's display name, `(out, div,
/// child) -> out`.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct FriendRow {
   pub site:        usize,
   pub frame:       Frame,
   /// The frame slot holding the row's props.
   pub props_slot:  usize,
   /// Where the props keep the friend's user id.
   pub user_offset: usize,
   /// The Window argument's frame slot.
   pub window:      Option<usize>,
}

/// Locates [`ProfileName`]: the render loading both `"profile-name"` and
/// `"profile-user-info"`, whose name `Node` starts with `text.new` and is
/// stored to the frame by the call adding its text.
pub fn profile_name(ix: &Index<'_>, layout: &GpuiLayout, text: &NodeText) -> Found<ProfileName> {
   let Isa::X86_64 { win64 } = ix.isa else {
      return Err("profile_name only supports x86-64".to_owned());
   };
   let (base, frame) = rows::x86_frame(win64);
   let info = ix
      .literal(b"profile-user-info")
      .into_iter()
      .collect::<Vec<_>>();
   let start = crate::only(
      ix.literal(b"profile-name")
         .into_iter()
         .filter(|func| info.iter().any(|info| info.start == func.start))
         .map(|func| func.start)
         .collect(),
      "profile identity",
   )?;
   let func = ix.func(start)?;
   let steps = func.flat_steps();
   let profile_arg = ix.isa.slot_arg(0).ok_or("no profile argument")?;
   let user_offset = profile_user_offset(ix.isa, &steps, profile_arg)?;
   let (new, call) = name_add(ix, &steps, unthunk(ix, text.new), base)?;
   let profile = gpui::argument_spill(ix, &steps, call, base, profile_arg)
      .map(ProfileAt::Slot)
      .or_else(|| {
         let kept = gpui::argument_kept(ix, &steps, call, profile_arg)?;
         iced_x86::Register::values()
            .find(|register| register.is_gpr64() && register.number() == usize::from(kept))
            .map(|register| ProfileAt::Kept(Frame::Reg(register)))
      })
      .ok_or("profile pointer not held at the name call")?;
   let window = gpui::window_slot(ix, &steps, call, base);
   Ok(ProfileName {
      site: steps[call].at,
      items_center: rows::callee(&steps[new])
         .and_then(|new| items_center(ix, new, layout.style.align_items)),
      frame,
      profile,
      user_offset,
      window,
   })
}

/// The first `lea` off the profile pointer past its small fields, where the
/// render takes its user's id from.
fn profile_user_offset(isa: Isa, steps: &[Step], profile: Reg) -> Found<usize> {
   let mut found = None;
   flow::follow(
      isa,
      &steps[..steps.len().min(200)],
      profile,
      |step, holds| {
         if found.is_none()
            && let Op::Offset { base, offset, .. } = step.op
            && holds(base)
            && offset > 0x100
         {
            found = usize::try_from(offset).ok();
         }
      },
   );
   found.ok_or_else(|| "profile user_offset not found".to_owned())
}

/// The indices in `steps` of the `node_new` call and of the call adding the
/// `"profile-name"` id's text to its node: the first hookable call after
/// `node_new` whose result goes to the frame. `"profile-name-trailing..."`
/// shares the prefix, so the id's length, 12, must follow its load.
fn name_add(ix: &Index<'_>, steps: &[Step], node_new: usize, base: Reg) -> Found<(usize, usize)> {
   let named = |at: usize| {
      rows::loaded(&steps[at]).is_some_and(|target| {
         ix.image
            .read(target, 12)
            .is_some_and(|bytes| bytes == b"profile-name")
            && steps[at + 1..steps.len().min(at + 5)]
               .iter()
               .any(|step| matches!(step.op, Op::Imm { value: 12, .. }))
      })
   };
   let stores_result = |at: usize| {
      steps[at + 1..steps.len().min(at + 6)].iter().any(|step| {
         matches!(
            step.op,
            Op::Store { value: Value::Reg(0), base: to, size: 8, .. } if to == base
         )
      })
   };
   (0..steps.len())
      .filter(|&at| named(at))
      .find_map(|anchor| {
         let new = (anchor..steps.len().min(anchor + 300)).find(
            |&at| matches!(steps[at].op, Op::Call(callee) if unthunk(ix, callee) == node_new),
         )?;
         (new + 1..steps.len().min(new + 60))
            .find(|&at| {
               matches!(steps[at].op, Op::Call(_))
                  && rows::hookable(ix, &steps[at])
                  && stores_result(at)
            })
            .map(|call| (new, call))
      })
      .ok_or_else(|| "profile-name builder call not found".to_owned())
}

/// `Node::items_center`: a short method called right after `node_new` that
/// stores `AlignItems::Center` (4) into the node's `Rc<StyleRefinement>`, past
/// its two counts. `new` is how this build calls `node_new`, through a thunk on
/// Windows.
fn items_center(ix: &Index<'_>, new: usize, align_items: usize) -> Option<usize> {
   let align = align_items + 16;
   let centers = |method: usize| {
      ix.func(unthunk(ix, method)).is_ok_and(|func| {
         func.size() <= 0x400
            && func.flat_steps().iter().any(|step| {
               matches!(
                  step.op,
                  Op::Store { value: Value::Imm(4), size: 1, offset, .. }
                     if usize::try_from(offset) == Ok(align)
               )
            })
      })
   };
   ix.call_sites(new).into_iter().take(80).find_map(|site| {
      let steps = ix.function(site)?.flat_steps();
      let at = steps.iter().position(|step| step.at == site)?;
      steps[at + 1..steps.len().min(at + 20)]
         .iter()
         .filter_map(rows::callee)
         .find(|&method| centers(method))
   })
}

/// Locates [`FriendRow`] in the render loading `"fw-name-{}"`.
///
/// The render spills the props argument and immediately reads the numeric
/// user id it uses for `fw-request-` and `fw-game-`. The `fw-name-{}` key
/// itself can use a hash of a string instead.
/// The name goes through a `Div::child` ending in the same push as the DM row.
pub fn friend_row(ix: &Index<'_>, dm: &rows::DmRow, layout: &GpuiLayout) -> Found<FriendRow> {
   let Isa::X86_64 { win64 } = ix.isa else {
      return Err("friend_row only supports x86-64".to_owned());
   };
   let (base, frame) = rows::x86_frame(win64);
   let dm_child = match dm.recipient {
      rows::Recipient::Props { child } => child,
      rows::Recipient::Frame(_) => {
         let code = ix.image.read(dm.site, 6).ok_or("DM name call unreadable")?;
         phoenix_hook::x86::call_target(ix.image, code, dm.site)
            .ok_or("DM name call not decoded")?
            .1
      },
   };
   let push = div_push(ix, dm_child, layout.div.size).ok_or("DM Div::child push not found")?;
   let func = ix.literal(b"fw-name-{}").one("friend row")?;
   let steps = func.flat_steps();
   let anchor = steps
      .iter()
      .position(|step| {
         rows::loaded(step).is_some_and(|at| {
            ix.image
               .read(at, 10)
               .is_some_and(|bytes| bytes == b"fw-name-{}")
         })
      })
      .ok_or("fw-name-{} load not found")?;
   let props = ix.isa.slot_arg(1).ok_or("no friend row props argument")?;
   let (props_slot, user_offset) = steps[..anchor]
      .windows(2)
      .take(32)
      .find_map(|pair| {
         let (arg, to, slot) = rows::store(&pair[0])?;
         let (_, from, field) = rows::load(&pair[1])?;
         if arg != props || to != base || from != props {
            return None;
         }
         Some((usize::try_from(slot).ok()?, usize::try_from(field).ok()?))
      })
      .ok_or("friend_row props not found")?;
   let call = (anchor..steps.len().min(anchor + 128))
      .find(|&at| {
         rows::callee(&steps[at])
            .is_some_and(|child| div_push(ix, child, layout.div.size) == Some(push))
            && rows::hookable(ix, &steps[at])
      })
      .ok_or("friend_row Div::child call not found")?;
   let window = gpui::window_slot(ix, &steps, call, base);
   Ok(FriendRow {
      site: steps[call].at,
      frame,
      props_slot,
      user_offset,
      window,
   })
}

/// The push a `Div::child` makes before copying its `Div` (`div_size` bytes)
/// out: the last call ahead of that size.
fn div_push(ix: &Index<'_>, child: usize, div_size: usize) -> Option<usize> {
   let steps = ix.func(child).ok()?.head(48);
   let copy = steps.iter().position(
      |step| matches!(step.op, Op::Imm { value, .. } if usize::try_from(value) == Ok(div_size)),
   )?;
   steps[..copy].iter().rev().find_map(rows::callee)
}

/// `addr` past the `jmp` thunks Windows builds call through.
pub(super) fn unthunk(ix: &Index<'_>, mut addr: usize) -> usize {
   if !matches!(ix.isa, crate::index::Isa::X86_64 { .. }) {
      return addr;
   }
   for _ in 0..4 {
      match ix
         .image
         .read(addr, 6)
         .and_then(|code| phoenix_hook::x86::jump_target(ix.image, code, addr))
      {
         Some(next) => addr = next,
         None => break,
      }
   }
   addr
}
