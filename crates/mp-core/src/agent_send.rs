//! Send the open notes to the mail agent already running on this machine
//! (PERSO-428): the routing the TUI, the desktop app and `mp notes send`
//! share.
//!
//! The agent is pi in the hc terminal named [`AGENT_TERMINAL`]. A hand-off
//! finds it with `hc ls --json` and gives it the line [`message`] names:
//! typed key by key and queued as a pi follow-up with `alt+enter` while it
//! works, sent with `hc send` while it is free, refused while it waits for an
//! answer (`hc send` exit 9, or `blocked` in a second `hc ls` right before the
//! keys, which have no guard of their own). A shell of that name, left by a pi
//! that exited, gets the pi start line typed in. With no such terminal, pi
//! starts in a new one of that name, where the caller's [`Placement`] puts
//! it. Any other harness, or
//! no `hc` on this machine, is [`Outcome::NotRoutable`], and the caller starts
//! a new agent as before.
//!
//! Every `hc` call runs with `HC_TERMINAL_ID` removed from its environment
//! ([`hc_command`]): from inside an hc terminal, hc wraps what it sends as
//! `<hc from="tX">…</hc>`, and pi reads that as another session's report.
//!
//! The decisions are pure and run against the [`Hc`] trait, so the tests
//! drive them with scripted answers; [`ProcessHc`] runs the real `hc`.

use std::path::Path;
use std::process::{Command, Stdio};

/// The name of the hc terminal the mail agent runs in.
pub const AGENT_TERMINAL: &str = "email";

/// The pi session name of an agent a hand-off starts: one agent lives until
/// the user closes it, so the name carries no date.
pub const AGENT_SESSION: &str = "email";

/// The environment variable hc sets in every terminal it runs, which makes
/// `hc send` wrap the text it carries in an `<hc from=...>` envelope.
pub const HC_TERMINAL_ID: &str = "HC_TERMINAL_ID";

/// `hc send`'s exit code when the program waits for an answer.
const BLOCKED_EXIT: i32 = 9;

/// What one `hc` call answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HcOutput {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// Runs `hc` with the given arguments, `HC_TERMINAL_ID` removed. A missing
/// `hc` is an `Err` of kind `NotFound`.
pub trait Hc {
    fn run(&mut self, args: &[String]) -> std::io::Result<HcOutput>;
}

/// The real `hc`, through [`hc_command`].
#[derive(Debug, Default, Clone, Copy)]
pub struct ProcessHc;

impl Hc for ProcessHc {
    fn run(&mut self, args: &[String]) -> std::io::Result<HcOutput> {
        let output = hc_command(args).output()?;
        Ok(HcOutput {
            code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }
}

/// `hc <args>`, its input closed and `HC_TERMINAL_ID` removed.
pub fn hc_command(args: &[String]) -> Command {
    let mut command = Command::new("hc");
    command
        .args(args)
        .env_remove(HC_TERMINAL_ID)
        .stdin(Stdio::null());
    command
}

/// Where a new agent opens when none runs.
pub enum Placement<'a> {
    /// A detached terminal no Herdr space shows (the CLI, the desktop app
    /// with no space configured).
    Background,
    /// A new tab of Herdr app space `space` with the fresh tab id `tab`,
    /// started under `path` (the caller's `PATH`).
    Tab {
        space: String,
        tab: String,
        path: String,
    },
    /// A pane the caller opens (a Herdr app split) running the argv it is
    /// handed: `hc run` in the foreground, so the pane shows the named
    /// terminal.
    Pane(&'a mut dyn FnMut(&[String]) -> Result<(), String>),
}

/// One hand-off.
pub struct Request<'a> {
    /// The terminal's name, [`AGENT_TERMINAL`] but in a test.
    pub terminal: &'a str,
    /// The harness command from `[agent]`, `{batch}` and `{date}` not yet
    /// substituted.
    pub command: &'a [String],
    /// The batch file the notes were written to.
    pub batch: &'a Path,
    /// Today, `YYYY-MM-DD`, for a `{date}` outside the session name.
    pub date: &'a str,
    /// The directory a new agent starts in.
    pub cwd: &'a Path,
    pub placement: Placement<'a>,
}

/// What a hand-off did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The agent was working: the line waits as a pi follow-up.
    Queued,
    /// The agent was free: the line went in as a new user message.
    Sent,
    /// The agent was working and the line has a character `hc keys` cannot
    /// type: `hc send` steered it into the running turn instead.
    Steered,
    /// No agent ran: one started on the batch, in a new terminal or in the
    /// shell a pi that exited left under the agent's name.
    Started,
    /// Not pi, or no `hc` here: the caller starts an agent its own way.
    NotRoutable,
}

