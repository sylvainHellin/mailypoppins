//! The coding agent the notes are handed to (PERSO-315): what `[agent]`
//! names, and the words a hand-off starts it with. The commands that start
//! it are [`crate::handoff`]'s.
//!
//! `[agent]` of `config.toml` names the command (`harness`, among the
//! built-in `pi` and `claude` and `[agent.commands]`), where it opens
//! (`open_in`) and the directory it starts in (`cwd`), `[agent.desktop]`
//! setting them apart for the app. Every place the TUI opens a terminal in
//! sends through hc here, as the TUI does ([`AgentRoute::Send`],
//! `mp_core::agent_send`, PERSO-428): to the agent running in the hc terminal
//! `email`, or one started in a new tab of the Herdr app on this machine
//! ([`local_space`], [`tab_new_argv`]), else in the background.
//! `desktop-panel` opens the agent in the panel beside the reader
//! ([`AgentRoute::Panel`]), as does a send hc cannot route; `clipboard`
//! copies the batch prompt and starts nothing, and `paseo` is a detached
//! `paseo run`.

use std::path::{Path, PathBuf};

use mp_core::agent_send::Outcome;
use mp_core::config::{AgentConfig, AgentOpenIn};
use serde::Serialize;

/// Where the desktop app opens the agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
#[serde(rename_all = "snake_case")]
pub enum AgentRoute {
    /// Through hc to the running agent, or a new one (`agent_send`).
    Send,
    /// The terminal panel beside the reader.
    Panel,
    /// No agent: the batch prompt is copied.
    Clipboard,
    /// A detached `paseo run`.
    Paseo,
}

/// Where `open_in` opens the agent in the desktop app: every place the TUI
/// opens a terminal in sends through hc, named one by one so a new
/// `open_in` value is a compile error until it is placed.
pub fn route(open_in: AgentOpenIn) -> AgentRoute {
    match open_in {
        AgentOpenIn::Clipboard => AgentRoute::Clipboard,
        AgentOpenIn::Paseo => AgentRoute::Paseo,
        AgentOpenIn::DesktopPanel => AgentRoute::Panel,
        AgentOpenIn::Auto
        | AgentOpenIn::HerdrApp
        | AgentOpenIn::Herdr
        | AgentOpenIn::Tmux
        | AgentOpenIn::Wezterm
        | AgentOpenIn::Terminal => AgentRoute::Send,
    }
}

/// What a send through hc did, as the webview words it (PERSO-428).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
#[serde(rename_all = "snake_case")]
pub enum AgentSendOutcome {
    /// The agent was free: the line went in as a new message.
    Sent,
    /// The agent was working: the line waits for the end of its turn.
    Queued,
    /// The agent was working: the line went into its current turn.
    Steered,
    /// No agent ran: one started on the batch.
    Started,
    /// Not pi, or no hc here: the webview opens the panel instead.
    NotRoutable,
}

impl From<Outcome> for AgentSendOutcome {
    fn from(outcome: Outcome) -> Self {
        match outcome {
            Outcome::Sent => AgentSendOutcome::Sent,
            Outcome::Queued => AgentSendOutcome::Queued,
            Outcome::Steered => AgentSendOutcome::Steered,
            Outcome::Started => AgentSendOutcome::Started,
            Outcome::NotRoutable => AgentSendOutcome::NotRoutable,
        }
    }
}

/// The first Herdr app space on this machine in `herdr-app ls`'s JSON
/// answer: one with no `machine`, or an empty one; `None` when every space
/// shows an ssh machine or the answer does not read.
pub fn local_space(ls_json: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(ls_json.trim()).ok()?;
    value["spaces"]
        .as_array()?
        .iter()
        .find(|space| space["machine"].as_str().is_none_or(str::is_empty))
        .and_then(|space| space["id"].as_str())
        .map(str::to_string)
}

/// `herdr-app do tab.new`: a new, focused tab named `name` of app space
/// `space`, running `argv` (`mp_core::agent_send::pane_argv`) in `cwd`.
pub fn tab_new_argv(space: &str, name: &str, cwd: &Path, argv: &[String]) -> Vec<String> {
    let args = serde_json::json!({
        "space": space,
        "name": name,
        "folder": cwd.display().to_string(),
        "argv": argv,
        "focus": true,
    });
    vec![
        "herdr-app".to_string(),
        "do".to_string(),
        "tab.new".to_string(),
        args.to_string(),
    ]
}

/// Whether a failed `herdr-app` call means this machine has no app: the
/// program is `missing`, or no app window runs.
pub fn no_app_here(missing: bool, message: &str) -> bool {
    missing || message.contains("no Herdr window")
}

/// The agent a hand-off starts, as `[agent]` names it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
pub struct AgentSettings {
    pub route: AgentRoute,
    pub name: String,
    pub command: Vec<String>,
    pub cwd: String,
}

