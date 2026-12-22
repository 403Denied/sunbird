//! Deleting messages without Discord's confirmation, for the
//! `no-delete-confirm` tweak: its own Delete runs as if Shift were held
//! ([`phoenix_sigs::locate::chat::delete_command`]).

use std::sync::{
   OnceLock,
   atomic::{
      AtomicBool,
      Ordering,
   },
};

use phoenix_hook::image::Image;

/// `run(pane, command, message id, skip, window, app)`.
type RunFn = unsafe extern "C" fn(usize, u8, u64, bool, usize, usize);
/// `run(&mut (pane, window, app), command, message id, skip)`.
type GroupedFn = unsafe extern "C" fn(usize, u8, u64, bool);

/// Discord's command runner.
struct Runner<F> {
   run:    F,
   /// The number Delete has there.
   delete: u8,
}

static RUNNER: OnceLock<Runner<RunFn>> = OnceLock::new();
static GROUPED: OnceLock<Runner<GroupedFn>> = OnceLock::new();
static SKIP: AtomicBool = AtomicBool::new(false);

pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   const LABEL: &str = "delete confirm: hook failed";
   let found = match crate::located::DELETE_COMMAND.get(ix) {
      Ok(found) => found,
      Err(err) => {
         log::warn!("delete confirm: {err}, deleting always asks");
         return;
      },
   };
   let delete = found.command;
   // SAFETY: before Discord's threads. The locator checks whether the
   // context is grouped, and each detour forwards its exact arguments.
   unsafe {
      if found.grouped {
         if let Some(run) =
            crate::hook::<GroupedFn>(image, found.run, grouped as *const () as usize, LABEL)
         {
            let _ = GROUPED.set(Runner { run, delete });
         }
      } else if let Some(run) =
         crate::hook::<RunFn>(image, found.run, run_detour as *const () as usize, LABEL)
      {
         let _ = RUNNER.set(Runner { run, delete });
      }
   }
}

pub fn ready() -> bool {
   RUNNER.get().is_some() || GROUPED.get().is_some()
}

pub fn skip(on: bool) {
   SKIP.store(on, Ordering::Relaxed);
}

impl<F> Runner<F> {
   fn modifier(&self, command: u8, held: bool) -> bool {
      held || command == self.delete && SKIP.load(Ordering::Relaxed)
   }
}

unsafe extern "C" fn grouped(context: usize, command: u8, message: u64, skip: bool) {
   let runner = GROUPED.wait();
   // SAFETY: forwards the borrowed context unchanged, on the same stack.
   unsafe { (runner.run)(context, command, message, runner.modifier(command, skip)) };
}

unsafe extern "C" fn run_detour(
   pane: usize,
   command: u8,
   message: u64,
   skip: bool,
   window: usize,
   app: usize,
) {
   let runner = RUNNER.wait();
   let skip = runner.modifier(command, skip);
   // SAFETY: forwards the runner's own arguments, `skip` as Shift sets it.
   unsafe { (runner.run)(pane, command, message, skip, window, app) };
}

#[cfg(test)]
mod tests {
   #[test]
   fn preserves_discords_confirmation_by_default() {
      let runner = super::Runner {
         run:    (),
         delete: 12,
      };
      for command in [0, 1, runner.delete] {
         assert!(!runner.modifier(command, false));
         assert!(runner.modifier(command, true));
      }
   }
}
