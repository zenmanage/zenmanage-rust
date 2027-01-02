use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// How far ahead a saved time may be, and how far back the wall clock may go, before it is
/// taken to have been set.
pub(super) const CLOCK_TOLERANCE: Duration = Duration::from_secs(30);

/// One moment by both clocks.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Moment {
    /// Can't be set, but can stand still while the machine sleeps.
    pub(crate) monotonic: Instant,
    /// Milliseconds since the Unix epoch, which other processes can compare with theirs.
    pub(crate) unix_ms: u64,
}

/// Tells the time. Tests can hold it.
#[derive(Clone, Debug, Default)]
pub(crate) struct Clock {
    #[cfg(test)]
    held: Option<std::sync::Arc<std::sync::Mutex<Moment>>>,
}

impl Clock {
    pub(crate) fn now(&self) -> Moment {
        #[cfg(test)]
        if let Some(held) = &self.held {
            return *held.lock().unwrap();
        }

        Moment {
            monotonic: Instant::now(),
            unix_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(millis)
                .unwrap_or_default(),
        }
    }

    /// A clock that moves only when the test changes it.
    #[cfg(test)]
    pub(crate) fn held() -> Self {
        let now = Self::default().now();
        Self {
            held: Some(std::sync::Arc::new(std::sync::Mutex::new(now))),
        }
    }

    #[cfg(test)]
    pub(crate) fn change(&self, change: impl FnOnce(&mut Moment)) {
        change(&mut self.held.as_ref().expect("a held clock").lock().unwrap());
    }

    /// Lets `time` pass on both clocks.
    #[cfg(test)]
    pub(crate) fn advance(&self, time: Duration) {
        self.change(|now| {
            now.monotonic += time;
            now.unix_ms += millis(time);
        });
    }
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// When evaluations should load the rules. They should as soon as either clock says so: the
/// monotonic one can stand still while a machine sleeps, and the wall clock can be set. Both
/// times are taken anew with each load, so a clock that was set costs one load at most.
#[derive(Clone, Copy, Debug)]
pub(super) struct Due {
    /// `None` when it is too far away for the clock, so it never comes.
    monotonic: Option<Instant>,
    unix_ms: Option<u64>,
    /// Before this, the wall clock was set back.
    earliest_unix_ms: u64,
}

impl Due {
    pub(super) fn after(time: Duration, now: Moment) -> Self {
        Self {
            monotonic: now.monotonic.checked_add(time),
            // Rounded up, or less than a millisecond would be no time at all.
            unix_ms: u64::try_from(time.as_nanos().div_ceil(1_000_000))
                .ok()
                .and_then(|time| now.unix_ms.checked_add(time)),
            earliest_unix_ms: now.unix_ms.saturating_sub(millis(CLOCK_TOLERANCE)),
        }
    }

    pub(super) fn has_come(&self, now: Moment) -> bool {
        self.monotonic.is_some_and(|due| now.monotonic >= due)
            || self
                .unix_ms
                .is_some_and(|due| now.unix_ms >= due || now.unix_ms < self.earliest_unix_ms)
    }
}
