//! The one key of `config.toml` a client writes: the TUI's `theme`, picked
//! from its command palette (PERSO-440).

use anyhow::Result;

/// `text` with its root `theme` set to `name`.
pub fn with_theme(text: &str, name: &str) -> Result<String> {
    let _ = (text, name);
    todo!()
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
}
