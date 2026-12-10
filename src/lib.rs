// The engine-free shared modules live in `mp-core` since #0126 (P5-U10a) and
// are re-exported here under the paths they had when they were files in this
// crate, so that `crate::config::…` / `mailypoppins::parse::…` keep resolving
// everywhere: the CLI, the daemon, the TUI and the integration tests.
pub use mp_core::{
    app_state, calendar, calendar_freebusy, calendar_model, calendar_write, config, notify, oauth2,
    parse, search, secrets, signatures, sync_health, timing, types, windows_zones,
};

pub mod agenda;
pub mod blocking;
pub mod calendar_backend;
pub mod calendar_cmd;
pub mod calendar_sync;
pub mod calendar_view;
pub mod catalogue;
pub mod config_cmd;
pub mod contacts;
pub mod contacts_cmd;
pub mod cutover;
pub mod draft;
pub mod draft_cmd;
pub mod draft_mirror;
pub mod dump;
pub mod engine_lock;
pub mod graph;
pub mod graph_ops;
pub mod imap_client;
pub mod ingest;
pub mod invite;
pub mod login_gate;
pub mod mutations;
pub mod notes_sync;
pub mod ops;
pub mod outbox;
pub mod pending_ops;
pub mod read_cmd;
pub mod reconcile;
pub mod selector;
pub mod send;
pub mod server_search;
pub mod store;
pub mod sync;
pub mod voice_snapshot;
/// The terminal client, a crate of its own since #0126 (P5-U10f) and
/// re-exported here under the path it had as a module, so `crate::tui::…` and
/// `mailypoppins::tui::…` resolve unchanged in the binary and in the tests.
pub use mp_tui as tui;
pub mod daemon;

/// The TUI tests that are the root crate's own: the sessionless store-backed
/// oracles and every test that compares a served answer against one (#0126,
/// P5-U10e).
///
/// They live here rather than under `src/tui/` because each of them reaches
/// something `clients/tui` may not link - the store, the ingest path, the
/// daemon's own dispatcher - and the crate move is what they are clearing the
/// way for.
#[cfg(test)]
mod tui_tests;

/// The counting gate the unit tests hold a hooked future at, the one
/// `tests/support/gate.rs` gives the integration tests (PERSO-222).
#[cfg(test)]
#[path = "../tests/support/gate.rs"]
pub(crate) mod gate;

/// The warnings logged in the unit-test binary, behind its one logger.
#[cfg(test)]
pub(crate) mod test_log;

/// A localhost port that refuses every connect while its guard lives, the
/// one `tests/support/closed_port.rs` gives the integration tests (PERSO-342).
#[cfg(test)]
#[path = "../tests/support/closed_port.rs"]
pub(crate) mod closed_port;

#[cfg(test)]
mod directory_sandbox_tests {
    use std::path::PathBuf;

    /// A blocking thread carries none of a test's thread-local path
    /// overrides, and still resolves the data and config directories outside
    /// the real home, into the test process's sandbox (PERSO-369).
    #[tokio::test]
    async fn a_blocking_thread_resolves_no_directory_under_the_real_home() {
        let home = PathBuf::from(std::env::var("HOME").expect("HOME"));
        let (data, config) = tokio::task::spawn_blocking(|| {
            (
                crate::config::mailypoppins_data_dir(),
                crate::config::config_dir(),
            )
        })
        .await
        .expect("the blocking task");
        assert!(
            !data.starts_with(&home),
            "data dir {} is under the real home {}",
            data.display(),
            home.display()
        );
        assert!(
            !config.starts_with(&home),
            "config dir {} is under the real home {}",
            config.display(),
            home.display()
        );
    }
}

#[cfg(test)]
mod closed_port_tests {
    use crate::closed_port::ClosedPort;
    use std::io::ErrorKind;

    /// The port refuses a connect at once, and a bind of it is refused while
    /// the guard lives. The bind here is without `SO_REUSEADDR`: macOS lets
    /// an explicit bind with it through, as `std`'s listener sets it, but
    /// still never hands the port to a bind of port 0, the only way a fake
    /// gets its port (measured on macOS 27 by holding every other ephemeral
    /// port, with and without the option).
    #[test]
    fn a_closed_port_refuses_and_is_never_handed_out() {
        let closed = ClosedPort::bind();
        let refused =
            std::net::TcpStream::connect_timeout(&closed.addr(), std::time::Duration::from_secs(2))
                .expect_err("refused");
        assert_eq!(refused.kind(), ErrorKind::ConnectionRefused);
        let socket = tokio::net::TcpSocket::new_v4().expect("a TCP socket");
        let taken = socket.bind(closed.addr()).expect_err("in use");
        assert_eq!(taken.kind(), ErrorKind::AddrInUse);
    }
}
