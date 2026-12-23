//! `phoenix.fetch` and `phoenix.discord`.

use std::sync::{
   Arc,
   atomic::{
      AtomicBool,
      Ordering,
   },
};

use rquickjs::{
   Ctx,
   Exception,
   Function,
   Object,
   TypedArray,
   Value,
   function::Opt,
};

use crate::{
   discord,
   fetch,
   js::{
      background::{
         Settlement,
         in_background,
      },
      intercept::add_discord_hooks,
      state,
   },
   permissions::{
      Permission,
      Permissions,
   },
   store,
};

/// `{status, ok, text(), json(), bytes()}`, a subset of the web's `Response`.
pub fn response_object<'js>(
   ctx: &Ctx<'js>,
   response: &fetch::Response,
) -> rquickjs::Result<Object<'js>> {
   let object = Object::new(ctx.clone())?;
   object.set("status", response.status)?;
   object.set("ok", (200..300).contains(&response.status))?;
   let body = Arc::<[u8]>::from(response.body.as_slice());
   let text = Arc::clone(&body);
   object.set(
      "text",
      Function::new(ctx.clone(), move || {
         String::from_utf8_lossy(&text).into_owned()
      })?,
   )?;
   let json = Arc::clone(&body);
   object.set(
      "json",
      Function::new(ctx.clone(), move |ctx: Ctx<'js>| {
         ctx.json_parse(String::from_utf8_lossy(&json).into_owned())
      })?,
   )?;
   object.set(
      "bytes",
      Function::new(ctx.clone(), move |ctx: Ctx<'js>| {
         TypedArray::<u8>::new_copy(ctx, &body)
      })?,
   )?;
   Ok(object)
}

/// The bytes of a `Uint8Array`, `None` for any other value.
pub fn bytes_of(value: &Value<'_>) -> Option<Vec<u8>> {
   let array = value.as_object()?.as_typed_array::<u8>()?;
   // SAFETY: the bytes are copied before any script runs again, so nothing
   // detaches or writes the buffer while they are borrowed.
   unsafe { array.as_bytes() }.map(<[u8]>::to_vec)
}

/// A fetch-style `{method, headers, body}`. A string or a `Uint8Array` body is
/// sent as it is, any other as JSON.
struct Init {
   method:  String,
   headers: Vec<(String, String)>,
   body:    Option<Vec<u8>>,
}

impl Init {
   /// Reads `init`. A `body` that is given wins over the one in `init`.
   fn read<'js>(
      ctx: &Ctx<'js>,
      init: Option<Object<'js>>,
      body: Option<Value<'js>>,
   ) -> rquickjs::Result<Self> {
      let mut out = Self {
         method:  "GET".to_owned(),
         headers: Vec::new(),
         body:    None,
      };
      let body = body.filter(|body| !body.is_undefined() && !body.is_null());
      let Some(init) = init else {
         if let Some(body) = body {
            out.set_body(ctx, body)?;
         }
         return Ok(out);
      };
      if let Some(method) = init.get::<_, Option<String>>("method")? {
         out.method = method.to_ascii_uppercase();
      }
      if let Some(headers) = init.get::<_, Option<Object<'js>>>("headers")? {
         out.headers = headers
            .props::<String, String>()
            .collect::<rquickjs::Result<_>>()?;
      }
      let body = body.map_or_else(|| init.get("body"), Ok)?;
      out.set_body(ctx, body)?;
      Ok(out)
   }

   fn set_body<'js>(&mut self, ctx: &Ctx<'js>, body: Value<'js>) -> rquickjs::Result<()> {
      if body.is_undefined() || body.is_null() {
         return Ok(());
      }
      if let Some(text) = body.as_string() {
         self.body = Some(text.to_string()?.into_bytes());
         return Ok(());
      }
      if let Some(bytes) = bytes_of(&body) {
         self.body = Some(bytes);
         return Ok(());
      }
      if !self
         .headers
         .iter()
         .any(|(name, _)| name.eq_ignore_ascii_case("content-type"))
      {
         self
            .headers
            .push(("Content-Type".to_owned(), "application/json".to_owned()));
      }
      self.body = ctx
         .json_stringify(body)?
         .map(|json| json.to_string())
         .transpose()?
         .map(String::into_bytes);
      Ok(())
   }
}

