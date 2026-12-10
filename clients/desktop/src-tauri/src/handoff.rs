//! Handing the notes to the coding agent (PERSO-315): the commands that read
//! `[agent]` and start it.
//!
//! A hand-off is the frontend's: it asks `note.export` for the batch prompt,
//! starts the agent on it here, and calls `note.handoff` with the exported
//! ids once the start succeeded, so a note is never marked handed off for an
//! agent that did not start.
//!
//! # The settings
//!
//! The daemon does not serve `[agent]`: `config.get` answers the keys the
//! Settings view shows, and starting the agent is a client's work. So this
//! layer reads it as the TUI does, with `mp_core::config::load_global_config`,
//! from the file the daemon reads: the app and the daemon share
//! `mp_core::config::config_dir`, and the connector refuses a daemon serving
//! another one. It is read again at every hand-off, so an edited `[agent]`
//! needs no restart. Fixture mode reads the built-in defaults.
//!
//! # The send
//!
//! Unless `[agent] open_in` is `desktop-panel`, `clipboard` or `paseo`, the
//! hand-off is the TUI's (PERSO-428): [`agent_send`] gives the batch to the
//! pi in the hc terminal `email` through `mp_core::agent_send`, typed in
//! when it is free, queued or steered when it works, or a new one started
//! in a new tab of the first Herdr app space on this machine, detached where
//! the app does not run. A harness other than pi, or no `hc` on the login
//! shell's `PATH`, answers `not_routable`, and the frontend starts the
//! panel instead.
//!
//! # The start
//!
//! The prompt is written to `<data>/notes/batch-<date>-<millis>.md`, in a
//! directory private to the user ([`agent::batch_dir`]), where the batch
//! files older than a week are pruned as the TUI prunes its own
//! (`mp_core::agent_batch::write_batch`), `{batch}` and
//! `{date}` are replaced in every word of the command, and its program is
//! located as the embedded editor's is: on the login shell's `PATH`, then in
//! the probe directories. The panel's session is a terminal session
//! ([`crate::terminal`]) on a PTY, in `cwd` with `~` expanded, with the
//! editor's environment. `paseo` runs `paseo run --background` and answers
//! what it printed. In fixture mode nothing starts: the command is journaled
//! as the editor's is.

use std::path::{Path, PathBuf};

use mp_core::agent_send;
use mp_core::config::AgentConfig;
use tauri::ipc::{Channel, InvokeResponseBody};
use tauri::State;

use crate::agent::{self, AgentSendOutcome, AgentSettings};
use crate::editor::EditorSource;
use crate::error::GuiError;
use crate::session::SessionHandle;
use crate::terminal::{self, Draft, Launch, Scheme, TerminalStarted, Terminals};

fn setup(message: String) -> GuiError {
    GuiError::Setup { message }
}

fn task_failed(e: impl std::fmt::Display) -> GuiError {
    GuiError::internal(format!("the command task failed: {e}"))
}

/// The settings in force: the built-in ones in fixture mode, else
/// `config.toml`'s.
fn load_settings(fixture: bool) -> Result<AgentSettings, GuiError> {
    let config = if fixture {
        AgentConfig::default()
    } else {
        mp_core::config::load_global_config()
            .map_err(|e| setup(format!("The [agent] settings did not load: {e:#}")))?
            .agent
            .for_client(mp_core::config::AgentClient::Desktop)
    };
    let home = std::env::var_os("HOME").map(PathBuf::from);
    agent::settings(&config, home.as_deref())
        .map_err(|why| setup(format!("{why}; fix [agent] in config.toml.")))
}

/// Write `text` to a fresh batch file under `<data_dir>/notes`, answering its
/// path, and prune the week-old ones (`mp_core::agent_batch::write_batch`).
fn write_batch(data_dir: &Path, text: &str, date: &str) -> Result<String, GuiError> {
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or_default();
    let path = mp_core::agent_batch::write_batch(
        &agent::batch_dir(data_dir),
        &agent::batch_stamp(date, millis),
        text,
    )
    .map_err(GuiError::internal)?;
    Ok(path.to_string_lossy().into_owned())
}

/// The login shell's `PATH` and the directories a program is looked up in.
struct LoginPath {
    path: String,
    dirs: Vec<String>,
}

impl LoginPath {
    fn new() -> Self {
        let path = terminal::login_env().path.clone();
        let home = std::env::var("HOME").ok();
        let dirs = terminal::search_dirs(&path, home.as_deref());
        LoginPath { path, dirs }
    }

    fn find(&self, program: &str) -> Option<String> {
        terminal::find(program, &self.dirs, &|p: &Path| p.is_file())
    }

