//! The plain-text body as a reader sees it (PERSO-291).
//!
//! A sender's client can put hundreds of blank lines above the text (a
//! Thunderbird `format=flowed` mail opened with 314), and a body shown
//! verbatim then reads as empty, its text sitting off-screen. Every surface
//! that shows a body (`mp mail show`, the search output, the TUI preview, the
//! desktop reader) and the quote of a reply or a forward read it through
//! [`for_reading`]; the stored body and the raw message stay as sent, so a
//! mail stored before the rule existed reads cleaned too.

/// `body` without its leading and trailing blank lines, each run of more than
/// two blank lines inside it collapsed to one.
///
/// A line is blank when it holds only whitespace: quoted-printable `=20`
/// leaves a line with a single space, which reads as blank and is one. A
/// quoted line such as `>` is text. Every kept line keeps its own ending, so
/// a CRLF body stays CRLF, and a run of one or two blank lines stays as it
/// is; a collapsed run keeps its first line. A body of nothing but blank
/// lines reads as the empty string.
pub fn for_reading(body: &str) -> String {
    let blank = |line: &str| line.trim().is_empty();
    let lines: Vec<&str> = body.split_inclusive('\n').collect();
    let Some(first) = lines.iter().position(|line| !blank(line)) else {
        return String::new();
    };
    let last = lines.iter().rposition(|line| !blank(line)).unwrap_or(first);

    let mut out = String::with_capacity(body.len());
    let mut run: Vec<&str> = Vec::new();
    for line in &lines[first..=last] {
        if blank(line) {
            run.push(line);
            continue;
        }
        match run.len() {
            0..=2 => run.iter().for_each(|kept| out.push_str(kept)),
            _ => out.push_str(run[0]),
        }
        run.clear();
        out.push_str(line);
    }
    out
}

/// The head of `body` a preview pane shows when the body is longer than
/// `limit` bytes, or `None` when the whole body fits.
///
/// The cut never splits a character, and it ends after the last whole line
/// inside the limit, unless that line ending sits in the first half: one
/// long paragraph after a greeting then keeps its words rather than showing
/// the greeting alone. Each kept line keeps its own ending, so a CRLF body
/// is cut after a `\r\n`.
pub fn cut_for_preview(body: &str, limit: usize) -> Option<&str> {
    if body.len() <= limit {
        return None;
    }
    let end = crate::parse::floor_char_boundary(body, limit);
    let head = &body[..end];
    let end = match head.rfind('\n') {
        Some(newline) if newline + 1 >= limit / 2 => newline + 1,
        _ => end,
    };
    Some(&body[..end])
}

#[cfg(test)]
mod tests {
    use super::for_reading;

    #[test]
    fn leading_blank_lines_are_dropped() {
        assert_eq!(
            for_reading("\n\n\nDear Ms Example,\n"),
            "Dear Ms Example,\n"
        );
    }

    #[test]
    fn trailing_blank_lines_are_dropped_and_the_last_line_keeps_its_ending() {
        assert_eq!(for_reading("Regards\n\n\n\n"), "Regards\n");
        assert_eq!(for_reading("Regards\n  \n\t\n"), "Regards\n");
        assert_eq!(for_reading("Regards"), "Regards");
    }

    #[test]
    fn two_blank_lines_inside_the_body_stay() {
        assert_eq!(
            for_reading("one\n\ntwo\n\n\nthree\n"),
            "one\n\ntwo\n\n\nthree\n"
        );
    }

    #[test]
    fn three_blank_lines_inside_the_body_collapse_to_one() {
        assert_eq!(for_reading("one\n\n\n\ntwo\n"), "one\n\ntwo\n");
        assert_eq!(for_reading("one\n\n\n\n\n\n\n\ntwo\n"), "one\n\ntwo\n");
    }

    #[test]
    fn a_whitespace_only_line_is_blank() {
        assert_eq!(for_reading(" \n\t\nText\n"), "Text\n");
        assert_eq!(for_reading("one\n \n\t\n   \ntwo\n"), "one\n \ntwo\n");
        // A run of two keeps its lines as they are, spaces included.
        assert_eq!(for_reading("one\n \n\t\ntwo\n"), "one\n \n\t\ntwo\n");
    }

    #[test]
    fn a_quoted_line_is_text() {
        assert_eq!(for_reading(">\n>\n>\n>\nquoted\n"), ">\n>\n>\n>\nquoted\n");
        assert_eq!(for_reading("> \n\n\n\n> text\n"), "> \n\n> text\n");
    }

    #[test]
    fn a_crlf_body_keeps_its_line_endings() {
        assert_eq!(
            for_reading("\r\n \r\nDear\r\n\r\n\r\n\r\n\r\nthanks\r\n\r\n"),
            "Dear\r\n\r\nthanks\r\n"
        );
        assert_eq!(
            for_reading("one\r\n\r\n\r\ntwo\r\n"),
            "one\r\n\r\n\r\ntwo\r\n"
        );
    }

    #[test]
    fn a_body_of_only_blank_lines_reads_as_empty() {
        assert_eq!(for_reading("\r\n \r\n\n\t\n"), "");
        assert_eq!(for_reading(""), "");
    }

    #[test]
    fn indentation_of_the_first_line_stays() {
        assert_eq!(for_reading("\n\n    indented\n"), "    indented\n");
    }

    use super::cut_for_preview;

    #[test]
    fn a_body_within_the_limit_is_not_cut() {
        assert_eq!(cut_for_preview("short\n", 6), None);
        assert_eq!(cut_for_preview("short\n", 100), None);
    }

    #[test]
    fn a_long_body_is_cut_after_its_last_whole_line() {
        let body = "first line\nsecond line\nthird line\n";
        // 30 bytes reach into the third line, which is dropped whole.
        assert_eq!(cut_for_preview(body, 30), Some("first line\nsecond line\n"));
    }

    #[test]
    fn a_cut_never_splits_a_character() {
        // One line of two-byte characters, so no newline to fall back to:
        // an odd limit lands inside a character and steps back over it.
        let body = "é".repeat(100);
        let cut = cut_for_preview(&body, 51).expect("200 bytes are over 51");
        assert_eq!(cut.len(), 50);
        assert!(cut.chars().all(|c| c == 'é'));
        // Four-byte emoji at every offset of a limit.
        let emoji = "x🦀🦀🦀🦀".to_string();
        for limit in 1..emoji.len() {
            let cut = cut_for_preview(&emoji, limit).expect("over the limit");
            assert!(cut.len() <= limit && emoji.starts_with(cut), "{limit}");
        }
    }

    #[test]
    fn a_newline_near_the_start_does_not_shrink_the_cut() {
        // A greeting line and then one 10 KB paragraph: cutting back to the
        // greeting would leave a preview of one word.
        let body = format!("Hi,\n{}", "word ".repeat(2_000));
        let cut = cut_for_preview(&body, 1_000).expect("over the limit");
        assert_eq!(cut.len(), 1_000);
        assert!(cut.starts_with("Hi,\nword "));
    }

    #[test]
    fn a_crlf_body_keeps_whole_line_endings() {
        let body = "one\r\ntwo\r\nthree\r\n";
        assert_eq!(cut_for_preview(body, 12), Some("one\r\ntwo\r\n"));
    }
}