/// Sends the request on its own thread, so neither the gateway nor the UI
/// waits on the network, and returns a promise that settles when it answers.
pub fn start_fetch<'js>(
   ctx: &Ctx<'js>,
   plugin: &str,
   permissions: Arc<Permissions>,
   url: String,
   init: Option<Object<'js>>,
) -> rquickjs::Result<rquickjs::Promise<'js>> {
   let hosts = init
      .as_ref()
      .map(|options| options.get::<_, Option<Vec<String>>>("redirectHosts"))
      .transpose()?
      .flatten();
   let Init {
      method,
      headers,
      body,
   } = Init::read(ctx, init, None)?;
   let request = fetch::Request {
      url,
      method,
      headers,
      body,
      follow_redirects: false,
   };
   in_background(ctx, plugin, move || {
      Settlement::Fetch(fetch::send_plugin(request, &permissions, hosts.as_deref()))
   })
}

fn send<'js>(
   ctx: &Ctx<'js>,
   plugin: &str,
   permissions: &Permissions,
   path: String,
   init: Init,
) -> rquickjs::Result<rquickjs::Promise<'js>> {
   allow(ctx, permissions, &init.method, &path)?;
   in_background(ctx, plugin, move || {
      Settlement::Discord(discord::send(
         &init.method,
         &path,
         init.headers,
         init.body.unwrap_or_default(),
      ))
   })
}

fn allow(
   ctx: &Ctx<'_>,
   permissions: &Permissions,
   method: &str,
   path: &str,
) -> rquickjs::Result<()> {
   let needs = if method == "GET" {
      Permission::DiscordRead
   } else {
      Permission::DiscordWrite
   };
   if permissions.allows(needs) {
      return Ok(());
   }
   Err(Exception::throw_message(
      ctx,
      &format!("{method} {path}: add {needs} to the plugin's // @permissions line"),
   ))
}

/// Whether a `phoenix.discord.voice` call is still running.
static BUSY: AtomicBool = AtomicBool::new(false);

/// `phoenix.discord.voice(action)`, Discord's own mute, deafen and leave.
fn voice<'js>(
   ctx: &Ctx<'js>,
   plugin: &str,
   permissions: &Arc<Permissions>,
) -> rquickjs::Result<Function<'js>> {
   let granted = Arc::clone(permissions);
   let owner = plugin.to_owned();
   Function::new(ctx.clone(), move |ctx: Ctx<'js>, action: String| {
      allow(&ctx, &granted, "POST", "voice")?;
      let action = match action.as_str() {
         "toggleMute" => crate::VoiceAction::ToggleMute,
         "toggleDeafen" => crate::VoiceAction::ToggleDeafen,
         "leave" => crate::VoiceAction::Leave,
         _ => {
            return Err(Exception::throw_type(
               &ctx,
               "voice takes toggleMute, toggleDeafen or leave",
            ));
         },
      };
      // One call at a time, so a burst never holds a thread per call.
      if BUSY.swap(true, Ordering::Acquire) {
         return Err(Exception::throw_message(
            &ctx,
            "voice: the last call is still running",
         ));
      }
      in_background(&ctx, &owner, move || {
         let done = crate::platform()
            .ok_or(discord::DiscordError::NotStarted)
            .and_then(|platform| platform.voice(action));
         BUSY.store(false, Ordering::Release);
         Settlement::Unit(done)
      })
      .inspect_err(|_| BUSY.store(false, Ordering::Release))
   })
}

