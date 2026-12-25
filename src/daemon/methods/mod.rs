//! The read-only method family: `account.list`, `mailbox.list` and the
//! `message.*` read slice (P2-U11, P4-U4).
//!
//! These are the first domain methods the daemon serves, and they are reads
//! only. Both go through the same store path the CLI takes
//! ([`crate::store::read`]) and neither takes an [`crate::engine_lock::EngineLock`]:
//! the daemon does not become an account's engine before Phase 5, so a running
//! TUI or `mp sync` keeps the lock while the daemon answers listings beside it.
//!
//! Both are [`Query`](super::dispatch::MethodKind::Query) methods on the
//! [`Dispatcher`](super::dispatch::Dispatcher) the daemon builds at startup
//! (P3a-U2): they read, they change nothing, and their outcomes carry neither a
//! revision nor an affected resource. [`register`] is the single place that
//! says which methods this build serves; the handshake derives its capability
//! list from the same table, so a method cannot be served without being
//! advertised.
//!
//! Neither method reads [`DaemonState`](super::server::DaemonState): they take
//! the configured accounts, which is all the state a Phase 2 read needs, and
//! holding an `Arc` of that list is what keeps the dispatcher out of a cycle
//! with the state that owns it.

pub mod account;
pub mod calendar;
pub mod config;
pub mod config_probe;
pub mod contact;
pub mod diagnostic;
pub mod draft;
#[cfg(test)]
mod draft_home_tests;
pub mod freebusy;
pub mod hook;
pub mod mailbox;
pub(crate) mod markup_cache;
pub mod message;
pub mod message_body;
pub mod message_eml;
pub mod message_server;
pub mod message_window;
pub mod note;
pub mod reminder;
pub mod send;
pub mod sender;
pub mod signature;
pub mod state;
pub mod sync;

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};

use serde_json::Value;

use mp_protocol::RpcError;

use super::config::ConfigStore;
use super::dispatch::Dispatcher;
use super::handles::HandleTable;
use super::operations::{
    fake_operations, OperationCancelMethod, OperationRegistry, OperationStatusMethod, TestOperation,
};
use super::server::RuntimeTable;
use super::state::{fake_ready_delay, CanonicalState};
use super::watch::DraftWatch;

/// JSON-RPC's own "invalid params".
const INVALID_PARAMS: i32 = -32602;
/// JSON-RPC's own "internal error".
const INTERNAL_ERROR: i32 = -32603;

/// Everything the registered methods share with the state that owns them.
///
/// One argument rather than seven, because [`register`]'s list is the daemon's
/// whole set of long-lived tables and it grows by one every time a family
/// needs another: [`DaemonState`](super::server::DaemonState) builds them,
/// hands them over, and keeps its own `Arc` on each.
pub struct Shared {
    /// The live configuration every method resolves accounts against.
    pub config: Arc<ConfigStore>,
    /// The account runtimes.
    pub runtimes: Arc<RuntimeTable>,
    /// The one canonical state, whose revisions stamp every event.
    pub canonical: Arc<CanonicalState>,
    /// Every long-running operation this daemon has started.
    pub operations: Arc<OperationRegistry>,
    /// The draft and signature watcher.
    pub watch: Arc<DraftWatch>,
    /// Every live materialised handle.
    pub handles: Arc<HandleTable>,
    /// Every undo-send hold this daemon is carrying.
    pub holds: Arc<super::hold::HoldScheduler>,
    /// The health checks, the log reader and the bundle writer (P6-U8).
    pub diagnostics: Arc<super::diagnostics::Diagnostics>,
    /// The server copies of messages downloaded lately (PERSO-155).
    pub copies: Arc<super::server_copies::ServerCopies>,
    /// The calendar reminders (PERSO-255).
    pub reminders: Arc<super::reminders::Reminders>,
}