impl Outcome {
    /// Whether the agent has the notes, so they may be marked handed off.
    pub fn delivered(self) -> bool {
        self != Outcome::NotRoutable
    }

    /// What the agent did with `count` notes, in the words the TUI and
    /// `mp notes send` both print; `None` when it does not have them.
    pub fn said(self, count: usize) -> Option<String> {
        let notes = notes(count);
        match self {
            Outcome::Sent => Some(format!("Sent {notes} to the agent")),
            Outcome::Queued => Some(format!("Queued {notes} for the agent after its turn")),
            Outcome::Steered => Some(format!("Sent {notes} into the agent's current turn")),
            Outcome::Started => Some(format!("Started the agent on {notes}")),
            Outcome::NotRoutable => None,
        }
    }
}

/// `count` notes in words: "1 note", "2 notes".
pub fn notes(count: usize) -> String {
    match count {
        1 => "1 note".to_string(),
        n => format!("{n} notes"),
    }
}

/// Why a hand-off did not reach the agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendError {
    /// The agent waits for an answer; nothing was typed.
    Blocked { terminal: String },
    /// A live terminal of that name runs something other than pi or a shell.
    NotPi {
        terminal: String,
        agent: Option<String>,
    },
    /// An `hc` call failed.
    Hc(String),
}

impl std::fmt::Display for SendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SendError::Blocked { terminal } => write!(
                f,
                "the agent in `{terminal}` is waiting for an answer; answer it, then send again"
            ),
            SendError::NotPi { terminal, agent } => write!(
                f,
                "the terminal `{terminal}` runs {}, not pi; close it or start pi in it",
                agent.as_deref().unwrap_or("an unknown program")
            ),
            SendError::Hc(why) => write!(f, "{why}"),
        }
    }
}

impl std::error::Error for SendError {}

/// The line the agent is given: "Work through the notes in <batch>."
pub fn message(batch: &Path) -> String {
    format!("Work through the notes in {}.", batch.display())
}

/// The `hc keys` names that type `text`, one per character, `None` when a
/// character has none: hc 0.1.18 types `a`-`z`, `shift+<letter>` for a
/// capital, digits, `space` and `/ . , -`, and nothing else.
pub fn keys(text: &str) -> Option<Vec<String>> {
    text.chars()
        .map(|c| match c {
            'a'..='z' | '0'..='9' | '/' | '.' | ',' | '-' => Some(c.to_string()),
            'A'..='Z' => Some(format!("shift+{}", c.to_ascii_lowercase())),
            ' ' => Some("space".to_string()),
            _ => None,
        })
        .collect()
}

/// What `hc ls --json` says of the terminal named `name`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    /// A live pi, with its status (`idle`, `working`, `done`, `blocked`,
    /// `error`, or none yet).
    Pi { status: Option<String> },
    /// A live terminal of that name running something else.
    Other { agent: Option<String> },
    /// No live terminal of that name.
    None,
}

/// The live terminal named `name` in `hc ls --json`'s answer.
pub fn find(ls_json: &str, name: &str) -> Result<Found, String> {
    let value: serde_json::Value = serde_json::from_str(ls_json.trim())
        .map_err(|e| format!("hc ls answered no JSON ({e}): {}", ls_json.trim()))?;
    let terminals = value["terminals"]
        .as_array()
        .ok_or_else(|| format!("hc ls answered no terminals: {}", ls_json.trim()))?;
    let text = |terminal: &serde_json::Value, key: &str| terminal[key].as_str().map(str::to_string);
    let live = terminals.iter().find(|terminal| {
        terminal["name"].as_str() == Some(name) && terminal["state"].as_str() == Some("live")
    });
    Ok(match live {
        None => Found::None,
        Some(terminal) if terminal["agent"].as_str() == Some("pi") => Found::Pi {
            status: text(terminal, "status"),
        },
        Some(terminal) => Found::Other {
            agent: text(terminal, "agent"),
        },
    })
}

/// Whether `command` starts pi, the one harness routed so far.
pub fn routable(command: &[String]) -> bool {
    command
        .first()
        .and_then(|program| Path::new(program).file_name())
        .is_some_and(|program| program == "pi")
}

