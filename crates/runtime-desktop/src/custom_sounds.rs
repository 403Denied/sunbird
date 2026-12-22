//! Discord's bundled sounds silenced or replaced, for the `sounds` interface.
//!
//! The app's sound loader finds a sound's MP3 through one lookup in the table
//! compiled into the executable, which hands back a slice borrowing the
//! table's bytes. A hook on that lookup hands back other bytes for a sound a
//! plugin holds. Discord keeps what it loaded for the rest of the session, so
//! a change to a sound that already played applies after a restart.

use std::{
   borrow::Cow,
   fs,
   io::Read,
   panic::{
      self,
      AssertUnwindSafe,
   },
   path::{
      Path,
      PathBuf,
   },
   slice,
   sync::{
      Arc,
      Mutex,
      OnceLock,
      PoisonError,
   },
};

use phoenix_hook::image::Image;
use phoenix_runtime::{
   Holding,
   SoundSource,
   UiRefusal,
};
use phoenix_sigs::locate::sounds;
use phoenix_ui_desktop::Pick;

use crate::holds::{
   self,
   Hold,
};

/// What the lookup writes into its return slot: `{FOUND, ptr, len}`.
#[repr(C)]
struct Found {
   tag: isize,
   ptr: *const u8,
   len: usize,
}

const FOUND: isize = -1;
const MISSING: isize = -2;

/// The return slot first on every platform, as `hook_sret` takes it.
type Lookup = unsafe extern "C" fn(*mut Found, *const u8, usize) -> *mut Found;

/// Larger files are refused, so a bad pick never fills memory.
const MAX_FILE_BYTES: usize = 4 << 20;

/// 13 frames of MPEG-1 Layer III, 32 kbps mono at 48 kHz, whose side info is
/// all zero: 312 ms of silence. The start-up self-test decodes call sounds, so
/// an empty clip could fail it.
const FRAME: usize = 96;
static SILENCE: [u8; FRAME * 13] = silence();

const fn silence() -> [u8; FRAME * 13] {
   let mut clip = [0; FRAME * 13];
   let mut at = 0;
   while at < clip.len() {
      clip[at] = 0xFF;
      clip[at + 1] = 0xFB;
      clip[at + 2] = 0x14;
      clip[at + 3] = 0xC0;
      at += FRAME;
   }
   clip
}

/// Each hold keeps the file it chose, even after a new import.
#[derive(Clone)]
pub struct Clip(Arc<Mutex<Cow<'static, [u8]>>>);

impl PartialEq for Clip {
   fn eq(&self, other: &Self) -> bool {
      Arc::ptr_eq(&self.0, &other.0)
   }
}

impl Eq for Clip {}

impl Clip {
   fn new(bytes: Cow<'static, [u8]>) -> Self {
      Self(Arc::new(Mutex::new(bytes)))
   }

   /// Only bytes actually handed to Discord must outlive every hold.
   fn serve(&self) -> &'static [u8] {
      let mut bytes = lock(&self.0);
      match &mut *bytes {
         Cow::Borrowed(slice) => slice,
         Cow::Owned(data) => {
            let slice = Box::leak(std::mem::take(data).into_boxed_slice());
            *bytes = Cow::Borrowed(slice);
            slice
         },
      }
   }
}

struct Sound {
   name: String,
   // File I/O never holds the playback lock.
   file: Mutex<Option<Clip>>,
}

#[derive(Clone, Default)]
struct Slot {
   replacement: Option<Clip>,
   loaded:      bool,
}

static SOUNDS: OnceLock<Vec<Sound>> = OnceLock::new();
static SLOTS: Mutex<Vec<Slot>> = Mutex::new(Vec::new());
static ORIGINAL: OnceLock<Lookup> = OnceLock::new();

pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let bundled = match crate::located::get("sounds::bundled", || sounds::bundled(ix)) {
      Ok(Some(bundled)) => bundled,
      Ok(None) => return,
      Err(err) => return log::warn!("custom sounds: {err}, sounds stay Discord's"),
   };
   let Some(names) = sounds::names(image, &bundled) else {
      return log::warn!(
         "custom sounds: the table at {:#x} doesn't read",
         bundled.table
      );
   };
   *lock(&SLOTS) = vec![Slot::default(); names.len()];
   let _ = SOUNDS.set(
      names
         .into_iter()
         .map(|name| {
            Sound {
               name: name.to_owned(),
               file: Mutex::default(),
            }
         })
         .collect(),
   );
   // SAFETY: runs before Discord's threads, and `lookup` takes the lookup's
   // arguments with its return slot first, as `hook_sret` passes them.
   let hooked = unsafe {
      crate::hook_sret::<Lookup>(
         image,
         bundled.lookup,
         lookup as *const () as usize,
         "sounds",
      )
   };
   if let Some(original) = hooked {
      let _ = ORIGINAL.set(original);
      log::info!("custom sounds: hooked @ {:#x}", bundled.lookup);
   }
}

pub fn ready() -> bool {
   ORIGINAL.get().is_some()
}

/// Names as plugins see them, like `message1`.
pub fn names() -> Option<Vec<String>> {
   let names = SOUNDS.get().filter(|_| ready())?;
   Some(
      names
         .iter()
         .map(|sound| short(&sound.name).to_owned())
         .collect(),
   )
}

fn short(name: &str) -> &str {
   let name = name.strip_prefix("sounds/").unwrap_or(name);
   name.strip_suffix(".mp3").unwrap_or(name)
}

fn sound(name: &str) -> Result<(u16, &'static Sound), UiRefusal> {
   let missing = UiRefusal::NotFoundInThisBuild;
   let sounds = SOUNDS.get().filter(|_| ready()).ok_or(missing)?;
   let full = format!("sounds/{name}.mp3");
   let at = sounds
      .binary_search_by(|sound| sound.name.cmp(&full))
      .map_err(|_| missing)?;
   Ok((u16::try_from(at).map_err(|_| missing)?, &sounds[at]))
}

pub fn replace(plugin: &str, name: &str, source: SoundSource) -> Result<Holding, UiRefusal> {
   let (index, sound) = sound(name)?;
   let clip = match source {
      SoundSource::Silence => Clip::new(Cow::Borrowed(&SILENCE)),
      SoundSource::Imported => sound.imported().ok_or(UiRefusal::Failed)?,
   };
   holds::take(plugin, Hold::Sound(index, clip))
      .map(Holding::Tweak)
      .ok_or(UiRefusal::NotFoundInThisBuild)
}

/// The newest hold on each sound wins.
pub fn set<'a>(held: impl IntoIterator<Item = (u16, &'a Clip)>) {
   let Some(sounds) = SOUNDS.get() else {
      return;
   };
   let mut slots = lock(&SLOTS);
   let mut replacements = vec![None; slots.len()];
   for (index, clip) in held {
      replacements[usize::from(index)] = Some(clip.clone());
   }
   for ((slot, clip), sound) in slots.iter_mut().zip(replacements).zip(sounds) {
      if slot.loaded && slot.replacement != clip {
         log::info!(
            "custom sounds: {} already loaded, its change applies after a restart",
            sound.name
         );
      }
      slot.replacement = clip;
   }
}

/// Asks for a sound file and keeps it as sound `name`'s.
pub fn import(name: &str) -> Result<bool, UiRefusal> {
   let (_, sound) = sound(name)?;
   let pick = Pick {
      title:      "Choose a Sound (.mp3, .ogg, .flac, .wav)",
      label:      "Sounds",
      extensions: &["mp3", "ogg", "flac", "wav"],
   };
   let Some(picked) = phoenix_ui_desktop::pick_path(&pick) else {
      return Ok(false);
   };
   let bytes = read(&picked).ok_or(UiRefusal::Failed)?;
   let path = sound.path().ok_or(UiRefusal::Failed)?;
   let mut file = lock(&sound.file);
   let pending = path.with_extension("pending");
   let saved = path
      .parent()
      .map_or(Ok(()), fs::create_dir_all)
      .and_then(|()| fs::write(&pending, &bytes))
      .and_then(|()| fs::rename(&pending, &path));
   if let Err(err) = saved {
      let _ = fs::remove_file(&pending);
      log::warn!("custom sounds: keeping {name}: {err}");
      return Err(UiRefusal::Failed);
   }
   *file = Some(Clip::new(Cow::Owned(bytes)));
   drop(file);
   Ok(true)
}

