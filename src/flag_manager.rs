use std::{sync::Arc, time::Duration};

use tokio::sync::RwLock;

use crate::{
    api_client::RulesApiClient,
    cache::SharedCache,
    context::Context,
    defaults::DefaultsCollection,
    errors::{Result, ZenmanageError},
    flag::{Flag, FlagValue},
    rollout::is_in_bucket,
    rule_engine::RuleEngine,
    types::{FlagData, FlagTarget, FlagType},
};

const CACHE_KEY: &str = "zenmanage_rules";

/// Async flag manager that fetches, caches, and evaluates flags.
#[derive(Clone)]
pub struct FlagManager {
    api_client: Arc<dyn RulesApiClient>,
    cache: SharedCache,
    rule_engine: RuleEngine,
    cache_ttl: Duration,
    flags: Arc<RwLock<Option<Vec<Flag>>>>,
    context: Context,
    defaults: DefaultsCollection,
}

impl FlagManager {
    pub fn new(
        api_client: Arc<dyn RulesApiClient>,
        cache: SharedCache,
        rule_engine: RuleEngine,
        cache_ttl: Duration,
    ) -> Self {
        Self {
            api_client,
            cache,
            rule_engine,
            cache_ttl,
            flags: Arc::new(RwLock::new(None)),
            context: Context::default(),
            defaults: DefaultsCollection::new(),
        }
    }

    pub fn with_context(mut self, context: Context) -> Self {
        self.context = context;
        self
    }

    pub fn with_defaults(mut self, defaults: DefaultsCollection) -> Self {
        self.defaults = defaults;
        self
    }

    pub async fn all(&self) -> Result<Vec<Flag>> {
        self.ensure_rules_loaded().await?;
        let flags = self.flags.read().await;
        let rules = flags.as_ref().map(Vec::as_slice).unwrap_or(&[]);

        rules
            .iter()
            .cloned()
            .map(|flag| self.evaluate_flag(flag))
            .collect::<Result<Vec<_>>>()
    }

    pub async fn single(
        &self,
        key: &str,
        default_value: Option<impl Into<FlagValue>>,
    ) -> Result<Flag> {
        self.load_flags_or_fall_back_to_defaults().await;

        let default_value: Option<FlagValue> = default_value.map(Into::into);

        {
            let flags = self.flags.read().await;
            if let Some(found) = flags
                .as_ref()
                .and_then(|items| items.iter().find(|flag| flag.key() == key))
            {
                let effective_default = self.resolve_effective_default(key, default_value.as_ref());
                self.api_client
                    .report_usage(
                        key,
                        self.usage_context().as_ref(),
                        effective_default.as_ref(),
                    )
                    .await?;
                return self.evaluate_flag(found.clone());
            }
        }

        if let Some(default_value) = default_value {
            self.api_client
                .report_usage(key, self.usage_context().as_ref(), Some(&default_value))
                .await?;
            return Ok(Flag::from_default(key, default_value));
        }

        if let Some(default_value) = self.defaults.get(key).cloned() {
            self.api_client
                .report_usage(key, self.usage_context().as_ref(), Some(&default_value))
                .await?;
            return Ok(Flag::from_default(key, default_value));
        }

        Err(ZenmanageError::Evaluation(format!("flag not found: {key}")))
    }

    pub async fn refresh_rules(&self) -> Result<()> {
        self.load_rules_from_api().await
    }

    /// Ensure rules are loaded, falling back to treating them as absent (so
    /// callers fall through to their own default handling) if rule-loading
    /// fails outright — e.g. the environment is unreachable or invalid.
    ///
    /// Unlike `ensure_rules_loaded`, this never surfaces the load error to
    /// the caller. It exists specifically for `single()`, which must still
    /// serve a caller-provided default even when rules can't be loaded.
    /// `refresh_rules()` intentionally does not use this — an explicit
    /// refresh should still surface its own failure.
    async fn load_flags_or_fall_back_to_defaults(&self) {
        if let Err(err) = self.ensure_rules_loaded().await {
            log::warn!(
                "zenmanage: failed to load rules, falling back to configured defaults: {err}"
            );
        }
    }

