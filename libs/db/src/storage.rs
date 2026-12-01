//! Disk retention and peer-cache configuration for mirror databases.

use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::evict::Eviction;
use crate::peer_cache::PeerCache;

/// Disk retention policy for a mirror database and its persistent peer cache.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StorageConfig {
    /// Eviction policy applied to inactive spans while the database is open.
    pub eviction: Eviction,
    /// Root directory for per-peer caches, or [`PeerCache::default_root`] when `None`.
    pub cache_dir: Option<PathBuf>,
    /// Maximum total disk usage across all cached peer databases.
    ///
    /// [`PeerCache::prune`] removes the least recently used caches until
    /// total usage is within this limit.
    pub cache_max_bytes: u64,
    /// Maximum time a cached peer database may remain unused before
    /// [`PeerCache::prune`] removes it.
    pub cache_max_idle: Duration,
}

impl StorageConfig {
    pub const DEFAULT_CACHE_MAX_BYTES: u64 = 20 << 30;
    pub const DEFAULT_CACHE_MAX_IDLE: Duration = Duration::from_secs(30 * 24 * 60 * 60);

    /// Returns the [`PeerCache`] configured by `cache_dir`, falling back to
    /// [`PeerCache::default_root`]. Returns `None` if neither is available.
    pub fn peer_cache(&self) -> Option<PeerCache> {
        self.cache_dir
            .clone()
            .or_else(PeerCache::default_root)
            .map(PeerCache::new)
    }

    /// Prunes `cache` according to [`Self::cache_max_bytes`] and
    /// [`Self::cache_max_idle`], skipping `skip` if provided.
    pub fn prune_cache(
        &self,
        cache: &PeerCache,
        skip: Option<metor_proto_wkt::InstanceId>,
    ) -> Vec<PathBuf> {
        cache.prune(self.cache_max_bytes, self.cache_max_idle, skip)
    }
}

impl Default for StorageConfig {
    fn default() -> Self {
        Self {
            eviction: Eviction::default(),
            cache_dir: None,
            cache_max_bytes: Self::DEFAULT_CACHE_MAX_BYTES,
            cache_max_idle: Self::DEFAULT_CACHE_MAX_IDLE,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        let config = StorageConfig {
            eviction: Eviction::Budget { max_bytes: 1 << 30 },
            cache_dir: Some("/tmp/peers".into()),
            ..Default::default()
        };
        let bytes = postcard::to_allocvec(&config).unwrap();
        assert_eq!(
            postcard::from_bytes::<StorageConfig>(&bytes).unwrap(),
            config
        );
        assert_eq!(
            StorageConfig::default().cache_max_bytes,
            20 * 1024 * 1024 * 1024
        );
    }
}
