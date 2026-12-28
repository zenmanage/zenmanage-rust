//! Keeps what the SDK logs. A process has one logger, so every test shares it.

use std::{
    cell::RefCell,
    sync::{Mutex, Once},
    thread::{self, ThreadId},
};

struct CaptureLogger(Mutex<Vec<(ThreadId, String)>>);

static LOGGER: CaptureLogger = CaptureLogger(Mutex::new(Vec::new()));

type Hook = Box<dyn FnMut(&str)>;

thread_local! {
    static HOOK: RefCell<Option<Hook>> = const { RefCell::new(None) };
}

impl log::Log for CaptureLogger {
    fn enabled(&self, _metadata: &log::Metadata) -> bool {
        true
    }

    fn log(&self, record: &log::Record) {
        let line = format!("{}: {}", record.level(), record.args());
        self.0
            .lock()
            .unwrap()
            .push((thread::current().id(), line.clone()));

        // Taken out while it runs, so that it can cause another entry.
        if let Some(mut hook) = HOOK.with_borrow_mut(Option::take) {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| hook(&line)));
            HOOK.set(Some(hook));
            if let Err(panic) = result {
                std::panic::resume_unwind(panic);
            }
        }
    }

    fn flush(&self) {}
}

pub(super) fn capture_logs() {
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        log::set_logger(&LOGGER).expect("no other test installs a logger");
        log::set_max_level(log::LevelFilter::Debug);
    });
}

/// Calls `hook` with each line logged on this thread from now on.
pub(super) fn on_log(hook: impl FnMut(&str) + 'static) {
    capture_logs();
    HOOK.set(Some(Box::new(hook)));
}

/// The lines logged since [`capture_logs`] that hold `text`. Other tests log at the same time,
/// so `text` must be something only the calling test logs.
pub(super) fn logged(text: &str) -> Vec<String> {
    lines(|_, line| line.contains(text))
}

/// The warnings and errors logged on this thread. A test has a thread of its own, and with it
/// everything that runs in a single-threaded runtime.
pub(super) fn warnings() -> Vec<String> {
    let here = thread::current().id();
    lines(|thread, line| thread == here && (line.starts_with("WARN") || line.starts_with("ERROR")))
}

fn lines(matches: impl Fn(ThreadId, &str) -> bool) -> Vec<String> {
    let lines = LOGGER.0.lock().unwrap();
    lines
        .iter()
        .filter(|(thread, line)| matches(*thread, line))
        .map(|(_, line)| line.clone())
        .collect()
}
