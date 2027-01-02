use std::{
    future::poll_fn,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{Arc, PoisonError, RwLock},
    task::Poll,
    time::Duration,
};

use serde::Deserialize;
use tokio::{sync::watch, time::Sleep};

use crate::{
    api_client::RulesApiClient,
    cache::{CacheFuture, SharedCache},
    errors::{Result, ZenmanageError},
    flag::Flag,
    types::{FlagData, FlagType, IdentifierHash, Rule, RulesResponse},
};

use super::clock::{CLOCK_TOLERANCE, Clock, Due};

/// Where the rules are cached. A release that matches hashed identifiers keeps them under its
/// own key (the old one was `zenmanage_rules`), so a release that doesn't know the marker never
/// reads rules that list digests, and compares them with raw identifiers.
pub(super) const CACHE_KEY: &str = "zenmanage_rules_v2";

/// The field of a cached payload with the time the API was asked for it, in Unix milliseconds.
pub(super) const FETCHED_AT: &str = "fetched_at_ms";

/// How long past the TTL the cache keeps the rules. A backend drops an entry once its lifetime
/// passes, so this is what lets an app that restarts while the API is down still load the rules
/// it saved. Freshness is judged from the time stored in the entry, not from this.
pub(super) const KEEP_EXPIRED: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// How long no evaluation asks for the rules after a load failed, or the TTL if that is shorter.
const FAILED_LOAD_WAIT: Duration = Duration::from_secs(30);

/// How long one call to the cache may take. Without a limit, one that never answers would keep
/// the rules from ever being loaded again.
const CACHE_LIMIT: Duration = Duration::from_secs(10);

tokio::task_local! {
    /// The store whose load the running code is a part of.
    static OWN_LOAD: usize;
}

/// Logs, or does something else that can call a logger, without letting one that panics get in
/// the way of an evaluation.
pub(super) fn guarded(log: impl FnOnce()) {
    // There is nowhere left to report it, and the panic hook has already run.
    let _ = catch_unwind(AssertUnwindSafe(log));
}

/// The flags of one rules payload, with its identifier-hash marker. They are only ever stored
/// and replaced together: flags whose rules list digests can't be read with the marker of
/// another payload, and a payload without one clears the one before it.
#[derive(Clone, Default)]
pub(super) struct RuleSet {
    pub(super) flags: Arc<[Flag]>,
    /// Set when the identifiers of the rules are digests.
    pub(super) identifier_hash: Option<Arc<IdentifierHash>>,
    /// When the API was asked for them, in Unix milliseconds. `None` for a cache entry that
    /// doesn't say, which the SDK didn't write.
    asked_at: Option<u64>,
}

impl RuleSet {
    fn new(response: RulesResponse, asked_at: Option<u64>) -> Self {
        if let Some(marker) = &response.identifier_hash
            && marker.usable().is_none()
        {
            guarded(|| {
                log::warn!(
                    "zenmanage: the rules hash identifiers in a way this SDK version can't match \
                     (algorithm {:?}, salt {}); no context or segment rule will match",
                    marker.algorithm.as_deref().unwrap_or("none"),
                    if marker.salt.as_deref().is_some_and(|salt| !salt.is_empty()) {
                        "present"
                    } else {
                        "missing or empty"
                    },
                );
            });
        }

        Self {
            flags: known_flags(response.flags),
            identifier_hash: response.identifier_hash.map(Arc::new),
            asked_at,
        }
    }
}

