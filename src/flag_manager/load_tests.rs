//! When the rules are loaded, who waits for that, and what is served meanwhile. The clock is the
//! test's own, and signals stand in for timing.

use std::{
    collections::HashMap,
    future::Future,
    pin::pin,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    task::{Context as TaskContext, Poll, Waker},
};

use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::{
    sync::{Semaphore, watch},
    task::JoinHandle,
};

use crate::{
    cache::{
        CacheBackend, CacheFuture, filesystem::FileSystemCache, memory::MemoryCache,
        null::NullCache,
    },
    types::RulesResponse,
};

use super::{
    log_capture::{capture_logs, on_log, warnings},
    rule_store::{CACHE_KEY, FETCHED_AT},
    *,
};

const HOUR: u64 = 3600;
const DAY: u64 = 24 * HOUR;
/// What `served()` gives when there are no rules.
const DEFAULT: i32 = -1;

const fn seconds(count: u64) -> Duration {
    Duration::from_secs(count)
}

/// Something a test can hold up, and wait for.
struct Gate {
    arrived: watch::Sender<usize>,
    is_held: AtomicBool,
    passes: Semaphore,
}

impl Gate {
    fn new() -> Self {
        Self {
            arrived: watch::Sender::new(0),
            is_held: AtomicBool::new(false),
            passes: Semaphore::new(0),
        }
    }

    /// Counts the arrival, and waits when the gate is held. Returns its number, from 1.
    async fn pass(&self) -> usize {
        let mut number = 0;
        self.arrived.send_modify(|count| {
            *count += 1;
            number = *count;
        });
        if self.is_held.load(Ordering::SeqCst) {
            self.passes.acquire().await.expect("open").forget();
        }
        number
    }

    fn hold(&self) {
        self.is_held.store(true, Ordering::SeqCst);
    }

    /// Lets one through.
    fn release(&self) {
        self.passes.add_permits(1);
    }

    /// Lets the one that waits through, and all after it.
    fn open(&self) {
        self.is_held.store(false, Ordering::SeqCst);
        self.release();
    }

    fn count(&self) -> usize {
        *self.arrived.borrow()
    }

    async fn reached(&self, count: usize) {
        let mut arrived = self.arrived.subscribe();
        let wait = arrived.wait_for(|now| *now >= count);
        // Real time, and only so that a broken SDK fails the test instead of hanging it.
        tokio::time::timeout(seconds(20), wait)
            .await
            .expect("it never got there")
            .expect("the gate is still there");
    }
}

/// What a double does when it is called.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Act {
    Work,
    Fail,
    Panic,
    /// Never answers.
    Hang,
}

/// An API whose rules hold one flag, with the number of the request as its value.
struct Api {
    requests: Gate,
    act: Mutex<Act>,
}

impl Api {
    fn act(&self, act: Act) {
        *self.act.lock().unwrap() = act;
    }

    fn requests(&self) -> usize {
        self.requests.count()
    }
}

fn number_flag(value: usize) -> Value {
    json!({
        "version": "1", "type": "number", "key": "flag", "name": "flag", "rules": [],
        "target": {"value": {"value": {"number": value}}},
    })
}

fn payload(flags: &[Value]) -> Value {
    json!({"version": "1", "flags": flags})
}

/// An entry as the SDK saves it, asked for at `asked_at`.
fn entry(value: usize, asked_at: impl Into<Value>) -> String {
    let mut entry = payload(&[number_flag(value)]);
    entry[FETCHED_AT] = asked_at.into();
    entry.to_string()
}

#[async_trait]
impl RulesApiClient for Api {
    async fn get_rules(&self) -> Result<RulesResponse> {
        let number = self.requests.pass().await;
        let act = *self.act.lock().unwrap();
        match act {
            Act::Work => Ok(serde_json::from_value(payload(&[number_flag(number)]))?),
            Act::Fail => Err(ZenmanageError::FetchRules {
                message: format!("outage {number}"),
                status_code: Some(503),
            }),
            Act::Panic => panic!("the API client panicked, on purpose"),
            Act::Hang => std::future::pending().await,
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

/// A cache that never drops anything itself, and does as the test says.
struct TestCache {
    entries: Mutex<HashMap<String, String>>,
    gets: Gate,
    sets: Gate,
    get_acts: Mutex<Act>,
    set_acts: Mutex<Act>,
}

impl TestCache {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            entries: Mutex::default(),
            gets: Gate::new(),
            sets: Gate::new(),
            get_acts: Mutex::new(Act::Work),
            set_acts: Mutex::new(Act::Work),
        })
    }

    fn put(&self, entry: String) {
        let mut entries = self.entries.lock().unwrap();
        entries.insert(CACHE_KEY.to_owned(), entry);
    }

    fn saved(&self) -> Option<Value> {
        let entries = self.entries.lock().unwrap();
        let entry = entries.get(CACHE_KEY)?;
        Some(serde_json::from_str(entry).expect("an entry"))
    }

    /// The value of the flag in the saved rules.
    fn saved_value(&self) -> Option<i32> {
        let number = &self.saved()?["flags"][0]["target"]["value"]["value"]["number"];
        number.as_f64().map(|number| number as i32)
    }

    async fn act<T>(act: &Mutex<Act>, work: impl FnOnce() -> T) -> Result<T> {
        let act = *act.lock().unwrap();
        match act {
            Act::Work => Ok(work()),
            Act::Fail => Err(ZenmanageError::Cache("cache down".to_owned())),
            Act::Panic => panic!("the cache panicked, on purpose"),
            Act::Hang => std::future::pending().await,
        }
    }
}

impl CacheBackend for TestCache {
    fn get<'a>(&'a self, key: &'a str) -> CacheFuture<'a, Option<String>> {
        Box::pin(async move {
            self.gets.pass().await;
            Self::act(&self.get_acts, || {
                self.entries.lock().unwrap().get(key).cloned()
            })
            .await
        })
    }

    fn set<'a>(&'a self, key: &'a str, value: String, _ttl: Duration) -> CacheFuture<'a, ()> {
        Box::pin(async move {
            self.sets.pass().await;
            Self::act(&self.set_acts, || {
                self.entries.lock().unwrap().insert(key.to_owned(), value);
            })
            .await
        })
    }
}

struct Setup {
    api: Arc<Api>,
    cache: Arc<TestCache>,
    clock: Clock,
    ttl: Duration,
    manager: FlagManager,
}

impl Setup {
    fn new(ttl: u64) -> Self {
        Self::with_ttl(seconds(ttl))
    }

    fn with_ttl(ttl: Duration) -> Self {
        capture_logs();
        Self::with_cache(ttl, TestCache::new(), Clock::held())
    }

    fn with_cache(ttl: Duration, cache: Arc<TestCache>, clock: Clock) -> Self {
        let api = api();
        let manager = manager(&api, cache.clone(), ttl, &clock);
        Self {
            api,
            cache,
            clock,
            ttl,
            manager,
        }
    }