    async fn ensure_rules_loaded(&self) -> Result<()> {
        {
            let flags = self.flags.read().await;
            if flags.is_some() {
                return Ok(());
            }
        }

        if let Some(cached) = self.cache.get(CACHE_KEY).await?
            && let Ok(response) = serde_json::from_str::<crate::types::RulesResponse>(&cached)
        {
            let mut write_guard = self.flags.write().await;
            *write_guard = Some(Self::known_flags(response.flags));
            return Ok(());
        }

        self.load_rules_from_api().await
    }

    async fn load_rules_from_api(&self) -> Result<()> {
        let response = self.api_client.get_rules().await?;
        let encoded = serde_json::to_string(&response)?;
        self.cache.set(CACHE_KEY, encoded, self.cache_ttl).await?;

        let mut write_guard = self.flags.write().await;
        *write_guard = Some(Self::known_flags(response.flags));

        Ok(())
    }

    /// Converts flag payloads into evaluable `Flag`s, dropping any whose
    /// `type` this SDK release doesn't recognize (e.g. a future flag type
    /// served before this SDK understands it). Each dropped flag is logged
    /// once so it isn't silently swallowed; callers still get their default
    /// value through the normal "flag not found" fallback in `single`.
    fn known_flags(flags: Vec<FlagData>) -> Vec<Flag> {
        flags
            .into_iter()
            .filter_map(|data| {
                if data.flag_type == FlagType::Unknown {
                    log::warn!(
                        "zenmanage: flag \"{}\" has a type this SDK version doesn't recognize; \
                         skipping it and falling back to the caller-provided default",
                        data.key
                    );
                    return None;
                }

                Some(Flag::from_data(data))
            })
            .collect()
    }

    fn evaluate_flag(&self, flag: Flag) -> Result<Flag> {
        let (target, rules) = if let Some(rollout) = flag.rollout() {
            let in_bucket = is_in_bucket(
                rollout.salt.as_str(),
                self.context.identifier.as_deref(),
                rollout.percentage,
            )?;

            if in_bucket {
                (rollout.target.clone(), rollout.rules.clone())
            } else {
                (flag.target().clone(), flag.rules().to_vec())
            }
        } else {
            (flag.target().clone(), flag.rules().to_vec())
        };

        if rules.is_empty() {
            return Ok(self.flag_with_target(flag, target));
        }

        if let Some(matched_rule) = self.rule_engine.evaluate(&rules, &self.context) {
            let merged_target = FlagTarget {
                version: target.version.clone(),
                expired_at: target.expired_at.clone(),
                published_at: target.published_at.clone(),
                scheduled_at: target.scheduled_at.clone(),
                value: matched_rule.value.clone(),
            };

            return Ok(self.flag_with_target(flag, merged_target));
        }

        Ok(self.flag_with_target(flag, target))
    }

    fn flag_with_target(&self, flag: Flag, target: FlagTarget) -> Flag {
        let mut data = flag.into_data();
        data.target = target;
        Flag::from_data(data)
    }

    /// Resolve the default value that would be used if this flag fell back,
    /// prioritizing the inline parameter over a `DefaultsCollection` entry.
    fn resolve_effective_default(
        &self,
        key: &str,
        default_value: Option<&FlagValue>,
    ) -> Option<FlagValue> {
        default_value
            .cloned()
            .or_else(|| self.defaults.get(key).cloned())
    }