/// Converts flag payloads into evaluable `Flag`s with their rules in position order, dropping
/// any whose `type` this SDK release doesn't recognize (e.g. a future flag type served before
/// this SDK understands it). Each dropped flag is logged so it isn't silently swallowed; callers
/// still get their default value through the normal "flag not found" fallback in `single`.
fn known_flags(flags: Vec<FlagData>) -> Arc<[Flag]> {
    // Stable, so rules without a position keep the order they arrived in.
    fn sort(rules: &mut [Rule]) {
        rules.sort_by_key(|rule| rule.position.unwrap_or(0));
    }

    flags
        .into_iter()
        .filter_map(|mut data| {
            if data.flag_type == FlagType::Unknown {
                guarded(|| {
                    log::warn!(
                        "zenmanage: flag \"{}\" has a type this SDK version doesn't recognize; \
                         skipping it and falling back to the caller-provided default",
                        data.key
                    );
                });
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

/// Whether rules asked for at `asked_at` are newer than `others`. An entry that doesn't say
/// when is better than nothing, and never newer than rules that are there.
fn is_newer(asked_at: Option<u64>, others: Option<&RuleSet>) -> bool {
    others.is_none_or(|others| asked_at.is_some() && asked_at > others.asked_at)
}

/// Rules read from the cache.
struct Saved {
    response: RulesResponse,
    asked_at: Option<u64>,
}

/// What evaluations go by. It is replaced as a whole.
pub(super) struct State {
    /// `None` when there are none, which is not the same as rules with no flags.
    pub(super) rules: Option<RuleSet>,
    /// Why the last load failed, if it did.
    pub(super) error: Option<String>,
    due: Due,
    /// Keeps the next load away from the cache. A failed refresh sets it, because the cache
    /// still has the rules that the refresh was to replace. A load from the API clears it.
    ask_api: bool,
    /// The load that made this state.
    load: u64,
}

/// How a load went, for the refreshes that waited for it. Only one that made a request they
/// can use has this: a request that worked, or a refresh that failed.
type Outcome = std::result::Result<(), Arc<ZenmanageError>>;

/// The load in progress, or the last one.
#[derive(Default)]
struct Progress {
    number: u64,
    is_running: bool,
    /// The load has replaced the state. It can still be saving the rules.
    is_settled: bool,
    outcome: Option<Outcome>,
}

/// A load, for as long as it runs. Dropping it ends the load, whether it is done, its caller
/// was dropped halfway or something panicked. So nobody waits for a load that isn't there.
struct Load<'a> {
    store: &'a RuleStore,
    number: u64,
    is_refresh: bool,
    /// Trouble with the cache is logged once for each load.
    cache_failed: bool,
}

impl Drop for Load<'_> {
    fn drop(&mut self) {
        self.store
            .progress
            .send_modify(|progress| progress.is_running = false);
    }
}

/// Holds the rules for a flag manager and all its clones, and loads them when they are due.
///
/// - One load runs at a time, as a part of the call that needs it. It isn't a task of its own,
///   because a client can be used from more than one runtime.
/// - Without rules, evaluations wait for the load in progress. With rules, only the one that
///   starts a reload waits for it. The others use the old rules.
/// - After a failed load, evaluations use the old rules, or the defaults, and don't ask again
///   until a wait is over.
/// - A refresh always asks the API after it was called, so it waits for the load in progress to
///   end. Refreshes that wait at the same time share the next load.
/// - A load whose caller is dropped halfway is not a failed load. The next caller, or one that
///   waits, starts another.
pub(super) struct RuleStore {
    api_client: Arc<dyn RulesApiClient>,
    cache: SharedCache,
    cache_ttl: Duration,
    clock: Clock,
    /// Never held while anything is awaited or logged. Only the load in progress replaces the
    /// state.
    state: RwLock<Arc<State>>,
    progress: watch::Sender<Progress>,
}

impl RuleStore {
    pub(super) fn new(
        api_client: Arc<dyn RulesApiClient>,
        cache: SharedCache,
        cache_ttl: Duration,
        clock: Clock,
    ) -> Self {
        let state = State {
            rules: None,
            error: None,
            due: Due::after(Duration::ZERO, clock.now()),
            ask_api: false,
            load: 0,
        };

        Self {
            api_client,
            cache,
            cache_ttl,
            clock,
            state: RwLock::new(Arc::new(state)),
            progress: watch::Sender::new(Progress::default()),
        }
    }

    fn state(&self) -> Arc<State> {
        self.state
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The rules to evaluate with, loaded first when they are due.
    pub(super) async fn current(&self) -> Arc<State> {
        let state = self.state();
        if !state.due.has_come(self.clock.now()) {
            return state;
        }

        // Boxed, so that an evaluation that needs no load stays small.
        Box::pin(self.load_if_due()).await
    }

    async fn load_if_due(&self) -> Arc<State> {
        loop {
            // Read before the state: if this load has ended and is still the last one further
            // down, the state can't have changed in between.
            let (number, is_running, is_settled) = {
                let last = self.progress.borrow();
                (last.number, last.is_running, last.is_settled)
            };
            let state = self.state();
            // The cache or the API client can evaluate a flag during a load. It gets what there
            // is, since the load can't go on until it has returned.
            if !state.due.has_come(self.clock.now()) || self.is_in_own_load() {
                return state;
            }

            if is_running {
                if state.rules.is_some() || is_settled {
                    return state;
                }

                self.wait_until(|now| now.number != number || !now.is_running || now.is_settled)
                    .await;
                let state = self.state();
                // Whatever it says, this caller shares it, even if it is due already (a zero
                // TTL). Without a new state, the caller that ran the load was dropped.
                if state.load >= number {
                    return state;
                }
            } else if let Some(load) = self.start(number, false) {
                // The error is in the state, and logged.
                let _ = self.run(load).await;
                return self.state();
            }
        }
    }

    /// Loads the rules from the API, with a request made after this was called.
    pub(super) async fn refresh(&self) -> Result<()> {
        if self.is_in_own_load() {
            return Err(ZenmanageError::FetchRules {
                message: "refresh_rules() can't be called by the cache or the API client while \
                          the rules are being loaded"
                    .to_owned(),
                status_code: None,
            });
        }

        let last_when_called = self.progress.borrow().number;
        loop {
            let (number, is_running, outcome) = {
                let last = self.progress.borrow();
                (last.number, last.is_running, last.outcome.clone())
            };

            if is_running {
                self.wait_until(|now| now.number != number || !now.is_running)
                    .await;
            } else if number > last_when_called
                && let Some(outcome) = outcome
            {
                return outcome.map_err(|error| error.duplicate());
            } else if let Some(load) = self.start(number, true) {
                return Box::pin(self.run(load)).await;
            }
        }
    }

    async fn wait_until(&self, done: impl FnMut(&Progress) -> bool) {
        // Fails only when the sender is gone, and that is a part of `self`.
        let _ = self.progress.subscribe().wait_for(done).await;
    }

    /// Starts a load, unless another one has started since `last`.
    fn start(&self, last: u64, is_refresh: bool) -> Option<Load<'_>> {
        let started = self.progress.send_if_modified(|progress| {
            let is_free = progress.number == last && !progress.is_running;
            if is_free {
                *progress = Progress {
                    number: last + 1,
                    is_running: true,
                    is_settled: false,
                    outcome: None,
                };
            }
            is_free
        });

        started.then(|| Load {
            store: self,
            number: last + 1,
            is_refresh,
            cache_failed: false,
        })
    }

    fn id(&self) -> usize {
        std::ptr::from_ref(self).addr()
    }

    fn is_in_own_load(&self) -> bool {
        OWN_LOAD.try_with(|id| *id == self.id()).unwrap_or(false)
    }

    /// Runs a load to its end, or as far as its caller lets it.
    async fn run(&self, mut load: Load<'_>) -> Result<()> {
        let work = async move {
            if !load.is_refresh && !self.state().ask_api && self.use_saved_rules(&mut load).await {
                return Ok(());
            }
            self.ask_api(&mut load).await
        };
        OWN_LOAD.scope(self.id(), work).await
    }

    /// Uses the rules in the cache, if they are newer than those in memory and still good.
    async fn use_saved_rules(&self, load: &mut Load<'_>) -> bool {
        let Some(saved) = self.read_cache(load).await else {
            return false;
        };
        let time_left = self.time_left(saved.asked_at);
        if time_left.is_zero() || !is_newer(saved.asked_at, self.state().rules.as_ref()) {
            return false;
        }

        self.use_rules(
            load,
            RuleSet::new(saved.response, saved.asked_at),
            time_left,
            None,
        );
        true
    }

    async fn ask_api(&self, load: &mut Load<'_>) -> Result<()> {
        let asked_at = self.clock.now().unix_ms;
        let response = match self.api_client.get_rules().await {
            Ok(response) => response,
            Err(error) => {
                self.fail(load, &error).await;
                return Err(error);
            }
        };

        let payload = serde_json::to_value(&response);
        let rules = RuleSet::new(response, Some(asked_at));
        let old_rules = self.state();
        self.use_rules(load, rules.clone(), self.cache_ttl, Some(Ok(())));
        self.save(load, payload, &rules, old_rules.rules.as_ref())
            .await;

        Ok(())
    }

    /// Starts the wait after a load that failed, and logs it.
    ///
    /// The old rules can be the ones in the cache, even if they are past the TTL: when an app
    /// starts in an outage, or when another process saved newer ones than this one has. When a
    /// refresh failed, an app that has rules keeps those.
    async fn fail(&self, load: &mut Load<'_>, error: &ZenmanageError) {
        let state = self.state();
        let mut rules = state.rules.clone();
        let ask_api = state.ask_api || load.is_refresh;
        if (rules.is_none() || !ask_api)
            && let Some(saved) = self.read_cache(load).await
            && is_newer(saved.asked_at, rules.as_ref())
        {
            rules = Some(RuleSet::new(saved.response, saved.asked_at));
        }

        let served = if rules.is_some() {
            "keeping the old rules"
        } else {
            "falling back to configured defaults"
        };
        // Rules that expire at once would never give the API a rest.
        let wait = if self.cache_ttl.is_zero() {
            FAILED_LOAD_WAIT
        } else {
            self.cache_ttl.min(FAILED_LOAD_WAIT)
        };
        let next = State {
            rules,
            error: Some(error.to_string()),
            due: Due::after(wait, self.clock.now()),
            ask_api,
            load: load.number,
        };
        let outcome = load.is_refresh.then(|| Err(Arc::new(error.duplicate())));
        self.settle(next, outcome);

        guarded(|| log::warn!("zenmanage: failed to load rules, {served}: {error}"));
    }

    fn use_rules(
        &self,
        load: &Load<'_>,
        rules: RuleSet,
        good_for: Duration,
        outcome: Option<Outcome>,
    ) {
        let next = State {
            rules: Some(rules),
            error: None,
            due: Due::after(good_for, self.clock.now()),
            ask_api: false,
            load: load.number,
        };
        self.settle(next, outcome);
    }

    /// Replaces the state, and releases the evaluations that wait for it.
    fn settle(&self, next: State, outcome: Option<Outcome>) {
        let old = std::mem::replace(
            &mut *self.state.write().unwrap_or_else(PoisonError::into_inner),
            Arc::new(next),
        );
        // Not under the lock: it can be the last reference to a large set of rules.
        drop(old);

        self.progress.send_modify(|progress| {
            progress.is_settled = true;
            progress.outcome = outcome;
        });
    }

    /// Saves `rules`, which are in use already, unless the cache has newer ones.
    async fn save(
        &self,
        load: &mut Load<'_>,
        payload: serde_json::Result<serde_json::Value>,
        rules: &RuleSet,
        old_rules: Option<&RuleSet>,
    ) {
        // Another process can have asked later and saved its rules already. Those stay, and are
        // used here too. The rules this load replaces are not such rules, even if the clock was
        // set back since.
        if let Some(saved) = self.read_cache(load).await
            && is_newer(saved.asked_at, Some(rules))
            && old_rules.is_none_or(|old| old.asked_at != saved.asked_at)
        {
            let time_left = self.time_left(saved.asked_at);
            let saved = RuleSet::new(saved.response, saved.asked_at);
            self.use_rules(load, saved, time_left, Some(Ok(())));
            return;
        }

        let written = match payload {
            Ok(mut payload) => {
                if let Some(fields) = payload.as_object_mut() {
                    fields.insert(FETCHED_AT.to_owned(), rules.asked_at.into());
                }
                let lifetime = self.cache_ttl.saturating_add(KEEP_EXPIRED);
                call_cache(|| self.cache.set(CACHE_KEY, payload.to_string(), lifetime)).await
            }
            Err(error) => Err(error.into()),
        };
        if let Err(error) = written {
            load.cache_failed("failed to write the rules cache", &error);
        }
    }

    /// The rules in the cache, or `None` when it has none that can be read.
    async fn read_cache(&self, load: &mut Load<'_>) -> Option<Saved> {
        if load.cache_failed {
            return None;
        }

        let text = match call_cache(|| self.cache.get(CACHE_KEY)).await {
            Ok(text) => text?,
            Err(error) => {
                load.cache_failed("failed to read the rules cache", &error);
                return None;
            }
        };

        let parsed = serde_json::from_str::<serde_json::Value>(&text).and_then(|payload| {
            let asked_at = self.read_time(payload.get(FETCHED_AT));
            RulesResponse::deserialize(payload).map(|response| Saved { response, asked_at })
        });
        parsed
            .inspect_err(|error| load.cache_failed("ignoring unreadable cached rules", error))
            .ok()
    }

    /// When a cache entry says the API was asked, or `None` when it doesn't say.
    ///
    /// A time that makes no sense counts as long ago. Two servers can differ by a little, but a
    /// time further ahead means that a clock was set back, and the rules could seem new for years.
    fn read_time(&self, stored: Option<&serde_json::Value>) -> Option<u64> {
        let stored = stored.filter(|stored| !stored.is_null())?;
        let latest = Duration::from_millis(self.clock.now().unix_ms) + CLOCK_TOLERANCE;
        let asked_at = stored
            .as_u64()
            .filter(|at| Duration::from_millis(*at) <= latest);
        Some(asked_at.unwrap_or(0))
    }

    /// What is left of the TTL for rules from the cache. An entry that doesn't say how old it is
    /// counts as new: an app may have put it there.
    fn time_left(&self, asked_at: Option<u64>) -> Duration {
        let age = asked_at.map_or(0, |at| self.clock.now().unix_ms.saturating_sub(at));
        self.cache_ttl.saturating_sub(Duration::from_millis(age))
    }
}

impl Load<'_> {
    fn cache_failed(&mut self, what: &str, error: &dyn std::fmt::Display) {
        if !self.cache_failed {
            self.cache_failed = true;
            guarded(|| log::warn!("zenmanage: {what}: {error}"));
        }
    }
}

/// Makes one call to the cache. One that panics or takes too long has failed, so it costs neither
/// the evaluation nor the rules. One that blocks its thread can't be stopped.
async fn call_cache<'a, T>(call: impl FnOnce() -> CacheFuture<'a, T>) -> Result<T> {
    let panicked = |_| ZenmanageError::Cache("the cache panicked".to_owned());
    let mut running = catch_unwind(AssertUnwindSafe(call)).map_err(panicked)?;
    // Made when it is first needed: most caches answer at once.
    let mut limit = None;

    poll_fn(|context| {
        let polled = catch_unwind(AssertUnwindSafe(|| running.as_mut().poll(context)));
        match polled.map_err(panicked) {
            Ok(Poll::Pending) => {}
            Ok(ready) => return ready,
            Err(error) => return Poll::Ready(Err(error)),
        }

        let limit: &mut Option<_> = limit.get_or_insert_with(|| timer(CACHE_LIMIT));
        match limit {
            Some(limit) => limit.as_mut().poll(context).map(|()| {
                Err(ZenmanageError::Cache(format!(
                    "the cache took longer than {} seconds",
                    CACHE_LIMIT.as_secs()
                )))
            }),
            None => Poll::Pending,
        }
    })
    .await
}

/// A timer, or `None` in a runtime that has none, where a custom API client and cache can still
/// be used.
fn timer(time: Duration) -> Option<std::pin::Pin<Box<Sleep>>> {
    tokio::runtime::Handle::try_current().ok()?;
    catch_unwind(|| Box::pin(tokio::time::sleep(time))).ok()
}
