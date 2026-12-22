//! Go Live starts in the main window. Open the picker one frame first:
//! Discord otherwise ignores the first start and later saves stale preview
//! settings back to the account. The start closes the picker itself.

use std::{
   ffi::c_void,
   mem,
   sync::{
      Mutex,
      MutexGuard,
      OnceLock,
      PoisonError,
   },
};

use phoenix_runtime::discord::{
   self,
   DiscordError,
};
use phoenix_sigs::locate::stream_source::StreamControls;

/// `go_live::open(window: &mut Window, cx: &mut App)`.
type OpenFn = unsafe extern "C" fn(*mut c_void, *mut c_void);
/// `go_live::start(source, preset, window, cx)`, which
/// takes the `String` by pointer and owns it.
type StartFn = unsafe extern "C" fn(*mut [usize; 3], u32, u32, *mut c_void, *mut c_void);
/// `stop_stream_tile(key: String, cx: &mut App)`.
type StopFn = unsafe extern "C" fn(*mut [usize; 3], *mut c_void);

static CONTROLS: OnceLock<StreamControls> = OnceLock::new();

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
   mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn install(ix: &crate::located::LazyIndex<'_>) {
   match crate::located::GO_LIVE_CONTROLS.get(ix) {
      Ok(found) => drop(CONTROLS.set(found)),
      Err(err) => log::warn!("go live controls: {err}"),
   }
}

fn controls() -> Result<StreamControls, DiscordError> {
   CONTROLS.get().copied().ok_or(DiscordError::NotInBuild {
      what: "Go Live's start and stop",
   })
}

/// On builds with a native picker, confirm a plugin's selected source in
/// Discord before handing it to the ordinary source tile. Dismissing the
/// dialog must never schedule a start or leave an audio override behind.
fn confirm_source(source: &str, sound: Option<bool>) -> Result<String, DiscordError> {
   use crate::modal::{
      self,
      ChoiceOption,
      ModalSection,
   };

   let cancel = DiscordError::NotSent { path: "Go Live" };
   if !modal::hooked() || !modal::window_seen() {
      return Err(DiscordError::NoWindow);
   }
   let Some(name) = sources::label(source) else {
      return Err(cancel);
   };
   let audio = match sound {
      Some(true) => "Audio on",
      Some(false) => "Audio off",
      None => "Discord's audio settings",
   };
   let answer = modal::ask(
      "Share in your current Discord call?".to_owned(),
      Some(ModalSection::Text {
         title: None,
         text:  format!("{name}\n{audio}"),
      }),
      ["Cancel", "Start sharing"]
         .into_iter()
         .map(|label| {
            ChoiceOption {
               label:  label.to_owned(),
               danger: false,
            }
         })
         .collect(),
      std::time::Duration::from_secs(30),
   );
   if !confirmed(answer, &name, || sources::label(source)) {
      return Err(cancel);
   }
   Ok(name)
}

fn confirmed(answer: i32, shown: &str, current: impl FnOnce() -> Option<String>) -> bool {
   answer == 1 && still_available(Some(shown), current)
}

fn still_available(shown: Option<&str>, current: impl FnOnce() -> Option<String>) -> bool {
   shown.is_none_or(|name| current().as_deref() == Some(name))
}

#[test]
fn sharing_requires_the_same_source_after_confirmation() {
   let source = || Some("Screen 1".to_owned());
   assert!(confirmed(1, "Screen 1", source));
   assert!(!confirmed(0, "Screen 1", source));
   assert!(!confirmed(-1, "Screen 1", source));
   assert!(!confirmed(1, "Screen 2", source));
   assert!(!confirmed(1, "Screen 1", || None));
   assert!(still_available(None, || panic!("no picker on this build")));
}

fn owned(text: &str) -> Result<[usize; 3], DiscordError> {
   crate::builtins::host_string(text).ok_or(DiscordError::NotInBuild {
      what: "Discord's allocator",
   })
}