/// Register every domain method this build serves.
///
/// The single place that says which methods exist: the handshake derives its
/// capability list from the same table, so a method cannot be served without
/// being advertised. `test.operation` is the one exception a build can add, and
/// only behind
/// [`FAKE_OPERATIONS_ENV`](super::operations::FAKE_OPERATIONS_ENV).
pub fn register(dispatcher: &mut Dispatcher, shared: Shared) {
    let Shared {
        config,
        runtimes,
        canonical,
        operations,
        watch,
        handles,
        holds,
        diagnostics,
        copies,
        reminders,
    } = shared;
    dispatcher.register(Arc::new(account::AccountList {
        config: Arc::clone(&config),
    }));
    dispatcher.register(Arc::new(account::AccountCredentialsMethod {
        config: Arc::clone(&config),
    }));
    dispatcher.register(Arc::new(mailbox::MailboxList {
        config: Arc::clone(&config),
    }));
    dispatcher.register(Arc::new(mailbox::MailboxListServer {
        config: Arc::clone(&config),
    }));
    message::register_reads(
        dispatcher,
        Arc::clone(&config),
        Arc::clone(&copies),
        Arc::clone(&canonical),
    );
    message_window::register(dispatcher, Arc::clone(&config), Arc::clone(&canonical));
    message::register_stream(dispatcher, Arc::clone(&config), Arc::clone(&operations));
    message::register_invites(dispatcher, Arc::clone(&config));
    message::register_mutations(
        dispatcher,
        Arc::clone(&config),
        Arc::clone(&canonical),
        Arc::clone(&runtimes),
    );
    message::register_handles(
        dispatcher,
        Arc::clone(&config),
        Arc::clone(&handles),
        Arc::clone(&copies),
    );
    message_eml::register(
        dispatcher,
        Arc::clone(&config),
        handles,
        Arc::clone(&copies),
    );
    message_server::register(
        dispatcher,
        Arc::clone(&config),
        Arc::clone(&canonical),
        Arc::clone(&operations),
    );
    self::sync::register(
        dispatcher,
        Arc::clone(&config),
        Arc::clone(&runtimes),
        Arc::clone(&canonical),
        Arc::clone(&operations),
    );
    self::draft::register(
        dispatcher,
        Arc::clone(&config),
        Arc::clone(&watch),
        Arc::clone(&canonical),
        Arc::clone(&copies),
        Arc::clone(&runtimes),
    );
    self::send::register(
        dispatcher,
        Arc::clone(&config),
        Arc::clone(&canonical),
        Arc::clone(&operations),
        Arc::clone(&holds),
        Arc::clone(&runtimes),
    );
    self::contact::register(
        dispatcher,
        Arc::clone(&config),
        Arc::clone(&operations),
        Arc::clone(&canonical),
    );
    self::calendar::register(
        dispatcher,
        Arc::clone(&config),
        Arc::clone(&operations),
        Arc::clone(&canonical),
    );
    self::freebusy::register(dispatcher, Arc::clone(&config), Arc::clone(&operations));
    self::reminder::register(
        dispatcher,
        Arc::clone(&config),
        Arc::clone(&canonical),
        reminders,
    );
    self::hook::register(dispatcher, Arc::clone(&config), Arc::clone(&operations));
    self::signature::register(dispatcher, Arc::clone(&config), Arc::clone(&canonical));
    self::sender::register(
        dispatcher,
        Arc::clone(&config),
        Arc::clone(&canonical),
        Arc::clone(&runtimes),
    );
    self::note::register(dispatcher, Arc::clone(&config), Arc::clone(&canonical));
    self::diagnostic::register(
        dispatcher,
        Arc::clone(&config),
        Arc::clone(&operations),
        Arc::clone(&diagnostics),
    );
    self::config::register(
        dispatcher,
        Arc::new(self::config::ConfigFamily {
            store: config,
            runtimes,
            canonical: Arc::clone(&canonical),
            watch,
            operations: Arc::clone(&operations),
            diagnostics,
            copies,
        }),
    );
    dispatcher.register(Arc::new(self::state::StateBootstrap::new(
        Arc::clone(&canonical),
        fake_ready_delay(),
    )));
    dispatcher.register(Arc::new(OperationStatusMethod {
        registry: Arc::clone(&operations),
    }));
    dispatcher.register(Arc::new(OperationCancelMethod {
        registry: Arc::clone(&operations),
        canonical,
        holds,
    }));
    if fake_operations() {
        dispatcher.register(Arc::new(TestOperation {
            registry: operations,
        }));
    }
}