/// The settings `config` names: its route, its default command, not yet
/// substituted, and its directory with `~` read as `home`; the sentence of
/// a default that names no command.
pub fn settings(config: &AgentConfig, home: Option<&Path>) -> Result<AgentSettings, String> {
    let command = config.default_command().ok_or_else(|| {
        format!(
            "[agent] harness names `{}`, which is neither built in nor in [agent.commands]",
            config.harness
        )
    })?;
    if command
        .first()
        .is_none_or(|program| program.trim().is_empty())
    {
        return Err(format!(
            "the agent command `{}` names no program",
            config.harness
        ));
    }
    Ok(AgentSettings {
        route: route(config.open_in),
        name: config.harness.clone(),
        command,
        cwd: mp_core::draft::expand_home(&config.cwd, home)
            .to_string_lossy()
            .into_owned(),
    })
}

/// `command` with `{batch}` and `{date}` replaced in every word.
pub fn substitute(command: &[String], batch: &str, date: &str) -> Vec<String> {
    command
        .iter()
        .map(|word| word.replace("{batch}", batch).replace("{date}", date))
        .collect()
}

/// `date` when it is a `YYYY-MM-DD` date, as the webview names today.
pub fn checked_date(date: &str) -> Result<&str, String> {
    let digits = |s: &str, n: usize| s.len() == n && s.bytes().all(|b| b.is_ascii_digit());
    let mut parts = date.split('-');
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(y), Some(m), Some(d), None) if digits(y, 4) && digits(m, 2) && digits(d, 2) => {
            Ok(date)
        }
        _ => Err(format!("`{date}` is not a date of the form 2026-11-16")),
    }
}

/// The directory the batch files go to: `<data>/notes`, where
/// `mp_core::agent_batch::write_batch` writes and prunes them as the TUI's.
pub fn batch_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("notes")
}

/// A batch's stamp, `<date>-<millis>`: its file is `batch-<stamp>.md`.
pub fn batch_stamp(date: &str, millis: u128) -> String {
    format!("{date}-{millis}")
}