pub fn share(source: &str, sound: Option<bool>) -> Result<(), DiscordError> {
   static START: Mutex<()> = Mutex::new(());
   let found = controls()?;
   discord::check_share_source(source)?;
   if sound.is_some() && !sound::ready() {
      return Err(DiscordError::NotInBuild {
         what: "Go Live's sound flag",
      });
   }
   let source = source.to_owned();
   let user = phoenix_runtime::account::current_user().ok_or(DiscordError::NoSession)?;
   // A single picker owns the two renders. Don't let another caller take
   // over its source or its sound between them.
   let _start = START
      .try_lock()
      .map_err(|_| DiscordError::NotSent { path: "Go Live" })?;
   if sound::pending() {
      return Err(DiscordError::NotSent { path: "Go Live" });
   }
   let shown = found
      .native_picker
      .then(|| confirm_source(&source, sound))
      .transpose()?;
   crate::gpui_actions::with_window(move |window, app| {
      if phoenix_runtime::account::current_user() != Some(user) {
         return Err(DiscordError::NoSession);
      }
      // SAFETY: located open with the live Window and App in an overlay render.
      unsafe {
         if found.action {
            type ActionFn = unsafe extern "C" fn(*const (), *mut c_void, *mut c_void);
            mem::transmute::<usize, ActionFn>(found.open)(&(), window, app);
         } else {
            mem::transmute::<usize, OpenFn>(found.open)(window, app);
         }
      }
      Ok(())
   })?;
   crate::gpui_actions::with_window(move |window, app| {
      if phoenix_runtime::account::current_user() != Some(user) {
         return Err(DiscordError::NoSession);
      }
      // The two window renders can each wait several seconds. Reject a
      // source that disappeared or changed after the user confirmed it.
      if !still_available(shown.as_deref(), || sources::label(&source)) {
         return Err(DiscordError::NotSent { path: "Go Live" });
      }
      let mut text = owned(&source)?;
      sound::arm(&source, sound, user);
      // SAFETY: the located start takes ownership of the host string and
      // borrows the window and app for this render. The tiles pass no preset (zero tag).
      unsafe { mem::transmute::<usize, StartFn>(found.start)(&raw mut text, 0, 0, window, app) };
      Ok(())
   })
}

pub fn stop(key: &str) -> Result<(), DiscordError> {
   let found = controls()?;
   discord::check_stream_key(key)?;
   let key = key.to_owned();
   crate::voice::with_app(move |app| {
      let mut text = owned(&key)?;
      // SAFETY: the located stop takes ownership of the host string in an App update.
      unsafe { mem::transmute::<usize, StopFn>(found.stop)(&raw mut text, app) };
      Ok(())
   })
}

pub use sound::{
   install as install_sound,
   last as last_share,
};

mod sound {
   //! The op every share starts through, behind a shim that notes what each
   //! share captures and sets the sound of the share a plugin starts. A
   //! plugin's start reaches the op on Discord's own threads, so the share it
   //! armed is the next one of its source.

   use std::{
      sync::{
         Mutex,
         atomic::{
            AtomicUsize,
            Ordering,
         },
      },
      time::{
         Duration,
         Instant,
      },
   };

   use phoenix_hook::image::Image;
   use phoenix_runtime::Share;

   use super::lock;

   static OP: AtomicUsize = AtomicUsize::new(0);
   /// The sound a plugin's start of a source asks for.
   static ARMED: Mutex<Option<Armed>> = Mutex::new(None);
   /// What the share Discord started last captures, from any path.
   static LAST: Mutex<Option<(u64, Share)>> = Mutex::new(None);

   /// How long an armed sound waits for its start, which reaches the op
   /// within milliseconds.
   const ARMED_FOR: Duration = Duration::from_secs(2);

   struct Armed {
      user:   u64,
      source: String,
      sound:  bool,
      until:  Instant,
   }

