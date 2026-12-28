use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde::Deserialize;
use tokio::sync::{Mutex, RwLock};

use crate::{
    api_client::RulesApiClient,
    cache::SharedCache,
    context::Context,
    defaults::DefaultsCollection,
    errors::{Result, ZenmanageError},
    flag::{Flag, FlagValue},
    rollout::is_in_bucket,
    rule_engine::RuleEngine,
    types::{FlagData, FlagTarget, FlagType, IdentifierHash, Rule, RulesResponse},
};

/// Where the rules are cached. A release that matches hashed identifiers keeps them under its
/// own key (the old one was `zenmanage_rules`), so a release that doesn't know the marker never
/// reads rules that list digests, and compares them with raw identifiers.
const CACHE_KEY: &str = "zenmanage_rules_v2";
/// Added to the cached payload so that its age survives the cache.
const FETCHED_AT: &str = "fetched_at_ms";

/// How long past the TTL the cache keeps the rules. A backend drops an entry
/// once its lifetime passes, so this is what lets an app that restarts while
/// the API is down still load the rules it saved. Freshness is judged from the
/// fetch time stored in the entry, not from this.
const KEEP_EXPIRED: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// How long to keep serving expired rules after a reload fails before trying
/// again, when the cache TTL is longer than this.
const RELOAD_RETRY: Duration = Duration::from_secs(30);

/// The loaded rules, shared by a manager and every clone of it.
#[derive(Default)]
struct RulesState {
    loaded: RwLock<Option<Loaded>>,
    /// Held while loading, so concurrent callers share one load.
    loading: Mutex<()>,
    /// Counts finished load attempts.
    attempts: AtomicU64,
}

fn unix_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or_default()
}

/// The rules of one payload: its flags, and how the identifiers in their rules are listed.
/// They are loaded, cached and replaced together, so a marker is never used with the flags of
/// another payload, and a payload without one clears the one before it.
#[derive(Clone, Default)]
struct RuleSet {
    flags: Arc<[Flag]>,
    /// Set when the identifiers of the rules are digests.
    identifier_hash: Option<Arc<IdentifierHash>>,
}

impl RuleSet {
    fn new(response: RulesResponse) -> Self {
        if let Some(marker) = &response.identifier_hash
            && marker.usable().is_none()
        {
            log::warn!(
                "zenmanage: the rules hash identifiers in a way this SDK version can't match                  (algorithm {:?}, salt {}); no context or segment rule will match",
                marker.algorithm.as_deref().unwrap_or("none"),
                if marker.salt.as_deref().is_some_and(|salt| !salt.is_empty()) {
                    "present"
                } else {
                    "missing or empty"
                },
            );
        }

        Self {
            flags: FlagManager::known_flags(response.flags),
            identifier_hash: response.identifier_hash.map(Arc::new),
        }
    }
}

/// Rules read from the cache.
struct Cached {
    rules: RuleSet,
    /// How much of the TTL is left, counted from when the rules were fetched.
    remaining: Duration,
}

#[derive(Clone)]
struct Loaded {
    rules: RuleSet,
    /// `None` when the TTL is too large to ever pass.
    expires_at: Option<Instant>,
}

impl Loaded {
    fn new(rules: RuleSet, ttl: Duration) -> Self {
        Self {
            rules,
            expires_at: Instant::now().checked_add(ttl),
        }
    }

    fn is_expired(&self) -> bool {
        self.expires_at
            .is_some_and(|expires_at| Instant::now() >= expires_at)
    }
}

/// Async flag manager that fetches, caches, and evaluates flags.
///
/// Rules are loaded on first use and kept in memory for the cache TTL. The next
/// evaluation after that reloads them; if the reload fails, the rules already in
/// memory keep being served. Clones share the loaded rules, and each carries its
/// own context and defaults.
#[derive(Clone)]
pub struct FlagManager {
    api_client: Arc<dyn RulesApiClient>,
    cache: SharedCache,
    rule_engine: RuleEngine,
    cache_ttl: Duration,
    state: Arc<RulesState>,
    context: Context,
    defaults: DefaultsCollection,
}

