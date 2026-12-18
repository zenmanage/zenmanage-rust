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
    /// Creates the SDK.
    ///
    /// # Errors
    ///
    /// Fails when the configuration can't be turned into HTTP headers or a URL.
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

    /// A flag manager. Every manager shares the same loaded rules, so call this
    /// as often as you like, then scope it with
    /// [`with_context`](FlagManager::with_context).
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

#[cfg(test)]
mod tests {
    use crate::{
        cache::CacheBackend,
        config::ConfigBuilder,
        test_server::{Reply, TestServer},
    };

    use super::*;

    const RULES: &str = r#"{"version":"1","flags":[{"version":"1","type":"boolean","key":"new-ui","name":"New UI","target":{"value":{"value":{"boolean":true}}},"rules":[]}]}"#;

    async fn api() -> TestServer {
        TestServer::start(|base, _, request| {
            let body = if request.starts_with("GET /v1/flag-json ") {
                format!(r#"{{"data":{{"cdn":"{base}","path":"/rules.json"}}}}"#)
            } else if request.starts_with("GET /rules.json ") {
                RULES.to_owned()
            } else {
                String::new()
            };
            Reply::Status(200, body)
        })
        .await
    }

    fn builder(endpoint: &str) -> ConfigBuilder {
        ConfigBuilder::create()
            .with_environment_token("srv_test")
            .with_api_endpoint(endpoint)
    }

    async fn evaluate_twice(config: Config) {
        let sdk = Zenmanage::new(config).expect("sdk");

        for _ in 0..2 {
            let flag = sdk
                .flags()
                .single("new-ui", None::<bool>)
                .await
                .expect("flag");
            assert!(flag.is_enabled());
        }
        sdk.flags().flush_usage().await;
    }

    #[tokio::test]
    async fn evaluates_and_reports_with_every_cache_backend() {
        let directory = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(format!("target/test-cache-{}", std::process::id()));
        // A directory left by an earlier failed run would skip the first fetch.
        let _ = std::fs::remove_dir_all(&directory);

        for backend in [
            CacheBackendType::Memory,
            CacheBackendType::FileSystem,
            CacheBackendType::Null,
        ] {
            let server = api().await;
            let config = builder(&server.url)
                .with_cache_backend(backend)
                .with_cache_directory(&directory)
                .build()
                .expect("config");

            evaluate_twice(config).await;

            // Metadata and rules once, then a usage report per evaluation.
            assert_eq!(server.requests().len(), 4);
        }

        assert!(directory.join("zenmanage_rules_v2.json").exists());
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[tokio::test]
    async fn a_custom_cache_replaces_the_built_in_one() {
        let server = api().await;
        let cache = Arc::new(MemoryCache::new());
        let config = builder(&server.url)
            .with_cache(cache.clone())
            .build()
            .expect("config");

        evaluate_twice(config).await;

        assert!(
            cache
                .get("zenmanage_rules_v2")
                .await
                .expect("get")
                .is_some()
        );
    }

    #[test]
    fn rejects_a_configuration_that_cannot_reach_an_api() {
        let config = builder("not a url").build().expect("config");

        assert!(Zenmanage::new(config).is_err());
    }
}