/// The pi command a new agent starts with: `command` with the session name
/// (the word after `--name`, or `--name=<name>`) set to [`AGENT_SESSION`],
/// then `{batch}` and `{date}` substituted.
pub fn agent_argv(command: &[String], batch: &Path, date: &str) -> Vec<String> {
    let batch = batch.display().to_string();
    let mut after_name = false;
    command
        .iter()
        .map(|word| {
            let named = if after_name {
                AGENT_SESSION.to_string()
            } else if word.starts_with("--name=") {
                format!("--name={AGENT_SESSION}")
            } else {
                word.replace("{batch}", &batch).replace("{date}", date)
            };
            after_name = word == "--name";
            named
        })
        .collect()
}

/// Whether hc's `agent` for a terminal names a shell, which a pi that
/// exited in a terminal it was typed into leaves behind.
fn is_shell(agent: &str) -> bool {
    Path::new(agent)
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| matches!(name, "bash" | "zsh" | "fish" | "sh"))
}

/// The line typed into such a shell to start the agent: `cd` to its
/// directory, then `argv`, each word quoted as a POSIX shell and fish read
/// it back.
fn start_line(cwd: &Path, argv: &[String]) -> String {
    let mut words = vec![
        "cd".to_string(),
        crate::mp_command::quote(&cwd.display().to_string()).into_owned(),
        "&&".to_string(),
    ];
    words.extend(
        argv.iter()
            .map(|word| crate::mp_command::quote(word).into_owned()),
    );
    words.join(" ")
}

/// The `hc` arguments that start `argv` in a terminal named `terminal` in
/// `cwd`: detached, or as a tab of a Herdr space when `tab` names the space,
/// the fresh tab id and the `PATH` it runs under.
pub fn start_args(
    terminal: &str,
    cwd: &Path,
    argv: &[String],
    tab: Option<(&str, &str, &str)>,
) -> Vec<String> {
    let mut run: Vec<String> = ["run", "--bg", "--no-parent", "--name", terminal, "--cwd"]
        .iter()
        .map(|w| w.to_string())
        .collect();
    run.push(cwd.display().to_string());
    if let Some((space, tab, _)) = tab {
        run.extend([
            "--label".to_string(),
            format!("herdr.space={space}"),
            "--label".to_string(),
            format!("herdr.tab={tab}"),
        ]);
    }
    run.push("--".to_string());
    if let Some((_, _, path)) = tab {
        run.extend(["env".to_string(), format!("PATH={path}")]);
    }
    run.extend(argv.iter().cloned());
    run
}

/// The command a pane runs to show a new agent: `hc run` in the foreground,
/// through `env -u HC_TERMINAL_ID`, since the pane is itself an hc terminal.
pub fn pane_argv(terminal: &str, cwd: &Path, argv: &[String]) -> Vec<String> {
    let mut run: Vec<String> = [
        "env",
        "-u",
        HC_TERMINAL_ID,
        "hc",
        "run",
        "--no-parent",
        "--name",
        terminal,
        "--cwd",
    ]
    .iter()
    .map(|w| w.to_string())
    .collect();
    run.push(cwd.display().to_string());
    run.push("--".to_string());
    run.extend(argv.iter().cloned());
    run
}

/// `hc <args>` run to a clean end; a non-zero exit is the error, with what
/// hc printed.
fn run_ok(hc: &mut dyn Hc, args: &[String]) -> Result<HcOutput, SendError> {
    let output = hc
        .run(args)
        .map_err(|e| SendError::Hc(format!("running hc: {e}")))?;
    if output.code == 0 {
        Ok(output)
    } else {
        Err(failed(args, &output))
    }
}

/// The error of an `hc` call that exited non-zero.
fn failed(args: &[String], output: &HcOutput) -> SendError {
    let said = if output.stderr.trim().is_empty() {
        output.stdout.trim()
    } else {
        output.stderr.trim()
    };
    let verb = args.first().map(String::as_str).unwrap_or_default();
    SendError::Hc(format!("hc {verb} exited {}: {said}", output.code))
}

/// `hc send <terminal> <line>`, no `--if` and never `--force`: exit 9 is
/// an agent waiting for an answer.
fn send_line(hc: &mut dyn Hc, terminal: &str, line: &str) -> Result<(), SendError> {
    let args = vec!["send".to_string(), terminal.to_string(), line.to_string()];
    let output = hc
        .run(&args)
        .map_err(|e| SendError::Hc(format!("running hc: {e}")))?;
    match output.code {
        0 => Ok(()),
        BLOCKED_EXIT => Err(SendError::Blocked {
            terminal: terminal.to_string(),
        }),
        _ => Err(failed(&args, &output)),
    }
}