    /// Run `argv` to its end under the login `PATH`, its output captured:
    /// `Err((missing, why))`, `missing` when the program is not installed.
    fn run_to_end(&self, argv: &[String]) -> Result<String, (bool, String)> {
        let program = self.find(&argv[0]).ok_or_else(|| {
            (
                true,
                format!("{} is not on the login shell's PATH", argv[0]),
            )
        })?;
        let out = std::process::Command::new(&program)
            .args(&argv[1..])
            .env("PATH", &self.path)
            .env_remove(agent_send::HC_TERMINAL_ID)
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|e| {
                (
                    e.kind() == std::io::ErrorKind::NotFound,
                    format!("{}: {e}", argv[0]),
                )
            })?;
        if !out.status.success() {
            let why = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err((
                false,
                format!("{} exited with {}: {why}", argv[0], out.status),
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }
}

/// `hc` on the login shell's `PATH`, which the app's own environment lacks;
/// one found nowhere is an `Err` of kind `NotFound`, so the send answers
/// not routable.
impl agent_send::Hc for LoginPath {
    fn run(&mut self, args: &[String]) -> std::io::Result<agent_send::HcOutput> {
        let program = self.find("hc").ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "hc is not on the login shell's PATH",
            )
        })?;
        let out = std::process::Command::new(program)
            .args(args)
            .env("PATH", &self.path)
            .env_remove(agent_send::HC_TERMINAL_ID)
            .stdin(std::process::Stdio::null())
            .output()?;
        Ok(agent_send::HcOutput {
            code: out.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        })
    }
}

/// Open the new agent's pane, `pane` (`hc run` in the foreground): a new tab
/// of the first Herdr app space on this machine, else, where the app does not
/// run or shows no local space, the detached terminal `background` starts.
fn open_agent(
    login: &LoginPath,
    cwd: &Path,
    pane: &[String],
    background: &[String],
) -> Result<(), String> {
    let ls = ["herdr-app", "ls"].map(str::to_string);
    let space = match login.run_to_end(&ls) {
        Ok(answer) => agent::local_space(&answer),
        Err((missing, why)) if agent::no_app_here(missing, &why) => None,
        Err((_, why)) => return Err(why),
    };
    let argv = match space {
        Some(space) => agent::tab_new_argv(&space, agent_send::AGENT_TERMINAL, cwd, pane),
        None => {
            let mut hc = vec!["hc".to_string()];
            hc.extend(background.iter().cloned());
            hc
        }
    };
    tracing::info!("[agent] {argv:?}");
    login.run_to_end(&argv).map(|_| ()).map_err(|(_, why)| why)
}

/// `argv` with its program located on the login shell's `PATH` or in the
/// probe directories; `fixture` keeps a program found nowhere bare.
fn located(mut argv: Vec<String>, fixture: bool) -> Result<Vec<String>, GuiError> {
    let home = std::env::var("HOME").ok();
    let dirs = terminal::search_dirs(&terminal::login_env().path, home.as_deref());
    match terminal::find(&argv[0], &dirs, &|p: &Path| p.is_file()) {
        Some(at) => argv[0] = at,
        None if fixture => {}
        None => {
            return Err(setup(format!(
                "`{}` from [agent] was not found on the login shell's PATH; \
                 set its full path in [agent.commands] of config.toml.",
                argv[0]
            )))
        }
    }
    Ok(argv)
}

/// The directory the agent starts in, which must exist.
fn checked_cwd(cwd: &str, fixture: bool) -> Result<PathBuf, GuiError> {
    let dir = PathBuf::from(cwd);
    if !fixture && !dir.is_dir() {
        return Err(setup(format!(
            "The agent's directory {cwd} does not exist; create it or set [agent] cwd in config.toml."
        )));
    }
    Ok(dir)
}

/// The data directory the batch goes to: the fixture's own in fixture mode.
fn data_dir(daemon: &SessionHandle) -> PathBuf {
    match daemon.fixture() {
        Some(f) => f.root(),
        None => crate::paths::data_dir(),
    }
}

/// The agent `[agent]` names and where it opens.
#[tauri::command(rename_all = "snake_case")]
pub async fn agent_settings(daemon: State<'_, SessionHandle>) -> Result<AgentSettings, GuiError> {
    let fixture = daemon.fixture().is_some();
    tauri::async_runtime::spawn_blocking(move || load_settings(fixture))
        .await
        .map_err(task_failed)?
}