   /// Hooks the op from [`crate::prepare`], before Discord's threads run.
   pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
      let op = crate::located::get("stream_source::op", || {
         phoenix_sigs::locate::stream_source::op(ix)
      });
      match op {
         Ok(op) => {
            // SAFETY: runs before Discord's threads, and the shim keeps the
            // op's ABI.
            let hooked =
               unsafe { crate::hook::<usize>(image, op, shim as *const () as usize, "go live") };
            if let Some(trampoline) = hooked {
               OP.store(trampoline, Ordering::Release);
            }
         },
         Err(err) => log::warn!("stream source: {err}, plugins can't set a share's sound"),
      }
   }

   pub fn ready() -> bool {
      OP.load(Ordering::Acquire) != 0
   }

   pub fn pending() -> bool {
      lock(&ARMED)
         .as_ref()
         .is_some_and(|armed| Instant::now() < armed.until)
   }

   pub fn arm(source: &str, sound: Option<bool>, user: u64) {
      *lock(&ARMED) = sound.map(|sound| {
         Armed {
            user,
            source: source.to_owned(),
            sound,
            until: Instant::now() + ARMED_FOR,
         }
      });
   }

   pub fn last() -> Option<Share> {
      let user = phoenix_runtime::account::current_user()?;
      lock(&LAST)
         .as_ref()
         .filter(|(id, _)| *id == user)
         .map(|(_, share)| share.clone())
   }

   /// The text of Discord's `String` at `at`.
   ///
   /// # Safety
   ///
   /// `at` is a live `String` of Discord's: capacity, pointer and length words.
   unsafe fn read_string(at: *const u8) -> Option<String> {
      // SAFETY: the caller's `String`, whose words are readable.
      let [capacity, ptr, len] = unsafe { at.cast::<[usize; 3]>().read_unaligned() };
      if ptr == 0 || len > capacity || len > 4096 {
         return None;
      }
      // SAFETY: a `String` owns `len` initialized bytes at `ptr`.
      let bytes = unsafe { std::slice::from_raw_parts(ptr as *const u8, len) };
      std::str::from_utf8(bytes).ok().map(str::to_owned)
   }

   /// Called by the shim with the op's source `String` and its stack
   /// arguments: sets the sound a plugin armed for this source, and notes
   /// what the share captures. A source it can't read forgets the last one,
   /// since this share replaces it either way.
   extern "C" fn take(source: *const u8, stack: *mut u64) {
      // SAFETY: the op's third stack slot holds its sound flag byte (the
      // locator checks it), and the callee owns its argument slots.
      let flag = unsafe { stack.add(2).cast::<u8>() };
      // SAFETY: the op's `String` argument.
      let id = unsafe { read_string(source) };
      let user = phoenix_runtime::account::current_user();
      let mut armed = lock(&ARMED);
      if let (Some(id), Some(wanted)) = (&id, armed.as_ref())
         && Some(wanted.user) == user
         && wanted.source == *id
         && Instant::now() < wanted.until
      {
         // SAFETY: the sound flag byte, as above.
         unsafe { flag.write(u8::from(wanted.sound)) };
         *armed = None;
      }
      drop(armed);
      // SAFETY: as above.
      let sound = unsafe { flag.read() } != 0;
      *lock(&LAST) = user.zip(id.map(|source| Share { source, sound }));
   }

   #[unsafe(naked)]
   extern "C" fn shim() {
      // Four pushes and 0x28 keep the call aligned and give `take` its shadow
      // space, so the stack arguments from entry rsp + 0x28 sit at rsp + 0x70.
      core::arch::naked_asm!(
         "push rcx",
         "push rdx",
         "push r8",
         "push r9",
         "sub rsp, 0x28",
         "mov rcx, r8",
         "lea rdx, [rsp + 0x70]",
         "call {take}",
         "add rsp, 0x28",
         "pop r9",
         "pop r8",
         "pop rdx",
         "pop rcx",
         "jmp qword ptr [rip + {op}]",
         take = sym take,
         op = sym OP,
      );
   }
}

pub use sources::sources;

mod sources {
   //! What Go Live can share, from Windows itself: Discord lists displays as
   //! `screen-handle:<HMONITOR>`, cameras as `camera:<device interface
   //! path>` and windows as `window:<HWND>`, all in decimal.

   use std::ptr;

   use phoenix_runtime::{
      ShareSource,
      ShareSources,
   };
   use windows_sys::Win32::{
      Devices::{
         DeviceAndDriverInstallation::{
            CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
            CM_Get_Device_Interface_List_SizeW,
            CM_Get_Device_Interface_ListW,
            CM_Get_Device_Interface_PropertyW,
            CR_SUCCESS,
         },
         Properties::{
            DEVPKEY_DeviceInterface_FriendlyName,
            DEVPROP_TYPE_STRING,
         },
      },
      Foundation::{
         HWND,
         RECT,
      },
      Graphics::Gdi::{
         EnumDisplayMonitors,
         HDC,
         HMONITOR,
      },
      Media::KernelStreaming::KSCATEGORY_VIDEO_CAMERA,
      UI::WindowsAndMessaging::{
         GetForegroundWindow,
         GetWindowTextW,
         GetWindowThreadProcessId,
      },
   };

   pub fn sources() -> ShareSources {
      ShareSources {
         screens:      screens(),
         cameras:      cameras(),
         front_window: front_window(),
      }
   }

