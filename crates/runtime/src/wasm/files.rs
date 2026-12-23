//! Write-only exports. Only this host holds paths and open files.

use std::{
   fs,
   io::Write as _,
   path::{
      Path,
      PathBuf,
   },
   sync::Arc,
   time::SystemTime,
};

use wasmtime::component::{
   Accessor,
   HasSelf,
   Resource,
};

use super::{
   Guest,
   bindings::sunbird::plugin::files::{
      self,
      FileError as Error,
   },
   imports::owner,
   session::off_thread,
};

#[derive(Clone)]
pub struct Folder(PathBuf);

pub struct Output {
   name: String,
   file: Arc<fs::File>,
}

impl From<std::io::Error> for Error {
   fn from(err: std::io::Error) -> Self {
      match err.kind() {
         std::io::ErrorKind::AlreadyExists => Self::AlreadyExists,
         _ => Self::Disk,
      }
   }
}

fn desktop() -> Result<&'static dyn crate::Platform, Error> {
   crate::platform()
      .filter(|p| matches!(p.host().0, "windows" | "macos" | "linux"))
      .ok_or(Error::NotOnThisPlatform)
}

fn filename(suggested: &str) -> Result<String, Error> {
   let mut name = suggested
      .trim_matches([' ', '.'])
      .replace(|c: char| c.is_control() || r#"<>:"/\|?*"#.contains(c), "_");
   if name.is_empty() || name.len() > 240 {
      return Err(Error::InvalidName);
   }
   // Windows treats device names as devices even with an extension.
   let stem = name.split('.').next().unwrap_or_default();
   let stem = stem.trim_end().to_ascii_uppercase();
   if matches!(
      stem.as_str(),
      "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$"
   ) || ["COM", "LPT"].iter().any(|prefix| {
      stem
         .strip_prefix(prefix)
         .is_some_and(|n| n.chars().count() == 1 && "0123456789¹²³".contains(n))
   }) {
      name.insert(0, '_');
   }
   Ok(name)
}

fn directory(path: &Path) -> Result<(), Error> {
   let meta = fs::symlink_metadata(path)?;
   #[cfg(windows)]
   {
      use std::os::windows::fs::MetadataExt;
      // Junctions, too, can redirect writes out of the export tree.
      if meta.file_attributes() & 0x400 != 0 {
         return Err(Error::Disk);
      }
   }
   meta.is_dir().then_some(()).ok_or(Error::Disk)
}

impl Folder {
   fn new(home: &Path, plugin: &str) -> Result<Self, Error> {
      let root = home.join("exports");
      fs::create_dir_all(&root)?;
      directory(&root)?;
      let stamp = SystemTime::UNIX_EPOCH
         .elapsed()
         .map_err(|_| Error::Disk)?
         .as_nanos();
      let path = root.join(format!("{}-{stamp}", filename(plugin)?));
      let dir = &mut fs::DirBuilder::new();
      #[cfg(unix)]
      std::os::unix::fs::DirBuilderExt::mode(dir, 0o700);
      dir.create(&path)?;
      Ok(Self(path))
   }

   fn checked(&self) -> Result<&Path, Error> {
      directory(self.0.parent().ok_or(Error::Disk)?)?;
      directory(&self.0)?;
      Ok(&self.0)
   }

   fn create(&self, suggested: &str) -> Result<Output, Error> {
      Output::create(&self.checked()?.join(filename(suggested)?))
   }
}

impl Output {
   fn create(path: &Path) -> Result<Self, Error> {
      let name = path.file_name().ok_or(Error::InvalidName)?;
      let mut options = fs::File::options();
      options.write(true).create_new(true);
      #[cfg(unix)]
      std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
      Ok(Self {
         name: name.to_string_lossy().into_owned(),
         file: Arc::new(options.open(path)?),
      })
   }
}

/// Asks where to save `bytes` and writes them to a new file. Returns its name,
/// or `None` when the user cancelled. Blocks.
pub fn save_bytes(suggested: &str, bytes: &[u8]) -> Result<Option<String>, &'static str> {
   let save = || {
      let platform = desktop()?;
      let choice = platform.save_path(&filename(suggested)?);
      let Some(path) = choice.map_err(|_| Error::Dialog)? else {
         return Ok(None);
      };
      if !path.is_absolute() {
         return Err(Error::Dialog);
      }
      let output = Output::create(&path)?;
      if let Err(err) = (&*output.file).write_all(bytes) {
         // Half a file is no use, and would block another try. Windows
         // removes a file only once it is closed.
         drop(output);
         let _ = fs::remove_file(&path);
         return Err(err.into());
      }
      Ok(Some(output.name))
   };
   save().map_err(|err| {
      match err {
         Error::NotOnThisPlatform => "saving files works on desktop only",
         Error::InvalidName => "not a file name",
         Error::AlreadyExists => "a file of that name is there already",
         Error::Disk => "the file could not be written",
         Error::Dialog => "the Save As dialog could not be shown",
      }
   })
}

impl files::Host for Guest {
   fn new_folder(&mut self) -> Result<Resource<Folder>, Error> {
      desktop()?;
      let home = &crate::state().ok_or(Error::Disk)?.home;
      let folder = Folder::new(home, &self.plugin.name)?;
      self.table.push(folder).map_err(|_| Error::Disk)
   }
}

