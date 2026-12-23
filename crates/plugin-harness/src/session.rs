//! One plugin started on the stand-in and the recording platform.

use std::{
   collections::BTreeSet,
   env,
   ffi::{
      CStr,
      c_void,
   },
   fs,
   path::{
      Path,
      PathBuf,
   },
   time::Duration,
};

use phoenix_runtime::{
   Code,
   Plugin,
   PluginState,
   wasm::session::settle,
};
use phoenix_sigs::registry::{
   GatewayEntry,
   GatewayRegistry,
};

use crate::recorder::{
   ACCOUNT,
   Host,
   RECORDER,
};

type Events = unsafe extern "C" fn(*const u8, usize) -> *const usize;
type Receive = unsafe extern "C" fn(*const u8, usize) -> bool;
type Taken = unsafe extern "C" fn(*mut u8, usize) -> usize;

/// The words of one `{name_ptr, name_len, handler}` registry record.
const RECORD: usize = 3;

const SETTLE: Duration = Duration::from_secs(10);

#[derive(Debug, flub::Error)]
pub enum Error {
   #[error("{name} is not set. It names {what}")]
   Unset {
      name: &'static str,
      what: &'static str,
   },
   #[error("{path}: {source}")]
   Io {
      path:   PathBuf,
      #[source]
      source: std::io::Error,
   },
   #[error("{path}: {message}")]
   StandIn { path: PathBuf, message: String },
   #[error("the runtime did not start: {0}")]
   Start(String),
   #[error("the plugin was still running after {SETTLE:?}")]
   Busy,
   #[error("the runtime did not list the plugin")]
   Unlisted,
}

/// The files a session starts from.
pub struct Paths {
   /// A release build of the stand-in, since the runtime reads its handlers'
   /// success word out of their code.
   pub stand_in: PathBuf,
   /// What `sigscan <binary> events` printed for the Discord build to play.
   pub events:   PathBuf,
   /// The folder of built `<name>.wasm` plugins.
   pub plugins:  PathBuf,
}

impl Paths {
   /// The paths `SUNBIRD_STAND_IN`, `SUNBIRD_EVENTS` and `SUNBIRD_PLUGINS`
   /// name, where `SUNBIRD_EVENTS` is a folder of `<host>.events`, one per
   /// client to run as.
   pub fn from_env(host: Host) -> Result<Self, Error> {
      let read = |name, what| {
         env::var_os(name)
            .map(PathBuf::from)
            .ok_or(Error::Unset { name, what })
      };
      Ok(Self {
         stand_in: read("SUNBIRD_STAND_IN", "a release build of libstand_in.so")?,
         events:   Self::events()?.join(format!("{host}.events")),
         plugins:  read("SUNBIRD_PLUGINS", "the folder of built .wasm plugins")?,
      })
   }

   fn events() -> Result<PathBuf, Error> {
      env::var_os("SUNBIRD_EVENTS")
         .map(PathBuf::from)
         .ok_or(Error::Unset {
            name: "SUNBIRD_EVENTS",
            what: "a folder of <host>.events, each the output of `sigscan <Discord binary> events`",
         })
   }

   /// The clients `SUNBIRD_EVENTS` holds a Discord build's events for.
   pub fn hosts() -> Result<Vec<Host>, Error> {
      let events = Self::events()?;
      Ok(Host::ALL
         .into_iter()
         .filter(|host| events.join(format!("{host}.events")).is_file())
         .collect())
   }
}

/// The plugin a process started. The runtime starts once per process, so a
/// process holds one.
pub struct Session {
   name:    String,
   files:   PathBuf,
   receive: Receive,
   taken:   Taken,
}

impl Session {
   /// Starts plugin `name` as `host`'s client and turns it on.
   pub fn start(paths: &Paths, host: Host, name: &str) -> Result<Self, Error> {
      Self::start_with_storage(paths, host, name, None, &[])
   }