   /// Resolve the name locally. The confirmation dialog can take focus
   /// away from the selected window between the two lookups.
   pub(super) fn label(id: &str) -> Option<String> {
      let (kind, value) = id.split_once(':')?;
      let source = match kind {
         "screen-handle" => screens().into_iter().find(|s| s.id == id)?,
         "camera" => cameras().into_iter().find(|s| s.id == id)?,
         "window" => window_source(value.parse::<usize>().ok()? as HWND)?,
         _ => return None,
      };
      let name = source.name.trim();
      if name.is_empty() || name.chars().any(char::is_control) {
         return None;
      }
      Some(match kind {
         "camera" => format!("Camera - {name}"),
         "window" => format!("Window - {name}"),
         _ => name.to_owned(),
      })
   }

   fn screens() -> Vec<ShareSource> {
      unsafe extern "system" fn each(monitor: HMONITOR, _: HDC, _: *mut RECT, data: isize) -> i32 {
         // SAFETY: the caller lends the vector to this synchronous enumeration.
         let screens = unsafe { &mut *(data as *mut Vec<ShareSource>) };
         screens.push(ShareSource {
            id:   format!("screen-handle:{}", monitor as usize),
            name: format!("Screen {}", screens.len() + 1),
         });
         1
      }
      let mut screens = Vec::new();
      // SAFETY: the callback only pushes into the vector, which outlives this call.
      unsafe {
         EnumDisplayMonitors(
            ptr::null_mut(),
            ptr::null(),
            Some(each),
            (&raw mut screens) as isize,
         )
      };
      screens
   }

   fn cameras() -> Vec<ShareSource> {
      let mut len = 0;
      // SAFETY: an out length and a valid class GUID.
      let sized = unsafe {
         CM_Get_Device_Interface_List_SizeW(
            &raw mut len,
            &KSCATEGORY_VIDEO_CAMERA,
            ptr::null(),
            CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
         )
      };
      if sized != CR_SUCCESS || len == 0 {
         return Vec::new();
      }
      let mut list = vec![0u16; len as usize];
      // SAFETY: `list` holds the `len` units the size call asked for.
      let listed = unsafe {
         CM_Get_Device_Interface_ListW(
            &KSCATEGORY_VIDEO_CAMERA,
            ptr::null(),
            list.as_mut_ptr(),
            len,
            CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
         )
      };
      if listed != CR_SUCCESS {
         return Vec::new();
      }
      list
         .split(|&unit| unit == 0)
         .filter(|path| !path.is_empty())
         .map(|path| {
            let id = String::from_utf16_lossy(path);
            let name = friendly_name(path).unwrap_or_else(|| id.clone());
            ShareSource {
               id: format!("camera:{id}"),
               name,
            }
         })
         .collect()
   }

   fn friendly_name(path: &[u16]) -> Option<String> {
      let path = path.iter().copied().chain([0]).collect::<Vec<_>>();
      let mut buffer = [0u16; 256];
      let mut size = u32::try_from(size_of_val(&buffer)).ok()?;
      let mut kind = 0;
      // SAFETY: a NUL-terminated path and a buffer of `size` bytes.
      let read = unsafe {
         CM_Get_Device_Interface_PropertyW(
            path.as_ptr(),
            &DEVPKEY_DeviceInterface_FriendlyName,
            &raw mut kind,
            buffer.as_mut_ptr().cast(),
            &raw mut size,
            0,
         )
      };
      if read != CR_SUCCESS || kind != DEVPROP_TYPE_STRING {
         return None;
      }
      let units = (size as usize / 2).min(buffer.len());
      let name = &buffer[..units];
      let end = name.iter().position(|&unit| unit == 0).unwrap_or(units);
      Some(String::from_utf16_lossy(&name[..end]))
   }

   fn front_window() -> Option<ShareSource> {
      // SAFETY: no arguments.
      window_source(unsafe { GetForegroundWindow() })
   }

   fn window_source(window: HWND) -> Option<ShareSource> {
      if window.is_null() {
         return None;
      }
      let mut pid = 0;
      // SAFETY: a window handle and an out pid.
      unsafe { GetWindowThreadProcessId(window, &raw mut pid) };
      if pid == 0 || pid == std::process::id() {
         return None;
      }
      let mut title = [0u16; 256];
      // SAFETY: `title` holds 256 units.
      let len = unsafe { GetWindowTextW(window, title.as_mut_ptr(), 256) };
      let len = usize::try_from(len).unwrap_or(0).min(title.len());
      Some(ShareSource {
         id:   format!("window:{}", window as usize),
         name: String::from_utf16_lossy(&title[..len]),
      })
   }
}
