use std::{collections::HashMap, sync::Arc, time::Duration};

use tokio::sync::RwLock;

use super::{CacheBackend, CacheFuture};

#[derive(Clone, Debug)]
struct CacheEntry {
    value: String,
    /// `None` when the TTL is too large to ever pass.
    expires_at: Option<std::time::Instant>,
}

/// In-memory cache backend suitable for most server runtimes.
#[derive(Clone, Debug, Default)]
pub struct MemoryCache {
    store: Arc<RwLock<HashMap<String, CacheEntry>>>,
}

impl MemoryCache {
    /// An empty cache.
    pub fn new() -> Self {
        Self::default()
    }
}

impl CacheBackend for MemoryCache {
    fn get<'a>(&'a self, key: &'a str) -> CacheFuture<'a, Option<String>> {
        Box::pin(async move {
            let mut store = self.store.write().await;

            // Removed under the lock it was checked under, so never a value set since.
            let expired = store
                .get(key)
                .and_then(|entry| entry.expires_at)
                .is_some_and(|expires_at| std::time::Instant::now() >= expires_at);

            if expired {
                store.remove(key);
                return Ok(None);
            }

            Ok(store.get(key).map(|entry| entry.value.clone()))
        })
    }

    fn set<'a>(&'a self, key: &'a str, value: String, ttl: Duration) -> CacheFuture<'a, ()> {
        Box::pin(async move {
            let entry = CacheEntry {
                value,
                expires_at: std::time::Instant::now().checked_add(ttl),
            };

            self.store.write().await.insert(key.to_owned(), entry);
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[tokio::test]
    async fn stores_and_expires_values() {
        let cache = MemoryCache::new();
        cache
            .set("rules", "cached".to_owned(), Duration::from_millis(5))
            .await
            .expect("set");
        assert_eq!(
            cache.get("rules").await.expect("get"),
            Some("cached".to_owned())
        );

        tokio::time::sleep(Duration::from_millis(7)).await;
        assert_eq!(cache.get("rules").await.expect("get"), None);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_read_never_removes_a_value_that_was_just_set() {
        let cache = MemoryCache::new();
        for round in 0..2_000 {
            let set = |value: &str, ttl| cache.set("rules", value.to_owned(), ttl);
            set("old", Duration::ZERO).await.expect("set");
            let reader = tokio::spawn({
                let cache = cache.clone();
                async move { cache.get("rules").await }
            });
            set("new", Duration::from_secs(30)).await.expect("set");
            reader.await.expect("reader").expect("get");

            let value = cache.get("rules").await.expect("get");
            assert_eq!(value.as_deref(), Some("new"), "round {round}");
        }
    }
}
