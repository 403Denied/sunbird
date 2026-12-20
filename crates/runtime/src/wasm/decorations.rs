//! `ui.decorate`: what wasm plugins draw beside Discord's messages, names,
//! channels and server tooltips, asked for per item by the platforms'
//! drawing workers.

use std::sync::{
   Mutex,
   Weak,
   atomic::{
      AtomicU64,
      AtomicUsize,
      Ordering,
   },
};

use wasmtime::component::Resource;

use crate::{
   Decoration,
   Glyph,
   Piece,
   Rendered,
   WasmDecorator,
   wasm::{
      Guest,
      bindings::sunbird::plugin::ui,
      imports::refusal,
      lock,
      session::{
         Busy,
         Session,
      },
   },
};

struct Registration {
   decorator: WasmDecorator,
   session:   Weak<Session>,
   tag:       u32,
}

static REGISTRATIONS: Mutex<Vec<Registration>> = Mutex::new(Vec::new());
/// Registrations per [`Decoration`], read on Discord's render paths without
/// the lock.
static COUNTS: [AtomicUsize; 17] = [const { AtomicUsize::new(0) }; 17];

const fn slot(decoration: Decoration) -> usize {
   match decoration {
      Decoration::MessageContent => 0,
      Decoration::MessageHeader => 1,
      Decoration::MemberName => 2,
      Decoration::AuthorName => 3,
      Decoration::ChannelStart => 4,
      Decoration::ChannelEnd => 5,
      Decoration::ServerTooltip => 6,
      Decoration::ProfileSection => 7,
      Decoration::MessageContentMarkup => 8,
      Decoration::MessageText => 9,
      Decoration::MessageEdits => 10,
      Decoration::MessageRow => 11,
      Decoration::MessageToolbar => 12,
      Decoration::MessageMedia => 13,
      Decoration::MessageMark => 14,
      Decoration::ComposerCount => 15,
      Decoration::TimeoutTooltip => 16,
   }
}

/// The places `ui.decorate` takes by name. Profile sections come through
/// `add-profile-section` instead.
#[must_use]
pub fn named(name: &str) -> Option<Decoration> {
   Some(match name {
      "message-content" => Decoration::MessageContent,
      "message-content-markup" => Decoration::MessageContentMarkup,
      "message-header" => Decoration::MessageHeader,
      "message-mark" => Decoration::MessageMark,
      "timeout-tooltip" => Decoration::TimeoutTooltip,
      "message-text" => Decoration::MessageText,
      "member-name" => Decoration::MemberName,
      "author-name" => Decoration::AuthorName,
      "channel-start" => Decoration::ChannelStart,
      "channel-end" => Decoration::ChannelEnd,
      "server-tooltip" => Decoration::ServerTooltip,
      "message-edits" => Decoration::MessageEdits,
      "message-row" => Decoration::MessageRow,
      "message-toolbar" => Decoration::MessageToolbar,
      "message-media" => Decoration::MessageMedia,
      "composer-count" => Decoration::ComposerCount,
      _ => return None,
   })
}

/// A plugin's registration, which it takes down when dropped.
pub struct Decorator(WasmDecorator);

impl Drop for Decorator {
   fn drop(&mut self) {
      lock(&REGISTRATIONS).retain(|registration| registration.decorator.id != self.0.id);
      COUNTS[slot(self.0.decoration)].fetch_sub(1, Ordering::AcqRel);
      if let Some(platform) = crate::platform() {
         platform.decorator_removed(&self.0);
      }
   }
}

impl Guest {
   pub(crate) fn add_decorator(
      &mut self,
      tag: u32,
      decoration: Decoration,
      priority: i32,
      title: String,
   ) -> Result<Resource<Decorator>, ui::UiError> {
      static NEXT: AtomicU64 = AtomicU64::new(1);
      if let Some(platform) = crate::platform() {
         platform.supports_decoration(decoration).map_err(refusal)?;
      }
      let id = NEXT.fetch_add(1, Ordering::Relaxed);
      let decorator = WasmDecorator {
         id,
         plugin: self.plugin.name.clone(),
         decoration,
         priority,
         title,
      };
      let resource = self
         .table
         .push(Decorator(decorator.clone()))
         .map_err(|_| ui::UiError::Failed)?;
      COUNTS[slot(decorator.decoration)].fetch_add(1, Ordering::AcqRel);
      lock(&REGISTRATIONS).push(Registration {
         decorator: decorator.clone(),
         session: self.session.clone(),
         tag,
      });
      if let Some(platform) = crate::platform() {
         platform.decorator_added(&decorator);
      }
      Ok(resource)
   }
}