    /// One with rules in memory, from request 1.
    async fn loaded(ttl: u64) -> Self {
        let setup = Self::new(ttl);
        assert_eq!(served(&setup.manager).await, 1);
        setup
    }

    /// The app starts again, with the same cache.
    fn restarted(&self) -> Self {
        Self::with_cache(self.ttl, self.cache.clone(), self.clock.clone())
    }

    fn now(&self) -> u64 {
        self.clock.now().unix_ms
    }

    fn spawn_served(&self) -> JoinHandle<i32> {
        let manager = self.manager.clone();
        tokio::spawn(async move { served(&manager).await })
    }

    fn spawn_refresh(&self) -> JoinHandle<Result<()>> {
        let manager = self.manager.clone();
        tokio::spawn(async move { manager.refresh_rules().await })
    }
}

fn api() -> Arc<Api> {
    Arc::new(Api {
        requests: Gate::new(),
        act: Mutex::new(Act::Work),
    })
}

fn manager(api: &Arc<Api>, cache: SharedCache, ttl: Duration, clock: &Clock) -> FlagManager {
    FlagManager::with_clock(api.clone(), cache, RuleEngine, ttl, clock.clone())
}

/// The number of the request that the served rules are from, or [`DEFAULT`].
async fn served(manager: &FlagManager) -> i32 {
    let flag = manager.single("flag", Some(DEFAULT)).await.expect("flag");
    flag.as_number() as i32
}

/// Lets every other task of this single-threaded runtime go as far as it can.
async fn others_run() {
    for _ in 0..200 {
        tokio::task::yield_now().await;
    }
}

async fn joined<T>(task: JoinHandle<T>) -> T {
    // Real time, for a broken SDK only.
    tokio::time::timeout(seconds(20), task)
        .await
        .expect("a call never returned")
        .expect("a call panicked")
}

/// The result of a future that doesn't have to wait.
fn at_once<T>(future: impl Future<Output = T>) -> T {
    match pin!(future).poll(&mut TaskContext::from_waker(Waker::noop())) {
        Poll::Ready(value) => value,
        Poll::Pending => panic!("it waits"),
    }
}

fn copies(manager: &FlagManager) -> [FlagManager; 4] {
    let context = Context::single("user", "user-1", None::<String>);
    [
        manager.clone(),
        manager.clone().with_context(context.clone()),
        manager.clone().with_defaults(DefaultsCollection::new()),
        manager.clone().with_context(context).clone(),
    ]
}

// ---- What a manager and its copies share, and the wait ----

#[tokio::test]
async fn a_manager_and_its_copies_share_the_rules_whichever_loads_them() {
    for first in 0..4 {
        let setup = Setup::new(HOUR);
        let early = copies(&setup.manager);

        assert_eq!(served(&early[first]).await, 1);
        let late = copies(&early[first]);
        for manager in early.iter().chain(&late).chain([&setup.manager]) {
            assert_eq!(served(manager).await, 1);
        }

        setup.clock.advance(seconds(HOUR));
        assert_eq!(served(&late[first]).await, 2);
        early[first].refresh_rules().await.expect("refresh");
        for manager in early.iter().chain(&late).chain([&setup.manager]) {
            assert_eq!(served(manager).await, 3);
        }
        assert_eq!(setup.api.requests(), 3);
    }
}

#[tokio::test]
async fn an_early_copy_gets_the_marker_with_the_rules() {
    let marker = json!({"algorithm": "sha256", "salt": "pepper"});
    let digest = {
        use sha2::Digest;
        let digest = sha2::Sha256::digest("pepper:user-1");
        digest
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    };
    let mut flag = number_flag(1);
    flag["rules"] = json!([{
        "version": "1", "description": null, "position": 1,
        "criteria": {
            "selector": "context", "selector_subtype": null, "comparer": "in",
            "values": [{"type": "user", "identifier": digest}],
        },
        "value": {"value": {"number": 7}},
    }]);
    let mut entry = payload(&[flag]);
    entry["identifier_hash"] = marker;

    let setup = Setup::new(HOUR);
    setup.cache.put(entry.to_string());
    let copy = copies(&setup.manager)[1].clone();

    assert_eq!(served(&setup.manager).await, 1);
    assert_eq!(served(&copy).await, 7);
    assert_eq!(setup.api.requests(), 0);
}

/// The TTL, and a moment before and after the end of the wait.
const WAITS: [(u64, u64, u64); 3] = [(HOUR, 29, 31), (10, 9, 11), (0, 29, 31)];

#[tokio::test]
async fn after_a_failed_first_load_nobody_asks_until_the_wait_is_over() {
    for (ttl, before, after) in WAITS {
        let setup = Setup::new(ttl);
        let early = copies(&setup.manager);
        setup.api.act(Act::Fail);
        assert_eq!(served(&early[0]).await, DEFAULT);
        setup.api.act(Act::Work);

        setup.clock.advance(seconds(before));
        for manager in early.iter().chain(&copies(&setup.manager)) {
            assert_eq!(served(manager).await, DEFAULT);
        }
        assert_eq!(setup.api.requests(), 1, "a TTL of {ttl}");

        setup.clock.advance(seconds(after - before));
        assert_eq!(served(&early[1]).await, 2);
        assert_eq!(setup.api.requests(), 2, "a TTL of {ttl}");
    }
}

#[tokio::test]
async fn after_a_failed_reload_the_old_rules_are_used_until_the_wait_is_over() {
    for (ttl, before, after) in WAITS {
        let setup = Setup::loaded(ttl).await;
        let copies = copies(&setup.manager);
        setup.clock.advance(seconds(ttl));
        setup.api.act(Act::Fail);
        assert_eq!(served(&copies[0]).await, 1);
        setup.api.act(Act::Work);

        setup.clock.advance(seconds(before));
        for manager in &copies {
            assert_eq!(served(manager).await, 1);
        }
        assert_eq!(setup.api.requests(), 2, "a TTL of {ttl}");

        setup.clock.advance(seconds(after - before));
        assert_eq!(served(&copies[1]).await, 3);
    }
}

#[tokio::test]
async fn a_load_that_works_clears_the_wait() {
    let setup = Setup::new(HOUR);
    setup.api.act(Act::Fail);
    assert_eq!(served(&setup.manager).await, DEFAULT);
    setup.api.act(Act::Work);

    setup.manager.refresh_rules().await.expect("refresh");

    // The full TTL, not what is left of the wait.
    setup.clock.advance(seconds(HOUR - 1));
    assert_eq!(served(&setup.manager).await, 2);
    setup.clock.advance(seconds(1));
    assert_eq!(served(&setup.manager).await, 3);
}

