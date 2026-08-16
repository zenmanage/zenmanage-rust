use std::{sync::Arc, time::Duration};

use crate::{
    api_client::ApiClient,
    cache::{SharedCache, filesystem::FileSystemCache, memory::MemoryCache, null::NullCache},
    config::{CacheBackendType, Config},
    errors::Result,
    flag_manager::FlagManager,
    rule_engine::RuleEngine,
};

/// Main SDK entry point.
#[derive(Clone)]
pub struct Zenmanage {
    flag_manager: FlagManager,
}

impl Zenmanage {
    pub fn new(config: Config) -> Result<Self> {
        let cache = Self::create_cache(&config);

        let api_client = Arc::new(ApiClient::new(
            &config.environment_token,
            &config.api_endpoint,
            config.enable_usage_reporting,
            &config.client_agent,
            &config.sdk_version,
        )?);

        let flag_manager = FlagManager::new(
            api_client,
            cache,
            RuleEngine,
            Duration::from_secs(config.cache_ttl_seconds),
        );

        Ok(Self { flag_manager })
    }

    pub fn flags(&self) -> FlagManager {
        self.flag_manager.clone()
    }

    fn create_cache(config: &Config) -> SharedCache {
        if let Some(custom_cache) = &config.custom_cache {
            return custom_cache.clone();
        }

        match config.cache_backend {
            CacheBackendType::Memory => Arc::new(MemoryCache::new()),
            CacheBackendType::FileSystem => Arc::new(FileSystemCache::new(
                config
                    .cache_directory
                    .clone()
                    .expect("cache directory is validated in ConfigBuilder"),
            )),
            CacheBackendType::Null => Arc::new(NullCache::new()),
        }
    }
}