impl ui::HostDecorator for Guest {
   fn invalidate(&mut self, decorator: Resource<Decorator>, id: Option<u64>) {
      if let Ok(decorator) = self.table.get(&decorator)
         && let Some(platform) = crate::platform()
      {
         platform.redecorate(&decorator.0, id);
      }
   }

   fn drop(&mut self, decorator: Resource<Decorator>) -> wasmtime::Result<()> {
      self.table.delete(decorator)?;
      Ok(())
   }
}

#[must_use]
pub fn active(decoration: Decoration) -> bool {
   COUNTS[slot(decoration)].load(Ordering::Acquire) > 0
}

/// How often [`render`] asks a decorator whose plugin was busy, each ask
/// waiting on the plugin as long as a blocking hook does.
const BUSY_TRIES: usize = 8;

/// What `ask` gives for each of `decorators`. One that is busy is asked again
/// once the others were, [`BUSY_TRIES`] times at most, since what a row
/// draws is kept and a decorator that was skipped would stay undrawn on it.
/// What they give keeps the order of `decorators`, whichever was busy.
fn settle<T>(decorators: Vec<u64>, mut ask: impl FnMut(u64) -> Result<Option<T>, Busy>) -> Vec<T> {
   let mut answers = decorators
      .into_iter()
      .map(|decorator| (decorator, Err(Busy)))
      .collect::<Vec<_>>();
   for _ in 0..BUSY_TRIES {
      let mut busy = false;
      for (decorator, answer) in &mut answers {
         if answer.is_err() {
            *answer = ask(*decorator);
            busy |= answer.is_err();
         }
      }
      if !busy {
         break;
      }
   }
   answers
      .into_iter()
      .filter_map(|(_, answer)| answer.ok().flatten())
      .collect()
}

/// What each plugin decorating at `decoration` draws for `id`, by priority.
/// Blocks on each plugin, and on a busy one more than once.
#[must_use]
pub fn render(decoration: Decoration, id: u64) -> Vec<Rendered> {
   // Plugins may register or drop decorators, so the lock goes before calling them.
   let decorators = lock(&REGISTRATIONS)
      .iter()
      .filter(|registration| registration.decorator.decoration == decoration)
      .map(|registration| registration.decorator.id)
      .collect::<Vec<_>>();
   let mut drawn = settle(decorators, |decorator| render_one(decorator, id));
   drawn.sort_by_key(|rendered| rendered.priority);
   drawn
}

/// The session of the plugin that registered `decorator`, while it is
/// registered.
pub(crate) fn owner(decorator: u64) -> Option<Weak<Session>> {
   lock(&REGISTRATIONS)
      .iter()
      .find(|registration| registration.decorator.id == decorator)
      .map(|registration| registration.session.clone())
}

/// Non-blocking variant of [`render`]: returns `None` if any active decorator's
/// plugin store is currently busy so the caller can fall back to a worker.
#[must_use]
pub fn try_render(decoration: Decoration, id: u64) -> Option<Vec<Rendered>> {
   if !active(decoration) {
      return Some(Vec::new());
   }
   let decorators = lock(&REGISTRATIONS)
      .iter()
      .filter(|registration| registration.decorator.decoration == decoration)
      .map(|registration| registration.decorator.id)
      .collect::<Vec<_>>();
   let mut drawn = Vec::new();
   for decorator in decorators {
      if let Some(rendered) = render_one_with(decorator, id, false).ok()? {
         drawn.push(rendered);
      }
   }
   drawn.sort_by_key(|rendered| rendered.priority);
   Some(drawn)
}

/// What `decorator` draws for `id`, or [`Busy`] when another step held its
/// store too long.
///
/// `None` when it draws nothing or its plugin is gone, stopped or trapped.
/// Plugins may register or drop decorators, so the lock goes before calling
/// them.
pub fn render_one(decorator: u64, id: u64) -> Result<Option<Rendered>, Busy> {
   render_one_with(decorator, id, true)
}