impl Sound {
   fn path(&self) -> Option<PathBuf> {
      Some(
         phoenix_runtime::state()?
            .home
            .join("sounds")
            .join(short(&self.name)),
      )
   }

   fn imported(&self) -> Option<Clip> {
      let mut file = lock(&self.file);
      if file.is_none() {
         *file = Some(Clip::new(Cow::Owned(read(&self.path()?)?)));
      }
      file.clone()
   }
}

/// The file's bytes when it is at most [`MAX_FILE_BYTES`] and starts like a
/// format Discord decodes: MP3, Ogg Vorbis, FLAC or WAV.
fn read(path: &Path) -> Option<Vec<u8>> {
   let meta = fs::metadata(path).ok()?;
   if !meta.is_file() || meta.len() > MAX_FILE_BYTES as u64 {
      return None;
   }
   let mut bytes = Vec::new();
   fs::File::open(path)
      .ok()?
      .take(MAX_FILE_BYTES as u64 + 1)
      .read_to_end(&mut bytes)
      .ok()?;
   (bytes.len() <= MAX_FILE_BYTES && audio_header(&bytes)).then_some(bytes)
}

fn audio_header(bytes: &[u8]) -> bool {
   if bytes.starts_with(b"OggS") {
      return bytes.len() >= 58 && bytes.get(28..35) == Some(b"\x01vorbis");
   }
   if bytes.starts_with(b"fLaC") {
      return bytes.len() > 42 && matches!(bytes[4], 0 | 0x80) && bytes[5..8] == [0, 0, 34];
   }
   if bytes.starts_with(b"RIFF") {
      return wave_header(bytes);
   }
   // The size of the optional ID3v2 tag uses seven bits per byte.
   let frame = if bytes.starts_with(b"ID3") {
      let Some(size) = bytes.get(6..10).and_then(|tag| {
         tag.iter().try_fold(0usize, |size, &byte| {
            (byte < 128).then_some((size << 7) + usize::from(byte))
         })
      }) else {
         return false;
      };
      bytes.get(10 + size..).unwrap_or_default()
   } else {
      bytes
   };
   // MPEG Layer III, with a non-reserved version, bitrate and sample rate.
   matches!(frame, [0xff, flags, rates, _, _, ..]
      if flags & 0xe6 == 0xe2 && flags & 0x18 != 0x08
         && rates >> 4 != 15 && rates & 0x0c != 0x0c)
}

/// A WAV can be longer than a PCM header just from its metadata. Require
/// a format and a nonempty, complete data chunk before replacing the clip.
fn wave_header(bytes: &[u8]) -> bool {
   fn chunk(bytes: &[u8]) -> Option<(&[u8; 4], &[u8], &[u8])> {
      let (id, bytes) = bytes.split_first_chunk()?;
      let (size, bytes) = bytes.split_first_chunk()?;
      let len = u32::from_le_bytes(*size) as usize;
      let (payload, rest) = bytes.split_at_checked(len)?;
      // RIFF pads odd payloads to a word boundary between chunks.
      Some((id, payload, rest.get(len % 2..).unwrap_or_default()))
   }

   // Streamed and recorded WAVs often leave the outer RIFF size unset or
   // 0xFFFFFFFF; check each inner chunk's own declared length instead.
   let Some(rest) = bytes.strip_prefix(b"RIFF") else {
      return false;
   };
   let Some((_, rest)) = rest.split_first_chunk::<4>() else {
      return false;
   };
   let Some(mut chunks) = rest.strip_prefix(b"WAVE") else {
      return false;
   };
   let (mut formatted, mut has_data) = (false, false);
   while let Some((id, payload, rest)) = chunk(chunks) {
      match id {
         b"fmt " => formatted |= payload.len() >= 16,
         b"data" => has_data |= !payload.is_empty(),
         _ => {},
      }
      if formatted && has_data {
         return true;
      }
      chunks = rest;
   }
   false
}

