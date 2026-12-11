//! The server of the channel on screen, for `Platform::here`. Desktop knows
//! only the channel, and Phoenix keys a channel's cache row
//! `<guild:020>:<channel:020>`, with a zero server for DMs.

use std::{
   collections::HashMap,
   path::{
      Path,
      PathBuf,
   },
   sync::{
      Mutex,
      PoisonError,
   },
};

use phoenix_runtime::store::{
   ChannelHolder,
   channel_holder_in,
};

/// Channels already looked up and who holds each, scoped to one account's
/// cache database. A channel's server never changes, so answers stay until the
/// account switches or the map grows past [`KEPT`].
const KEPT: usize = 4096;

struct Cache {
   database: PathBuf,
   known:    HashMap<u64, ChannelHolder>,
}

impl Cache {
   fn get(&self, database: &Path, channel: u64) -> Option<ChannelHolder> {
      (self.database == database)
         .then(|| self.known.get(&channel).copied())
         .flatten()
   }

   fn insert(&mut self, database: &Path, channel: u64, holder: ChannelHolder) {
      if self.database != database {
         self.database = database.to_path_buf();
         self.known.clear();
      } else if self.known.len() >= KEPT {
         self.known.clear();
      }
      self.known.insert(channel, holder);
   }
}

static KNOWN: Mutex<Option<Cache>> = Mutex::new(None);

/// The server holding `channel`, from its cache row; none for a DM or a
/// channel the cache doesn't hold (yet: that isn't remembered).
pub fn guild(database: &Path, channel: u64) -> Option<u64> {
   let known = KNOWN
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .as_ref()
      .and_then(|cache| cache.get(database, channel));
   match known.or_else(|| lookup(database, channel))? {
      ChannelHolder::Guild(guild) => Some(guild),
      ChannelHolder::Dm => None,
   }
}

/// Asks the cache who holds `channel`, and remembers the answer for `database`.
fn lookup(database: &Path, channel: u64) -> Option<ChannelHolder> {
   let holder = channel_holder_in(database, channel)?;
   let mut guard = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
   let cache = guard.get_or_insert_with(|| {
      Cache {
         database: database.to_path_buf(),
         known:    HashMap::new(),
      }
   });
   cache.insert(database, channel, holder);
   drop(guard);
   Some(holder)
}

#[cfg(test)]
mod tests {
   use std::{
      collections::HashMap,
      path::Path,
   };

   use phoenix_runtime::store::ChannelHolder;

   use super::Cache;

   #[test]
   fn cache_keeps_guild_and_dm_per_database() {
      let db_a = Path::new("account-a/cache.sqlite");
      let db_b = Path::new("account-b/cache.sqlite");
      let mut cache = Cache {
         database: db_a.to_path_buf(),
         known:    HashMap::new(),
      };
      cache.insert(db_a, 7, ChannelHolder::Guild(112_233_445_566_778_899));
      cache.insert(db_a, 8, ChannelHolder::Dm);
      assert_eq!(
         cache.get(db_a, 7),
         Some(ChannelHolder::Guild(112_233_445_566_778_899))
      );
      assert_eq!(cache.get(db_a, 8), Some(ChannelHolder::Dm));
      // Switching to another account's database must not serve the previous
      // account's cached mapping.
      assert_eq!(cache.get(db_b, 7), None);
      cache.insert(db_b, 9, ChannelHolder::Guild(42));
      assert_eq!(cache.get(db_a, 7), None);
      assert_eq!(cache.get(db_b, 9), Some(ChannelHolder::Guild(42)));
   }
}