   pub(crate) fn start_with_storage(
      paths: &Paths,
      host: Host,
      name: &str,
      storage: Option<&str>,
      settings: &[(&str, phoenix_runtime::Chosen)],
   ) -> Result<Self, Error> {
      let read = |path: &Path| {
         fs::read(path).map_err(|source| {
            Error::Io {
               path: path.to_owned(),
               source,
            }
         })
      };
      let names = String::from_utf8_lossy(&read(&paths.events)?).into_owned();
      let (receive, taken, registry) = gateway(&paths.stand_in, &names)?;
      let bytes = read(&paths.plugins.join(format!("{name}.wasm")))?;
      // Windows may retain a mapped component or database until the process exits.
      // A reused PID must never make a later scenario inherit those files.
      let stamp = std::time::SystemTime::now()
         .duration_since(std::time::UNIX_EPOCH)
         .unwrap_or_default()
         .as_nanos();
      let files = env::temp_dir().join(format!("sunbird-harness-{}-{stamp}", std::process::id()));
      let home = files.join("sunbird");
      // The runtime looks for the account's cache before it asks the platform.
      let store = files.join("store").join(ACCOUNT.to_string());
      let made = |source| {
         Error::Io {
            path: store.clone(),
            source,
         }
      };
      fs::create_dir_all(&store).map_err(made)?;
      fs::write(store.join("cache.sqlite"), []).map_err(made)?;

      if !settings.is_empty() {
         let settings = settings.iter().cloned().collect::<std::collections::BTreeMap<_, _>>();
         let choices = serde_json::json!({"settings": { (name): settings }});
         fs::create_dir_all(&home).map_err(made)?;
         let path = home.join("plugins.json");
         fs::write(&path, choices.to_string()).map_err(|source| Error::Io { path, source })?;
      }
      if let Some(storage) = storage {
         let dir = home.join("storage");
         let path = dir.join(format!("{name}.json"));
         fs::create_dir_all(dir)
            .and_then(|()| fs::write(&path, storage))
            .map_err(|source| Error::Io { path, source })?;
      }

      RECORDER.run_as(host);

      let start = |err: phoenix_runtime::Error| Error::Start(err.to_string());
      let image = phoenix_runtime::target().map_err(start)?;
      let registry = phoenix_runtime::hook_walked(&image, registry).map_err(start)?;
      let bundled = vec![Plugin {
         name: name.to_owned(),
         code: Code::Wasm(bytes),
      }];
      phoenix_runtime::start_hooked(&RECORDER, image, registry, home, bundled)
         .map_err(start)?;
      let session = Self {
         name: name.to_owned(),
         files,
         receive,
         taken,
      };
      session.wait()?;
      // A plugin that is off by default starts only once the user turns it on.
      session.turn(true)?;
      Ok(session)
   }

   #[must_use]
   pub fn name(&self) -> &str {
      &self.name
   }

   /// Waits until the plugin has run as far as it can without new input.
   pub fn wait(&self) -> Result<(), Error> {
      settle(SETTLE).then_some(()).ok_or(Error::Busy)
   }

   /// Turns the plugin on or off as its switch in settings does.
   pub fn turn(&self, on: bool) -> Result<(), Error> {
      phoenix_runtime::set_enabled(&self.name, on);
      self.wait()
   }

   pub fn state(&self) -> Result<PluginState, Error> {
      phoenix_runtime::plugins()
         .into_iter()
         .find(|plugin| plugin.name == self.name)
         .map(|plugin| plugin.state)
         .ok_or(Error::Unlisted)
   }

   /// Hands Discord the gateway frame `frame`, `{"t": EVENT, "d": {...}}`.
   /// `false` when the build has no such event or its handler refused the
   /// payload.
   pub fn receive(&self, frame: &str) -> Result<bool, Error> {
      let taken = dispatch(self.receive, frame);
      self.wait()?;
      Ok(taken)
   }

   /// Also usable on a query worker, where waiting for the plugin would
   /// wait for that very query.
   pub(crate) fn delivery(&self, frame: String) -> Box<dyn FnOnce() + Send> {
      let receive = self.receive;
      Box::new(move || {
         dispatch(receive, &frame);
      })
   }

   /// The oldest payload Discord took and this has not returned yet, as the
   /// plugin left it. `None` once there is none left.
   #[must_use]
   pub fn taken(&self) -> Option<String> {
      let mut payload = vec![0; 1 << 16];
      // SAFETY: the stand-in writes at most the length it is given.
      let len = unsafe { (self.taken)(payload.as_mut_ptr(), payload.len()) };
      payload.truncate(len);
      String::from_utf8(payload).ok().filter(|payload| !payload.is_empty())
   }

   /// Every platform call so far, one line each.
   #[must_use]
   pub fn trace(&self) -> Vec<String> {
      RECORDER.trace()
   }

   /// What the plugin registered with the platform and has not taken back.
   #[must_use]
   pub fn kept(&self) -> BTreeSet<String> {
      RECORDER.kept()
   }
}

fn dispatch(receive: Receive, frame: &str) -> bool {
   // SAFETY: the stand-in stays loaded and reads the frame only during the call.
   unsafe { receive(frame.as_ptr(), frame.len()) }
}

impl Drop for Session {
   fn drop(&mut self) {
      let _ = fs::remove_dir_all(&self.files);
   }
}