/// `phoenix.discord`, Discord's API on the app's own client and session.
///
/// It has `request(path, init)`, `get` and `delete(path, init)`, `post`, `put`
/// and `patch(path, body, init)`, and `onRequest(filter, handler)`.
pub fn discord_object<'js>(
   ctx: &Ctx<'js>,
   plugin: &str,
   permissions: &Arc<Permissions>,
) -> rquickjs::Result<Object<'js>> {
   let object = Object::new(ctx.clone())?;
   add_discord_hooks(ctx, plugin, &object, permissions)?;
   let granted = Arc::clone(permissions);
   let owner = plugin.to_owned();
   object.set(
      "authorize",
      Function::new(ctx.clone(), move |ctx: Ctx<'js>, options: Object<'js>| {
         allow(&ctx, &granted, "POST", "/oauth2/authorize")?;
         let client_id = options.get::<_, Option<String>>("clientId")?;
         let redirect_uri = options.get::<_, Option<String>>("redirectUri")?;
         let (Some(client_id), Some(redirect_uri)) = (client_id, redirect_uri) else {
            return Err(Exception::throw_type(
               &ctx,
               "authorize needs clientId and redirectUri",
            ));
         };
         let request = discord::Authorization {
            client_id,
            redirect_uri,
            scopes: options
               .get::<_, Option<Vec<String>>>("scopes")?
               .unwrap_or_else(|| vec!["identify".to_owned()]),
            response_type: options
               .get::<_, Option<String>>("responseType")?
               .unwrap_or_else(|| "code".to_owned()),
         };
         in_background(&ctx, &owner, move || {
            Settlement::Text(discord::authorize(&request))
         })
      })?,
   )?;
   object.set("voice", voice(ctx, plugin, permissions)?)?;
   let granted = Arc::clone(permissions);
   let owner = plugin.to_owned();
   object.set(
      "me",
      Function::new(ctx.clone(), move |ctx: Ctx<'js>| {
         allow(&ctx, &granted, "GET", "/users/@me")?;
         let files = state().files_dir();
         in_background(&ctx, &owner, move || {
            Settlement::Json(store::database(&files).and_then(|db| store::meta(&db, "me")))
         })
      })?,
   )?;
   let granted = Arc::clone(permissions);
   let owner = plugin.to_owned();
   object.set(
      "request",
      Function::new(
         ctx.clone(),
         move |ctx: Ctx<'js>, path: String, init: Opt<Object<'js>>| {
            send(&ctx, &owner, &granted, path, Init::read(&ctx, init.0, None)?)
         },
      )?,
   )?;
   for verb in ["GET", "DELETE"] {
      let granted = Arc::clone(permissions);
      let owner = plugin.to_owned();
      object.set(
         verb.to_ascii_lowercase(),
         Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, path: String, init: Opt<Object<'js>>| {
               let mut init = Init::read(&ctx, init.0, None)?;
               verb.clone_into(&mut init.method);
               send(&ctx, &owner, &granted, path, init)
            },
         )?,
      )?;
   }
   for verb in ["POST", "PUT", "PATCH"] {
      let granted = Arc::clone(permissions);
      let owner = plugin.to_owned();
      object.set(
         verb.to_ascii_lowercase(),
         Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, path: String, body: Opt<Value<'js>>, init: Opt<Object<'js>>| {
               let mut init = Init::read(&ctx, init.0, body.0)?;
               verb.clone_into(&mut init.method);
               send(&ctx, &owner, &granted, path, init)
            },
         )?,
      )?;
   }
   Ok(object)
}

#[cfg(test)]
mod tests {
   use phoenix_sigs::registry::GatewayRegistry;

   use super::*;
   use crate::js::Engine;

   #[test]
   fn bodies_carry_bytes_text_and_json() {
      let engine = Engine::new(&GatewayRegistry::default()).unwrap();
      engine.with(|ctx| {
         let read = |code: &str| {
            let init = ctx.eval::<Object<'_>, _>(format!("({{ body: {code} }})")).unwrap();
            Init::read(&ctx, Some(init), None).unwrap()
         };
         let raw = read("Uint8Array.of(0, 255, 128, 10)");
         assert_eq!(raw.body.as_deref(), Some([0, 255, 128, 10].as_slice()));
         assert_eq!(raw.headers.len(), 0);
         // A view sends its own part of the buffer.
         let view = read("Uint8Array.of(1, 2, 3, 4).subarray(1, 3)");
         assert_eq!(view.body.as_deref(), Some([2, 3].as_slice()));
         assert_eq!(read("'text'").body.as_deref(), Some(b"text".as_slice()));
         let json = read("({ a: 1 })");
         assert_eq!(json.body.as_deref(), Some(b"{\"a\":1}".as_slice()));
         assert_eq!(json.headers.len(), 1);
         // Bytes in place of a JSON body are not labeled as JSON.
         let init = ctx.eval::<Object<'_>, _>("({ body: {} })").unwrap();
         let bytes = ctx.eval::<Value<'_>, _>("Uint8Array.of(255)").unwrap();
         let replaced = Init::read(&ctx, Some(init), Some(bytes)).unwrap();
         assert_eq!(replaced.body.as_deref(), Some([255].as_slice()));
         assert_eq!(replaced.headers.len(), 0);
      });
   }

   #[test]
   fn a_response_gives_its_bytes_unchanged() {
      let engine = Engine::new(&GatewayRegistry::default()).unwrap();
      engine.with(|ctx| {
         let answer = |body: &[u8]| {
            let response = fetch::Response {
               status:  200,
               headers: Vec::new(),
               body:    body.to_vec(),
            };
            response_object(&ctx, &response).unwrap()
         };
         let check = |code: &str, body: &[u8]| {
            let check = ctx.eval::<Function<'_>, _>(code).unwrap();
            check.call::<_, bool>((answer(body),)).unwrap()
         };
         assert!(check("(r) => r.bytes().join() === '0,255,128'", &[0, 255, 128]));
         assert!(check("(r) => r.text() === '[1]' && r.json()[0] === 1", b"[1]"));
      });
   }
}
