//! Go Live through Discord's own functions, for `discord-write.share-screen`.
//!
//! The voice panel's button opens the Go Live window through
//! `go_live::open(window, cx)`, its source tiles call `go_live::start(source:
//! String, preset, window, cx)`, and the stream tile's stop calls
//! `watch_and_leave::stop_stream_tile(key: String, cx)`. The start and stop
//! spawn their ops a few single-caller steps above the op's task, whose type
//! name finds them; the opener checks whether the media engine captures in
//! the app before falling back to the browser's picker.
//!
//! `ops-voice/src/voice.rs` then starts every share, from any path. It takes
//! the source's id as an owned `String` (`screen-handle:65641`,
//! `window:<hwnd>`, `camera:<device path>`) and its kind as a byte, 0 for a
//! screen, 1 for a window and 2 for a camera. Its seventh integer argument,
//! counting the return slot, is a byte that turns the share's sound on or off.

use crate::{
   Found,
   index::{
      Func,
      Index,
      op::{
         Op,
         Value,
      },
   },
   locate::abi::{
      Abi,
      Arg::{Ptr, Scalar},
   },
};

const START_AS_OP: &[u8] = b"discord_desktop_voice::voice::op_runner::run<discord_desktop_voice::voice::op_runner::account_op_then<discord_desktop_voice::voice::go_live::start_as::";
const PICKER_OP: &[u8] = b"discord_desktop_voice::voice::op_runner::run<discord_desktop_voice::voice::op_runner::account_op_then<discord_desktop_voice::voice::go_live::start_as_holding<libdiscord_ops_voice::capture_picker::GoLiveNativeClick>::";
const TILE_OP: &[u8] = b"discord_desktop_voice::voice::op_runner::run<discord_desktop_voice::voice::op_runner::account_op_then<discord_desktop_voice::voice::go_live::start_as_holding<()>::";
const STOP_TILE_OP: &[u8] = b"discord_desktop_voice::voice::op_runner::run<discord_desktop_voice::voice::op_runner::account_op_then<discord_desktop_voice::voice::watch_and_leave::op_offering_feedback<discord_desktop_voice::voice::watch_and_leave::stream_op_with_feedback<discord_desktop_voice::voice::watch_and_leave::stop_stream_tile::";
/// The largest wrapper that opens the window on its default tab, 62 bytes on
/// Windows 101321.
const OPENER: usize = 80;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct StreamControls {
   /// `go_live::open(window: &mut Window, cx: &mut App)`, which fills the
   /// state the start reads.
   pub open:          usize,
   /// Newer builds register the opener as an action with an unused first
   /// argument.
   pub action:        bool,
   /// `go_live::start(source, preset, window, cx)`, when available outside
   /// the native picker.
   pub start:         usize,
   /// This build also has a separate native capture picker.
   pub native_picker: bool,
   /// `stop_stream_tile(key: String, cx: &mut App)`.
   pub stop:          usize,
}

pub fn controls(ix: &Index<'_>) -> Found<StreamControls> {
   let (open, action) = open_entry(ix)?;
   let stop = walk(ix, STOP_TILE_OP)?;
   let opener = if action {
      Abi::plain(&[Ptr, Ptr, Ptr])
   } else {
      Abi::plain(&[Ptr, Ptr])
   };
   opener.check(ix, "go live open", open)?;
   Abi::plain(&[Ptr, Ptr]).check(ix, "stop stream tile", stop.start)?;
   let (start, native_picker) = start_control(ix, open, &stop)?;
   Abi::plain(&[Ptr, Scalar, Scalar, Ptr, Ptr]).check(ix, "go live start", start)?;
   Ok(StreamControls {
      open,
      action,
      start,
      native_picker,
      stop: stop.start,
   })
}

fn start_control(ix: &Index<'_>, open: usize, stop: &Func<'_>) -> Found<(usize, bool)> {
   let picker = ix.literal(PICKER_OP);
   if picker.is_empty() {
      return Ok((start_entry(ix)?, false));
   }
   // 101989 holds a native click through the picker path. Only the
   // separate source tile accepts a String and the optional preset.
   picker.one("native Go Live picker")?;
   if crate::locate::stack_arity(ix, &ix.func(open)?).is_some()
      || crate::locate::stack_arity(ix, stop).is_some()
   {
      return Err("unexpected Go Live opener or stop argument count".into());
   }
   let tile = walk(ix, TILE_OP)?;
   if tile.callers().len() < 2
      || !takes_tile(ix, &tile)
      || crate::locate::stack_arity(ix, &tile) != Some(5)
   {
      return Err("unexpected Go Live source tile arguments".into());
   }
   Ok((tile.start, true))
}