#[tokio::test]
async fn a_failed_refresh_keeps_the_rules_and_starts_the_wait_again() {
    for (ttl, before, after) in [(HOUR, 29, 31), (10, 9, 11)] {
        let setup = Setup::loaded(ttl).await;
        let copy = setup.manager.clone();
        setup.clock.advance(seconds(ttl / 2));
        setup.api.act(Act::Fail);

        let error = copy.refresh_rules().await.unwrap_err();
        assert_eq!(error.to_string(), "failed to fetch rules: outage 2");
        // Once more, so that the wait counts from the last one.
        setup.clock.advance(seconds(4));
        assert!(copy.refresh_rules().await.is_err());
        setup.api.act(Act::Work);

        setup.clock.advance(seconds(before));
        assert_eq!(served(&setup.manager).await, 1);
        assert_eq!(setup.api.requests(), 3);

        // The rules in the cache are the ones that the refresh was to replace, and they can
        // still be within their TTL.
        setup.clock.advance(seconds(after - before));
        assert_eq!(served(&setup.manager).await, 4);
    }
}

#[tokio::test]
async fn after_a_failed_refresh_the_cache_is_left_alone_until_the_api_answers() {
    let setup = Setup::loaded(HOUR).await;
    // Newer than the rules in memory, but older than the refresh.
    setup.clock.advance(seconds(5));
    setup.cache.put(entry(40, setup.now()));
    setup.clock.advance(seconds(5));
    setup.api.act(Act::Fail);
    assert!(setup.manager.refresh_rules().await.is_err());

    // The next load fails too, and the one after it still asks the API.
    for requests in 3..5 {
        setup.clock.advance(seconds(31));
        assert_eq!(served(&setup.manager).await, 1);
        assert_eq!(setup.api.requests(), requests);
    }

    setup.api.act(Act::Work);
    setup.clock.advance(seconds(31));
    assert_eq!(served(&setup.manager).await, 5);

    // From here on, newer rules that another process saved are used again.
    setup.clock.advance(seconds(HOUR));
    setup.cache.put(entry(50, setup.now()));
    assert_eq!(served(&setup.manager).await, 50);
    assert_eq!(setup.api.requests(), 5);
}

#[tokio::test]
async fn a_failed_first_refresh_starts_the_wait() {
    let setup = Setup::new(HOUR);
    setup.api.act(Act::Fail);
    assert!(setup.manager.refresh_rules().await.is_err());
    setup.api.act(Act::Work);

    setup.clock.advance(seconds(29));
    assert_eq!(served(&setup.manager).await, DEFAULT);
    setup.clock.advance(seconds(2));
    assert_eq!(served(&setup.manager).await, 2);
}

// ---- What is served without rules ----

#[tokio::test]
async fn all_serves_the_defaults_during_the_wait_and_never_next_to_rules() {
    let defaults = DefaultsCollection::new().set("b", 2).set("a", true);
    let keys = |flags: Vec<Flag>| -> Vec<String> {
        flags.iter().map(|flag| flag.key().to_owned()).collect()
    };

    let setup = Setup::new(HOUR);
    setup.api.act(Act::Fail);
    let manager = setup.manager.clone().with_defaults(defaults);
    for _ in 0..3 {
        assert_eq!(keys(manager.all().await.expect("all")), ["a", "b"]);
        assert_eq!(setup.manager.all().await.expect("all"), []);
    }
    assert_eq!(setup.api.requests(), 1);

    // Rules with no flags are rules.
    let mut empty = payload(&[]);
    empty[FETCHED_AT] = setup.now().into();
    setup.cache.put(empty.to_string());
    setup.clock.advance(seconds(31));
    assert_eq!(manager.all().await.expect("all"), []);
    assert_eq!(setup.api.requests(), 1);
}

#[tokio::test]
async fn a_flag_without_any_default_fails_with_the_load_error_as_long_as_there_are_no_rules() {
    let setup = Setup::new(HOUR);
    setup.api.act(Act::Fail);

    let message = async || {
        let error = setup.manager.single("missing", None::<bool>).await;
        match error.unwrap_err() {
            ZenmanageError::Evaluation(message) => message,
            other => panic!("another kind of error: {other:?}"),
        }
    };
    for _ in 0..3 {
        assert_eq!(
            message().await,
            "flag not found: missing (rules failed to load: failed to fetch rules: outage 1)"
        );
    }

    setup.api.act(Act::Work);
    setup.manager.refresh_rules().await.expect("refresh");
    assert_eq!(message().await, "flag not found: missing");
    // With rules, a failed load is not why the flag is missing.
    setup.api.act(Act::Fail);
    assert!(setup.manager.refresh_rules().await.is_err());
    assert_eq!(message().await, "flag not found: missing");
}

#[tokio::test]
async fn a_failed_load_is_logged_once() {
    for has_rules in [false, true] {
        for at_once in [false, true] {
            // The lines of earlier rounds are still there.
            let earlier = warnings().len();
            let setup = Setup::new(HOUR);
            if has_rules {
                assert_eq!(served(&setup.manager).await, 1);
                setup.clock.advance(seconds(HOUR));
            }
            let first = setup.api.requests();
            let expected = if has_rules { 1 } else { DEFAULT };
            let served_instead = if has_rules {
                "keeping the old rules"
            } else {
                "falling back to configured defaults"
            };

            setup.api.act(Act::Fail);
            for failed in 1..3 {
                if at_once {
                    setup.api.requests.hold();
                    let calls: Vec<_> = (0..12).map(|_| setup.spawn_served()).collect();
                    others_run().await;
                    setup.api.requests.open();
                    for call in calls {
                        assert_eq!(joined(call).await, expected);
                    }
                } else {
                    for _ in 0..3 {
                        assert_eq!(served(&setup.manager).await, expected);
                    }
                }

                let logged = warnings().split_off(earlier);
                assert_eq!(logged.len(), failed, "{logged:?}");
                assert_eq!(
                    logged[failed - 1],
                    format!(
                        "WARN: zenmanage: failed to load rules, {served_instead}: \
                         failed to fetch rules: outage {}",
                        first + failed
                    )
                );
                setup.clock.advance(seconds(31));
            }
        }
    }
}

// ---- Saved rules ----

