//! The warnings the library logged in this test binary, captured by one
//! logger installed on first use: `log` takes one logger per process, so
//! every unit test that checks a warning reads it here and tells its own
//! apart by its target and by a name of its own in the text.

use std::sync::{Mutex, OnceLock};

struct Capture(Mutex<Vec<(String, String)>>);

impl log::Log for Capture {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.level() <= log::Level::Warn
    }

    fn log(&self, record: &log::Record<'_>) {
        if self.enabled(record.metadata()) {
            self.0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push((
                    record.target().to_string(),
                    format!("{} {}", record.level(), record.args()),
                ));
        }
    }

    fn flush(&self) {}
}

/// Every warning and error logged so far under a target that starts with
/// `target`, as `"<LEVEL> <message>"`. The first call installs the logger,
/// so a test calls it once before the code whose warnings it checks.
pub(crate) fn warnings(target: &str) -> Vec<String> {
    static CAPTURE: OnceLock<&'static Capture> = OnceLock::new();
    let capture = CAPTURE.get_or_init(|| {
        let capture: &'static Capture = Box::leak(Box::new(Capture(Mutex::new(Vec::new()))));
        log::set_logger(capture).expect("no other logger in the test binary");
        log::set_max_level(log::LevelFilter::Warn);
        capture
    });
    capture
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .filter(|(of, _)| of.starts_with(target))
        .map(|(_, line)| line.clone())
        .collect()
}
