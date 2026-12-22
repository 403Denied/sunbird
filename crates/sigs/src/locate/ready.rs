//! `READY`, which Phoenix's session parses itself, past the gateway registry.

use crate::{
   Found,
   index::{
      Func,
      Index,
      Isa,
      Op,
      Reg,
      Step,
      Value,
      flow,
   },
};

/// How many instructions open a READY caller before what tells it apart.
const HEAD: usize = 48;

/// `serde_json::from_slice::<Ready>`, `fn(out, &mut SliceRead)`, the first
/// call of the `READY` handler `ready`. The session's handler and its text
/// parse call it too.
pub fn ready_parse<'ix>(ix: &'ix Index<'ix>, ready: usize) -> Found<Func<'ix>> {
   let first = *ix
      .func(ready)?
      .calls()
      .first()
      .ok_or_else(|| format!("READY handler at {ready:#x} makes no call"))?;
   let parse = ix.func(first)?;
   let callers = parse.callers().len();
   if callers < 3 {
      return Err(format!(
         "READY's first call at {first:#x} has {callers} callers, too few for its parse"
      ));
   }
   Ok(parse)
}

/// `serde_json::from_slice::<ReadySupplemental>`, `fn(out, ptr, len) -> out`.
///
/// It is the `READY_SUPPLEMENTAL` handler's first call, which stores the text
/// it takes into its reader as it opens. Phoenix's session calls it on the
/// gateway frame too and never passes the event through the registry.
pub fn supplemental_text(ix: &Index<'_>, handler: usize) -> Found<usize> {
   let ptr = ix.isa.slot_arg(0).ok_or("no text argument register")?;
   let len = ix.isa.slot_arg(1).ok_or("no length argument register")?;
   let first = *ix
      .func(handler)?
      .calls()
      .first()
      .ok_or_else(|| format!("READY_SUPPLEMENTAL handler at {handler:#x} makes no call"))?;
   if !stores_text(&ix.func(first)?.head(HEAD), ptr, len) {
      return Err(format!(
         "READY_SUPPLEMENTAL handler's first call at {first:#x} takes no text"
      ));
   }
   Ok(first)
}

/// The session either hands the parser a slice or builds the reader in the
/// poll itself and hands the parser the finished reader.
enum ReadyText {
   Slice(usize),
   Reader {
      parser:  usize,
      handler: usize,
      text:    usize,
   },
}

pub fn ready_text(ix: &Index<'_>, parse: &Func<'_>) -> Found<usize> {
   let (ReadyText::Slice(parser) | ReadyText::Reader { parser, .. }) = text_path(ix, parse)?;
   Ok(parser)
}

fn text_path(ix: &Index<'_>, parse: &Func<'_>) -> Found<ReadyText> {
   let ptr = ix.isa.slot_arg(0).ok_or("no text argument register")?;
   let len = ix.isa.slot_arg(1).ok_or("no length argument register")?;
   let direct = parse
      .callers()
      .filter(|func| stores_text(&func.head(HEAD), ptr, len));
   if !direct.is_empty() || !matches!(ix.isa, Isa::X86_64 { win64: true }) {
      return Ok(ReadyText::Slice(direct.one("READY text parse")?.start));
   }
   let mut found = Vec::new();
   for parser in parse.callers() {
      for poll in parser.callers() {
         if let Some(text) = reader_text(&poll.head(HEAD)) {
            found.push((parser.start, poll.start, text));
         }
      }
   }
   let (parser, handler, text) = crate::only(found, "READY reader")?;
   super::passes_on_limit(ix, &ix.func(handler)?, 4)?;
   Ok(ReadyText::Reader {
      parser,
      handler,
      text,
   })
}

/// Windows 2.0.101989 reads the frame twice. It compares the first length
/// with the 2 MiB streaming threshold, then saves the second (rax, rdx) in
/// the reader. Both calls must name the same accessor.
fn reader_text(head: &[Step]) -> Option<usize> {
   let mut calls = head
      .iter()
      .enumerate()
      .filter(|(_, step)| flow::calls(step));
   let (first, step) = calls.next()?;
   let Op::Call(text) = step.op else { return None };
   let (second, again) = calls.next()?;
   let compared = head[first + 1..second]
      .iter()
      .take_while(|step| step.writes & (1 << 2) == 0)
      .any(|step| {
         matches!(step.op, Op::Cmp {
            reg:   2,
            value: 0x20_0000 | 0x20_0001,
         })
      });
   let end = calls.next().map_or(head.len(), |(at, _)| at);
   (compared && again.op == Op::Call(text) && stores_text(&head[second + 1..end], 0, 2))
      .then_some(text)
}

/// The session's READY handler and the gateway frame's text accessor it reads
/// READY's text through.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct ReadySource {
   /// The handler, a future's poll `fn(out, self, cx) -> out`.
   pub handler:  usize,
   /// `fn(&Arc<Frame>) -> &str`. Discord reads READY's text through it again
   /// after the parse to hydrate guilds from the spans the parse recorded.
   pub text:     usize,
   /// A separate text accessor used to check the parsed slice at dispatch.
   pub dispatch: Option<usize>,
}

pub fn ready_source(ix: &Index<'_>, parse: &Func<'_>) -> Found<ReadySource> {
   match text_path(ix, parse)? {
      ReadyText::Slice(parser) => {
         let ptr = ix.isa.slot_arg(0).ok_or("no text argument register")?;
         let (handler, text) = crate::only(feeds(ix, parser, ptr, None), "READY text source")?;
         Ok(ReadySource {
            handler,
            text,
            dispatch: None,
         })
      },
      ReadyText::Reader {
         parser,
         handler,
         text,
      } => {
         // The other caller of the same parse checks both words of the
         // prepared slice against the text passed in r8 and r9.
         let mut found = Vec::new();
         for caller in parse.callers() {
            if caller.start != parser {
               found.extend(feeds(ix, caller.start, 8, Some(9)));
            }
         }
         let (_, dispatch) = crate::only(found, "READY dispatch text")?;
         Ok(ReadySource {
            handler,
            text,
            dispatch: (dispatch != text).then_some(dispatch),
         })
      },
   }
}