    fn usage_context(&self) -> Option<Context> {
        if self.context.is_anonymous() {
            return None;
        }

        Some(self.context.clone())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use async_trait::async_trait;

    use crate::{
        api_client::RulesApiClient,
        cache::memory::MemoryCache,
        context::Context,
        rule_engine::RuleEngine,
        types::{FlagData, FlagTarget, FlagType, PrimitiveValue, RuleValue, RulesResponse},
    };

    use super::*;

    #[derive(Clone, Debug, Default)]
    struct LastReportedUsage {
        key: String,
        default_value: Option<FlagValue>,
    }

    #[derive(Debug)]
    struct FakeApiClient {
        response: RulesResponse,
        last_reported: Mutex<Option<LastReportedUsage>>,
    }

    impl FakeApiClient {
        fn new(response: RulesResponse) -> Self {
            Self {
                response,
                last_reported: Mutex::new(None),
            }
        }

        fn last_reported(&self) -> Option<LastReportedUsage> {
            self.last_reported.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl RulesApiClient for FakeApiClient {
        async fn get_rules(&self) -> Result<RulesResponse> {
            Ok(self.response.clone())
        }

        async fn report_usage(
            &self,
            key: &str,
            _context: Option<&Context>,
            default_value: Option<&FlagValue>,
        ) -> Result<()> {
            *self.last_reported.lock().unwrap() = Some(LastReportedUsage {
                key: key.to_owned(),
                default_value: default_value.cloned(),
            });
            Ok(())
        }
    }

    /// Simulates an unreachable/invalid environment: every rules fetch fails.
    /// `report_usage` still succeeds so tests can assert on what was reported.
    #[derive(Debug, Default)]
    struct FailingApiClient {
        last_reported: Mutex<Option<LastReportedUsage>>,
    }

    impl FailingApiClient {
        fn last_reported(&self) -> Option<LastReportedUsage> {
            self.last_reported.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl RulesApiClient for FailingApiClient {
        async fn get_rules(&self) -> Result<RulesResponse> {
            Err(ZenmanageError::FetchRules {
                message: "could not resolve host".to_owned(),
                status_code: None,
            })
        }

        async fn report_usage(
            &self,
            key: &str,
            _context: Option<&Context>,
            default_value: Option<&FlagValue>,
        ) -> Result<()> {
            *self.last_reported.lock().unwrap() = Some(LastReportedUsage {
                key: key.to_owned(),
                default_value: default_value.cloned(),
            });
            Ok(())
        }
    }

    fn flag(key: &str, enabled: bool) -> FlagData {
        FlagData {
            version: "1".to_owned(),
            flag_type: FlagType::Boolean,
            key: key.to_owned(),
            name: key.to_owned(),
            target: FlagTarget {
                version: None,
                expired_at: None,
                published_at: None,
                scheduled_at: None,
                value: RuleValue {
                    version: None,
                    value: PrimitiveValue {
                        boolean: Some(enabled),
                        string: None,
                        number: None,
                        json: None,
                    },
                },
            },
            rules: Vec::new(),
            rollout: None,
        }
    }

    #[tokio::test]
    async fn gets_single_flag() {
        let api_client = Arc::new(FakeApiClient::new(RulesResponse {
            version: "1".to_owned(),
            flags: vec![flag("new-dashboard", true)],
        }));

        let manager = FlagManager::new(
            api_client,
            Arc::new(MemoryCache::new()),
            RuleEngine,
            Duration::from_secs(30),
        );

        let flag = manager
            .single("new-dashboard", Option::<FlagValue>::None)
            .await
            .expect("flag");
        assert!(flag.is_enabled());
    }

    #[tokio::test]
    async fn falls_back_to_default() {
        let api_client = Arc::new(FakeApiClient::new(RulesResponse {
            version: "1".to_owned(),
            flags: vec![],
        }));

        let manager = FlagManager::new(
            api_client,
            Arc::new(MemoryCache::new()),
            RuleEngine,
            Duration::from_secs(30),
        );

        let flag = manager
            .single("missing", Some(true))
            .await
            .expect("default flag");
        assert!(flag.is_enabled());
    }

    #[tokio::test]
    async fn reports_usage_with_inline_default_value_when_flag_missing() {
        let api_client = Arc::new(FakeApiClient::new(RulesResponse {
            version: "1".to_owned(),
            flags: vec![],
        }));

        let manager = FlagManager::new(
            api_client.clone(),
            Arc::new(MemoryCache::new()),
            RuleEngine,
            Duration::from_secs(30),
        );

        manager
            .single("missing", Some(true))
            .await
            .expect("default flag");

        let reported = api_client.last_reported().expect("usage reported");
        assert_eq!(reported.key, "missing");
        assert_eq!(reported.default_value, Some(FlagValue::Boolean(true)));
    }

    #[tokio::test]
    async fn reports_usage_with_defaults_collection_value_when_flag_missing() {
        let api_client = Arc::new(FakeApiClient::new(RulesResponse {
            version: "1".to_owned(),
            flags: vec![],
        }));

        let defaults =
            DefaultsCollection::new().set("missing", FlagValue::String("fallback".to_owned()));

        let manager = FlagManager::new(
            api_client.clone(),
            Arc::new(MemoryCache::new()),
            RuleEngine,
            Duration::from_secs(30),
        )
        .with_defaults(defaults);

        manager
            .single("missing", Option::<FlagValue>::None)
            .await
            .expect("default flag");

        let reported = api_client.last_reported().expect("usage reported");
        assert_eq!(reported.key, "missing");
        assert_eq!(
            reported.default_value,
            Some(FlagValue::String("fallback".to_owned()))
        );
    }

    #[tokio::test]
    async fn reports_usage_without_default_value_when_flag_found_and_no_default_given() {
        let api_client = Arc::new(FakeApiClient::new(RulesResponse {
            version: "1".to_owned(),
            flags: vec![flag("new-dashboard", true)],
        }));

        let manager = FlagManager::new(
            api_client.clone(),
            Arc::new(MemoryCache::new()),
            RuleEngine,
            Duration::from_secs(30),
        );

        manager
            .single("new-dashboard", Option::<FlagValue>::None)
            .await
            .expect("flag");

        let reported = api_client.last_reported().expect("usage reported");
        assert_eq!(reported.key, "new-dashboard");
        assert_eq!(reported.default_value, None);
    }

    #[tokio::test]
    async fn reports_usage_with_inline_default_value_when_flag_found() {
        let api_client = Arc::new(FakeApiClient::new(RulesResponse {
            version: "1".to_owned(),
            flags: vec![flag("new-dashboard", true)],
        }));

        let manager = FlagManager::new(
            api_client.clone(),
            Arc::new(MemoryCache::new()),
            RuleEngine,
            Duration::from_secs(30),
        );

        manager
            .single("new-dashboard", Some(false))
            .await
            .expect("flag");

        let reported = api_client.last_reported().expect("usage reported");
        assert_eq!(reported.key, "new-dashboard");
        assert_eq!(reported.default_value, Some(FlagValue::Boolean(false)));
    }

    #[tokio::test]
    async fn reports_usage_with_defaults_collection_value_when_flag_found() {
        let api_client = Arc::new(FakeApiClient::new(RulesResponse {
            version: "1".to_owned(),
            flags: vec![flag("new-dashboard", true)],
        }));

        let defaults = DefaultsCollection::new().set("new-dashboard", FlagValue::Boolean(false));

        let manager = FlagManager::new(
            api_client.clone(),
            Arc::new(MemoryCache::new()),
            RuleEngine,
            Duration::from_secs(30),
        )
        .with_defaults(defaults);

        manager
            .single("new-dashboard", Option::<FlagValue>::None)
            .await
            .expect("flag");

        let reported = api_client.last_reported().expect("usage reported");
        assert_eq!(reported.key, "new-dashboard");
        assert_eq!(reported.default_value, Some(FlagValue::Boolean(false)));
    }

    #[tokio::test]
    async fn inline_default_takes_priority_over_defaults_collection_when_flag_found() {
        let api_client = Arc::new(FakeApiClient::new(RulesResponse {
            version: "1".to_owned(),
            flags: vec![flag("new-dashboard", true)],
        }));

        let defaults = DefaultsCollection::new().set("new-dashboard", FlagValue::Boolean(false));

        let manager = FlagManager::new(
            api_client.clone(),
            Arc::new(MemoryCache::new()),
            RuleEngine,
            Duration::from_secs(30),
        )
        .with_defaults(defaults);

        manager
            .single("new-dashboard", Some(true))
            .await
            .expect("flag");

        let reported = api_client.last_reported().expect("usage reported");
        assert_eq!(reported.key, "new-dashboard");
        assert_eq!(reported.default_value, Some(FlagValue::Boolean(true)));
    }

    #[tokio::test]
    async fn unknown_flag_type_in_payload_does_not_fail_the_whole_payload() {
        // Mirrors the wire payload the CDN will send for a flag type this
        // SDK release predates: normal boolean/string flags alongside one
        // flag whose `type` this SDK release doesn't recognize yet.
        let raw_payload = r#"{
            "version": "1",
            "flags": [
                {
                    "version": "1",
                    "type": "boolean",
                    "key": "new-dashboard",
                    "name": "new-dashboard",
                    "target": {
                        "value": { "value": { "boolean": true } }
                    },
                    "rules": []
                },
                {
                    "version": "1",
                    "type": "string",
                    "key": "welcome-message",
                    "name": "welcome-message",
                    "target": {
                        "value": { "value": { "string": "hello" } }
                    },
                    "rules": []
                },
                {
                    "version": "1",
                    "type": "some-future-type",
                    "key": "feature-config",
                    "name": "feature-config",
                    "target": {
                        "value": { "value": { "future": {"limit": 5, "enabled": true} } }
                    },
                    "rules": []
                }
            ]
        }"#;

        let response: RulesResponse = serde_json::from_str(raw_payload)
            .expect("a payload containing one unknown flag type must not fail the whole parse");

        let api_client = Arc::new(FakeApiClient::new(response));

        let manager = FlagManager::new(
            api_client,
            Arc::new(MemoryCache::new()),
            RuleEngine,
            Duration::from_secs(30),
        );

        // Known flags alongside the unrecognized one still evaluate normally.
        let boolean_flag = manager
            .single("new-dashboard", Option::<FlagValue>::None)
            .await
            .expect("boolean flag");
        assert!(boolean_flag.is_enabled());

        let string_flag = manager
            .single("welcome-message", Option::<FlagValue>::None)
            .await
            .expect("string flag");
        assert_eq!(string_flag.as_string(), "hello");

        // The unrecognized-typed flag falls back to the caller's default instead of erroring.
        let unknown_type_flag = manager
            .single("feature-config", Some("fallback"))
            .await
            .expect("unknown-typed flag should fall back to the default, not error");
        assert_eq!(unknown_type_flag.as_string(), "fallback");

        // It's also excluded from `all()` rather than surfacing as a bogus value.
        let all_flags = manager.all().await.expect("all flags");
        assert!(!all_flags.iter().any(|flag| flag.key() == "feature-config"));
        assert_eq!(all_flags.len(), 2);
    }

    #[tokio::test]
    async fn json_flag_in_payload_parses_and_evaluates_normally() {
        // A `json`-typed flag is now a fully recognized type (unlike the
        // still-unknown-type case above): it must parse, stay out of the
        // "unknown, fall back to default" path, and evaluate to its decoded
        // value alongside ordinary boolean/string flags in the same payload.
        let raw_payload = r#"{
            "version": "1",
            "flags": [
                {
                    "version": "1",
                    "type": "boolean",
                    "key": "new-dashboard",
                    "name": "new-dashboard",
                    "target": {
                        "value": { "value": { "boolean": true } }
                    },
                    "rules": []
                },
                {
                    "version": "1",
                    "type": "string",
                    "key": "welcome-message",
                    "name": "welcome-message",
                    "target": {
                        "value": { "value": { "string": "hello" } }
                    },
                    "rules": []
                },
                {
                    "version": "1",
                    "type": "json",
                    "key": "feature-config",
                    "name": "feature-config",
                    "target": {
                        "value": { "value": { "json": {"limit": 5, "enabled": true} } }
                    },
                    "rules": []
                }
            ]
        }"#;

        let response: RulesResponse = serde_json::from_str(raw_payload)
            .expect("a payload containing a json-typed flag must parse");

        let api_client = Arc::new(FakeApiClient::new(response));

        let manager = FlagManager::new(
            api_client,
            Arc::new(MemoryCache::new()),
            RuleEngine,
            Duration::from_secs(30),
        );

        let boolean_flag = manager
            .single("new-dashboard", Option::<FlagValue>::None)
            .await
            .expect("boolean flag");
        assert!(boolean_flag.is_enabled());

        let string_flag = manager
            .single("welcome-message", Option::<FlagValue>::None)
            .await
            .expect("string flag");
        assert_eq!(string_flag.as_string(), "hello");

        // The json-typed flag resolves to its own decoded value, not the caller's default.
        let json_flag = manager
            .single("feature-config", Some("fallback"))
            .await
            .expect("json flag");
        assert_eq!(
            json_flag.as_json(),
            serde_json::json!({"limit": 5, "enabled": true})
        );

        // It's included in `all()` like any other recognized flag type.
        let all_flags = manager.all().await.expect("all flags");
        assert!(all_flags.iter().any(|flag| flag.key() == "feature-config"));
        assert_eq!(all_flags.len(), 3);
    }

    #[tokio::test]
    async fn json_default_is_reported_and_returned_when_flag_missing() {
        let api_client = Arc::new(FakeApiClient::new(RulesResponse {
            version: "1".to_owned(),
            flags: vec![],
        }));

        let manager = FlagManager::new(
            api_client.clone(),
            Arc::new(MemoryCache::new()),
            RuleEngine,
            Duration::from_secs(30),
        );

        let default_payload = serde_json::json!({"mode": "dark"});
        let flag = manager
            .single("theme-config", Some(default_payload.clone()))
            .await
            .expect("default flag");

        assert_eq!(flag.as_json(), default_payload);

        let reported = api_client.last_reported().expect("usage reported");
        assert_eq!(reported.key, "theme-config");
        assert_eq!(
            reported.default_value,
            Some(FlagValue::Json(default_payload))
        );
    }

    #[tokio::test]
    async fn single_falls_back_to_inline_default_when_rules_load_fails() {
        // Regression test for ZEN-1748: a client on an unreachable/invalid
        // environment must still serve the caller-provided default instead
        // of returning the rules-load error.
        let api_client = Arc::new(FailingApiClient::default());

        let manager = FlagManager::new(
            api_client.clone(),
            Arc::new(MemoryCache::new()),
            RuleEngine,
            Duration::from_secs(30),
        );

        let flag = manager
            .single("parity-missing-json-inline-default", Some(true))
            .await
            .expect("single() must fall back to the default, not error, when rules fail to load");
        assert!(flag.is_enabled());

        let reported = api_client.last_reported().expect("usage reported");
        assert_eq!(reported.key, "parity-missing-json-inline-default");
        assert_eq!(reported.default_value, Some(FlagValue::Boolean(true)));
    }

    #[tokio::test]
    async fn single_falls_back_to_defaults_collection_when_rules_load_fails() {
        let api_client = Arc::new(FailingApiClient::default());

        let defaults =
            DefaultsCollection::new().set("missing", FlagValue::String("fallback".to_owned()));

        let manager = FlagManager::new(
            api_client,
            Arc::new(MemoryCache::new()),
            RuleEngine,
            Duration::from_secs(30),
        )
        .with_defaults(defaults);

        let flag = manager
            .single("missing", Option::<FlagValue>::None)
            .await
            .expect("single() must fall back to the defaults collection when rules fail to load");
        assert_eq!(flag.as_string(), "fallback");
    }

    #[tokio::test]
    async fn single_still_errors_when_rules_load_fails_and_no_default_available() {
        let api_client = Arc::new(FailingApiClient::default());

        let manager = FlagManager::new(
            api_client,
            Arc::new(MemoryCache::new()),
            RuleEngine,
            Duration::from_secs(30),
        );

        let result = manager.single("missing", Option::<FlagValue>::None).await;
        assert!(
            result.is_err(),
            "with no default available at all, single() should still surface an error"
        );
    }

    #[tokio::test]
    async fn refresh_rules_still_surfaces_its_own_failure() {
        // Explicit refreshes must keep surfacing their own failure — only
        // single()'s implicit load falls back silently to defaults.
        let api_client = Arc::new(FailingApiClient::default());

        let manager = FlagManager::new(
            api_client,
            Arc::new(MemoryCache::new()),
            RuleEngine,
            Duration::from_secs(30),
        );

        assert!(manager.refresh_rules().await.is_err());
    }
}