/// What to hand back for the sound at `name`, marking it loaded.
fn replacement(name: *const u8, len: usize) -> Option<&'static [u8]> {
   if name.is_null() || len > 64 {
      return None;
   }
   // SAFETY: the loader passes a `&str` it formatted, live for the call.
   let name = unsafe { slice::from_raw_parts(name, len) };
   let index = SOUNDS
      .get()?
      .binary_search_by(|sound| sound.name.as_bytes().cmp(name))
      .ok()?;
   let mut slots = lock(&SLOTS);
   let slot = slots.get_mut(index)?;
   slot.loaded = true;
   let clip = slot.replacement.clone();
   drop(slots);
   clip.as_ref().map(Clip::serve)
}

unsafe extern "C" fn lookup(out: *mut Found, name: *const u8, len: usize) -> *mut Found {
   let replaced = panic::catch_unwind(AssertUnwindSafe(|| replacement(name, len)))
      .ok()
      .flatten();
   if let (None, Some(original)) = (replaced, ORIGINAL.get()) {
      // SAFETY: the trampoline takes the arguments the caller passed.
      return unsafe { original(out, name, len) };
   }
   if !out.is_null() {
      let bytes = replaced.unwrap_or_default();
      let tag = if replaced.is_some() { FOUND } else { MISSING };
      // SAFETY: `out` is the caller's slot for the lookup's 24-byte result.
      unsafe {
         out.write(Found {
            tag,
            ptr: bytes.as_ptr(),
            len: bytes.len(),
         });
      }
   }
   out
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
   mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
   use super::*;

   #[test]
   fn tags_alone_are_not_audio() {
      for invalid in [
         b"ID3".as_slice(),
         b"ID3\x04\0\0\0\0\0\0",
         b"\xff\xff",
         b"fLaC",
         b"RIFF1234WAVE",
      ] {
         assert!(!audio_header(invalid));
      }
      assert!(audio_header(&SILENCE));
      let tagged = [b"ID3\x04\0\0\0\0\0\x01X".as_slice(), &SILENCE].concat();
      assert!(audio_header(&tagged));
   }

   #[test]
   fn wav_metadata_cannot_stand_in_for_samples() {
      // Mono 16-bit PCM at 8 kHz, an odd-sized metadata chunk and one sample.
      let mut wav = *b"RIFF\x30\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x40\x1f\0\0\
                       \x80\x3e\0\0\x02\0\x10\0JUNK\x01\0\0\0X\0data\x02\0\0\0\0\0";
      assert!(audio_header(&wav));
      assert!(!audio_header(&wav[..wav.len() - 1]));
      // Streamed WAVs with an unset or sentinel outer RIFF size still pass.
      wav[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
      assert!(audio_header(&wav));
      wav[4..8].copy_from_slice(&0x30_u32.to_le_bytes());
      wav[50] = 4; // data declares two samples but only one is present
      assert!(!audio_header(&wav));
      wav[50] = 0;
      assert!(!audio_header(&wav));
      wav[50] = 2;
      wav[46..50].copy_from_slice(b"JUNK");
      assert!(!audio_header(&wav));
      // A `data` chunk before `fmt ` is still valid.
      let reordered = b"RIFF\x26\0\0\0WAVEdata\x02\0\0\0\0\0fmt \x10\0\0\0\x01\0\x01\0\
                        \x40\x1f\0\0\x80\x3e\0\0\x02\0\x10\0";
      assert!(audio_header(reordered));
   }

   #[test]
   fn a_new_import_does_not_change_an_existing_hold() {
      let sound = Sound {
         name: "sounds/message1.mp3".to_owned(),
         file: Mutex::new(Some(Clip::new(Cow::Owned(vec![1])))),
      };
      let first = sound.imported().unwrap();
      *lock(&sound.file) = Some(Clip::new(Cow::Owned(vec![2])));
      let second = sound.imported().unwrap();
      assert_eq!(second.serve(), &[2]);
      assert_eq!(first.serve(), &[1]);
      assert_eq!(first.serve().as_ptr(), first.clone().serve().as_ptr());
   }
}