/// The requests running now that a client may repeat, one lock per id.
static REQUESTS: LazyLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
    LazyLock::new(Mutex::default);

/// The lock of the request `id`, dropping those nobody holds: a repeat that
/// comes while the first still waits for its server looks for what the first
/// did only once that one has settled.
fn request_lock(id: &str) -> Arc<tokio::sync::Mutex<()>> {
    let mut locks = REQUESTS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    locks.retain(|_, lock| Arc::strong_count(lock) > 1);
    Arc::clone(locks.entry(id.to_string()).or_default())
}

/// A required string parameter, or `-32602` naming it.
fn string_param(params: &Value, name: &str) -> Result<String, RpcError> {
    params
        .get(name)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| invalid_params(format!("{name} is a required string parameter")))
}

/// Refuse a call carrying a parameter the method does not take.
///
/// The admin slice needs this on every method: `contact.rebuild`,
/// `diagnostic.store_gc` and `config.cutover` all have an `--all-accounts`
/// form on the command line whose loop stays in the client, and a method that
/// quietly ignored an `all_accounts` it was sent would let that loop drift into
/// the daemon one release later.
fn only_params(method: &str, params: &Value, allowed: &[&str]) -> Result<(), RpcError> {
    let Some(object) = params.as_object() else {
        return Ok(());
    };
    match object.keys().find(|key| !allowed.contains(&key.as_str())) {
        Some(unexpected) => Err(invalid_params(format!(
            "{method} has no {unexpected} parameter; it takes {}",
            allowed.join(", ")
        ))),
        None => Ok(()),
    }
}

/// `-32602`, with a message the caller can act on.
fn invalid_params(message: impl Into<String>) -> RpcError {
    RpcError {
        code: INVALID_PARAMS,
        message: message.into(),
        data: None,
    }
}

/// `-32603`: the daemon failed at something that is nobody's fault but its own.
fn internal(message: impl Into<String>) -> RpcError {
    RpcError {
        code: INTERNAL_ERROR,
        message: message.into(),
        data: None,
    }
}

/// `-32603` naming the account whose server could not be reached (P4-U10).
///
/// Not `-32005` and not `-32006`: the account is configured, so either would
/// contradict what `account.list` says about it. Not `-32602` either: the
/// caller's parameters were right and the server or its credentials were not.
/// The message is the error verbatim, because it is the sentence the user has
/// always read and has to act on.
fn server_error(account: &str, error: &anyhow::Error) -> RpcError {
    RpcError {
        code: INTERNAL_ERROR,
        message: format!("{error}"),
        data: Some(serde_json::json!({"account": account})),
    }
}

/// The store of `name` for a request that only reads it, on a connection of
/// the account's read pool while its runtime is up; a store that cannot be
/// read, a pool that stayed busy past its wait among the reasons, is
/// [`server_error`]'s `-32603` with `{account}`.
fn read_store(name: &str) -> Result<crate::store::pool::Reader, RpcError> {
    crate::store::pool::read_store(&crate::config::store_path(name))
        .map_err(|e| server_error(name, &e))
}