/// Callers passing the previous call's result as the text at `target`.
fn feeds(ix: &Index<'_>, target: usize, ptr: Reg, len: Option<Reg>) -> Vec<(usize, usize)> {
   let ret = ix.isa.ret();
   let mut found = Vec::new();
   for site in ix.call_sites(target) {
      let Some(caller) = ix.function(site) else {
         continue;
      };
      let steps = caller.steps();
      let Some(at) = steps.iter().position(|step| step.at == site) else {
         continue;
      };
      let Some(call) = steps[..at].iter().rposition(flow::calls) else {
         continue;
      };
      let Op::Call(source) = steps[call].op else {
         continue;
      };
      let fed = |from, to| {
         let mut passed = false;
         flow::follow(ix.isa, &steps[call + 1..=at], from, |step, holds| {
            if step.at == site {
               passed = holds(to);
            }
         });
         passed
      };
      if fed(ret, ptr) && len.is_none_or(|reg| fed(2, reg)) {
         found.push((caller.start, source));
      }
   }
   found
}

/// Whether the code stores `ptr` and `len` as it got them to adjacent words.
fn stores_text(steps: &[Step], ptr: Reg, len: Reg) -> bool {
   let mut live = 1_u32 << ptr | 1 << len;
   let mut stored = Vec::<(Reg, Reg, isize)>::new();
   for step in steps {
      let mut store = |value: Reg, base: Reg, offset: isize| {
         if live & 1 << value != 0 {
            stored.push((value, base, offset));
         }
      };
      match step.op {
         Op::Store {
            value: Value::Reg(value),
            base,
            offset,
            size: 8,
         } => store(value, base, offset),
         Op::StorePair {
            values: [first, second],
            base,
            offset,
            size: 8,
         } => {
            store(first, base, offset);
            store(second, base, offset + 8);
         },
         _ => {},
      }
      live &= !step.writes;
   }
   stored
      .iter()
      .any(|&(value, base, offset)| value == ptr && stored.contains(&(len, base, offset + 8)))
}

#[cfg(test)]
mod tests {
   use super::*;
   use crate::index::test_image::{
      BASE,
      macho,
   };

   // Synthetic Win64 functions. The registry, session parser and dispatch
   // all call the same decoder at offset zero.
   fn call(code: &mut Vec<u8>, target: i32) {
      let next = i32::try_from(code.len()).unwrap() + 5;
      code.push(0xE8);
      code.extend((target - next).to_le_bytes());
   }

   fn locate(code: Vec<u8>, starts: &[u8]) -> Found<ReadySource> {
      let image = macho(code, starts);
      let ix = Index::new(&image, Isa::X86_64 { win64: true });
      let parse = ready_parse(&ix, BASE + 3)?;
      ready_source(&ix, &parse)
   }

   fn decoder() -> Vec<u8> {
      let mut code = vec![0xC3; 3]; // decoder and two accessors
      for _ in 0..2 {
         call(&mut code, 0);
         code.push(0xC3);
      }
      code
   }

   #[test]
   fn direct_slice_still_uses_one_accessor() {
      let mut code = decoder();
      code.extend([0x48, 0x89, 0x13, 0x4C, 0x89, 0x43, 8]); // [rbx] = rdx, r8
      call(&mut code, 0);
      code.push(0xC3);
      call(&mut code, 1);
      code.extend([0x48, 0x89, 0xC2]); // rdx = rax
      call(&mut code, 15);
      code.push(0xC3);
      let source = locate(code, &[1, 1, 1, 1, 6, 6, 13]).unwrap();
      assert_eq!(source.handler, BASE + 28);
      assert_eq!(source.text, BASE + 1);
      assert_eq!(source.dispatch, None);
   }

   #[test]
   fn reader_requires_matching_reads_and_both_dispatch_words() {
      let mut code = decoder();
      call(&mut code, 0);
      code.push(0xC3);
      call(&mut code, 2);
      code.extend([0x49, 0x89, 0xD1, 0x49, 0x89, 0xC0]); // r9 = rdx, r8 = rax
      call(&mut code, 9);
      code.push(0xC3);
      let poll = |code: &mut Vec<u8>, second| {
         call(code, 1);
         code.extend([0x48, 0x81, 0xFA, 1, 0, 0x20, 0]); // cmp rdx, 2 MiB + 1
         call(code, second);
         code.extend([0x48, 0x89, 0x03, 0x48, 0x89, 0x53, 8]); // [rbx] = rax, rdx
         call(code, 15);
         code.push(0xC3);
      };
      let mut starts = vec![1, 1, 1, 1, 6, 6, 6, 17];
      let mut wrong = code.clone();
      poll(&mut wrong, 2);
      assert!(locate(wrong, &starts).is_err());
      poll(&mut code, 1);
      let source = locate(code.clone(), &starts).unwrap();
      assert_eq!(source.handler, BASE + 38);
      assert_eq!(source.text, BASE + 1);
      assert_eq!(source.dispatch, Some(BASE + 2));
      let mut wrong = code.clone();
      wrong[28] = 0xC1; // r9 = rax instead of rdx
      assert!(locate(wrong, &starts).is_err());
      poll(&mut code, 1);
      starts.push(30);
      assert!(locate(code, &starts).is_err());
   }
}