/// Start the agent on `text`, the batch prompt, in a terminal session of
/// `cols` by `rows` in the app's palette `theme`; `date` is today, as the
/// webview names it. Output and the exit come on `output`, as an editor's.
#[tauri::command(rename_all = "snake_case")]
#[allow(clippy::too_many_arguments)]
pub async fn agent_spawn(
    daemon: State<'_, SessionHandle>,
    terminals: State<'_, Terminals>,
    text: String,
    date: String,
    cols: u16,
    rows: u16,
    theme: String,
    output: Channel<InvokeResponseBody>,
) -> Result<TerminalStarted, GuiError> {
    let scheme = Scheme::parse(&theme)?;
    let fixture = daemon.fixture();
    let data = data_dir(&daemon);
    let terminals = terminals.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let date = agent::checked_date(&date)
            .map_err(GuiError::protocol)?
            .to_string();
        let settings = load_settings(fixture.is_some())?;
        let cwd = checked_cwd(&settings.cwd, fixture.is_some())?;
        let batch = write_batch(&data, &text, &date)?;
        let argv = located(
            agent::substitute(&settings.command, &batch, &date),
            fixture.is_some(),
        )?;
        let login = terminal::login_env();
        let mut env = vec![
            ("PATH".to_string(), login.path.clone()),
            ("TERM".to_string(), "xterm-256color".to_string()),
            ("COLORTERM".to_string(), "truecolor".to_string()),
            (terminal::THEME_ENV.to_string(), scheme.name().to_string()),
        ];
        if !terminal::LOCALE_VARS
            .iter()
            .any(|v| std::env::var_os(v).is_some())
        {
            let lang = login
                .lang
                .clone()
                .unwrap_or_else(|| terminal::DEFAULT_LANG.to_string());
            env.push(("LANG".to_string(), lang));
        }
        let launch = Launch {
            argv,
            cwd,
            env,
            source: EditorSource::Agent,
        };
        // The session table names what a session runs on: here the batch.
        let on = Draft {
            account: String::new(),
            id: settings.name,
            path: batch,
        };
        terminals.start(fixture.as_deref(), on, launch, cols, rows, output)
    })
    .await
    .map_err(task_failed)?
}

/// Give `text`, the batch prompt, to the agent in the hc terminal `email`,
/// as the TUI and `mp notes send` do (`mp_core::agent_send`): typed into the
/// running pi, or a new one started in a new Herdr app tab, or detached
/// where no app runs here. Answers what happened; `not_routable` (not pi, or
/// no `hc`) writes nothing and leaves the start to the frontend's panel.
#[tauri::command(rename_all = "snake_case")]
pub async fn agent_send(
    daemon: State<'_, SessionHandle>,
    text: String,
    date: String,
) -> Result<AgentSendOutcome, GuiError> {
    let fixture = daemon.fixture();
    let data = data_dir(&daemon);
    tauri::async_runtime::spawn_blocking(move || {
        let date = agent::checked_date(&date)
            .map_err(GuiError::protocol)?
            .to_string();
        let settings = load_settings(fixture.is_some())?;
        let cwd = checked_cwd(&settings.cwd, fixture.is_some())?;
        if let Some(fixture) = fixture {
            let batch = write_batch(&data, &text, &date)?;
            tracing::info!("[agent] fixture: would send {batch} to the agent");
            fixture.record_editor(&batch, settings.command);
            return Ok(AgentSendOutcome::Started);
        }
        if !agent_send::routable(&settings.command) {
            return Ok(AgentSendOutcome::NotRoutable);
        }
        let batch = PathBuf::from(write_batch(&data, &text, &date)?);
        let login = LoginPath::new();
        let background = agent_send::start_args(
            agent_send::AGENT_TERMINAL,
            &cwd,
            &agent_send::agent_argv(&settings.command, &batch, &date),
            None,
        );
        let mut open = |pane: &[String]| open_agent(&login, &cwd, pane, &background);
        let request = agent_send::Request {
            terminal: agent_send::AGENT_TERMINAL,
            command: &settings.command,
            batch: &batch,
            date: &date,
            cwd: &cwd,
            placement: agent_send::Placement::Pane(&mut open),
        };
        let outcome = agent_send::send(&mut LoginPath::new(), request)
            .map_err(|e| setup(format!("The notes did not reach the agent: {e}.")))?;
        if outcome == agent_send::Outcome::NotRoutable {
            let _ = std::fs::remove_file(&batch);
        }
        tracing::info!("[agent] send: {outcome:?}");
        Ok(outcome.into())
    })
    .await
    .map_err(task_failed)?
}

/// Start the agent on `text` with a detached `paseo run`, and answer what
/// paseo printed: the agent it created.
#[tauri::command(rename_all = "snake_case")]
pub async fn agent_paseo(
    daemon: State<'_, SessionHandle>,
    text: String,
    date: String,
) -> Result<String, GuiError> {
    let fixture = daemon.fixture();
    let data = data_dir(&daemon);
    tauri::async_runtime::spawn_blocking(move || {
        let date = agent::checked_date(&date)
            .map_err(GuiError::protocol)?
            .to_string();
        let settings = load_settings(fixture.is_some())?;
        checked_cwd(&settings.cwd, fixture.is_some())?;
        let batch = write_batch(&data, &text, &date)?;
        let argv = located(
            agent::paseo_argv(&settings.name, &settings.cwd, &batch, &date),
            fixture.is_some(),
        )?;
        if let Some(fixture) = fixture {
            tracing::info!("[agent] fixture: would run {argv:?}");
            fixture.record_editor(&batch, argv);
            return Ok("fixture".to_string());
        }
        tracing::info!("[agent] {argv:?}");
        let out = std::process::Command::new(&argv[0])
            .args(&argv[1..])
            .env("PATH", &terminal::login_env().path)
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|e| setup(format!("paseo did not start: {e}.")))?;
        if !out.status.success() {
            let why = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(setup(format!("paseo run failed ({}): {why}", out.status)));
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    })
    .await
    .map_err(task_failed)?
}
