//! GPUI passes a single color from a text run to each glyph. Give a gradient
//! a nearby color in that slot, and substitute the sampled color at paint.
//! Registration and paint both run on the UI thread.
use std::{
   cell::RefCell,
   collections::HashMap,
};

use phoenix_themes::{
   Color,
   color::Hsla,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Ramp(Color, Color, Option<Color>);

impl Ramp {
   fn sample(self, t: f32) -> Color {
      match self.2 {
         None => self.0.mix(self.1, t),
         Some(_) if t <= 0.5 => self.0.mix(self.1, t * 2.0),
         Some(end) => self.1.mix(end, t.mul_add(2.0, -1.0)),
      }
   }
}

#[derive(Default)]
struct Paint {
   ramps:      HashMap<u32, Ramp>,
   #[cfg(any(x86_desktop, all(target_os = "macos", target_arch = "aarch64")))]
   mentions:   std::collections::HashSet<(u32, u64)>,
   last_color: Option<([u32; 4], u32)>,
   redraw:     bool,
   widths:     HashMap<(usize, u32, u32, u32), f32>,
   run:        Option<Run>,
}

struct Run {
   window: usize,
   key:    u32,
   y:      f32,
   start:  f32,
   last:   f32,
   width:  f32,
}

thread_local! {
   static PAINT: RefCell<Paint> = RefCell::default();
}

pub fn registered() -> bool {
   PAINT.with_borrow(|paint| !paint.ramps.is_empty())
}

pub fn wanted() -> bool {
   if !registered() {
      return false;
   }
   #[cfg(any(x86_desktop, all(target_os = "macos", target_arch = "aarch64")))]
   let labels = crate::role_colors::active();
   #[cfg(not(any(x86_desktop, all(target_os = "macos", target_arch = "aarch64"))))]
   let labels = false;
   if super::supported()
      && (labels || phoenix_runtime::wasm_decorates(phoenix_runtime::Decoration::MessageText))
   {
      return true;
   }
   PAINT.take();
   false
}

/// Normal text can carry a one-step alpha marker. Mention pills accept
/// only RGB, so reserve a nearby shade distinct from the actual role.
pub fn text(primary: Color, stops: [Option<Color>; 2], message: Option<u64>) -> u32 {
   let Some(second) = stops[0] else {
      return primary.to_rgba_u32();
   };
   if primary.a == 0 || !super::supported() {
      return primary.to_rgba_u32();
   }
   let (key, first) = PAINT.with_borrow_mut(|paint| {
      let first = paint.ramps.is_empty();
      let key = paint.insert(Ramp(primary, second, stops[1]), message.is_some());
      #[cfg(any(x86_desktop, all(target_os = "macos", target_arch = "aarch64")))]
      if let Some(id) = message
         && key != primary.to_rgba_u32()
      {
         if paint.mentions.len() >= 4096 {
            paint.mentions.clear();
         }
         paint.mentions.insert((key, id));
      }
      (key, first)
   });
   if first {
      crate::mana_theme::request_apply();
   }
   key
}

impl Paint {
   fn insert(&mut self, ramp: Ramp, mention: bool) -> u32 {
      let base = ramp.0.to_rgba_u32();
      let tag = if mention {
         base ^ 0x0101_0100
      } else {
         base - 1
      };
      // Keep a solid fallback close to the primary, even if a cached run
      // outlives its registration. Never replace another ramp with this RGB.
      // Toggle the second-lowest bit of each RGB channel independently.
      for bits in 0..8_u32 {
         let key = tag ^ ((bits & 1) << 9) ^ ((bits & 2) << 16) ^ ((bits & 4) << 23);
         if mention && key == 255 {
            continue;
         }
         if let Some(old) = self.ramps.get(&key) {
            if *old == ramp {
               return key;
            }
         } else if self.ramps.len() < 2048 {
            self.ramps.insert(key, ramp);
            return key;
         }
      }
      base
   }

   // GPUI paints consecutive glyphs without supplying a run width. Measure
   // their actual positions once, then span the first to last glyph on the
   // next redraw. Line breaks and intervening uncolored glyphs start anew.
   fn sample(&mut self, window: usize, x: f32, y: f32, key: u32) -> Option<Color> {
      let start = self.run.as_ref().is_none_or(|run| {
         run.window != window
            || run.key != key
            || (run.y - y).abs() > 1.0
            || x < run.last
            || x - run.last > 64.0
      });
      if start && let Some(run) = self.run.take() {
         self.widths.insert(
            (run.window, run.key, run.start.to_bits(), run.y.to_bits()),
            run.last - run.start,
         );
      }
      let ramp = self.ramps.get(&key)?;
      if start {
         if self.widths.len() >= 4096 {
            self.widths.clear();
         }
         let width = self
            .widths
            .get(&(window, key, x.to_bits(), y.to_bits()))
            .copied()
            .unwrap_or(0.0);
         self.run = Some(Run {
            window,
            key,
            y,
            start: x,
            last: x,
            width,
         });
      }
      let run = self.run.as_mut()?;
      let dx = x - run.start;
      if dx > 0.0 && run.width == 0.0 && run.last <= run.start {
         self.redraw = true;
      }
      run.last = x;
      let width = if run.width > 0.0 { run.width } else { 64.0 };
      Some(ramp.sample(dx / width))
   }
}

/// # Safety
/// The window is the live window passed to `paint_glyph`.
pub unsafe fn glyph(window: usize, left: f32, top: f32, hsla: [f32; 4]) -> Option<[f32; 4]> {
   PAINT.with_borrow_mut(|paint| {
      let bits = hsla.map(f32::to_bits);
      let key = match paint.last_color {
         Some((last, key)) if last == bits => key,
         _ => {
            let [h, s, l, a] = hsla;
            let key = Color::from_hsla(Hsla { h, s, l, a }).to_rgba_u32();
            paint.last_color = Some((bits, key));
            key
         },
      };
      // Only pills use opaque RGB keys. Require their enclosing message
      // or composer too, so a matching solid role elsewhere stays solid.
      #[cfg(any(x86_desktop, all(target_os = "macos", target_arch = "aarch64")))]
      if key & 255 == 255 && paint.ramps.contains_key(&key) {
         // SAFETY: the caller's live GPUI window.
         let stack = unsafe { super::FOUND.get()?.stack(window) }?;
         if !crate::role_colors::reads_rows()
            || !(stack
               .words()
               .any(|id| id != 0 && paint.mentions.contains(&(key, id)))
               || (paint.mentions.contains(&(key, 0))
                  && stack.names(0).any(|name| name == b"composer-field")))
         {
            paint.run = None;
            return None;
         }
      }
      let color = paint.sample(window, left, top, key)?;
      if std::mem::take(&mut paint.redraw) {
         crate::accessories::invalidate_discord_windows();
      }
      Some(crate::mana_theme::color_to_hsla(color, None))
   })
}

#[cfg(test)]
mod tests {
   use super::*;

   const RED: Color = Color::rgba(255, 0, 0, 255);
   const BLUE: Color = Color::rgba(0, 0, 255, 255);
   const GREEN: Color = Color::rgba(0, 255, 0, 255);

   #[test]
   fn stops_span_the_drawn_width_and_restart_on_new_lines() {
      let mut paint = Paint::default();
      let key = paint.insert(Ramp(RED, GREEN, Some(BLUE)), false);
      for x in [5.0, 8.0, 15.0, 25.0] {
         paint.sample(1, x, 10.0, key);
      }
      assert!(std::mem::take(&mut paint.redraw));
      assert_eq!(paint.sample(1, 5.0, 10.0, key), Some(RED));
      assert_eq!(paint.sample(1, 15.0, 10.0, key), Some(GREEN));
      assert_eq!(paint.sample(1, 25.0, 10.0, key), Some(BLUE));
      assert!(!paint.redraw);
      assert_eq!(paint.sample(1, 30.0, 30.0, key), Some(RED));
      assert_eq!(paint.sample(1, 40.0, 30.0, RED.to_rgba_u32()), None);
      assert_eq!(paint.sample(1, 45.0, 30.0, key), Some(RED));
   }

   #[test]
   fn glyph_sampling_preserves_themes_alpha_and_only_paints_tagged_text() {
      let base = Color::rgba(23, 76, 254, 148);
      let ramp = Ramp(base, Color::rgba(252, 110, 31, 148), None);
      let tag = PAINT.with_borrow_mut(|p| p.insert(ramp, false));
      let hsla = |color| crate::mana_theme::color_to_hsla(color, None);
      // SAFETY: neither key is opaque, so the window is never read.
      unsafe {
         assert_eq!(glyph(0, 0.0, 0.0, hsla(base)), None);
         assert_eq!(
            glyph(0, 0.0, 0.0, hsla(Color::from_rgba_u32(tag))),
            Some(hsla(base))
         );
      }
      PAINT.take();
   }

   #[test]
   fn shared_primary_does_not_merge_gradients_or_solid_text() {
      let mut paint = Paint::default();
      let first = Ramp(RED, BLUE, None);
      let second = Ramp(RED, GREEN, None);
      let a = paint.insert(first, false);
      let b = paint.insert(second, false);
      assert_eq!(paint.insert(first, false), a);
      assert_ne!(a, b);
      assert_eq!(paint.ramps[&a].sample(0.5), Color::rgba(128, 0, 128, 255));
      assert_eq!(paint.ramps[&b].sample(1.0), GREEN);
      assert_ne!(paint.insert(first, true), RED.to_rgba_u32());
      assert!(!paint.ramps.contains_key(&text(RED, [None; 2], None)));
   }
}
