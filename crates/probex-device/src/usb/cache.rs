//! A small TTL cache with in-flight de-duplication, keyed by string.
//!
//! The shape of the caches `app-server.js` kept for `/api/serial/ports` and
//! `/api/usb/tree`: a fresh entry is served as is; concurrent loads of one key share
//! a single loader run; a forced load bypasses the stored entry but still joins a
//! load already in flight. [`TtlCache::get_or_revalidate`] adds the ports route's
//! stale-while-revalidate behaviour (serve the stale entry, refresh in background).

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use probex_domain::ProbeXError;
use tokio::sync::OnceCell;

type Shared<V> = Arc<OnceCell<Result<V, ProbeXError>>>;

/// One stored value and when it was stored.
#[derive(Debug, Clone)]
pub struct CacheEntry<V> {
    pub stored_at: Instant,
    pub value: V,
}

struct State<V> {
    entries: HashMap<String, CacheEntry<V>>,
    inflight: HashMap<String, Shared<V>>,
}

/// Cloning shares the underlying cache.
pub struct TtlCache<V> {
    ttl: Duration,
    state: Arc<Mutex<State<V>>>,
}

impl<V> Clone for TtlCache<V> {
    fn clone(&self) -> Self {
        Self {
            ttl: self.ttl,
            state: Arc::clone(&self.state),
        }
    }
}

impl<V: Clone + Send + Sync + 'static> TtlCache<V> {
    pub fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            state: Arc::new(Mutex::new(State {
                entries: HashMap::new(),
                inflight: HashMap::new(),
            })),
        }
    }

    pub fn ttl(&self) -> Duration {
        self.ttl
    }

    fn lock(&self) -> MutexGuard<'_, State<V>> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The stored entry for `key`, fresh or not.
    pub fn entry(&self, key: &str) -> Option<CacheEntry<V>> {
        self.lock().entries.get(key).cloned()
    }

    /// The stored value for `key` if it is younger than the TTL.
    pub fn get_fresh(&self, key: &str) -> Option<V> {
        self.entry(key)
            .filter(|entry| entry.stored_at.elapsed() < self.ttl)
            .map(|entry| entry.value)
    }

    pub fn insert(&self, key: impl Into<String>, value: V) {
        self.lock().entries.insert(
            key.into(),
            CacheEntry {
                stored_at: Instant::now(),
                value,
            },
        );
    }

    /// Drop every stored entry (in-flight loads are left to finish).
    pub fn clear(&self) {
        self.lock().entries.clear();
    }

    /// Keep only the stored entries for which `keep` returns true.
    pub fn retain(&self, mut keep: impl FnMut(&str, &V) -> bool) {
        self.lock()
            .entries
            .retain(|key, entry| keep(key, &entry.value));
    }

    pub fn is_loading(&self, key: &str) -> bool {
        self.lock().inflight.contains_key(key)
    }

    /// Run `loader` for `key` unless a load is already in flight, in which case join
    /// it. A successful result is stored; an error is returned and not stored.
    pub async fn load<F, Fut>(&self, key: &str, loader: F) -> Result<V, ProbeXError>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<V, ProbeXError>>,
    {
        let cell = Arc::clone(self.lock().inflight.entry(key.to_string()).or_default());
        let state = Arc::clone(&self.state);
        let result = cell
            .get_or_init(|| async move {
                let result = loader().await;
                if let Ok(value) = &result {
                    let mut guard = state
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    guard.entries.insert(
                        key.to_string(),
                        CacheEntry {
                            stored_at: Instant::now(),
                            value: value.clone(),
                        },
                    );
                }
                result
            })
            .await
            .clone();
        let mut guard = self.lock();
        if guard
            .inflight
            .get(key)
            .is_some_and(|current| Arc::ptr_eq(current, &cell))
        {
            guard.inflight.remove(key);
        }
        result
    }

    /// A fresh stored value, else a (de-duplicated) load. `force` skips the stored
    /// value.
    pub async fn get_or_load<F, Fut>(
        &self,
        key: &str,
        force: bool,
        loader: F,
    ) -> Result<V, ProbeXError>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<V, ProbeXError>>,
    {
        if !force {
            if let Some(value) = self.get_fresh(key) {
                return Ok(value);
            }
        }
        self.load(key, loader).await
    }

    /// As [`get_or_load`](Self::get_or_load), except that a stale entry is served
    /// immediately while a background task refreshes it (errors from that refresh
    /// are dropped: a stale answer beats none). Requires a Tokio runtime.
    pub async fn get_or_revalidate<F, Fut>(
        &self,
        key: &str,
        force: bool,
        loader: F,
    ) -> Result<V, ProbeXError>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<V, ProbeXError>> + Send + 'static,
    {
        if !force {
            if let Some(entry) = self.entry(key) {
                if entry.stored_at.elapsed() >= self.ttl {
                    let cache = self.clone();
                    let key = key.to_string();
                    tokio::spawn(async move {
                        let _ = cache.load(&key, loader).await;
                    });
                }
                return Ok(entry.value);
            }
        }
        self.load(key, loader).await
    }
}
