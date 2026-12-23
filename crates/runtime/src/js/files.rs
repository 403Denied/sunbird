//! `phoenix.files`, new files on the user's disk.

use std::sync::atomic::{
   AtomicBool,
   Ordering,
};

use rquickjs::{
   Ctx,
   Exception,
   Function,
   Object,
   Value,
};

use crate::{
   js::{
      background::{
         Settlement,
         in_background,
      },
      http::bytes_of,
   },
   wasm::files::save_bytes,
};

/// One Save As dialog at a time, so a burst never holds a thread per call.
static ASKING: AtomicBool = AtomicBool::new(false);

struct Asking;

impl Asking {
   fn start() -> Option<Self> {
      (!ASKING.swap(true, Ordering::AcqRel)).then(|| Self)
   }
}

impl Drop for Asking {
   fn drop(&mut self) {
      ASKING.store(false, Ordering::Release);
   }
}

/// `phoenix.files`, which writes new files where the user says.
pub fn files_object<'js>(ctx: &Ctx<'js>, plugin: &str) -> rquickjs::Result<Object<'js>> {
   let files = Object::new(ctx.clone())?;
   let owner = plugin.to_owned();
   files.set(
      "saveAs",
      Function::new(
         ctx.clone(),
         move |ctx: Ctx<'js>, suggested: String, data: Value<'js>| {
            let asking = Asking::start().ok_or_else(|| {
               Exception::throw_message(&ctx, "a Save As dialog is open already")
            })?;
            let text = data.as_string().map(rquickjs::String::to_string);
            let bytes = match text.transpose()? {
               Some(text) => text.into_bytes(),
               None => {
                  bytes_of(&data).ok_or_else(|| {
                     Exception::throw_type(&ctx, "saveAs takes a string or a Uint8Array")
                  })?
               },
            };
            if bytes.len() > crate::fetch::LIMIT {
               return Err(Exception::throw_message(
                  &ctx,
                  "saveAs data exceeds the 64 MiB limit",
               ));
            }
            in_background(&ctx, &owner, move || {
               let _asking = asking;
               Settlement::Saved(save_bytes(&suggested, &bytes))
            })
         },
      )?,
   )?;
   Ok(files)
}