/// Give the batch to the agent in `request.terminal`, starting one when
/// none runs.
pub fn send(hc: &mut dyn Hc, request: Request<'_>) -> Result<Outcome, SendError> {
    if !routable(request.command) {
        return Ok(Outcome::NotRoutable);
    }
    let ls = vec!["ls".to_string(), "--json".to_string()];
    let listed = match hc.run(&ls) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Outcome::NotRoutable),
        Err(e) => return Err(SendError::Hc(format!("running hc: {e}"))),
        Ok(output) if output.code != 0 => return Err(failed(&ls, &output)),
        Ok(output) => output,
    };
    let terminal = request.terminal;
    let line = message(request.batch);
    match find(&listed.stdout, terminal).map_err(SendError::Hc)? {
        Found::Other { agent } if agent.as_deref().is_some_and(is_shell) => {
            let argv = agent_argv(request.command, request.batch, request.date);
            send_line(hc, terminal, &start_line(request.cwd, &argv)).map(|()| Outcome::Started)
        }
        Found::Other { agent } => Err(SendError::NotPi {
            terminal: terminal.to_string(),
            agent,
        }),
        Found::Pi { status } if status.as_deref() == Some("working") => match keys(&line) {
            Some(typed) => {
                // `hc keys` has no status guard: an agent that turned to a
                // dialog since the first `hc ls` would get the keys in it.
                let again = run_ok(hc, &ls)?;
                if let Found::Pi { status } =
                    find(&again.stdout, terminal).map_err(SendError::Hc)?
                {
                    if status.as_deref() == Some("blocked") {
                        return Err(SendError::Blocked {
                            terminal: terminal.to_string(),
                        });
                    }
                }
                let mut press = vec!["keys".to_string(), terminal.to_string()];
                press.extend(typed);
                run_ok(hc, &press)?;
                run_ok(hc, &["keys", terminal, "alt+enter"].map(str::to_string))?;
                Ok(Outcome::Queued)
            }
            None => send_line(hc, terminal, &line).map(|()| Outcome::Steered),
        },
        Found::Pi { .. } => send_line(hc, terminal, &line).map(|()| Outcome::Sent),
        Found::None => {
            let argv = agent_argv(request.command, request.batch, request.date);
            match request.placement {
                Placement::Background => {
                    run_ok(hc, &start_args(terminal, request.cwd, &argv, None))?;
                }
                Placement::Tab { space, tab, path } => {
                    let tab = Some((space.as_str(), tab.as_str(), path.as_str()));
                    run_ok(hc, &start_args(terminal, request.cwd, &argv, tab))?;
                }
                Placement::Pane(open) => {
                    open(&pane_argv(terminal, request.cwd, &argv)).map_err(SendError::Hc)?;
                }
            }
            Ok(Outcome::Started)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::path::PathBuf;

    fn words(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| w.to_string()).collect()
    }

    /// Answers each call with the next scripted output and records it.
    #[derive(Default)]
    struct Script {
        answers: VecDeque<std::io::Result<HcOutput>>,
        calls: Vec<Vec<String>>,
    }

    impl Script {
        fn new(answers: Vec<(i32, &str)>) -> Self {
            Script {
                answers: answers
                    .into_iter()
                    .map(|(code, stdout)| {
                        Ok(HcOutput {
                            code,
                            stdout: stdout.to_string(),
                            stderr: String::new(),
                        })
                    })
                    .collect(),
                calls: Vec::new(),
            }
        }
    }

    impl Hc for Script {
        fn run(&mut self, args: &[String]) -> std::io::Result<HcOutput> {
            self.calls.push(args.to_vec());
            self.answers
                .pop_front()
                .unwrap_or_else(|| panic!("no answer scripted for hc {args:?}"))
        }
    }

    fn ls(terminals: &str) -> String {
        format!(r#"{{"hidden_finished":0,"terminals":[{terminals}]}}"#)
    }

    fn pi(status: &str) -> String {
        ls(&format!(
            r#"{{"address":"t1","agent":"pi","cwd":"/w","name":"email","state":"live","status":{status},"turn":3}}"#
        ))
    }

    fn pi_command() -> Vec<String> {
        crate::config::AgentConfig::default()
            .default_command()
            .expect("the built-in pi command")
    }

    const BATCH: &str = "/d/notes/batch-20261116-101500.md";
    const LINE: &str = "Work through the notes in /d/notes/batch-20261116-101500.md.";

    fn request<'a>(command: &'a [String], placement: Placement<'a>) -> Request<'a> {
        Request {
            terminal: "email",
            command,
            batch: Path::new(BATCH),
            date: "2026-11-16",
            cwd: Path::new("/home/me/pi-remote"),
            placement,
        }
    }

    fn ls_args() -> Vec<String> {
        words(&["ls", "--json"])
    }

    /// Only a live pi named `email` is the agent: another name, a finished
    /// terminal and a shell of that name are not.
    #[test]
    fn find_takes_only_the_live_pi_terminal_of_that_name() {
        let t = |name: &str, state: &str, agent: &str, status: &str| {
            format!(
                r#"{{"address":"t9","agent":{agent},"name":{name},"state":"{state}","status":{status}}}"#
            )
        };
        assert_eq!(
            find(&pi(r#""working""#), "email"),
            Ok(Found::Pi {
                status: Some("working".to_string())
            })
        );
        assert_eq!(find(&pi("null"), "email"), Ok(Found::Pi { status: None }));
        assert_eq!(
            find(
                &ls(&t(r#""email-old""#, "live", r#""pi""#, r#""done""#)),
                "email"
            ),
            Ok(Found::None),
            "another name"
        );
        assert_eq!(
            find(&ls(&t("null", "live", r#""pi""#, r#""done""#)), "email"),
            Ok(Found::None),
            "an unnamed terminal"
        );
        assert_eq!(
            find(&ls(&t(r#""email""#, "finished", "null", "null")), "email"),
            Ok(Found::None),
            "a finished terminal"
        );
        assert_eq!(
            find(&ls(&t(r#""email""#, "live", r#""bash""#, "null")), "email"),
            Ok(Found::Other {
                agent: Some("bash".to_string())
            }),
            "a shell under that name"
        );
        let both = ls(&format!(
            "{},{}",
            t(r#""email""#, "finished", "null", "null"),
            t(r#""email""#, "live", r#""pi""#, r#""done""#)
        ));
        assert_eq!(
            find(&both, "email"),
            Ok(Found::Pi {
                status: Some("done".to_string())
            }),
            "a finished namesake beside the live one"
        );
        assert!(find("hc: no core", "email").is_err());
        assert!(find(r#"{"hidden_finished":0}"#, "email").is_err());
    }

    /// Capitals are `shift+` and the lower-case letter, a space is `space`,
    /// digits and `/ . , -` are themselves; `_`, `:`, a quote and anything
    /// beyond ASCII have no key.
    #[test]
    fn keys_type_letters_digits_spaces_and_four_marks() {
        assert_eq!(
            keys("Ab 9/.,-z"),
            Some(words(&[
                "shift+a", "b", "space", "9", "/", ".", ",", "-", "z"
            ]))
        );
        for untypeable in ["a_b", "a:b", "a\"b", "a<b", "für", "a\tb", "a'b"] {
            assert_eq!(keys(untypeable), None, "{untypeable:?}");
        }
    }

    /// The line names the batch file.
    #[test]
    fn the_message_names_the_batch_file() {
        assert_eq!(message(Path::new(BATCH)), LINE);
    }

    /// The batch files both clients write, under both machines' data
    /// directories, make a line the key route can type: the TUI's
    /// `batch-<%Y%m%d-%H%M%S>.md` and the desktop's `batch-<date>-<millis>.md`.
    #[test]
    fn the_batch_lines_of_both_clients_are_typeable() {
        for dir in [
            "/home/sylvain/.local/share/mailypoppins/notes",
            "/Users/sylvain/Library/Application Support/mailypoppins/notes",
        ] {
            for name in [
                "batch-20261116-101500.md",
                "batch-2026-11-16-1763287200000.md",
            ] {
                assert!(crate::agent_batch::is_batch_name(name), "{name}");
                let line = message(&Path::new(dir).join(name));
                assert!(keys(&line).is_some(), "{line}");
            }
        }
    }

    /// A working agent, still not blocked at a second `hc ls` right before
    /// the keys, gets the line typed key by key and queued with `alt+enter`;
    /// nothing goes through `hc send`.
    #[test]
    fn a_busy_agent_gets_the_line_typed_and_queued() {
        let command = pi_command();
        let working = pi(r#""working""#);
        let mut hc = Script::new(vec![(0, &working), (0, &working), (0, "{}"), (0, "{}")]);
        let outcome = send(&mut hc, request(&command, Placement::Background));
        assert_eq!(outcome, Ok(Outcome::Queued));
        let typed: Vec<String> = "shift+w o r k space t h r o u g h space t h e space n o t e s \
                                  space i n space / d / n o t e s / b a t c h - 2 0 2 6 1 1 1 6 \
                                  - 1 0 1 5 0 0 . m d ."
            .split(' ')
            .map(str::to_string)
            .collect();
        let mut keys_call = words(&["keys", "email"]);
        keys_call.extend(typed);
        assert_eq!(
            hc.calls,
            vec![
                ls_args(),
                ls_args(),
                keys_call,
                words(&["keys", "email", "alt+enter"])
            ]
        );
    }

    /// A working agent and a line with a character no key types: `hc send`
    /// steers it in, and the outcome says so.
    #[test]
    fn an_untypeable_line_to_a_busy_agent_is_steered() {
        let command = pi_command();
        let mut hc = Script::new(vec![(0, &pi(r#""working""#)), (0, "{}")]);
        let mut req = request(&command, Placement::Background);
        req.batch = Path::new("/d/my_notes/batch-1.md");
        assert_eq!(send(&mut hc, req), Ok(Outcome::Steered));
        assert_eq!(
            hc.calls,
            vec![
                ls_args(),
                words(&[
                    "send",
                    "email",
                    "Work through the notes in /d/my_notes/batch-1.md."
                ])
            ]
        );
    }

    /// A free agent (done after a turn, idle before its first, an error or
    /// no status yet) gets `hc send` with no `--if`, which `done` would fail.
    #[test]
    fn a_free_agent_gets_the_line_sent() {
        let command = pi_command();
        for status in [r#""done""#, r#""idle""#, r#""error""#, "null"] {
            let mut hc = Script::new(vec![(0, &pi(status)), (0, r#"{"started":true}"#)]);
            assert_eq!(
                send(&mut hc, request(&command, Placement::Background)),
                Ok(Outcome::Sent),
                "{status}"
            );
            assert_eq!(
                hc.calls,
                vec![ls_args(), words(&["send", "email", LINE])],
                "{status}"
            );
        }
    }

    /// An agent waiting for an answer: `hc send` refuses with exit 9, which
    /// is the error; nothing is forced and no key is pressed, also when the
    /// agent was working at `hc ls` and only the steer finds it blocked.
    #[test]
    fn a_blocked_agent_is_refused() {
        let command = pi_command();
        let mut hc = Script::new(vec![(0, &pi(r#""blocked""#)), (9, "")]);
        assert_eq!(
            send(&mut hc, request(&command, Placement::Background)),
            Err(SendError::Blocked {
                terminal: "email".to_string()
            })
        );
        assert_eq!(hc.calls, vec![ls_args(), words(&["send", "email", LINE])]);

        let mut hc = Script::new(vec![(0, &pi(r#""working""#)), (9, "")]);
        let mut req = request(&command, Placement::Background);
        req.batch = Path::new("/d/my_notes/b.md");
        assert!(matches!(send(&mut hc, req), Err(SendError::Blocked { .. })));
        assert!(hc
            .calls
            .iter()
            .all(|call| !call.contains(&"--force".to_string()) && call[0] != "keys"));
    }

    /// A failed `hc` call is the error, with what hc printed.
    #[test]
    fn a_failed_send_names_what_hc_said() {
        let command = pi_command();
        let mut hc = Script::new(vec![(0, &pi(r#""done""#))]);
        hc.answers.push_back(Ok(HcOutput {
            code: 11,
            stdout: String::new(),
            stderr: r#"{"error":{"kind":"finished"}}"#.to_string(),
        }));
        let err = send(&mut hc, request(&command, Placement::Background)).unwrap_err();
        assert!(err.to_string().contains("finished"), "{err}");
    }

    /// A live shell named `email` (pi exited in a terminal it was typed
    /// into) gets the pi start line typed in with `hc send`, in the agent's
    /// directory: the agent starts there, and nothing else is run.
    #[test]
    fn a_shell_named_like_the_agent_gets_the_pi_start_line() {
        let command = pi_command();
        let start = format!(
            "cd '/home/me/pi-remote' && pi --name email '@{BATCH}' 'Work through these notes.'"
        );
        for shell in ["bash", "zsh", "fish", "sh", "/bin/bash"] {
            let listed = ls(&format!(
                r#"{{"address":"t2","agent":"{shell}","name":"email","state":"live","status":null}}"#
            ));
            let mut hc = Script::new(vec![(0, &listed), (0, r#"{"started":false}"#)]);
            assert_eq!(
                send(&mut hc, request(&command, Placement::Background)),
                Ok(Outcome::Started),
                "{shell}"
            );
            assert_eq!(
                hc.calls,
                vec![ls_args(), words(&["send", "email", &start])],
                "{shell}"
            );
        }
    }

    /// A live terminal named `email` running neither pi nor a shell is no
    /// agent to type into: refused, and nothing is sent.
    #[test]
    fn another_program_named_like_the_agent_is_refused() {
        let command = pi_command();
        for (agent, json) in [(Some("claude"), r#""claude""#), (None, "null")] {
            let listed = ls(&format!(
                r#"{{"address":"t2","agent":{json},"name":"email","state":"live","status":null}}"#
            ));
            let mut hc = Script::new(vec![(0, &listed)]);
            assert_eq!(
                send(&mut hc, request(&command, Placement::Background)),
                Err(SendError::NotPi {
                    terminal: "email".to_string(),
                    agent: agent.map(str::to_string)
                })
            );
            assert_eq!(hc.calls, vec![ls_args()]);
        }
    }

    /// A working agent that turns to a dialog before the keys: the `hc ls`
    /// right before typing finds it blocked, and no key is pressed.
    #[test]
    fn a_busy_agent_found_blocked_before_the_keys_is_refused() {
        let command = pi_command();
        let mut hc = Script::new(vec![(0, &pi(r#""working""#)), (0, &pi(r#""blocked""#))]);
        assert_eq!(
            send(&mut hc, request(&command, Placement::Background)),
            Err(SendError::Blocked {
                terminal: "email".to_string()
            })
        );
        assert_eq!(hc.calls, vec![ls_args(), ls_args()]);
    }

    /// The new agent's command is today's pi command with a fixed session
    /// name and the batch substituted.
    #[test]
    fn a_new_agent_runs_the_pi_command_under_a_fixed_session_name() {
        assert_eq!(
            agent_argv(&pi_command(), Path::new(BATCH), "2026-11-16"),
            words(&[
                "pi",
                "--name",
                "email",
                &format!("@{BATCH}"),
                "Work through these notes.",
            ])
        );
        let own = words(&[
            "pi",
            "--model",
            "m-{date}",
            "--name={date} notes",
            "@{batch}",
        ]);
        assert_eq!(
            agent_argv(&own, Path::new("/b.md"), "2026-11-16"),
            words(&["pi", "--model", "m-2026-11-16", "--name=email", "@/b.md"])
        );
    }

    /// No agent: `hc run` starts one named `email` in the agent's directory,
    /// detached and parentless.
    #[test]
    fn no_agent_starts_one_in_the_background() {
        let command = pi_command();
        let mut hc = Script::new(vec![(0, &ls("")), (0, r#"{"address":"t5"}"#)]);
        assert_eq!(
            send(&mut hc, request(&command, Placement::Background)),
            Ok(Outcome::Started)
        );
        assert_eq!(
            hc.calls,
            vec![
                ls_args(),
                words(&[
                    "run",
                    "--bg",
                    "--no-parent",
                    "--name",
                    "email",
                    "--cwd",
                    "/home/me/pi-remote",
                    "--",
                    "pi",
                    "--name",
                    "email",
                    &format!("@{BATCH}"),
                    "Work through these notes.",
                ])
            ]
        );
    }

    /// A tab of the TUI's space carries the space and tab labels and runs pi
    /// under the TUI's `PATH`.
    #[test]
    fn no_agent_starts_one_as_a_tab_of_the_space() {
        let command = pi_command();
        let mut hc = Script::new(vec![(0, &ls("")), (0, "{}")]);
        let placement = Placement::Tab {
            space: "sp7".to_string(),
            tab: "tb00ff".to_string(),
            path: "/usr/bin:/bin".to_string(),
        };
        assert_eq!(
            send(&mut hc, request(&command, placement)),
            Ok(Outcome::Started)
        );
        assert_eq!(
            hc.calls[1],
            words(&[
                "run",
                "--bg",
                "--no-parent",
                "--name",
                "email",
                "--cwd",
                "/home/me/pi-remote",
                "--label",
                "herdr.space=sp7",
                "--label",
                "herdr.tab=tb00ff",
                "--",
                "env",
                "PATH=/usr/bin:/bin",
                "pi",
                "--name",
                "email",
                &format!("@{BATCH}"),
                "Work through these notes.",
            ])
        );
    }

    /// A pane split: the caller opens the pane on `hc run` in the
    /// foreground, without `HC_TERMINAL_ID`; no hc call of the module's
    /// starts anything, and a failed split is the error.
    #[test]
    fn no_agent_hands_the_pane_its_hc_run() {
        let command = pi_command();
        let mut opened: Vec<Vec<String>> = Vec::new();
        let mut open = |argv: &[String]| {
            opened.push(argv.to_vec());
            Ok(())
        };
        let mut hc = Script::new(vec![(0, &ls(""))]);
        assert_eq!(
            send(&mut hc, request(&command, Placement::Pane(&mut open))),
            Ok(Outcome::Started)
        );
        assert_eq!(hc.calls, vec![ls_args()]);
        assert_eq!(
            opened,
            vec![words(&[
                "env",
                "-u",
                "HC_TERMINAL_ID",
                "hc",
                "run",
                "--no-parent",
                "--name",
                "email",
                "--cwd",
                "/home/me/pi-remote",
                "--",
                "pi",
                "--name",
                "email",
                &format!("@{BATCH}"),
                "Work through these notes.",
            ])]
        );

        let mut refuse = |_: &[String]| Err("no Herdr window".to_string());
        let mut hc = Script::new(vec![(0, &ls(""))]);
        let err = send(&mut hc, request(&command, Placement::Pane(&mut refuse))).unwrap_err();
        assert_eq!(err, SendError::Hc("no Herdr window".to_string()));
    }

    /// Another harness is not routed and calls no hc; no `hc` on PATH is
    /// not routable either.
    #[test]
    fn another_harness_or_no_hc_is_not_routable() {
        let claude = words(&["claude", "Work through the notes in {batch}."]);
        let mut hc = Script::new(vec![]);
        assert_eq!(
            send(&mut hc, request(&claude, Placement::Background)),
            Ok(Outcome::NotRoutable)
        );
        assert!(hc.calls.is_empty());
        assert!(!routable(&[]));
        assert!(routable(&words(&["/opt/bin/pi", "--name", "x"])));
        assert!(!routable(&words(&["pip"])));

        let command = pi_command();
        let mut hc = Script::default();
        hc.answers
            .push_back(Err(std::io::Error::from(std::io::ErrorKind::NotFound)));
        assert_eq!(
            send(&mut hc, request(&command, Placement::Background)),
            Ok(Outcome::NotRoutable)
        );
        assert!(!Outcome::NotRoutable.delivered());
        assert!(Outcome::Steered.delivered());
    }

    /// The real `hc` runs without `HC_TERMINAL_ID`, its input closed.
    #[test]
    fn hc_runs_without_hc_terminal_id() {
        let command = hc_command(&words(&["send", "email", "hi"]));
        assert_eq!(command.get_program(), "hc");
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            vec!["send", "email", "hi"]
        );
        let removed: Vec<_> = command
            .get_envs()
            .filter(|(_, value)| value.is_none())
            .map(|(name, _)| name.to_os_string())
            .collect();
        assert_eq!(removed, vec![std::ffi::OsString::from(HC_TERMINAL_ID)]);
    }

    /// The live check against a real hc (PERSO-428): set
    /// `MP_AGENT_SEND_TERMINAL` to a throwaway name, never `email`, and
    /// `MP_AGENT_SEND_STEP` to `start`, `send` or `queue`.
    #[test]
    #[ignore = "drives a real hc; run by hand with MP_AGENT_SEND_TERMINAL set"]
    fn live_against_a_real_hc() {
        let terminal = std::env::var("MP_AGENT_SEND_TERMINAL").expect("MP_AGENT_SEND_TERMINAL");
        assert_ne!(terminal, AGENT_TERMINAL, "never the real agent");
        let step = std::env::var("MP_AGENT_SEND_STEP").unwrap_or_default();
        let batch = PathBuf::from(format!("/var/tmp/{terminal}/batch-{step}.md"));
        std::fs::create_dir_all(batch.parent().unwrap()).unwrap();
        std::fs::write(&batch, "Reply with the single word NOTED.\n").unwrap();
        let command = pi_command();
        let request = Request {
            terminal: &terminal,
            command: &command,
            batch: &batch,
            date: "2026-12-10",
            cwd: Path::new("/var/tmp"),
            placement: Placement::Background,
        };
        let outcome = send(&mut ProcessHc, request);
        eprintln!("{step}: {outcome:?}");
        let expected = match step.as_str() {
            "start" => Outcome::Started,
            "send" => Outcome::Sent,
            "queue" => Outcome::Queued,
            other => panic!("unknown step {other:?}"),
        };
        assert_eq!(outcome, Ok(expected));
    }
}
