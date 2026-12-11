//! The one key of `config.toml` a client writes: the TUI's `theme`, picked
//! from its command palette (PERSO-440).
//!
//! The file is the user's, so the edit is a splice into its text rather than
//! a re-serialisation: `toml_edit::DocumentMut`'s `Display` writes LF into a
//! CRLF file, regroups interleaved dotted keys and drops the comment on an
//! assigned key's line, and the `toml` round trip drops every comment.

use std::ops::Range;

use anyhow::{anyhow, bail, Result};
use toml_edit::{ImDocument, Item, Table, Value};

/// `text` with its root `theme` set to `name`, every other byte kept.
///
/// A present `theme = "..."` has only its value replaced, so the key, its
/// spacing and a comment after it stay. An absent one is inserted as its own
/// line, in the file's line ending, after the last root key-value (the values
/// of a root dotted table count), or at the top when the file has none: never
/// straight before the first table header, which a comment above it belongs
/// to. Text that is not TOML, and a root `theme` that is not a string, are
/// refused, so a broken file is never written over.
pub fn with_theme(text: &str, name: &str) -> Result<String> {
    let document = ImDocument::parse(text)
        .map_err(|e| anyhow!("config.toml is not valid TOML, so its theme is left alone: {e}"))?;
    let rendered = toml::Value::String(name.to_string()).to_string();
    let root = document.as_table();
    let out = match root.get("theme") {
        Some(Item::Value(Value::String(value))) => {
            let span = value
                .span()
                .ok_or_else(|| anyhow!("the theme value of config.toml has no position"))?;
            format!("{}{rendered}{}", &text[..span.start], &text[span.end..])
        }
        Some(_) => bail!("the root `theme` of config.toml is not a string, so it is left alone"),
        None => {
            let at = last_root_value_end(root).map_or(0, |end| line_after(text, end));
            let eol = if first_line_ending_is_crlf(text) {
                "\r\n"
            } else {
                "\n"
            };
            // A last line with no line ending of its own gets one first.
            let lead = if at == text.len() && !text.is_empty() && !text.ends_with('\n') {
                eol
            } else {
                ""
            };
            format!(
                "{}{lead}theme = {rendered}{eol}{}",
                &text[..at],
                &text[at..]
            )
        }
    };
    let check = ImDocument::parse(out.as_str())
        .map_err(|e| anyhow!("setting the theme would break config.toml: {e}"))?;
    match check.as_table().get("theme").and_then(Item::as_str) {
        Some(theme) if theme == name => Ok(out),
        _ => bail!("setting the theme of config.toml did not take"),
    }
}

/// The end of the last root-level value: a root key-value, or a value of a
/// root dotted table (`email.a = 1`). Header tables, implicit ones and
/// arrays of tables are not root key-values.
fn last_root_value_end(root: &Table) -> Option<usize> {
    fn walk(table: &Table, ends: &mut Vec<usize>) {
        for (_, item) in table.iter() {
            match item {
                Item::Value(value) => ends.extend(value.span().map(|span: Range<usize>| span.end)),
                Item::Table(dotted) if dotted.is_dotted() => walk(dotted, ends),
                _ => {}
            }
        }
    }
    let mut ends = Vec::new();
    walk(root, &mut ends);
    ends.into_iter().max()
}

/// The offset of the start of the line after the one `offset` is on, or the
/// end of `text` when that line is the last.
fn line_after(text: &str, offset: usize) -> usize {
    text[offset..]
        .find('\n')
        .map_or(text.len(), |newline| offset + newline + 1)
}

/// Whether the file's first line ends in CRLF.
fn first_line_ending_is_crlf(text: &str) -> bool {
    text.find('\n')
        .is_some_and(|newline| text[..newline].ends_with('\r'))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file as a person keeps it: comments, blank lines, CRLF, dotted keys
    /// interleaved with another key, a theme with a comment of its own and
    /// an account below. Re-serialising it through `toml_edit::DocumentMut`
    /// writes LF, regroups the dotted keys and drops the theme's comment.
    const KEPT: &str = "# my mail\r\n\r\nemail.a = 1\r\nnotifications = true\r\nemail.b = 2\r\ntheme = \"terminal\"  # mine\r\n\r\n# accounts\r\n[[accounts]]\r\nname = \"work\" # the job\r\n";

    #[test]
    fn a_present_theme_changes_only_its_value() {
        let after = with_theme(KEPT, "tokyo-night").expect("a theme to set");
        assert_eq!(
            after,
            KEPT.replace("\"terminal\"", "\"tokyo-night\""),
            "only the value changes"
        );
    }

    /// The theme a document loads with, through the loader the TUI and the
    /// daemon read the file with.
    fn loaded_theme(text: &str) -> String {
        crate::config::parse_global_config(text, std::path::Path::new("config.toml"))
            .expect("the result loads")
            .0
            .theme
    }

    #[test]
    fn an_absent_theme_is_a_line_after_the_last_root_value() {
        for (before, want) in [
            // LF, with a comment above the first header that stays with it.
            (
                "notifications = true\n\n# accounts\n[[accounts]]\nname = \"work\"\n",
                "notifications = true\ntheme = \"tokyo-night\"\n\n# accounts\n[[accounts]]\nname = \"work\"\n",
            ),
            // CRLF, the last root value a dotted key's.
            (
                "notifications = true\r\nemail.a = 1\r\n# accounts\r\n[[accounts]]\r\nname = \"work\"\r\n",
                "notifications = true\r\nemail.a = 1\r\ntheme = \"tokyo-night\"\r\n# accounts\r\n[[accounts]]\r\nname = \"work\"\r\n",
            ),
            // No root key-value: at the top, above the header's comment.
            (
                "# accounts\n[[accounts]]\nname = \"work\"\n",
                "theme = \"tokyo-night\"\n# accounts\n[[accounts]]\nname = \"work\"\n",
            ),
            // A last line with no line ending.
            (
                "notifications = true",
                "notifications = true\ntheme = \"tokyo-night\"\n",
            ),
        ] {
            let after = with_theme(before, "tokyo-night").expect("a theme to set");
            assert_eq!(after, want, "from {before:?}");
            assert_eq!(loaded_theme(&after), "tokyo-night");
        }
    }

    #[test]
    fn a_commented_theme_and_an_account_named_theme_are_left_alone() {
        let before = "# theme = \"old\"\n[[accounts]]\nname = \"theme\"\n";
        assert_eq!(
            with_theme(before, "terminal").expect("a theme to set"),
            format!("theme = \"terminal\"\n{before}")
        );
        let before = "# theme = \"old\"\ntheme = \"tokyo-night\"\n";
        assert_eq!(
            with_theme(before, "terminal").expect("a theme to set"),
            "# theme = \"old\"\ntheme = \"terminal\"\n"
        );
    }

    #[test]
    fn a_broken_file_or_a_theme_that_is_no_string_is_refused() {
        for (text, reason) in [
            ("theme = \n", "not valid TOML"),
            ("[theme]\nname = \"x\"\n", "not a string"),
            ("theme.name = \"x\"\n", "not a string"),
            ("[[theme]]\nname = \"x\"\n", "not a string"),
            ("theme = 3\n", "not a string"),
        ] {
            let error = with_theme(text, "terminal").expect_err(text);
            assert!(error.to_string().contains(reason), "{text:?}: {error}");
        }
    }
}