/// `paseo run`, detached, on the batch, the agent's name as its provider.
pub fn paseo_argv(name: &str, cwd: &str, batch: &str, date: &str) -> Vec<String> {
    vec![
        "paseo".to_string(),
        "run".to_string(),
        "--background".to_string(),
        "--provider".to_string(),
        name.to_string(),
        "--title".to_string(),
        format!("mail notes {date}"),
        "--cwd".to_string(),
        cwd.to_string(),
        format!("Work through the notes in {batch}."),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every place the TUI opens a terminal in sends through hc (PERSO-428);
    /// `desktop-panel` opens the panel, `clipboard` and `paseo` their own way.
    #[test]
    fn the_desktop_sends_through_hc_but_to_its_panel_clipboard_and_paseo() {
        for (open_in, expected) in [
            (AgentOpenIn::Auto, AgentRoute::Send),
            (AgentOpenIn::HerdrApp, AgentRoute::Send),
            (AgentOpenIn::Herdr, AgentRoute::Send),
            (AgentOpenIn::Tmux, AgentRoute::Send),
            (AgentOpenIn::Wezterm, AgentRoute::Send),
            (AgentOpenIn::Terminal, AgentRoute::Send),
            (AgentOpenIn::DesktopPanel, AgentRoute::Panel),
            (AgentOpenIn::Paseo, AgentRoute::Paseo),
            (AgentOpenIn::Clipboard, AgentRoute::Clipboard),
        ] {
            assert_eq!(route(open_in), expected, "{open_in:?}");
        }
    }

    #[test]
    fn the_built_in_settings_run_pi_in_pi_remote_under_home() {
        let s = settings(&AgentConfig::default(), Some(Path::new("/home/me"))).expect("settings");
        assert_eq!(s.route, AgentRoute::Send);
        assert_eq!(s.name, "pi");
        assert_eq!(s.command[0], "pi");
        assert_eq!(s.cwd, "/home/me/pi-remote");
    }

    #[test]
    fn a_harness_that_names_no_command_says_so() {
        let mut config = AgentConfig::default();
        config.harness = "codex".to_string();
        let why = settings(&config, None).expect_err("refused");
        assert!(why.contains("`codex`"), "{why}");
    }

    #[test]
    fn batch_and_date_are_replaced_in_every_word() {
        let command = ["pi", "--name", "mail notes {date}", "@{batch}", "go"].map(String::from);
        assert_eq!(
            substitute(&command, "/d/notes/b.md", "2026-11-16"),
            [
                "pi",
                "--name",
                "mail notes 2026-11-16",
                "@/d/notes/b.md",
                "go"
            ]
        );
    }

    #[test]
    fn only_a_calendar_date_is_taken() {
        assert_eq!(checked_date("2026-11-16"), Ok("2026-11-16"));
        for bad in [
            "2026-11-6",
            "26-11-16",
            "2026/11/16",
            "2026-11-16-1",
            "../x",
            "",
        ] {
            assert!(checked_date(bad).is_err(), "{bad:?}");
        }
    }

    /// The batch goes under the data dir's `notes`, named as mp-core prunes
    /// it, and `paseo` runs detached.
    #[test]
    fn the_batch_goes_under_the_data_dirs_notes_and_paseo_runs_detached() {
        assert_eq!(batch_dir(Path::new("/data")), Path::new("/data/notes"));
        let stamp = batch_stamp("2026-11-16", 42);
        assert_eq!(stamp, "2026-11-16-42");
        assert!(mp_core::agent_batch::is_batch_name(&format!(
            "batch-{stamp}.md"
        )));
        let argv = paseo_argv("pi", "/home/me/pi-remote", "/data/notes/b.md", "2026-11-16");
        assert_eq!(&argv[..3], ["paseo", "run", "--background"]);
        assert_eq!(
            argv.last().unwrap(),
            "Work through the notes in /data/notes/b.md."
        );
    }

    /// Each outcome of the shared routing names itself to the webview; only
    /// a delivered one marks the notes, which the webview reads off it.
    #[test]
    fn every_send_outcome_names_itself() {
        use mp_core::agent_send::Outcome;
        for (outcome, sent) in [
            (Outcome::Sent, AgentSendOutcome::Sent),
            (Outcome::Queued, AgentSendOutcome::Queued),
            (Outcome::Steered, AgentSendOutcome::Steered),
            (Outcome::Started, AgentSendOutcome::Started),
            (Outcome::NotRoutable, AgentSendOutcome::NotRoutable),
        ] {
            assert_eq!(AgentSendOutcome::from(outcome), sent);
        }
        let named: Vec<String> = [
            AgentSendOutcome::Sent,
            AgentSendOutcome::Queued,
            AgentSendOutcome::Steered,
            AgentSendOutcome::Started,
            AgentSendOutcome::NotRoutable,
        ]
        .iter()
        .map(|o| serde_json::to_string(o).unwrap())
        .collect();
        assert_eq!(
            named,
            [
                "\"sent\"",
                "\"queued\"",
                "\"steered\"",
                "\"started\"",
                "\"not_routable\""
            ]
        );
    }

    /// The space a new agent tab opens in is the first one on this machine:
    /// no `machine`, or an empty one; a space of an ssh machine is not it.
    #[test]
    fn the_new_tab_goes_to_the_first_space_on_this_machine() {
        let ls = r#"{"spaces":[
            {"id":"sp-server","name":"server","machine":"sylvain-home-server","tabs":[]},
            {"id":"sp-mac","name":"mac","machine":null,"tabs":[]},
            {"id":"sp-code","name":"code","machine":"","tabs":[]}
        ]}"#;
        assert_eq!(local_space(ls).as_deref(), Some("sp-mac"));
        let no_machine_key = r#"{"spaces":[{"id":"sp1","name":"code"}]}"#;
        assert_eq!(local_space(no_machine_key).as_deref(), Some("sp1"));
        let remote_only = r#"{"spaces":[{"id":"sp1","machine":"server"}]}"#;
        assert_eq!(local_space(remote_only), None);
        assert_eq!(local_space(r#"{"spaces":[]}"#), None);
        assert_eq!(local_space("not json"), None);
    }

    /// `herdr-app do tab.new` opens the pane command in a new, focused tab
    /// named after the agent's terminal, in the agent's directory.
    #[test]
    fn the_new_tab_runs_the_pane_command_in_the_agents_directory() {
        let pane = ["env", "-u", "HC_TERMINAL_ID", "hc", "run", "--", "pi"].map(String::from);
        let argv = tab_new_argv("sp-mac", "email", Path::new("/home/me/pi-remote"), &pane);
        assert_eq!(argv[..3], ["herdr-app", "do", "tab.new"]);
        let args: serde_json::Value = serde_json::from_str(&argv[3]).unwrap();
        assert_eq!(
            args,
            serde_json::json!({
                "space": "sp-mac",
                "name": "email",
                "folder": "/home/me/pi-remote",
                "argv": pane,
                "focus": true,
            })
        );
        assert_eq!(argv.len(), 4);
    }

    /// A missing `herdr-app`, or one with no window, means no app here: the
    /// agent then starts in the background; any other failure is the error.
    #[test]
    fn a_missing_herdr_app_or_window_means_no_app_here() {
        assert!(no_app_here(true, "herdr-app: No such file or directory"));
        assert!(no_app_here(
            false,
            "herdr-app exited 1: no Herdr window is running"
        ));
        assert!(!no_app_here(
            false,
            "herdr-app exited 2: unknown argument folder"
        ));
    }
}