/// Run `read`, a read of milliseconds of SQLite or more (a list, a search,
/// `mailbox.list`, a stream's pages), on tokio's blocking pool and await its
/// answer, so the work does not hold a runtime worker every other connection
/// shares. The hop costs about 60 µs, a third of a one-message read, so a read
/// of a fraction of a millisecond runs inline: a borrow that finds its pool
/// busy hands the runtime worker on in [`crate::store::pool`]'s checkout
/// before it waits, wherever it runs.
///
/// `read` resolves its own paths on the worker. A test's override of the data
/// root is thread-local (`docs/lessons-learned.md`, "The data-root override
/// is thread-local"), so a unit test build carries the calling thread's onto
/// the worker for the read's run; the daemon has none to carry.
async fn read_off_thread<T: Send + 'static>(
    method: &str,
    read: impl FnOnce() -> Result<T, RpcError> + Send + 'static,
) -> Result<T, RpcError> {
    #[cfg(test)]
    let read = {
        let root = crate::config::test_env::data_dir();
        move || {
            let _root = root.map(crate::config::test_env::DataDirOverride::set);
            read()
        }
    };
    tokio::task::spawn_blocking(read)
        .await
        .map_err(|e| internal(format!("the {method} worker did not finish: {e}")))?
}

/// The secrets backend, which the daemon opens at startup once a configuration
/// loaded ([`crate::daemon::config::open_secrets_backend`]); opened again here
/// for a daemon that had none to select one from, or whose open failed, as
/// `config.set_password` and the mutation slice do. The opener is idempotent.
fn open_secrets(account: &str, kind: crate::secrets::SecretsBackendKind) -> Result<(), RpcError> {
    crate::secrets::init(kind).map_err(|e| server_error(account, &anyhow::anyhow!("{e}")))
}

/// What the count tests of the reads share: `alice`'s store in a data
/// directory of its own, read through a pool of one connection as the
/// account's runtime reads it, and the opens and prepares of a read's run
/// once it is warm.
#[cfg(test)]
pub(crate) mod pooled {
    use crate::config::test_env::TestDataDir;
    use crate::reconcile::tests::{fixture_in, Fixture};
    use crate::store::pool::ReadPool;

    /// Dropped in field order: the store and the pool close before the data
    /// directory goes.
    pub(crate) struct Pooled {
        pub(crate) fx: Fixture,
        _pool: ReadPool,
        _data: TestDataDir,
    }

    /// `alice` with one plain message in `inbox`, her store served by a pool.
    pub(crate) fn alice() -> Pooled {
        crate::store::counters::arm();
        let data = TestDataDir::new();
        let fx = fixture_in(&crate::config::account_dir("alice"));
        fx.ingest_plain("inbox", 1, "Receipt");
        let pool = ReadPool::open(&crate::config::store_path("alice"), 1).unwrap();
        Pooled {
            fx,
            _pool: pool,
            _data: data,
        }
    }

    /// A pool of one connection over `path` that is checked out and waits
    /// 20 ms for it: registered last, it is the one every read of the store
    /// borrows from, and each such read fails as the daemon's would once its
    /// pool stayed busy past its wait.
    pub(crate) struct Busy {
        _held: crate::store::pool::PooledRead,
        _pool: ReadPool,
    }

    pub(crate) fn busy(path: &std::path::Path) -> Busy {
        busy_for(path, std::time::Duration::from_millis(20))
    }

    /// [`busy`], its pool waiting `wait` for a connection.
    pub(crate) fn busy_for(path: &std::path::Path, wait: std::time::Duration) -> Busy {
        let pool = ReadPool::open_with_wait(path, 1, wait).unwrap();
        let held = pool.try_get().unwrap();
        Busy {
            _held: held,
            _pool: pool,
        }
    }