/// Loads the library at `path` for good.
#[cfg(unix)]
fn library(path: &Path) -> Result<*mut c_void, String> {
   let name = std::ffi::CString::new(path.as_os_str().as_encoded_bytes())
      .map_err(|err| err.to_string())?;
   // SAFETY: `name` is NUL-terminated, and the library stays loaded.
   let handle = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_GLOBAL) };
   if handle.is_null() {
      // SAFETY: dlerror returns a NUL-terminated message after a failed dlopen.
      let message = unsafe { CStr::from_ptr(libc::dlerror()) }.to_string_lossy();
      return Err(message.into_owned());
   }
   Ok(handle)
}

/// Loads the library at `path` for good.
#[cfg(windows)]
fn library(path: &Path) -> Result<*mut c_void, String> {
   use std::os::windows::ffi::OsStrExt;

   #[link(name = "kernel32")]
   unsafe extern "system" {
      fn LoadLibraryW(name: *const u16) -> *mut c_void;
   }

   const VERBATIM: [u16; 4] = [b'\\' as u16, b'\\' as u16, b'?' as u16, b'\\' as u16];
   const UNC: [u16; 4] = [b'U' as u16, b'N' as u16, b'C' as u16, b'\\' as u16];

   let wide: Vec<u16> = path.as_os_str().encode_wide().collect();
   let trimmed = match wide.strip_prefix(&VERBATIM) {
      Some(rest) if !rest.starts_with(&UNC) => rest,
      _ => &wide,
   };
   let mut name = Vec::with_capacity(trimmed.len() + 1);
   name.extend_from_slice(trimmed);
   name.push(0);
   // SAFETY: `name` is NUL-terminated UTF-16, and the library stays loaded.
   let handle = unsafe { LoadLibraryW(name.as_ptr()) };
   if handle.is_null() {
      return Err(std::io::Error::last_os_error().to_string());
   }
   Ok(handle)
}

#[cfg(not(any(unix, windows)))]
fn library(_path: &Path) -> Result<*mut c_void, String> {
   Err("the stand-in does not load on this system".to_owned())
}

#[cfg(unix)]
fn exported(library: *mut c_void, name: &CStr) -> *mut c_void {
   // SAFETY: `library` is a loaded library and `name` is NUL-terminated.
   unsafe { libc::dlsym(library, name.as_ptr()) }
}

#[cfg(windows)]
fn exported(library: *mut c_void, name: &CStr) -> *mut c_void {
   #[link(name = "kernel32")]
   unsafe extern "system" {
      fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
   }

   // SAFETY: `library` is a loaded library and `name` is NUL-terminated.
   unsafe { GetProcAddress(library, name.as_ptr().cast()) }
}

#[cfg(not(any(unix, windows)))]
const fn exported(_library: *mut c_void, _name: &CStr) -> *mut c_void {
   std::ptr::null_mut()
}

/// Loads the stand-in with one registry record per line of `names`.
fn gateway(stand_in: &Path, names: &str) -> Result<(Receive, Taken, GatewayRegistry), Error> {
   let failed = |message: String| {
      Error::StandIn {
         path: stand_in.to_owned(),
         message,
      }
   };
   let path = stand_in
      .canonicalize()
      .map_err(|err| failed(err.to_string()))?;
   let handle = library(&path).map_err(failed)?;
   let symbol = |name: &CStr| {
      let symbol = exported(handle, name);
      (!symbol.is_null())
         .then_some(symbol)
         .ok_or_else(|| failed(format!("no {}", name.to_string_lossy())))
   };
   // SAFETY: the stand-in exports these symbols with these signatures.
   let (receive, taken, events) = unsafe {
      (
         std::mem::transmute::<*mut c_void, Receive>(symbol(c"stand_in_gateway_receive")?),
         std::mem::transmute::<*mut c_void, Taken>(symbol(c"stand_in_gateway_taken")?),
         std::mem::transmute::<*mut c_void, Events>(symbol(c"stand_in_gateway_events")?),
      )
   };
   // SAFETY: `names` is live for the call, and the stand-in copies it.
   let table = unsafe { events(names.as_ptr(), names.len()) };
   let entries = names
      .lines()
      .filter(|name| !name.is_empty())
      .enumerate()
      .map(|(at, name)| {
         // SAFETY: the stand-in returned one leaked record of `RECORD` words
         // per name.
         let record = unsafe { table.add(at * RECORD) };
         GatewayEntry {
            name:    name.to_owned(),
            slots:   vec![record as usize],
            // SAFETY: as above, and the handler is the record's last word.
            handler: unsafe { *record.add(RECORD - 1) },
         }
      })
      .collect();
   Ok((receive, taken, GatewayRegistry::from_entries(entries)))
}
