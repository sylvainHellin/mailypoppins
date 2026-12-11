//! Snapshot of the whole `mp --help` surface (#0049, unit 0b).
//!
//! `mp --help` is documented as the source of truth for the website's command
//! pages, and nothing pinned it: the CLI surface could change without a single
//! test noticing. This captures the top-level help and every subcommand's help,
//! recursively, as one document.
//!
//! parity, all of it. The new build must expose the same commands, arguments,
//! defaults and wording, or update the website pages under
//! `website/src/pages/` in the same commit. A diff here is a decision, never an
//! approval reflex.
//!
//! The help is captured by running the real binary rather than by rendering the
//! clap `Command` in-process, because the two are not the same: `--help` maps
//! to clap's short help for commands with no long help and to the long help for
//! the ones that have it (`mp dump-keys`), and an in-process `render_long_help`
//! would record a layout no user ever sees. `CARGO_BIN_EXE_mp` makes cargo
//! build the binary for this test, so no extra dependency is involved.
//! Deterministic: the `wrap_help` clap feature is off, so the width is fixed,
//! and `--help` short-circuits before any config or network access.

use std::process::Command;

const MP: &str = env!("CARGO_BIN_EXE_mp");

/// Run `mp <args> --help` and return stdout. Asserts the call succeeded and
/// wrote nothing to stderr, so a broken subcommand cannot slip in as an empty
/// section.
fn help_for(args: &[&str]) -> String {
    // Every `mp` run opens, and prunes, the log directory before `--help`
    // answers, so a run without its own data dir would touch the user's logs.
    let data = tempfile::tempdir().expect("a temporary data dir");
    let out = Command::new(MP)
        .env("MAILYPOPPINS_DATA_DIR", data.path())
        .args(args)
        .arg("--help")
        .output()
        .expect("mp must run");
    assert!(out.status.success(), "mp {args:?} --help failed: {out:?}");
    assert!(
        out.stderr.is_empty(),
        "mp {args:?} --help wrote to stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).expect("help output is UTF-8")
}

/// Whether `line` heads a block of subcommands: clap's own `Commands:`, or
/// one of the `<Topic> commands:` groups of the top-level help.
fn is_commands_heading(line: &str) -> bool {
    !line.starts_with(' ') && (line == "Commands:" || line.ends_with(" commands:"))
}

/// Subcommand names listed in the command blocks of a help text, in the
/// order they are printed. Continuation lines of a wrapped description are
/// indented past the name column, so a two-space indent identifies a name.
/// clap's auto-generated `help` subcommand is skipped: it is regenerated at
/// every nesting level and carries no information.
fn subcommand_names(help: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut in_commands = false;
    for line in help.lines() {
        if is_commands_heading(line) {
            in_commands = true;
            continue;
        }
        if !in_commands {
            continue;
        }
        if line.trim().is_empty() {
            in_commands = false;
            continue;
        }
        if !line.starts_with("  ") || line.starts_with("   ") {
            continue;
        }
        let name = line.split_whitespace().next().unwrap_or("");
        if !name.is_empty() && name != "help" {
            names.push(name.to_string());
        }
    }
    names
}

fn collect(path: &[&str], out: &mut String) {
    let help = help_for(path);
    if path.is_empty() {
        out.push_str("$ mp --help\n");
    } else {
        out.push_str(&format!("$ mp {} --help\n", path.join(" ")));
    }
    out.push_str(&help);
    out.push('\n');

    for name in subcommand_names(&help) {
        let mut child: Vec<&str> = path.to_vec();
        child.push(&name);
        collect(&child, out);
    }
}

#[test]
fn cli_help_surface_snapshot() {
    let mut out = String::new();
    collect(&[], &mut out);
    // Sanity: the walk really recursed rather than snapshotting one screen.
    let screens = out.lines().filter(|l| l.starts_with("$ mp")).count();
    assert!(screens > 20, "the help walk collected {screens} screens");
    insta::assert_snapshot!(out);
}

/// The top-level help sorts its forty-odd commands into topic groups, each
/// under its own heading, rather than one flat `Commands:` list.
#[test]
fn top_level_help_groups_commands_by_topic() {
    let help = help_for(&[]);
    let headings: Vec<&str> = help.lines().filter(|l| is_commands_heading(l)).collect();
    assert_eq!(
        headings,
        [
            "Draft commands:",
            "Mail commands:",
            "Filing commands:",
            "Calendar commands:",
            "Setup commands:",
            "Maintenance commands:",
        ]
    );
    // A command sits under its own topic: `archive` after the filing
    // heading and before the calendar one, `send` among the drafts.
    let at = |needle: &str| {
        help.find(needle)
            .unwrap_or_else(|| panic!("{needle:?} missing"))
    };
    assert!(
        at("Filing commands:") < at("\n  archive ")
            && at("\n  archive ") < at("Calendar commands:")
    );
    assert!(at("Draft commands:") < at("\n  send ") && at("\n  send ") < at("Mail commands:"));
}

/// clap prints an argument's `default_value` itself, so prose repeating it
/// reads "(default: 20) [default: 20]". The default belongs to clap alone.
#[test]
fn no_help_line_repeats_clap_default() {
    let mut out = String::new();
    collect(&[], &mut out);
    let doubled: Vec<&str> = out
        .lines()
        .filter(|l| l.contains("(default: ") && l.contains("[default: "))
        .collect();
    assert!(
        doubled.is_empty(),
        "help repeats clap's default: {doubled:#?}"
    );
}