impl<T: Send> files::HostWithStore<T> for HasSelf<Guest> {
   async fn save_as(
      accessor: &Accessor<T, Self>,
      suggested: String,
   ) -> Result<Option<Resource<Output>>, Error> {
      if accessor.with(|mut access| access.get().blocking) {
         return Err(Error::Dialog);
      }
      let platform = desktop()?;
      let name = filename(&suggested)?;
      let plugin = owner(accessor);
      let choice = off_thread(&plugin, move || platform.save_path(&name))
         .await
         .and_then(Result::ok)
         .ok_or(Error::Dialog)?;
      let Some(path) = choice else {
         return Ok(None);
      };
      if !path.is_absolute() {
         return Err(Error::Dialog);
      }
      let output = off_thread(&plugin, move || Output::create(&path))
         .await
         .ok_or(Error::Disk)??;
      accessor
         .with(|mut access| access.get().table.push(output))
         .map(Some)
         .map_err(|_| Error::Disk)
   }
}

impl files::HostFolder for Guest {
   fn create(
      &mut self,
      folder: Resource<Folder>,
      suggested: String,
   ) -> Result<Resource<Output>, Error> {
      let folder = self.table.get(&folder).map_err(|_| Error::Disk)?;
      let output = folder.create(&suggested)?;
      self.table.push(output).map_err(|_| Error::Disk)
   }

   fn drop(&mut self, folder: Resource<Folder>) -> wasmtime::Result<()> {
      self.table.delete(folder)?;
      Ok(())
   }
}

impl files::HostFile for Guest {
   fn name(&mut self, file: Resource<Output>) -> String {
      self.table.get(&file).map_or_default(|out| out.name.clone())
   }

   fn drop(&mut self, file: Resource<Output>) -> wasmtime::Result<()> {
      self.table.delete(file)?;
      Ok(())
   }
}

impl<T: Send> files::HostFileWithStore<T> for HasSelf<Guest> {
   async fn write(
      accessor: &Accessor<T, Self>,
      file: Resource<Output>,
      chunk: Vec<u8>,
   ) -> Result<(), Error> {
      let file = accessor
         .with(|mut access| {
            let table = &access.get().table;
            table.get(&file).map(|out| Arc::clone(&out.file))
         })
         .map_err(|_| Error::Disk)?;
      off_thread(&owner(accessor), move || (&*file).write_all(&chunk))
         .await
         .ok_or(Error::Disk)??;
      Ok(())
   }
}

impl<T: Send> files::HostFolderWithStore<T> for HasSelf<Guest> {
   async fn show(accessor: &Accessor<T, Self>, folder: Resource<Folder>) -> Result<(), Error> {
      let folder = accessor
         .with(|mut access| access.get().table.get(&folder).cloned())
         .map_err(|_| Error::Disk)?;
      off_thread(&owner(accessor), move || {
         desktop()?
            .show_folder(folder.checked()?)
            .map_err(|_| Error::Dialog)
      })
      .await
      .ok_or(Error::Disk)?
   }
}

#[cfg(test)]
mod tests {
   use super::*;

   #[test]
   fn suggestions_are_portable_leaf_names() {
      for bad in ["", ".", "..", " ... ", &"x".repeat(256)] {
         assert!(matches!(filename(bad), Err(Error::InvalidName)));
      }
      for (suggestion, clean) in [
         (r"../a\b:c?.png ", "_a_b_c_.png"),
         ("nul .txt", "_nul .txt"),
         ("CoM1.log", "_CoM1.log"),
         ("lpt²", "_lpt²"),
         ("COM12.webm", "COM12.webm"),
         ("chat\0data", "chat_data"),
         ("東京.html", "東京.html"),
      ] {
         assert_eq!(filename(suggestion).unwrap(), clean);
      }
   }

   #[test]
   fn exports_keep_siblings_together_and_never_replace_files() {
      let home = std::env::temp_dir().join(format!("sunbird-exports-{}", std::process::id()));
      fs::create_dir(&home).unwrap();
      let folder = Folder::new(&home, "../plugin").unwrap();
      assert_eq!(folder.0.parent().unwrap(), home.join("exports"));
      let page = folder.create("index.html").unwrap();
      let media = folder.create("a/b.png").unwrap();
      (&*media.file).write_all(b"abc").unwrap();
      (&*page.file).write_all(media.name.as_bytes()).unwrap();
      (&*media.file).write_all(b"def").unwrap();
      drop((page, media));
      assert!(matches!(
         folder.create("a:b.png"),
         Err(Error::AlreadyExists)
      ));
      assert_eq!(fs::read(folder.0.join("a_b.png")).unwrap(), b"abcdef");
      assert_eq!(fs::read(folder.0.join("index.html")).unwrap(), b"a_b.png");
      let next = Folder::new(&home, "../plugin").unwrap();
      next.create("index.html").unwrap();
      #[cfg(unix)]
      {
         std::os::unix::fs::symlink(&home, next.0.join("link")).unwrap();
         assert!(next.create("link").is_err());
         fs::rename(&next.0, home.join("moved")).unwrap();
         std::os::unix::fs::symlink(&home, &next.0).unwrap();
         assert!(next.create("escape").is_err());
         assert!(next.checked().is_err());
      }
      fs::remove_dir_all(home).unwrap();
   }
}