    /// `alice`'s store with an INBOX and a `\Archive` folder the server
    /// names `Archives`, which the configured mailboxes alone would call
    /// `archive`.
    pub(crate) fn list_archives(store: &crate::store::Store) {
        use crate::catalogue::{listing, Catalogue, ListedFolder};
        listing::replace(
            store,
            "alice",
            &[
                ListedFolder::named("INBOX"),
                ListedFolder::named("Archives").with_attributes(&["\\Archive"]),
            ],
        )
        .unwrap();
        let alice = crate::config::AccountConfig {
            name: "alice".to_string(),
            ..Default::default()
        };
        let catalogue = Catalogue::from_store(store, &alice);
        assert_eq!(catalogue.server_for_key("archive"), "Archives");
        assert_eq!(
            Catalogue::resolve(&alice, &[]).server_for_key("archive"),
            "archive",
            "the configured mailboxes alone guess another folder"
        );
    }

    /// Drive the request `call` makes on the one worker of a multi-thread
    /// runtime, the daemon's flavour, while `alice`'s pool stays busy for
    /// 300 ms, beside a task on that worker that sleeps 20 ms: whether that
    /// task finished before the request answered, and the answer. A request
    /// that waits for the pool holding the worker starves the task until it
    /// has answered; one whose wait hands the worker's tasks on first
    /// ([`crate::blocking::in_place`]), or that waits on the blocking pool,
    /// lets it run.
    ///
    /// The flag is read in the request's own task as soon as the call
    /// returns, before that task yields: read anywhere else, the worker a
    /// held wait just freed could run the sleeper first.
    ///
    /// The runtime's threads resolve paths under `alice`'s data directory, as
    /// the test's own thread does, so a read the request hands to the
    /// blocking pool finds her store and its pool.
    pub(crate) fn while_busy<T, F>(call: impl FnOnce() -> F + Send + 'static) -> (bool, T)
    where
        F: std::future::Future<Output = T> + Send + 'static,
        T: Send + 'static,
    {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;
        use std::time::Duration;
        let _alice = alice();
        let _busy = busy_for(
            &crate::config::store_path("alice"),
            Duration::from_millis(300),
        );
        let root = crate::config::mailypoppins_data_dir();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .on_thread_start(move || {
                std::mem::forget(crate::config::test_env::DataDirOverride::set(&root));
            })
            .build()
            .unwrap();
        runtime.block_on(async move {
            tokio::spawn(async move {
                let ran = Arc::new(AtomicBool::new(false));
                let flag = Arc::clone(&ran);
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    flag.store(true, Ordering::SeqCst);
                });
                let answer = call().await;
                (ran.load(Ordering::SeqCst), answer)
            })
            .await
            .expect("the request's task finished")
        })
    }

    /// A live configuration of `accounts` for a method under test.
    pub(crate) fn config(
        accounts: Vec<crate::config::AccountConfig>,
    ) -> std::sync::Arc<super::ConfigStore> {
        std::sync::Arc::new(super::ConfigStore::new(
            std::path::PathBuf::from("/c/config.toml"),
            super::super::config::ConfigState::Ok,
            crate::config::GlobalConfig {
                accounts,
                ..Default::default()
            },
            false,
        ))
    }

    /// An empty canonical state for a method under test.
    pub(crate) fn canonical() -> std::sync::Arc<super::CanonicalState> {
        std::sync::Arc::new(super::CanonicalState::new(
            crate::daemon::state::InstanceId::new("test"),
            Vec::new(),
        ))
    }

    /// The connection of an in-process call, with no socket behind it.
    pub(crate) fn ctx() -> super::super::dispatch::ClientCtx {
        super::super::dispatch::ClientCtx {
            connection_id: 1,
            kind: super::super::dispatch::ClientKind::Gui,
            protocol: 1,
            capabilities: Vec::new(),
            rows: None,
        }
    }

    /// The store opens and statement prepares on this thread of `read`'s
    /// second run, the first having warmed the pool's statement cache.
    pub(crate) fn second_run<T>(mut read: impl FnMut() -> T) -> (u64, u64) {
        read();
        let (opens, prepares) = crate::store::counters::on_this_thread();
        read();
        let (opens_after, prepares_after) = crate::store::counters::on_this_thread();
        (opens_after - opens, prepares_after - prepares)
    }
}