impl FlagManager {
    /// Builds a manager from its parts. Most applications get one from
    /// [`Zenmanage::flags`](crate::Zenmanage::flags).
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
            state: Arc::default(),
            context: Context::default(),
            defaults: DefaultsCollection::new(),
        }
    }

    /// Evaluates flags for `context`.
    pub fn with_context(mut self, context: Context) -> Self {
        self.context = context;
        self
    }

    /// Uses `defaults` for flags that can't be resolved.
    pub fn with_defaults(mut self, defaults: DefaultsCollection) -> Self {
        self.defaults = defaults;
        self
    }

    /// Every flag in the environment, evaluated for the current context.
    /// Doesn't report usage.
    ///
    /// When the rules have never been loaded and can't be, the failure is
    /// logged as a warning and the result is what the [`DefaultsCollection`]
    /// holds, in key order, or nothing without one. So an empty list can also
    /// mean that the rules couldn't be loaded. To find out, and why, call
    /// [`refresh_rules`](Self::refresh_rules), which returns the error.
    ///
    /// With rules loaded, only the flags in them are listed. A default for a
    /// flag they don't have isn't added.
    ///
    /// # Errors
    ///
    /// Doesn't fail. It returns a [`Result`] so that code written for earlier
    /// versions, where a failed load was an error, still compiles.
    pub async fn all(&self) -> Result<Vec<Flag>> {
        let Some(rules) = self.rules_or_log().await else {
            return Ok(self.default_flags());
        };

        let mut flags = Vec::new();

        for flag in rules.flags.iter() {
            match self.evaluate_flag(flag.clone(), rules.identifier_hash.as_deref()) {
                Ok(evaluated) => flags.extend(evaluated),
                // One flag must not take the others down with it.
                Err(error) => log::warn!(
                    "zenmanage: leaving flag \"{}\" out, it couldn't be evaluated: {error}",
                    flag.key()
                ),
            }
        }

        Ok(flags)
    }

    /// One flag, evaluated for the current context, and reports its usage.
    ///
    /// When the flag can't be found, including when the rules can't be loaded,
    /// the result comes from `default_value`, then from the
    /// [`DefaultsCollection`].
    ///
    /// # Errors
    ///
    /// Fails when the flag can't be found and has no default.
    pub async fn single(
        &self,
        key: &str,
        default_value: Option<impl Into<FlagValue>>,
    ) -> Result<Flag> {
        // Without rules every flag is missing, so it falls through to the defaults.
        let rules = self.rules_or_log().await.unwrap_or_default();

        let effective_default = default_value
            .map(Into::into)
            .or_else(|| self.defaults.get(key).cloned());

        // A flag this context is served no readable value for is missing, so it falls back
        // to the default like one that isn't there.
        if let Some(found) = rules.flags.iter().find(|flag| flag.key() == key)
            && let Some(evaluated) =
                self.evaluate_flag(found.clone(), rules.identifier_hash.as_deref())?
        {
            self.report(key, effective_default.as_ref()).await;
            return Ok(evaluated);
        }

        let Some(default_value) = effective_default else {
            return Err(ZenmanageError::Evaluation(format!("flag not found: {key}")));
        };

        self.report(key, Some(&default_value)).await;
        Ok(Flag::from_default(key, default_value))
    }

    /// Reports usage of a flag for the current context. [`single`](Self::single)
    /// already does this; call it only for a flag read some other way, such as
    /// from [`all`](Self::all).
    ///
    /// The report is sent in the background.
    ///
    /// # Errors
    ///
    /// Fails only if the context or default can't be encoded.
    pub async fn report_usage(&self, key: &str, default_value: Option<FlagValue>) -> Result<()> {
        self.api_client
            .report_usage(key, self.usage_context(), default_value.as_ref())
            .await
    }

    /// Waits until no usage report is in flight. Call it before a short-lived
    /// program exits, or its last reports may be lost.
    pub async fn flush_usage(&self) {
        self.api_client.flush_usage().await;
    }

    /// Fetches the rules from the API now, ignoring the cache.
    ///
    /// # Errors
    ///
    /// Fails when the rules can't be fetched. The rules already loaded are kept.
    pub async fn refresh_rules(&self) -> Result<()> {
        let _loading = self.state.loading.lock().await;
        self.fetch_rules().await.map(drop)
    }

    async fn report(&self, key: &str, default_value: Option<&FlagValue>) {
        // Reporting must never break an evaluation.
        if let Err(error) = self
            .api_client
            .report_usage(key, self.usage_context(), default_value)
            .await
        {
            log::debug!("zenmanage: usage report for \"{key}\" failed: {error}");
        }
    }

    /// The current rules for an evaluation, which serves the defaults when there are none.
    /// The error is logged here: only `refresh_rules()` returns it.
    async fn rules_or_log(&self) -> Option<RuleSet> {
        self.rules()
            .await
            .inspect_err(|error| {
                log::warn!(
                    "zenmanage: failed to load rules, falling back to configured defaults: {error}"
                );
            })
            .ok()
    }

    /// The defaults collection as flags, in key order because the collection has none.
    fn default_flags(&self) -> Vec<Flag> {
        let mut flags: Vec<Flag> = self
            .defaults
            .iter()
            .map(|(key, value)| Flag::from_default(key, value.clone()))
            .collect();
        flags.sort_unstable_by(|a, b| a.key().cmp(b.key()));
        flags
    }

    /// The current rules, loading or reloading them if needed.
    async fn rules(&self) -> Result<RuleSet> {
        let attempts = self.state.attempts.load(Ordering::Acquire);
        let current = self.state.loaded.read().await.clone();

        let stale = match current {
            Some(loaded) if !loaded.is_expired() => return Ok(loaded.rules),
            other => other.map(|loaded| loaded.rules),
        };

        let _loading = match &stale {
            // Someone else is reloading: serve what's here rather than wait.
            Some(rules) => match self.state.loading.try_lock() {
                Ok(guard) => guard,
                Err(_) => return Ok(rules.clone()),
            },
            None => self.state.loading.lock().await,
        };

        match self.state.loaded.read().await.as_ref() {
            Some(loaded) if !loaded.is_expired() => return Ok(loaded.rules.clone()),
            // Loaded while this caller waited, and already expired (a zero TTL).
            Some(loaded) if stale.is_none() => return Ok(loaded.rules.clone()),
            // The load this caller waited for failed; don't repeat it straight away.
            None if self.state.attempts.load(Ordering::Acquire) != attempts => {
                return Err(ZenmanageError::FetchRules {
                    message: "rules could not be loaded".to_owned(),
                    status_code: None,
                });
            }
            _ => {}
        }

        let result = self.load_rules().await;
        self.state.attempts.fetch_add(1, Ordering::Release);

        match (result, stale) {
            (Err(error), Some(rules)) => {
                log::warn!(
                    "zenmanage: failed to reload rules, keeping the ones already loaded: {error}"
                );
                self.store(rules.clone(), self.cache_ttl.min(RELOAD_RETRY))
                    .await;
                Ok(rules)
            }
            (result, _) => result,
        }
    }

    /// Rules from the cache while they're within the TTL, otherwise from the
    /// API. If the API fails, whatever the cache still holds is used.
    async fn load_rules(&self) -> Result<RuleSet> {
        let cached = self.read_cache().await;

        if let Some(cached) = &cached
            && !cached.remaining.is_zero()
        {
            self.store(cached.rules.clone(), cached.remaining).await;
            return Ok(cached.rules.clone());
        }

        match (self.fetch_rules().await, cached) {
            (Err(error), Some(cached)) => {
                log::warn!("zenmanage: failed to fetch rules, using expired cached ones: {error}");
                self.store(cached.rules.clone(), self.cache_ttl.min(RELOAD_RETRY))
                    .await;
                Ok(cached.rules)
            }
            (result, _) => result,
        }
    }

    async fn read_cache(&self) -> Option<Cached> {
        let text = match self.cache.get(CACHE_KEY).await {
            Ok(text) => text?,
            Err(error) => {
                log::warn!("zenmanage: failed to read the rules cache: {error}");
                return None;
            }
        };

        let parsed = serde_json::from_str::<serde_json::Value>(&text).and_then(|value| {
            let fetched_at = value.get(FETCHED_AT).and_then(serde_json::Value::as_u64);
            RulesResponse::deserialize(value).map(|response| (response, fetched_at))
        });

        match parsed {
            Ok((response, fetched_at)) => {
                // An entry without a fetch time counts as new.
                let age = fetched_at.map_or(0, |at| unix_millis().saturating_sub(at));
                Some(Cached {
                    rules: RuleSet::new(response),
                    remaining: self.cache_ttl.saturating_sub(Duration::from_millis(age)),
                })
            }
            Err(error) => {
                log::warn!("zenmanage: ignoring unreadable cached rules: {error}");
                None
            }
        }
    }

    async fn fetch_rules(&self) -> Result<RuleSet> {
        let response = self.api_client.get_rules().await?;

        let mut payload = serde_json::to_value(&response)?;
        if let Some(fields) = payload.as_object_mut() {
            fields.insert(FETCHED_AT.to_owned(), unix_millis().into());
        }

        if let Err(error) = self
            .cache
            .set(
                CACHE_KEY,
                payload.to_string(),
                self.cache_ttl.saturating_add(KEEP_EXPIRED),
            )
            .await
        {
            log::warn!("zenmanage: failed to write the rules cache: {error}");
        }

        let rules = RuleSet::new(response);
        self.store(rules.clone(), self.cache_ttl).await;

        Ok(rules)
    }

    async fn store(&self, rules: RuleSet, ttl: Duration) {
        *self.state.loaded.write().await = Some(Loaded::new(rules, ttl));
    }

    /// Converts flag payloads into evaluable `Flag`s with their rules in
    /// position order, dropping any whose `type` this SDK release doesn't
    /// recognize (e.g. a future flag type served before this SDK understands
    /// it). Each dropped flag is logged so it isn't silently swallowed; callers
    /// still get their default value through the normal "flag not found"
    /// fallback in `single`.
    fn known_flags(flags: Vec<FlagData>) -> Arc<[Flag]> {
        // Stable, so rules without a position keep the order they arrived in.
        fn sort(rules: &mut [Rule]) {
            rules.sort_by_key(|rule| rule.position.unwrap_or(0));
        }

        flags
            .into_iter()
            .filter_map(|mut data| {
                if data.flag_type == FlagType::Unknown {
                    log::warn!(
                        "zenmanage: flag \"{}\" has a type this SDK version doesn't recognize; \
                         skipping it and falling back to the caller-provided default",
                        data.key
                    );
                    return None;
                }

                sort(&mut data.rules);
                if let Some(rollout) = &mut data.rollout {
                    sort(&mut rollout.rules);
                }

                Some(Flag::from_data(data))
            })
            .collect()
    }

    /// The flag as `self.context` is served it, or `None` when the flag has no value for this
    /// context, so the flag is missing: it has no value of its own and the context is outside
    /// its rollout, or the value the rollout and the rules chose is one this release can't read
    /// for the flag's type.
    fn evaluate_flag(
        &self,
        flag: Flag,
        identifier_hash: Option<&IdentifierHash>,
    ) -> Result<Option<Flag>> {
        let (target, rules) = if let Some(rollout) = flag.rollout() {
            let in_bucket = is_in_bucket(
                rollout.salt.as_str(),
                self.context.identifier.as_deref(),
                rollout.percentage,
            )?;

            if in_bucket {
                (Some(rollout.target.clone()), rollout.rules.clone())
            } else {
                (flag.target().cloned(), flag.rules().to_vec())
            }
        } else {
            (flag.target().cloned(), flag.rules().to_vec())
        };

        // A flag whose only published value is in its rollout has nothing to serve outside it,
        // and the rules on that missing value are not evaluated.
        let Some(target) = target else {
            return Ok(None);
        };

        let chosen = match self
            .rule_engine
            .evaluate_with(&rules, &self.context, identifier_hash)
        {
            Some(matched_rule) => FlagTarget {
                version: target.version.clone(),
                expired_at: target.expired_at.clone(),
                published_at: target.published_at.clone(),
                scheduled_at: target.scheduled_at.clone(),
                value: matched_rule.value.clone(),
            },
            None => target,
        };

        // Checked after the rollout and the rules have chosen it: a context that is served a
        // value this release can't read gets the flag as missing, and every other context is
        // served as before.
        if !chosen.value.value.is_readable_as(flag.flag_type()) {
            log::debug!(
                "zenmanage: flag \"{}\" has a value this SDK release can't read for this \
                 context; treating it as missing",
                flag.key()
            );
            return Ok(None);
        }

        Ok(Some(self.flag_with_target(flag, chosen)))
    }

    fn flag_with_target(&self, flag: Flag, target: FlagTarget) -> Flag {
        let mut data = flag.into_data();
        data.target = Some(target);
        Flag::from_data(data)
    }

    fn usage_context(&self) -> Option<&Context> {
        (!self.context.is_anonymous()).then_some(&self.context)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Mutex, Once};

    use async_trait::async_trait;

    use crate::{
        api_client::RulesApiClient,
        cache::{CacheBackend, CacheFuture, filesystem::FileSystemCache, memory::MemoryCache},
        context::{Attribute, Context},
        rule_engine::RuleEngine,
        types::{
            FlagData, FlagTarget, FlagType, PrimitiveValue, RolloutData, RuleValue, RulesResponse,
        },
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

    /// Keeps what the SDK logs. A process has one logger, so every test shares it.
    struct CaptureLogger(Mutex<Vec<String>>);

    static LOGGER: CaptureLogger = CaptureLogger(Mutex::new(Vec::new()));

    impl log::Log for CaptureLogger {
        fn enabled(&self, _metadata: &log::Metadata) -> bool {
            true
        }

        fn log(&self, record: &log::Record) {
            self.0
                .lock()
                .unwrap()
                .push(format!("{}: {}", record.level(), record.args()));
        }

        fn flush(&self) {}
    }

    fn capture_logs() {
        static INSTALL: Once = Once::new();
        INSTALL.call_once(|| {
            log::set_logger(&LOGGER).expect("no other test installs a logger");
            log::set_max_level(log::LevelFilter::Debug);
        });
    }

    /// The lines logged since [`capture_logs`] that hold `text`. Other tests log at the same
    /// time, so `text` must be something only the calling test logs.
    fn logged(text: &str) -> Vec<String> {
        let lines = LOGGER.0.lock().unwrap();
        lines
            .iter()
            .filter(|line| line.contains(text))
            .cloned()
            .collect()
    }

    fn flag(key: &str, enabled: bool) -> FlagData {
        FlagData {
            version: "1".to_owned(),
            flag_type: FlagType::Boolean,
            key: key.to_owned(),
            name: key.to_owned(),
            target: Some(FlagTarget {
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
            }),
            rules: Vec::new(),
            rollout: None,
        }
    }

    #[tokio::test]
    async fn gets_single_flag() {
        let api_client = Arc::new(FakeApiClient::new(RulesResponse {
            version: "1".to_owned(),
            identifier_hash: None,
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
            identifier_hash: None,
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
            identifier_hash: None,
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
            identifier_hash: None,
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
            identifier_hash: None,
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
            identifier_hash: None,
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
            identifier_hash: None,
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
            identifier_hash: None,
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
            identifier_hash: None,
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

    /// Serves the scripted responses in order, repeating the last one. `None`
    /// is a failed fetch.
    #[derive(Debug)]
    struct ScriptedApiClient {
        script: Vec<Option<bool>>,
        delay: Duration,
        fetches: AtomicU64,
        reports: Mutex<Vec<(String, Option<Context>)>>,
        fail_reports: bool,
    }

    impl ScriptedApiClient {
        fn new(script: Vec<Option<bool>>) -> Arc<Self> {
            Arc::new(Self {
                script,
                delay: Duration::ZERO,
                fetches: AtomicU64::new(0),
                reports: Mutex::new(Vec::new()),
                fail_reports: false,
            })
        }

        fn slow(script: Vec<Option<bool>>, delay: Duration) -> Arc<Self> {
            let mut client = Self::new(script);
            Arc::get_mut(&mut client).unwrap().delay = delay;
            client
        }

        fn fetches(&self) -> u64 {
            self.fetches.load(Ordering::SeqCst)
        }
    }

    #[async_trait]
    impl RulesApiClient for ScriptedApiClient {
        async fn get_rules(&self) -> Result<RulesResponse> {
            let position = self.fetches.fetch_add(1, Ordering::SeqCst) as usize;
            tokio::time::sleep(self.delay).await;

            match self.script[position.min(self.script.len() - 1)] {
                Some(enabled) => Ok(RulesResponse {
                    version: "1".to_owned(),
                    identifier_hash: None,
                    flags: vec![flag("new-dashboard", enabled)],
                }),
                None => Err(ZenmanageError::FetchRules {
                    message: "unavailable".to_owned(),
                    status_code: Some(503),
                }),
            }
        }

        async fn report_usage(
            &self,
            key: &str,
            context: Option<&Context>,
            _default_value: Option<&FlagValue>,
        ) -> Result<()> {
            self.reports
                .lock()
                .unwrap()
                .push((key.to_owned(), context.cloned()));

            if self.fail_reports {
                Err(ZenmanageError::Network("offline".to_owned()))
            } else {
                Ok(())
            }
        }
    }

    fn manager(api_client: Arc<ScriptedApiClient>, ttl: Duration) -> FlagManager {
        FlagManager::new(api_client, Arc::new(MemoryCache::new()), RuleEngine, ttl)
    }

    async fn is_enabled(manager: &FlagManager) -> bool {
        manager
            .single("new-dashboard", Option::<FlagValue>::None)
            .await
            .expect("flag")
            .is_enabled()
    }

    const HOUR: Duration = Duration::from_secs(3600);
    const SHORT: Duration = Duration::from_millis(30);

    #[tokio::test]
    async fn rules_are_loaded_once_within_the_ttl() {
        let api_client = ScriptedApiClient::new(vec![Some(false), Some(true)]);
        let manager = manager(api_client.clone(), HOUR);

        assert!(!is_enabled(&manager).await);
        assert!(!is_enabled(&manager.clone()).await);

        assert_eq!(api_client.fetches(), 1);
    }

    #[tokio::test]
    async fn rules_are_reloaded_after_the_ttl() {
        let api_client = ScriptedApiClient::new(vec![Some(false), Some(true)]);
        let manager = manager(api_client.clone(), SHORT);

        assert!(!is_enabled(&manager).await);
        tokio::time::sleep(SHORT * 2).await;

        assert!(is_enabled(&manager).await);
        assert_eq!(api_client.fetches(), 2);
    }

    #[tokio::test]
    async fn a_failed_reload_keeps_the_loaded_rules() {
        let api_client = ScriptedApiClient::new(vec![Some(true), None]);
        let manager = manager(api_client.clone(), SHORT);

        assert!(is_enabled(&manager).await);
        tokio::time::sleep(SHORT * 2).await;

        assert!(is_enabled(&manager).await);
        // The next attempt waits rather than following straight away.
        assert!(is_enabled(&manager).await);
        assert_eq!(api_client.fetches(), 2);
        assert_eq!(manager.all().await.expect("all").len(), 1);
    }

    #[tokio::test]
    async fn stale_rules_are_served_while_another_caller_reloads() {
        let api_client =
            ScriptedApiClient::slow(vec![Some(false), Some(true)], Duration::from_millis(100));
        let manager = manager(api_client.clone(), SHORT);

        assert!(!is_enabled(&manager).await);
        tokio::time::sleep(SHORT * 2).await;

        let reloading = tokio::spawn({
            let manager = manager.clone();
            async move { is_enabled(&manager).await }
        });
        tokio::time::sleep(Duration::from_millis(20)).await;

        let started = Instant::now();
        assert!(!is_enabled(&manager).await);
        assert!(started.elapsed() < Duration::from_millis(50));
        assert!(reloading.await.unwrap());
        assert_eq!(api_client.fetches(), 2);
    }

    #[tokio::test]
    async fn concurrent_first_calls_share_one_load() {
        let api_client = ScriptedApiClient::slow(vec![Some(true)], Duration::from_millis(50));
        let manager = manager(api_client.clone(), HOUR);

        let (first, second, third) = tokio::join!(
            is_enabled(&manager),
            is_enabled(&manager),
            is_enabled(&manager)
        );

        assert!(first && second && third);
        assert_eq!(api_client.fetches(), 1);
    }

    #[tokio::test]
    async fn a_zero_ttl_reloads_every_time_and_concurrent_first_calls_succeed() {
        let api_client = ScriptedApiClient::slow(vec![Some(true)], Duration::from_millis(50));
        let manager = manager(api_client.clone(), Duration::ZERO);

        let (first, second) = tokio::join!(manager.all(), manager.all());

        assert_eq!(first.expect("first").len(), 1);
        assert_eq!(second.expect("second").len(), 1);
        assert_eq!(api_client.fetches(), 1);
        assert!(is_enabled(&manager).await);
        assert_eq!(api_client.fetches(), 2);
    }

    #[tokio::test]
    async fn concurrent_callers_share_a_failed_load_and_later_ones_retry() {
        let api_client = ScriptedApiClient::slow(vec![None, Some(true)], Duration::from_millis(50));
        let manager = manager(api_client.clone(), HOUR);

        let (first, second) = tokio::join!(manager.all(), manager.all());

        assert_eq!(first.expect("first"), []);
        assert_eq!(second.expect("second"), []);
        assert_eq!(api_client.fetches(), 1);
        assert!(is_enabled(&manager).await);
        assert_eq!(api_client.fetches(), 2);
    }

    #[tokio::test]
    async fn refresh_rules_replaces_the_loaded_rules_for_every_clone() {
        let api_client = ScriptedApiClient::new(vec![Some(false), Some(true), None]);
        let manager = manager(api_client.clone(), HOUR);
        let scoped =
            manager
                .clone()
                .with_context(Context::single("user", "user-1", None::<String>));

        assert!(!is_enabled(&scoped).await);
        manager.refresh_rules().await.expect("refresh");
        assert!(is_enabled(&scoped).await);

        assert!(manager.refresh_rules().await.is_err());
        assert!(is_enabled(&scoped).await);
    }

    #[tokio::test]
    async fn cached_rules_are_used_without_a_fetch() {
        let api_client = ScriptedApiClient::new(vec![Some(true)]);
        let cache: SharedCache = Arc::new(MemoryCache::new());
        let first = FlagManager::new(api_client.clone(), cache.clone(), RuleEngine, HOUR);
        let second = FlagManager::new(api_client.clone(), cache, RuleEngine, HOUR);

        assert!(is_enabled(&first).await);
        assert!(is_enabled(&second).await);

        assert_eq!(api_client.fetches(), 1);
    }

    #[tokio::test]
    async fn an_unreadable_cache_entry_is_replaced_from_the_api() {
        let api_client = ScriptedApiClient::new(vec![Some(true)]);
        let cache: SharedCache = Arc::new(MemoryCache::new());
        cache
            .set(CACHE_KEY, "not json".to_owned(), HOUR)
            .await
            .expect("seed");
        let manager = FlagManager::new(api_client.clone(), cache.clone(), RuleEngine, HOUR);

        assert!(is_enabled(&manager).await);

        let cached = cache.get(CACHE_KEY).await.expect("get").expect("entry");
        assert!(cached.contains("new-dashboard"));
    }

    /// A cache holding rules fetched `age` ago, which it never expires itself.
    async fn cache_aged(age: Duration) -> SharedCache {
        let mut payload = serde_json::to_value(RulesResponse {
            version: "1".to_owned(),
            identifier_hash: None,
            flags: vec![flag("new-dashboard", false)],
        })
        .expect("payload");
        payload[FETCHED_AT] = (unix_millis() - age.as_millis() as u64).into();

        let cache: SharedCache = Arc::new(MemoryCache::new());
        cache
            .set(CACHE_KEY, payload.to_string(), HOUR * 24)
            .await
            .expect("seed");
        cache
    }

    #[tokio::test]
    async fn rules_from_the_cache_expire_when_the_original_ttl_does() {
        let api_client = ScriptedApiClient::new(vec![Some(true)]);
        let cache = cache_aged(HOUR - Duration::from_millis(200)).await;
        let manager = FlagManager::new(api_client.clone(), cache, RuleEngine, HOUR);

        assert!(!is_enabled(&manager).await);
        assert_eq!(api_client.fetches(), 0);
        tokio::time::sleep(Duration::from_millis(300)).await;

        assert!(is_enabled(&manager).await);
        assert_eq!(api_client.fetches(), 1);
    }

    #[tokio::test]
    async fn an_expired_cache_entry_is_replaced_from_the_api() {
        let api_client = ScriptedApiClient::new(vec![Some(true)]);
        let cache = cache_aged(HOUR * 2).await;
        let manager = FlagManager::new(api_client.clone(), cache, RuleEngine, HOUR);

        assert!(is_enabled(&manager).await);
        assert_eq!(api_client.fetches(), 1);
    }

    #[tokio::test]
    async fn an_expired_cache_entry_is_used_when_the_api_fails() {
        let api_client = ScriptedApiClient::new(vec![None]);
        let cache = cache_aged(HOUR * 2).await;
        let manager = FlagManager::new(api_client.clone(), cache, RuleEngine, HOUR);

        assert!(!is_enabled(&manager).await);
        assert!(!is_enabled(&manager).await);
        assert_eq!(api_client.fetches(), 1);
    }

    #[tokio::test]
    async fn rules_saved_by_the_sdk_are_used_after_the_ttl_when_the_api_fails() {
        let cache: SharedCache = Arc::new(MemoryCache::new());
        let api_client = ScriptedApiClient::new(vec![Some(true)]);
        let before = FlagManager::new(api_client.clone(), cache.clone(), RuleEngine, SHORT);
        assert!(is_enabled(&before).await);
        tokio::time::sleep(SHORT * 2).await;

        // A restart: a new manager, the same cache, and the API down.
        let down = ScriptedApiClient::new(vec![None]);
        let after = FlagManager::new(down.clone(), cache, RuleEngine, SHORT);

        assert!(is_enabled(&after).await);
        assert_eq!(down.fetches(), 1);
    }

    /// A cache directory of this test's own, removed when the test ends, even
    /// if it fails. The name holds the process id and the clock to the
    /// nanosecond, so parallel runs don't share one.
    struct TestDirectory(std::path::PathBuf);

    impl TestDirectory {
        fn new() -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|elapsed| elapsed.as_nanos())
                .unwrap_or_default();
            Self(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("target")
                    .join(format!(
                        "zenmanage-rust-restart-{}-{nanos}",
                        std::process::id()
                    )),
            )
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[tokio::test]
    async fn rules_saved_to_files_are_used_after_the_ttl_when_the_api_fails() {
        let dir = TestDirectory::new();
        let cache: SharedCache = Arc::new(FileSystemCache::new(&dir.0));
        // The file cache counts whole seconds, so a zero TTL is the way to
        // have the rules past it at once.
        let api_client = ScriptedApiClient::new(vec![Some(true)]);
        let before = FlagManager::new(api_client, cache.clone(), RuleEngine, Duration::ZERO);
        assert!(is_enabled(&before).await);

        let down = ScriptedApiClient::new(vec![None]);
        let after = FlagManager::new(down.clone(), cache, RuleEngine, Duration::ZERO);

        assert!(is_enabled(&after).await);
        assert_eq!(down.fetches(), 1);
    }

    #[tokio::test]
    async fn rules_are_saved_for_longer_than_the_ttl() {
        let api_client = ScriptedApiClient::new(vec![Some(true)]);
        let lifetimes = Arc::new(Mutex::new(Vec::new()));
        let cache: SharedCache = Arc::new(RecordingCache(lifetimes.clone()));
        let manager = FlagManager::new(api_client, cache, RuleEngine, HOUR);

        assert!(is_enabled(&manager).await);

        assert_eq!(*lifetimes.lock().unwrap(), vec![HOUR + KEEP_EXPIRED]);
    }

    /// A cache that stores nothing and records the lifetime of each write.
    struct RecordingCache(Arc<Mutex<Vec<Duration>>>);

    impl CacheBackend for RecordingCache {
        fn get<'a>(&'a self, _key: &'a str) -> CacheFuture<'a, Option<String>> {
            Box::pin(async { Ok(None) })
        }

        fn set<'a>(&'a self, _key: &'a str, _value: String, ttl: Duration) -> CacheFuture<'a, ()> {
            self.0.lock().unwrap().push(ttl);
            Box::pin(async { Ok(()) })
        }
    }

    /// A cache whose every call fails.
    struct BrokenCache;

    impl CacheBackend for BrokenCache {
        fn get<'a>(&'a self, _key: &'a str) -> CacheFuture<'a, Option<String>> {
            Box::pin(async { Err(ZenmanageError::Cache("down".to_owned())) })
        }

        fn set<'a>(&'a self, _key: &'a str, _value: String, _ttl: Duration) -> CacheFuture<'a, ()> {
            Box::pin(async { Err(ZenmanageError::Cache("down".to_owned())) })
        }
    }

    #[tokio::test]
    async fn a_broken_cache_does_not_stop_evaluation() {
        let api_client = ScriptedApiClient::new(vec![Some(true)]);
        let manager = FlagManager::new(api_client.clone(), Arc::new(BrokenCache), RuleEngine, HOUR);

        assert!(is_enabled(&manager).await);
        manager.refresh_rules().await.expect("refresh");
    }

    #[tokio::test]
    async fn a_ttl_too_large_to_add_to_the_clock_never_expires() {
        let api_client = ScriptedApiClient::new(vec![Some(true)]);
        let manager = manager(api_client.clone(), Duration::from_secs(u64::MAX));

        assert!(is_enabled(&manager).await);
        assert!(is_enabled(&manager).await);

        assert_eq!(api_client.fetches(), 1);
    }

    #[tokio::test]
    async fn a_failed_usage_report_does_not_fail_the_evaluation() {
        let mut api_client = ScriptedApiClient::new(vec![Some(true)]);
        Arc::get_mut(&mut api_client).unwrap().fail_reports = true;
        let manager = manager(api_client, HOUR);

        assert!(is_enabled(&manager).await);
        let missing = manager
            .single("missing", Some(true))
            .await
            .expect("default");
        assert!(missing.is_enabled());
    }

    #[tokio::test]
    async fn report_usage_sends_the_managers_context() {
        let api_client = ScriptedApiClient::new(vec![Some(true)]);
        let context = Context::single("user", "user-1", None::<String>);
        let anonymous = manager(api_client.clone(), HOUR);
        let scoped = anonymous.clone().with_context(context.clone());

        anonymous.report_usage("a", None).await.expect("report");
        scoped
            .report_usage("b", Some(FlagValue::Boolean(true)))
            .await
            .expect("report");
        scoped.flush_usage().await;

        assert_eq!(
            *api_client.reports.lock().unwrap(),
            [("a".to_owned(), None), ("b".to_owned(), Some(context))]
        );
        assert_eq!(api_client.fetches(), 0);
    }

    #[tokio::test]
    async fn rules_are_evaluated_in_position_order() {
        let raw_payload = r#"{
            "version": "1",
            "flags": [{
                "version": "1",
                "type": "string",
                "key": "variant",
                "name": "variant",
                "target": { "value": { "value": { "string": "base" } } },
                "rules": [
                    {"position": 2, "value": {"value": {"string": "second"}},
                     "criteria": {"selector": "attribute", "selector_subtype": "country", "comparer": "equal", "values": ["US"]}},
                    {"position": 1, "value": {"value": {"string": "first"}},
                     "criteria": {"selector": "attribute", "selector_subtype": "plan", "comparer": "equal", "values": ["free"]}}
                ]
            }]
        }"#;
        let response: RulesResponse = serde_json::from_str(raw_payload).expect("payload");
        let context = Context::single("user", "user-1", None::<String>)
            .add_attribute(Attribute::new("country", vec!["US"]))
            .add_attribute(Attribute::new("plan", vec!["free"]));

        let flag = FlagManager::new(
            Arc::new(FakeApiClient::new(response)),
            Arc::new(MemoryCache::new()),
            RuleEngine,
            HOUR,
        )
        .with_context(context)
        .single("variant", Option::<FlagValue>::None)
        .await
        .expect("flag");

        assert_eq!(flag.as_string(), "first");
    }

    #[tokio::test]
    async fn a_rollout_applies_only_inside_the_bucket() {
        let raw_payload = r#"{
            "version": "1",
            "flags": [{
                "version": "1",
                "type": "string",
                "key": "stage",
                "name": "stage",
                "target": { "value": { "value": { "string": "base" } } },
                "rules": [],
                "rollout": {
                    "percentage": 50,
                    "salt": "abc123",
                    "status": "active",
                    "target": { "value": { "value": { "string": "rollout" } } },
                    "rules": [
                        {"position": 1, "value": {"value": {"string": "rollout-ca"}},
                         "criteria": {"selector": "attribute", "selector_subtype": "country", "comparer": "equal", "values": ["CA"]}}
                    ]
                }
            }]
        }"#;
        let response: RulesResponse = serde_json::from_str(raw_payload).expect("payload");
        let manager = FlagManager::new(
            Arc::new(FakeApiClient::new(response)),
            Arc::new(MemoryCache::new()),
            RuleEngine,
            HOUR,
        );
        let evaluate = |context: Context| {
            let manager = manager.clone().with_context(context);
            async move {
                manager
                    .single("stage", Option::<FlagValue>::None)
                    .await
                    .expect("flag")
                    .as_string()
            }
        };

        // Bucket 3 and bucket 54 of 100.
        let inside = Context::single("user", "ctx-beta", None::<String>);
        let outside = Context::single("user", "ctx-alpha", None::<String>);
        let canadian = inside
            .clone()
            .add_attribute(Attribute::new("country", vec!["CA"]));

        assert_eq!(evaluate(inside).await, "rollout");
        assert_eq!(evaluate(canadian).await, "rollout-ca");
        assert_eq!(evaluate(outside).await, "base");
        assert_eq!(evaluate(Context::default()).await, "base");
    }

    #[tokio::test]
    async fn a_rollout_percentage_outside_0_to_100_is_clamped() {
        // Bucket 3 and bucket 54 of 100 for the salt `abc123`.
        for (percentage, inside, outside) in [
            ("150", "rollout", "rollout"),
            ("100.5", "rollout", "rollout"),
            ("54.9", "rollout", "base"),
            ("-50", "base", "base"),
            ("-0.5", "base", "base"),
        ] {
            let raw_payload = format!(
                r#"{{
                    "version": "1",
                    "flags": [{{
                        "version": "1",
                        "type": "string",
                        "key": "stage",
                        "name": "stage",
                        "target": {{ "value": {{ "value": {{ "string": "base" }} }} }},
                        "rules": [],
                        "rollout": {{
                            "percentage": {percentage},
                            "salt": "abc123",
                            "status": "active",
                            "target": {{ "value": {{ "value": {{ "string": "rollout" }} }} }},
                            "rules": []
                        }}
                    }}]
                }}"#
            );
            let response: RulesResponse = serde_json::from_str(&raw_payload).expect("payload");
            let manager = FlagManager::new(
                Arc::new(FakeApiClient::new(response)),
                Arc::new(MemoryCache::new()),
                RuleEngine,
                HOUR,
            );

            for (identifier, expected) in [("ctx-beta", inside), ("ctx-alpha", outside)] {
                let flag = manager
                    .clone()
                    .with_context(Context::single("user", identifier, None::<String>))
                    .single("stage", Some("default"))
                    .await
                    .unwrap_or_else(|error| panic!("{percentage} for {identifier}: {error}"));
                assert_eq!(flag.as_string(), expected, "{percentage} for {identifier}");
            }

            let anonymous = manager
                .single("stage", Some("default"))
                .await
                .expect("flag");
            assert_eq!(
                anonymous.as_string(),
                "base",
                "{percentage} without a context"
            );
            assert_eq!(manager.all().await.expect("all flags").len(), 1);
        }
    }

    #[tokio::test]
    async fn refresh_rules_still_surfaces_its_own_failure() {
        // Explicit refreshes must keep surfacing their own failure: only the
        // implicit load of single() and all() falls back to the defaults.
        let api_client = Arc::new(FailingApiClient::default());

        let manager = FlagManager::new(
            api_client,
            Arc::new(MemoryCache::new()),
            RuleEngine,
            Duration::from_secs(30),
        );

        assert!(manager.refresh_rules().await.is_err());
    }

    /// The rules have never been loaded and can't be: `all()` serves the defaults collection, or
    /// nothing without one, and doesn't return the error.
    mod failed_first_load {
        use std::collections::HashMap;

        use serde_json::json;
        use tokio::task::JoinSet;

        use crate::{
            Zenmanage,
            config::ConfigBuilder,
            test_server::{Reply, TestServer},
        };

        use super::*;

        type Listed = (String, FlagType, FlagValue);

        /// A default of every type in key order, with the values that are easily taken for none.
        fn every_default() -> Vec<Listed> {
            [
                ("array", FlagType::Json, json!([1, {"a": null}]).into()),
                ("empty-array", FlagType::Json, json!([]).into()),
                ("empty-object", FlagType::Json, json!({}).into()),
                ("empty-string", FlagType::String, "".into()),
                ("null", FlagType::Json, json!(null).into()),
                ("number", FlagType::Number, 42.5.into()),
                ("object", FlagType::Json, json!({"mode": "dark"}).into()),
                ("off", FlagType::Boolean, false.into()),
                ("on", FlagType::Boolean, true.into()),
                ("string", FlagType::String, "fallback".into()),
                ("zero", FlagType::Number, 0.into()),
            ]
            .map(|(key, flag_type, value)| (key.to_owned(), flag_type, value))
            .into()
        }

        fn collection(defaults: &[Listed]) -> DefaultsCollection {
            defaults
                .iter()
                .fold(DefaultsCollection::new(), |collection, (key, _, value)| {
                    collection.set(key, value.clone())
                })
        }

        /// What `all()` lists, which must not be an error.
        async fn listed(manager: &FlagManager) -> Vec<Listed> {
            manager
                .all()
                .await
                .expect("all() returned an error")
                .iter()
                .map(|flag| {
                    (
                        flag.key().to_owned(),
                        flag.flag_type().clone(),
                        flag.value(),
                    )
                })
                .collect()
        }

        fn boolean(key: &str, value: bool) -> Listed {
            (key.to_owned(), FlagType::Boolean, value.into())
        }

        fn sdk(endpoint: &str) -> Zenmanage {
            let config = ConfigBuilder::create()
                .with_environment_token("srv_test")
                .with_api_endpoint(endpoint)
                .build()
                .expect("config");
            Zenmanage::new(config).expect("sdk")
        }

        /// Reads flags through an API that fails, as an app does, and returns the error that
        /// `refresh_rules()` gives for it.
        async fn assert_defaults_served(endpoint: &str) -> ZenmanageError {
            let flags = sdk(endpoint).flags();
            let with_defaults = flags.clone().with_defaults(collection(&every_default()));

            assert_eq!(listed(&with_defaults).await, every_default());
            assert_eq!(listed(&flags).await, []);

            let inline = with_defaults
                .single("string", Some("inline"))
                .await
                .expect("the inline default");
            assert_eq!(inline.as_string(), "inline");
            let collected = with_defaults
                .single("string", None::<&str>)
                .await
                .expect("the default of the collection");
            assert_eq!(collected.as_string(), "fallback");
            let missing = flags.single("string", None::<&str>).await.unwrap_err();
            assert_eq!(
                missing.to_string(),
                "evaluation error: flag not found: string"
            );

            flags.refresh_rules().await.unwrap_err()
        }

        fn status_of(error: &ZenmanageError) -> Option<u16> {
            match error {
                ZenmanageError::FetchRules { status_code, .. } => *status_code,
                other => panic!("not a failed request: {other:?}"),
            }
        }

        /// Answers the metadata request, then the rules request with `rules`.
        async fn server_with_rules(rules: Reply) -> TestServer {
            TestServer::start(move |base, _, request| {
                if request.starts_with("GET /v1/flag-json ") {
                    Reply::Status(
                        200,
                        format!(r#"{{"data":{{"cdn":"{base}","path":"/rules.json"}}}}"#),
                    )
                } else {
                    rules.clone()
                }
            })
            .await
        }

        #[tokio::test]
        async fn connection_error() {
            // Nothing listens on port 1, so the connection is refused.
            let refused = "http://127.0.0.1:1";
            let dropped = TestServer::start(|_, _, _| Reply::Drop).await;

            for endpoint in [refused, &dropped.url] {
                assert_eq!(status_of(&assert_defaults_served(endpoint).await), None);
            }
        }

        // With the clock paused, each wait for the server is over at once.
        #[tokio::test(start_paused = true)]
        async fn timeout() {
            let server = TestServer::start(|_, _, _| Reply::Slow(HOUR)).await;
            let flags = sdk(&server.url).flags();

            let started = tokio::time::Instant::now();
            assert_eq!(listed(&flags).await, []);
            // Three attempts of ten seconds: nothing but the timeout ended them.
            assert!(started.elapsed() >= Duration::from_secs(30));

            assert_eq!(status_of(&assert_defaults_served(&server.url).await), None);
        }

        /// One `all()` makes `attempts` requests while the API answers `status`.
        async fn assert_status_served(status: u16, attempts: usize) {
            let server =
                TestServer::start(move |_, _, _| Reply::Status(status, String::new())).await;

            assert_eq!(listed(&sdk(&server.url).flags()).await, []);
            assert_eq!(server.requests().len(), attempts, "status {status}");

            let error = assert_defaults_served(&server.url).await;
            assert_eq!(status_of(&error), Some(status));
        }

        #[tokio::test]
        async fn error_status_after_its_retries() {
            tokio::join!(assert_status_served(500, 3), assert_status_served(429, 3));
        }

        #[tokio::test]
        async fn rejected_request() {
            for status in [401, 403, 404] {
                assert_status_served(status, 1).await;
            }
        }

        #[tokio::test]
        async fn rules_file_that_cannot_be_fetched() {
            for status in [403, 404, 500] {
                let server = server_with_rules(Reply::Status(status, String::new())).await;

                let error = assert_defaults_served(&server.url).await;

                assert_eq!(status_of(&error), Some(status));
            }
        }

        #[tokio::test]
        async fn body_that_is_not_a_rules_file() {
            for body in [
                "",
                "<html>Sign in to the network</html>",
                "null",
                "[]",
                "{}",
                r#"{"error":"unavailable"}"#,
                r#"{"version":"1"}"#,
                r#"{"flags":[]}"#,
                r#"{"version":"1","flags":[{"version":"1","type":"bool"#,
            ] {
                let metadata =
                    TestServer::start(move |_, _, _| Reply::Status(200, body.to_owned())).await;
                let rules = server_with_rules(Reply::Status(200, body.to_owned())).await;

                for server in [&metadata, &rules] {
                    let error = assert_defaults_served(&server.url).await;
                    assert!(
                        matches!(error, ZenmanageError::InvalidRules(_)),
                        "{body}: {error:?}"
                    );
                }
            }
        }

        #[tokio::test]
        async fn all_serves_each_default_as_single_does() {
            let manager = manager(ScriptedApiClient::new(vec![None]), HOUR)
                .with_defaults(collection(&every_default()));

            let all = manager.all().await.expect("all");

            assert_eq!(all.len(), every_default().len());
            for flag in all {
                let single = manager.single(flag.key(), None::<bool>).await;
                assert_eq!(flag, single.expect("single"));
            }
        }

        #[tokio::test]
        async fn defaults_are_listed_in_key_order() {
            let keys: Vec<String> = (0..50).map(|number| format!("flag-{number:02}")).collect();
            let defaults: HashMap<String, FlagValue> = keys
                .iter()
                .rev()
                .map(|key| (key.clone(), true.into()))
                .collect();
            let manager = manager(ScriptedApiClient::new(vec![None]), HOUR)
                .with_defaults(DefaultsCollection::from_map(defaults));

            let served: Vec<String> = listed(&manager)
                .await
                .into_iter()
                .map(|(key, ..)| key)
                .collect();

            assert_eq!(served, keys);
        }

        #[tokio::test]
        async fn all_reports_no_usage() {
            let api_client = ScriptedApiClient::new(vec![None]);
            let manager = manager(api_client.clone(), HOUR)
                .with_context(Context::single("user", "user-1", None::<String>))
                .with_defaults(collection(&every_default()));

            assert_eq!(listed(&manager).await, every_default());
            manager.flush_usage().await;

            assert!(api_client.reports.lock().unwrap().is_empty());
        }

        #[tokio::test]
        async fn all_logs_why_the_load_failed() {
            capture_logs();
            // A status of this test's own tells its lines from the other tests'.
            let server = TestServer::start(|_, _, _| Reply::Status(418, String::new())).await;
            let flags = sdk(&server.url).flags();

            assert_eq!(listed(&flags).await, []);

            assert_eq!(
                logged("status 418"),
                [
                    "WARN: zenmanage: failed to load rules, falling back to configured defaults: \
                  failed to fetch rules: metadata request failed with status 418"
                ]
            );
        }

        #[tokio::test]
        async fn simultaneous_calls_all_get_their_defaults() {
            let api_client = ScriptedApiClient::slow(vec![None], Duration::from_millis(50));
            let plain = manager(api_client.clone(), HOUR);
            let with_defaults = plain.clone().with_defaults(collection(&every_default()));

            let mut calls = JoinSet::new();
            for _ in 0..5 {
                let manager = plain.clone();
                calls.spawn(async move { assert_eq!(listed(&manager).await, []) });
                let manager = with_defaults.clone();
                calls.spawn(async move { assert_eq!(listed(&manager).await, every_default()) });
                let manager = with_defaults.clone();
                calls.spawn(async move {
                    let flag = manager.single("off", None::<bool>).await.expect("single");
                    assert_eq!(flag.value(), false.into());
                });
            }

            // Panics when a call did.
            let finished = tokio::time::timeout(Duration::from_secs(10), calls.join_all()).await;
            assert_eq!(finished.expect("a call never returned").len(), 15);
            assert_eq!(api_client.fetches(), 1);
        }

        #[tokio::test]
        async fn every_manager_serves_its_own_defaults() {
            let plain = manager(ScriptedApiClient::new(vec![None]), HOUR);
            let context = Context::single("user", "user-1", None::<String>);
            let first = plain
                .clone()
                .with_defaults(DefaultsCollection::new().set("a", true));
            let scoped = first.clone().with_context(context.clone());
            let second = scoped
                .clone()
                .with_defaults(DefaultsCollection::new().set("b", false));

            for _ in 0..2 {
                assert_eq!(listed(&first).await, [boolean("a", true)]);
                assert_eq!(listed(&scoped).await, [boolean("a", true)]);
                assert_eq!(listed(&second).await, [boolean("b", false)]);
                assert_eq!(listed(&second.clone()).await, [boolean("b", false)]);
                assert_eq!(listed(&plain).await, []);
                assert_eq!(
                    listed(&plain.clone().with_context(context.clone())).await,
                    []
                );
            }
        }

        /// Defaults that would show if they were served next to, or instead of, the rules.
        fn telltale_defaults(live: bool) -> DefaultsCollection {
            DefaultsCollection::new()
                .set("new-dashboard", !live)
                .set("not-in-the-rules", true)
        }

        #[tokio::test]
        async fn all_serves_live_values_once_a_load_works() {
            for refresh in [false, true] {
                let api_client = ScriptedApiClient::new(vec![None, Some(true)]);
                let manager =
                    manager(api_client.clone(), HOUR).with_defaults(telltale_defaults(true));
                let scoped =
                    manager
                        .clone()
                        .with_context(Context::single("user", "user-1", None::<String>));

                assert_eq!(
                    listed(&manager).await,
                    [
                        boolean("new-dashboard", false),
                        boolean("not-in-the-rules", true)
                    ]
                );
                if refresh {
                    manager.refresh_rules().await.expect("refresh");
                }

                assert_eq!(listed(&manager).await, [boolean("new-dashboard", true)]);
                assert_eq!(listed(&scoped).await, [boolean("new-dashboard", true)]);
                assert_eq!(api_client.fetches(), 2);
            }
        }

        #[tokio::test]
        async fn rules_that_are_held_are_served_instead_of_the_defaults() {
            // In memory: within the TTL, then past it with a reload that fails.
            let api_client = ScriptedApiClient::new(vec![Some(true), None]);
            let in_memory = manager(api_client.clone(), SHORT * 10);
            let in_memory = in_memory.with_defaults(telltale_defaults(true));
            assert_eq!(listed(&in_memory).await, [boolean("new-dashboard", true)]);
            assert!(in_memory.refresh_rules().await.is_err());
            assert_eq!(listed(&in_memory).await, [boolean("new-dashboard", true)]);
            assert_eq!(api_client.fetches(), 2);
            tokio::time::sleep(SHORT * 11).await;
            assert_eq!(listed(&in_memory).await, [boolean("new-dashboard", true)]);
            assert_eq!(api_client.fetches(), 3);

            // In the cache, for a manager whose own first load fails.
            for (age, fetches) in [(HOUR / 2, 0), (HOUR * 2, 1)] {
                let api_client = ScriptedApiClient::new(vec![None]);
                let cached =
                    FlagManager::new(api_client.clone(), cache_aged(age).await, RuleEngine, HOUR)
                        .with_defaults(telltale_defaults(false));

                assert_eq!(listed(&cached).await, [boolean("new-dashboard", false)]);
                assert_eq!(api_client.fetches(), fetches);
            }
        }

        #[tokio::test]
        async fn a_broken_cache_does_not_hide_the_defaults() {
            let api_client = ScriptedApiClient::new(vec![None]);
            let manager = FlagManager::new(api_client, Arc::new(BrokenCache), RuleEngine, HOUR)
                .with_defaults(collection(&every_default()));

            assert_eq!(listed(&manager).await, every_default());
        }
    }

    /// Only a `RulesApiClient` other than the SDK's can give a flag like this: a percentage that
    /// is read from JSON is held to 0 to 100.
    #[tokio::test]
    async fn a_flag_that_cannot_be_evaluated_does_not_fail_all() {
        capture_logs();
        let mut broken = flag("broken-rollout", true);
        broken.rollout = broken.target.clone().map(|target| RolloutData {
            target,
            rules: Vec::new(),
            percentage: 101,
            salt: "salt".to_owned(),
            status: "active".to_owned(),
        });
        let api_client = Arc::new(FakeApiClient::new(RulesResponse {
            version: "1".to_owned(),
            identifier_hash: None,
            flags: vec![flag("first", true), broken, flag("last", false)],
        }));
        let manager = FlagManager::new(api_client, Arc::new(MemoryCache::new()), RuleEngine, HOUR)
            .with_defaults(DefaultsCollection::new().set("broken-rollout", true));

        let all = manager.all().await.expect("all() returned an error");

        let keys: Vec<&str> = all.iter().map(Flag::key).collect();
        assert_eq!(keys, ["first", "last"]);
        assert_eq!(
            logged("broken-rollout"),
            [
                "WARN: zenmanage: leaving flag \"broken-rollout\" out, it couldn't be evaluated: \
              evaluation error: percentage must be between 0 and 100"
            ]
        );
        // As before: this error is about the flag, not about loading the rules.
        assert!(manager.single("broken-rollout", Some(true)).await.is_err());
    }

    /// A flag of a known type whose chosen value this release can't read is missing: `single()`
    /// serves the default and `all()` leaves it out for a context that is served such a value, and
    /// every other context is served as before.
    mod unreadable_value {
        use serde_json::{Value, json};

        use super::*;

        /// What a string flag can't read: a wrapper it doesn't know, a value of another type, a
        /// payload of the wrong shape under its own key, and nothing at all.
        fn unreadable_wrappers() -> Vec<Value> {
            vec![
                json!({"duration": "PT5S"}),
                json!({"boolean": true}),
                json!({"number": 1}),
                json!({"string": {"a": 1}}),
                json!({"string": true}),
                json!({"string": null}),
            ]
        }

        /// What holds nothing to serve: a rule with it is skipped, and a flag with it is missing.
        fn nothing_wrappers() -> Vec<Value> {
            vec![json!({}), Value::Null]
        }

        fn unreadable_or_empty_wrappers() -> Vec<Value> {
            let mut wrappers = unreadable_wrappers();
            wrappers.extend(nothing_wrappers());
            wrappers
        }

        pub(super) fn target(wrapper: &Value) -> Value {
            json!({"version": "tar_1", "value": {"version": "val_1", "value": wrapper}})
        }

        pub(super) fn string_flag(key: &str, value: &str) -> Value {
            flag_json(key, "string", &json!({"string": value}))
        }

        pub(super) fn flag_json(key: &str, flag_type: &str, wrapper: &Value) -> Value {
            json!({
                "version": "fla_1",
                "type": flag_type,
                "key": key,
                "name": key,
                "target": target(wrapper),
                "rules": [],
            })
        }

        pub(super) fn rule(position: i32, country: &str, wrapper: &Value) -> Value {
            json!({
                "version": format!("rul_{position}"),
                "position": position,
                "criteria": {
                    "selector": "attribute",
                    "selector_subtype": "country",
                    "comparer": "equal",
                    "values": [country],
                },
                "value": {"version": "val_2", "value": wrapper},
            })
        }

        pub(super) fn with_rules(mut flag: Value, rules: Vec<Value>) -> Value {
            flag["rules"] = Value::Array(rules);
            flag
        }

        pub(super) fn with_rollout(
            mut flag: Value,
            percentage: u32,
            wrapper: &Value,
            rules: Vec<Value>,
        ) -> Value {
            flag["rollout"] = json!({
                "target": target(wrapper),
                "rules": rules,
                "percentage": percentage,
                "salt": "salt",
                "status": "active",
            });
            flag
        }

        pub(super) fn response(flags: Vec<Value>) -> RulesResponse {
            serde_json::from_value(json!({"version": "1", "flags": flags})).expect("payload")
        }

        pub(super) fn user(country: &str) -> Context {
            Context::single("user", "user-1", None::<String>)
                .add_attribute(Attribute::new("country", vec![country]))
        }

        pub(super) fn manager(response: RulesResponse) -> (FlagManager, Arc<FakeApiClient>) {
            let api_client = Arc::new(FakeApiClient::new(response));
            let manager = FlagManager::new(
                api_client.clone(),
                Arc::new(MemoryCache::new()),
                RuleEngine,
                HOUR,
            );
            (manager, api_client)
        }

        /// The manager as it is when the file went through the cache first: the rules are read
        /// back from what the first manager saved, and the API is never asked.
        pub(super) async fn through_the_cache(response: RulesResponse) -> FlagManager {
            let cache: SharedCache = Arc::new(MemoryCache::new());
            let first = FlagManager::new(
                Arc::new(FakeApiClient::new(response)),
                cache.clone(),
                RuleEngine,
                HOUR,
            );
            first.all().await.expect("first load");

            FlagManager::new(
                Arc::new(FailingApiClient::default()),
                cache,
                RuleEngine,
                HOUR,
            )
        }

        pub(super) async fn keys(manager: &FlagManager) -> Vec<String> {
            manager
                .all()
                .await
                .expect("all flags")
                .iter()
                .map(|flag| flag.key().to_owned())
                .collect()
        }

        pub(super) async fn served(manager: &FlagManager, key: &str) -> String {
            manager
                .single(key, Some("fallback"))
                .await
                .expect("flag")
                .as_string()
        }

        /// Both ways the rules can arrive: from the API, and read back from the cache.
        pub(super) async fn both_sources(response: RulesResponse) -> Vec<FlagManager> {
            vec![
                manager(response.clone()).0,
                through_the_cache(response).await,
            ]
        }

        #[tokio::test]
        async fn an_unreadable_base_value_is_missing() {
            for wrapper in unreadable_or_empty_wrappers() {
                let payload = vec![
                    flag_json("odd", "string", &wrapper),
                    string_flag("healthy", "on"),
                ];

                for manager in both_sources(response(payload)).await {
                    let manager = manager.with_context(user("US"));

                    assert_eq!(served(&manager, "odd").await, "fallback", "{wrapper}");
                    assert_eq!(served(&manager, "healthy").await, "on", "{wrapper}");
                    assert_eq!(keys(&manager).await, ["healthy"], "{wrapper}");
                    assert!(
                        manager
                            .single("odd", Option::<FlagValue>::None)
                            .await
                            .is_err(),
                        "{wrapper}"
                    );
                }
            }
        }

        #[tokio::test]
        async fn a_missing_flag_reports_usage_with_the_default() {
            let (manager, api_client) = manager(response(vec![flag_json(
                "odd",
                "string",
                &json!({"duration": "PT5S"}),
            )]));

            assert_eq!(served(&manager, "odd").await, "fallback");

            let reported = api_client.last_reported().expect("usage is reported");
            assert_eq!(reported.key, "odd");
            assert_eq!(reported.default_value, Some(FlagValue::from("fallback")));
        }

        #[tokio::test]
        async fn an_unreadable_value_of_a_matching_rule_is_missing_without_falling_through() {
            for wrapper in unreadable_wrappers() {
                let odd = with_rules(
                    string_flag("odd", "base"),
                    vec![
                        rule(1, "US", &wrapper),
                        rule(2, "US", &json!({"string": "second"})),
                    ],
                );

                for manager in both_sources(response(vec![odd])).await {
                    let us = manager.clone().with_context(user("US"));
                    let ca = manager.with_context(user("CA"));

                    // The context that matches the rule is served neither the rule after it nor
                    // the base value.
                    assert_eq!(served(&us, "odd").await, "fallback", "{wrapper}");
                    assert!(keys(&us).await.is_empty(), "{wrapper}");
                    // Every other context is served as before.
                    assert_eq!(served(&ca, "odd").await, "base", "{wrapper}");
                    assert_eq!(keys(&ca).await, ["odd"], "{wrapper}");
                }
            }
        }

        #[tokio::test]
        async fn an_unreadable_rollout_value_is_missing_inside_the_rollout_only() {
            // A rollout with nothing in its value is ignored instead: see
            // `a_rollout_with_no_value_of_its_own_is_ignored_and_the_base_value_is_served`.
            for wrapper in unreadable_wrappers() {
                let inside = with_rollout(string_flag("odd", "base"), 100, &wrapper, vec![]);
                let outside = with_rollout(string_flag("odd", "base"), 0, &wrapper, vec![]);

                for manager in both_sources(response(vec![inside])).await {
                    let manager = manager.with_context(user("US"));

                    assert_eq!(served(&manager, "odd").await, "fallback", "{wrapper}");
                    assert!(keys(&manager).await.is_empty(), "{wrapper}");
                }
                for manager in both_sources(response(vec![outside])).await {
                    let manager = manager.with_context(user("US"));

                    assert_eq!(served(&manager, "odd").await, "base", "{wrapper}");
                    assert_eq!(keys(&manager).await, ["odd"], "{wrapper}");
                }
            }
        }

        #[tokio::test]
        async fn an_unreadable_value_of_a_rollout_rule_is_missing_for_the_context_that_matches_it()
        {
            let odd = with_rollout(
                string_flag("odd", "base"),
                100,
                &json!({"string": "rolled-out"}),
                vec![rule(1, "US", &json!({"duration": "PT5S"}))],
            );

            for manager in both_sources(response(vec![odd])).await {
                let us = manager.clone().with_context(user("US"));
                let ca = manager.with_context(user("CA"));

                assert_eq!(served(&us, "odd").await, "fallback");
                assert_eq!(served(&ca, "odd").await, "rolled-out");
            }
        }

        #[tokio::test]
        async fn a_rule_with_nothing_in_its_value_is_skipped_and_does_not_hide_the_flag() {
            for wrapper in nothing_wrappers() {
                let mut valueless = rule(1, "US", &json!({"string": "unused"}));
                valueless["value"] = json!([]);
                let odd = with_rules(
                    string_flag("odd", "base"),
                    vec![
                        rule(1, "US", &wrapper),
                        valueless,
                        rule(2, "US", &json!({"string": "second"})),
                        rule(3, "CA", &wrapper),
                    ],
                );

                for manager in both_sources(response(vec![odd])).await {
                    let us = manager.clone().with_context(user("US"));
                    let ca = manager.clone().with_context(user("CA"));
                    let de = manager.with_context(user("DE"));

                    assert_eq!(served(&us, "odd").await, "second", "{wrapper}");
                    assert_eq!(served(&ca, "odd").await, "base", "{wrapper}");
                    assert_eq!(served(&de, "odd").await, "base", "{wrapper}");
                    assert_eq!(keys(&de).await, ["odd"], "{wrapper}");
                }
            }
        }

        #[tokio::test]
        async fn a_rollout_rule_with_nothing_in_its_value_is_skipped() {
            let odd = with_rollout(
                string_flag("odd", "base"),
                100,
                &json!({"string": "rolled-out"}),
                vec![rule(1, "US", &Value::Null)],
            );

            for manager in both_sources(response(vec![odd])).await {
                let us = manager.with_context(user("US"));

                assert_eq!(served(&us, "odd").await, "rolled-out");
            }
        }

        #[tokio::test]
        async fn a_readable_rule_is_served_over_an_unreadable_base_value() {
            let odd = with_rules(
                flag_json("odd", "string", &json!({"duration": "PT5S"})),
                vec![rule(1, "US", &json!({"string": "ruled"}))],
            );

            for manager in both_sources(response(vec![odd])).await {
                let us = manager.clone().with_context(user("US"));
                let ca = manager.with_context(user("CA"));

                assert_eq!(served(&us, "odd").await, "ruled");
                assert_eq!(served(&ca, "odd").await, "fallback");
            }
        }

        #[tokio::test]
        async fn a_readable_rollout_is_served_over_an_unreadable_base_value() {
            let odd = with_rollout(
                flag_json("odd", "string", &json!({"duration": "PT5S"})),
                100,
                &json!({"string": "rolled-out"}),
                vec![],
            );

            for manager in both_sources(response(vec![odd])).await {
                let identified = manager.clone().with_context(user("US"));

                assert_eq!(served(&identified, "odd").await, "rolled-out");
                // Without an identifier a context is never inside the rollout.
                assert_eq!(served(&manager, "odd").await, "fallback");
            }
        }

        #[tokio::test]
        async fn a_value_is_checked_against_the_type_of_the_flag() {
            let flags = vec![
                flag_json("a", "boolean", &json!({"string": "yes"})),
                flag_json("b", "number", &json!({"string": "1"})),
                flag_json("c", "json", &json!({"string": "x"})),
                flag_json("d", "json", &json!({"json": 5})),
                flag_json("e", "number", &json!({"number": "5"})),
                string_flag("healthy", "on"),
            ];

            for manager in both_sources(response(flags)).await {
                assert_eq!(keys(&manager).await, ["healthy"]);
            }
        }

        #[tokio::test]
        async fn a_falsy_value_of_the_right_type_is_still_served() {
            let flags = vec![
                flag_json("a", "boolean", &json!({"boolean": false})),
                flag_json("b", "number", &json!({"number": 0})),
                flag_json("c", "string", &json!({"string": ""})),
                flag_json("d", "json", &json!({"json": {}})),
                flag_json("e", "json", &json!({"json": []})),
            ];

            for manager in both_sources(response(flags)).await {
                assert_eq!(keys(&manager).await, ["a", "b", "c", "d", "e"]);
            }
        }

        #[tokio::test]
        async fn an_unreadable_value_is_logged_at_debug_level_with_the_flag_key() {
            capture_logs();
            let (manager, _) = manager(response(vec![flag_json(
                "logged-odd-flag",
                "string",
                &json!({"duration": "PT5S"}),
            )]));

            served(&manager, "logged-odd-flag").await;

            let lines = logged("logged-odd-flag");
            assert_eq!(lines.len(), 1, "{lines:?}");
            assert!(lines[0].starts_with("DEBUG"), "{lines:?}");
        }
    }

    /// A flag with no value of its own, with a value only in its rollout, is served inside the
    /// rollout and is missing outside it.
    mod rollout_only_flag {
        use serde_json::{Value, json};

        use super::unreadable_value::{
            both_sources, flag_json, keys, response, rule, served, string_flag, with_rollout,
            with_rules,
        };
        use super::*;

        /// Everything a rules file can hold for a flag with no value of its own.
        fn no_base_targets() -> Vec<Value> {
            vec![
                json!([]),
                json!({}),
                Value::Null,
                json!({"version": "tar_1"}),
                json!({"version": "tar_1", "value": []}),
                json!({"version": "tar_1", "value": {"version": "val_1"}}),
                json!({"version": "tar_1", "value": {"version": "val_1", "value": {}}}),
                json!({"version": "tar_1", "value": {"version": "val_1", "value": null}}),
            ]
        }

        /// A flag of type string with no value of its own and the given rollout.
        fn rollout_only(base: &Value, percentage: u32, rules: Vec<Value>) -> Value {
            let mut flag = with_rollout(
                string_flag("new-flag", "unused"),
                percentage,
                &json!({"string": "rolled-out"}),
                rules,
            );
            flag["target"] = base.clone();
            flag
        }

        /// An identifier inside a 50% rollout with the salt the helpers use, and one outside.
        fn identifiers() -> (String, String) {
            let find = |wanted: bool| {
                (0..1000)
                    .map(|n| format!("user-{n}"))
                    .find(|id| is_in_bucket("salt", Some(id), 50).unwrap() == wanted)
                    .expect("an identifier in each half")
            };
            (find(true), find(false))
        }

        fn identified(id: &str, country: &str) -> Context {
            Context::single("user", id, None::<String>)
                .add_attribute(Attribute::new("country", vec![country]))
        }

        #[tokio::test]
        async fn it_is_served_inside_the_rollout_and_missing_outside_it() {
            let (inside, outside) = identifiers();

            for base in no_base_targets() {
                let payload = vec![
                    rollout_only(&base, 50, vec![]),
                    string_flag("healthy", "on"),
                ];

                for manager in both_sources(response(payload)).await {
                    let inside = manager.clone().with_context(identified(&inside, "US"));
                    let outside = manager.clone().with_context(identified(&outside, "US"));

                    assert_eq!(served(&inside, "new-flag").await, "rolled-out", "{base}");
                    assert_eq!(
                        inside
                            .single("new-flag", Option::<FlagValue>::None)
                            .await
                            .expect("flag")
                            .as_string(),
                        "rolled-out",
                        "{base}"
                    );
                    assert_eq!(keys(&inside).await, ["new-flag", "healthy"], "{base}");

                    assert_eq!(served(&outside, "new-flag").await, "fallback", "{base}");
                    assert!(
                        outside
                            .single("new-flag", Option::<FlagValue>::None)
                            .await
                            .is_err(),
                        "{base}"
                    );
                    assert_eq!(keys(&outside).await, ["healthy"], "{base}");
                    assert_eq!(served(&outside, "healthy").await, "on", "{base}");
                }
            }
        }

        #[tokio::test]
        async fn a_context_with_no_identifier_gets_the_default() {
            let payload = vec![
                rollout_only(&json!([]), 100, vec![]),
                string_flag("healthy", "on"),
            ];

            for manager in both_sources(response(payload)).await {
                assert_eq!(served(&manager, "new-flag").await, "fallback");
                assert_eq!(keys(&manager).await, ["healthy"]);
            }
        }

        #[tokio::test]
        async fn everyone_with_an_identifier_is_inside_at_100_and_nobody_at_0() {
            let (_, outside) = identifiers();

            for manager in both_sources(response(vec![rollout_only(&json!([]), 100, vec![])])).await
            {
                let manager = manager.with_context(identified(&outside, "US"));
                assert_eq!(served(&manager, "new-flag").await, "rolled-out");
            }
            for manager in both_sources(response(vec![rollout_only(&json!([]), 0, vec![])])).await {
                let manager = manager.with_context(identified("user-1", "US"));
                assert_eq!(served(&manager, "new-flag").await, "fallback");
                assert!(keys(&manager).await.is_empty());
            }
        }

        #[tokio::test]
        async fn the_rules_of_the_rollout_apply_inside_it() {
            let (inside, _) = identifiers();
            let flag = rollout_only(
                &json!([]),
                100,
                vec![rule(1, "US", &json!({"string": "rollout-us"}))],
            );

            for manager in both_sources(response(vec![flag])).await {
                let us = manager.clone().with_context(identified(&inside, "US"));
                let ca = manager.with_context(identified(&inside, "CA"));

                assert_eq!(served(&us, "new-flag").await, "rollout-us");
                assert_eq!(served(&ca, "new-flag").await, "rolled-out");
            }
        }

        #[tokio::test]
        async fn the_rules_of_the_flag_itself_are_not_evaluated_outside_the_rollout() {
            let (_, outside) = identifiers();
            let flag = with_rules(
                rollout_only(&json!([]), 50, vec![]),
                vec![rule(1, "US", &json!({"string": "base-rule"}))],
            );

            for manager in both_sources(response(vec![flag])).await {
                let manager = manager.with_context(identified(&outside, "US"));

                assert_eq!(served(&manager, "new-flag").await, "fallback");
                assert!(keys(&manager).await.is_empty());
            }
        }

        #[tokio::test]
        async fn a_rollout_value_it_cannot_read_still_makes_the_flag_missing() {
            let (inside, _) = identifiers();
            let mut flag = rollout_only(&json!([]), 100, vec![]);
            flag["rollout"]["target"] = json!({"value": {"value": {"duration": "PT5S"}}});

            for manager in both_sources(response(vec![flag])).await {
                let manager = manager.with_context(identified(&inside, "US"));

                assert_eq!(served(&manager, "new-flag").await, "fallback");
                assert!(keys(&manager).await.is_empty());
            }
        }

        #[tokio::test]
        async fn a_flag_with_no_value_and_no_usable_rollout_is_dropped() {
            let mut without_value = rollout_only(&json!([]), 100, vec![]);
            without_value["rollout"]["target"] = json!([]);
            let mut without_rollout = flag_json("bare", "string", &json!({}));
            without_rollout["target"] = json!([]);
            let payload = vec![without_value, without_rollout, string_flag("healthy", "on")];

            for manager in both_sources(response(payload)).await {
                assert_eq!(keys(&manager).await, ["healthy"]);
            }
        }

        #[tokio::test]
        async fn a_rollout_with_no_value_of_its_own_is_ignored_and_the_base_value_is_served() {
            let (inside, outside) = identifiers();
            let nothing = [
                json!([]),
                json!({}),
                json!(null),
                json!({"value": null}),
                json!({"value": []}),
                json!({"value": {}}),
                json!({"value": {"value": {}}}),
                json!({"value": {"value": null}}),
            ];

            for target in nothing {
                let mut flag = with_rollout(
                    string_flag("odd", "base"),
                    100,
                    &json!({"string": "rolled-out"}),
                    vec![rule(1, "US", &json!({"string": "rollout-us"}))],
                );
                flag["rollout"]["target"] = target.clone();
                let payload = vec![flag, string_flag("healthy", "on")];

                for manager in both_sources(response(payload)).await {
                    for id in [&inside, &outside] {
                        let manager = manager.clone().with_context(identified(id, "US"));

                        assert_eq!(served(&manager, "odd").await, "base", "{target} {id}");
                        assert_eq!(keys(&manager).await, ["odd", "healthy"], "{target} {id}");
                    }
                }
            }
        }

        #[tokio::test]
        async fn a_rollout_value_that_is_there_but_malformed_is_not_ignored() {
            let (inside, _) = identifiers();
            let malformed = [
                json!("unexpected"),
                json!(["unexpected"]),
                json!({"value": "unexpected"}),
                json!({"value": ["unexpected"]}),
                json!({"value": {"value": "unexpected"}}),
                json!({"value": {"value": ["unexpected"]}}),
            ];

            for target in malformed {
                let mut flag = with_rollout(
                    string_flag("odd", "base"),
                    100,
                    &json!({"string": "rolled-out"}),
                    vec![],
                );
                flag["rollout"]["target"] = target.clone();
                let payload = vec![flag, string_flag("healthy", "on")];

                for manager in both_sources(response(payload)).await {
                    let manager = manager.with_context(identified(&inside, "US"));

                    assert_eq!(served(&manager, "odd").await, "fallback", "{target}");
                    assert_eq!(keys(&manager).await, ["healthy"], "{target}");
                }
            }
        }

        #[tokio::test]
        async fn a_rollout_with_no_target_at_all_is_ignored_too() {
            let (inside, _) = identifiers();
            let mut flag = with_rollout(
                string_flag("odd", "base"),
                100,
                &json!({"string": "rolled-out"}),
                vec![],
            );
            flag["rollout"].as_object_mut().unwrap().remove("target");

            for manager in both_sources(response(vec![flag])).await {
                let manager = manager.with_context(identified(&inside, "US"));

                assert_eq!(served(&manager, "odd").await, "base");
            }
        }

        #[tokio::test]
        async fn an_unreadable_rollout_value_still_makes_the_flag_missing_inside_the_rollout() {
            let (inside, outside) = identifiers();
            let flag = with_rollout(
                string_flag("odd", "base"),
                50,
                &json!({"duration": "PT5S"}),
                vec![],
            );
            let payload = vec![flag, string_flag("healthy", "on")];

            for manager in both_sources(response(payload)).await {
                let inside = manager.clone().with_context(identified(&inside, "US"));
                let outside = manager.clone().with_context(identified(&outside, "US"));

                assert_eq!(served(&inside, "odd").await, "fallback");
                assert_eq!(keys(&inside).await, ["healthy"]);
                assert_eq!(served(&outside, "odd").await, "base");
                assert_eq!(keys(&outside).await, ["odd", "healthy"]);
            }
        }

        #[tokio::test]
        async fn a_flag_with_no_value_and_a_rollout_with_no_value_is_still_dropped() {
            let (inside, _) = identifiers();
            let payload = vec![
                rollout_only(&json!([]), 100, vec![]),
                string_flag("healthy", "on"),
            ];
            let mut payload = payload;
            payload[0]["rollout"]["target"] = json!([]);

            for manager in both_sources(response(payload)).await {
                let manager = manager.with_context(identified(&inside, "US"));

                assert_eq!(served(&manager, "new-flag").await, "fallback");
                assert_eq!(keys(&manager).await, ["healthy"]);
            }
        }

        #[tokio::test]
        async fn usage_is_reported_for_a_served_flag_and_not_for_a_missing_one_with_no_default() {
            let (inside, outside) = identifiers();
            let (manager, api_client) = manager_with(vec![rollout_only(&json!([]), 50, vec![])]);

            manager
                .clone()
                .with_context(identified(&outside, "US"))
                .single("new-flag", Option::<FlagValue>::None)
                .await
                .expect_err("missing");
            assert!(api_client.last_reported().is_none());

            manager
                .with_context(identified(&inside, "US"))
                .single("new-flag", Option::<FlagValue>::None)
                .await
                .expect("served");
            assert_eq!(
                api_client.last_reported().expect("reported").key,
                "new-flag"
            );
        }

        fn manager_with(flags: Vec<Value>) -> (FlagManager, Arc<FakeApiClient>) {
            super::unreadable_value::manager(response(flags))
        }

        #[test]
        fn the_flag_is_written_back_without_a_target() {
            let data: FlagData =
                serde_json::from_value(rollout_only(&json!([]), 50, vec![])).expect("flag");
            assert!(data.target.is_none());

            let written = serde_json::to_value(&data).expect("written");
            assert!(written.get("target").is_none(), "{written}");
            assert_eq!(
                serde_json::from_value::<FlagData>(written).expect("read back"),
                data
            );
        }
    }

    /// Rules that list identifiers as digests (`identifier_hash`).
    mod hashed {
        use std::collections::VecDeque;

        use serde_json::{Value, json};

        use super::*;
        use crate::{identifier_hash::digest, rollout::crc32b};

        const SALT: &str = "0123456789abcdef0123456789abcdef";
        const ALICE: &str = "alice@example.com";
        const ALICE_DIGEST: &str =
            "b1e9eb041fcabf4b96691134e65f11b0d6b22a2783af6f57bb588e921671fe2a";

        fn digest_of(identifier: &str) -> String {
            digest(SALT, identifier)
        }

        fn string_flag(key: &str, rules: Vec<Value>) -> Value {
            json!({
                "version": "1",
                "type": "string",
                "key": key,
                "name": key,
                "target": { "value": { "value": { "string": "base" } } },
                "rules": rules
            })
        }

        fn rule(position: u32, served: &str, criteria: Value) -> Value {
            json!({
                "position": position,
                "value": { "value": { "string": served } },
                "criteria": criteria
            })
        }

        fn context_criteria(comparer: &str, members: &[&str]) -> Value {
            let values: Vec<Value> = members
                .iter()
                .map(|member| json!({ "identifier": member, "type": "user" }))
                .collect();

            json!({
                "selector": "context",
                "selector_subtype": null,
                "comparer": comparer,
                "values": values
            })
        }

        fn segment_criteria(comparer: &str, members: &[&str]) -> Value {
            json!({
                "selector": "segment",
                "selector_subtype": null,
                "comparer": comparer,
                "values": members
                    .iter()
                    .map(|member| json!({ "identifier": member, "type": null }))
                    .collect::<Vec<_>>()
            })
        }

        fn attribute_criteria(attribute: &str, value: &str) -> Value {
            json!({
                "selector": "attribute",
                "selector_subtype": attribute,
                "comparer": "equal",
                "values": [value]
            })
        }

        /// Flags whose rules list `members` as given, with the `marker` of the payload.
        fn payload(marker: Option<Value>, members: &[&str]) -> RulesResponse {
            let mut payload = json!({
                "version": "2026-02-24",
                "flags": [
                    string_flag("context-rule", vec![rule(1, "listed", context_criteria("in", members))]),
                    string_flag("segment-rule", vec![rule(1, "member", segment_criteria("in", members))]),
                    string_flag("negated-context", vec![rule(1, "unlisted", context_criteria("notin", members))]),
                    string_flag("negated-segment", vec![rule(1, "outside", segment_criteria("notin", members))]),
                    string_flag("attribute-rule", vec![rule(1, "us", attribute_criteria("country", "US"))])
                ]
            });
            if let Some(marker) = marker {
                payload["identifier_hash"] = marker;
            }

            serde_json::from_value(payload).expect("payload")
        }

        fn marker() -> Value {
            json!({ "algorithm": "sha256", "salt": SALT })
        }

        fn hashed_payload() -> RulesResponse {
            payload(Some(marker()), &[ALICE_DIGEST])
        }

        fn manager_for(response: RulesResponse) -> FlagManager {
            FlagManager::new(
                Arc::new(FakeApiClient::new(response)),
                Arc::new(MemoryCache::new()),
                RuleEngine,
                HOUR,
            )
        }

        fn user(identifier: &str) -> Context {
            Context::single("user", identifier, None::<String>)
        }

        /// Every flag of the payload as a manager serves it to `context`, by key.
        async fn served(manager: &FlagManager, context: Context) -> Vec<(String, String)> {
            manager
                .clone()
                .with_context(context)
                .all()
                .await
                .expect("all flags")
                .into_iter()
                .map(|flag| (flag.key().to_owned(), flag.as_string()))
                .collect()
        }

        fn serves(served: &[(String, String)], key: &str) -> String {
            served
                .iter()
                .find(|(flag, _)| flag == key)
                .map(|(_, value)| value.clone())
                .unwrap_or_else(|| panic!("{key} is not served"))
        }

        #[tokio::test]
        async fn a_context_matches_a_rule_that_lists_its_digest() {
            let manager = manager_for(hashed_payload());

            let listed = served(&manager, user(ALICE)).await;
            assert_eq!(serves(&listed, "context-rule"), "listed");
            assert_eq!(serves(&listed, "segment-rule"), "member");
            assert_eq!(serves(&listed, "negated-context"), "base");
            assert_eq!(serves(&listed, "negated-segment"), "base");

            let other = served(&manager, user("bob@example.com")).await;
            assert_eq!(serves(&other, "context-rule"), "base");
            assert_eq!(serves(&other, "segment-rule"), "base");
            assert_eq!(serves(&other, "negated-context"), "unlisted");
            assert_eq!(serves(&other, "negated-segment"), "outside");
        }

        #[tokio::test]
        async fn the_identifier_is_hashed_as_given() {
            let manager = manager_for(hashed_payload());

            for identifier in [
                "Alice@example.com",
                " alice@example.com",
                "alice@example.com ",
            ] {
                let served = served(&manager, user(identifier)).await;
                assert_eq!(serves(&served, "context-rule"), "base", "{identifier:?}");
            }
        }

        #[tokio::test]
        async fn the_type_of_a_listed_identifier_still_applies() {
            let manager = manager_for(hashed_payload());
            let organization = Context::single("organization", ALICE, None::<String>);

            let served = served(&manager, organization).await;
            assert_eq!(serves(&served, "context-rule"), "base");
        }

        #[tokio::test]
        async fn a_listed_raw_identifier_does_not_match_when_the_marker_is_there() {
            // What an SDK that doesn't know the marker would get right, and this one must not.
            let manager = manager_for(payload(Some(marker()), &[ALICE]));

            let served = served(&manager, user(ALICE)).await;
            assert_eq!(serves(&served, "context-rule"), "base");
            assert_eq!(serves(&served, "negated-context"), "unlisted");
        }

        #[tokio::test]
        async fn a_payload_without_the_marker_compares_raw_identifiers() {
            let manager = manager_for(payload(None, &[ALICE]));

            let listed = served(&manager, user(ALICE)).await;
            assert_eq!(serves(&listed, "context-rule"), "listed");
            assert_eq!(serves(&listed, "segment-rule"), "member");

            // A digest in a payload that says nothing about hashing is just an identifier.
            let digest = served(&manager, user(&digest_of(ALICE))).await;
            assert_eq!(serves(&digest, "context-rule"), "base");
        }

        #[tokio::test]
        async fn no_identifier_matches_no_rule_on_a_context_or_segment() {
            let manager = manager_for(hashed_payload());
            let without = Context::new("user");
            let empty = Context {
                identifier: Some(String::new()),
                ..Context::new("user")
            };

            for context in [without, empty, Context::default()] {
                let served = served(&manager, context).await;
                assert_eq!(serves(&served, "context-rule"), "base");
                assert_eq!(serves(&served, "segment-rule"), "base");
                // Not even a negated one.
                assert_eq!(serves(&served, "negated-context"), "base");
                assert_eq!(serves(&served, "negated-segment"), "base");
            }
        }

        #[tokio::test]
        async fn a_marker_this_release_cannot_use_stops_every_context_and_segment_rule() {
            for marker in [
                json!({ "algorithm": "sha512", "salt": SALT }),
                json!({ "algorithm": "SHA256", "salt": SALT }),
                json!({ "salt": SALT }),
                json!({ "algorithm": "sha256" }),
                json!({ "algorithm": "sha256", "salt": 12345 }),
                json!({ "algorithm": "sha256", "salt": "" }),
                json!({ "algorithm": "sha256", "salt": null }),
                json!({ "algorithm": ["sha256"], "salt": SALT }),
                json!({}),
                json!("sha256"),
                json!(true),
                json!([]),
            ] {
                let manager = manager_for(payload(Some(marker.clone()), &[ALICE_DIGEST, ALICE]));
                let context = user(ALICE).add_attribute(Attribute::new("country", vec!["US"]));

                let served = served(&manager, context).await;
                assert_eq!(serves(&served, "context-rule"), "base", "{marker}");
                assert_eq!(serves(&served, "segment-rule"), "base", "{marker}");
                // Negated rules don't match either: guessing would hand out wrong values.
                assert_eq!(serves(&served, "negated-context"), "base", "{marker}");
                assert_eq!(serves(&served, "negated-segment"), "base", "{marker}");
                // Attribute rules and the flag's own value are not affected.
                assert_eq!(serves(&served, "attribute-rule"), "us", "{marker}");
            }
        }

        #[tokio::test]
        async fn a_null_marker_is_no_marker() {
            let manager = manager_for(payload(Some(Value::Null), &[ALICE]));

            let served = served(&manager, user(ALICE)).await;
            assert_eq!(serves(&served, "context-rule"), "listed");
        }

        #[tokio::test]
        async fn attribute_rules_are_not_hashed() {
            let manager = manager_for(hashed_payload());
            let context = user("someone").add_attribute(Attribute::new("country", vec!["US"]));

            let served = served(&manager, context).await;
            assert_eq!(serves(&served, "attribute-rule"), "us");
        }

        #[tokio::test]
        async fn a_rollout_buckets_on_the_raw_identifier() {
            let rollout = json!({
                "version": "1",
                "type": "string",
                "key": "stage",
                "name": "stage",
                "target": { "value": { "value": { "string": "base" } } },
                "rules": [],
                "rollout": {
                    "percentage": 50,
                    "salt": "abc123",
                    "status": "active",
                    "target": { "value": { "value": { "string": "rollout" } } },
                    "rules": []
                }
            });
            let response: RulesResponse = serde_json::from_value(json!({
                "version": "1",
                "identifier_hash": marker(),
                "flags": [rollout]
            }))
            .expect("payload");
            let manager = manager_for(response);

            // Buckets 49 and 80 of 100 for the salt `abc123`. Their digests land the other way
            // (66 and 42), so bucketing on the digest would swap the two.
            assert_eq!(crc32b("abc123:user-7") % 100, 49);
            assert_eq!(crc32b("abc123:user-1") % 100, 80);
            assert_eq!(crc32b(&format!("abc123:{}", digest_of("user-7"))) % 100, 66);
            assert_eq!(crc32b(&format!("abc123:{}", digest_of("user-1"))) % 100, 42);

            assert_eq!(
                serves(&served(&manager, user("user-7")).await, "stage"),
                "rollout"
            );
            assert_eq!(
                serves(&served(&manager, user("user-1")).await, "stage"),
                "base"
            );
        }

        #[tokio::test]
        async fn the_marker_is_kept_in_the_cache_and_read_back() {
            let cache: SharedCache = Arc::new(MemoryCache::new());
            let first = FlagManager::new(
                Arc::new(FakeApiClient::new(hashed_payload())),
                cache.clone(),
                RuleEngine,
                HOUR,
            );
            served(&first, user(ALICE)).await;

            let saved: Value =
                serde_json::from_str(&cache.get(CACHE_KEY).await.expect("get").expect("an entry"))
                    .expect("JSON");
            assert_eq!(saved["identifier_hash"], marker());

            // The API is down, so what a second manager serves is what it read from the cache.
            let second = FlagManager::new(
                Arc::new(FailingApiClient::default()),
                cache,
                RuleEngine,
                HOUR,
            );
            let listed = served(&second, user(ALICE)).await;
            assert_eq!(serves(&listed, "context-rule"), "listed");
            assert_eq!(serves(&listed, "segment-rule"), "member");
            let other = served(&second, user("bob@example.com")).await;
            assert_eq!(serves(&other, "context-rule"), "base");
        }

        #[tokio::test]
        async fn an_unusable_marker_is_kept_in_the_cache_and_still_matches_nobody() {
            let cache: SharedCache = Arc::new(MemoryCache::new());
            let first = FlagManager::new(
                Arc::new(FakeApiClient::new(payload(
                    Some(json!({ "algorithm": "sha512", "salt": SALT })),
                    &[ALICE],
                ))),
                cache.clone(),
                RuleEngine,
                HOUR,
            );
            served(&first, user(ALICE)).await;

            let second = FlagManager::new(
                Arc::new(FailingApiClient::default()),
                cache,
                RuleEngine,
                HOUR,
            );
            let served = served(&second, user(ALICE)).await;
            assert_eq!(serves(&served, "context-rule"), "base");
            assert_eq!(serves(&served, "negated-context"), "base");
        }

        #[tokio::test]
        async fn rules_cached_by_an_earlier_release_are_not_read() {
            let cache: SharedCache = Arc::new(MemoryCache::new());
            let earlier = serde_json::to_string(&payload(None, &[ALICE])).expect("payload");
            cache
                .set("zenmanage_rules", earlier, HOUR)
                .await
                .expect("seed");
            let api_client = ScriptedApiClient::new(vec![Some(true)]);
            let manager = FlagManager::new(api_client.clone(), cache, RuleEngine, HOUR);

            assert!(is_enabled(&manager).await);
            assert_eq!(api_client.fetches(), 1);
        }

        /// Answers each fetch with the next payload, and the last one from then on.
        #[derive(Debug)]
        struct Sequence(Mutex<VecDeque<RulesResponse>>);

        #[async_trait]
        impl RulesApiClient for Sequence {
            async fn get_rules(&self) -> Result<RulesResponse> {
                let mut responses = self.0.lock().unwrap();
                if responses.len() > 1 {
                    Ok(responses.pop_front().unwrap())
                } else {
                    Ok(responses[0].clone())
                }
            }

            async fn report_usage(
                &self,
                _key: &str,
                _context: Option<&Context>,
                _default_value: Option<&FlagValue>,
            ) -> Result<()> {
                Ok(())
            }
        }

        #[tokio::test]
        async fn a_new_payload_replaces_the_marker_with_the_flags() {
            // First hashed, then raw, then hashed again with another salt.
            let other_salt = "fedcba9876543210fedcba9876543210";
            let other = json!({ "algorithm": "sha256", "salt": other_salt });
            let responses = VecDeque::from([
                hashed_payload(),
                payload(None, &[ALICE]),
                payload(Some(other), &[&digest(other_salt, ALICE)]),
            ]);
            let manager = FlagManager::new(
                Arc::new(Sequence(Mutex::new(responses))),
                Arc::new(MemoryCache::new()),
                RuleEngine,
                HOUR,
            );
            let alice = || user(ALICE);

            assert_eq!(
                serves(&served(&manager, alice()).await, "context-rule"),
                "listed"
            );

            // A payload with no marker clears the one before it: its raw identifier matches.
            manager.refresh_rules().await.expect("refresh");
            assert_eq!(
                serves(&served(&manager, alice()).await, "context-rule"),
                "listed"
            );
            assert_eq!(
                serves(
                    &served(&manager, user(&digest_of(ALICE))).await,
                    "context-rule"
                ),
                "base"
            );

            // A new salt: the digest is made with it, not with the one before.
            manager.refresh_rules().await.expect("refresh");
            assert_eq!(
                serves(&served(&manager, alice()).await, "context-rule"),
                "listed"
            );
        }

        #[tokio::test]
        async fn a_single_flag_is_matched_the_same_way_as_all() {
            let manager = manager_for(hashed_payload());

            let listed = manager
                .clone()
                .with_context(user(ALICE))
                .single("context-rule", Option::<FlagValue>::None)
                .await
                .expect("flag");
            let other = manager
                .with_context(user("bob@example.com"))
                .single("context-rule", Option::<FlagValue>::None)
                .await
                .expect("flag");

            assert_eq!(listed.as_string(), "listed");
            assert_eq!(other.as_string(), "base");
        }
    }
}
