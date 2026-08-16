use std::{future::Future, pin::Pin, sync::Arc, time::Duration};

use crate::errors::Result;

pub mod filesystem;
pub mod memory;
pub mod null;

pub type CacheFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>;

/// Cache backend abstraction used for rules payload caching.
pub trait CacheBackend: Send + Sync {
    fn get<'a>(&'a self, key: &'a str) -> CacheFuture<'a, Option<String>>;
    fn set<'a>(&'a self, key: &'a str, value: String, ttl: Duration) -> CacheFuture<'a, ()>;
}

pub type SharedCache = Arc<dyn CacheBackend>;