fn render_one_with(decorator: u64, id: u64, wait: bool) -> Result<Option<Rendered>, Busy> {
   let Some((session, tag, priority, decoration)) = lock(&REGISTRATIONS)
      .iter()
      .find(|registration| registration.decorator.id == decorator)
      .map(|registration| {
         (
            registration.session.clone(),
            registration.tag,
            registration.decorator.priority,
            registration.decorator.decoration,
         )
      })
   else {
      return Ok(None);
   };
   let Some(session) = session.upgrade() else {
      return Ok(None);
   };
   let call = async |accessor: &wasmtime::component::Accessor<crate::wasm::Guest>,
                     exports: &crate::wasm::Exports| match exports.ui.as_ref() {
      Some(handler) => handler.call_render(accessor, tag, id).await,
      None => Ok(None),
   };
   let Some(Some(rendered)) =
      session.blocking_or_busy(wait, format_args!("render {decoration:?}"), call)?
   else {
      return Ok(None);
   };
   let pieces = rendered
      .pieces
      .into_iter()
      .map(|piece| {
         Piece {
            text:  piece.text,
            color: piece.color,
            icons: piece.icons.into_iter().map(Glyph::from).collect(),
         }
      })
      .filter(|piece| {
         !piece.text.is_empty()
            || !piece.icons.is_empty()
            || (decoration == Decoration::MessageText && piece.color.is_some())
      })
      .collect::<Vec<_>>();
   // Answering at all is what hides a toolbar's buttons and grays pictures.
   let draws = !pieces.is_empty()
      || rendered.tint.is_some()
      || matches!(
         decoration,
         Decoration::MessageToolbar | Decoration::MessageMedia
      );
   Ok(draws.then_some(Rendered {
      priority,
      pieces,
      tint: rendered.tint,
      decorator,
   }))
}

impl From<ui::Glyph> for Glyph {
   fn from(glyph: ui::Glyph) -> Self {
      let (frames, frame_ms) = match glyph.art {
         ui::GlyphArt::Svg(svg) => (vec![svg], 100),
         ui::GlyphArt::Frames(frames) => (frames.svgs, frames.frame_ms),
      };
      Self {
         frames,
         frame_ms,
         color: glyph.color,
         uri: glyph.uri,
      }
   }
}

#[cfg(test)]
mod tests {
   use super::*;

   #[test]
   fn a_busy_decorator_is_asked_again() {
      let mut asks = Vec::new();
      let drawn = settle(vec![1, 2, 3], |decorator| {
         asks.push(decorator);
         let asked = asks.iter().filter(|asked| **asked == decorator).count();
         match decorator {
            // Busy for its first two asks.
            1 if asked < 3 => Err(Busy),
            // Draws nothing.
            2 => Ok(None),
            _ => Ok(Some(decorator)),
         }
      });
      assert_eq!(drawn, [1, 3], "the busy one draws in its place once its plugin is free");
      assert_eq!(asks, [1, 2, 3, 1, 1], "only the busy one is asked again");
   }

   #[test]
   fn drawings_keep_the_order_of_their_decorators() {
      // How many asks each decorator is busy for.
      for busy in [[0, 0, 0], [2, 1, 0], [1, 0, 2], [0, 3, 1]] {
         let mut left = busy;
         let drawn = settle(vec![0, 1, 2], |decorator| {
            let left = &mut left[usize::try_from(decorator).expect("an index")];
            if *left > 0 {
               *left -= 1;
               return Err(Busy);
            }
            Ok(Some(decorator))
         });
         assert_eq!(drawn, [0, 1, 2], "busy for {busy:?}");
      }
   }

   #[test]
   fn a_decorator_that_stays_busy_is_given_up() {
      let mut asks = 0;
      let drawn = settle(vec![1, 2], |decorator| {
         if decorator == 1 {
            asks += 1;
            return Err(Busy);
         }
         Ok(Some(decorator))
      });
      assert_eq!(drawn, [2]);
      assert_eq!(asks, BUSY_TRIES);
   }
}