#[tokio::test]
async fn saved_rules_serve_an_app_that_restarts_in_an_outage() {
    let directory = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(format!("target/test-restart-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    let files = || FileSystemCache::new(directory.join("rules"));
    let caches: [(SharedCache, bool); 3] = [
        (Arc::new(MemoryCache::new()), true),
        (Arc::new(files()), true),
        (Arc::new(NullCache::new()), false),
    ];

    for (cache, keeps) in caches {
        for later in [HOUR + 1, 29 * DAY] {
            let clock = Clock::held();
            let before = manager(&api(), cache.clone(), seconds(HOUR), &clock);
            before.refresh_rules().await.expect("refresh");
            clock.advance(seconds(later));

            // The API is asked first. What it answers would be the same number.
            let up = api();
            up.requests.arrived.send_replace(1);
            let down = api();
            down.act(Act::Fail);

            let restarted = manager(&down, cache.clone(), seconds(HOUR), &clock);
            for _ in 0..2 {
                assert_eq!(
                    served(&restarted).await,
                    if keeps { 1 } else { DEFAULT },
                    "{later} seconds later"
                );
            }
            assert_eq!(down.requests(), 1);

            let restarted = manager(&up, cache.clone(), seconds(HOUR), &clock);
            assert_eq!(served(&restarted).await, 2);
        }
    }

    let _ = std::fs::remove_dir_all(&directory);
}

#[tokio::test]
async fn an_entry_says_when_the_rules_were_asked_for() {
    let setup = Setup::new(HOUR);
    let asked_at = setup.now();
    setup.api.requests.hold();
    let call = setup.spawn_served();
    setup.api.requests.reached(1).await;
    setup.clock.advance(seconds(20));
    setup.api.requests.open();
    assert_eq!(joined(call).await, 1);

    let saved = setup.cache.saved().expect("an entry");
    assert_eq!(saved[FETCHED_AT], asked_at);

    // A new process uses them for the rest of the TTL.
    let next = setup.restarted();
    assert_eq!(served(&next.manager).await, 1);
    assert_eq!(next.api.requests(), 0);
    next.clock.advance(seconds(HOUR - 20));
    next.api.requests.arrived.send_replace(5);
    assert_eq!(served(&next.manager).await, 6);
}

#[tokio::test]
async fn an_entry_is_as_old_as_it_says() {
    let minute_ahead = Clock::held().now().unix_ms + 90_000;
    for (asked_at, is_new) in [
        (Value::Null, true),
        (json!(0), false),
        (json!("yesterday"), false),
        (json!(-5), false),
        (json!(u64::MAX), false),
        (json!(minute_ahead), false),
    ] {
        let setup = Setup::new(HOUR);
        setup.cache.put(entry(50, asked_at.clone()));
        let expected = if is_new { 50 } else { 1 };
        assert_eq!(served(&setup.manager).await, expected, "{asked_at}");
    }

    // Two servers can differ by a little.
    let setup = Setup::new(HOUR);
    setup.cache.put(entry(50, setup.now() + 20_000));
    assert_eq!(served(&setup.manager).await, 50);
}

#[tokio::test]
async fn a_slow_load_does_not_put_older_rules_back() {
    /// What another process saved during the load, by how long after the load asked.
    enum Other {
        After(u64),
        Before(u64),
        WithoutATime,
    }

    for (other, is_newer) in [
        (Other::After(5_000), true),
        (Other::Before(5_000), false),
        (Other::After(0), false),
        // Its clock was set back since.
        (Other::After(DAY * 1000), false),
        (Other::WithoutATime, false),
    ] {
        for refresh in [false, true] {
            let setup = Setup::new(HOUR);
            setup.clock.advance(seconds(DAY));
            setup.api.requests.hold();
            let call = if refresh {
                let refresh = setup.spawn_refresh();
                tokio::spawn(async move { refresh.await.unwrap().expect("refresh") })
            } else {
                let evaluation = setup.spawn_served();
                tokio::spawn(async move { assert!(evaluation.await.unwrap() > 0) })
            };
            setup.api.requests.reached(1).await;
            let asked_at = setup.now();
            setup.cache.put(match other {
                Other::After(ms) => entry(50, asked_at + ms),
                Other::Before(ms) => entry(50, asked_at - ms),
                Other::WithoutATime => payload(&[number_flag(50)]).to_string(),
            });
            setup.clock.advance(seconds(10));
            setup.api.requests.open();
            joined(call).await;

            let expected = if is_newer { 50 } else { 1 };
            assert_eq!(served(&setup.manager).await, expected);
            assert_eq!(setup.cache.saved_value(), Some(expected));
            assert_eq!(setup.api.requests(), 1);
            if is_newer {
                assert_eq!(setup.cache.sets.count(), 0);
                // For the rest of their own TTL: they are 5 seconds old.
                setup.clock.advance(seconds(HOUR - 6));
                assert_eq!(served(&setup.manager).await, 50);
                setup.clock.advance(seconds(2));
                assert_eq!(served(&setup.manager).await, 2);
            }
        }
    }
}

#[tokio::test]
async fn the_rules_being_replaced_are_not_newer_even_if_the_clock_was_set_back() {
    let setup = Setup::loaded(HOUR).await;
    // Within what two servers may differ by.
    setup.clock.change(|now| now.unix_ms -= 20_000);

    setup.manager.refresh_rules().await.expect("refresh");

    assert_eq!(served(&setup.manager).await, 2);
    assert_eq!(setup.cache.saved_value(), Some(2));
}

#[tokio::test]
async fn a_failed_load_uses_newer_rules_that_another_process_saved_meanwhile() {
    let setup = Setup::loaded(HOUR).await;
    setup.clock.advance(seconds(HOUR));
    setup.api.requests.hold();
    setup.api.act(Act::Fail);
    let call = setup.spawn_served();
    setup.api.requests.reached(2).await;
    setup.cache.put(entry(50, setup.now()));
    setup.api.requests.open();

    assert_eq!(joined(call).await, 50);
}

// ---- One load at a time ----

#[tokio::test]
async fn evaluations_share_the_first_load() {
    for act in [Act::Work, Act::Fail] {
        for ttl in [HOUR, 0] {
            let setup = Setup::new(ttl);
            setup.api.act(act);
            setup.api.requests.hold();
            let calls: Vec<_> = (0..12).map(|_| setup.spawn_served()).collect();
            others_run().await;
            assert!(calls.iter().all(|call| !call.is_finished()));
            setup.api.requests.open();

            for call in calls {
                let expected = if act == Act::Work { 1 } else { DEFAULT };
                assert_eq!(joined(call).await, expected);
            }
            assert_eq!(setup.api.requests(), 1);
        }
    }
}

#[tokio::test]
async fn during_a_reload_other_evaluations_get_the_old_rules_at_once() {
    for ttl in [HOUR, 0] {
        let setup = Setup::loaded(ttl).await;
        setup.clock.advance(seconds(ttl));
        setup.api.requests.hold();
        let reload = setup.spawn_served();
        setup.api.requests.reached(2).await;

        for manager in copies(&setup.manager) {
            assert_eq!(at_once(served(&manager)), 1);
        }
        assert!(!reload.is_finished());
        setup.api.requests.open();
        assert_eq!(joined(reload).await, 2);
        assert_eq!(setup.api.requests(), 2);
    }
}

#[tokio::test]
async fn evaluations_that_wait_do_not_wait_until_the_rules_are_saved() {
    let setup = Setup::new(HOUR);
    setup.cache.sets.hold();
    let first = setup.spawn_served();
    setup.cache.sets.reached(1).await;

    assert_eq!(at_once(served(&setup.manager)), 1);
    // The one that loads does, so that a short program saves them too.
    others_run().await;
    assert!(!first.is_finished());
    setup.cache.sets.open();
    assert_eq!(joined(first).await, 1);

    // The same for those that were waiting already.
    let setup = Setup::new(HOUR);
    setup.api.requests.hold();
    setup.cache.sets.hold();
    let first = setup.spawn_served();
    setup.api.requests.reached(1).await;
    let second = setup.spawn_served();
    others_run().await;
    setup.api.requests.open();
    assert_eq!(joined(second).await, 1);
    assert!(!first.is_finished());
    setup.cache.sets.open();
    assert_eq!(joined(first).await, 1);
}

#[tokio::test]
async fn a_refresh_during_a_load_makes_a_request_of_its_own() {
    for has_rules in [false, true] {
        for first_works in [false, true] {
            let setup = Setup::new(HOUR);
            if has_rules {
                assert_eq!(served(&setup.manager).await, 1);
                setup.clock.advance(seconds(HOUR));
            }
            let before = setup.api.requests();
            setup
                .api
                .act(if first_works { Act::Work } else { Act::Fail });
            setup.api.requests.hold();
            let load = setup.spawn_served();
            setup.api.requests.reached(before + 1).await;
            // Several that wait share one.
            let refreshes = [setup.spawn_refresh(), setup.spawn_refresh()];
            others_run().await;
            assert_eq!(setup.api.requests(), before + 1);

            setup.api.requests.release();
            setup.api.requests.reached(before + 2).await;
            setup.api.act(Act::Work);
            setup.api.requests.open();
            for refresh in refreshes {
                joined(refresh).await.expect("refresh");
            }
            joined(load).await;
            assert_eq!(served(&setup.manager).await, before as i32 + 2);
            assert_eq!(setup.api.requests(), before + 2);
        }
    }
}

#[tokio::test]
async fn refreshes_that_wait_for_another_share_the_next_request() {
    for works in [true, false] {
        let earlier = {
            capture_logs();
            warnings().len()
        };
        let setup = Setup::loaded(HOUR).await;
        setup.api.requests.hold();
        let first = setup.spawn_refresh();
        setup.api.requests.reached(2).await;
        let waiting: Vec<_> = (0..5).map(|_| setup.spawn_refresh()).collect();
        others_run().await;

        setup.api.requests.release();
        setup.api.requests.reached(3).await;
        joined(first).await.expect("the first refresh");
        setup.api.act(if works { Act::Work } else { Act::Fail });
        setup.api.requests.open();
        for refresh in waiting {
            match joined(refresh).await {
                Ok(()) => assert!(works),
                Err(error) => {
                    assert!(!works);
                    assert_eq!(error.to_string(), "failed to fetch rules: outage 3");
                }
            }
        }

        assert_eq!(setup.api.requests(), 3);
        assert_eq!(served(&setup.manager).await, if works { 3 } else { 2 });
        assert_eq!(warnings().len() - earlier, usize::from(!works));
    }
}

/// When a caller is dropped, an evaluation that waits can load before a refresh that waits does.
#[tokio::test]
async fn a_refresh_does_not_take_the_failure_of_an_evaluation_for_its_own() {
    for _ in 0..100 {
        let setup = Setup::new(HOUR);
        setup.api.requests.hold();
        let dropped = setup.spawn_served();
        setup.api.requests.reached(1).await;
        let refresh = setup.spawn_refresh();
        let evaluations: Vec<_> = (0..5).map(|_| setup.spawn_served()).collect();
        others_run().await;

        dropped.abort();
        setup.api.requests.reached(2).await;
        setup.api.act(Act::Fail);
        setup.api.requests.release();
        others_run().await;
        setup.api.act(Act::Work);
        setup.api.requests.open();

        let refreshed = joined(refresh).await;
        for evaluation in evaluations {
            joined(evaluation).await;
        }
        // Which of them loads is up to the runtime. The refresh fails only if it did.
        if refreshed.is_ok() {
            assert_eq!(setup.api.requests(), 3);
            assert_eq!(served(&setup.manager).await, 3);
            return;
        }
    }
    panic!("the refresh always failed");
}

// ---- Callers that are dropped ----

/// Where a load is when its caller is dropped.
#[derive(Clone, Copy, Debug)]
enum Stage {
    ReadingTheCache,
    AskingTheApi,
    ReadingTheCacheAfterAFailure,
    ReadingTheCacheBeforeSaving,
    Saving,
}

#[tokio::test]
async fn a_load_whose_caller_is_dropped_leaves_nothing_behind() {
    use Stage::*;

    for refresh in [false, true] {
        for stage in [
            ReadingTheCache,
            AskingTheApi,
            ReadingTheCacheAfterAFailure,
            ReadingTheCacheBeforeSaving,
            Saving,
        ] {
            let what = format!("{stage:?}, a refresh: {refresh}");
            let earlier = {
                capture_logs();
                warnings().len()
            };
            let setup = Setup::new(HOUR);
            let reads_before = usize::from(!refresh);
            // Hold the gate only when the load is about to reach it.
            setup.api.requests.hold();
            if !refresh {
                setup.cache.gets.hold();
            }
            let caller = if refresh {
                let refresh = setup.spawn_refresh();
                refresh.abort_handle()
            } else {
                setup.spawn_served().abort_handle()
            };
            if refresh {
                if matches!(stage, ReadingTheCache) {
                    continue;
                }
            } else {
                setup.cache.gets.reached(1).await;
            }
            let others: Vec<_> = (0..3).map(|_| setup.spawn_served()).collect();
            let other_refresh = setup.spawn_refresh();
            others_run().await;

            if !matches!(stage, ReadingTheCache) {
                if !refresh {
                    setup.cache.gets.release();
                }
                setup.api.requests.reached(1).await;
            }
            match stage {
                ReadingTheCache | AskingTheApi => {}
                ReadingTheCacheAfterAFailure | ReadingTheCacheBeforeSaving => {
                    if matches!(stage, ReadingTheCacheAfterAFailure) {
                        setup.api.act(Act::Fail);
                    }
                    setup.cache.gets.hold();
                    setup.api.requests.release();
                    setup.cache.gets.reached(reads_before + 1).await;
                }
                Saving => {
                    setup.cache.gets.is_held.store(false, Ordering::SeqCst);
                    setup.cache.sets.hold();
                    setup.api.requests.release();
                    setup.cache.sets.reached(1).await;
                }
            }
            let has_rules = matches!(stage, ReadingTheCacheBeforeSaving | Saving);
            let requests = setup.api.requests();

            caller.abort();
            setup.api.act(Act::Work);
            for gate in [&setup.cache.gets, &setup.cache.sets, &setup.api.requests] {
                gate.open();
            }

            // Whoever waits loads, whether it is a refresh or an evaluation.
            joined(other_refresh).await.expect(&what);
            for other in others {
                let version = joined(other).await;
                assert!(version >= 1, "{what}: {version}");
                if has_rules {
                    assert_eq!(version, 1, "{what}");
                }
            }
            // The refresh, and perhaps an evaluation before it.
            let new_requests = setup.api.requests() - requests;
            assert!((1..=2).contains(&new_requests), "{what}: {new_requests}");
            assert_eq!(warnings()[earlier..], [] as [String; 0], "{what}");
            let latest = served(&setup.manager).await;
            assert_eq!(latest as usize, setup.api.requests(), "{what}");
            assert_eq!(setup.cache.saved_value(), Some(latest), "{what}");
        }
    }
}

#[tokio::test]
async fn a_dropped_load_starts_no_wait_and_keeps_what_was_there() {
    for has_rules in [false, true] {
        let setup = Setup::new(HOUR);
        if has_rules {
            assert_eq!(served(&setup.manager).await, 1);
            setup.clock.advance(seconds(HOUR));
        }
        let before = setup.api.requests();
        setup.api.requests.hold();
        for dropped in 1..3 {
            let call = setup.spawn_served();
            setup.api.requests.reached(before + dropped).await;
            call.abort();
            assert!(call.await.unwrap_err().is_cancelled());
        }
        setup.api.requests.is_held.store(false, Ordering::SeqCst);

        assert_eq!(served(&setup.manager).await, before as i32 + 3);
    }
}

#[tokio::test]
async fn a_caller_dropped_while_the_rules_are_saved_does_not_lose_them() {
    for refresh in [false, true] {
        let setup = Setup::new(HOUR);
        setup.cache.sets.hold();
        let caller = if refresh {
            setup.spawn_refresh().abort_handle()
        } else {
            setup.spawn_served().abort_handle()
        };
        setup.cache.sets.reached(1).await;
        caller.abort();
        others_run().await;

        assert_eq!(at_once(served(&setup.manager)), 1);
        assert_eq!(setup.api.requests(), 1);
        setup.cache.sets.open();
        setup.manager.refresh_rules().await.expect("refresh");
        assert_eq!(setup.cache.saved_value(), Some(2));
    }
}

#[test]
fn a_load_that_ends_with_its_runtime_leaves_the_client_usable_in_another() {
    let setup = Setup::new(HOUR);
    let runtime = || {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("runtime")
    };
    let (first, second) = (runtime(), runtime());
    setup.api.requests.hold();
    {
        let _in_first = first.enter();
        drop(setup.spawn_served());
    }
    second.block_on(setup.api.requests.reached(1));
    let waiting = {
        let _in_second = second.enter();
        setup.spawn_served()
    };

    first.shutdown_timeout(seconds(5));
    second.block_on(async {
        setup.api.requests.reached(2).await;
        setup.api.requests.open();
        assert_eq!(joined(waiting).await, 2);
    });
}

// ---- Caches, clients and loggers that go wrong ----

#[tokio::test]
async fn a_client_that_panics_leaves_nobody_waiting() {
    for refresh in [false, true] {
        let setup = Setup::new(HOUR);
        setup.api.act(Act::Panic);
        setup.api.requests.hold();
        let panics = if refresh {
            let call = setup.spawn_refresh();
            tokio::spawn(async move { call.await.unwrap_err().is_panic() })
        } else {
            let call = setup.spawn_served();
            tokio::spawn(async move { call.await.unwrap_err().is_panic() })
        };
        setup.api.requests.reached(1).await;
        let (waiting, waiting_refresh) = (setup.spawn_served(), setup.spawn_refresh());
        others_run().await;

        setup.api.requests.release();
        assert!(joined(panics).await);
        setup.api.act(Act::Work);
        setup.api.requests.open();
        assert!(joined(waiting).await > 1);
        joined(waiting_refresh).await.expect("refresh");
    }
}

/// The clock of the runtime is paused, so the time limit of a call that never ends passes at once.
#[tokio::test(start_paused = true)]
async fn a_cache_that_goes_wrong_costs_neither_the_rules_nor_later_loads() {
    for get in [Act::Work, Act::Fail, Act::Panic, Act::Hang] {
        for set in [Act::Work, Act::Fail, Act::Panic, Act::Hang] {
            let earlier = {
                capture_logs();
                warnings().len()
            };
            let what = format!("get: {get:?}, set: {set:?}");
            let setup = Setup::new(HOUR);
            *setup.cache.get_acts.lock().unwrap() = get;
            *setup.cache.set_acts.lock().unwrap() = set;

            let started = tokio::time::Instant::now();
            assert_eq!(served(&setup.manager).await, 1, "{what}");
            let hangs = [get, set].iter().filter(|act| **act == Act::Hang).count();
            assert_eq!(started.elapsed().as_secs(), 10 * hangs as u64, "{what}");
            setup.manager.refresh_rules().await.expect(&what);
            setup.clock.advance(seconds(HOUR));
            assert_eq!(served(&setup.manager).await, 3, "{what}");

            // Once for each load that had trouble, whatever kind.
            let logged = warnings().split_off(earlier);
            let is_fine = [get, set] == [Act::Work, Act::Work];
            assert_eq!(logged.len(), if is_fine { 0 } else { 3 }, "{logged:?}");
            assert!(
                logged.iter().all(|line| line.contains("rules")),
                "{logged:?}"
            );

            setup.api.act(Act::Fail);
            setup.clock.advance(seconds(HOUR));
            assert_eq!(served(&setup.manager).await, 3, "{what}");
        }
    }
}

#[tokio::test]
async fn a_logger_that_panics_does_not_get_in_the_way() {
    let calls = Arc::new(AtomicUsize::new(0));
    on_log({
        let calls = calls.clone();
        move |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            panic!("the logger panicked, on purpose");
        }
    });

    let setup = Setup::new(HOUR);
    setup.api.act(Act::Fail);
    assert_eq!(served(&setup.manager).await, DEFAULT);
    assert!(setup.manager.refresh_rules().await.is_err());
    setup.api.act(Act::Work);
    *setup.cache.get_acts.lock().unwrap() = Act::Fail;
    setup.manager.refresh_rules().await.expect("refresh");
    assert_eq!(served(&setup.manager).await, 3);

    // A flag of an unknown type and a marker that can't be used are logged too.
    let mut unknown = number_flag(1);
    unknown["type"] = "hologram".into();
    let mut entry = payload(&[unknown, number_flag(50)]);
    entry["identifier_hash"] = json!({"algorithm": "rot13", "salt": "s"});
    let setup = Setup::new(HOUR);
    setup.cache.put(entry.to_string());
    assert_eq!(served(&setup.manager).await, 50);

    assert_eq!(calls.load(Ordering::SeqCst), 5);
}

#[tokio::test]
async fn a_logger_that_evaluates_gets_what_there_is() {
    let setup = Setup::new(HOUR);
    let seen = Arc::new(Mutex::new(Vec::new()));
    on_log({
        let (manager, seen) = (setup.manager.clone(), seen.clone());
        move |_| seen.lock().unwrap().push(at_once(served(&manager)))
    });

    // Once before there are rules, when the cache fails, and once for the failed load.
    *setup.cache.get_acts.lock().unwrap() = Act::Fail;
    setup.api.act(Act::Fail);
    assert_eq!(served(&setup.manager).await, DEFAULT);
    setup.api.act(Act::Work);
    setup.manager.refresh_rules().await.expect("refresh");

    assert_eq!(*seen.lock().unwrap(), [DEFAULT, DEFAULT, 2]);
}

/// An API client and cache that use the SDK as a part of the load.
#[derive(Default)]
struct Reentrant {
    manager: std::sync::OnceLock<FlagManager>,
    seen: Mutex<Vec<(i32, bool)>>,
    requests: AtomicUsize,
}

impl Reentrant {
    async fn evaluate_and_refresh(&self) {
        let manager = self.manager.get().expect("the manager");
        let value = served(manager).await;
        let refreshed = manager.refresh_rules().await;
        if let Err(error) = &refreshed {
            assert!(error.to_string().contains("rules are being loaded"));
        }
        self.seen.lock().unwrap().push((value, refreshed.is_ok()));
    }
}

#[async_trait]
impl RulesApiClient for Reentrant {
    async fn get_rules(&self) -> Result<RulesResponse> {
        self.evaluate_and_refresh().await;
        let number = self.requests.fetch_add(1, Ordering::SeqCst) + 1;
        Ok(serde_json::from_value(payload(&[number_flag(number)]))?)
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

struct ReentrantCache(Arc<Reentrant>);

impl CacheBackend for ReentrantCache {
    fn get<'a>(&'a self, _key: &'a str) -> CacheFuture<'a, Option<String>> {
        Box::pin(async move {
            self.0.evaluate_and_refresh().await;
            Ok(None)
        })
    }

    fn set<'a>(&'a self, _key: &'a str, _value: String, _ttl: Duration) -> CacheFuture<'a, ()> {
        Box::pin(async move {
            self.0.evaluate_and_refresh().await;
            Ok(())
        })
    }
}

#[tokio::test]
async fn a_cache_or_client_that_evaluates_or_refreshes_gets_what_there_is() {
    capture_logs();
    let double = Arc::new(Reentrant::default());
    let clock = Clock::held();
    let cache = Arc::new(ReentrantCache(double.clone()));
    let manager = FlagManager::with_clock(
        double.clone(),
        cache,
        RuleEngine,
        seconds(HOUR),
        clock.clone(),
    );
    double.manager.set(manager.clone()).ok().expect("set once");

    // Two reads of the cache, the request between them, and the write.
    let first = tokio::time::timeout(seconds(20), served(&manager)).await;
    assert_eq!(first.expect("the load waits for itself"), 1);
    let before = (DEFAULT, false);
    let after = (1, false);
    assert_eq!(*double.seen.lock().unwrap(), [before, before, after, after]);

    double.seen.lock().unwrap().clear();
    clock.advance(seconds(HOUR));
    assert_eq!(served(&manager).await, 2);
    let renewed = (2, false);
    assert_eq!(
        *double.seen.lock().unwrap(),
        [after, after, renewed, renewed]
    );

    // Afterwards it is a caller like any other.
    double.evaluate_and_refresh().await;
    assert_eq!(double.seen.lock().unwrap().last(), Some(&(2, true)));
}

#[test]
fn a_client_and_cache_that_need_no_runtime_still_work_without_one() {
    let clock = Clock::held();
    let api = api();
    let manager = manager(&api, Arc::new(MemoryCache::new()), seconds(HOUR), &clock);

    assert_eq!(at_once(served(&manager)), 1);
    at_once(manager.refresh_rules()).expect("refresh");
    api.act(Act::Fail);
    clock.advance(seconds(HOUR));
    assert_eq!(at_once(served(&manager)), 2);

    // Nor does a cache that has to wait, which then has no time limit.
    let setup = Setup::new(HOUR);
    setup.cache.gets.hold();
    let mut call = pin!(served(&setup.manager));
    let context = &mut TaskContext::from_waker(Waker::noop());
    assert_eq!(call.as_mut().poll(context), Poll::Pending);
    setup.cache.gets.open();
    assert_eq!(call.as_mut().poll(context), Poll::Ready(1));
}

// ---- Clocks and TTLs ----

#[tokio::test]
async fn rules_are_due_when_either_clock_says_so() {
    for wall in [false, true] {
        let setup = Setup::loaded(HOUR).await;
        let pass = |time: Duration| {
            setup.clock.change(|now| {
                if wall {
                    now.unix_ms += time.as_millis() as u64;
                } else {
                    now.monotonic += time;
                }
            });
        };

        pass(seconds(HOUR - 1));
        assert_eq!(served(&setup.manager).await, 1);
        pass(seconds(1));
        assert_eq!(served(&setup.manager).await, 2, "by the wall clock: {wall}");
    }
}

#[tokio::test]
async fn a_wall_clock_that_was_set_costs_one_load_at_most() {
    for (change, requests) in [(-(DAY as i64), 2), (DAY as i64, 2), (-20, 1), (20, 1)] {
        let setup = Setup::loaded(HOUR).await;
        setup
            .clock
            .change(|now| now.unix_ms = now.unix_ms.checked_add_signed(change * 1000).unwrap());

        for _ in 0..3 {
            assert_eq!(served(&setup.manager).await as usize, requests, "{change}");
        }
        assert_eq!(setup.api.requests(), requests, "{change}");
    }
}

#[tokio::test]
async fn with_a_ttl_of_zero_every_evaluation_reloads_while_that_works() {
    let setup = Setup::new(0);
    for request in 1..4 {
        assert_eq!(served(&setup.manager).await, request);
    }

    setup.api.act(Act::Fail);
    assert_eq!(served(&setup.manager).await, 3);
    setup.api.act(Act::Work);
    setup.clock.advance(seconds(29));
    assert_eq!(served(&setup.manager).await, 3);
    assert_eq!(setup.api.requests(), 4);
    setup.clock.advance(seconds(2));
    for request in 5..7 {
        assert_eq!(served(&setup.manager).await, request);
    }
}

#[tokio::test]
async fn a_ttl_of_less_than_a_millisecond_is_not_zero() {
    let setup = Setup::with_ttl(Duration::from_micros(500));
    setup.api.act(Act::Fail);
    for _ in 0..3 {
        assert_eq!(served(&setup.manager).await, DEFAULT);
    }
    assert_eq!(setup.api.requests(), 1);

    setup.clock.advance(Duration::from_micros(500));
    assert_eq!(served(&setup.manager).await, DEFAULT);
    assert_eq!(setup.api.requests(), 2);
}

#[tokio::test]
async fn very_large_ttls_do_not_overflow() {
    for ttl in [
        Duration::MAX,
        Duration::from_secs(u64::MAX),
        Duration::from_secs(u64::MAX / 1000),
        Duration::from_secs(i64::MAX as u64),
        Duration::from_millis(u64::MAX),
    ] {
        let setup = Setup::with_ttl(ttl);
        assert_eq!(served(&setup.manager).await, 1);
        setup.clock.advance(seconds(1000 * DAY));
        assert_eq!(served(&setup.manager).await, 1);
        assert_eq!(served(&setup.restarted().manager).await, 1);

        setup.api.act(Act::Fail);
        assert!(setup.manager.refresh_rules().await.is_err());
        setup.api.act(Act::Work);
        assert_eq!(served(&setup.manager).await, 1);
        setup.clock.advance(seconds(31));
        assert_eq!(served(&setup.manager).await, 3);
    }
}

#[test]
fn the_futures_can_be_sent_to_another_thread() {
    fn is_send<T: Send>(_: &T) {}
    let setup = Setup::new(HOUR);
    is_send(&setup.manager.single("flag", None::<bool>));
    is_send(&setup.manager.all());
    is_send(&setup.manager.refresh_rules());
}

// ---- Everything at once ----

/// How often each kind of event happened.
#[derive(Debug, Default)]
struct Events {
    failed_loads: AtomicUsize,
    failed_refreshes: AtomicUsize,
    refreshes: AtomicUsize,
    served_defaults: AtomicUsize,
    waited_for_the_first_load: AtomicUsize,
    served_during_a_reload: AtomicUsize,
    dropped: AtomicUsize,
}

impl Events {
    fn missing(&self) -> bool {
        [
            &self.failed_loads,
            &self.failed_refreshes,
            &self.refreshes,
            &self.served_defaults,
            &self.waited_for_the_first_load,
            &self.served_during_a_reload,
            &self.dropped,
        ]
        .iter()
        .any(|count| count.load(Ordering::SeqCst) < 5)
    }
}

fn count(event: &AtomicUsize) {
    event.fetch_add(1, Ordering::SeqCst);
}

/// Random enough, and nothing to depend on.
struct Random(u64);

impl Random {
    fn below(&mut self, limit: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % limit
    }
}

struct FlakyApi {
    events: Arc<Events>,
    random: Mutex<Random>,
    requests: AtomicUsize,
    running: AtomicUsize,
}

#[async_trait]
impl RulesApiClient for FlakyApi {
    async fn get_rules(&self) -> Result<RulesResponse> {
        struct Running<'a>(&'a AtomicUsize);
        impl Drop for Running<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
            }
        }

        let number = self.requests.fetch_add(1, Ordering::SeqCst) + 1;
        let others = self.running.fetch_add(1, Ordering::SeqCst);
        let _running = Running(&self.running);
        assert_eq!(others, 0, "two loads at a time");
        let (delay, fails) = {
            let mut random = self.random.lock().unwrap();
            (random.below(3), random.below(3) == 0)
        };
        tokio::time::sleep(Duration::from_millis(delay)).await;

        if fails {
            count(&self.events.failed_loads);
            return Err(ZenmanageError::Network("flaky".to_owned()));
        }
        Ok(serde_json::from_value(payload(&[number_flag(number)]))?)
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

/// One client from its start, with callers that evaluate, refresh and give up.
async fn stress_round(seed: u64, events: &Arc<Events>) {
    let api = Arc::new(FlakyApi {
        events: events.clone(),
        random: Mutex::new(Random(seed)),
        requests: AtomicUsize::new(0),
        running: AtomicUsize::new(0),
    });
    let clock = Clock::held();
    let cache = Arc::new(MemoryCache::new());
    let manager =
        FlagManager::with_clock(api.clone(), cache, RuleEngine, seconds(20), clock.clone());
    // The newest rules that any call was served.
    let newest = Arc::new(AtomicUsize::new(0));

    let mut callers = tokio::task::JoinSet::new();
    for caller in 0..12 {
        let (api, manager, newest) = (api.clone(), manager.clone(), newest.clone());
        let (events, clock) = (events.clone(), clock.clone());
        callers.spawn(async move {
            let mut random = Random(seed * 100 + caller + 1);
            for _ in 0..25 {
                let known = newest.load(Ordering::SeqCst);
                let is_loading = api.running.load(Ordering::SeqCst) > 0;
                // Most of the time nobody refreshes, or the rules would never be due.
                if random.below(40) == 0 {
                    let requests = api.requests.load(Ordering::SeqCst);
                    match manager.refresh_rules().await {
                        Ok(()) => {
                            count(&events.refreshes);
                            let version = served(&manager).await as usize;
                            assert!(version > requests, "a refresh gave rules from before it");
                            newest.fetch_max(version, Ordering::SeqCst);
                        }
                        Err(_) => count(&events.failed_refreshes),
                    }
                    continue;
                }

                let limit = Duration::from_micros(200 + random.below(20_000));
                let Ok(version) = tokio::time::timeout(limit, served(&manager)).await else {
                    count(&events.dropped);
                    continue;
                };
                if version == DEFAULT {
                    assert_eq!(known, 0, "the defaults, though there were rules");
                    count(&events.served_defaults);
                } else {
                    let version = version as usize;
                    assert!(version >= known, "{version} is older than {known}");
                    newest.fetch_max(version, Ordering::SeqCst);
                    if is_loading && known == 0 {
                        count(&events.waited_for_the_first_load);
                    } else if is_loading && version == known {
                        count(&events.served_during_a_reload);
                    }
                }
                if random.below(4) == 0 {
                    clock.advance(seconds(random.below(15)));
                }
                tokio::time::sleep(Duration::from_micros(random.below(500))).await;
            }
        });
    }

    let all = tokio::time::timeout(seconds(30), callers.join_all()).await;
    all.expect("a call never returned");

    // Nothing is left running, and a refresh works as soon as the API does.
    let mut attempts = 0;
    while manager.refresh_rules().await.is_err() {
        attempts += 1;
        assert!(attempts < 100, "refreshes keep failing");
    }
    let requests = api.requests.load(Ordering::SeqCst);
    assert_eq!(served(&manager).await as usize, requests);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn many_callers_at_once_while_the_api_fails_at_random() {
    let events = Arc::new(Events::default());
    let started = std::time::Instant::now();
    // At least this many, and on until everything happened, which it does early on.
    for round in 1.. {
        stress_round(round, &events).await;
        if round >= 30 && !events.missing() || started.elapsed() > seconds(8) {
            break;
        }
    }

    assert!(!events.missing(), "{events:?}");
}