/// 101652 inlines the three-argument tile wrapper. Its callee on all three
/// pins saves Window, both optional preset words and the source, then loads
/// App.
fn start_entry(ix: &Index<'_>) -> Found<usize> {
   let tiles = walk(ix, START_AS_OP)?
      .callers()
      .filter(|f| takes_tile(ix, f));
   Ok(tiles.one("Go Live source tiles")?.start)
}

fn takes_tile(ix: &Index<'_>, tile: &Func<'_>) -> bool {
   let [Some(source), Some(preset), Some(value), Some(window)] =
      [0, 1, 2, 3].map(|n| ix.isa.arg(n))
   else {
      return false;
   };
   tile.head(20).windows(5).any(|steps| {
      matches!(
         [steps[0].op, steps[1].op, steps[2].op, steps[3].op, steps[4].op],
         [Op::Move { src: a, .. }, Op::Move { src: b, .. }, Op::Move { src: c, .. },
          Op::Store { value: Value::Reg(d), size: 8, .. }, Op::Load { size: 8, .. }]
            if [a, b, c, d] == [window, value, preset, source]
      )
   })
}

/// The default tab's opener: a small wrapper, called directly, around the
/// open that picks the in-app or the browser's picker. Its other wrappers sit
/// in tables or pass a tab.
fn open_entry(ix: &Index<'_>) -> Found<(usize, bool)> {
   let open = ix
      .literal(b"MediaEngineStore.supportsInApp")
      .and(&ix.literal(b"browser picker"))
      .one("the Go Live window's open")?;
   let wrappers = || open.callers().filter(|f| f.size() <= OPENER && f.calls().len() == 1);
   let direct = wrappers().filter(|f| !f.callers().is_empty());
   if !direct.is_empty() {
      return Ok((direct.one("Go Live opener")?.start, false));
   }
   // 101652 registers the action directly. The wrapper replaces its unused
   // first argument with the default settings and forwards Window and App.
   let (Some(first), Some(window), Some(app)) = (ix.isa.arg(0), ix.isa.arg(1), ix.isa.arg(2)) else {
      return Err("Go Live action registers unavailable".into());
   };
   let action = wrappers().filter(|f| {
      let steps = f.steps();
      let before = &steps[..steps.iter().position(|s| matches!(s.op, Op::Call(_))).unwrap_or(0)];
      matches!(before.get(1).map(|s| s.op), Some(Op::Offset { reg, .. }) if reg == first)
         && before.iter().all(|s| s.writes & ((1 << window) | (1 << app)) == 0)
         && before.iter().any(|s| matches!(s.op, Op::Store { base, value: Value::Imm(0), size: 2, .. } if base == first))
         && !ix.loaders(f.start..f.start+1).is_empty()
   }).one("default Go Live action")?;
   Ok((action.start, true))
}

/// Walks up from the op's task while each function has exactly one caller.
fn walk<'ix>(ix: &'ix Index<'ix>, op: &[u8]) -> Found<Func<'ix>> {
   let mut func = ix.literal(op).one("a Go Live op")?;
   for _ in 0..8 {
      match func.callers().one("") {
         Ok(caller) => func = caller,
         Err(_) => return Ok(func),
      }
   }
   Err(format!(
      "no Go Live entry above the op at {:#x}",
      func.start
   ))
}

/// How far into the start it takes its arguments. Build 100825's Windows
/// start saves both within its first dozen instructions.
const HEAD: usize = 48;

/// The op every share starts through, which takes the source's `String` and
/// its kind as its second and third arguments past the return slot.
pub fn op(ix: &Index<'_>) -> Found<usize> {
   let start = ix
      .literal(b"go live: no preset picked")
      .and(&ix.literal(b"join a voice channel first"))
      .and(&ix.source("ops-voice/src/voice.rs"))
      .one("go live start")?;
   // The thunk the op table calls, and the debug strobe source.
   let callers = start.callers().len();
   if callers > 2 {
      return Err(format!("{start:?} has {callers} callers, a shared helper"));
   }
   takes_source(ix, &start)?;
   takes_sound(ix, &start)?;
   Ok(start.start)
}

