//! Tracing to stderr and to `<data>/logs/mp-desktop.log`, beside the daemon's
//! own log. `MP_DESKTOP_LOG` sets the level (`error` to `trace`, default
//! `info`); `mp-client`'s `log` records are bridged in by the subscriber. A
//! panic is logged too, since the app's stderr is usually nowhere.

use std::fs::File;
use std::sync::{Arc, Once};

use tracing::level_filters::LevelFilter;
use tracing_subscriber::fmt::format::{DefaultFields, Format};
use tracing_subscriber::fmt::writer::MakeWriterExt;
use tracing_subscriber::fmt::SubscriberBuilder;

use crate::paths::Paths;

pub const LOG_ENV: &str = "MP_DESKTOP_LOG";

fn level() -> LevelFilter {
    std::env::var(LOG_ENV)
        .ok()
        .and_then(|v| v.trim().parse::<LevelFilter>().ok())
        .unwrap_or(LevelFilter::INFO)
}

/// The subscriber's format, before its writer is chosen.
fn subscriber() -> SubscriberBuilder<DefaultFields, Format, LevelFilter> {
    tracing_subscriber::fmt()
        .with_max_level(level())
        .with_ansi(false)
        .with_target(false)
}

/// Install the global subscriber and the panic hook; a second call is a no-op.
pub fn init(paths: &Paths) {
    let file = mp_core::config::create_private_dir_all(&paths.logs_dir)
        .and_then(|_| {
            File::options()
                .create(true)
                .append(true)
                .open(&paths.desktop_log)
        })
        .map(Arc::new);
    let builder = subscriber();
    let installed = match file {
        Ok(file) => builder.with_writer(std::io::stderr.and(file)).try_init(),
        Err(e) => {
            eprintln!(
                "mp-desktop: cannot write {}: {e}; logging to stderr only",
                paths.desktop_log.display()
            );
            builder.with_writer(std::io::stderr).try_init()
        }
    };
    if let Err(e) = installed {
        eprintln!("mp-desktop: tracing was already set up: {e}");
    }
    log_panics();
}

/// Log every panic, with its thread, place and message, before the default
/// hook prints it. An app started from the Finder has its stderr on
/// /dev/null, so without this line a panic the app survives leaves no trace,
/// and one that ends it (a panic in a frame that cannot unwind aborts) leaves
/// only a macOS crash report, unsymbolicated since the binary is stripped.
/// Installed once however often it is called.
fn log_panics() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let next = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let thread = std::thread::current();
            let message = info
                .payload_as_str()
                .unwrap_or("(a payload that is not text)");
            let place = info
                .location()
                .map_or_else(|| "an unknown place".to_string(), ToString::to_string);
            tracing::error!(
                "[panic] thread '{}' panicked at {place}: {message}",
                thread.name().unwrap_or("<unnamed>")
            );
            next(info);
        }));
    });
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::sync::{Arc, Mutex};

    use tracing_subscriber::fmt::MakeWriter;

    #[derive(Clone, Default)]
    struct Buffer(Arc<Mutex<Vec<u8>>>);

    impl Write for Buffer {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> MakeWriter<'a> for Buffer {
        type Writer = Buffer;

        fn make_writer(&'a self) -> Buffer {
            self.clone()
        }
    }

    #[test]
    fn a_panic_reaches_the_log_with_its_message_and_place() {
        super::log_panics();
        super::log_panics();
        let buffer = Buffer::default();
        let subscriber = super::subscriber().with_writer(buffer.clone()).finish();
        let line = line!() + 2;
        let caught = tracing::subscriber::with_default(subscriber, || {
            std::panic::catch_unwind(|| panic!("the draft is gone: {}", 7))
        });
        assert!(caught.is_err());
        let log = String::from_utf8(buffer.0.lock().unwrap().clone()).unwrap();
        assert_eq!(
            log.lines().count(),
            1,
            "one line however often the hook is installed: {log}"
        );
        assert!(log.contains("ERROR [panic] thread '"), "{log}");
        assert!(log.contains(&format!("src/logging.rs:{line}:")), "{log}");
        assert!(log.contains("the draft is gone: 7"), "{log}");
    }
}
