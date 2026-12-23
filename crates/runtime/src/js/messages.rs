//! `phoenix.messages`, local-only messages.

use rquickjs::{
   CatchResultExt,
   Ctx,
   Exception,
   Function,
   Object,
   Value,
   function::Opt,
};
use serde_json::value::RawValue;

use crate::{
   js::{
      Registry,
      restart_budget,
   },
   local,
};

/// `phoenix.messages`, local-only messages.
pub fn messages_object<'js>(ctx: &Ctx<'js>) -> rquickjs::Result<Object<'js>> {
   let messages = Object::new(ctx.clone())?;
   messages.set(
      "addLocal",
      Function::new(
         ctx.clone(),
         |ctx: Ctx<'js>,
          channel_id: String,
          content: String,
          options: rquickjs::function::Opt<Object<'js>>| {
            let (author, guild_id, embeds) = match options.0 {
               Some(options) => {
                  (
                     options.get::<_, Option<String>>("author")?,
                     options.get::<_, Option<String>>("guildId")?,
                     options.get::<_, Option<Value<'js>>>("embeds")?,
                  )
               },
               None => (None, None, None),
            };
            let embeds = match embeds {
               Some(embeds) => {
                  ctx.json_stringify(embeds)?
                     .map(|json| json.to_string())
                     .transpose()?
               },
               None => None,
            };
            let embeds = RawValue::from_string(embeds.unwrap_or_else(|| "[]".to_owned()))
               .map_err(|err| Exception::throw_type(&ctx, &format!("embeds: {err}")))?;
            let options = local::Options {
               author:   author.as_deref().unwrap_or("Phoenix"),
               guild_id: guild_id.as_deref(),
               embeds:   &embeds,
            };
            local::add(&channel_id, &content, &options)
               .ok_or_else(|| Exception::throw_message(&ctx, "this build has no MESSAGE_CREATE"))
         },
      )?,
   )?;
   messages.set(
      "updateLocal",
      Function::new(ctx.clone(), |ctx: Ctx<'js>, message: Value<'js>| {
         let json = ctx
            .json_stringify(message)?
            .ok_or_else(|| Exception::throw_type(&ctx, "updateLocal needs a message object"))?
            .to_string()?;
         Ok::<_, rquickjs::Error>(local::update(json))
      })?,
   )?;
   messages.set(
      "deleteLocal",
      Function::new(ctx.clone(), |channel_id: String, id: String| {
         local::delete(&channel_id, &id)
      })?,
   )?;
   Ok(messages)
}

/// Whether a hook registered with `options` stops what it could not handle.
pub fn cancel_on_error(options: &Opt<Value<'_>>) -> rquickjs::Result<bool> {
   let options = options.0.as_ref().and_then(Value::as_object);
   let set = options.map(|options| options.get::<_, Option<bool>>("cancelOnError"));
   Ok(set.transpose()?.flatten().unwrap_or(false))
}

/// The context `onSend` hooks and commands get for a message to `channel_id`.
pub fn send_context<'js>(ctx: &Ctx<'js>, channel_id: &str) -> rquickjs::Result<Object<'js>> {
   let argument = Object::new(ctx.clone())?;
   argument.set("channelId", channel_id)?;
   #[cfg(not(any(target_os = "android", target_os = "ios")))]
   argument.set("currentUserId", Value::new_null(ctx.clone()))?;
   #[cfg(any(target_os = "android", target_os = "ios"))]
   argument.set(
      "currentUserId",
      crate::account::current_user().map(|id| id.to_string()),
   )?;
   // Desktop shows a wasm command's reply the same way.
   argument.set(
      "reply",
      Function::new(ctx.clone(), |text: String| crate::toast(&text))?,
   )?;
   Ok(argument)
}

/// `text` after every `phoenix.messages.onSend` hook, or `None` when one
/// cancels the send or one registered with `cancelOnError` fails.
#[must_use]
pub fn intercept_text(ctx: &Ctx<'_>, channel_id: &str, text: String) -> Option<String> {
   apply_send_hooks(ctx, text, || send_context(ctx, channel_id))
}

pub fn apply_send_hooks<'js>(
   ctx: &Ctx<'js>,
   text: String,
   context: impl FnOnce() -> rquickjs::Result<Object<'js>>,
) -> Option<String> {
   let interceptors = ctx.userdata::<Registry<'_>>().map_or_default(|registry| {
      registry
         .interceptors
         .borrow()
         .iter()
         .map(|(_, plugin, function, required)| (plugin.clone(), function.clone(), *required))
         .collect::<Vec<_>>()
   });
   if interceptors.is_empty() {
      return Some(text);
   }
   let argument = context().ok()?;
   let mut value = text;
   for (plugin, function, required) in interceptors {
      restart_budget(ctx);
      match function
         .call::<_, Value<'_>>((value.clone(), argument.clone()))
         .catch(ctx)
      {
         Ok(result) if result.as_bool() == Some(false) => return None,
         // The send does not wait, so what the hook means to do is not known.
         Ok(result) if required && result.is_promise() => {
            log::error!("[{plugin}] onSend: a hook with cancelOnError returned a promise");
            return None;
         },
         Ok(result) => {
            if let Some(text) = result.as_string().and_then(|text| text.to_string().ok()) {
               value = text;
            }
         },
         Err(err) => {
            log::error!("[{plugin}] onSend: {err}");
            if required {
               return None;
            }
         },
      }
   }
   Some(value)
}

#[cfg(test)]
mod tests {
   use phoenix_sigs::registry::GatewayRegistry;

   use super::*;
   use crate::js::Engine;

   #[test]
   fn a_failed_hook_cancels_the_send_only_when_it_asked_to() {
      let engine = Engine::new(&GatewayRegistry::default()).unwrap();
      let sent = |code: &str, required: bool| {
         engine.with(|ctx| {
            let hook = ctx.eval::<Function<'_>, _>(code).unwrap();
            let registry = ctx.userdata::<Registry<'_>>().unwrap();
            *registry.interceptors.borrow_mut() = vec![(0, "test".to_owned(), hook, required)];
            drop(registry);
            intercept_text(&ctx, "1", "hello".to_owned())
         })
      };
      let throws = "(() => { throw new Error('boom'); })";
      let spins = "(() => { for (;;) {} })";
      let rewrites = "((text) => `${text}!`)";
      assert_eq!(sent(throws, false).as_deref(), Some("hello"));
      assert_eq!(sent(throws, true), None);
      assert_eq!(sent(spins, true), None);
      assert_eq!(sent("(async () => 'late')", false).as_deref(), Some("hello"));
      assert_eq!(sent("(async () => 'late')", true), None);
      assert_eq!(sent(rewrites, true).as_deref(), Some("hello!"));
   }
}
