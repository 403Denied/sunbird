use std::{
   borrow::Cow,
   cell::RefCell,
};

use exports::sunbird::plugin::{
   messages_handler::Verdict as SendVerdict,
   rewrite_handler::Verdict as RewriteVerdict,
};
use sunbird::plugin::{
   discord::{
      self,
      Method,
      Request,
      Response,
      Route,
   },
   discord_write,
   entities::{
      Body,
      Message,
   },
   gateway::{
      self,
      Filter,
      Payload,
   },
   messages,
   rewrite,
   types::Place,
};
use sunbird_sdk::{
   Api,
   Event,
};

struct State {
   _create:   gateway::Subscription,
   _update:   gateway::Subscription,
   _messages: discord::Interceptor,
   _send:     messages::SendHook,
}

thread_local! {
   static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

struct UnindentCode;

#[sunbird_sdk::plugin(
   grants: [rewrite, discord_write, messages],
   description: "Removes shared leading indentation from fenced code blocks",
   version: "1.0.0",
   author: "luci.78",
)]
impl Plugin for UnindentCode {
   async fn init() -> Result<(), String> {
      let empty = Filter {
         channel: None,
         guild:   None,
         author:  None,
      };
      STATE.set(Some(State {
         _create:   rewrite::intercept(0, Event::MessageCreate.name(), empty)?,
         _update:   rewrite::intercept(0, Event::MessageUpdate.name(), empty)?,
         _messages: discord_write::intercept_responses(0, &Route {
            method:   Some(Method::Get),
            endpoint: Api::Messages.into(),
         }),
         _send:     messages::hook_send(0),
      }));
      Ok(())
   }

   fn rewrite(_tag: u32, payload: &Payload) -> RewriteVerdict {
      if let Some(message) = payload.message() {
         unindent_message(&message);
      }
      RewriteVerdict::Keep
   }

   async fn discord_rewrite_response(
      _tag: u32,
      _request: Request,
      status: u16,
      body: &Body,
   ) -> Option<Response> {
      if status != 200 {
         return None;
      }
      body.messages().iter().for_each(unindent_message);
      None
   }

   fn send(_tag: u32, text: String, _place: Place) -> SendVerdict {
      unindent(&text).map_or(SendVerdict::Keep, SendVerdict::Replace)
   }
}

fn unindent_message(message: &Message) {
   if let Some(next) = message.content().as_deref().and_then(unindent) {
      let _ = message.set_content(&next);
   }
}

/// Finds the next run of at least `min_ticks` backticks starting at or after
/// `from`, returning `(start, len)`.
fn next_fence(bytes: &[u8], from: usize, min_ticks: usize) -> Option<(usize, usize)> {
   let mut i = from;
   while i < bytes.len() {
      if bytes[i] == b'`' {
         let start = i;
         while i < bytes.len() && bytes[i] == b'`' {
            i += 1;
         }
         if i - start >= min_ticks {
            return Some((start, i - start));
         }
      } else {
         i += 1;
      }
   }
   None
}

fn unindent(text: &str) -> Option<String> {
   if !text.contains("```") {
      return None;
   }
   let bytes = text.as_bytes();
   let mut out = String::with_capacity(text.len());
   let mut cursor = 0;
   let mut changed = false;

   while let Some((open_start, open_len)) = next_fence(bytes, cursor, 3) {
      let Some((close_start, close_len)) = next_fence(bytes, open_start + open_len, open_len)
      else {
         break;
      };
      let block_end = close_start + close_len;
      let block = &text[open_start..block_end];
      let rewritten = unindent_fence(block, close_len);
      changed |= rewritten != block;
      out.push_str(&text[cursor..open_start]);
      out.push_str(&rewritten);
      cursor = block_end;
   }

   if !changed {
      return None;
   }
   out.push_str(&text[cursor..]);
   Some(out)
}

fn unindent_fence(block: &str, close_ticks: usize) -> Cow<'_, str> {
   let Some((header, rest)) = block.split_once('\n') else {
      return Cow::Borrowed(block);
   };
   let closing_ticks = &block[block.len() - close_ticks..];
   let (body, closing) = match rest.rsplit_once('\n') {
      Some((body, last)) if last.trim_start_matches([' ', '\t']) == closing_ticks => {
         (body, Some(closing_ticks))
      },
      _ => (rest, None),
   };
   let unindented = unindent_block(body);
   if matches!(unindented, Cow::Borrowed(_))
      && closing.is_none_or(|ticks| rest.ends_with(&format!("\n{ticks}")))
   {
      return Cow::Borrowed(block);
   }
   let mut out = String::with_capacity(block.len());
   out.push_str(header);
   out.push('\n');
   out.push_str(&unindented);
   if let Some(ticks) = closing {
      out.push('\n');
      out.push_str(ticks);
   }
   Cow::Owned(out)
}

fn leading_width(line: &str) -> usize {
   let mut width = 0;
   for byte in line.bytes() {
      match byte {
         b' ' => width += 1,
         b'\t' => width += 2,
         _ => break,
      }
   }
   width
}

fn strip_columns(line: &str, mut cols: usize) -> Cow<'_, str> {
   let bytes = line.as_bytes();
   let mut at = 0;
   while cols > 0 && at < bytes.len() {
      match bytes[at] {
         b' ' => {
            cols -= 1;
            at += 1;
         },
         b'\t' if cols >= 2 => {
            cols -= 2;
            at += 1;
         },
         b'\t' => {
            let mut out = String::with_capacity(line.len() - at);
            out.push(' ');
            out.push_str(&line[at + 1..]);
            return Cow::Owned(out);
         },
         _ => break,
      }
   }
   Cow::Borrowed(&line[at..])
}

fn unindent_block(s: &str) -> Cow<'_, str> {
   let Some(min_indent) = s
      .split('\n')
      .filter(|line| !line.trim_matches([' ', '\t', '\r']).is_empty())
      .map(leading_width)
      .min()
      .filter(|&n| n > 0)
   else {
      return Cow::Borrowed(s);
   };

   let mut out = String::with_capacity(s.len());
   for (index, line) in s.split('\n').enumerate() {
      if index > 0 {
         out.push('\n');
      }
      out.push_str(&strip_columns(line, min_indent));
   }
   Cow::Owned(out)
}