/// Checks that `start` saves its source pointer and reads its kind before it
/// writes either register or calls anything.
fn takes_source(ix: &Index<'_>, start: &Func<'_>) -> Found<()> {
   let (Some(source), Some(kind)) = (ix.isa.slot_arg(1), ix.isa.slot_arg(2)) else {
      return Err("no argument registers for the source and kind".into());
   };
   let (mut saved, mut read) = (false, false);
   for step in start.head(HEAD) {
      match step.op {
         Op::Call(_) | Op::Jump(_) | Op::Ret => break,
         Op::Store {
            value: Value::Reg(reg),
            size: 8,
            ..
         } if reg == source => saved = true,
         Op::Move { src, .. } if src == source => saved = true,
         // 101321 stores the kind's byte, 100825 copies its register.
         Op::Move { src, .. }
         | Op::Store {
            value: Value::Reg(src),
            ..
         } if src == kind => read = true,
         _ => {},
      }
      let written = |reg: u8| step.writes & (1 << reg) != 0;
      if (written(source) && !saved) || (written(kind) && !read) {
         return Err(format!(
            "{start:?} writes an argument register at {:#x}",
            step.at
         ));
      }
      if saved && read {
         return Ok(());
      }
   }
   Err(format!(
      "{start:?} takes no source and kind in its first {HEAD} instructions"
   ))
}

/// The sound flag's argument, counting the return slot.
const SOUND: usize = 6;

/// Checks that where the sound flag is passed on the stack, `start` takes it
/// (8 arguments on 100825, 10 on 101321) and reads it as one byte, so the
/// slot a shim writes is the flag.
fn takes_sound(ix: &Index<'_>, start: &Func<'_>) -> Found<()> {
   // arm64 passes it in a register.
   if ix.isa.arg(SOUND).is_some() {
      return Ok(());
   }
   let arity = crate::locate::stack_arity(ix, start);
   if arity.is_none_or(|arity| arity <= SOUND) {
      return Err(format!(
         "{start:?} takes {arity:?} arguments, no sound flag"
      ));
   }
   let mut sizes = Vec::new();
   crate::index::flow::walk(
      ix.isa,
      &crate::locate::framed_steps(start),
      |_, step, vals| {
         if let Op::Load {
            base, offset, size, ..
         } = step.op
            && let crate::index::flow::Val::Stack(at) = vals[usize::from(base)]
            && crate::locate::stack_arg(ix, at + offset) == Some(SOUND)
         {
            sizes.push(size);
         }
      },
   );
   if sizes.is_empty() || sizes.iter().any(|&size| size != 1) {
      return Err(format!("{start:?} reads its sound flag as {sizes:?} bytes"));
   }
   Ok(())
}

#[test]
fn native_picker_requires_a_separate_verified_tile() {
   use std::borrow::Cow;

   use phoenix_hook::image::Segment;

   use crate::index::{
      Isa,
      test_image::{
         BASE,
         macho,
      },
   };

   let check = |label: &'static [u8], stop_slot, tile: &'static [u8], app_slot| {
      let code = vec![
         0xC3, // opener
         0x48, 0x8B, 0x44, 0x24, stop_slot, 0xC3, 0x48, 0x8D, 0x0D, 0xF2, 0, 0, 0,
         0xC3, // task loads the picker label
         0xE8, 7, 0, 0, 0, 0xC3, // two tile callers
         0xE8, 1, 0, 0, 0, 0xC3, 0x4D, 0x89, 0xCD, // save window
         0x44, 0x89, 0xC6, 0x41, 0x89, 0xD6, // both preset words
         0x48, 0x89, 0x4C, 0x24, 8, // save source
         0x48, 0x8B, 0x5C, 0x24, app_slot, // load App
         0x48, 0x8D, 0x0D, 0xCB, 3, 0, 0, 0xC3, // tile label at BASE + 0x400
      ];
      let mut image = macho(code, &[1, 1, 6, 8, 6, 6]);
      for (addr, bytes) in [(BASE + 0x100, label), (BASE + 0x400, tile)] {
         image.segments.push(Segment {
            addr,
            bytes: Cow::Borrowed(bytes),
            executable: false,
            writable: false,
         });
      }
      let ix = Index::new(&image, Isa::X86_64 { win64: true });
      start_control(&ix, BASE, &ix.func(BASE + 1).unwrap())
   };
   assert_eq!(check(PICKER_OP, 8, TILE_OP, 40), Ok((BASE + 27, true)));
   assert!(check(PICKER_OP, 8, b"another task", 40).is_err());
   assert!(check(PICKER_OP, 8, TILE_OP, 48).is_err());
   assert!(check(PICKER_OP, 40, TILE_OP, 40).is_err());
   assert!(check(b"another task", 8, TILE_OP, 40).is_err());
}
