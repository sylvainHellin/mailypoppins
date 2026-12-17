use anyhow::Result;
use colored::*;
use mailparse::{parse_mail, MailHeaderMap};
use std::fs;
use std::path::{Path, PathBuf};

/// Find the largest byte index <= `max_bytes` that lies on a UTF-8 char boundary.
///
/// Never lowercase or slice blindly for offset math: `to_lowercase()` can
/// change byte length, and a mid-character slice panics.
pub fn floor_char_boundary(s: &str, max_bytes: usize) -> usize {
    if max_bytes >= s.len() {
        return s.len();
    }
    let mut idx = max_bytes;
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

/// The most bytes a name this crate writes to disk keeps, well under the
/// 255 a file system allows, so a prefix or an extension still fits.
pub const MAX_NAME_BYTES: usize = 200;

/// `name` cut to at most [`MAX_NAME_BYTES`] bytes, on a char boundary: the
/// one cut every file and directory name built from mail content takes, since
/// a CJK or emoji subject is three or four bytes a character.
pub fn cut_name(name: &str) -> &str {
    &name[..floor_char_boundary(name, MAX_NAME_BYTES)]
}

/// Find the first occurrence of `needle` in `haystack`, ignoring ASCII case.
///
/// Returns a byte offset valid for `haystack` itself. Never lowercase the
/// whole string for offset math: `to_lowercase()` can change byte length
/// (e.g. 'İ' U+0130, 2 bytes, lowercases to "i\u{307}", 3 bytes), so offsets
/// computed on the lowercased copy misalign in the original -- wrong
/// insertion point at best, panic on a non-char-boundary slice at worst.
fn find_ascii_ci(haystack: &str, needle: &str) -> Option<usize> {
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() || h.len() < n.len() {
        return None;
    }
    // The returned offset is a char boundary as long as the needle starts with
    // an ASCII byte (eq_ignore_ascii_case only matches ASCII against ASCII).
    h.windows(n.len()).position(|w| w.eq_ignore_ascii_case(n))
}

/// Insert `tag` at the very start of `html`, after a leading doctype if one is
/// present. Rationale for skipping the doctype: content before `<!DOCTYPE>`
/// makes the browser ignore the doctype and render in quirks mode (a cosmetic
/// degradation -- meta CSP is enforced either way). The doctype ends at its
/// first `>` in every state of the HTML tokenizer (even inside quoted
/// public/system identifiers, via the "abrupt-doctype-*" parse errors), so
/// finding the first `>` matches browser behaviour and cannot be abused to
/// swallow the tag.
fn insert_at_document_start(html: &str, tag: &str) -> String {
    let insert = document_start(html);
    format!("{}{}{}", &html[..insert], tag, &html[insert..])
}

/// The byte offset [`insert_at_document_start`] writes at: just past a
/// leading doctype, else 0.
fn document_start(html: &str) -> usize {
    let ws_len = html.len()
        - html
            .trim_start_matches(|c: char| c.is_ascii_whitespace())
            .len();
    let rest = &html[ws_len..];
    if rest.len() >= 9 && rest.as_bytes()[..9].eq_ignore_ascii_case(b"<!doctype") {
        if let Some(gt) = rest.find('>') {
            return ws_len + gt + 1;
        }
        // Doctype never closed: the tokenizer consumes the rest of the input
        // as (bogus) doctype, so nothing renders; prepending is still safe.
    }
    0
}

/// The UTF-8 declaration of a rendition: the one [`ensure_utf8_charset`]
/// writes into a mail, and the one [`inject_csp_meta`] writes beside its
/// policy for a mail whose own meta tags it had to write as text.
const UTF8_META: &str = r#"<meta charset="UTF-8">"#;

/// How far into a file a browser looks for its charset declaration: past
/// these bytes a declaration is not read, and a file opened with no header
/// to name its encoding is decoded by guess.
const CHARSET_PRESCAN_BYTES: usize = 1024;

/// The two readers of a document's markup a browser runs on a file it opens
/// with no header to name the encoding ([`CharsetMarkup`]).
#[derive(Clone, Copy, PartialEq)]
enum MarkupReader {
    /// The encoding prescan: it skips comments and reads every other tag,
    /// the text of a `<title>`, `<style>` or `<script>` included.
    Prescan,
    /// The tokenizer behind the document tree: the text of a `<title>`,
    /// `<style>`, `<script>` and the like is text up to its end tag,
    /// whatever `<!--` it holds, and a comment also ends at `--!>`.
    Tokenizer,
}

/// The elements whose content the tokenizer reads as text up to their end
/// tag, `plaintext` aside, which runs to the end of the document. A
/// `<script>`'s escaped states are not followed: its text is taken to end at
/// the first `</script`, which leaves more of the document read as markup,
/// never less, except past a `<!--<script>` nesting.
const RAW_TEXT_ELEMENTS: [&str; 9] = [
    "title", "textarea", "style", "script", "xmp", "iframe", "noembed", "noframes", "noscript",
];

/// What [`ensure_utf8_charset`] needs to know of a document's markup, as
/// both a browser's readers see it ([`MarkupReader`]): a charset declaration
/// either one reads, where the first both read starts, and where a `<head>`
/// or `<html>` start tag both read ends.
struct CharsetMarkup {
    /// The byte ranges of the declarations, in order and not overlapping.
    declarations: Vec<(usize, usize)>,
    /// Where the first declaration both readers read starts.
    first_declaration: Option<usize>,
    /// One past the `>` of the first `<head>` start tag.
    head_end: Option<usize>,
    /// One past the `>` of the first `<html>` start tag.
    html_end: Option<usize>,
}

impl CharsetMarkup {
    fn read(html: &str) -> Self {
        let prescan = read_markup(html, MarkupReader::Prescan);
        let tokenizer = read_markup(html, MarkupReader::Tokenizer);
        let both = |tokenizer: &[(usize, usize)], prescan: &[(usize, usize)]| {
            tokenizer
                .iter()
                .find(|tag| prescan.binary_search(tag).is_ok())
                .copied()
        };
        let first_declaration =
            both(&tokenizer.declarations, &prescan.declarations).map(|(start, _)| start);
        let head_end = both(&tokenizer.heads, &prescan.heads).map(|(_, end)| end);
        let html_end = both(&tokenizer.htmls, &prescan.htmls).map(|(_, end)| end);
        let mut declarations = prescan.declarations;
        declarations.extend(tokenizer.declarations);
        declarations.sort_unstable();
        let mut merged: Vec<(usize, usize)> = Vec::with_capacity(declarations.len());
        for (start, end) in declarations {
            match merged.last_mut() {
                Some(last) if start < last.1 => last.1 = last.1.max(end),
                _ => merged.push((start, end)),
            }
        }
        Self {
            declarations: merged,
            first_declaration,
            head_end,
            html_end,
        }
    }

    /// `html` without the declarations, and where `at` in it is now.
    fn strip(&self, html: &str, mut at: Option<usize>) -> (String, Option<usize>) {
        let mut stripped = String::with_capacity(html.len());
        let mut copied = 0;
        let mut removed = 0;
        let place = at;
        for &(start, end) in &self.declarations {
            stripped.push_str(&html[copied..start]);
            copied = end;
            if let Some(place) = place {
                if end <= place {
                    removed += end - start;
                } else if start < place {
                    // A tag made whole around the place: it goes, and the
                    // place moves to where it started.
                    removed += place - start;
                }
            }
        }
        stripped.push_str(&html[copied..]);
        if let Some(place) = &mut at {
            *place -= removed;
        }
        (stripped, at)
    }
}

/// What one [`MarkupReader`] finds in a document: the charset declarations,
/// and the `<head>` and `<html>` start tags, each as its byte range, in
/// order. A tag counts only once its `>` is read: one the document leaves
/// open is no tag to a browser.
#[derive(Default)]
struct MarkupRead {
    declarations: Vec<(usize, usize)>,
    heads: Vec<(usize, usize)>,
    htmls: Vec<(usize, usize)>,
}

/// Walk `html` from tag to tag as `reader` does, never into a comment or,
/// for the tokenizer, the text of a [`RAW_TEXT_ELEMENTS`] element, and
/// never into another tag's attribute value.
fn read_markup(html: &str, reader: MarkupReader) -> MarkupRead {
    let b = html.as_bytes();
    let mut read = MarkupRead::default();
    let mut i = 0;
    while let Some(off) = b[i..].iter().position(|&c| c == b'<') {
        let start = i + off;
        let rest = &b[start..];
        if rest.starts_with(b"<!--") {
            // A comment ends at the first `-->` whose dashes may be those
            // that opened it (`<!-->`, `<!--->`), and for the tokenizer at
            // `--!>` as well.
            let dashes = find_ascii_ci(&html[start + 2..], "-->").map(|p| start + 2 + p + 3);
            let bang = match reader {
                MarkupReader::Tokenizer => {
                    find_ascii_ci(&html[start + 4..], "--!>").map(|p| start + 4 + p + 4)
                }
                MarkupReader::Prescan => None,
            };
            i = dashes.into_iter().chain(bang).min().unwrap_or(b.len());
            continue;
        }
        let end_tag = rest.get(1) == Some(&b'/');
        let name_start = start + 1 + usize::from(end_tag);
        if !b.get(name_start).is_some_and(u8::is_ascii_alphabetic) {
            if matches!(rest.get(1), Some(b'!' | b'?' | b'/')) {
                // A doctype, or what both readers skip as a bogus comment.
                i = b[start..]
                    .iter()
                    .position(|&c| c == b'>')
                    .map_or(b.len(), |p| start + p + 1);
            } else {
                i = start + 1; // a `<` that is text
            }
            continue;
        }
        let mut name_end = name_start;
        while name_end < b.len()
            && !is_html_whitespace(b[name_end])
            && !matches!(b[name_end], b'/' | b'>')
        {
            name_end += 1;
        }
        let name = &html[name_start..name_end];
        let (Some(end), declares) = read_tag_attrs(html, name_end) else {
            break; // the tag runs to the end of the document
        };
        i = end;
        if end_tag {
            continue;
        }
        if name.eq_ignore_ascii_case("meta") {
            if declares {
                read.declarations.push((start, end));
            }
        } else if name.eq_ignore_ascii_case("head") {
            read.heads.push((start, end));
        } else if name.eq_ignore_ascii_case("html") {
            read.htmls.push((start, end));
        } else if reader == MarkupReader::Tokenizer {
            if name.eq_ignore_ascii_case("plaintext") {
                break;
            }
            if RAW_TEXT_ELEMENTS
                .iter()
                .any(|raw| name.eq_ignore_ascii_case(raw))
            {
                i = raw_text_end(html, end, name);
            }
        }
    }
    read
}

/// Where the text of a raw-text element named `name` that starts at `i`
/// ends: at its end tag, `</name` followed by whitespace, `/` or `>`, else
/// at the end of the document.
fn raw_text_end(html: &str, mut i: usize, name: &str) -> usize {
    let b = html.as_bytes();
    while let Some(off) = find_ascii_ci(&html[i..], "</") {
        let at = i + off;
        let after = at + 2 + name.len();
        if b.len() >= after
            && b[at + 2..after].eq_ignore_ascii_case(name.as_bytes())
            && b.get(after)
                .is_none_or(|&c| is_html_whitespace(c) || matches!(c, b'/' | b'>'))
        {
            return at;
        }
        i = at + 2;
    }
    b.len()
}

/// Walk the attributes of a tag from `i` (just past its name) as both
/// readers do ([`scan_meta_attrs`] describes the states) and return the
/// index one past its `>`, `None` when the document ends first, and whether
/// it declares a charset: a `charset` attribute, or an `http-equiv` that
/// reads `Content-Type`.
fn read_tag_attrs(html: &str, mut i: usize) -> (Option<usize>, bool) {
    let b = html.as_bytes();
    let ws = is_html_whitespace;
    let mut declares = false;
    loop {
        while i < b.len() && (ws(b[i]) || b[i] == b'/') {
            i += 1;
        }
        match b.get(i) {
            None => return (None, false),
            Some(b'>') => return (Some(i + 1), declares),
            _ => {}
        }
        let name_start = i;
        i += 1;
        while i < b.len() && !ws(b[i]) && !matches!(b[i], b'/' | b'>' | b'=') {
            i += 1;
        }
        let name = &html[name_start..i];
        while i < b.len() && ws(b[i]) {
            i += 1;
        }
        if b.get(i) != Some(&b'=') {
            continue;
        }
        i += 1;
        while i < b.len() && ws(b[i]) {
            i += 1;
        }
        let value = match b.get(i) {
            Some(&q @ (b'"' | b'\'')) => {
                let start = i + 1;
                let Some(close) = b[start..].iter().position(|&c| c == q) else {
                    return (None, false);
                };
                i = start + close + 1;
                &html[start..start + close]
            }
            _ => {
                let start = i;
                while i < b.len() && !ws(b[i]) && b[i] != b'>' {
                    i += 1;
                }
                &html[start..i]
            }
        };
        declares |= name.eq_ignore_ascii_case("charset")
            || (name.eq_ignore_ascii_case("http-equiv") && is_keyword(value, "content-type"));
    }
}

/// Ensure an HTML string declares UTF-8 charset, where a browser reads it.
///
/// `mailparse` already decodes bodies to UTF-8, but the original HTML may
/// still carry a different charset declaration (e.g. `charset=iso-8859-1`).
/// If the browser honours that stale declaration, or defaults to latin-1 when
/// none is declared, it misrenders non-ASCII characters. Every declaration of
/// the mail is therefore dropped and one UTF-8 declaration written: in place
/// of the mail's first one both readers read, else right after its first
/// `<head>`, else in a `<head>` after its `<html ...>` tag, else at the very
/// start, after a doctype.
///
/// A declaration is a `<meta>` tag either reader of the browser reads
/// ([`MarkupReader`]) with a `charset` attribute or an `http-equiv` of
/// `Content-Type`, in any order, case or quoting. One inside a comment both
/// readers skip stays as it stands, and so does a `<head>` or `<html>` there
/// or in an attribute value: neither is taken for the place to write the
/// declaration, which would leave it unread. Removing a declaration joins
/// the text around it, which can make a tag split around it whole, so the
/// removal repeats, at most [`META_STRIP_PASSES`] times.
///
/// A browser reads a declaration within the first [`CHARSET_PRESCAN_BYTES`]
/// of the file only, and the sender chooses what stands before that place: a
/// long doctype, a comment, a long `<html>` tag. When the declaration would
/// end past that limit once [`inject_csp_meta`] has put its policy ahead of
/// it, it goes to the very start instead, after a doctype short enough to
/// leave room for both, else ahead of it (PERSO-366). Rendered again, it
/// stays where it is: the policy a previous render wrote ahead of it is not
/// counted twice.
pub fn ensure_utf8_charset(html: &str) -> String {
    let meta = UTF8_META;
    let mut html = std::borrow::Cow::Borrowed(html);
    let mut markup = CharsetMarkup::read(&html);
    let mut first = markup.first_declaration;
    for _ in 0..META_STRIP_PASSES {
        if markup.declarations.is_empty() {
            break;
        }
        let (stripped, place) = markup.strip(&html, first);
        (html, first) = (std::borrow::Cow::Owned(stripped), place);
        markup = CharsetMarkup::read(&html);
    }

    let wrapped = format!("<head>{meta}</head>");
    let (insert, tag) = if let Some(at) = first {
        (at, meta)
    } else if let Some(at) = markup.head_end {
        (at, meta)
    } else if let Some(at) = markup.html_end {
        (at, wrapped.as_str())
    } else {
        (document_start(&html), meta)
    };

    // Where the declaration ends once `inject_csp_meta` has removed every
    // policy tag ahead of it and written its own, of either setting.
    let ahead = &html[..insert];
    let policies_ahead = ahead.len() - strip_csp_meta(ahead).len();
    let declaration_end = insert + tag.find(meta).unwrap_or(0) + meta.len();
    let read = declaration_end.saturating_sub(policies_ahead) + longest_csp_meta_len()
        <= CHARSET_PRESCAN_BYTES;
    let (insert, tag) = if read {
        (insert, tag)
    } else {
        let start = document_start(&html);
        if start + longest_csp_meta_len() + meta.len() <= CHARSET_PRESCAN_BYTES {
            (start, meta)
        } else {
            (0, meta)
        }
    };
    format!("{}{}{}", &html[..insert], tag, &html[insert..])
}

/// The policy tag [`inject_csp_meta`] writes, under `remote_images` or not.
fn csp_meta_tag(remote_images: bool) -> String {
    format!(
        r#"<meta http-equiv="Content-Security-Policy" content="{}">"#,
        csp_policy(remote_images)
    )
}

/// The length of the longer of the two policy tags, which is the room
/// [`ensure_utf8_charset`] keeps ahead of its declaration.
fn longest_csp_meta_len() -> usize {
    csp_meta_tag(true).len().max(csp_meta_tag(false).len())
}

/// The Content-Security-Policy a browser rendition is shown under, as the
/// text of the policy: [`inject_csp_meta`] wraps it in a `<meta>` tag, and a
/// client that serves a rendition itself sends the same text as a header.
///
/// `remote_images` is `[reader] remote_images` of the configuration
/// ([`crate::config::ReaderConfig`], PERSO-352). It adds `https:` to
/// `img-src` and moves no other directive, so a newsletter's images load and
/// everything else stays blocked; a plaintext `http:` image is blocked in
/// both settings.
pub fn csp_policy(remote_images: bool) -> &'static str {
    if remote_images {
        "default-src 'none'; img-src data: https:; style-src 'unsafe-inline'; font-src data:; form-action 'none'; base-uri 'none'"
    } else {
        "default-src 'none'; img-src data:; style-src 'unsafe-inline'; font-src data:; form-action 'none'; base-uri 'none'"
    }
}

/// Inject a restrictive Content-Security-Policy `<meta>` tag into the browser
/// rendition so that opening it via `file://` cannot execute scripts, phone
/// home, or, unless `remote_images` allows them, load remote tracking pixels.
///
/// Policy rationale ([`csp_policy`] holds the text):
/// - `default-src 'none'`: everything not named below is blocked, so remote
///   stylesheets, fonts, iframes, media, scripts and fetches cannot load or
///   phone home (a CSS `background: url(...)` is as good a tracking pixel as
///   an `<img>`).
/// - `img-src data:`: remote (http/https) images -- i.e. tracking pixels --
///   are blocked. `data:` is what [`embed_inline_images`] rewrites every
///   `cid:` reference to before the file is written; a `cid:` URL that
///   survives (oversized part, Graph row with no RFC822) is unloadable in a
///   browser regardless of policy. With `remote_images` it is
///   `img-src data: https:`: the reader chose to see a newsletter's images,
///   from any `https:` host the mail names, and each request tells that host
///   the time, the reader's IP address and the User-Agent. A CSS
///   `background: url(...)` is governed by `img-src` too, so it loads over
///   `https:` as an `<img>` does, and inline CSS decides when: a media query
///   or a `:hover` rule reports the window size, the colour scheme or the
///   pointer by which image it fetches.
/// - `style-src 'unsafe-inline'`: the inline `<style>`/`style=` markup almost
///   every HTML email is laid out with; a remote stylesheet stays blocked.
/// - `font-src data:`: embedded fonts only.
/// - `form-action 'none'` / `base-uri 'none'`: these do not fall back to
///   `default-src`, so they are named: no form posts, no `<base>` rebasing.
///
/// `<meta http-equiv="refresh">` is outside CSP entirely (it would navigate
/// the tab to a remote URL), so every such tag is stripped as well, together
/// with the CSP tags below until neither is left: a refresh tag split around
/// a CSP tag is whole only once that tag is gone
/// ([`strip_refresh_and_csp_meta`]).
///
/// Any pre-existing CSP meta tag (e.g. supplied by the sender) is removed and
/// replaced with ours, so our policy always wins. (Even if a sender CSP
/// survived stripping, meta CSPs only intersect -- it could not weaken ours.)
/// Idempotent: re-rendering already-tagged HTML does not duplicate the tag,
/// and under the other setting it replaces it.
///
/// A mail that nests those tags past the limit of the stripping has every
/// `<meta` left in it written as text ([`strip_refresh_and_csp_meta`]), and
/// gets a UTF-8 declaration after the policy, both ahead of everything the
/// mail holds.
pub fn inject_csp_meta(html: &str, remote_images: bool) -> String {
    let meta = csp_meta_tag(remote_images);
    let html = match strip_refresh_and_csp_meta(html) {
        MetaStripped::TagsGone(html) => html,
        // Every `<meta` of this mail is text now, and with them the UTF-8
        // declaration each caller puts into it first (`ensure_utf8_charset`),
        // which a browser needs: it opens the file with no header to tell it
        // the encoding. A `&str` is UTF-8 whatever the caller did, so the
        // declaration is written here, after the policy and with it at the
        // very start, ahead of a doctype too. A browser looks for one in the
        // first 1024 bytes alone: the policy takes 174 of them at most, and
        // what the mail starts with, however long, comes after both. Its
        // doctype counts for nothing there, so such a mail is laid out as one
        // without a doctype is (quirks mode). Rendered again, the policy is
        // stripped and prepended and the declaration stays where it is, as a
        // mail's own does.
        MetaStripped::NoMetaTagLeft(html) => return format!("{meta}{UTF8_META}{html}"),
    };

    // Insertion strategy: PREPEND at the very start of the document (after a
    // leading doctype), never search for `<head>`/`<html>`. Searching is
    // spoofable: a crafted email can hide an earlier `<head>` inside a comment
    // (`<!--<head>-->`) or an attribute value, making a searched-in tag land
    // where the browser never sees it -- fully neutralizing the CSP.
    // Prepending is immune: during tree construction the HTML parser hoists a
    // `<meta>` seen before any `<head>`/`<body>` into the implicitly created
    // `<head>` (initial -> before-html -> before-head -> in-head reprocessing),
    // and any later explicit `<head>` start tag is ignored, so our tag is
    // always the first child of the real head and is always honored -- before
    // any attacker-controlled content is parsed. This also avoids computing
    // byte offsets on a lowercased copy (see `find_ascii_ci`).
    insert_at_document_start(&html, &meta)
}

/// The passes of [`strip_refresh_and_csp_meta`] that may each remove a tag.
/// A mail takes one pass for all its refresh tags and one for all its CSP
/// tags, and a rendition rendered again takes one; a further pass is needed
/// only for a tag written around another, one pass a layer, which no mail
/// program writes.
const META_STRIP_PASSES: usize = 8;

/// What [`strip_refresh_and_csp_meta`] made of a document.
enum MetaStripped<'a> {
    /// Neither stripping finds a tag in it, and nothing else was changed.
    TagsGone(std::borrow::Cow<'a, str>),
    /// The passes ran out: every `<meta` in it is text, whatever tag it was.
    NoMetaTagLeft(String),
}

/// `html` with no `<meta http-equiv="refresh">` tag ([`strip_meta_refresh`])
/// and no CSP meta tag ([`strip_csp_meta`]) left in it: ours from a previous
/// render, or the sender's.
///
/// The two strippings alternate until neither finds a tag (PERSO-353):
/// removing a tag joins the text around it, which can be the two halves of
/// another tag of either kind (`<me<meta CSP>ta http-equiv=refresh ...>`).
/// The refresh stripping repeats until a pass removes nothing, then the CSP
/// stripping takes one pass, and a pass of it that removes nothing ends the
/// work.
///
/// Each pass peels one layer of such a nesting, so a mail that nests the tags
/// thousands deep would cost a pass a layer, time quadratic in its size
/// (PERSO-354). The passes are therefore counted: a document that still
/// sheds a tag in pass [`META_STRIP_PASSES`] is hostile, and gets the `<` of
/// every `<meta` left in it written as `&lt;` instead. That leaves no meta
/// tag of any kind, so none of the two that matter, and it cannot put one
/// together: no `<` is added, and each `<` that stays was not followed by
/// `meta` and is not now, since the text after it is unchanged up to the
/// next `&lt;`. What was a tag shows as text, the UTF-8 declaration the
/// caller wrote into the mail included, which is why [`inject_csp_meta`]
/// writes one of its own beside its policy for such a document.
fn strip_refresh_and_csp_meta(html: &str) -> MetaStripped<'_> {
    use std::borrow::Cow;
    use std::sync::OnceLock;
    static META: OnceLock<regex::Regex> = OnceLock::new();

    let mut html = Cow::Borrowed(html);
    for _ in 0..META_STRIP_PASSES {
        let stripped = match strip_meta_refresh(&html) {
            Cow::Owned(stripped) => stripped,
            Cow::Borrowed(_) => match strip_csp_meta(&html) {
                Cow::Owned(stripped) => stripped,
                Cow::Borrowed(_) => return MetaStripped::TagsGone(html),
            },
        };
        html = Cow::Owned(stripped);
    }
    // Both strippings look for `<meta` in any ASCII case, and this folds
    // every such spelling.
    let meta = META.get_or_init(|| regex::Regex::new("(?i)<(meta)").expect("static meta regex"));
    MetaStripped::NoMetaTagLeft(meta.replace_all(&html, "&lt;$1").into_owned())
}

/// Remove every `<meta http-equiv="refresh" ...>` tag, case-insensitively and
/// whatever the attribute order or quoting, in one pass: `html` itself when
/// it holds none.
///
/// Each tag is consumed the way the HTML tokenizer does (see
/// [`scan_meta_attrs`]), never with a regex: a pattern that treats every quote
/// as opening a value matches nothing when an unquoted value carries a stray
/// quote (`content=0;url=x?a"b http-equiv=refresh`), while a browser reads
/// that quote as an ordinary character and honours the refresh.
///
/// Every `<meta` occurrence is examined, even one inside a comment, a
/// `<noscript>`/`<template>`, raw text or another tag's attribute value: the
/// scanner does not know the surrounding context, and skipping past a benign
/// "tag" that was really comment text (`<!-- <meta a=" --> <meta
/// http-equiv=refresh> " -->`) would hide the real one after it. Removing a
/// refresh tag the browser would not have honoured is harmless.
///
/// The `http-equiv` value is compared after decoding character references, as
/// a browser does, so `&#114;efresh` or `&#x52;efresh` is caught too.
///
/// Removing a tag joins the text around it, which can make a tag split
/// around it whole (`<me<meta http-equiv=refresh>ta ...>`), so the caller
/// repeats the pass until one removes nothing
/// ([`strip_refresh_and_csp_meta`]).
///
/// A refresh tag the document ends inside goes to the end of the document.
fn strip_meta_refresh(html: &str) -> std::borrow::Cow<'_, str> {
    // Overlapping scans share what they find, so the pass walks no stretch
    // of the document once per tag (see `MetaScanMemo`).
    let mut memo = MetaScanMemo::default();
    strip_meta_tags(html, |i| match scan_meta_attrs(html, i, &mut memo) {
        (end, true) => Some(end),
        (_, false) => None,
    })
}

/// Remove every `<meta http-equiv="Content-Security-Policy" ...>` tag in one
/// pass, as [`strip_meta_refresh`] removes a refresh tag: read the way the
/// HTML tokenizer reads it, whatever the order of its attributes, their
/// case, quoting, character references and the whitespace or `/` between
/// them, and wherever its `<meta` stands, a comment included (PERSO-412).
/// `html` itself when it holds none.
///
/// A tag the document ends inside stays: a browser reads no tag there, and
/// the text it leaves is what the mail had.
///
/// A sender's policy cannot widen ours, since the policies of a document
/// intersect, but it can narrow it: block the images `[reader]
/// remote_images` allows, or in the desktop reader the script of its bridge.
fn strip_csp_meta(html: &str) -> std::borrow::Cow<'_, str> {
    let mut memo = MetaScanMemo::default();
    strip_meta_tags(html, |i| match scan_meta_tag(html, i, is_csp, &mut memo) {
        (Some(end), true) => Some(end),
        _ => None,
    })
}

/// `html` without the `<meta` tags that `remove` gives an end for, called
/// with the index just past the `<meta` of each tag in turn: every `<meta`
/// occurrence, in any ASCII case, whose name ends there, including one in
/// another tag or a comment. The walk goes on past the end of a removed tag,
/// and right after the `<meta` of one that stays. `html` itself when none
/// goes.
fn strip_meta_tags(
    html: &str,
    mut remove: impl FnMut(usize) -> Option<usize>,
) -> std::borrow::Cow<'_, str> {
    let b = html.as_bytes();
    let mut out = String::new();
    let (mut copied, mut i) = (0, 0);
    while let Some(off) = find_ascii_ci(&html[i..], "<meta") {
        let start = i + off;
        i = start + "<meta".len();
        // The tag name must end here, or this is `<metafoo>`.
        if b.get(i)
            .is_some_and(|&c| !is_html_whitespace(c) && !matches!(c, b'/' | b'>'))
        {
            continue;
        }
        if let Some(end) = remove(i) {
            out.push_str(&html[copied..start]);
            (copied, i) = (end, end);
        }
    }
    if copied == 0 {
        return std::borrow::Cow::Borrowed(html);
    }
    out.push_str(&html[copied..]);
    std::borrow::Cow::Owned(out)
}

/// The whitespace of the HTML tokenizer.
fn is_html_whitespace(c: u8) -> bool {
    matches!(c, b'\t' | b'\n' | b'\x0c' | b'\r' | b' ')
}

/// What one pass of [`strip_meta_refresh`] or [`strip_csp_meta`] has found
/// so far, for the one `http-equiv` keyword that pass looks for. Tags
/// overlap: a `<meta` inside an attribute value of another is examined too,
/// and the two scans cover the same text, so each keeps what the next can
/// use.
///
/// With the two maps a pass costs time in proportion to the size of the
/// document, a logarithm for the lookups aside, because no stretch is walked
/// once per tag:
/// - the whitespace and `/` between attributes are walked from each place a
///   scan gets to them, the end of a name or of a value, and `attrs` holds
///   that place from then on, as it holds the name that follows;
/// - a name, with the whitespace after it and after its `=`, is walked from
///   its start, which `attrs` holds. It holds no whitespace or `/`, and `=`
///   as its first character alone, so a scan that starts inside it starts
///   right after a quote that closed a value, and a name has at most three
///   of those: the first of each kind, and the next of the kind the name
///   starts with or that follows its leading `=`;
/// - a quoted value runs from its quote to the next of that kind, so two of
///   a kind share no text;
/// - an unquoted value is the one case where the values of many tags end at
///   the same place, and `unquoted` holds that place;
/// - [`is_keyword`] reads a value no further than settles its answer.
#[derive(Default)]
struct MetaScanMemo {
    /// A position between two attributes, either where the whitespace and
    /// `/` before a name start or where the name starts, to the end of the
    /// tag from there (`None` when the document ends first) and whether an
    /// `http-equiv` attribute from there on reads the pass's keyword. From
    /// that position a scan is the same whichever tag it started in, so a
    /// document of many overlapping unclosed `<meta a="` scans in linear
    /// time, and so does one whose unquoted values all end where a long run
    /// of whitespace starts.
    attrs: std::collections::HashMap<usize, (Option<usize>, bool)>,
    /// The start of each unquoted value walked so far, to its end. Such a
    /// value ends at the next whitespace or `>` whatever is in it, a later
    /// `<meta` included, whose own unquoted value then ends at the same
    /// place.
    unquoted: std::collections::BTreeMap<usize, usize>,
}

impl MetaScanMemo {
    /// Where the unquoted value that starts at `i` ends: at the first
    /// whitespace or `>` from there, or at the end of input. No byte is
    /// walked twice in a pass: a value that starts inside a walked one ends
    /// where it does, and a walk that reaches the start of a walked one
    /// takes its end.
    fn unquoted_end(&mut self, b: &[u8], i: usize) -> usize {
        if let Some((_, &end)) = self.unquoted.range(..=i).next_back() {
            if i < end {
                return end;
            }
        }
        let (walked_from, walked_to) = self
            .unquoted
            .range(i..)
            .next()
            .map_or((b.len(), b.len()), |(&start, &end)| (start, end));
        let end = b[i..walked_from]
            .iter()
            .position(|&c| is_html_whitespace(c) || c == b'>')
            .map_or(walked_to, |p| i + p);
        self.unquoted.insert(i, end);
        end
    }
}

/// Walk the attributes of a start tag from `i` (just past its name) with the
/// HTML tokenizer's states ([`scan_meta_tag`]) and return the index one past
/// the closing `>` (the input length if the tag never closes) and whether an
/// `http-equiv` attribute reads `refresh`.
fn scan_meta_attrs(html: &str, i: usize, memo: &mut MetaScanMemo) -> (usize, bool) {
    let (end, refresh) = scan_meta_tag(html, i, is_refresh, memo);
    (end.unwrap_or(html.len()), refresh)
}

/// Walk the attributes of a start tag from `i` (just past its name) with the
/// HTML tokenizer's states and return the index one past the closing `>`
/// (`None` if the document ends first) and whether an `http-equiv`
/// attribute's value satisfies `reads`.
///
/// The states that matter: a name or an unquoted value ends at whitespace,
/// `/` (names only) or `>`, and any quote inside it is an ordinary character;
/// only a quote at the very start of a value opens a quoted value, which runs
/// to its matching quote whatever it contains; the tag ends at the first `>`
/// outside a quoted value. Duplicate attributes all count (a browser keeps
/// the first), which only ever removes more.
///
/// `memo` holds what the earlier scans of this pass found, with the same
/// `reads` ([`MetaScanMemo`]).
fn scan_meta_tag(
    html: &str,
    mut i: usize,
    reads: fn(&str) -> bool,
    memo: &mut MetaScanMemo,
) -> (Option<usize>, bool) {
    let b = html.as_bytes();
    let ws = is_html_whitespace;
    let skip_ws = |mut i: usize| {
        while i < b.len() && ws(b[i]) {
            i += 1;
        }
        i
    };
    // The positions between attributes on this path, in the order met: where
    // the whitespace and `/` before a name start, when there are any, and
    // then where the name starts. `last_match` is the index in `path` of
    // the start of the last attribute that satisfied `reads`.
    let mut path = Vec::new();
    let mut last_match = None;
    let (end, tail_match) = loop {
        // Before attribute name: whitespace and `/` separate attributes. The
        // unquoted values of many tags end at the same place, so a run of
        // separators is looked up before it is walked, and walked once.
        if let Some(&hit) = memo.attrs.get(&i) {
            break hit;
        }
        let before = i;
        while i < b.len() && (ws(b[i]) || b[i] == b'/') {
            i += 1;
        }
        if i > before {
            path.push(before);
            if let Some(&hit) = memo.attrs.get(&i) {
                break hit;
            }
        }
        match b.get(i) {
            None => break (None, false),
            Some(b'>') => break (Some(i + 1), false),
            _ => path.push(i),
        }
        // Attribute name: the first character may be `=`, quotes are ordinary.
        let name_start = i;
        i += 1;
        while i < b.len() && !ws(b[i]) && !matches!(b[i], b'/' | b'>' | b'=') {
            i += 1;
        }
        let name = &html[name_start..i];
        i = skip_ws(i);
        if b.get(i) != Some(&b'=') {
            continue; // a valueless attribute; `/`, `>` or the next name follows
        }
        i = skip_ws(i + 1);
        let value = match b.get(i) {
            Some(&q @ (b'"' | b'\'')) => {
                let start = i + 1;
                let close = b[start..]
                    .iter()
                    .position(|&c| c == q)
                    .map_or(b.len(), |p| start + p);
                i = (close + 1).min(b.len());
                &html[start..close]
            }
            _ => {
                // Unquoted (empty if `>` or the end comes first).
                let start = i;
                i = memo.unquoted_end(b, i);
                &html[start..i]
            }
        };
        if name.eq_ignore_ascii_case("http-equiv") && reads(value) {
            last_match = Some(path.len() - 1);
        }
    };
    for (idx, &pos) in path.iter().enumerate() {
        memo.attrs.insert(
            pos,
            (end, tail_match || last_match.is_some_and(|r| r >= idx)),
        );
    }
    (end, tail_match || last_match.is_some())
}

/// Whether an `http-equiv` value is the keyword `refresh` as a browser reads
/// it: character references decoded, whitespace around it dropped, whatever
/// the case.
///
/// The value is read no further than its first character that settles the
/// answer. An unquoted value can run through every later tag of the document,
/// and each of those tags has an unquoted value of its own that ends at the
/// same place, so decoding each of them whole costs the square of the size.
fn is_refresh(value: &str) -> bool {
    is_keyword(value, "refresh")
}

/// Whether an `http-equiv` value is the keyword `Content-Security-Policy` as
/// a browser reads it, the way [`is_refresh`] reads its keyword.
fn is_csp(value: &str) -> bool {
    is_keyword(value, "content-security-policy")
}

/// Whether an attribute value is `keyword` as a browser reads it, the way
/// [`is_refresh`] reads it.
fn is_keyword(value: &str, keyword: &str) -> bool {
    let mut chars = decoded_chars(value).skip_while(|c| c.is_whitespace());
    keyword.chars().all(|keyword| {
        chars
            .next()
            .is_some_and(|c| c.eq_ignore_ascii_case(&keyword))
    }) && chars.all(char::is_whitespace)
}

/// The characters of an HTML attribute value, with the character references
/// it may carry decoded: numeric ones (`&#114;`, `&#x72;`, with or without
/// the closing `;`, as a browser accepts in an attribute) and the named ones
/// that matter for a keyword compare (the XML five plus the whitespace
/// names). An unknown or malformed reference is kept verbatim.
fn decoded_chars(value: &str) -> impl Iterator<Item = char> + '_ {
    let mut rest = value;
    std::iter::from_fn(move || {
        if rest.starts_with('&') {
            if let (Some(c), used) = decode_one_ref(rest) {
                rest = &rest[used..];
                return Some(c);
            }
        }
        let c = rest.chars().next()?;
        rest = &rest[c.len_utf8()..];
        Some(c)
    })
}

/// Decode the reference `s` starts with (`s[0] == '&'`), returning the char
/// and the bytes consumed, or `None` when it is not a reference this knows.
fn decode_one_ref(s: &str) -> (Option<char>, usize) {
    let body = &s[1..];
    if let Some(num) = body.strip_prefix('#') {
        let (hex, digits) = match num.strip_prefix(['x', 'X']) {
            Some(h) => (true, h),
            None => (false, num),
        };
        let len = digits
            .bytes()
            .take_while(|b| {
                if hex {
                    b.is_ascii_hexdigit()
                } else {
                    b.is_ascii_digit()
                }
            })
            .count();
        if len == 0 {
            return (None, 0);
        }
        let radix = if hex { 16 } else { 10 };
        // An out-of-range or overlong value decodes to U+FFFD, as a browser does.
        let c = u32::from_str_radix(&digits[..len], radix)
            .ok()
            .and_then(char::from_u32)
            .filter(|&c| c != '\0')
            .unwrap_or('\u{FFFD}');
        let mut used = 1 + 1 + usize::from(hex) + len;
        if s[used..].starts_with(';') {
            used += 1;
        }
        return (Some(c), used);
    }
    const NAMED: &[(&str, char)] = &[
        ("amp;", '&'),
        ("lt;", '<'),
        ("gt;", '>'),
        ("quot;", '"'),
        ("apos;", '\''),
        ("Tab;", '\t'),
        ("NewLine;", '\n'),
        ("nbsp;", '\u{A0}'),
    ];
    for (name, c) in NAMED {
        if body.starts_with(name) {
            return (Some(*c), 1 + name.len());
        }
    }
    (None, 0)
}

/// Filename of the iMIP calendar sidecar saved in each invite's attachments
/// directory. A fixed name (rather than the sender's, which is often just
/// `invite.ics`/`meeting.ics` anyway) keeps lookup deterministic for later
/// RSVP/reconciliation tickets and avoids collisions with real attachments.
pub const CALENDAR_SIDECAR_NAME: &str = "invite.ics";

#[derive(Debug, Clone)]
pub struct FetchedEmail {
    /// The address headers of a raw message hold each mailbox as
    /// [`address_headers`] writes it; Graph's as `graph::format_recipient`
    /// writes it.
    pub from: String,
    pub to: String,
    pub cc: Option<String>,
    /// `Reply-To:` header when present (#0096). Received mail may carry
    /// it; the header pane surfaces it so a reply's real destination is visible.
    pub reply_to: Option<String>,
    /// `Bcc:` header when present (#0096). Almost always absent on
    /// received mail (stripped at delivery) but kept for Sent/self-copies.
    pub bcc: Option<String>,
    pub subject: String,
    pub date: String,
    pub body_text: String,
    pub html_body: Option<String>,
    /// Whether the attachment list is worth storing: the parsed MIME tree has
    /// a named part, or (Graph) the server claims an attachment or the HTML
    /// references an inline part by `cid:` URL.
    pub has_attachments: bool,
    /// What the server itself says about attachments, verbatim, for a backend
    /// that says something: Graph's `hasAttachments`, which is false for a
    /// message whose only attachments are inline images and true for one with
    /// an attached Outlook item or cloud link the store never holds
    /// (PERSO-165). `None` for IMAP and a parsed raw message, which carry no
    /// such claim.
    pub server_has_attachments: Option<bool>,
    pub message_id: Option<String>,
    pub attachments: Vec<AttachmentData>,
    /// What the server says has happened to this message: read, answered,
    /// forwarded (#TKT-0051). The parser cannot know any of it -- flags are
    /// mailbox state, not message bytes -- so it produces the empty set and
    /// the fetch fills it in from `FLAGS`.
    pub flags: crate::types::MessageFlags,
    /// Raw `text/calendar` payload (an iMIP invite), saved as a sidecar `.ics`
    /// next to the email. `None` when the email carries no calendar part.
    pub calendar_ics: Option<Vec<u8>>,
    /// Parsed `event:` frontmatter block, populated best-effort from
    /// `calendar_ics`. `None` when there is no calendar part or it was
    /// unparseable (the sidecar is still saved in the latter case).
    pub event: Option<crate::types::EventFrontmatter>,
}

#[derive(Debug, Clone)]
pub struct AttachmentData {
    pub filename: String,
    pub content: Vec<u8>,
    /// Content-ID (from the `Content-ID` header), used for inline images (`cid:` references).
    pub content_id: Option<String>,
}

pub fn html_to_plain(html: &str) -> String {
    html2text::config::plain()
        .use_doc_css()
        .no_table_borders()
        .no_link_wrapping()
        .string_from_read(html.as_bytes(), 10_000)
        .unwrap_or_else(|_| html.to_string())
}

/// Does this string look like HTML rather than Markdown/plain text?
///
/// A signature source is stored verbatim in config (#0099); it may be a
/// Markdown snippet or, as here, an HTML file. The editor must never show raw
/// HTML (#0102 follow-up), so the resolver converts HTML sources to Markdown
/// first. Detection is a tag sniff: a `<tag` / `</tag` for a known inline or
/// block element. Markdown autolinks (`<https://...>`, `<a@b.c>`) do not match
/// because the first character after `<` is not a letter that names a tag we
/// recognise, and even if a rare one did the conversion below is a no-op on
/// text with no real tags.
pub fn looks_like_html(s: &str) -> bool {
    use std::sync::OnceLock;
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    RE.get_or_init(|| {
        regex::Regex::new(
            r"(?i)<\s*/?\s*(p|br|a|div|span|strong|b|em|i|u|ul|ol|li|table|tr|td|th|h[1-6]|font|img|blockquote|hr|pre|code)(\s|>|/)",
        )
        .expect("static signature-HTML detection regex")
    })
    .is_match(s)
}

/// The mark a draft's copy in the server's Drafts folder ends its HTML part
/// with (#0143): the SHA-256 of the draft file the copy was written from, and
/// of the carried source when the copy's headers carry one.
///
/// HTML comments survive mp's own APPEND on both servers and are dropped by
/// every foreign edit (the probe of 2026-10-20), so a copy that still ends with
/// the mark is exactly the file mp pushed, and a copy without it was edited
/// elsewhere and is converted from its HTML ([`draft_html_to_markdown`]).
/// The mark holds hashes and nothing else: a copy sent unedited from another
/// client reaches its recipients with its HTML part, and the draft's own file
/// (Bcc, private frontmatter) must never ride in it.
const DRAFT_COPY_TAG: &str = "mp:copy v2";

/// What a copy's mark says: the hash of the draft file it was written from,
/// and of the source its headers carry, if they carry one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DraftCopyMark {
    pub file_hash: String,
    pub source_hash: Option<String>,
}

/// The comment that marks a copy written from a file hashing to `file_hash`,
/// whose headers carry a source hashing to `source_hash`.
pub fn draft_copy_comment(file_hash: &str, source_hash: Option<&str>) -> String {
    match source_hash {
        Some(source) => format!("<!-- {DRAFT_COPY_TAG} file={file_hash} src={source} -->"),
        None => format!("<!-- {DRAFT_COPY_TAG} file={file_hash} -->"),
    }
}

/// The mark a copy's HTML ends with, `None` when it has none.
///
/// Only mp's own mark counts: the last comment of the part, followed by
/// nothing but closing tags. A reply embeds the original's HTML verbatim, so a
/// mark a sender planted in it sits above mp's own and is never read.
pub fn draft_copy_mark(html: &str) -> Option<DraftCopyMark> {
    let start = html.rfind("<!--")?;
    let rest = &html[start + 4..];
    let end = rest.find("-->")?;
    if !only_closing_tags(&rest[end + 3..]) {
        return None;
    }
    let mut fields = rest[..end].split_whitespace();
    if fields.next()? != "mp:copy" || fields.next()? != "v2" {
        return None;
    }
    let is_hash = |h: &str| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit());
    let file_hash = fields
        .next()?
        .strip_prefix("file=")
        .filter(|h| is_hash(h))?;
    let source_hash = match fields.next() {
        Some(field) => Some(field.strip_prefix("src=").filter(|h| is_hash(h))?),
        None => None,
    };
    if fields.next().is_some() {
        return None;
    }
    Some(DraftCopyMark {
        file_hash: file_hash.to_ascii_lowercase(),
        source_hash: source_hash.map(str::to_ascii_lowercase),
    })
}

/// Whether `tail` is whitespace and closing tags only.
fn only_closing_tags(tail: &str) -> bool {
    let mut rest = tail.trim_start();
    while !rest.is_empty() {
        let Some(after) = rest.strip_prefix("</") else {
            return false;
        };
        let Some(close) = after.find('>') else {
            return false;
        };
        if !after[..close]
            .trim()
            .bytes()
            .all(|b| b.is_ascii_alphanumeric())
        {
            return false;
        }
        rest = after[close + 1..].trim_start();
    }
    true
}

/// `html` with every comment that names one of mp's carriers (`mp:copy`, and
/// the `mp:source` of the first builds) renamed, so HTML embedded in a draft,
/// a quoted original or a forwarded message, can never pass for mp's own mark
/// (#0143). The text outside comments is left as it is.
pub fn neutralize_draft_marks(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(start) = rest.find("<!--") {
        out.push_str(&rest[..start]);
        let comment = &rest[start..];
        let end = comment.find("-->").map_or(comment.len(), |at| at + 3);
        out.push_str(
            &comment[..end]
                .replace("mp:copy", "mp-quoted-copy")
                .replace("mp:source", "mp-quoted-source"),
        );
        rest = &comment[end..];
    }
    out.push_str(rest);
    out
}

/// Where a draft's own text ends in the HTML of its server copy (#0143): mp's
/// quote marker when the comment survived, Apple Mail's cited block quote,
/// Outlook's reply header (`divRplyFwdMsg`), its append-on-send block,
/// Outlook mobile's quoted-message container
/// (`mail-editor-reference-message-container`), or the bordered block
/// Outlook opens a quoted header with ([`quoted_header_block`]), whichever
/// comes first. `None` for a draft that quotes nothing.
pub fn draft_reply_boundary(html: &str) -> Option<usize> {
    let lower = html.to_ascii_lowercase();
    let mut found: Vec<usize> = Vec::new();
    for marker in ["<!-- mp:quote -->", "<blockquote type=\"cite\""] {
        if let Some(at) = lower.find(marker) {
            found.push(at);
        }
    }
    for id in [
        "id=\"divrplyfwdmsg\"",
        "id=divrplyfwdmsg",
        "id=\"appendonsend\"",
        "id=appendonsend",
        "id=\"mail-editor-reference-message-container\"",
        "id=mail-editor-reference-message-container",
    ] {
        if let Some(at) = lower.find(id) {
            // The tag the attribute sits in starts the boundary.
            found.push(lower[..at].rfind('<').unwrap_or(at));
        }
    }
    found.extend(quoted_header_block(&lower));
    found.into_iter().min()
}

/// The labels a quoted header block opens with, by the language Outlook
/// writes it in: the sender, then the date.
const QUOTED_FROM: [&str; 5] = ["from:", "von:", "de :", "de:", "da:"];
const QUOTED_SENT: [&str; 6] = [
    "sent:",
    "gesendet:",
    "date:",
    "datum:",
    "envoyé :",
    "inviato:",
];

/// The first `<div>` of `lower` (lowercased HTML) whose style draws a top
/// border and whose text opens with a sender label followed by a date label
/// (`From:` and `Sent:`, `Von:` and `Gesendet:`): the header block Outlook
/// puts above a quoted message when it writes no `divRplyFwdMsg`. A bordered
/// block of the draft's own text does not open with those labels.
fn quoted_header_block(lower: &str) -> Option<usize> {
    let mut from = 0;
    while let Some(rel) = lower[from..].find("<div") {
        let start = from + rel;
        from = start + 4;
        let Some(close) = lower[start..].find('>') else {
            break;
        };
        let tag = &lower[start..start + close];
        let bordered = tag.contains("border-top:")
            || (tag.contains("border-style") && tag.contains("solid none none"));
        if !bordered {
            continue;
        }
        // The block's first few hundred characters of text, tags dropped.
        let mut text = String::new();
        let mut in_tag = false;
        for c in lower[start + close + 1..].chars().take(600) {
            match c {
                '<' => in_tag = true,
                '>' => in_tag = false,
                c if !in_tag => text.push(c),
                _ => {}
            }
        }
        let text = text.replace("&nbsp;", " ").replace('\u{a0}', " ");
        let opened = text.trim_start();
        let sender = QUOTED_FROM.iter().any(|label| opened.starts_with(label));
        let dated = QUOTED_SENT.iter().any(|label| opened.contains(label));
        if sender && dated {
            return Some(start);
        }
    }
    None
}

/// The Markdown of a draft's own text in the HTML of a server copy edited in
/// Outlook, Apple Mail or the Proton app (#0143): the part above
/// [`draft_reply_boundary`], through `htmd` (CommonMark with GFM tables,
/// escaping and nested block quotes), with `<head>`, `<style>` and
/// `<script>` skipped, Word's fake list bullets turned into Markdown items and
/// trailing non-breaking spaces trimmed.
///
/// [`html_to_plain`] stays the renderer of received mail; this one keeps the
/// structure a draft's Markdown has.
pub fn draft_html_to_markdown(html: &str) -> String {
    let own = match draft_reply_boundary(html) {
        Some(at) => &html[..at],
        None => html,
    };
    html_fragment_to_markdown(own)
}

/// [`draft_html_to_markdown`] of the whole of `html`, quote and all: what
/// the quoted thread of a draft started in another client becomes below its
/// quote marker when the draft is imported.
pub fn html_fragment_to_markdown(own: &str) -> String {
    // The list and rule markers a draft written in mp uses: `- ` items with
    // one space, as a person types them.
    let options = htmd::options::Options {
        bullet_list_marker: htmd::options::BulletListMarker::Dash,
        ul_bullet_spacing: 1,
        ol_number_spacing: 1,
        hr_style: htmd::options::HrStyle::Dashes,
        ..Default::default()
    };
    let converter = htmd::HtmlToMarkdown::builder()
        .options(options)
        .skip_tags(vec!["head", "style", "script", "title", "meta"])
        .build();
    let markdown = converter
        .convert(own)
        .unwrap_or_else(|_| html_to_plain(own));
    let mut lines: Vec<String> = Vec::new();
    for line in markdown.lines() {
        let line = line.trim_end_matches(|c: char| c == '\u{a0}' || c.is_whitespace());
        // Word writes a list as paragraphs whose bullet is a character of
        // their own (`·`, `o`, `§` in Symbol and Wingdings), which arrive as
        // text: a Markdown list item is what the draft meant.
        let trimmed = line.trim_start_matches('\u{a0}').trim_start();
        let line = match trimmed.chars().next() {
            Some(bullet @ ('·' | '•' | '▪' | '§'))
                if trimmed[bullet.len_utf8()..].starts_with(|c: char| c.is_whitespace()) =>
            {
                format!("- {}", trimmed[bullet.len_utf8()..].trim_start())
            }
            _ => line.to_string(),
        };
        let blank = line.trim().is_empty();
        if blank && lines.last().is_some_and(|last: &String| last.is_empty()) {
            continue;
        }
        lines.push(if blank { String::new() } else { line });
    }
    lines.join("\n").trim().to_string()
}

/// Convert a small snippet of HTML to Markdown, preserving links as
/// `[text](url)` and line breaks.
///
/// This is deliberately narrow: signatures and other short snippets, not
/// arbitrary documents. It handles anchors, `<br>`, paragraph/`<div>` breaks,
/// bold (`<strong>`/`<b>`) and italic (`<em>`/`<i>`), strips every other tag,
/// and decodes the common HTML entities. `<br>` becomes a Markdown hard break
/// (two trailing spaces) so the line structure survives `markdown_to_html`
/// rather than collapsing into one soft-wrapped paragraph.
pub fn html_to_markdown(html: &str) -> String {
    use std::sync::OnceLock;
    static ANCHOR: OnceLock<regex::Regex> = OnceLock::new();
    static BOLD: OnceLock<regex::Regex> = OnceLock::new();
    static ITALIC: OnceLock<regex::Regex> = OnceLock::new();
    static BR: OnceLock<regex::Regex> = OnceLock::new();
    static BLOCK_END: OnceLock<regex::Regex> = OnceLock::new();
    static IMG: OnceLock<regex::Regex> = OnceLock::new();
    static IMG_ALT: OnceLock<regex::Regex> = OnceLock::new();
    static TAG: OnceLock<regex::Regex> = OnceLock::new();
    static BLANKS: OnceLock<regex::Regex> = OnceLock::new();

    let s = html.replace("\r\n", "\n").replace('\r', "\n");

    let anchor = ANCHOR.get_or_init(|| {
        regex::Regex::new(r#"(?is)<a\b[^>]*?href\s*=\s*["']([^"']*)["'][^>]*>(.*?)</a>"#)
            .expect("static anchor regex")
    });
    let s = anchor.replace_all(&s, "[$2]($1)").into_owned();

    let bold = BOLD.get_or_init(|| {
        regex::Regex::new(r"(?is)</?(strong|b)\b[^>]*>").expect("static bold regex")
    });
    let s = bold.replace_all(&s, "**").into_owned();

    let italic = ITALIC
        .get_or_init(|| regex::Regex::new(r"(?is)</?(em|i)\b[^>]*>").expect("static italic regex"));
    let s = italic.replace_all(&s, "*").into_owned();

    // `<br>` -> Markdown hard break; swallow trailing whitespace so the source's
    // own newline after the tag does not add a blank line.
    let br =
        BR.get_or_init(|| regex::Regex::new(r"(?is)<br\s*/?>[ \t]*\n?").expect("static br regex"));
    let s = br.replace_all(&s, "  \n").into_owned();

    // Paragraph / div close -> blank line.
    let block_end = BLOCK_END
        .get_or_init(|| regex::Regex::new(r"(?is)</(p|div)>").expect("static block regex"));
    let s = block_end.replace_all(&s, "\n\n").into_owned();

    // `<img src="...">` -> Markdown image so logos survive the tag strip.
    let img = IMG.get_or_init(|| {
        regex::Regex::new(r#"(?is)<img\b[^>]*?src\s*=\s*["']([^"']*)["'][^>]*/?>"#)
            .expect("static img regex")
    });
    let img_alt = IMG_ALT.get_or_init(|| {
        regex::Regex::new(r#"(?is)\balt\s*=\s*["']([^"']*)["']"#).expect("static img alt regex")
    });
    let s = img
        .replace_all(&s, |caps: &regex::Captures| {
            let src = &caps[1];
            let alt = img_alt
                .captures(&caps[0])
                .map(|a| a[1].to_string())
                .unwrap_or_default();
            format!("![{alt}]({src})")
        })
        .into_owned();

    // Drop every remaining tag.
    let tag = TAG.get_or_init(|| regex::Regex::new(r"(?is)<[^>]+>").expect("static tag regex"));
    let s = tag.replace_all(&s, "").into_owned();

    let s = s
        .replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&amp;", "&");

    // Collapse runs of 3+ newlines (a hard break's `  \n` counts as one) down to
    // a single paragraph break, then trim the ends.
    let blanks = BLANKS.get_or_init(|| regex::Regex::new(r"\n{3,}").expect("static blanks regex"));
    blanks.replace_all(&s, "\n\n").trim().to_string()
}

/// Recursively collect the first text/plain and text/html parts from a parsed email.
/// A part that is an attachment is never a body candidate: an HTML-only message
/// carrying a `.txt` attachment would otherwise show the attachment as its body.
pub fn extract_body_parts(parsed: &mailparse::ParsedMail) -> (Option<String>, Option<String>) {
    if is_attachment_part(parsed) {
        return (None, None);
    }

    if parsed.ctype.mimetype == "text/plain" {
        let body = parsed.get_body().unwrap_or_default();
        if !body.is_empty() {
            return (Some(body), None);
        }
    }

    if parsed.ctype.mimetype == "text/html" {
        let body = parsed.get_body().unwrap_or_default();
        if !body.is_empty() {
            return (None, Some(body));
        }
    }

    let mut plain = None;
    let mut html = None;

    for sub in &parsed.subparts {
        let (sub_plain, sub_html) = extract_body_parts(sub);
        if plain.is_none() {
            plain = sub_plain;
        }
        if html.is_none() {
            html = sub_html;
        }
        if plain.is_some() && html.is_some() {
            break;
        }
    }

    (plain, html)
}

/// Extract body text from a parsed email.
/// Returns (plain_text, Option<html_body>).
pub fn extract_body_text(parsed: &mailparse::ParsedMail) -> (String, Option<String>) {
    let (plain, html) = extract_body_parts(parsed);

    if let Some(plain_text) = plain {
        (plain_text, html)
    } else if let Some(ref html_text) = html {
        (html_to_plain(html_text), html)
    } else {
        (String::new(), None)
    }
}

/// The HTML body of a raw message, the `html_body` that
/// [`parse_rfc822_to_fetched_email`] answers, without the rest of its work.
///
/// A reader asking for the markup needs neither the attachments decoded, nor
/// the calendar part parsed, nor an HTML-only message flattened to text, and
/// on a newsletter with a few attachments those are most of the parse.
pub fn html_body_of(raw: &[u8]) -> Option<String> {
    let parsed = parse_mail(raw).ok()?;
    extract_body_parts(&parsed).1
}

/// Check whether a MIME part should be treated as an attachment.
/// Matches: explicit `Content-Disposition: attachment`, inline images,
/// inline non-text parts that carry a filename (e.g. inline PDFs), and any
/// `.ics`/`text/calendar` part (so a non-invite calendar export is preserved as
/// a regular attachment; the single iMIP invite part is excluded separately by
/// the caller, which parses payloads to find it).
fn is_attachment_part(part: &mailparse::ParsedMail) -> bool {
    // A calendar part is only special when it is the actual iMIP invite lifted
    // to the sidecar; that exclusion happens in `collect_attachments` (it needs
    // the decoded payload). Every other `.ics`/`text/calendar` part is preserved
    // as a regular attachment (keeping its original filename, or a synthesized
    // `inline-N.ics` when it has none) so no calendar bytes are ever dropped.
    if is_calendar_part(part) {
        return true;
    }
    let disposition = part.get_content_disposition();
    if disposition.disposition == mailparse::DispositionType::Attachment {
        return true;
    }
    if disposition.disposition == mailparse::DispositionType::Inline {
        // Inline images (referenced via cid: in HTML).
        if part.ctype.mimetype.starts_with("image/") {
            return true;
        }
        // Inline non-text parts with a filename are effectively attachments
        // (e.g. PDFs sent with Content-Disposition: inline).
        if !part.ctype.mimetype.starts_with("text/")
            && !part.ctype.mimetype.starts_with("multipart/")
        {
            let has_filename = disposition.params.contains_key("filename")
                || part.ctype.params.contains_key("name");
            if has_filename {
                return true;
            }
        }
    }
    false
}

pub fn has_attachments(parsed: &mailparse::ParsedMail) -> bool {
    let invite = extract_calendar_ics(parsed);
    let mut skip = SkipInvite::new(invite.as_deref());
    has_attachments_inner(parsed, &mut skip)
}

fn has_attachments_inner(parsed: &mailparse::ParsedMail, skip: &mut SkipInvite) -> bool {
    for sub in &parsed.subparts {
        if is_attachment_part(sub) && !skip.is_invite(sub) {
            return true;
        }
        if has_attachments_inner(sub, skip) {
            return true;
        }
    }
    false
}

/// Extract all attachments from a parsed email, recursing through MIME subparts.
/// The single iMIP invite part (lifted to the `.ics` sidecar) is excluded so it
/// is not also stored as a regular attachment; every other `.ics`/calendar part
/// is preserved.
pub fn extract_attachments(parsed: &mailparse::ParsedMail) -> Vec<AttachmentData> {
    let mut attachments = Vec::new();
    let mut counter = 0usize;
    let invite = extract_calendar_ics(parsed);
    let mut skip = SkipInvite::new(invite.as_deref());
    collect_attachments(parsed, &mut attachments, &mut counter, &mut skip);
    attachments
}

/// Tracks the single iMIP invite part to exclude from the attachment list. The
/// invite is identified by its decoded payload bytes; only the FIRST calendar
/// part matching those bytes is skipped (matching `extract_calendar_ics`, which
/// returns the first invite in the same traversal order).
struct SkipInvite<'a> {
    invite_bytes: Option<&'a [u8]>,
    skipped: bool,
}

impl<'a> SkipInvite<'a> {
    fn new(invite_bytes: Option<&'a [u8]>) -> Self {
        SkipInvite {
            invite_bytes,
            skipped: false,
        }
    }

    /// Returns true (once) for the part whose decoded body is the iMIP invite.
    fn is_invite(&mut self, part: &mailparse::ParsedMail) -> bool {
        if self.skipped {
            return false;
        }
        let Some(bytes) = self.invite_bytes else {
            return false;
        };
        if is_calendar_part(part) && part.get_body_raw().ok().as_deref() == Some(bytes) {
            self.skipped = true;
            return true;
        }
        false
    }
}

fn collect_attachments(
    parsed: &mailparse::ParsedMail,
    attachments: &mut Vec<AttachmentData>,
    counter: &mut usize,
    skip: &mut SkipInvite,
) {
    if is_attachment_part(parsed) && !skip.is_invite(parsed) {
        let disposition = parsed.get_content_disposition();
        let filename = disposition
            .params
            .get("filename")
            .or_else(|| parsed.ctype.params.get("name"))
            .cloned()
            .unwrap_or_else(|| {
                *counter += 1;
                let ext = mime_ext_for(&parsed.ctype.mimetype);
                format!("inline-{}.{}", counter, ext)
            });
        let filename = sanitize_attachment_filename(&filename);
        let content_id = parsed
            .headers
            .iter()
            .find(|h| h.get_key().eq_ignore_ascii_case("Content-ID"))
            .map(|h| {
                let val = h.get_value();
                // Strip angle brackets: <id@host> -> id@host
                val.trim_start_matches('<')
                    .trim_end_matches('>')
                    .to_string()
            });
        if let Ok(content) = parsed.get_body_raw() {
            attachments.push(AttachmentData {
                filename,
                content,
                content_id,
            });
        }
    }
    for sub in &parsed.subparts {
        collect_attachments(sub, attachments, counter, skip);
    }
}

/// Recursively find the first calendar part that is an actual iMIP invite --
/// i.e. its decoded payload parses as a `VCALENDAR` carrying a `METHOD` property
/// (REQUEST/REPLY/CANCEL/...) -- and return its raw decoded bytes. Matches both
/// inline `text/calendar` parts and `.ics` attachments. A calendar part without
/// a `METHOD` (e.g. a plain `.ics` export) is NOT an invite and is left to the
/// regular attachment path with its original filename.
pub fn extract_calendar_ics(parsed: &mailparse::ParsedMail) -> Option<Vec<u8>> {
    if is_calendar_part(parsed) {
        if let Ok(raw) = parsed.get_body_raw() {
            if !raw.is_empty() && crate::calendar::is_imip_invite(&raw) {
                return Some(raw);
            }
        }
    }
    for sub in &parsed.subparts {
        if let Some(ics) = extract_calendar_ics(sub) {
            return Some(ics);
        }
    }
    None
}

/// Whether a MIME part is an iMIP calendar payload (inline or `.ics` attachment).
fn is_calendar_part(part: &mailparse::ParsedMail) -> bool {
    if crate::calendar::is_calendar_mimetype(&part.ctype.mimetype) {
        return true;
    }
    // Some senders attach the invite as application/octet-stream named *.ics.
    let filename = part
        .get_content_disposition()
        .params
        .get("filename")
        .or_else(|| part.ctype.params.get("name"))
        .cloned();
    filename
        .as_deref()
        .map(crate::calendar::is_ics_filename)
        .unwrap_or(false)
}

/// Map a MIME type to a reasonable file extension.
fn mime_ext_for(mime: &str) -> &str {
    match mime {
        "image/png" => "png",
        "image/jpeg" | "image/jpg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/svg+xml" => "svg",
        "image/bmp" => "bmp",
        "text/calendar" | "application/ics" => "ics",
        _ => "bin",
    }
}

pub fn sanitize_attachment_filename(name: &str) -> String {
    let name = name.replace(['/', '\\', '\0'], "_");
    let name: String = name.chars().filter(|c| !c.is_control()).collect();
    let name = name.trim().to_string();
    if name.is_empty() {
        "attachment.bin".to_string()
    } else {
        cut_name(&name).to_string()
    }
}

/// `name`, or the first `name_1`, `name_2`, ... this call has not used yet.
///
/// Every writer of a message's parts into one directory runs its names
/// through this, a stored row's and a server copy's alike: two parts sent
/// under one name (two `Scan.pdf`, Outlook's `image001.png` from different
/// parts) are two files, not one file written twice.
///
/// Collisions are resolved against the names written by this call only, not
/// against what is on disk: the temp directory a row is materialised into is
/// rewritten before every open, and a disk-based rule would grow a `_1` copy
/// on each one.
pub fn unique_in(name: String, used: &[String]) -> String {
    if !used.contains(&name) {
        return name;
    }
    let path = Path::new(&name);
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let ext = path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    for counter in 1u32.. {
        let candidate = format!("{stem}_{counter}{ext}");
        if !used.contains(&candidate) {
            return candidate;
        }
    }
    unreachable!("the counter is exhausted only after 4 billion identical names")
}

/// The file name of an export: `<YYYY-MM-DD>_<subject>.eml`.
///
/// The date is the `Date:` header's own calendar day, as a reader of the
/// message sees it; a header that does not parse drops the prefix rather than
/// inventing a day. The subject keeps its spaces and its case, since the file
/// is usually attached to another mail and its name is what the recipient
/// reads; the characters a file system or a mail client refuses in a name are
/// dropped, and a separator becomes `-`. An empty subject is `message`, and a
/// long one is cut as an attachment's name is ([`cut_name`]), by bytes
/// on a char boundary.
pub fn eml_name(subject: &str, date: Option<&str>) -> String {
    let cleaned: String = subject
        .chars()
        .filter_map(|c| match c {
            '/' | '\\' => Some('-'),
            ':' | '*' | '?' | '"' | '<' | '>' | '|' => None,
            c if c.is_control() => Some(' '),
            c => Some(c),
        })
        .collect();
    let cleaned = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let cleaned = cleaned.trim_matches(|c: char| c == '.' || c.is_whitespace());
    let stem = if cleaned.is_empty() {
        "message"
    } else {
        cut_name(cleaned).trim_end()
    };
    let day = date
        .and_then(|d| chrono::DateTime::parse_from_rfc2822(d.trim()).ok())
        .map(|d| d.format("%Y-%m-%d").to_string());
    match day {
        Some(day) => format!("{day}_{stem}.eml"),
        None => format!("{stem}.eml"),
    }
}

/// Sanitize a Message-ID for use as a directory name.
/// Strips angle brackets, replaces path-unsafe characters with `_`, drops control
/// chars, trims, and truncates to 200 bytes (UTF-8-safe). If the result is empty,
/// returns `unknown-mid-<sha256[:16]>` of the original input.
pub fn sanitize_message_id_for_path(mid: &str) -> String {
    use sha2::{Digest, Sha256};

    let trimmed = mid.trim().trim_start_matches('<').trim_end_matches('>');
    let replaced: String = trimmed
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\' | ':' | '\0') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let cleaned = replaced.trim().to_string();
    if cleaned.is_empty() {
        let mut hasher = Sha256::new();
        hasher.update(mid.as_bytes());
        let digest = hasher.finalize();
        let hex: String = digest
            .iter()
            .take(8)
            .map(|b| format!("{:02x}", b))
            .collect();
        return format!("unknown-mid-{}", hex);
    }
    cut_name(&cleaned).to_string()
}

/// Return the per-account stable attachments directory for a Message-ID:
/// `<account_dir>/attachments/<sanitized-message-id>/`.
pub fn stable_attachments_dir(account_dir: &Path, message_id: &str) -> PathBuf {
    account_dir
        .join("attachments")
        .join(sanitize_message_id_for_path(message_id))
}

/// The temp directory a message's files are materialised into, created
/// private to the current user.
///
/// One function for both halves of the product: `mp attachment open` and the list's `o`
/// put the same message's files in the same place, and the bytes are
/// rewritten before every open, so a directory two accounts share (row ids
/// are per-account) never hands the opener a stale file -- only the paths
/// just written are returned. `stem` keys it: the row id for a stored
/// message, `search-<n>` for a hit that resolved to no row.
///
/// The name is predictable, so the directory is not trusted: on a shared host
/// `$TMPDIR` is world-writable, and a directory (or a symlink to one) an
/// attacker created first would otherwise receive the message bytes. It is
/// created 0o700, a pre-existing one must be a real directory owned by this
/// user, and a loose mode left by an older build is tightened rather than
/// used.
pub fn materialisation_dir(stem: &str) -> Result<PathBuf> {
    let dir = materialisation_root().join(format!("mailypoppins-{stem}"));
    create_private_dir(&dir)?;
    Ok(dir)
}

/// The directory message files are materialised under: `$TMPDIR` in a real
/// run, a per-thread directory in a test binary.
///
/// The test seam is here rather than in `$TMPDIR` (#0077): overriding the
/// variable is a process-global write that every parallel `tempfile::tempdir()`
/// reads, and the per-row directory name is otherwise the very path a live
/// `mp attachment open` of that row uses. Keying the root on the test thread also keeps
/// two tests that materialise the same row id off each other's files.
fn materialisation_root() -> PathBuf {
    #[cfg(any(test, feature = "test-support"))]
    {
        test_temp_root()
    }
    #[cfg(not(any(test, feature = "test-support")))]
    {
        std::env::temp_dir()
    }
}

/// Per-run, per-thread materialisation root for the test binary, under
/// [`crate::config::test_env::run_root`], which a later run with the same pid
/// never shares (PERSO-410).
///
/// Never removed while the process runs: another thread may still be reading
/// under it. A later run prunes it after a day, and everything lands under one
/// `mailypoppins-tests/` parent, so all leftovers are
/// `rm -rf "${TMPDIR:-/tmp}/mailypoppins-tests"`.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub fn test_temp_root() -> PathBuf {
    let thread = std::thread::current();
    let key = match thread.name() {
        Some(name) => name
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect::<String>(),
        None => format!("{:?}", thread.id())
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .collect::<String>(),
    };
    let dir = crate::config::test_env::run_root().join(key);
    std::fs::create_dir_all(&dir).expect("test temp root");
    dir
}

#[cfg(unix)]
fn create_private_dir(dir: &Path) -> Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};

    match fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => return Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => {
            return Err(anyhow::anyhow!("creating {}: {e}", dir.display()));
        }
    }
    // `symlink_metadata`, not `metadata`: a symlink pointing at a directory
    // someone else owns must be rejected, not followed.
    let meta =
        fs::symlink_metadata(dir).map_err(|e| anyhow::anyhow!("reading {}: {e}", dir.display()))?;
    if !meta.is_dir() {
        anyhow::bail!(
            "{} exists and is not a directory; refusing to materialise message files there",
            dir.display()
        );
    }
    // Safe: getuid() is always defined on POSIX, never fails.
    let uid = unsafe { libc_getuid() };
    if meta.uid() != uid {
        anyhow::bail!(
            "{} is owned by another user; refusing to materialise message files there",
            dir.display()
        );
    }
    if meta.permissions().mode() & 0o077 != 0 {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
            .map_err(|e| anyhow::anyhow!("restricting {} to 0700: {e}", dir.display()))?;
    }
    Ok(())
}

#[cfg(unix)]
extern "C" {
    #[link_name = "getuid"]
    fn libc_getuid() -> u32;
}

#[cfg(not(unix))]
fn create_private_dir(dir: &Path) -> Result<()> {
    // WSL is unix; native Windows is not a target, so there is no mode to set.
    fs::create_dir_all(dir).map_err(|e| anyhow::anyhow!("creating {}: {e}", dir.display()))
}

/// The desktop's "open with the default application" command: `open` on
/// macOS, `xdg-open` everywhere else (Linux, the BSDs).
fn system_opener() -> &'static str {
    if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    }
}

/// Open a file with the system default application.
///
/// The opener is spawned, never waited on in the caller: the TUI calls this
/// from its draw loop, which must not block on a viewer, and every stdio is
/// null so nothing the opener or the viewer prints lands on a raw-mode
/// screen. A detached thread reaps the child so it does not linger as a
/// zombie. Only a failure to start the opener is reported.
pub fn open_file_with_system(path: &Path) -> Result<()> {
    use std::process::{Command, Stdio};
    let opener = system_opener();
    let mut child = Command::new(opener)
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| anyhow::anyhow!("Failed to run '{opener}': {e}"))?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// Copy an attachment file to `dest_dir`, returning the final path.
/// If a file with the same name already exists, appends `_1`, `_2`, etc.
pub fn save_attachment(source: &Path, dest_dir: &Path) -> Result<PathBuf> {
    fs::create_dir_all(dest_dir)?;

    let file_name = source
        .file_name()
        .ok_or_else(|| anyhow::anyhow!("Source has no file name"))?
        .to_string_lossy();
    let stem = source.file_stem().unwrap_or_default().to_string_lossy();
    let ext = source
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();

    let mut dest = dest_dir.join(file_name.as_ref());
    let mut counter = 1u32;
    while dest.exists() {
        dest = dest_dir.join(format!("{stem}_{counter}{ext}"));
        counter += 1;
    }

    fs::copy(source, &dest)?;
    Ok(dest)
}

/// Parse raw RFC822 bytes into a FetchedEmail struct.
pub fn parse_rfc822_to_fetched_email(rfc822_body: &[u8]) -> Option<FetchedEmail> {
    let parsed = parse_mail(rfc822_body).ok()?;
    let headers = &parsed.headers;
    let AddressHeaders {
        from,
        to,
        cc,
        reply_to,
        bcc,
    } = address_headers(headers);
    let subject = headers
        .get_first_value("Subject")
        .unwrap_or_else(|| "(no subject)".to_string());
    let date = headers
        .get_first_value("Date")
        .unwrap_or_else(|| "(unknown date)".to_string());
    let message_id = headers
        .get_first_value("Message-ID")
        .or_else(|| headers.get_first_value("Message-Id"));
    let (body_text, html_body) = extract_body_text(&parsed);
    let has_att = has_attachments(&parsed);
    let att_data = extract_attachments(&parsed);
    let calendar_ics = extract_calendar_ics(&parsed);
    // Best-effort: a malformed invite still saves the sidecar, just no event block.
    let event = calendar_ics
        .as_deref()
        .and_then(crate::calendar::parse_ics)
        .map(|ev| crate::calendar::event_frontmatter(&ev));

    Some(FetchedEmail {
        from,
        to,
        cc,
        reply_to,
        bcc,
        subject,
        date,
        body_text,
        html_body,
        has_attachments: has_att,
        server_has_attachments: None,
        message_id,
        attachments: att_data,
        flags: crate::types::MessageFlags::default(),
        calendar_ics,
        event,
    })
}

/// The address headers of a raw message as the store keeps them
/// ([`address_headers`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddressHeaders {
    /// `(unknown)` when the message has no `From`.
    pub from: String,
    /// `(unknown)` when the message has no `To`.
    pub to: String,
    pub cc: Option<String>,
    pub reply_to: Option<String>,
    pub bcc: Option<String>,
}

/// `From`, `To`, `Cc`, `Reply-To` and `Bcc` as the store keeps them (PERSO-261).
///
/// A header whose raw value holds no RFC 2047 encoded-word is kept as it
/// came, unfolded: decoding it changes nothing, so no character of it can
/// turn into syntax, and its comments (`root@x (Cron Daemon)`) and bare names
/// (`CCBE [TUBVCMS] <r@x>`) read as they always did.
///
/// A header holding one is parsed as an address list from its raw value,
/// before any decoding, and written back mailbox by mailbox as
/// [`crate::addresses::stored_mailbox`] writes one: `Name <address>` with the
/// decoded name quoted whenever it holds an ASCII special, the bare address
/// when there is no name, and a nameless mailbox's comment as its name
/// (`root@x (=?utf-8?q?D=C3=A6mon?=)` is stored `Dæmon <root@x>`). Decoding
/// first and parsing after cannot work: an encoded-word may decode to `(`,
/// `)`, `"` or `<`, even inside a comment (RFC 2047 §5), and nothing in the
/// decoded text tells such a character from syntax, so
/// `=?utf-8?q?=28?= <x@y> (=?utf-8?q?=29?=)` decodes to `( <x@y> ())`, which
/// names no mailbox. Stored so, it reads as [`mailbox_addresses`] and every
/// client mirror read it, `"(" <x@y>`.
///
/// When the parser rejects such a header or reads an address holding
/// whitespace or syntax in it, its decoded text is never kept, since any
/// character of it may be an encoded-word's: it is stored as the bare
/// addresses its raw value names ([`raw_mailboxes`]), and decoded only when
/// the raw value names none.
pub fn address_headers(headers: &[mailparse::MailHeader]) -> AddressHeaders {
    let header = |name: &str| headers.get_first_header(name).map(stored_address_list);
    AddressHeaders {
        from: header("From").unwrap_or_else(|| "(unknown)".to_string()),
        to: header("To").unwrap_or_else(|| "(unknown)".to_string()),
        cc: header("Cc"),
        reply_to: header("Reply-To"),
        bcc: header("Bcc"),
    }
}

/// The headers [`address_headers`] reads, by name, in the order of its fields.
pub const ADDRESS_HEADER_NAMES: [&str; 5] = ["From", "To", "Cc", "Reply-To", "Bcc"];

/// The first header `name` as [`address_headers`] stores it when its raw
/// value holds an encoded-word, the only kind of header an earlier build
/// stored otherwise; `None` when there is no such header or it holds none.
/// The address backfill rewrites only these (PERSO-261).
pub fn encoded_address_header(headers: &[mailparse::MailHeader], name: &str) -> Option<String> {
    let header = headers.get_first_header(name)?;
    holds_encoded_word(&undecoded_value(header)).then(|| stored_address_list(header))
}

/// One address header as [`address_headers`] keeps it.
fn stored_address_list(header: &mailparse::MailHeader) -> String {
    let undecoded = undecoded_value(header);
    if !holds_encoded_word(&undecoded) {
        return header.get_value();
    }
    let raw_read = raw_addresses(&undecoded);
    if let Some(stored) = mailparse::addrparse_header(header)
        .ok()
        .and_then(|list| stored_mailboxes(&list, &undecoded))
        // A parse that reads out a mailbox the raw value names has gone
        // astray (mailparse ends a comment at its first `)`).
        .filter(|stored| {
            let read = mailbox_addresses(stored);
            raw_read.iter().all(|address| read.contains(address))
        })
    {
        return stored;
    }
    let named = raw_mailboxes(&undecoded);
    if named.is_empty() {
        // No mailbox at all: the decoded text is a name, quoted so that no
        // address an encoded-word spelled reads as a mailbox.
        return crate::addresses::stored_display_name(&header.get_value());
    }
    named.join(", ")
}

/// The raw value of `header`, unfolded and not decoded.
fn undecoded_value(header: &mailparse::MailHeader) -> String {
    String::from_utf8_lossy(header.get_value_raw())
        .chars()
        .filter(|&c| c != '\r' && c != '\n')
        .collect()
}

/// Whether `raw` may hold an RFC 2047 encoded-word, which opens with `=?`.
fn holds_encoded_word(raw: &str) -> bool {
    raw.contains("=?")
}

/// The address of every mailbox the raw value of an address header names,
/// each once, in order: those [`raw_addresses`] reads, each cut down to the
/// pieces of it holding an `@`. Read before decoding, every `<`, `(` and `"`
/// in it is syntax, and no encoded-word can hide or invent a mailbox.
fn raw_mailboxes(undecoded: &str) -> Vec<String> {
    let mut named: Vec<String> = Vec::new();
    for address in raw_addresses(undecoded) {
        // A token read in broken text may carry syntax around its address
        // (`=?utf-8?q?=22?=(x@y`): only the piece holding the `@` is one,
        // unless the address is one with a quoted local part.
        let whole = quoted_local_part(&address).is_some();
        for piece in address
            .split(|c: char| !whole && (c.is_whitespace() || ADDRESS_SYNTAX.contains(&c)))
            .filter(|piece| piece.contains('@'))
        {
            if !named.iter().any(|known| known == piece) {
                named.push(piece.to_string());
            }
        }
    }
    named
}

/// The characters no address the store writes holds outside a quoted local
/// part: each is syntax of the header around it.
const ADDRESS_SYNTAX: [char; 9] = ['<', '>', '(', ')', ',', ';', ':', '"', '\\'];

/// `address` cut into its quoted local part and its domain when it is an
/// address with one (`"john.doe"@x`): a quoted string closed right before
/// the `@`, then a domain holding no whitespace, no `@` and no
/// [`ADDRESS_SYNTAX`].
fn quoted_local_part(address: &str) -> Option<(&str, &str)> {
    let rest = address.strip_prefix('"')?;
    let mut escaped = false;
    for (at, c) in rest.char_indices() {
        if escaped {
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == '"' {
            let (local, domain) = address.split_at(at + 2);
            let domain = domain.strip_prefix('@')?;
            let syntax = |c: char| c.is_whitespace() || c == '@' || ADDRESS_SYNTAX.contains(&c);
            return (!domain.is_empty() && !domain.contains(syntax)).then_some((local, domain));
        }
    }
    None
}

/// `list` written as [`address_headers`] keeps it, a group as
/// `Name: member, member;`; `None` when it is empty or an address in it
/// holds whitespace or syntax, which only a parse gone astray answers.
///
/// A mailbox with no name keeps what `undecoded`, the raw value `list` was
/// parsed from, wraps it in ([`raw_elements`]): its `<...>`, so the store
/// reads the same last `<...>` as the raw value, and its comment, decoded
/// and written again as a comment (`a@x (A), b@y`). The one mailbox of a
/// header naming one is named by its comment instead
/// (`root@x (=?utf-8?q?D=C3=A6mon?=)` is stored `Dæmon <root@x>`).
fn stored_mailboxes(list: &[mailparse::MailAddr], undecoded: &str) -> Option<String> {
    let elements = raw_elements(undecoded);
    let alone = list.len() == 1 && matches!(list[0], mailparse::MailAddr::Single(_));
    let mailbox = |info: &mailparse::SingleInfo| -> Option<String> {
        let address = info.addr.trim();
        let astray = |c: char| c.is_whitespace() || ADDRESS_SYNTAX.contains(&c);
        // A quoted local part may hold any of them: only its domain may not.
        let checked = quoted_local_part(address).map_or(address, |(_, domain)| domain);
        if address.is_empty() || checked.contains(astray) {
            return None;
        }
        if let Some(name) = info
            .display_name
            .as_deref()
            .filter(|n| !n.trim().is_empty())
        {
            return Some(crate::addresses::stored_mailbox(name, address));
        }
        let element = elements
            .iter()
            .find(|element| element.address.eq_ignore_ascii_case(address));
        let comment = element.map_or("", |element| element.comment.as_str());
        if alone && !comment.is_empty() {
            return Some(crate::addresses::stored_mailbox(comment, address));
        }
        let mut stored = if element.is_some_and(|element| element.bracketed) {
            format!("<{address}>")
        } else {
            address.to_string()
        };
        if !comment.is_empty() {
            stored.push_str(&format!(" ({})", crate::addresses::stored_comment(comment)));
        }
        Some(stored)
    };
    if list.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(list.len());
    for addr in list {
        out.push(match addr {
            mailparse::MailAddr::Single(info) => mailbox(info)?,
            mailparse::MailAddr::Group(group) => {
                let members = group
                    .addrs
                    .iter()
                    .map(&mailbox)
                    .collect::<Option<Vec<_>>>()?;
                let name = crate::addresses::stored_display_name(&group.group_name);
                if members.is_empty() {
                    format!("{name}:;")
                } else {
                    format!("{name}: {};", members.join(", "))
                }
            }
        });
    }
    Some(out.join(", "))
}

/// One mailbox, group name or empty element of the raw value of an address
/// header, as [`raw_elements`] cuts it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RawElement {
    /// Its text with the comments dropped, trimmed, one `<...>` opened.
    address: String,
    /// Whether that text was a `<...>`.
    bracketed: bool,
    /// Its comments, decoded and joined by a space; empty when it has none.
    comment: String,
}

/// The elements the raw value of an address header is cut into at `,`, `;`
/// and `:` outside quoted strings and comments. `root@x (=?utf-8?q?D=C3=A6mon?=)`
/// is the one element `root@x`, not bracketed, with the comment `Dæmon`.
fn raw_elements(undecoded: &str) -> Vec<RawElement> {
    fn flush(text: &mut String, comments: &mut Vec<String>, out: &mut Vec<RawElement>) {
        let trimmed = text.trim();
        let opened = trimmed
            .strip_prefix('<')
            .and_then(|rest| rest.strip_suffix('>'));
        out.push(RawElement {
            address: opened.unwrap_or(trimmed).trim().to_string(),
            bracketed: opened.is_some(),
            comment: comments.join(" ").trim().to_string(),
        });
        text.clear();
        comments.clear();
    }
    let mut out = Vec::new();
    let (mut text, mut comments) = (String::new(), Vec::new());
    let mut next = 0;
    for (at, c, quoted) in uncommented_chars(undecoded) {
        if at > next {
            comments.extend(comment_texts(&undecoded[next..at]));
        }
        next = at + c.len_utf8();
        if !quoted && matches!(c, ',' | ';' | ':') {
            flush(&mut text, &mut comments, &mut out);
        } else {
            text.push(c);
        }
    }
    if next < undecoded.len() {
        comments.extend(comment_texts(&undecoded[next..]));
    }
    flush(&mut text, &mut comments, &mut out);
    out
}

/// The text of each comment in `run`, a run of adjacent comments
/// (`(a)(b (c))`): what its outermost parentheses enclose, each `\` escape
/// undone and its encoded-words decoded.
fn comment_texts(run: &str) -> Vec<String> {
    let mut texts = Vec::new();
    let (mut depth, mut escaped) = (0usize, false);
    let mut text = String::new();
    for c in run.chars() {
        if escaped {
            text.push(c);
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == '(' {
            if depth > 0 {
                text.push(c);
            }
            depth += 1;
        } else if c == ')' && depth > 0 {
            depth -= 1;
            if depth == 0 {
                texts.push(decoded_words(&text));
                text.clear();
            } else {
                text.push(c);
            }
        } else if depth > 0 {
            text.push(c);
        }
    }
    texts
}

/// `text` with its RFC 2047 encoded-words decoded, as a header value is.
fn decoded_words(text: &str) -> String {
    mailparse::parse_header(format!("X: {text}").as_bytes())
        .map(|(header, _)| header.get_value())
        .unwrap_or_else(|_| text.to_string())
}

/// Compress a sorted list of UIDs into IMAP sequence set format using ranges.
/// e.g., `[1,2,3,5,7,8,9]` -> `"1:3,5,7:9"`
pub fn compress_uid_set(uids: &[u32]) -> String {
    if uids.is_empty() {
        return String::new();
    }
    let mut sorted = uids.to_vec();
    sorted.sort();

    let mut ranges = Vec::new();
    let mut start = sorted[0];
    let mut end = sorted[0];

    for &uid in &sorted[1..] {
        if uid == end + 1 {
            end = uid;
        } else {
            if start == end {
                ranges.push(start.to_string());
            } else {
                ranges.push(format!("{}:{}", start, end));
            }
            start = uid;
            end = uid;
        }
    }
    if start == end {
        ranges.push(start.to_string());
    } else {
        ranges.push(format!("{}:{}", start, end));
    }
    ranges.join(",")
}

pub fn slugify_subject(subject: &str) -> String {
    let slug: String = subject
        .to_lowercase()
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' {
                c
            } else if c == ' ' {
                '-'
            } else {
                ' '
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join("");
    let result = crate::types::collapse_hyphens(&slug);
    if result.len() > 40 {
        // Truncate at nearest char boundary <= 40 bytes
        let end = floor_char_boundary(&result, 40);
        let truncated = &result[..end];
        truncated.trim_end_matches('-').to_string()
    } else {
        result
    }
}

pub fn slugify_sender(from: &str) -> String {
    // The mailbox a reply goes to, as the reader names it: its display name
    // ("John Doe <john@example.com>" -> "John Doe"), else its local part.
    let local_part = |address: &str| address.split('@').next().unwrap_or("unknown").to_string();
    let name = if let Some((name, address)) = display_mailbox(from) {
        if name.is_empty() {
            local_part(&address)
        } else {
            name
        }
    } else if from.contains('@') {
        from.split('@').next().unwrap_or("unknown").to_string()
    } else {
        from.to_string()
    };

    // Slugify the name
    let slug: String = name
        .to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '-' })
        .collect();
    crate::types::collapse_hyphens(&slug)
}

/// The address a reply to `raw` goes to: when a mailbox of it holds a
/// `<...>` outside a quoted string, that of the first such mailbox
/// ([`reply_mailbox`]: `A <a@x>, B <b@y>` names `a@x`, and
/// `x@y, Alice <alice@z>` names `alice@z`); otherwise the first address
/// [`mailbox_addresses`] answers (`a@x, b@y` names `a@x`); otherwise `raw`
/// trimmed (`(unknown)`, an empty group, a broken `John <john@x`).
///
/// A bare mailbox before a bracketed one is passed over because an older row
/// may hold an encoded-word display name decoded to an address and a comma
/// (`x@y, <alice@z>`): its bracketed mailbox is the one the sender named.
/// The address is one [`mailbox_addresses`] answers, so it is never one a
/// display name or a comment carries, and a block tests it.
pub fn extract_email_address(raw: &str) -> String {
    reply_mailbox(raw)
        .map(|(_, _, address)| address)
        .or_else(|| mailbox_addresses(raw).into_iter().next())
        .unwrap_or_else(|| raw.trim().to_string())
}

/// `address` as a blocked-senders entry is compared with it (PERSO-261):
/// lowercased, and a quoted local part that would be a dot-atom unquoted
/// (`"john.doe"@x`) written unquoted, since RFC 5321 makes the two the same
/// mailbox. Any other quoted local part (`"john doe"@x`) stays quoted, and
/// only a domain entry can match it, since the daemon refuses an entry
/// holding a `"` or a space. The daemon matches a `From` by it, and a client
/// offers the sender to block in it.
pub fn comparable_address(address: &str) -> String {
    let address = address.to_lowercase();
    let unquoted = address.rsplit_once('@').and_then(|(local, domain)| {
        let inner = local.strip_prefix('"')?.strip_suffix('"')?;
        let atext = |c: char| {
            !c.is_ascii() || c.is_ascii_alphanumeric() || "!#$%&'*+-/=?^_`{|}~".contains(c)
        };
        let dot_atom = inner
            .split('.')
            .all(|atom| !atom.is_empty() && atom.chars().all(atext));
        dot_atom.then(|| format!("{inner}@{domain}"))
    });
    unquoted.unwrap_or(address)
}

/// The first mailbox of `raw` ([`mailbox_parts`]) whose last `<...>` outside
/// a quoted string names an address, read as [`bracketed_in`] reads it: the
/// byte offset in `raw` its text starts at, that of its `<`, and the address.
/// `None` when no mailbox of it holds one.
fn reply_mailbox(raw: &str) -> Option<(usize, usize, String)> {
    let chars = uncommented_chars(raw);
    mailbox_parts(&chars)
        .into_iter()
        .find_map(|(start, part)| bracketed_in(part).map(|(open, address)| (start, open, address)))
}

/// The address of every mailbox an address header names, in order; empty
/// when it names none.
///
/// A row stored since PERSO-261 holds each mailbox of a header that held an
/// encoded-word, and each Graph sent, with its display name quoted whenever
/// it holds syntax ([`address_headers`], and Graph's `format_recipient`),
/// which this reads as RFC 5322 reads it: a `<`, `,` or `:` inside a quoted
/// name is the name's. Any other header is held as it came. An older row may
/// hold a header decoded and not quoted again: an IMAP row's encoded-word
/// display name comes back as whatever it encoded (`bob@x, <alice@y>`), and a
/// Graph row written before names were quoted holds its display name bare
/// (`Bob <bob@x> <alice@y>`). Parsed as RFC 5322, such a header names
/// mailboxes the sender never named, so each mailbox is read on the rule
/// that a display name comes before its mailbox's `<...>`.
///
/// Once its comments are dropped, the header is cut into its mailboxes at
/// every `,` and `;` outside a quoted string ([`mailbox_parts`]), and each
/// is read on its own ([`part_addresses`]): it names the text in its last
/// `<...>` outside a quoted string, none when that `<` is never closed, and
/// never a bare token beside it (`x@y <a@z>` is `a@z`'s). One with no such
/// `<` names its address (`a@x`, a group's member `G: a@x`) when it is one
/// with no whitespace; otherwise (`a@x (c) b@y`) every bare token holding an
/// `@`, the last first, as a display name comes before its address. A block
/// so tests every mailbox of the header, and [`extract_email_address`]
/// answers the first holding a `<...>`, else the first. No address inside a quoted string is read, which is a
/// name's (`"Bob <bob@x>"` names no mailbox), except a local part: a quoted
/// string an `@` follows (`"john.doe"@x`) is kept as written.
/// `clients/desktop/src/lib/mailbox.ts` mirrors the whole rule.
///
/// The decoded text of an older row cannot always be read right: a `(` or a
/// `"` an encoded-word decoded to is taken for syntax (`( <x@y> ())` names
/// nothing), and a `,` for a mailbox's end (`bob@x, <alice@y>` names both).
/// The address backfill rewrites such a row from its raw message while the
/// store keeps it.
pub fn mailbox_addresses(raw: &str) -> Vec<String> {
    addresses_read(raw, false)
}

/// The address of every mailbox the raw value of an address header names,
/// read as [`mailbox_addresses`] reads a stored header except that a mailbox
/// holding several `<...>` names each: before decoding every `<` outside a
/// quoted string is syntax, so none of them is a display name's text
/// (`<x@y> (=?utf-8?q?=22?=) =?utf-8?q?=22?= <a@z>` names both).
fn raw_addresses(undecoded: &str) -> Vec<String> {
    addresses_read(undecoded, true)
}

/// [`mailbox_addresses`], or [`raw_addresses`] when `every_bracket`: the
/// addresses [`part_addresses`] reads in each mailbox of `raw`, each once.
fn addresses_read(raw: &str, every_bracket: bool) -> Vec<String> {
    let chars = uncommented_chars(raw);
    let mut addresses: Vec<String> = Vec::new();
    for (_, part) in mailbox_parts(&chars) {
        for address in part_addresses(part, every_bracket) {
            if !addresses.contains(&address) {
                addresses.push(address);
            }
        }
    }
    addresses
}

/// One character of a header as [`uncommented_chars`] answers it: its byte
/// offset, the character, and whether it lies in a quoted string.
type MarkedChar = (usize, char, bool);

/// The mailboxes of an address header given as [`uncommented_chars`] answers
/// it: its characters cut at every `,` and `;` outside a quoted string, a
/// group's name staying before its first member (`G: a@x`), each with the
/// byte offset in the header its text starts at, its comments included (`0`,
/// else just after the `,` or `;` before it). A part may be empty
/// (`a@x, , b@y`, a group's `;` before a `,`).
fn mailbox_parts(chars: &[MarkedChar]) -> Vec<(usize, &[MarkedChar])> {
    let mut parts = Vec::new();
    let (mut first, mut start) = (0, 0);
    for (at, &(offset, c, quoted)) in chars.iter().enumerate() {
        if !quoted && matches!(c, ',' | ';') {
            parts.push((start, &chars[first..at]));
            (first, start) = (at + 1, offset + c.len_utf8());
        }
    }
    parts.push((start, &chars[first..]));
    parts
}

/// The addresses one mailbox of [`mailbox_parts`] names: the address in its
/// last `<...>` outside a quoted string when it holds such a `<` (every
/// `<...>`'s when `every_bracket`), none when that `<` is never closed;
/// otherwise its address when it is one ([`listed_member`]), else every bare
/// token of it holding an `@`, the last first.
fn part_addresses(part: &[(usize, char, bool)], every_bracket: bool) -> Vec<String> {
    if part.iter().any(|&(_, c, quoted)| c == '<' && !quoted) {
        if every_bracket {
            return every_bracketed(part);
        }
        return bracketed_in(part)
            .map(|(_, address)| address)
            .into_iter()
            .collect();
    }
    let text = address_text(part);
    if let Some(member) = listed_member(&text) {
        return vec![member];
    }
    let mut tokens: Vec<String> = Vec::new();
    for token in text
        .split(|&(c, local)| !local && (c.is_whitespace() || c == ',' || c == ';'))
        .rev()
    {
        let token: String = trim_plain(token, |c| matches!(c, '"' | '<' | '>'))
            .iter()
            .map(|&(c, _)| c)
            .collect();
        if token.contains('@') && !tokens.contains(&token) {
            tokens.push(token);
        }
    }
    tokens
}

/// The text of one mailbox of [`mailbox_parts`] as its address is read, each
/// character flagged when it lies in a local part. A quoted string is a
/// name, each of its characters a space, unless an `@` outside a quoted
/// string follows it: then it is a local part (`"john.doe"@x`), kept as
/// written, and none of its characters is syntax.
fn address_text(part: &[(usize, char, bool)]) -> Vec<(char, bool)> {
    let mut text = Vec::with_capacity(part.len());
    let mut at = 0;
    while at < part.len() {
        if !part[at].2 {
            text.push((part[at].1, false));
            at += 1;
            continue;
        }
        let end = at
            + part[at..]
                .iter()
                .take_while(|&&(_, _, quoted)| quoted)
                .count();
        let local = matches!(part.get(end), Some(&(_, '@', false)));
        text.extend(
            part[at..end]
                .iter()
                .map(|&(_, c, _)| if local { (c, true) } else { (' ', false) }),
        );
        at = end;
    }
    text
}

/// The address one mailbox with no `<` outside a quoted string names, given
/// as [`address_text`] answers it; `None` when it is no one address. What
/// comes up to its last `:` is dropped (a group's name), the rest trimmed and
/// any `"` of a quote never closed trimmed off. It is an address when it
/// holds an `@` and no whitespace outside a local part, and no group's name
/// holds an `@` (`x@y (c G: a@z`, its `(` never closed, is no group).
fn listed_member(text: &[(char, bool)]) -> Option<String> {
    let syntax = |want: char| move |&(c, local): &(char, bool)| c == want && !local;
    let start = match text.iter().rposition(syntax(':')) {
        Some(colon) if text[..colon].iter().any(syntax('@')) => return None,
        Some(colon) => colon + 1,
        None => 0,
    };
    let member = trim_plain(trim_plain(&text[start..], char::is_whitespace), |c| {
        c == '"'
    });
    let spaced = member.iter().any(|&(c, local)| c.is_whitespace() && !local);
    (!spaced && member.iter().any(|&(c, _)| c == '@'))
        .then(|| member.iter().map(|&(c, _)| c).collect())
}

/// `text` with every character outside a local part that `trimmed` answers
/// cut from both ends.
fn trim_plain(text: &[(char, bool)], trimmed: impl Fn(char) -> bool) -> &[(char, bool)] {
    let cut = |&(c, local): &(char, bool)| !local && trimmed(c);
    let start = text.iter().position(|ch| !cut(ch)).unwrap_or(text.len());
    let end = text
        .iter()
        .rposition(|ch| !cut(ch))
        .map_or(start, |at| at + 1);
    &text[start..end]
}

/// The address in every `<...>` of one mailbox outside a quoted string, in
/// order, each read as [`bracketed_in`] reads the last: from a `<` to the
/// first `>` after it, trimmed, none when it holds nothing.
fn every_bracketed(part: &[(usize, char, bool)]) -> Vec<String> {
    let mut addresses = Vec::new();
    let mut open = None;
    for (at, &(_, c, quoted)) in part.iter().enumerate() {
        if quoted {
            continue;
        }
        if c == '<' {
            open = Some(at);
        } else if c == '>' {
            if let Some(from) = open.take() {
                let address: String = part[from + 1..at].iter().map(|&(_, c, _)| c).collect();
                let address = address.trim();
                if !address.is_empty() {
                    addresses.push(address.to_string());
                }
            }
        }
    }
    addresses
}

/// Where in `raw` its last `<...>` outside comments and quoted strings opens,
/// and the address it holds, comments dropped and trimmed; `None` when there
/// is no such `<`, or the last one is never closed or holds nothing.
fn last_bracketed(raw: &str) -> Option<(usize, String)> {
    bracketed_in(&uncommented_chars(raw))
}

/// [`last_bracketed`] over `chars`, what [`uncommented_chars`] answers for
/// some text or a mailbox of it ([`mailbox_parts`]).
fn bracketed_in(chars: &[(usize, char, bool)]) -> Option<(usize, String)> {
    let open = chars
        .iter()
        .rposition(|&(_, c, quoted)| c == '<' && !quoted)?;
    // `>` is searched only after the `<`: a display name may carry one of its
    // own (`Alerts > Prod <a@x>`), and reading up to it would run backwards.
    let close = open
        + 1
        + chars[open + 1..]
            .iter()
            .position(|&(_, c, quoted)| c == '>' && !quoted)?;
    let address: String = chars[open + 1..close].iter().map(|&(_, c, _)| c).collect();
    let address = address.trim();
    (!address.is_empty()).then(|| (chars[open].0, address.to_string()))
}

/// The display name and the address of the mailbox of a `From` a reply goes
/// to ([`reply_mailbox`]): the address in its last `<...>` once comments are
/// dropped, the name the mailbox's text before that `<`
/// ([`named_mailbox`]). `A <a@x>, B <b@y>` is `A` and `a@x`. `None` when no
/// mailbox of the header holds a `<...>` to read.
fn display_mailbox(raw: &str) -> Option<(String, String)> {
    let (start, open, address) = reply_mailbox(raw)?;
    Some(named_mailbox(&raw[start..open], address))
}

/// A display name, `name` unquoted and unescaped (`"Doe, Jane"` names
/// `Doe, Jane`), with the `address` after it. A comment stays in the name
/// (`Alice (Team) <a@x>`), which is how senders use one. The name is empty
/// when there is none or it only repeats the address, as Graph's often does
/// (`"a@x" <a@x>`).
fn named_mailbox(name: &str, address: String) -> (String, String) {
    let name = unquoted_display_name(name);
    if name.to_lowercase() == address.to_lowercase() {
        (String::new(), address)
    } else {
        (name, address)
    }
}

/// The display name and the address of one mailbox, `mailbox` written
/// `name <address>`: the address in its last `<...>` outside comments and
/// quoted strings, the name the text before that `<`, trimmed, kept even when
/// it repeats the address. A name that one quoted string encloses whole is
/// unquoted and unescaped (`"Omar \"O.\" Haddadin" <o@x>` names
/// `Omar "O." Haddadin`); any other keeps its quotes as written
/// (`Omar "O." Haddadin <o@x>` names `Omar "O." Haddadin` too), as the MIME
/// path sends it. `None` when it holds no such `<...>`.
pub fn mailbox_name_and_address(mailbox: &str) -> Option<(String, String)> {
    let (open, address) = last_bracketed(mailbox)?;
    let name = mailbox[..open].trim();
    let name = if one_quoted_string(name) {
        unquoted_display_name(name)
    } else {
        name.to_string()
    };
    Some((name, address))
}

/// Whether `text` is one quoted string, from its opening `"` to the `"`
/// closing it, a `\` escaping the character after it.
fn one_quoted_string(text: &str) -> bool {
    let Some(inner) = text.strip_prefix('"') else {
        return false;
    };
    let mut escaped = false;
    for (at, c) in inner.char_indices() {
        if escaped {
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == '"' {
            return at + 1 == inner.len();
        }
    }
    false
}

/// `name` with its quoted strings opened: the `"` dropped and a `\` escape
/// inside one replaced by the character it escapes; trimmed. A `"` never
/// closed opens nothing, the name being taken as written from it on, as
/// [`uncommented_offsets`] takes it.
fn unquoted_display_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let (mut quoted, mut escaped) = (false, false);
    // Where the open quoted string starts, in `name` and in `out`.
    let mut opened = (0, 0);
    for (at, c) in name.char_indices() {
        if escaped {
            out.push(c);
            escaped = false;
        } else if quoted && c == '\\' {
            escaped = true;
        } else if c == '"' {
            if !quoted {
                opened = (at, out.len());
            }
            quoted = !quoted;
        } else {
            out.push(c);
        }
    }
    if quoted {
        out.truncate(opened.1);
        out.push_str(&name[opened.0..]);
    }
    out.trim().to_string()
}

/// The name a reader is shown for the sender of a `From`: its display name
/// unquoted and unescaped, else its address, else `raw` trimmed (`(unknown)`,
/// a bare `a@x`). The mailbox is the one [`display_mailbox`] reads, the one
/// a reply goes to, so the name shown is never that of a mailbox the header
/// only carries as text, nor a second mailbox's (`A <a@x>, B <b@y>` is `A`).
pub fn sender_display_name(raw: &str) -> String {
    match display_mailbox(raw) {
        Some((name, address)) if name.is_empty() => address,
        Some((name, _)) => name,
        None => raw.trim().to_string(),
    }
}

/// [`sender_display_name`], borrowed from `raw` when it is one plain mailbox
/// ([`plain_mailboxes`], no `,` or `;` outside a quoted string): then
/// [`display_mailbox`]'s reading is a scan of `raw` itself, its last `<`
/// outside a quoted string, the first `>` outside one after it, and the name
/// before it, with no character list built. Any other header, and a name
/// holding a quoted string, goes through the same functions
/// [`sender_display_name`] does. The list filter reads one per row
/// ([`crate::list_filter::row_matches`]), which is why it avoids the parse's
/// allocations.
pub fn sender_display_name_borrowed(raw: &str) -> std::borrow::Cow<'_, str> {
    use std::borrow::Cow;
    if !plain_mailboxes(raw) {
        return Cow::Owned(sender_display_name(raw));
    }
    // Every byte tested is ASCII, which no byte of a multi-byte character is.
    let bytes = raw.as_bytes();
    let mut quoted = false;
    let mut open = None;
    for (at, &b) in bytes.iter().enumerate() {
        match b {
            b'"' => quoted = !quoted,
            b',' | b';' if !quoted => return Cow::Owned(sender_display_name(raw)),
            b'<' if !quoted => open = Some(at),
            _ => {}
        }
    }
    // The `<` is outside a quoted string, so the scan after it starts outside.
    let Some(open) = open else {
        return Cow::Borrowed(raw.trim());
    };
    let mut quoted = false;
    let close = bytes[open + 1..].iter().position(|&b| {
        quoted ^= b == b'"';
        b == b'>' && !quoted
    });
    let Some(close) = close.map(|at| open + 1 + at) else {
        return Cow::Borrowed(raw.trim());
    };
    let address = raw[open + 1..close].trim();
    if address.is_empty() {
        return Cow::Borrowed(raw.trim());
    }
    let name = &raw[..open];
    let name = if name.contains('"') {
        Cow::Owned(unquoted_display_name(name))
    } else {
        Cow::Borrowed(name.trim())
    };
    let repeats_address = if name.is_ascii() && address.is_ascii() {
        name.eq_ignore_ascii_case(address)
    } else {
        name.to_lowercase() == address.to_lowercase()
    };
    if name.is_empty() || repeats_address {
        Cow::Borrowed(address)
    } else {
        name
    }
}

/// Whether [`uncommented_chars`] reads `raw` as `raw` itself, every `"`
/// toggling a quoted string: it holds no `(`, so no comment, no `\`, so no
/// escape, and its quoted strings are all closed, so none is a literal.
pub(crate) fn plain_mailboxes(raw: &str) -> bool {
    !raw.contains(['(', '\\']) && raw.bytes().filter(|&b| b == b'"').count() % 2 == 0
}

/// A `From` as a reader is shown it, whole: `Name <address>` with the
/// address the header's last `<...>` holds and the name everything before
/// it, unquoted and unescaped (`A <a@x>, B <b@y>` is shown as it is), the
/// bare address when there is no name or it only repeats the address, else
/// `raw` trimmed. For display only: the name is no longer quoted, so the
/// result is not a header to parse again.
pub fn readable_sender(raw: &str) -> String {
    match last_bracketed(raw).map(|(open, address)| named_mailbox(&raw[..open], address)) {
        Some((name, address)) if name.is_empty() => address,
        Some((name, address)) => format!("{name} <{address}>"),
        None => raw.trim().to_string(),
    }
}

/// A recipient list (`To`, `Cc`) as a reader is shown it: each recipient
/// as [`readable_sender`] shows a sender, comma-separated.
pub fn readable_recipients(raw: &str) -> String {
    crate::addresses::split_addresses(raw)
        .iter()
        .map(|recipient| readable_sender(recipient))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The byte offset in `raw` of every character outside its RFC 5322 comments
/// (`(...)`, nested, outside a quoted string), which is `raw` with its
/// comments dropped.
///
/// A `(` never closed opens no comment and a `"` never closed opens no quoted
/// string: either may be the decoded text of an encoded-word display name
/// (`bob@x ( <alice@y>`), and taken for syntax it would hide the `<...>`
/// after it or keep a comment's. Each is a literal and what follows it is
/// read afresh, a `"` never closed opening no quoted string after it, so a
/// quoted string closed before it still holds its `(`. The daemon's `Authentication-Results`
/// reader keeps a `strip_comments` of its own (`daemon::hooks::auth`) on the
/// opposite rule: that header is raw, never decoded text, and a comment there
/// may quote what a sender chose (an SPF domain, a HELO name), so an unclosed
/// `(` must hide everything after it rather than let it read as a `pass`.
fn uncommented_offsets(raw: &str) -> Vec<usize> {
    uncommented(raw, true)
}

/// Every character of `raw` outside its comments ([`uncommented_offsets`]),
/// with its byte offset and whether it lies in a quoted string, its `"` and
/// a `\` escape included. A `"` never closed quotes nothing from it on, as
/// [`uncommented_offsets`] reads it, and a quoted string closed before it
/// still does. A reader takes a `<`, `>`, `,`, `;` or `:` for syntax only
/// outside a quoted string: the store quotes a display name holding one
/// (`"Bob <bob@x>" <alice@y>`, `"< G":;`).
pub(crate) fn uncommented_chars(raw: &str) -> Vec<(usize, char, bool)> {
    let (mut quoted, mut escaped) = (false, false);
    // The index in `chars` of the `"` opening the quoted string still open.
    let mut opened = 0;
    let mut chars: Vec<(usize, char, bool)> = Vec::new();
    for at in uncommented_offsets(raw) {
        let c = char_at(raw, at);
        let inside = if escaped {
            escaped = false;
            true
        } else if quoted && c == '\\' {
            escaped = true;
            true
        } else if c == '"' {
            if !quoted {
                opened = chars.len();
            }
            quoted = !quoted;
            true
        } else {
            quoted
        };
        chars.push((at, c, inside));
    }
    if quoted {
        for (_, _, inside) in &mut chars[opened..] {
            *inside = false;
        }
    }
    chars
}

/// [`uncommented_offsets`], honouring quoted strings when `quotes`. A `"`
/// never closed is a literal, and what follows it is read with no quoted
/// string, as an unclosed `(` is a literal and what follows it read afresh.
fn uncommented(raw: &str, quotes: bool) -> Vec<usize> {
    let mut kept = Vec::with_capacity(raw.len());
    let (mut depth, mut opened, mut quoted, mut escaped) = (0usize, 0usize, false, false);
    // Where the quoted string still open starts, and how many offsets were
    // kept before it.
    let mut quote = (0usize, 0usize);
    for (at, c) in raw.char_indices() {
        if escaped {
            escaped = false;
        } else if c == '\\' && (quoted || depth > 0) {
            escaped = true;
        } else if quotes && c == '"' && depth == 0 {
            if !quoted {
                quote = (at, kept.len());
            }
            quoted = !quoted;
        } else if c == '(' && !quoted {
            if depth == 0 {
                opened = at;
            }
            depth += 1;
            continue;
        } else if c == ')' && depth > 0 {
            depth -= 1;
            continue;
        }
        if depth == 0 {
            kept.push(at);
        }
    }
    if quoted {
        // The `"` never closed: a literal, and what follows it is read with
        // no quoted string, since none of its `"` closes one.
        let (open, before) = quote;
        kept.truncate(before);
        kept.push(open);
        let rest = open + 1;
        kept.extend(
            uncommented(&raw[rest..], false)
                .into_iter()
                .map(|at| rest + at),
        );
    } else if depth > 0 {
        // The outermost `(` never closed: a literal, and what follows it is
        // read afresh.
        kept.push(opened);
        let rest = opened + 1;
        kept.extend(
            uncommented(&raw[rest..], quotes)
                .into_iter()
                .map(|at| rest + at),
        );
    }
    kept
}

/// The character starting at byte `at` of `raw`, a char boundary.
fn char_at(raw: &str, at: usize) -> char {
    raw[at..].chars().next().unwrap_or_default()
}

/// A row's two date strings, `(display, sort)`, from its `Date:` header, else
/// a draft's `sent_at`, else a `YYYY-MM-DD[-HHMM]` filename prefix.
///
/// The sort key is always formatted in UTC so that emails from different
/// timezones on the same calendar day order by actual instant, not by
/// sender-local wallclock (#0024). Display stays in the sender's local time
/// so dates match what the user sees in other clients. The daemon's listings,
/// `mp util dump-mailbox` and the TUI's rows all derive their `date_sort` here, so
/// every stack orders by one rule.
pub fn resolve_date(
    date_field: &Option<String>,
    sent_at_field: &Option<String>,
    path: &Path,
) -> (String, String) {
    if let Some(date_str) = date_field {
        if let Ok(dt) = chrono::DateTime::parse_from_rfc2822(date_str) {
            let display = dt.format("%Y-%m-%d").to_string();
            let sort = dt
                .with_timezone(&chrono::Utc)
                .format("%Y-%m-%dT%H:%M:%S")
                .to_string();
            return (display, sort);
        }
    }

    if let Some(sent_str) = sent_at_field {
        if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(sent_str) {
            let display = dt.format("%Y-%m-%d").to_string();
            let sort = dt
                .with_timezone(&chrono::Utc)
                .format("%Y-%m-%dT%H:%M:%S")
                .to_string();
            return (display, sort);
        }
        // Trailing 'Z' means UTC, so the naive value is already in UTC.
        if let Ok(dt) = chrono::NaiveDateTime::parse_from_str(sent_str, "%Y-%m-%dT%H:%M:%SZ") {
            let display = dt.format("%Y-%m-%d").to_string();
            let sort = dt.format("%Y-%m-%dT%H:%M:%S").to_string();
            return (display, sort);
        }
    }

    let filename = path
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();

    // `get` rather than slicing: a draft named `réponse-à-Hélène.md` has a
    // multi-byte char across byte 10, and a slice there panics the list build.
    if let Some(date_part) = filename.get(..10) {
        if chrono::NaiveDate::parse_from_str(date_part, "%Y-%m-%d").is_ok() {
            if filename.as_bytes().get(10) == Some(&b'-') {
                if let Some(time_part) = filename
                    .get(11..15)
                    .filter(|t| t.bytes().all(|b| b.is_ascii_digit()))
                {
                    let sort = format!("{}T{}:{}:00", date_part, &time_part[..2], &time_part[2..4]);
                    return (date_part.to_string(), sort);
                }
            }
            return (date_part.to_string(), format!("{date_part}T00:00:00"));
        }
    }

    ("".to_string(), "".to_string())
}

/// The parenthesis after `Fetched Emails`: the count, then `note` when there
/// is one (`mp mail search` names the terms the local store answered there).
pub fn fetched_emails_count(count: usize, note: Option<&str>) -> String {
    let plural = if count == 1 { "" } else { "s" };
    match note {
        Some(note) => format!("({count} result{plural}, {note})"),
        None => format!("({count} result{plural})"),
    }
}

/// The text listing of a server search's hits, with `note` repeated in the
/// header, which goes to stdout and so survives a caller that drops stderr.
///
/// Each hit comes with the selector to print in its header, as the
/// `Selector:` line `mp mail show` prints, or none when no selector could be built
/// for it.
pub fn render_fetched_emails(
    emails: &[(FetchedEmail, Option<String>)],
    full_body: bool,
    note: Option<&str>,
) -> String {
    if emails.is_empty() {
        return "No emails found matching the criteria.\n".to_string();
    }

    let mut out = String::new();
    let mut line = |text: String| {
        out.push_str(&text);
        out.push('\n');
    };
    line(format!(
        "\n{} {}\n",
        "Fetched Emails".bold().cyan(),
        fetched_emails_count(emails.len(), note)
    ));

    for (i, (email, selector)) in emails.iter().enumerate() {
        line("─".repeat(60));
        line(format!("{}: {}", "From".bold().green(), email.from));
        line(format!("{}: {}", "To".bold().blue(), email.to));
        if let Some(ref cc) = email.cc {
            line(format!("{}: {}", "Cc".bold().blue(), cc));
        }
        line(format!("{}: {}", "Subject".bold().yellow(), email.subject));
        let date_display = if let Ok(dt) = chrono::DateTime::parse_from_rfc2822(&email.date) {
            dt.format("%Y-%m-%d").to_string()
        } else {
            email.date.clone()
        };
        line(format!("{}: {}", "Date".bold().magenta(), date_display));
        if let Some(selector) = selector {
            line(format!("{}: {}", "Selector".bold(), selector));
        }
        if email.has_attachments {
            line("[has attachments]".yellow().to_string());
        }

        line(String::new());
        if full_body {
            line(email.body_text.clone());
        } else {
            line(email.body_text.chars().take(300).collect());
            if email.body_text.len() > 300 {
                line("...".dimmed().to_string());
            }
        }

        if i < emails.len() - 1 {
            line(String::new());
        }
    }
    line("─".repeat(60));
    out
}

// ---------------------------------------------------------------------------
// Inline images (#0010)
// ---------------------------------------------------------------------------

/// Hard ceiling on the decoded bytes of one inline image part.
///
/// The `b` / `tb` browser rendition decodes these to embed them as `data:`
/// URIs, so an image large enough to bloat the page past what a browser wants
/// to load is skipped rather than paid for. Eight megabytes is far above any
/// real logo or screenshot and far below anything that would stall the open.
pub const MAX_INLINE_IMAGE_BYTES: usize = 8 * 1024 * 1024;

/// One image part of a message that the HTML body actually points at.
///
/// This is deliberately narrower than an attachment: the ticket's rule (#0010)
/// is that only images referenced inline by `Content-ID` are rendered, so a
/// mail with twelve attached photos still shows twelve attachment rows and no
/// inline graphics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineImage {
    /// The filename the part was sent under, or a synthesized `inline-N.ext`.
    pub filename: String,
    /// The `Content-ID`, angle brackets stripped.
    pub content_id: String,
    /// The part's MIME type, e.g. `image/png`.
    pub media_type: String,
    /// The decoded bytes.
    pub content: Vec<u8>,
}

/// Normalise a `Content-ID` for comparison: angle brackets off, lowercased.
///
/// The shape `message_blobs.content_id` stores (PERSO-165), so a stored id
/// and a `cid:` URL lowered for the search compare as they are.
pub fn normalize_cid(raw: &str) -> String {
    raw.trim()
        .trim_start_matches('<')
        .trim_end_matches('>')
        .to_ascii_lowercase()
}

/// Whether `html` references `cid` through a `cid:` URL.
///
/// A substring match rather than an HTML parse: the reference can appear in a
/// `src`, a `background`, a `style` `url()` or a CSS block, and every one of
/// those spells it `cid:<id>`. What follows the id must not be an id character,
/// so `cid:logo` does not match `cid:logo2`.
///
/// `html_lower` is the markup lowered with `to_ascii_lowercase` and `cid` a
/// [`normalize_cid`] id.
pub fn html_references_cid(html_lower: &str, cid: &str) -> bool {
    if cid.is_empty() {
        return false;
    }
    let needle = format!("cid:{cid}");
    let mut from = 0;
    while let Some(at) = html_lower[from..].find(&needle) {
        let end = from + at + needle.len();
        let next = html_lower[end..].chars().next();
        match next {
            // An id character right after the match means we matched a prefix
            // of a longer Content-ID.
            Some(c) if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' => {}
            _ => return true,
        }
        from = end;
    }
    false
}

/// The image media type of an attachment, from its leading bytes and then
/// from its file name's extension, or `None` when it is not an image a page
/// can show.
///
/// The store keeps no MIME type per attachment, so this is how ingest tells
/// an inline image from a `cid:`-referenced document (PERSO-165), and how the
/// renderer labels the `data:` URI it builds from a stored blob. The bytes win
/// over the name: an Outlook logo is sometimes named `image001` with no
/// extension, and a `.png` that is really a PDF is not an image.
pub fn image_media_type(filename: &str, content: &[u8]) -> Option<&'static str> {
    let sniffed = match content {
        [0x89, b'P', b'N', b'G', ..] => Some("image/png"),
        [0xFF, 0xD8, 0xFF, ..] => Some("image/jpeg"),
        [b'G', b'I', b'F', b'8', ..] => Some("image/gif"),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Some("image/webp"),
        [b'B', b'M', ..] => Some("image/bmp"),
        _ => None,
    };
    if sniffed.is_some() {
        return sniffed;
    }
    let ext = filename.rsplit_once('.')?.1.to_ascii_lowercase();
    match ext.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" | "jpe" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        "bmp" => Some("image/bmp"),
        "svg" => Some("image/svg+xml"),
        "ico" => Some("image/x-icon"),
        "avif" => Some("image/avif"),
        _ => None,
    }
}

/// Whether one attachment is an inline image of the message: it carries a
/// `Content-ID`, the HTML body references that id by `cid:` URL, and it is an
/// image ([`image_media_type`]).
///
/// The rule PERSO-165 stores as `message_blobs.is_inline`, the same for both
/// backends: Exchange gives every attachment a content id, a PDF included, so
/// the id alone says nothing, and a `cid:` link to a document (`<a
/// href="cid:...">`) is a link the reader can follow only through the
/// attachment list, so it stays listed. `html_lower` is the body lowered with
/// `to_ascii_lowercase`.
pub fn is_inline_image(
    html_lower: Option<&str>,
    content_id: Option<&str>,
    filename: &str,
    content: &[u8],
) -> bool {
    let (Some(html_lower), Some(cid)) = (html_lower, content_id) else {
        return false;
    };
    html_references_cid(html_lower, &normalize_cid(cid))
        && image_media_type(filename, content).is_some()
}

/// `html` with every `cid:` reference to one of `images` replaced by a
/// `data:` URI carrying the decoded bytes.
///
/// A browser opening the rendition from disk has no message to resolve a
/// `cid:` URL against, so each one is inlined before the file is written.
/// The pre-#0037 build rewrote them to `file://` paths beside the saved
/// `.html`; the on-demand rendition has no extracted files to point at, and
/// a `data:` URI keeps the page self-contained. Matching mirrors
/// [`html_references_cid`]: case-insensitive, and a match must end at an id
/// boundary so `cid:logo` leaves `cid:logo2` alone.
pub fn embed_inline_images(html: &str, images: &[InlineImage]) -> String {
    use base64::Engine as _;
    let mut out = html.to_string();
    for img in images {
        if img.content_id.is_empty() {
            continue;
        }
        let needle = format!("cid:{}", img.content_id);
        let data_uri = format!(
            "data:{};base64,{}",
            img.media_type,
            base64::engine::general_purpose::STANDARD.encode(&img.content)
        );
        // Byte offsets in the lowered copy line up with `out`:
        // `to_ascii_lowercase` maps byte to byte.
        let lower = out.to_ascii_lowercase();
        let mut rebuilt = String::with_capacity(out.len());
        let mut from = 0;
        while let Some(at) = lower[from..].find(&needle) {
            let start = from + at;
            let end = start + needle.len();
            let boundary = !matches!(
                lower[end..].chars().next(),
                Some(c) if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_'
            );
            rebuilt.push_str(&out[from..start]);
            rebuilt.push_str(if boundary {
                &data_uri
            } else {
                &out[start..end]
            });
            from = end;
        }
        rebuilt.push_str(&out[from..]);
        out = rebuilt;
    }
    out
}

/// The image parts of `raw` that `html` references by `cid:` URL, decoded.
///
/// Only matching parts are decoded: a message whose HTML points at one 20 kB
/// logo does not pay for the 4 MB PDF beside it. Parts above
/// [`MAX_INLINE_IMAGE_BYTES`] are dropped, and so is a message that does not
/// parse at all -- the preview then shows what it always showed.
pub fn inline_images(raw: &[u8], html: &str) -> Vec<InlineImage> {
    let mut out = Vec::new();
    let mut counter = 0usize;
    for_each_cid_image(raw, html, &mut |part, cid| {
        let disposition = part.get_content_disposition();
        let filename = disposition
            .params
            .get("filename")
            .or_else(|| part.ctype.params.get("name"))
            .cloned()
            .unwrap_or_else(|| {
                counter += 1;
                format!("inline-{}.{}", counter, mime_ext_for(&part.ctype.mimetype))
            });
        if let Ok(content) = part.get_body_raw() {
            if !content.is_empty() && content.len() <= MAX_INLINE_IMAGE_BYTES {
                out.push(InlineImage {
                    filename: sanitize_attachment_filename(&filename),
                    content_id: cid,
                    media_type: part.ctype.mimetype.to_ascii_lowercase(),
                    content,
                });
            }
        }
    });
    out
}

/// The decoded bytes of every image part of `raw` that `html` references by
/// `cid:` URL, with no size cap and no empty-part skip.
///
/// The forward's question rather than the preview's: which of the message's
/// attachments are really the body's inline graphics (Outlook signature logos
/// such as `image001.png`) and so do not belong in a forward's `attachments:`
/// list. [`inline_images`] caps what it decodes because it embeds the bytes in
/// a page; a referenced logo above that cap is still inline, so this walk
/// keeps every referenced part. The bytes are what ingest stored as the
/// attachment blob (both decode with `get_body_raw`), so a caller matches them
/// by content hash rather than by filename. A message that does not parse
/// yields nothing.
pub fn cid_referenced_image_contents(raw: &[u8], html: &str) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    for_each_cid_image(raw, html, &mut |part, _cid| {
        if let Ok(content) = part.get_body_raw() {
            out.push(content);
        }
    });
    out
}

/// Call `visit` with every `image/*` part of `raw` whose `Content-ID` `html`
/// references, in MIME order, along with its normalised Content-ID.
fn for_each_cid_image(
    raw: &[u8],
    html: &str,
    visit: &mut dyn FnMut(&mailparse::ParsedMail, String),
) {
    let Ok(parsed) = mailparse::parse_mail(raw) else {
        return;
    };
    let html_lower = html.to_ascii_lowercase();
    walk_cid_images(&parsed, &html_lower, visit);
}

fn walk_cid_images(
    part: &mailparse::ParsedMail,
    html_lower: &str,
    visit: &mut dyn FnMut(&mailparse::ParsedMail, String),
) {
    if part
        .ctype
        .mimetype
        .to_ascii_lowercase()
        .starts_with("image/")
    {
        let cid = part
            .headers
            .iter()
            .find(|h| h.get_key().eq_ignore_ascii_case("Content-ID"))
            .map(|h| normalize_cid(&h.get_value()))
            .unwrap_or_default();
        if html_references_cid(html_lower, &cid) {
            visit(part, cid);
        }
    }
    for sub in &part.subparts {
        walk_cid_images(sub, html_lower, visit);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_date_survives_multibyte_draft_filenames() {
        let empty = (String::new(), String::new());
        assert_eq!(
            resolve_date(
                &None,
                &None,
                Path::new("r\u{e9}ponse-\u{e0}-H\u{e9}l\u{e8}ne.md")
            ),
            empty
        );
        // A valid date with a multi-byte char across the time slot keeps the date.
        assert_eq!(
            resolve_date(&None, &None, Path::new("2024-01-02-123\u{e9}.md")),
            ("2024-01-02".to_string(), "2024-01-02T00:00:00".to_string())
        );
        assert_eq!(
            resolve_date(&None, &None, Path::new("2024-01-02-1430_x.md")),
            ("2024-01-02".to_string(), "2024-01-02T14:30:00".to_string())
        );
    }

    #[test]
    fn test_resolve_date_rfc2822() {
        let date = Some("Mon, 01 Jan 2024 12:00:00 +0000".to_string());
        let (display, sort) = resolve_date(&date, &None, Path::new("test.md"));
        assert_eq!(display, "2024-01-01");
        assert_eq!(sort, "2024-01-01T12:00:00");
    }

    #[test]
    fn test_resolve_date_rfc3339_sent_at() {
        let sent = Some("2024-06-15T14:30:00+02:00".to_string());
        let (display, sort) = resolve_date(&None, &sent, Path::new("test.md"));
        // Display is in sender-local time, sort key is normalised to UTC.
        assert_eq!(display, "2024-06-15");
        assert_eq!(sort, "2024-06-15T12:30:00");
    }

    /// Two emails on the same day from different timezones must sort by the
    /// actual instant, not by sender-local wallclock. Regression test for
    /// ticket #0024.
    #[test]
    fn test_resolve_date_sort_normalises_timezone() {
        // 10:00 +0200 == 08:00 UTC (earlier instant)
        let early = Some("Mon, 06 May 2024 10:00:00 +0200".to_string());
        // 09:30 +0000 == 09:30 UTC (later instant)
        let late = Some("Mon, 06 May 2024 09:30:00 +0000".to_string());
        let (_, sort_early) = resolve_date(&early, &None, Path::new("a.md"));
        let (_, sort_late) = resolve_date(&late, &None, Path::new("b.md"));
        assert!(
            sort_late > sort_early,
            "expected later UTC instant to sort higher: late={sort_late} early={sort_early}"
        );

        // Same check for the RFC3339 sent_at branch.
        let early_rfc3339 = Some("2024-05-06T10:00:00+02:00".to_string());
        let late_rfc3339 = Some("2024-05-06T09:30:00+00:00".to_string());
        let (_, sort_early) = resolve_date(&None, &early_rfc3339, Path::new("a.md"));
        let (_, sort_late) = resolve_date(&None, &late_rfc3339, Path::new("b.md"));
        assert!(
            sort_late > sort_early,
            "expected later UTC instant to sort higher: late={sort_late} early={sort_early}"
        );
    }

    #[test]
    fn test_resolve_date_naive_sent_at() {
        let sent = Some("2024-06-15T14:30:00Z".to_string());
        let (display, sort) = resolve_date(&None, &sent, Path::new("test.md"));
        assert_eq!(display, "2024-06-15");
        assert_eq!(sort, "2024-06-15T14:30:00");
    }

    #[test]
    fn test_resolve_date_filename_fallback() {
        let path = Path::new("2024-03-15-1430_sender_subject.md");
        let (display, sort) = resolve_date(&None, &None, path);
        assert_eq!(display, "2024-03-15");
        assert_eq!(sort, "2024-03-15T14:30:00");
    }

    #[test]
    fn test_resolve_date_filename_date_only() {
        let path = Path::new("2024-03-15_sender_subject.md");
        let (display, sort) = resolve_date(&None, &None, path);
        assert_eq!(display, "2024-03-15");
        assert_eq!(sort, "2024-03-15T00:00:00");
    }

    #[test]
    fn test_resolve_date_all_missing() {
        let path = Path::new("random-name.md");
        let (display, sort) = resolve_date(&None, &None, path);
        assert_eq!(display, "");
        assert_eq!(sort, "");
    }

    #[test]
    fn system_opener_matches_the_platform() {
        let expected = if cfg!(target_os = "macos") {
            "open"
        } else {
            "xdg-open"
        };
        assert_eq!(system_opener(), expected);
    }

    #[test]
    fn extract_email_address_ignores_a_gt_in_the_display_name() {
        assert_eq!(extract_email_address(r#""A > B" <a@x>"#), "a@x");
        assert_eq!(
            extract_email_address(r#""Alerts > Prod" <alerts@x.com>"#),
            "alerts@x.com"
        );
        assert_eq!(extract_email_address("plain@x.com"), "plain@x.com");
        assert_eq!(extract_email_address("broken <a@x"), "broken <a@x");
    }

    #[test]
    fn extract_email_address_takes_the_mailbox_address_never_one_in_a_name_or_comment() {
        for (raw, address) in [
            // A quoted display name holding an address (IMAP rows store it so).
            (r#""Bob <bob@x.com>" <alice@y.com>"#, "alice@y.com"),
            (
                r#""PayPal <service@paypal.com>" <x@spam.example>"#,
                "x@spam.example",
            ),
            // Graph's unquoted display name: the last `<...>`.
            ("Bob <bob@x.com> <alice@y.com>", "alice@y.com"),
            ("Doe, Jane <jane@y.com>", "jane@y.com"),
            // A comment holding an address.
            ("alice@y.com (Bob <bob@x.com>)", "alice@y.com"),
            ("<alice@y.com> (Bob <bob@x.com>)", "alice@y.com"),
            // A decoded encoded-word name that reads as an address, a comma
            // after it making it a mailbox of its own to RFC 5322.
            ("bob@x.com <alice@y.com>", "alice@y.com"),
            // Decoded with its comma, an older row's name reads as a mailbox
            // of its own, and a reply passes over it to the bracketed one;
            // the backfill writes such a row again from its raw.
            (
                "bob@blocked.example, <alice@ok.example>",
                "alice@ok.example",
            ),
            (
                "bob@blocked.example, Sales <alice@ok.example>",
                "alice@ok.example",
            ),
            // One opening a comment or a quoted string it never closes: a
            // literal, which hides neither the `<...>` after it nor a comment.
            (
                "bob@blocked.example ( <alice@ok.example>",
                "alice@ok.example",
            ),
            (
                "x (y <alice@ok.example> (Bob <bob@x.com>)",
                "alice@ok.example",
            ),
            (
                r#"bob@blocked.example" <alice@ok.example> (Bob <bob@x.com>)"#,
                "alice@ok.example",
            ),
            // So is a comment never closed: its `,` ends a mailbox, and the
            // one after it holds the first `<...>`.
            ("alice@y.com (Bob, <bob@x.com>", "bob@x.com"),
            // Several mailboxes: the first holding a `<...>`, read by its
            // last one.
            ("A <a@x.com>, B <b@y.com>", "a@x.com"),
            ("A <a@x.com> <b@x.com>, B <c@y.com>", "b@x.com"),
            (r#""A, <a@x.com>" <b@x.com>, C <c@y.com>"#, "b@x.com"),
            ("Bob <bob@x.com> <alice@y.com>, c@y.com", "alice@y.com"),
            (
                "x@blocked.example, Alice <alice@ok.example>",
                "alice@ok.example",
            ),
            (
                "Alice <alice@ok.example>, x@blocked.example",
                "alice@ok.example",
            ),
            ("John <john@x.com, c@z.com, D <d@z.com>", "d@z.com"),
            // A mailbox naming no address is passed over.
            ("Doe, Jane <jane@y.com>, b@y.com", "jane@y.com"),
            // No `<...>`: RFC 5322's first mailbox, a group's first member.
            ("a@x.com, b@y.com", "a@x.com"),
            ("Team: a@x.com, b@y.com;", "a@x.com"),
            ("John <john@x.com, c@z.com", "c@z.com"),
            // Nothing parses and nothing is bracketed: the bare token.
            ("Bob, alice@y.com (x <bob@x.com>)", "alice@y.com"),
        ] {
            assert_eq!(extract_email_address(raw), address, "{raw}");
        }
        // Naming no mailbox keeps the old answer: the header, trimmed.
        assert_eq!(extract_email_address(" (unknown) "), "(unknown)");
        assert_eq!(
            extract_email_address("undisclosed-recipients:;"),
            "undisclosed-recipients:;"
        );
    }

    /// The `From` a raw message carrying `from` is stored with.
    fn stored_from(from: &str) -> String {
        let raw = format!("From: {from}\r\nTo: me@x.com\r\nSubject: s\r\n\r\nbody\r\n");
        parse_rfc822_to_fetched_email(raw.as_bytes()).unwrap().from
    }

    #[test]
    fn an_encoded_word_decoding_to_syntax_is_stored_inside_a_quoted_name() {
        // Each decodes to a `(` or a `"` that, read as syntax, hides the
        // mailbox or names one only a comment carries; every other client
        // reads x@blocked.example.
        for (wire, stored) in [
            (
                "=?utf-8?q?=28?= <x@blocked.example> (=?utf-8?q?=29?=)",
                r#""(" <x@blocked.example>"#,
            ),
            (
                "=?utf-8?q?=28?= <x@blocked.example> (=?utf-8?q?=29_=3Calice=40ok.example=3E_=28?=)",
                r#""(" <x@blocked.example>"#,
            ),
            (
                "=?utf-8?q?=22?= <x@blocked.example> (=?utf-8?q?=22=3Calice=40ok.example=3E?=)",
                r#""\"" <x@blocked.example>"#,
            ),
            (
                "=?utf-8?q?bob=40blocked.example=2C?= <alice@ok.example>",
                r#""bob@blocked.example," <alice@ok.example>"#,
            ),
        ] {
            let from = stored_from(wire);
            assert_eq!(from, stored, "{wire}");
            let address = stored.rsplit_once('<').unwrap().1.trim_end_matches('>');
            assert_eq!(mailbox_addresses(&from), [address], "{wire}");
            assert_eq!(extract_email_address(&from), address, "{wire}");
        }
    }

    /// An ordinary header is stored as main stored it, its decoded value, so
    /// the reader header, the TUI, a reply's attribution line
    /// ([`readable_sender`], [`sender_display_name`]) and Copy sender and a
    /// reply's `To` ([`extract_email_address`]) read it as they did; one with
    /// no encoded-word is never parsed and rebuilt, so its comments and bare
    /// names stay.
    #[test]
    fn an_ordinary_address_header_reads_as_it_always_did() {
        for (wire, stored, readable, name, address) in [
            (
                "Jane Doe <jane@x.com>",
                "Jane Doe <jane@x.com>",
                "Jane Doe <jane@x.com>",
                "Jane Doe",
                "jane@x.com",
            ),
            (
                r#""Doe, Jane" <jane@x.com>"#,
                r#""Doe, Jane" <jane@x.com>"#,
                "Doe, Jane <jane@x.com>",
                "Doe, Jane",
                "jane@x.com",
            ),
            (
                "jane@x.com",
                "jane@x.com",
                "jane@x.com",
                "jane@x.com",
                "jane@x.com",
            ),
            (
                "<jane@x.com>",
                "<jane@x.com>",
                "jane@x.com",
                "jane@x.com",
                "jane@x.com",
            ),
            (
                r#""jane@x.com" <jane@x.com>"#,
                r#""jane@x.com" <jane@x.com>"#,
                "jane@x.com",
                "jane@x.com",
                "jane@x.com",
            ),
            (
                "=?utf-8?q?J=C3=BCrgen_M=C3=BCller?= <j@x.com>",
                "Jürgen Müller <j@x.com>",
                "Jürgen Müller <j@x.com>",
                "Jürgen Müller",
                "j@x.com",
            ),
            (
                "Alice (Team) <a@x.com>",
                "Alice (Team) <a@x.com>",
                "Alice (Team) <a@x.com>",
                "Alice (Team)",
                "a@x.com",
            ),
            (
                "root@x.com (Cron Daemon)",
                "root@x.com (Cron Daemon)",
                "root@x.com (Cron Daemon)",
                "root@x.com (Cron Daemon)",
                "root@x.com",
            ),
            (
                "CCBE [TUBVCMS] <r@x.com>",
                "CCBE [TUBVCMS] <r@x.com>",
                "CCBE [TUBVCMS] <r@x.com>",
                "CCBE [TUBVCMS]",
                "r@x.com",
            ),
            (
                r#""Say \"hi\" \\ bye" <a@x.com>"#,
                r#""Say \"hi\" \\ bye" <a@x.com>"#,
                r#"Say "hi" \ bye <a@x.com>"#,
                r#"Say "hi" \ bye"#,
                "a@x.com",
            ),
        ] {
            let from = stored_from(wire);
            assert_eq!(from, stored, "{wire}");
            assert_eq!(readable_sender(&from), readable, "{wire}");
            assert_eq!(sender_display_name(&from), name, "{wire}");
            assert_eq!(extract_email_address(&from), address, "{wire}");
        }
        // A comment written in an encoded-word stays in a parsed header: the
        // parser keeps it in an encoded name, and a nameless mailbox is named
        // by it.
        for (wire, stored, readable) in [
            (
                "=?utf-8?q?Alice?= (Team) <a@x.com>",
                r#""Alice (Team)" <a@x.com>"#,
                "Alice (Team) <a@x.com>",
            ),
            (
                "root@x.com (=?utf-8?q?Cron_D=C3=A6mon?=)",
                "Cron Dæmon <root@x.com>",
                "Cron Dæmon <root@x.com>",
            ),
            (
                "<root@x.com> (=?utf-8?q?D=C3=A6mon?=)",
                "Dæmon <root@x.com>",
                "Dæmon <root@x.com>",
            ),
            // The parser rejects a comment before the address: the address.
            (
                "(=?utf-8?q?D=C3=A6mon?=) root@x.com",
                "root@x.com",
                "root@x.com",
            ),
            (
                "=?utf-8?q?Bob?= <bob@x.com> (note)",
                "Bob <bob@x.com>",
                "Bob <bob@x.com>",
            ),
        ] {
            let from = stored_from(wire);
            assert_eq!(from, stored, "{wire}");
            assert_eq!(readable_sender(&from), readable, "{wire}");
        }
    }

    /// In a list, a nameless mailbox keeps its `<...>` and its comment, so
    /// the store reads the same last `<...>` as the raw value and shows what
    /// it showed.
    #[test]
    fn a_nameless_recipient_keeps_its_brackets_and_its_comment() {
        let raw = concat!(
            "From: a@x.com\r\n",
            "To: a@x.com (=?utf-8?q?A=C3=A4_=28x=29?=), <b@y.com>, G: c@z.com (C);\r\n",
            "Cc: =?utf-8?q?=28?= <alice@ok.example>, <x@blocked.example>\r\n",
            "\r\nbody\r\n"
        );
        let email = parse_rfc822_to_fetched_email(raw.as_bytes()).unwrap();
        assert_eq!(email.to, r"a@x.com (Aä \(x\)), <b@y.com>, G: c@z.com (C);");
        assert_eq!(
            readable_recipients(&email.to),
            r"a@x.com (Aä \(x\)), b@y.com, G: c@z.com (C);"
        );
        let each: Vec<String> = crate::addresses::split_addresses(&email.to)
            .iter()
            .map(|r| extract_email_address(r))
            .collect();
        assert_eq!(each, ["a@x.com", "b@y.com", "c@z.com"]);
        let cc = email.cc.unwrap();
        assert_eq!(cc, r#""(" <alice@ok.example>, <x@blocked.example>"#);
        assert_eq!(
            mailbox_addresses(&cc),
            ["alice@ok.example", "x@blocked.example"]
        );
        let element = |address: &str, bracketed: bool, comment: &str| RawElement {
            address: address.to_string(),
            bracketed,
            comment: comment.to_string(),
        };
        assert_eq!(
            raw_elements(r"a@x.com (A (n) \)), <b@y.com>(B)(=?utf-8?q?C?=), G: (D) d@z.com;"),
            [
                element("a@x.com", false, "A (n) )"),
                element("b@y.com", true, "B C"),
                element("G", false, ""),
                element("d@z.com", false, "D"),
                element("", false, ""),
            ]
        );
    }

    /// mailparse ends a comment at its first `)`, nested or escaped: a parse
    /// that so reads a mailbox the raw value names out of the header is not
    /// kept.
    #[test]
    fn a_parse_that_loses_a_mailbox_the_raw_value_names_is_not_kept() {
        for (wire, stored) in [
            (
                "alice@ok.example=?utf-8?q?=3A?=a( x@blocked.example(c) ",
                "x@blocked.example, alice@ok.example=?utf-8?q?=3A?=a",
            ),
            (
                "=?utf-8?q?=3C?=Spam<x@blocked.example>=?utf-8?q?=29?= ; G:",
                "x@blocked.example",
            ),
            // Kept: it reads both, and the comment is written back escaped.
            (
                "alice@ok.example(=?utf-8?q?=29_=3Calice=40ok.example=3E?=) ; x@blocked.example ",
                r"alice@ok.example (\) <alice@ok.example>), x@blocked.example",
            ),
            // Broken text around an address: only the address is stored.
            (
                ")aalice@ok.example =?utf-8?q?=22?=(x@blocked.example ",
                "x@blocked.example, aalice@ok.example",
            ),
        ] {
            let from = stored_from(wire);
            assert_eq!(from, stored, "{wire}");
            assert!(
                mailbox_addresses(&from).contains(&"x@blocked.example".to_string()),
                "{wire}"
            );
        }
    }

    #[test]
    fn every_address_header_is_stored_mailbox_by_mailbox() {
        let raw = concat!(
            "From: a@x.com\r\n",
            "To: =?utf-8?q?Doe=2C_Jane?= <jane@x.com>, bob@y.com,\r\n",
            " =?utf-8?q?=28?= <carol@z.com>\r\n",
            "Cc: undisclosed-recipients:;\r\n",
            "Reply-To: Team: =?utf-8?q?A=22?= <a@x.com>, b@y.com;\r\n",
            "Bcc: =?utf-8?q?=3Ceve=40x.com=3E?= <dan@x.com>\r\n",
            "\r\nbody\r\n"
        );
        let email = parse_rfc822_to_fetched_email(raw.as_bytes()).unwrap();
        assert_eq!(
            email.to,
            r#""Doe, Jane" <jane@x.com>, bob@y.com, "(" <carol@z.com>"#
        );
        assert_eq!(email.cc.as_deref(), Some("undisclosed-recipients:;"));
        assert_eq!(
            email.reply_to.as_deref(),
            Some(r#"Team: "A\"" <a@x.com>, b@y.com;"#)
        );
        assert_eq!(email.bcc.as_deref(), Some(r#""<eve@x.com>" <dan@x.com>"#));
        let each: Vec<String> = crate::addresses::split_addresses(&email.to)
            .iter()
            .map(|r| extract_email_address(r))
            .collect();
        assert_eq!(each, ["jane@x.com", "bob@y.com", "carol@z.com"]);
        let missing = parse_rfc822_to_fetched_email(b"Subject: s\r\n\r\nbody\r\n").unwrap();
        assert_eq!(
            (missing.from.as_str(), missing.to.as_str()),
            ("(unknown)", "(unknown)")
        );
        assert_eq!(missing.cc, None);
    }

    #[test]
    fn an_encoded_address_header_nothing_parses_is_stored_as_the_addresses_its_raw_names() {
        // No encoded-word: kept as it came, whether it parses or not.
        assert_eq!(stored_from("John <john@x.com"), "John <john@x.com");
        assert_eq!(stored_from("MAILER-DAEMON"), "MAILER-DAEMON");
        assert_eq!(
            stored_from("Foo Bar <foo@bar.com> Baz"),
            "Foo Bar <foo@bar.com> Baz"
        );
        assert_eq!(
            stored_from("x@blocked.example (c) alice@ok.example"),
            "x@blocked.example (c) alice@ok.example"
        );
        // An encoded-word the parser rejects: never the decoded text, where a
        // `<`, `(` or `)` it decoded to may hide the mailbox or name another,
        // but the addresses the raw value names, in order.
        for (wire, stored) in [
            (
                "=?utf-8?q?=28?= <x@blocked.example> (=?utf-8?q?=29?=) junk",
                "x@blocked.example",
            ),
            (
                "Spam <x@blocked.example>, =?utf-8?q?=3C?=",
                "x@blocked.example",
            ),
            ("x@blocked.example, =?utf-8?q?=3C?=", "x@blocked.example"),
            (
                "x@blocked.example, =?utf-8?q?=3C?= alice@ok.example =?utf-8?q?=3E?=",
                "x@blocked.example, alice@ok.example",
            ),
            (
                "x@blocked.example (c), =?utf-8?q?=3C?= alice@ok.example =?utf-8?q?=3E?=",
                "x@blocked.example, alice@ok.example",
            ),
            ("=?utf-8?q?=28?=<x@blocked.example>, )", "x@blocked.example"),
            (
                "x@blocked.example (=?utf-8?q?=3Calice=40ok.example=3E,?=), =?utf-8?q?=3C?=",
                "x@blocked.example",
            ),
        ] {
            let from = stored_from(wire);
            assert_eq!(from, stored, "{wire}");
            assert!(
                mailbox_addresses(&from).contains(&"x@blocked.example".to_string()),
                "{wire}"
            );
            assert_eq!(extract_email_address(&from), "x@blocked.example", "{wire}");
        }
        // Nor does its raw value name any address: decoded, as before.
        assert_eq!(stored_from("=?utf-8?q?MAILER-DAEMON?="), "MAILER-DAEMON");
    }

    /// Random headers built from addresses, syntax and encoded-words decoding
    /// to syntax: the stored header reads every address the raw value reads
    /// (the piece of it holding the `@` when syntax clings to it), and no
    /// address the raw value carries only in a comment or an encoded-word.
    #[test]
    fn no_encoded_word_hides_or_invents_a_mailbox() {
        let fragments = [
            "x@blocked.example",
            "<x@blocked.example>",
            "alice@ok.example",
            "<alice@ok.example>",
            "Spam",
            "\"Q, <x>\"",
            "G:",
            ";",
            ",",
            "(c)",
            "(",
            ")",
            "\"",
            "<",
            ">",
            "\\",
            "a",
            "=?utf-8?q?=3C?=",
            "=?utf-8?q?=3E?=",
            "=?utf-8?q?=28?=",
            "=?utf-8?q?=29?=",
            "=?utf-8?q?=22?=",
            "=?utf-8?q?=2C?=",
            "=?utf-8?q?=3B?=",
            "=?utf-8?q?=3A?=",
            "=?utf-8?q?A?=",
            "=?utf-8?q?x=40blocked.example?=",
            "(=?utf-8?q?=29_=3Calice=40ok.example=3E?=)",
            "(=?utf-8?q?D=C3=A6mon?=)",
            "\"john.doe\"@example.com",
            "\"a,b\"@x.example",
        ];
        // xorshift64, seeded: the same headers on every run.
        let mut seed: u64 = 0x2545_F491_4F6C_DD1D;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for _ in 0..20_000 {
            let mut wire = String::new();
            for _ in 0..=next() % 7 {
                wire.push_str(fragments[(next() % fragments.len() as u64) as usize]);
                if next() % 2 == 0 {
                    wire.push(' ');
                }
            }
            if !holds_encoded_word(&wire) {
                // Stored as it came, and so read as it reads.
                assert_eq!(stored_from(&wire).trim(), wire.trim());
                continue;
            }
            let raw = format!("From: {wire}\r\n\r\n");
            let (header, _) = mailparse::parse_header(raw.as_bytes()).unwrap();
            let undecoded = undecoded_value(&header);
            let stored = stored_address_list(&header);
            let read = mailbox_addresses(&stored);
            for piece in raw_mailboxes(&undecoded) {
                assert!(
                    read.contains(&piece),
                    "{wire:?} is stored {stored:?}, which hides {piece}"
                );
            }
            let uncommented: String = uncommented_chars(&undecoded)
                .iter()
                .map(|&(_, c, _)| c)
                .collect();
            for address in &read {
                assert!(
                    uncommented.contains(address.as_str()),
                    "{wire:?} is stored {stored:?}, which names {address}"
                );
            }
        }
    }

    /// A `<` inside a quoted string is the name's, as RFC 5322 reads it: the
    /// store writes one so when an encoded-word decoded to it.
    #[test]
    fn a_quoted_bracket_names_no_mailbox() {
        for (wire, stored) in [
            (
                "x@blocked.example, =?utf-8?q?=3C?= G:;",
                r#"x@blocked.example, "< G":;"#,
            ),
            (
                "<x@blocked.example>; =?utf-8?q?=3C?= G:;",
                r#"<x@blocked.example>, "< G":;"#,
            ),
        ] {
            let from = stored_from(wire);
            assert_eq!(from, stored, "{wire}");
            assert_eq!(mailbox_addresses(&from), ["x@blocked.example"], "{wire}");
        }
        let quoted = r#""Bob <bob@x.com>" <alice@y.com>"#;
        assert_eq!(mailbox_addresses(quoted), ["alice@y.com"]);
        assert_eq!(readable_sender(quoted), "Bob <bob@x.com> <alice@y.com>");
        // An older row holding only a quoted name: no mailbox is read in a
        // `<...>` of it, and its text is shown as it is.
        let only = r#""Bob <bob@x.com>""#;
        assert_eq!(readable_sender(only), only);
        assert_eq!(sender_display_name(only), only);
        assert_eq!(
            mailbox_addresses(r#""Bob <bob@x.com>" alice@y.com"#),
            ["alice@y.com"]
        );
        assert_eq!(
            mailbox_addresses(r#""Alerts > Prod" <a@x.com> ("<b@y.com>")"#),
            ["a@x.com"]
        );
        // A `"` never closed quotes nothing.
        assert_eq!(mailbox_addresses(r#"" <x@y.com>"#), ["x@y.com"]);
    }

    /// The table `clients/desktop/src/lib/mailbox.test.ts` runs through
    /// `senderAddress`, so Copy sender copies what a reply goes to.
    #[test]
    fn the_sender_address_the_desktop_reads_too() {
        for (from, address) in [
            (r#""(" <x@blocked.example>"#, "x@blocked.example"),
            (r#""\"" <x@blocked.example>"#, "x@blocked.example"),
            (
                r#""bob@blocked.example," <alice@ok.example>"#,
                "alice@ok.example",
            ),
            ("x@y.example (Cron Daemon)", "x@y.example"),
            ("x@blocked.example (c) alice@ok.example", "alice@ok.example"),
            ("a@x.example, b@y.example", "a@x.example"),
            ("Team: a@x.example, b@y.example;", "a@x.example"),
            (
                "Bob, alice@y.example (x <bob@x.example>)",
                "alice@y.example",
            ),
            ("John <john@x.example", "John <john@x.example"),
            ("MAILER-DAEMON", "MAILER-DAEMON"),
            (
                "Team: alice@ok.example;, x@blocked.example",
                "alice@ok.example",
            ),
            ("a@x.example, , b@y.example", "a@x.example"),
            (r#"x@blocked.example, "< G":;"#, "x@blocked.example"),
            ("x@blocked.example, alice@ok.example", "x@blocked.example"),
            (r#""Bob <bob@x.example>""#, r#""Bob <bob@x.example>""#),
            (
                r#""Bob <bob@x.example>" alice@y.example"#,
                "alice@y.example",
            ),
            ("Cron Dæmon <root@x.example>", "root@x.example"),
            (r#"<x@blocked.example>, "< G":;"#, "x@blocked.example"),
            // A quoted local part is the address's (PERSO-261).
            (r#""john.doe"@example.com"#, r#""john.doe"@example.com"#),
            (
                r#""john.doe"@example.com, c@y.example"#,
                r#""john.doe"@example.com"#,
            ),
            (
                r#"John <"john.doe"@example.com>"#,
                r#""john.doe"@example.com"#,
            ),
            (r#""john doe"@example.com (J)"#, r#""john doe"@example.com"#),
            (r#""a,b"@x.example, c@y.example"#, r#""a,b"@x.example"#),
            // Several mailboxes: the first holding a `<...>`, by its last one.
            ("A <a@x.example>, B <b@y.example>", "a@x.example"),
            (
                "x@blocked.example, Alice <alice@ok.example>",
                "alice@ok.example",
            ),
            (
                "<x@blocked.example>, Alice <alice@ok.example>",
                "x@blocked.example",
            ),
            (
                "Bob <bob@x.example> <alice@y.example>, c@z.example",
                "alice@y.example",
            ),
            ("Doe, Jane <jane@y.example>", "jane@y.example"),
            ("alice@y.example (Bob, <bob@x.example>", "bob@x.example"),
            (
                r#"x@blocked.example ("), alice@ok.example"#,
                "x@blocked.example",
            ),
            // An older row's encoded-word name decoded to an address and a
            // comma: the bracketed mailbox, as main answered.
            ("x@blocked.example, <alice@ok.example>", "alice@ok.example"),
            // Only a `"` never closed is a literal.
            (
                r#""Doe, <x@y.example>" Bo"b <b@x.example>, c@y.example"#,
                "b@x.example",
            ),
        ] {
            assert_eq!(extract_email_address(from), address, "{from}");
        }
    }

    /// An address is compared lowercase, a quoted local part that needs no
    /// quotes unquoted and any other kept quoted (PERSO-261).
    #[test]
    fn an_address_is_compared_lowercase_and_unquoted_where_it_can_be() {
        for (address, comparable) in [
            ("Spam@Example.COM", "spam@example.com"),
            (r#""John.Doe"@Example.com"#, "john.doe@example.com"),
            (r#""john doe"@example.com"#, r#""john doe"@example.com"#),
            (r#""john..doe"@example.com"#, r#""john..doe"@example.com"#),
            ("(unknown)", "(unknown)"),
        ] {
            assert_eq!(comparable_address(address), comparable, "{address}");
        }
    }

    /// A quoted string an `@` follows is a local part, read as written; any
    /// other quoted string is a name (PERSO-261).
    #[test]
    fn a_quoted_local_part_is_read_with_its_address() {
        for (raw, addresses) in [
            (
                r#""john.doe"@example.com"#,
                &[r#""john.doe"@example.com"#][..],
            ),
            (
                r#""john.doe"@example.com, c@y.com"#,
                &[r#""john.doe"@example.com"#, "c@y.com"],
            ),
            (
                r#"G: "john.doe"@example.com, c@y.com;"#,
                &[r#""john.doe"@example.com"#, "c@y.com"],
            ),
            (
                r#"John <"john.doe"@example.com>, c@y.com"#,
                &[r#""john.doe"@example.com"#, "c@y.com"],
            ),
            (
                r#""john doe"@example.com (J), c@y.com"#,
                &[r#""john doe"@example.com"#, "c@y.com"],
            ),
            (
                r#""a,b; c"@x.com, c@y.com"#,
                &[r#""a,b; c"@x.com"#, "c@y.com"],
            ),
            (r#""a\"b"@x.com"#, &[r#""a\"b"@x.com"#]),
            // A comment between two addresses: every token, a local part
            // whole.
            (r#""j d"@x.com (c) a@y.com"#, &["a@y.com", r#""j d"@x.com"#]),
            // No `@` follows: a name.
            (r#""Bob" a@x.com"#, &["a@x.com"]),
            (r#""Bob <b@x.com>" <a@x.com>"#, &["a@x.com"]),
            (r#""b@x.com""#, &[]),
        ] {
            assert_eq!(mailbox_addresses(raw), addresses, "{raw}");
        }
        // An ordinary header holding one is stored as it came.
        let wire = r#""john.doe"@example.com, c@y.com"#;
        assert_eq!(stored_from(wire), wire);
        let each: Vec<String> = crate::addresses::split_addresses(wire)
            .iter()
            .map(|r| extract_email_address(r))
            .collect();
        assert_eq!(each, [r#""john.doe"@example.com"#, "c@y.com"]);
        // One with an encoded-word keeps it whole too.
        for (wire, stored) in [
            (
                r#"=?utf-8?q?J?= <"john.doe"@example.com>"#,
                r#"J <"john.doe"@example.com>"#,
            ),
            // mailparse reads a bare one as a display name running on to the
            // next mailbox (`"john.doe@example.com, C" <c@y.com>`): a parse
            // losing a mailbox the raw value names, so its addresses instead.
            (
                r#""john.doe"@example.com, =?utf-8?q?C?= <c@y.com>"#,
                r#""john.doe"@example.com, c@y.com"#,
            ),
        ] {
            let from = stored_from(wire);
            assert_eq!(from, stored, "{wire}");
            assert_eq!(
                extract_email_address(&from),
                r#""john.doe"@example.com"#,
                "{wire}"
            );
        }
    }

    /// Before decoding every `<` outside a quoted string is syntax: a raw
    /// value names the address in each `<...>`, and the store keeps every
    /// one (PERSO-261).
    #[test]
    fn the_raw_value_names_every_bracketed_mailbox() {
        let wire = "<x@blocked.example> (=?utf-8?q?=22?=) =?utf-8?q?=22?= <alice@ok.example>";
        assert_eq!(
            raw_addresses(wire),
            ["x@blocked.example", "alice@ok.example"]
        );
        assert_eq!(mailbox_addresses(wire), ["alice@ok.example"]);
        let from = stored_from(wire);
        assert_eq!(from, "x@blocked.example, alice@ok.example");
        assert_eq!(
            mailbox_addresses(&from),
            ["x@blocked.example", "alice@ok.example"]
        );
        assert_eq!(
            raw_addresses(r#"Alerts > Prod <a@x.com> <b@y.com>, "<c@z.com>" <d@z.com>"#),
            ["a@x.com", "b@y.com", "d@z.com"]
        );
    }

    #[test]
    fn a_bare_header_with_a_comment_between_addresses_names_every_token() {
        // The mailbox's text holds whitespace: every token instead, the
        // last first.
        let raw = "x@blocked.example (c) alice@ok.example";
        assert_eq!(
            mailbox_addresses(raw),
            ["alice@ok.example", "x@blocked.example"]
        );
        assert_eq!(extract_email_address(raw), "alice@ok.example");
        // Mailbox by mailbox, each address once.
        assert_eq!(
            mailbox_addresses("a@x.com b@y.com, a@x.com"),
            ["b@y.com", "a@x.com"]
        );
        assert_eq!(
            mailbox_addresses("c@z.com, a@x.com (c) b@y.com"),
            ["c@z.com", "b@y.com", "a@x.com"]
        );
        assert_eq!(extract_email_address("x@y.com (Cron Daemon)"), "x@y.com");
    }

    #[test]
    fn mailbox_addresses_names_every_unbracketed_mailbox_and_one_bracketed() {
        assert_eq!(
            mailbox_addresses("a@x.com, Team: b@y.com, c@x.com;"),
            ["a@x.com", "b@y.com", "c@x.com"]
        );
        // Each mailbox by its own last `<...>`, and never a bare token beside
        // one.
        assert_eq!(
            mailbox_addresses(r#"A <a@x.com>, "B <z@z.com>" <b@y.com>"#),
            ["a@x.com", "b@y.com"]
        );
        assert_eq!(
            mailbox_addresses("x@blocked.example, Alice <alice@ok.example>"),
            ["x@blocked.example", "alice@ok.example"]
        );
        assert_eq!(
            mailbox_addresses("x@blocked.example <alice@ok.example>; G: <c@z.com>, d@z.com;"),
            ["alice@ok.example", "c@z.com", "d@z.com"]
        );
        assert_eq!(
            mailbox_addresses("Bob <bob@x.com> <alice@y.com>, c@z.com"),
            ["alice@y.com", "c@z.com"]
        );
        assert_eq!(mailbox_addresses("John <john@x.com, c@z.com"), ["c@z.com"]);
        assert!(mailbox_addresses("").is_empty());
        assert!(mailbox_addresses("<>").is_empty());
        assert!(mailbox_addresses("Bob <bob@x.com> <alice@y.com").is_empty());
        assert!(mailbox_addresses("(unknown)").is_empty());
        assert!(mailbox_addresses("undisclosed-recipients:;").is_empty());
        assert!(mailbox_addresses("John <john@x.com").is_empty());
    }

    #[test]
    fn a_sender_is_shown_unquoted_and_by_the_mailbox_mailbox_addresses_reads() {
        for (raw, name, readable) in [
            (
                r#""Doe, Jane" <jane@x.com>"#,
                "Doe, Jane",
                "Doe, Jane <jane@x.com>",
            ),
            (
                r#""Say \"hi\" \\ bye" <a@x.com>"#,
                r#"Say "hi" \ bye"#,
                r#"Say "hi" \ bye <a@x.com>"#,
            ),
            (
                r#""Bob <bob@x.com>" <alice@y.com>"#,
                "Bob <bob@x.com>",
                "Bob <bob@x.com> <alice@y.com>",
            ),
            // A comment stays in the name, the address is read without one.
            (
                "Jane (work) <jane@x.com> (via <list@y.com>)",
                "Jane (work)",
                "Jane (work) <jane@x.com>",
            ),
            // Graph's name that only repeats the address.
            (r#""A@X.com" <a@x.com>"#, "a@x.com", "a@x.com"),
            ("<a@x.com>", "a@x.com", "a@x.com"),
            (" a@x.com ", "a@x.com", "a@x.com"),
            ("(unknown)", "(unknown)", "(unknown)"),
            // An unclosed `(` is text, and the `<...>` after it names the
            // mailbox.
            (
                "bob@x.com ( <alice@y.com>",
                "bob@x.com (",
                "bob@x.com ( <alice@y.com>",
            ),
            // An unclosed quote is text, as written.
            (r#"Bo"b <b@x.com>"#, r#"Bo"b"#, r#"Bo"b <b@x.com>"#),
            // A backslash outside a quoted string is text too.
            (
                r"CORP\robin <r@x.com>",
                r"CORP\robin",
                r"CORP\robin <r@x.com>",
            ),
            // A quoted string closed before a `"` never closed is opened.
            (
                r#""Doe, Jane" Bo"b <b@x.com>"#,
                r#"Doe, Jane Bo"b"#,
                r#"Doe, Jane Bo"b <b@x.com>"#,
            ),
            // Several mailboxes: the name is that of the one a reply goes
            // to, and the reader shows the header whole.
            ("A <a@x.com>, B <b@y.com>", "A", "A <a@x.com>, B <b@y.com>"),
            (
                "x@blocked.example, Alice <alice@ok.example>",
                "Alice",
                "x@blocked.example, Alice <alice@ok.example>",
            ),
            (
                "x@blocked.example, <alice@ok.example>",
                "alice@ok.example",
                "x@blocked.example, <alice@ok.example>",
            ),
            (
                r#""Doe, Jane" <jane@x.com>, B <b@y.com>"#,
                "Doe, Jane",
                r#"Doe, Jane <jane@x.com>, B <b@y.com>"#,
            ),
        ] {
            assert_eq!(sender_display_name(raw), name, "{raw}");
            assert_eq!(readable_sender(raw), readable, "{raw}");
        }
        assert_eq!(
            readable_recipients(r#""Doe, Jane" <jane@x.com>, "b@y.com" <b@y.com>,c@z.com"#),
            "Doe, Jane <jane@x.com>, b@y.com, c@z.com"
        );
        assert_eq!(readable_recipients(""), "");
    }

    // -----------------------------------------------------------------------
    // looks_like_html / html_to_markdown (signature conversion)
    // -----------------------------------------------------------------------

    #[test]
    fn looks_like_html_detects_tags_and_ignores_plain_markdown() {
        assert!(looks_like_html("<p>Robin</p>"));
        assert!(looks_like_html("line<br>next"));
        assert!(looks_like_html(r#"<a href="mailto:x@y.z">x</a>"#));
        assert!(!looks_like_html("-- \nRobin\n[x](mailto:x@y.z)"));
        assert!(!looks_like_html("plain text, no tags"));
    }

    #[test]
    fn html_to_markdown_converts_a_rich_signature() {
        let html = "<p>--<br>\nRobin<br>\nAssistant to Sylvain Hellin<br>\n\
<a href=\"mailto:robin@example.com\">robin@example.com</a></p>";
        let md = html_to_markdown(html);
        // No raw tags survive.
        assert!(!md.contains('<'), "raw HTML leaked: {md:?}");
        assert!(!md.contains('>'), "raw HTML leaked: {md:?}");
        // The link is Markdown, not a bare URL or an <a>.
        assert!(
            md.contains("[robin@example.com](mailto:robin@example.com)"),
            "link not preserved: {md:?}"
        );
        // Line structure preserved as Markdown hard breaks (two trailing spaces).
        assert!(md.contains("--  \nRobin"), "line breaks lost: {md:?}");
        assert!(md.contains("Assistant to Sylvain Hellin"));
    }

    #[test]
    fn html_to_markdown_handles_emphasis_and_entities() {
        let md = html_to_markdown("<strong>Jane &amp; Co</strong><br><em>Team</em>");
        assert_eq!(md, "**Jane & Co**  \n*Team*");
    }

    #[test]
    fn html_to_markdown_keeps_image_logos() {
        let html = "<p>Robin<br>\n\
<img src=\"https://cdn.example.com/logo.png\" alt=\"Acme logo\"></p>";
        let md = html_to_markdown(html);
        assert!(!md.contains('<'), "raw HTML leaked: {md:?}");
        assert!(
            md.contains("![Acme logo](https://cdn.example.com/logo.png)"),
            "image dropped: {md:?}"
        );
    }

    #[test]
    fn html_to_markdown_image_without_alt_uses_empty_alt() {
        let md = html_to_markdown("<img src=\"https://example.com/x.png\">");
        assert_eq!(md, "![](https://example.com/x.png)");
    }

    // -----------------------------------------------------------------------
    // compress_uid_set
    // -----------------------------------------------------------------------

    #[test]
    fn test_compress_uid_set_ranges() {
        assert_eq!(compress_uid_set(&[1, 2, 3, 5, 7, 8, 9]), "1:3,5,7:9");
    }

    #[test]
    fn test_compress_uid_set_empty() {
        assert_eq!(compress_uid_set(&[]), "");
    }

    #[test]
    fn test_compress_uid_set_single() {
        assert_eq!(compress_uid_set(&[42]), "42");
    }

    #[test]
    fn test_compress_uid_set_unsorted() {
        assert_eq!(compress_uid_set(&[5, 3, 1, 2, 4]), "1:5");
    }

    #[test]
    fn test_compress_uid_set_non_contiguous() {
        assert_eq!(compress_uid_set(&[1, 3, 5]), "1,3,5");
    }

    // -----------------------------------------------------------------------
    // slugify_subject
    // -----------------------------------------------------------------------

    #[test]
    fn test_slugify_subject_normal() {
        assert_eq!(slugify_subject("Hello World"), "hello-world");
    }

    #[test]
    fn test_slugify_subject_unicode() {
        let result = slugify_subject("Prufung Ergebnis");
        assert!(result.contains("prufung"));
    }

    #[test]
    fn test_slugify_subject_empty() {
        assert_eq!(slugify_subject(""), "");
    }

    #[test]
    fn test_slugify_subject_long() {
        let long = "a ".repeat(30);
        let result = slugify_subject(&long);
        assert!(result.len() <= 40);
    }

    #[test]
    fn test_slugify_subject_special_chars() {
        assert_eq!(slugify_subject("Re: Hello! @#$ World?"), "re-hello-world");
    }

    #[test]
    fn test_slugify_subject_consecutive_hyphens() {
        assert_eq!(slugify_subject("hello   world"), "hello-world");
    }

    // -----------------------------------------------------------------------
    // slugify_sender
    // -----------------------------------------------------------------------

    #[test]
    fn test_slugify_sender_display_name() {
        assert_eq!(slugify_sender("John Doe <john@example.com>"), "john-doe");
    }

    #[test]
    fn test_slugify_sender_bare_email() {
        assert_eq!(slugify_sender("john@example.com"), "john");
    }

    #[test]
    fn test_slugify_sender_no_display_name() {
        assert_eq!(slugify_sender("<john@example.com>"), "john");
    }

    #[test]
    fn test_slugify_sender_quoted_display_name() {
        assert_eq!(
            slugify_sender("\"John Doe\" <john@example.com>"),
            "john-doe"
        );
    }

    // -----------------------------------------------------------------------
    // extract_email_address
    // -----------------------------------------------------------------------

    #[test]
    fn test_extract_email_address_angle_brackets() {
        assert_eq!(extract_email_address("John Doe <john@x.com>"), "john@x.com");
    }

    #[test]
    fn test_extract_email_address_bare() {
        assert_eq!(extract_email_address("john@x.com"), "john@x.com");
    }

    #[test]
    fn test_extract_email_address_whitespace() {
        assert_eq!(extract_email_address("  john@x.com  "), "john@x.com");
    }

    // -----------------------------------------------------------------------
    // sanitize_attachment_filename
    // -----------------------------------------------------------------------

    #[test]
    fn test_sanitize_attachment_filename_normal() {
        assert_eq!(sanitize_attachment_filename("report.pdf"), "report.pdf");
    }

    #[test]
    fn test_sanitize_attachment_filename_slashes() {
        assert_eq!(
            sanitize_attachment_filename("path/to/file.pdf"),
            "path_to_file.pdf"
        );
    }

    #[test]
    fn test_sanitize_attachment_filename_path_traversal() {
        assert_eq!(sanitize_attachment_filename("../../evil"), ".._.._evil");
        assert_eq!(
            sanitize_attachment_filename("..\\..\\evil.exe"),
            ".._.._evil.exe"
        );
    }

    #[test]
    fn test_sanitize_attachment_filename_control_chars() {
        assert_eq!(
            sanitize_attachment_filename("file\x00name.pdf"),
            "file_name.pdf"
        );
    }

    #[test]
    fn test_sanitize_attachment_filename_empty() {
        assert_eq!(sanitize_attachment_filename(""), "attachment.bin");
    }

    #[test]
    fn test_sanitize_attachment_filename_long() {
        let long = "a".repeat(250);
        let result = sanitize_attachment_filename(&long);
        assert!(result.len() <= 200);
    }

    // -----------------------------------------------------------------------
    // sanitize_message_id_for_path
    // -----------------------------------------------------------------------

    #[test]
    fn test_sanitize_message_id_for_path_normal() {
        assert_eq!(
            sanitize_message_id_for_path("<abc123@example.com>"),
            "abc123@example.com"
        );
    }

    #[test]
    fn test_sanitize_message_id_for_path_no_brackets() {
        assert_eq!(
            sanitize_message_id_for_path("abc123@example.com"),
            "abc123@example.com"
        );
    }

    #[test]
    fn test_sanitize_message_id_for_path_slashes_and_colons() {
        assert_eq!(
            sanitize_message_id_for_path("<a/b\\c:d@x.com>"),
            "a_b_c_d@x.com"
        );
    }

    #[test]
    fn test_sanitize_message_id_for_path_control_chars() {
        assert_eq!(
            sanitize_message_id_for_path("<a\nb\tc@x.com>"),
            "a_b_c@x.com"
        );
    }

    #[test]
    fn test_sanitize_message_id_for_path_empty_falls_back_to_hash() {
        let result = sanitize_message_id_for_path("");
        assert!(result.starts_with("unknown-mid-"));
        assert_eq!(result.len(), "unknown-mid-".len() + 16);
    }

    #[test]
    fn test_sanitize_message_id_for_path_only_brackets_falls_back() {
        let result = sanitize_message_id_for_path("<>");
        assert!(result.starts_with("unknown-mid-"));
    }

    #[test]
    fn test_sanitize_message_id_for_path_truncates() {
        let long = format!("<{}@example.com>", "a".repeat(300));
        let result = sanitize_message_id_for_path(&long);
        assert!(result.len() <= 200);
    }

    // -----------------------------------------------------------------------
    // stable_attachments_dir
    // -----------------------------------------------------------------------

    #[test]
    fn test_stable_attachments_dir_layout() {
        let acct = Path::new("/data/accounts/tum");
        assert_eq!(
            stable_attachments_dir(acct, "<m@x.com>"),
            PathBuf::from("/data/accounts/tum/attachments/m@x.com")
        );
    }

    // -----------------------------------------------------------------------
    // floor_char_boundary
    // -----------------------------------------------------------------------

    #[test]
    fn test_floor_char_boundary_ascii() {
        assert_eq!(floor_char_boundary("hello", 3), 3);
    }

    #[test]
    fn test_floor_char_boundary_multibyte() {
        // "ae" is U+00E4, 2 bytes in UTF-8
        let s = "\u{00E4}bc";
        // Byte 1 is in the middle of the 2-byte char -> should clamp to 0
        assert_eq!(floor_char_boundary(s, 1), 0);
        // Byte 2 is the start of 'b'
        assert_eq!(floor_char_boundary(s, 2), 2);
    }

    #[test]
    fn test_floor_char_boundary_exact() {
        assert_eq!(floor_char_boundary("abc", 10), 3);
    }

    // -----------------------------------------------------------------------
    // parse_rfc822_to_fetched_email
    // -----------------------------------------------------------------------

    #[test]
    fn test_parse_rfc822_minimal() {
        let raw = b"From: alice@example.com\r\nTo: bob@example.com\r\nSubject: Test\r\nDate: Mon, 01 Jan 2024 12:00:00 +0000\r\nMessage-ID: <test123@example.com>\r\n\r\nHello world";
        let email = parse_rfc822_to_fetched_email(raw).expect("should parse");
        assert_eq!(email.from, "alice@example.com");
        assert_eq!(email.to, "bob@example.com");
        assert_eq!(email.subject, "Test");
        assert!(email.body_text.contains("Hello world"));
        assert_eq!(email.message_id, Some("<test123@example.com>".to_string()));
        assert!(!email.has_attachments);
    }

    #[test]
    fn test_parse_rfc822_missing_fields() {
        let raw = b"\r\nBody only";
        let email = parse_rfc822_to_fetched_email(raw).expect("should parse");
        assert_eq!(email.from, "(unknown)");
        assert_eq!(email.subject, "(no subject)");
    }

    // -----------------------------------------------------------------------
    // html_to_plain (existing tests below)
    // -----------------------------------------------------------------------

    #[test]
    fn test_html_to_plain_preserves_paragraph_breaks() {
        let html = "<p>First paragraph</p><p>Second paragraph</p>";
        let result = html_to_plain(html);
        let non_empty: Vec<&str> = result.lines().filter(|l| !l.trim().is_empty()).collect();
        assert_eq!(
            non_empty.len(),
            2,
            "Expected 2 non-empty lines, got: {:?}",
            non_empty
        );
        assert!(non_empty[0].contains("First paragraph"));
        assert!(non_empty[1].contains("Second paragraph"));
    }

    #[test]
    fn test_html_to_plain_no_hard_wrap() {
        // A single paragraph with a 200-char word -- must not be hard-wrapped at 80.
        let long_word = "a".repeat(200);
        let html = format!("<p>{}</p>", long_word);
        let result = html_to_plain(&html);
        let non_empty: Vec<&str> = result.lines().filter(|l| !l.trim().is_empty()).collect();
        assert_eq!(
            non_empty.len(),
            1,
            "Expected 1 non-empty line (no hard wrap), got: {:?}",
            non_empty
        );
        assert!(non_empty[0].contains(&long_word));
    }

    #[test]
    fn test_html_to_plain_blockquote_markers() {
        let html = "<blockquote>quoted text</blockquote>";
        let result = html_to_plain(html);
        let non_empty: Vec<&str> = result.lines().filter(|l| !l.trim().is_empty()).collect();
        assert!(
            !non_empty.is_empty(),
            "Expected at least one non-empty line"
        );
        for line in &non_empty {
            assert!(
                line.starts_with("> "),
                "Expected line to start with '> ', got: {:?}",
                line
            );
        }
    }

    #[test]
    fn test_html_to_plain_nested_blockquote() {
        let html = "<blockquote><blockquote>deep quote</blockquote></blockquote>";
        let result = html_to_plain(html);
        let non_empty: Vec<&str> = result.lines().filter(|l| !l.trim().is_empty()).collect();
        assert!(
            !non_empty.is_empty(),
            "Expected at least one non-empty line"
        );
        for line in &non_empty {
            assert!(
                line.starts_with("> > "),
                "Expected line to start with '> > ', got: {:?}",
                line
            );
        }
    }

    #[test]
    fn test_html_to_plain_no_table_borders() {
        let html = "<table><tr><td>cell</td></tr></table>";
        let result = html_to_plain(html);
        assert!(
            !result.contains('+'),
            "Output should not contain '+' table border chars: {:?}",
            result
        );
        assert!(
            !result.contains("---"),
            "Output should not contain '---' table border chars: {:?}",
            result
        );
        assert!(
            result.contains("cell"),
            "Output should contain the cell text"
        );
    }

    #[test]
    fn test_html_to_plain_fallback_on_error() {
        // Empty string should not panic
        let result = html_to_plain("");
        // Just verify it returns without panicking
        let _ = result;
    }

    // -----------------------------------------------------------------------
    // compress_uid_set -- additional edge cases
    // -----------------------------------------------------------------------

    #[test]
    fn test_compress_uid_set_duplicates() {
        // compress_uid_set does not deduplicate; duplicates break ranges
        assert_eq!(compress_uid_set(&[1, 1, 2, 2, 3]), "1,1:2,2:3");
    }

    #[test]
    fn test_compress_uid_set_two_elements_contiguous() {
        assert_eq!(compress_uid_set(&[10, 11]), "10:11");
    }

    #[test]
    fn test_compress_uid_set_large_gap() {
        assert_eq!(compress_uid_set(&[1, 1000]), "1,1000");
    }

    // -----------------------------------------------------------------------
    // slugify_sender -- additional edge cases
    // -----------------------------------------------------------------------

    #[test]
    fn a_draft_slug_names_the_mailbox_the_reply_goes_to() {
        assert_eq!(slugify_sender("Alice <a@x.com>, Bob <b@y.com>"), "alice");
        assert_eq!(slugify_sender("x@y.com, Alice <alice@z.com>"), "alice");
        assert_eq!(
            slugify_sender("\"Bob <bob@x.com>\" <alice@z.com>"),
            "bob-bob-x-com"
        );
        assert_eq!(slugify_sender("\"Doe, Jane\" <jane@x.com>"), "doe-jane");
    }

    #[test]
    fn test_slugify_sender_plain_name() {
        assert_eq!(slugify_sender("Alice"), "alice");
    }

    #[test]
    fn test_slugify_sender_empty() {
        assert_eq!(slugify_sender(""), "");
    }

    #[test]
    fn test_slugify_sender_email_only_angle_brackets_no_local() {
        // Edge: angle brackets with empty local part
        assert_eq!(slugify_sender("<@example.com>"), "");
    }

    // -----------------------------------------------------------------------
    // slugify_subject -- additional edge cases
    // -----------------------------------------------------------------------

    #[test]
    fn test_slugify_subject_only_special_chars() {
        assert_eq!(slugify_subject("!@#$%^&*()"), "");
    }

    #[test]
    fn test_slugify_subject_leading_trailing_spaces() {
        assert_eq!(slugify_subject("  hello world  "), "hello-world");
    }

    // -----------------------------------------------------------------------
    // extract_email_address -- additional edge cases
    // -----------------------------------------------------------------------

    #[test]
    fn test_extract_email_address_malformed_angle_brackets() {
        // Only opening bracket, no closing
        assert_eq!(
            extract_email_address("John <john@x.com"),
            "John <john@x.com"
        );
    }

    #[test]
    fn test_extract_email_address_empty() {
        assert_eq!(extract_email_address(""), "");
    }

    // -----------------------------------------------------------------------
    // floor_char_boundary -- additional edge cases
    // -----------------------------------------------------------------------

    #[test]
    fn test_floor_char_boundary_empty_string() {
        assert_eq!(floor_char_boundary("", 5), 0);
    }

    #[test]
    fn test_floor_char_boundary_zero() {
        assert_eq!(floor_char_boundary("hello", 0), 0);
    }

    #[test]
    fn test_floor_char_boundary_emoji() {
        // Emoji is 4 bytes in UTF-8
        let s = "\u{1F600}abc"; // grinning face + "abc"
        assert_eq!(floor_char_boundary(s, 1), 0); // mid emoji
        assert_eq!(floor_char_boundary(s, 4), 4); // exactly after emoji
        assert_eq!(floor_char_boundary(s, 5), 5); // after 'a'
    }

    // -----------------------------------------------------------------------
    // parse_rfc822_to_fetched_email -- additional edge cases
    // -----------------------------------------------------------------------

    #[test]
    fn test_parse_rfc822_with_cc() {
        let raw = b"From: a@x.com\r\nTo: b@x.com\r\nCc: c@x.com, d@x.com\r\nSubject: Test\r\nDate: Mon, 01 Jan 2024 12:00:00 +0000\r\n\r\nBody";
        let email = parse_rfc822_to_fetched_email(raw).expect("should parse");
        assert_eq!(email.cc, Some("c@x.com, d@x.com".to_string()));
    }

    #[test]
    fn test_parse_rfc822_html_only() {
        let raw = b"From: a@x.com\r\nTo: b@x.com\r\nSubject: HTML\r\nDate: Mon, 01 Jan 2024 12:00:00 +0000\r\nContent-Type: text/html\r\n\r\n<p>Hello</p>";
        let email = parse_rfc822_to_fetched_email(raw).expect("should parse");
        assert!(email.html_body.is_some());
        assert!(email.body_text.contains("Hello"));
    }

    #[test]
    fn test_parse_rfc822_html_body_with_text_attachment() {
        // HTML-only body plus a text/plain attachment: the attachment must not
        // be taken as the plain-text body.
        let raw = b"From: a@x.com\r\nTo: b@x.com\r\nSubject: Script\r\nDate: Mon, 01 Jan 2024 12:00:00 +0000\r\nContent-Type: multipart/mixed; boundary=\"B\"\r\n\r\n--B\r\nContent-Type: text/html; charset=\"utf-8\"\r\n\r\n<p>See the script attached.</p>\r\n--B\r\nContent-Type: text/plain; name=\"example.txt\"\r\nContent-Disposition: attachment; filename=\"example.txt\"\r\n\r\nimport pandas as pd\r\n--B--\r\n";
        let email = parse_rfc822_to_fetched_email(raw).expect("should parse");
        assert!(email.body_text.contains("See the script attached."));
        assert!(!email.body_text.contains("import pandas"));
        assert!(email.html_body.is_some());
        assert_eq!(email.attachments.len(), 1);
    }

    #[test]
    fn test_parse_rfc822_empty_body() {
        let raw = b"From: a@x.com\r\nTo: b@x.com\r\nSubject: Empty\r\nDate: Mon, 01 Jan 2024 12:00:00 +0000\r\n\r\n";
        let email = parse_rfc822_to_fetched_email(raw).expect("should parse");
        assert!(email.body_text.is_empty() || email.body_text.trim().is_empty());
    }

    /// [`html_body_of`] answers the `html_body` of the whole parse for each
    /// shape a message comes in: plain, HTML alone, an alternative, HTML
    /// beside a text attachment, a calendar invite, no body, and bytes that
    /// are no message.
    #[test]
    fn html_body_of_is_the_html_body_of_the_whole_parse() {
        let raws: [&[u8]; 7] = [
            b"From: a@x.com\r\nSubject: Plain\r\n\r\nJust text.\r\n",
            b"From: a@x.com\r\nContent-Type: text/html\r\n\r\n<p>Hello</p>",
            b"From: a@x.com\r\nContent-Type: multipart/alternative; boundary=\"A\"\r\n\r\n--A\r\nContent-Type: text/plain\r\n\r\ntext\r\n--A\r\nContent-Type: text/html\r\n\r\n<b>markup</b>\r\n--A--\r\n",
            b"From: a@x.com\r\nContent-Type: multipart/mixed; boundary=\"B\"\r\n\r\n--B\r\nContent-Type: text/html; charset=\"utf-8\"\r\n\r\n<p>See the script attached.</p>\r\n--B\r\nContent-Type: text/html; name=\"page.html\"\r\nContent-Disposition: attachment; filename=\"page.html\"\r\n\r\n<p>attached page</p>\r\n--B--\r\n",
            b"From: a@x.com\r\nContent-Type: multipart/mixed; boundary=\"C\"\r\n\r\n--C\r\nContent-Type: text/html\r\n\r\n<p>Invite</p>\r\n--C\r\nContent-Type: text/calendar; method=REQUEST\r\n\r\nBEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n--C--\r\n",
            b"From: a@x.com\r\nSubject: Empty\r\n\r\n",
            b"",
        ];
        for raw in raws {
            let whole = parse_rfc822_to_fetched_email(raw).and_then(|email| email.html_body);
            assert_eq!(html_body_of(raw), whole, "{}", String::from_utf8_lossy(raw));
        }
    }

    // -----------------------------------------------------------------------
    // save_attachment
    // -----------------------------------------------------------------------

    #[test]
    fn test_save_attachment_basic() {
        let src_dir = tempfile::tempdir().unwrap();
        let dest_dir = tempfile::tempdir().unwrap();
        let source = src_dir.path().join("report.pdf");
        std::fs::write(&source, b"pdf data").unwrap();

        let result = save_attachment(&source, dest_dir.path()).unwrap();
        assert_eq!(result, dest_dir.path().join("report.pdf"));
        assert_eq!(std::fs::read(&result).unwrap(), b"pdf data");
    }

    #[test]
    fn test_save_attachment_conflict_appends_suffix() {
        let src_dir = tempfile::tempdir().unwrap();
        let dest_dir = tempfile::tempdir().unwrap();
        let source = src_dir.path().join("report.pdf");
        std::fs::write(&source, b"original").unwrap();
        // Pre-create a file with the same name
        std::fs::write(dest_dir.path().join("report.pdf"), b"existing").unwrap();

        let result = save_attachment(&source, dest_dir.path()).unwrap();
        assert_eq!(result, dest_dir.path().join("report_1.pdf"));
        assert_eq!(std::fs::read(&result).unwrap(), b"original");
        // Original file should be untouched
        assert_eq!(
            std::fs::read(dest_dir.path().join("report.pdf")).unwrap(),
            b"existing"
        );
    }

    #[test]
    fn test_save_attachment_creates_dest_dir() {
        let src_dir = tempfile::tempdir().unwrap();
        let dest_dir = tempfile::tempdir().unwrap();
        let dest_subdir = dest_dir.path().join("nested").join("sub");
        let source = src_dir.path().join("file.txt");
        std::fs::write(&source, b"data").unwrap();

        let result = save_attachment(&source, &dest_subdir).unwrap();
        assert!(result.exists());
        assert_eq!(std::fs::read(&result).unwrap(), b"data");
    }

    /// The materialisation directory is created private to this user, and a
    /// path an attacker could have put there first is refused rather than
    /// written into: `$TMPDIR` is world-writable and the name is predictable.
    ///
    /// `create_private_dir` is exercised directly rather than through
    /// `materialisation_dir`, which would need `$TMPDIR` moved under the whole
    /// test process.
    #[cfg(unix)]
    #[test]
    fn a_materialisation_dir_is_private_and_never_an_attackers_path() {
        use std::os::unix::fs::PermissionsExt;

        let root = tempfile::tempdir().unwrap();
        let mode_of = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;

        // Created fresh: 0700, whatever the umask says.
        let fresh = root.path().join("mailypoppins-1");
        create_private_dir(&fresh).unwrap();
        assert_eq!(mode_of(&fresh), 0o700, "{:o}", mode_of(&fresh));

        // Ours already, but left group- and world-readable by an older build:
        // tightened, not used as found.
        fs::set_permissions(&fresh, fs::Permissions::from_mode(0o755)).unwrap();
        create_private_dir(&fresh).unwrap();
        assert_eq!(mode_of(&fresh), 0o700, "{:o}", mode_of(&fresh));

        // A file where the directory should be: refused.
        let as_file = root.path().join("mailypoppins-2");
        fs::write(&as_file, b"not a directory").unwrap();
        let err = create_private_dir(&as_file).unwrap_err().to_string();
        assert!(err.contains("is not a directory"), "{err}");

        // A symlink pointing at a directory elsewhere: refused, not followed,
        // so the message bytes cannot be redirected out of the temp area.
        let elsewhere = root.path().join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        let link = root.path().join("mailypoppins-3");
        std::os::unix::fs::symlink(&elsewhere, &link).unwrap();
        let err = create_private_dir(&link).unwrap_err().to_string();
        assert!(err.contains("is not a directory"), "{err}");
        assert!(fs::read_dir(&elsewhere).unwrap().next().is_none());
    }

    #[test]
    fn test_save_attachment_no_extension() {
        let src_dir = tempfile::tempdir().unwrap();
        let dest_dir = tempfile::tempdir().unwrap();
        let source = src_dir.path().join("Makefile");
        std::fs::write(&source, b"data").unwrap();
        // Pre-create a conflict
        std::fs::write(dest_dir.path().join("Makefile"), b"existing").unwrap();

        let result = save_attachment(&source, dest_dir.path()).unwrap();
        assert_eq!(result, dest_dir.path().join("Makefile_1"));
        assert_eq!(std::fs::read(&result).unwrap(), b"data");
    }

    // -----------------------------------------------------------------
    // Inline images (#0010)
    // -----------------------------------------------------------------

    /// A 1x1 transparent PNG, base64, as an inline part would carry it.
    const TINY_PNG_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";

    fn related_message(html: &str, cid: &str, extra_part: &str) -> String {
        format!(
            "From: a@example.com\r\nSubject: hi\r\nMIME-Version: 1.0\r\n\
Content-Type: multipart/related; boundary=\"B\"\r\n\r\n\
--B\r\nContent-Type: text/html; charset=utf-8\r\n\r\n{html}\r\n\
--B\r\nContent-Type: image/png; name=\"logo.png\"\r\nContent-ID: <{cid}>\r\n\
Content-Transfer-Encoding: base64\r\nContent-Disposition: inline; filename=\"logo.png\"\r\n\r\n{TINY_PNG_B64}\r\n{extra_part}--B--\r\n"
        )
    }

    /// PERSO-165: the bytes name the image type before the extension does,
    /// and a document is no image whatever its name.
    #[test]
    fn image_media_type_sniffs_then_reads_the_extension() {
        assert_eq!(
            image_media_type("image001", b"\x89PNG\r\n\x1a\n"),
            Some("image/png")
        );
        assert_eq!(
            image_media_type("x.bin", b"\xFF\xD8\xFF\xE0"),
            Some("image/jpeg")
        );
        assert_eq!(image_media_type("logo.GIF", b"??"), Some("image/gif"));
        assert_eq!(image_media_type("a.svg", b"<svg"), Some("image/svg+xml"));
        assert_eq!(image_media_type("report.pdf", b"%PDF"), None);
        assert_eq!(image_media_type("noext", b"%PDF"), None);
    }

    /// An attachment is an inline image when its id is referenced by `cid:`,
    /// case-insensitively and at an id boundary, and it is an image.
    #[test]
    fn is_inline_image_needs_a_referenced_id_and_an_image() {
        let lowered = "<img src=\"CID:Logo@X\"><a href=\"cid:doc@x\">d</a>".to_ascii_lowercase();
        let html = lowered.as_str();
        let png = b"\x89PNG\r\n\x1a\n";
        assert!(is_inline_image(
            Some(html),
            Some("<logo@x>"),
            "logo.png",
            png
        ));
        assert!(!is_inline_image(
            Some(html),
            Some("doc@x"),
            "doc.pdf",
            b"%PDF"
        ));
        assert!(!is_inline_image(
            Some(html),
            Some("logo@xy"),
            "logo.png",
            png
        ));
        assert!(!is_inline_image(Some(html), None, "logo.png", png));
        assert!(!is_inline_image(None, Some("logo@x"), "logo.png", png));
    }

    #[test]
    fn inline_images_returns_the_cid_referenced_image() {
        let raw = related_message("<p><img src=\"cid:logo@x\"></p>", "logo@x", "");
        let html = "<p><img src=\"cid:logo@x\"></p>";
        let found = inline_images(raw.as_bytes(), html);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].filename, "logo.png");
        assert_eq!(found[0].content_id, "logo@x");
        assert_eq!(found[0].media_type, "image/png");
        // The bytes are the decoded PNG, not the base64 text.
        assert_eq!(&found[0].content[1..4], b"PNG");
    }

    #[test]
    fn an_unreferenced_image_part_is_not_inline() {
        // The same message, but the HTML points at nothing: an attached photo
        // stays an attachment and is not drawn into the preview.
        let raw = related_message("<p>hello</p>", "logo@x", "");
        let found = inline_images(raw.as_bytes(), "<p>hello</p>");
        assert!(found.is_empty(), "{found:?}");
    }

    #[test]
    fn a_cid_match_stops_at_an_id_boundary() {
        // `cid:logo` must not match the part whose Content-ID is `logo2`.
        let raw = related_message("<img src=\"cid:logo\">", "logo2", "");
        assert!(inline_images(raw.as_bytes(), "<img src=\"cid:logo\">").is_empty());
        let raw = related_message("<img src=\"cid:logo2\">", "logo2", "");
        assert_eq!(
            inline_images(raw.as_bytes(), "<img src=\"cid:logo2\">").len(),
            1
        );
    }

    #[test]
    fn cid_matching_ignores_case_and_angle_brackets() {
        let raw = related_message("<img src=\"CID:Logo@X\">", "Logo@X", "");
        assert_eq!(
            inline_images(raw.as_bytes(), "<img src=\"CID:Logo@X\">").len(),
            1
        );
    }

    #[test]
    fn a_non_image_cid_part_is_not_an_inline_image() {
        let raw = "MIME-Version: 1.0\r\nContent-Type: multipart/related; boundary=\"B\"\r\n\r\n\
--B\r\nContent-Type: text/html\r\n\r\n<a href=\"cid:doc@x\">d</a>\r\n\
--B\r\nContent-Type: application/pdf; name=\"d.pdf\"\r\nContent-ID: <doc@x>\r\n\r\nnot-an-image\r\n--B--\r\n";
        assert!(inline_images(raw.as_bytes(), "<a href=\"cid:doc@x\">d</a>").is_empty());
    }

    #[test]
    fn unparseable_bytes_yield_no_inline_images() {
        assert!(inline_images(b"", "<img src=\"cid:x\">").is_empty());
    }

    #[test]
    fn cid_referenced_image_contents_are_the_referenced_parts_decoded() {
        let raw = related_message("<img src=\"cid:logo@x\">", "logo@x", "");
        let found = cid_referenced_image_contents(raw.as_bytes(), "<img src=\"cid:logo@x\">");
        assert_eq!(found.len(), 1);
        assert_eq!(&found[0][1..4], b"PNG");
        // An unreferenced image is an attachment, not an inline graphic.
        assert!(cid_referenced_image_contents(raw.as_bytes(), "<p>hello</p>").is_empty());
    }

    #[test]
    fn cid_referenced_image_contents_ignore_the_preview_size_cap() {
        // The forward asks which parts are inline, not which are small enough
        // to embed: an oversized referenced logo is still inline.
        use base64::Engine as _;
        let big = vec![0u8; MAX_INLINE_IMAGE_BYTES + 1];
        let encoded = base64::engine::general_purpose::STANDARD.encode(&big);
        let raw = format!(
            "MIME-Version: 1.0\r\nContent-Type: multipart/related; boundary=\"B\"\r\n\r\n\
--B\r\nContent-Type: text/html\r\n\r\n<img src=\"cid:big@x\">\r\n\
--B\r\nContent-Type: image/png\r\nContent-ID: <big@x>\r\n\
Content-Transfer-Encoding: base64\r\n\r\n{encoded}\r\n--B--\r\n"
        );
        let html = "<img src=\"cid:big@x\">";
        assert!(inline_images(raw.as_bytes(), html).is_empty());
        let found = cid_referenced_image_contents(raw.as_bytes(), html);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].len(), MAX_INLINE_IMAGE_BYTES + 1);
    }

    #[test]
    fn embed_inline_images_turns_cid_urls_into_data_uris() {
        let raw = related_message("<img src=\"cid:logo@x\">", "logo@x", "");
        let html = "<img src=\"cid:logo@x\"> and <img src=\"CID:Logo@X\">";
        let images = inline_images(raw.as_bytes(), html);
        let out = embed_inline_images(html, &images);
        // Both spellings are replaced, the bytes are the decoded PNG re-encoded.
        assert!(!out.to_ascii_lowercase().contains("cid:"), "{out}");
        assert_eq!(out.matches("data:image/png;base64,").count(), 2, "{out}");
        assert!(out.contains(TINY_PNG_B64), "{out}");
    }

    #[test]
    fn embed_inline_images_respects_the_id_boundary() {
        let images = vec![InlineImage {
            filename: "logo.png".into(),
            content_id: "logo".into(),
            media_type: "image/png".into(),
            content: vec![1, 2, 3],
        }];
        let out = embed_inline_images("<img src=\"cid:logo2\">", &images);
        assert_eq!(out, "<img src=\"cid:logo2\">");
    }

    // -----------------------------------------------------------------
    // ensure_utf8_charset
    // -----------------------------------------------------------------

    #[test]
    fn test_ensure_utf8_charset_already_has_charset() {
        let html = r#"<html><head><meta charset="UTF-8"></head><body>hi</body></html>"#;
        assert_eq!(ensure_utf8_charset(html), html);
    }

    #[test]
    fn test_ensure_utf8_charset_replaces_a_stale_charset() {
        let html = r#"<html><head><meta charset="iso-8859-1"></head><body>hé</body></html>"#;
        let result = ensure_utf8_charset(html);
        assert!(result.contains(r#"<meta charset="UTF-8">"#), "{result}");
        assert!(!result.contains("iso-8859-1"), "{result}");
    }

    #[test]
    fn test_ensure_utf8_charset_injects_after_head() {
        let html = "<html><head><title>Test</title></head><body>hi</body></html>";
        let result = ensure_utf8_charset(html);
        assert!(
            result.contains("<head><meta charset=\"UTF-8\"><title>"),
            "{result}"
        );
    }

    #[test]
    fn test_ensure_utf8_charset_html_without_head() {
        let html = "<html><body>hi</body></html>";
        let result = ensure_utf8_charset(html);
        assert!(result.contains(r#"<meta charset="UTF-8">"#), "{result}");
        assert!(result.contains("<head>"), "{result}");
    }

    #[test]
    fn test_ensure_utf8_charset_bare_fragment() {
        let result = ensure_utf8_charset("<div>hello</div>");
        assert!(result.starts_with(r#"<meta charset="UTF-8">"#), "{result}");
    }

    /// A browser looks for a charset declaration in the first 1024 bytes
    /// only, and the sender chooses what stands before the mail's own `<head>`
    /// or charset tag: a rendition whose declaration would sit past them
    /// carries it at its very start instead, after a doctype, in either
    /// setting, and none of the mail's own (PERSO-366).
    #[test]
    fn test_a_rendition_declares_utf8_within_1024_bytes_whatever_the_mail_starts_with() {
        const TEXT: &str = "<p>Grüße aus München</p>";
        let comment = format!("<!-- {} -->", "x".repeat(2_000));
        let mails = [
            format!("{comment}<html><head><title>t</title></head><body>{TEXT}</body></html>"),
            format!(
                r#"<!DOCTYPE html>{comment}<html><head><meta charset="iso-8859-1"></head><body>{TEXT}</body></html>"#
            ),
            format!(
                r#"<html lang="{}"><head><meta http-equiv="Content-Type" content="text/html; charset=windows-1252"></head><body>{TEXT}</body></html>"#,
                "x".repeat(2_000)
            ),
            format!(r#"{comment}<html><body>{TEXT}</body></html>"#),
            format!(
                r#"<!DOCTYPE html PUBLIC "{}"><html><head></head><body>{TEXT}</body></html>"#,
                "x".repeat(2_000)
            ),
            format!(
                r#"<html><head><meta charset=utf-8><meta http-equiv=content-type content='text/html; charset=iso-8859-1'></head><body>{TEXT}</body></html>"#
            ),
        ];
        for mail in &mails {
            for remote_images in [false, true] {
                let result = inject_csp_meta(&ensure_utf8_charset(mail), remote_images);
                let at = result.find(UTF8_DECLARATION).expect(&result);
                assert!(at + UTF8_DECLARATION.len() <= 1024, "at {at}: {result}");
                assert_eq!(
                    result.to_ascii_lowercase().matches("charset").count(),
                    1,
                    "the mail's own declaration is gone: {result}"
                );
                assert!(result.contains(TEXT), "{result}");
                assert_eq!(
                    inject_csp_meta(&ensure_utf8_charset(&result), remote_images),
                    result,
                    "rendered again, nothing moves"
                );
            }
        }
        // A short doctype stays first, so the mail keeps its layout mode.
        let result = ensure_utf8_charset(&mails[1]);
        assert!(
            result.starts_with(&format!("<!DOCTYPE html>{UTF8_DECLARATION}<!--")),
            "{result}"
        );
    }

    /// A declaration, a `<head>` or an `<html>` the browser does not read as
    /// a tag, inside a comment or an attribute value, is left as it stands
    /// and takes neither the mail's real declaration with it nor the UTF-8
    /// one into it; a declaration either of the browser's readers takes for
    /// a tag goes (PERSO-366).
    #[test]
    fn test_ensure_utf8_charset_reads_only_the_tags_a_browser_reads() {
        let cases = [
            // A commented-out declaration ahead of the real one.
            (
                r#"<!-- <meta charset=windows-1252> --><html><head><meta charset="utf-8"></head><body>Grüße</body></html>"#,
                r#"<!-- <meta charset=windows-1252> --><html><head><meta charset="UTF-8"></head><body>Grüße</body></html>"#,
            ),
            // A commented-out `<head>`, and a declaration in title text,
            // which the encoding prescan reads.
            (
                "<!-- <head> --><html><head><title><meta charset=x></title></head><body>Grüße</body></html>",
                r#"<!-- <head> --><html><head><meta charset="UTF-8"><title></title></head><body>Grüße</body></html>"#,
            ),
            // A `<!--` in style text is no comment to the tokenizer, which
            // reads the declaration after `</style>`.
            (
                "<html><head><style><!-- </style><meta charset=windows-1252> --></style></head><body>Grüße</body></html>",
                r#"<html><head><meta charset="UTF-8"><style><!-- </style> --></style></head><body>Grüße</body></html>"#,
            ),
            // No `<head>`, one inside an attribute value.
            (
                r#"<html data-x="<head>"><body>Grüße</body></html>"#,
                r#"<html data-x="<head>"><head><meta charset="UTF-8"></head><body>Grüße</body></html>"#,
            ),
            // No `<head>` and no `<html>`, one inside a comment.
            (
                "<!-- <head> --><p>Grüße</p>",
                r#"<meta charset="UTF-8"><!-- <head> --><p>Grüße</p>"#,
            ),
            // A doctype stays first; the commented declaration stays text.
            (
                "<!DOCTYPE html><!-- <meta charset=windows-1252> --><p>Grüße</p>",
                r#"<!DOCTYPE html><meta charset="UTF-8"><!-- <meta charset=windows-1252> --><p>Grüße</p>"#,
            ),
        ];
        for (mail, expected) in cases {
            assert_eq!(ensure_utf8_charset(mail), expected, "{mail}");
            assert_eq!(ensure_utf8_charset(expected), expected, "{mail}");
        }
    }

    /// A declaration counts whatever the order, case or quoting of its
    /// attributes and whatever else it carries, as a browser reads it
    /// (PERSO-366).
    #[test]
    fn test_ensure_utf8_charset_drops_a_declaration_in_any_attribute_order() {
        let declarations = [
            r#"<meta content="text/html; charset=windows-1252" http-equiv="Content-Type">"#,
            "<META CONTENT='text/html; charset=iso-8859-1' HTTP-EQUIV='CONTENT-TYPE' />",
            "<meta http-equiv=content-type content=text/html;charset=iso-8859-1>",
            r#"<meta name="x" charset="iso-8859-1">"#,
            "<meta\ncharset=iso-8859-1\n/>",
            r#"<meta http-equiv="&#67;ontent-Type" content="text/html; charset=iso-8859-1">"#,
        ];
        for declaration in declarations {
            let mail = format!(
                "<html><head>{declaration}<title>t</title></head><body>Grüße</body></html>"
            );
            assert_eq!(
                ensure_utf8_charset(&mail),
                r#"<html><head><meta charset="UTF-8"><title>t</title></head><body>Grüße</body></html>"#,
                "{declaration}"
            );
        }
        // A meta that declares nothing stays.
        let mail = r#"<html><head><meta name="viewport" content="width=device-width"><meta http-equiv="X-UA-Compatible" content="IE=edge"></head></html>"#;
        assert_eq!(
            ensure_utf8_charset(mail),
            r#"<html><head><meta charset="UTF-8"><meta name="viewport" content="width=device-width"><meta http-equiv="X-UA-Compatible" content="IE=edge"></head></html>"#
        );
    }

    // -----------------------------------------------------------------
    // inject_csp_meta
    // -----------------------------------------------------------------

    const CSP_META: &str = r#"<meta http-equiv="Content-Security-Policy" content="default-src 'none'; img-src data:; style-src 'unsafe-inline'; font-src data:; form-action 'none'; base-uri 'none'">"#;

    /// The UTF-8 declaration of a rendition, spelled out: the one
    /// `ensure_utf8_charset` writes into a mail, and the one `inject_csp_meta`
    /// writes after its policy for a mail past the pass limit.
    const UTF8_DECLARATION: &str = r#"<meta charset="UTF-8">"#;

    #[test]
    fn test_inject_csp_meta_strips_meta_refresh() {
        let cases = [
            r#"<meta http-equiv="refresh" content="0;url=https://evil.tld/">"#,
            r#"<META CONTENT='0; URL=https://evil.tld/' HTTP-EQUIV='Refresh'>"#,
            r#"<meta content="1;url=https://evil.tld/?a>b" http-equiv=refresh />"#,
            r#"<meta/http-equiv = " refresh " content="0">"#,
        ];
        for tag in cases {
            let html = format!("<html><head>{tag}<title>t</title></head><body>hi</body></html>");
            let result = inject_csp_meta(&html, false);
            assert!(!result.to_lowercase().contains("refresh"), "{result}");
            assert!(!result.contains("evil.tld"), "{result}");
            assert!(result.contains("<title>t</title>"), "{result}");
        }
        // Reassembly after one pass is caught by the fixpoint loop.
        let nested = r#"<me<meta http-equiv=refresh>ta http-equiv=refresh content="0;url=https://evil.tld/">"#;
        assert!(!inject_csp_meta(nested, false).contains("evil.tld"));
        // A browser decodes character references before comparing the value.
        let encoded = [
            r#"<meta http-equiv="&#114;efresh" content="0;url=https://evil.tld/">"#,
            r#"<meta http-equiv='&#x52;efresh' content="0;url=https://evil.tld/">"#,
            r#"<meta http-equiv=&#82;efresh content="0;url=https://evil.tld/">"#,
            r#"<meta http-equiv="&#0000114efresh" content="0;url=https://evil.tld/">"#,
            r#"<meta http-equiv="&Tab;r&#101;fresh&NewLine;" content="0;url=https://evil.tld/">"#,
        ];
        for tag in encoded {
            assert!(!inject_csp_meta(tag, false).contains("evil.tld"), "{tag}");
        }
        // Other meta tags, and the word in body text, are left alone.
        let benign = r#"<meta charset="utf-8"><meta name="x" content="refresh"><p>refresh me</p>"#;
        assert!(inject_csp_meta(benign, false).ends_with(benign));
    }

    /// Assert `tag`, embedded in a document, leaves no trace of its refresh.
    fn assert_refresh_stripped(tag: &str) {
        let html = format!("<html><head>{tag}<title>t</title></head><body>hi</body></html>");
        let result = inject_csp_meta(&html, false);
        assert!(!result.contains("evil.example"), "{tag} -> {result}");
        assert!(
            !result.to_lowercase().contains("refresh"),
            "{tag} -> {result}"
        );
        assert!(
            result.contains("<title>t</title></head><body>hi</body></html>"),
            "{result}"
        );
    }

    #[test]
    fn test_strip_meta_refresh_stray_quote_in_unquoted_value() {
        // A regex that reads every quote as opening a value matched nothing
        // here; a browser treats the quote as an ordinary character.
        assert_refresh_stripped(
            r#"<meta content=0;url=https://evil.example/?a"b http-equiv=refresh>"#,
        );
        assert_refresh_stripped(
            r#"<meta content=0;url=https://evil.example/?a'b http-equiv=refresh>"#,
        );
        // A stray quote inside an attribute name is ordinary too.
        assert_refresh_stripped(
            r#"<meta a"b http-equiv=refresh content=0;url=https://evil.example/>"#,
        );
    }

    #[test]
    fn test_strip_meta_refresh_quoting_and_order_variants() {
        for tag in [
            r#"<META HTTP-EQUIV="REFRESH" CONTENT="0;url=https://evil.example/">"#,
            r#"<meta http-equiv='refresh' content='0;url=https://evil.example/'>"#,
            r#"<meta http-equiv=refresh content=0;url=https://evil.example/>"#,
            "<meta http-equiv \t=\n refresh content = \"0;url=https://evil.example/\">",
            r#"<meta content="0;url=https://evil.example/" http-equiv="refresh">"#,
        ] {
            assert_refresh_stripped(tag);
        }
    }

    #[test]
    fn test_strip_meta_refresh_unclosed_at_end_of_document() {
        let html = "<p>hi</p><meta http-equiv=refresh content=0;url=https://evil.example/";
        let result = inject_csp_meta(html, false);
        assert!(result.ends_with("<p>hi</p>"), "{result}");
    }

    #[test]
    fn test_strip_meta_refresh_in_any_context() {
        // A comment ends at its first `-->`, so the refresh after it is live
        // even though a naive tag scan from the commented `<meta` swallows it.
        let comment = r#"<!-- <meta name="x --> <meta http-equiv=refresh content=0;url=https://evil.example/> " -->"#;
        assert!(
            !inject_csp_meta(comment, false).contains("evil.example"),
            "{comment}"
        );
        for wrapped in [
            "<noscript><meta http-equiv=refresh content=0;url=https://evil.example/></noscript>",
            "<template><meta http-equiv=refresh content=0;url=https://evil.example/></template>",
            r#"<div title="<meta a='"> <meta http-equiv=refresh content=0;url=https://evil.example/>"#,
        ] {
            assert!(
                !inject_csp_meta(wrapped, false).contains("evil.example"),
                "{wrapped}"
            );
        }
    }

    #[test]
    fn test_strip_meta_refresh_keeps_other_meta() {
        for tag in [
            r#"<meta name="viewport" content="width=device-width">"#,
            r#"<meta http-equiv="content-type" content="text/html; charset=utf-8">"#,
            r#"<metadata http-equiv=refresh>"#,
            r#"<meta http-equiv/=refresh>"#,
            // Decodes to `"refresh"`, which is not the keyword.
            r#"<meta http-equiv=&quot;refresh&quot;>"#,
        ] {
            let html = format!("<head>{tag}</head>");
            assert!(inject_csp_meta(&html, false).ends_with(&html), "{tag}");
        }
    }

    #[test]
    fn test_strip_meta_refresh_overlapping_unclosed_scans_stay_linear() {
        // Every `<meta` scan runs to the end of input; without the memo this
        // is quadratic and takes seconds.
        let html = "<meta a=\"".repeat(50_000);
        let started = std::time::Instant::now();
        assert_eq!(strip_meta_refresh(&html), html);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn test_inject_csp_meta_normal_html() {
        let html = "<html><head><title>Test</title></head><body>hi</body></html>";
        let result = inject_csp_meta(html, false);
        // Prepended before everything: the parser hoists it into <head> and
        // no earlier attacker-controlled bytes can hide it.
        assert!(result.starts_with(CSP_META), "{result}");
        assert!(result.ends_with(html), "{result}");
    }

    #[test]
    fn test_inject_csp_meta_after_doctype() {
        let html = "<!DOCTYPE html><html><head></head><body>hi</body></html>";
        let result = inject_csp_meta(html, false);
        // After the doctype (so standards mode is preserved), before all else.
        assert!(
            result.starts_with(&format!("<!DOCTYPE html>{CSP_META}<html>")),
            "{result}"
        );
    }

    #[test]
    fn test_inject_csp_meta_comment_fake_head() {
        // A <head> hidden in a comment must not lure the tag into the comment
        // (where the browser would never see it).
        let html =
            "<html><!--<head>--><head><script>alert(1)</script></head><body>hi</body></html>";
        let result = inject_csp_meta(html, false);
        assert!(
            result.find(CSP_META).unwrap() < result.find("<!--").unwrap(),
            "{result}"
        );
    }

    #[test]
    fn test_inject_csp_meta_attribute_fake_head() {
        // A <head> hidden in an attribute value must not attract the tag into
        // the attribute (where it would be inert text).
        let html = r#"<html data-x="<head>"><head><script>alert(1)</script></head></html>"#;
        let result = inject_csp_meta(html, false);
        assert!(
            result.find(CSP_META).unwrap() < result.find("data-x").unwrap(),
            "{result}"
        );
    }

    #[test]
    fn test_inject_csp_meta_unicode_lowercase_expansion() {
        // 'İ' (U+0130, 2 bytes) lowercases to "i\u{307}" (3 bytes), so byte
        // offsets computed on a lowercased copy misalign in the original --
        // an implementation slicing there panics on a non-char-boundary.
        let html = "<html title=\"İİİİİİİİ\"><head></head><body>hi</body></html>";
        let result = inject_csp_meta(html, false);
        assert!(result.starts_with(CSP_META), "{result}");
        assert!(result.ends_with(html), "{result}");
    }

    #[test]
    fn test_inject_csp_meta_idempotent() {
        let html = "<html><head><title>t</title></head><body>hi</body></html>";
        let once = inject_csp_meta(html, false);
        let twice = inject_csp_meta(&once, false);
        assert_eq!(once, twice);
        assert_eq!(twice.matches("Content-Security-Policy").count(), 1);
    }

    /// The tag `[reader] remote_images = true` gets: `https:` beside `data:`
    /// in `img-src`, and nothing else changed.
    const CSP_META_REMOTE_IMAGES: &str = r#"<meta http-equiv="Content-Security-Policy" content="default-src 'none'; img-src data: https:; style-src 'unsafe-inline'; font-src data:; form-action 'none'; base-uri 'none'">"#;

    #[test]
    fn test_inject_csp_meta_remote_images() {
        let html = r#"<html><head><title>t</title></head><body><img src="https://example.com/a.png"></body></html>"#;
        // Off: the tag as it was before the setting existed, byte for byte.
        let strict = inject_csp_meta(html, false);
        assert_eq!(strict, format!("{CSP_META}{html}"));
        // On: `img-src` gains `https:` and no other directive moves. `http:`
        // stays out, so a plaintext image is blocked in both settings.
        let permissive = inject_csp_meta(html, true);
        assert_eq!(permissive, format!("{CSP_META_REMOTE_IMAGES}{html}"));
        assert_eq!(
            CSP_META_REMOTE_IMAGES,
            CSP_META.replace("img-src data:;", "img-src data: https:;")
        );
        assert!(!CSP_META_REMOTE_IMAGES.contains("http:"));
        // A rendition tagged under one setting and re-rendered under the
        // other carries the new tag alone.
        assert_eq!(inject_csp_meta(&strict, true), permissive);
        assert_eq!(inject_csp_meta(&permissive, false), strict);
    }

    #[test]
    fn test_csp_policy_is_the_content_of_the_injected_tag() {
        assert_eq!(
            csp_policy(false),
            "default-src 'none'; img-src data:; style-src 'unsafe-inline'; font-src data:; form-action 'none'; base-uri 'none'"
        );
        assert_eq!(
            csp_policy(true),
            "default-src 'none'; img-src data: https:; style-src 'unsafe-inline'; font-src data:; form-action 'none'; base-uri 'none'"
        );
        for (remote_images, tag) in [(false, CSP_META), (true, CSP_META_REMOTE_IMAGES)] {
            assert_eq!(
                tag,
                format!(
                    r#"<meta http-equiv="Content-Security-Policy" content="{}">"#,
                    csp_policy(remote_images)
                )
            );
        }
    }

    /// A refresh tag written around a CSP tag is whole only once the CSP tag
    /// between its halves is stripped, after the refresh stripping has
    /// already looked (PERSO-353).
    #[test]
    fn test_inject_csp_meta_strips_a_refresh_split_around_a_csp_tag() {
        let split = r#"<p>a</p><me<meta http-equiv="Content-Security-Policy" content="x">ta http-equiv="refresh" content="0;url=https://evil.tld/"><p>b</p>"#;
        for (remote_images, tag) in [(false, CSP_META), (true, CSP_META_REMOTE_IMAGES)] {
            let result = inject_csp_meta(split, remote_images);
            assert!(!result.contains("evil.tld"), "{result}");
            assert!(!result.to_lowercase().contains("refresh"), "{result}");
            assert_eq!(result, format!("{tag}<p>a</p><p>b</p>"));
        }
    }

    /// The mirror: a sender's CSP tag written around a refresh tag, and one
    /// written around another CSP tag, leave no second policy tag behind
    /// ours (PERSO-353).
    #[test]
    fn test_inject_csp_meta_strips_a_csp_tag_split_around_another_tag() {
        let around_refresh = r#"<p>a</p><me<meta http-equiv="refresh" content="0;url=https://evil.tld/">ta http-equiv="Content-Security-Policy" content="default-src *"><p>b</p>"#;
        let around_csp = r#"<p>a</p><me<meta http-equiv="Content-Security-Policy" content="x">ta http-equiv="Content-Security-Policy" content="default-src *"><p>b</p>"#;
        for split in [around_refresh, around_csp] {
            for (remote_images, tag) in [(false, CSP_META), (true, CSP_META_REMOTE_IMAGES)] {
                assert_eq!(
                    inject_csp_meta(split, remote_images),
                    format!("{tag}<p>a</p><p>b</p>"),
                    "{split}"
                );
            }
        }
    }

    /// Whatever the order the two kinds of tag are nested in, five deep,
    /// nothing of them is left: each removal joins the halves around it into
    /// the next tag, of either kind (PERSO-353).
    #[test]
    fn test_inject_csp_meta_strips_every_nesting_of_refresh_and_csp_tags() {
        let tail = |csp: bool| {
            if csp {
                r#" http-equiv="Content-Security-Policy" content="default-src *">"#
            } else {
                r#" http-equiv="refresh" content="0;url=https://evil.tld/">"#
            }
        };
        for depth in 1..=5u32 {
            // Bit 0 is the innermost tag, written whole; each further bit
            // wraps what is there as `<me` ... `ta ...>`.
            for kinds in 0..1u32 << depth {
                let mut nested = format!("<meta{}", tail(kinds & 1 == 1));
                for level in 1..depth {
                    nested = format!("<me{nested}ta{}", tail(kinds >> level & 1 == 1));
                }
                for (remote_images, tag) in [(false, CSP_META), (true, CSP_META_REMOTE_IMAGES)] {
                    assert_eq!(
                        inject_csp_meta(&format!("<p>a</p>{nested}<p>b</p>"), remote_images),
                        format!("{tag}<p>a</p><p>b</p>"),
                        "{nested}"
                    );
                }
            }
        }
    }

    /// `layers` tags nested one in the next: the innermost is whole, and each
    /// outer one has the first `split` bytes of its `<meta` before the tag
    /// inside it and the rest after, so it is a tag only once that one is
    /// gone. `csp(level)` picks the kind of each, level 0 the innermost.
    fn nested_meta_tags(layers: usize, split: usize, csp: impl Fn(usize) -> bool) -> String {
        let tail = |level| {
            if csp(level) {
                r#" http-equiv="Content-Security-Policy" content="">"#
            } else {
                " http-equiv=refresh>"
            }
        };
        let (before, after) = "<meta".split_at(split);
        let mut html = before.repeat(layers - 1);
        html.push_str("<meta");
        html.push_str(tail(0));
        for level in 1..layers {
            html.push_str(after);
            html.push_str(tail(level));
        }
        html
    }

    /// `layers` CSP tags nested one in the next, each outer one cut inside
    /// its `http-equiv` name: the text before the cut is a `<meta` tag of its
    /// own, with other attributes, until the tag inside it is gone.
    fn csp_tags_nested_in_an_attribute_name(layers: usize) -> String {
        format!(
            "{}<meta http-eq{}",
            "<meta http-eq".repeat(layers - 1),
            r#"uiv="Content-Security-Policy" content="">"#.repeat(layers)
        )
    }

    /// A document for the timing tests, built from a number of repeats.
    type MetaShape = (&'static str, fn(usize) -> String);

    /// Hold `inject_csp_meta` to time in proportion to the size of the mail:
    /// each shape is built with `repeats` repeats and with sixteen times as
    /// many, and the larger may take 64 times as long, where a quadratic
    /// stripping takes 256 times as long. An optimised build has a ceiling of
    /// one second for the larger besides; a debug build is held to the ratio
    /// alone. `check` gets each document and its result.
    ///
    /// A shape over a limit is measured again, both sizes, and fails when
    /// three measurements in a row are over. Load that comes in bursts
    /// lengthens the larger run alone, since the smaller fits between two
    /// bursts, and takes a stripping that is in proportion past 64 times now
    /// and then; a quadratic one is past it at every measurement.
    fn assert_inject_csp_meta_is_linear(
        shapes: &[MetaShape],
        repeats: usize,
        check: impl Fn(&str, &str),
    ) {
        use std::time::{Duration, Instant};
        // The fastest of a few runs, so a busy machine does not decide.
        let fastest = |html: &str, runs: usize| {
            (0..runs)
                .map(|_| {
                    let started = Instant::now();
                    let result = inject_csp_meta(html, false);
                    let took = started.elapsed();
                    check(html, &result);
                    took
                })
                .min()
                .unwrap()
        };
        const MEASUREMENTS: usize = 3;
        let mut slow = Vec::new();
        for (name, shape) in shapes {
            let (small, large) = (shape(repeats), shape(16 * repeats));
            let mut over = Vec::new();
            while over.len() < MEASUREMENTS {
                let (took_small, took_large) = (fastest(&small, 5), fastest(&large, 3));
                let measured = format!(
                    "{name}: {} bytes in {took_small:?}, {} bytes in {took_large:?}, {:.0} times as long",
                    small.len(),
                    large.len(),
                    took_large.as_secs_f64() / took_small.as_secs_f64()
                );
                println!("{measured}");
                let over_ceiling =
                    cfg!(not(debug_assertions)) && took_large > Duration::from_secs(1);
                if took_large <= took_small * 64 && !over_ceiling {
                    break;
                }
                over.push(measured);
            }
            if over.len() == MEASUREMENTS {
                slow.extend(over);
            }
        }
        assert!(slow.is_empty(), "{slow:#?}");
    }

    /// A mail that nests the tags thousands deep costs time in proportion to
    /// its size, where a stripping that peels one layer a pass, with no limit
    /// on the passes, takes 3.3 s for 100 kB in a debug build (PERSO-354).
    #[test]
    fn test_inject_csp_meta_stays_linear_on_nested_meta_tags() {
        let shapes: [MetaShape; 5] = [
            ("refresh in refresh", |n| nested_meta_tags(n, 3, |_| false)),
            ("CSP in CSP", |n| nested_meta_tags(n, 3, |_| true)),
            ("refresh split around CSP", |n| {
                nested_meta_tags(n, 3, |level| level % 2 == 0)
            }),
            ("CSP split around refresh", |n| {
                nested_meta_tags(n, 3, |level| level % 2 == 1)
            }),
            ("name whole before the nested tag", |n| {
                nested_meta_tags(n, 5, |level| level % 2 == 0)
            }),
        ];
        // Past the pass limit: the policy, the declaration, and no other
        // `<meta`.
        assert_inject_csp_meta_is_linear(&shapes, 1_000, |_, result| {
            let mail = result
                .strip_prefix(CSP_META)
                .and_then(|rest| rest.strip_prefix(UTF8_DECLARATION))
                .expect("the policy and the declaration");
            assert!(!mail.to_lowercase().contains("<meta"));
        });
        // CSP tags cut inside an attribute name never reach the limit: the
        // outermost tag holds a CSP `http-equiv`, as a browser reads it, and
        // goes whole in one pass, the inner tags with it (PERSO-412). The
        // policy comes first, no `<meta` is left, and no declaration is
        // added; the tails after the outer tag stay as text with no `<`.
        assert_inject_csp_meta_is_linear(
            &[(
                "CSP cut inside an attribute name",
                csp_tags_nested_in_an_attribute_name,
            )],
            1_000,
            |_, result| {
                let mail = result
                    .strip_prefix(CSP_META)
                    .expect("the policy comes first");
                assert!(!mail.starts_with(UTF8_DECLARATION));
                assert!(!mail.to_lowercase().contains("<meta"));
                assert!(!mail.contains('<'), "a tail can form no tag");
            },
        );
    }

    /// One pass costs time in proportion to the size too, in each way found
    /// of making the scans of many tags cover the same text. An unquoted value
    /// runs to the next whitespace or `>`, through every `<meta` after it, so
    /// in a mail of such tags and no whitespace each value reaches the end of
    /// the mail: walking and decoding every one of them whole took 1.1 s for
    /// 168 kB in an optimised build. When whitespace does follow the tags,
    /// every value ends where that run starts, and the run goes on to the end
    /// of the mail with no attribute after it: each scan walking it whole
    /// took 8.8 s for 512 kB (PERSO-354). None of these tags is a refresh or
    /// a CSP tag, so the mail comes out as it went in.
    #[test]
    fn test_inject_csp_meta_stays_linear_on_overlapping_meta_tags() {
        let shapes: [MetaShape; 9] = [
            ("unquoted values before whitespace", |n| {
                format!("{}{}", "<meta/x=".repeat(n), " ".repeat(8 * n))
            }),
            ("unquoted values before a space and slashes", |n| {
                format!("{} {}", "<meta/x=".repeat(n), "/".repeat(8 * n))
            }),
            ("unquoted values before slashes", |n| {
                format!("{}{}", "<meta/x=".repeat(n), "/".repeat(8 * n))
            }),
            ("unquoted values", |n| "<meta/x=".repeat(n)),
            ("unquoted http-equiv values", |n| {
                "<meta/http-equiv=".repeat(n)
            }),
            ("unquoted http-equiv values of whitespace", |n| {
                "<meta/http-equiv=&#9;".repeat(n)
            }),
            ("unquoted values in quoted ones", |n| {
                r#"<meta a="<meta b='<meta/http-equiv=&#9;"#.repeat(n)
            }),
            ("unclosed quoted values", |n| "<meta a=\"".repeat(n)),
            ("unclosed CSP tags", |n| {
                r#"<meta http-equiv="Content-Security-Policy" content='"#.repeat(n)
            }),
        ];
        assert_inject_csp_meta_is_linear(&shapes, 2_000, |html, result| {
            assert_eq!(result.strip_prefix(CSP_META), Some(html));
        });
    }

    /// The stripping with no limit on its passes, as it ran before they were
    /// counted (PERSO-353): the text it leaves and the passes that removed a
    /// tag.
    fn strip_with_no_pass_limit(html: &str) -> (String, usize) {
        use std::borrow::Cow;
        let (mut html, mut passes) = (html.to_string(), 0);
        loop {
            let stripped = match strip_meta_refresh(&html) {
                Cow::Owned(stripped) => stripped,
                Cow::Borrowed(_) => match strip_csp_meta(&html) {
                    Cow::Owned(stripped) => stripped,
                    Cow::Borrowed(_) => return (html, passes),
                },
            };
            html = stripped;
            passes += 1;
        }
    }

    /// Seven layers are the deepest nesting stripped as before the passes
    /// were counted: seven passes each remove a tag and the eighth finds
    /// none, so the mail's other meta tags stay.
    #[test]
    fn test_inject_csp_meta_strips_seven_layers_and_keeps_other_meta_tags() {
        for split in 1..=5 {
            for kinds in [0u32, !0, 0b0101010, 0b1010101] {
                let nested = nested_meta_tags(7, split, |level| kinds >> level & 1 == 1);
                let html = format!(r#"<meta charset="utf-8"><p>a</p>{nested}<p>b</p>"#);
                for (remote_images, tag) in [(false, CSP_META), (true, CSP_META_REMOTE_IMAGES)] {
                    assert_eq!(
                        inject_csp_meta(&html, remote_images),
                        format!(r#"{tag}<meta charset="utf-8"><p>a</p><p>b</p>"#),
                        "{nested}"
                    );
                }
            }
        }
    }

    /// A mail that still sheds a tag in the eighth pass has every `<meta`
    /// left in it written as text: the two layers that ten leave, the mail's
    /// own charset tag, and that tag alone when the eighth pass removed the
    /// last of eight layers. A UTF-8 declaration follows the policy in its
    /// place (PERSO-354).
    #[test]
    fn test_inject_csp_meta_writes_meta_tags_nested_past_the_pass_limit_as_text() {
        const REFRESH: &str = " http-equiv=refresh>";
        const CSP: &str = r#" http-equiv="Content-Security-Policy" content="">"#;
        type Kind = fn(usize) -> bool;
        // The kind of each layer, and what the ninth and the tenth layer
        // (levels 8 and 9) are left as.
        let cases: [(Kind, String); 4] = [
            (|_| false, format!("<me&lt;meta{REFRESH}ta{REFRESH}")),
            (|_| true, format!("<me&lt;meta{CSP}ta{CSP}")),
            (
                |level| level % 2 == 0,
                format!("<me&lt;meta{CSP}ta{REFRESH}"),
            ),
            (
                |level| level % 2 == 1,
                format!("<me&lt;meta{REFRESH}ta{CSP}"),
            ),
        ];
        for (kind, left) in cases {
            for (remote_images, tag) in [(false, CSP_META), (true, CSP_META_REMOTE_IMAGES)] {
                let eight = nested_meta_tags(8, 3, kind);
                assert_eq!(
                    inject_csp_meta(
                        &format!(r#"<META charset="utf-8"><p>a</p>{eight}<p>b</p>"#),
                        remote_images
                    ),
                    format!(r#"{tag}{UTF8_DECLARATION}&lt;META charset="utf-8"><p>a</p><p>b</p>"#),
                    "{eight}"
                );
                let ten = nested_meta_tags(10, 3, kind);
                assert_eq!(
                    inject_csp_meta(
                        &format!(r#"<meta charset="utf-8"><p>a</p>{ten}<p>b</p>"#),
                        remote_images
                    ),
                    format!(
                        r#"{tag}{UTF8_DECLARATION}&lt;meta charset="utf-8"><p>a</p>{left}<p>b</p>"#
                    ),
                    "{ten}"
                );
            }
        }
    }

    /// A rendition is a file a browser opens with no header to tell it the
    /// encoding, so every caller declares UTF-8 before it hardens the mail:
    /// `inject_csp_meta(&ensure_utf8_charset(html), ..)`. A mail past the
    /// pass limit has that declaration written as text with its other meta
    /// tags, and still comes out with one a browser reads: whole within the
    /// first 1024 bytes, which is as far as a browser looks for one, whatever
    /// the mail starts with, right after the policy tag and nowhere else
    /// (PERSO-354).
    #[test]
    fn test_a_rendition_past_the_pass_limit_declares_utf8_within_1024_bytes() {
        const TEXT: &str = "<p>Grüße aus München, 東京</p>";
        type Mail = fn(&str) -> String;
        let mails: [Mail; 6] = [
            |nested| format!("{TEXT}{nested}"),
            |nested| {
                format!("<!DOCTYPE html><html><head><title>t</title></head><body>{TEXT}{nested}</body></html>")
            },
            |nested| {
                format!(
                    r#"<html><head><meta charset="iso-8859-1"></head><body>{TEXT}{nested}</body></html>"#
                )
            },
            |nested| {
                format!(
                    r#"<!DOCTYPE html PUBLIC "{}"><html><head></head><body>{TEXT}{nested}</body></html>"#,
                    "x".repeat(2_000)
                )
            },
            |nested| format!("{}<!doctype html>{TEXT}{nested}", " ".repeat(2_000)),
            |nested| format!("<!-- {} --><head></head>{TEXT}{nested}", "x".repeat(2_000)),
        ];
        type Kind = fn(usize) -> bool;
        let kinds: [Kind; 4] = [
            |_| false,
            |_| true,
            |level| level % 2 == 0,
            |level| level % 2 == 1,
        ];
        let tags = [(false, CSP_META), (true, CSP_META_REMOTE_IMAGES)];
        for mail in mails {
            for kind in kinds {
                for layers in [8, 10] {
                    let html = mail(&nested_meta_tags(layers, 3, kind));
                    for (remote_images, tag) in tags {
                        let result = inject_csp_meta(&ensure_utf8_charset(&html), remote_images);
                        assert_eq!(
                            result.to_ascii_lowercase().matches("<meta charset").count(),
                            1,
                            "{layers} layers: {result}"
                        );
                        let at = result.find(UTF8_DECLARATION).expect(&result);
                        assert!(at + UTF8_DECLARATION.len() <= 1024, "at {at}: {result}");
                        assert!(
                            result.starts_with(&format!("{tag}{UTF8_DECLARATION}")),
                            "{result}"
                        );
                        assert!(result.contains(TEXT), "{result}");
                        // Rendered again, by the same pipeline, it does not
                        // grow, and under the other setting the policy tag
                        // alone differs.
                        for (other_setting, other_tag) in tags {
                            assert_eq!(
                                inject_csp_meta(&ensure_utf8_charset(&result), other_setting),
                                format!("{other_tag}{}", &result[tag.len()..]),
                                "{result}"
                            );
                        }
                    }
                }
            }
        }
    }

    /// Whatever a mail is made of, the two strippings find nothing in what
    /// `inject_csp_meta` leaves after its own tag, in either setting, and a
    /// second rendering changes nothing. A mail the unlimited stripping
    /// clears in fewer passes than the limit comes out as that stripping
    /// leaves it; any other comes out with the UTF-8 declaration after the
    /// policy and no other `<meta` (PERSO-354).
    #[test]
    fn test_inject_csp_meta_leaves_nothing_the_strippings_recognise() {
        use rand::{Rng, SeedableRng};
        const SOUP: [&str; 22] = [
            "<p>a</p>",
            "<me",
            "ta",
            "<meta",
            "<META",
            " http-equiv=refresh",
            " http-equiv=&#114;efresh",
            r#" http-equiv="Content-Security-Policy" content="x""#,
            " HTTP-EQUIV='content-security-policy' CONTENT='x'",
            " content=0;url=https://evil.tld/",
            r#"<meta charset="utf-8">"#,
            ">",
            "/>",
            "\"",
            "'",
            " ",
            "=",
            "x=",
            "/",
            "&lt;",
            "<!--",
            "-->",
        ];
        let mut rng = rand::rngs::StdRng::seed_from_u64(354);
        let (mut within_the_limit, mut past_the_limit) = (0, 0);
        for _ in 0..5_000 {
            let mut html = String::new();
            for _ in 0..rng.gen_range(1..=4) {
                if rng.gen_bool(0.5) {
                    let kinds: u32 = rng.gen();
                    html.push_str(&nested_meta_tags(
                        rng.gen_range(1..=12),
                        rng.gen_range(1..=5),
                        |level| kinds >> level & 1 == 1,
                    ));
                } else {
                    for _ in 0..rng.gen_range(0..=8) {
                        html.push_str(SOUP[rng.gen_range(0..SOUP.len())]);
                    }
                }
            }
            let (unlimited, passes) = strip_with_no_pass_limit(&html);
            let tags = [(false, CSP_META), (true, CSP_META_REMOTE_IMAGES)];
            for (remote_images, tag) in tags {
                let result = inject_csp_meta(&html, remote_images);
                let body = result.strip_prefix(tag).expect(&result);
                assert_eq!(
                    strip_with_no_pass_limit(body),
                    (body.to_string(), 0),
                    "{html}"
                );
                if passes < META_STRIP_PASSES {
                    assert_eq!(body, unlimited, "{html}");
                } else {
                    let mail = body.strip_prefix(UTF8_DECLARATION).expect(body);
                    assert!(!mail.to_ascii_lowercase().contains("<meta"), "{html}");
                }
                assert_eq!(inject_csp_meta(&result, remote_images), result, "{html}");
                for (other_setting, other_tag) in tags {
                    assert_eq!(
                        inject_csp_meta(&result, other_setting),
                        format!("{other_tag}{body}"),
                        "{html}"
                    );
                }
            }
            if passes < META_STRIP_PASSES {
                within_the_limit += 1;
            } else {
                past_the_limit += 1;
            }
        }
        assert!(within_the_limit > 1_000 && past_the_limit > 1_000);
    }

    /// `is_refresh` stops at the first character that settles the answer and
    /// gives the answer the whole decoded and trimmed value gives.
    #[test]
    fn test_is_refresh_answers_as_the_whole_decoded_value_does() {
        for (value, expected) in [
            ("refresh", true),
            ("REFRESH", true),
            (" Refresh\n", true),
            ("&#114;efresh", true),
            ("&#x52;efres&#72", true),
            ("&Tab;r&#101;fresh&NewLine;", true),
            ("&nbsp;refresh&nbsp;", true),
            ("", false),
            (" ", false),
            ("refres", false),
            ("refreshh", false),
            ("refresh x", false),
            ("re fresh", false),
            ("refresh&", false),
            ("&refresh", false),
            ("&quot;refresh&quot;", false),
            ("refresh<meta/http-equiv=refresh", false),
        ] {
            assert_eq!(is_refresh(value), expected, "{value:?}");
            let whole: String = decoded_chars(value).collect();
            assert_eq!(
                whole.trim().eq_ignore_ascii_case("refresh"),
                expected,
                "{value:?}"
            );
        }
    }

    /// The end of an unquoted value is the first whitespace or `>` from its
    /// start, whichever values were walked before and in whatever order.
    #[test]
    fn test_unquoted_end_is_the_same_whatever_was_walked_before() {
        use rand::{Rng, SeedableRng};
        let mut rng = rand::rngs::StdRng::seed_from_u64(354);
        for _ in 0..2_000 {
            let text: Vec<u8> = (0..rng.gen_range(0..40))
                .map(|_| b"aaaa<= >\t"[rng.gen_range(0..9)])
                .collect();
            let mut memo = MetaScanMemo::default();
            for _ in 0..60 {
                let start = rng.gen_range(0..=text.len());
                let expected = text[start..]
                    .iter()
                    .position(|&c| is_html_whitespace(c) || c == b'>')
                    .map_or(text.len(), |p| start + p);
                assert_eq!(
                    memo.unquoted_end(&text, start),
                    expected,
                    "{:?} from {start}",
                    String::from_utf8_lossy(&text)
                );
            }
        }
    }

    /// The scan of a tag answers the same, the end of the tag and whether it
    /// is a refresh tag, whether it starts from nothing or from what the
    /// scans of the tags before it in the document found.
    #[test]
    fn test_scan_meta_attrs_answers_the_same_whatever_was_scanned_before() {
        use rand::{Rng, SeedableRng};
        const SOUP: [&str; 20] = [
            "<meta",
            "<meta/",
            "<meta ",
            "<meta/x=",
            " ",
            "\t\n",
            "/",
            "/ /",
            "x",
            "=",
            "x=",
            " http-equiv=refresh ",
            "/http-equiv=refresh",
            "http-equiv=",
            "http-equiv",
            "refresh",
            "&#9;",
            "\"",
            "'",
            ">",
        ];
        let mut rng = rand::rngs::StdRng::seed_from_u64(354);
        let (mut refresh_tags, mut other_tags) = (0, 0);
        for _ in 0..20_000 {
            let html: String = (0..rng.gen_range(1..=24))
                .map(|_| SOUP[rng.gen_range(0..SOUP.len())])
                .collect();
            let mut shared = MetaScanMemo::default();
            for (tag, _) in html.match_indices("<meta") {
                let from = tag + "<meta".len();
                let alone = scan_meta_attrs(&html, from, &mut MetaScanMemo::default());
                assert_eq!(
                    scan_meta_attrs(&html, from, &mut shared),
                    alone,
                    "{html:?} from {from}"
                );
                if alone.1 {
                    refresh_tags += 1;
                } else {
                    other_tags += 1;
                }
            }
        }
        assert!(
            refresh_tags > 3_000 && other_tags > 3_000,
            "{refresh_tags} refresh tags, {other_tags} others"
        );
    }

    /// Mails below the pass limit, each with the rendition `inject_csp_meta`
    /// made of it at commit 307d2565, the last before the passes were counted
    /// and the scanner's memo was extended (PERSO-354). The file's first
    /// lines give its format.
    const RENDITIONS_AT_307D2565: &str =
        include_str!("../tests/fixtures/inject_csp_meta_at_307d2565.txt");

    /// A mail or a rendition as a line of the table.
    fn table_line(text: &str) -> String {
        assert!(!text.contains(['\\', '\r']), "{text:?}");
        let mut line = text.replace('\n', "\\n").replace('\t', "\\t");
        if line.ends_with(' ') {
            line.replace_range(line.len() - 1.., "\\s");
        }
        line
    }

    /// The mail or the rendition a line of the table stands for.
    fn table_text(line: &str) -> String {
        line.replace("\\n", "\n")
            .replace("\\t", "\t")
            .replace("\\s", " ")
    }

    /// Below the pass limit this code gives each mail the rendition that
    /// commit gave it, byte for byte and in both settings. The other tests of
    /// the stripping compare this code with itself or with what its author
    /// expected; this one compares it with code that does not change.
    ///
    /// The 15 rows the table marks PERSO-412 are the exception: that commit
    /// kept a sender's CSP tag written in another order or quoting, the bug
    /// that issue reports, and read a tag cut by a nested one otherwise than
    /// a browser does. Their `out ` lines hold the fixed rendition, and no
    /// other line changed.
    ///
    /// To produce the outputs again, never from a later commit, which would
    /// compare its code with itself: in a copy of that commit
    /// (`git archive 307d2565 | tar -x -C <dir>`), put the table at the same
    /// path, paste this test, the constant and the two functions above it
    /// into the tests module of `crates/mp-core/src/parse.rs`, and run the
    /// test with `MP_INJECT_CSP_META_TABLE=<file>` set. It then writes the
    /// table to `<file>`, each `in  ` line followed by the `out ` line it
    /// computes, where it compares otherwise. The 15 PERSO-412 rows then
    /// take this table's `out ` lines back.
    #[test]
    fn test_inject_csp_meta_gives_what_main_gave_below_the_pass_limit() {
        let write_to = std::env::var_os("MP_INJECT_CSP_META_TABLE");
        let mut table = String::new();
        let mut mails = 0;
        let mut lines = RENDITIONS_AT_307D2565.lines().peekable();
        while let Some(line) = lines.next() {
            let Some(mail) = line.strip_prefix("in  ") else {
                assert!(line.is_empty() || line.starts_with('#'), "{line}");
                table.push_str(line);
                table.push('\n');
                continue;
            };
            let [rendition, with_remote_images] =
                [(false, CSP_META), (true, CSP_META_REMOTE_IMAGES)].map(|(remote_images, tag)| {
                    let rendition = inject_csp_meta(&table_text(mail), remote_images);
                    assert_eq!(rendition.matches(tag).count(), 1, "{line}");
                    table_line(&rendition.replacen(tag, "{policy}", 1))
                });
            assert_eq!(rendition, with_remote_images, "{line}");
            let expected = lines.next_if(|next| next.starts_with("out "));
            if write_to.is_none() {
                assert_eq!(
                    Some(format!("out {rendition}").as_str()),
                    expected,
                    "{line}"
                );
            }
            table.push_str(&format!("{line}\nout {rendition}\n"));
            mails += 1;
        }
        assert!(mails >= 200, "{mails} mails");
        match write_to {
            Some(file) => std::fs::write(file, table).expect("the table is written"),
            None => assert_eq!(table, RENDITIONS_AT_307D2565),
        }
    }

    /// Every mail of that table is below the pass limit, where the two must
    /// agree, and some need every pass the limit leaves.
    #[test]
    fn test_the_mails_of_the_table_of_main_s_renditions_are_below_the_pass_limit() {
        let passes: Vec<(usize, &str)> = RENDITIONS_AT_307D2565
            .lines()
            .filter_map(|line| line.strip_prefix("in  "))
            .map(|mail| (strip_with_no_pass_limit(&table_text(mail)).1, mail))
            .collect();
        let past_the_limit: Vec<_> = passes
            .iter()
            .filter(|(passes, _)| *passes >= META_STRIP_PASSES)
            .collect();
        assert!(past_the_limit.is_empty(), "{past_the_limit:#?}");
        let at_its_edge = passes
            .iter()
            .filter(|(passes, _)| *passes == META_STRIP_PASSES - 1)
            .count();
        assert!(at_its_edge >= 10, "{at_its_edge} mails");
    }

    #[test]
    fn test_inject_csp_meta_replaces_existing_csp() {
        // A sender-supplied (permissive) CSP must be replaced by ours, even
        // with case variations and single quotes.
        let html = r#"<html><head><META HTTP-EQUIV='content-security-policy' CONTENT='default-src *'></head><body>hi</body></html>"#;
        let result = inject_csp_meta(html, false);
        assert!(!result.contains("default-src *"), "{result}");
        assert!(result.contains(CSP_META), "{result}");
        assert_eq!(
            result
                .to_lowercase()
                .matches("content-security-policy")
                .count(),
            1
        );
    }

    /// A sender's CSP meta tag is dropped whatever the order, quoting, case
    /// and spacing of its attributes, as a browser reads them (PERSO-412).
    /// One inside a comment goes too, as a refresh tag there does, and the
    /// comment's delimiters stay: it is inert either way, and the stripping
    /// examines every `<meta` whatever its context.
    #[test]
    fn test_inject_csp_meta_strips_a_csp_tag_in_any_attribute_order_and_quoting() {
        let cases = [
            (
                "content before http-equiv",
                r#"<p>a</p><meta content="default-src *" http-equiv="Content-Security-Policy"><p>b</p>"#,
                "<p>a</p><p>b</p>",
            ),
            (
                "unquoted http-equiv value",
                r#"<p>a</p><meta http-equiv=Content-Security-Policy content="default-src *"><p>b</p>"#,
                "<p>a</p><p>b</p>",
            ),
            (
                "unquoted values only",
                "<p>a</p><meta http-equiv=content-security-policy content=default-src><p>b</p>",
                "<p>a</p><p>b</p>",
            ),
            (
                "mixed case, content first",
                r#"<p>a</p><MeTa CoNtEnT='default-src *' HtTp-EqUiV="cOnTeNt-SeCuRiTy-PoLiCy"><p>b</p>"#,
                "<p>a</p><p>b</p>",
            ),
            (
                "single quotes, unquoted content",
                "<p>a</p><meta http-equiv='Content-Security-Policy' content=default-src><p>b</p>",
                "<p>a</p><p>b</p>",
            ),
            (
                "extra attributes, whitespace and newlines between them",
                "<p>a</p><meta\n  name=\"x\"\n\thttp-equiv = \"Content-Security-Policy\"\r\n  data-a=1\n  content=\"default-src *\"  \n><p>b</p>",
                "<p>a</p><p>b</p>",
            ),
            (
                "self-closing with a space before the slash's `>`",
                r#"<p>a</p><meta http-equiv="Content-Security-Policy" content="default-src *" / ><p>b</p>"#,
                "<p>a</p><p>b</p>",
            ),
            (
                "slashes between the attributes",
                r#"<p>a</p><meta/http-equiv="Content-Security-Policy"/content="default-src *"/><p>b</p>"#,
                "<p>a</p><p>b</p>",
            ),
            (
                "character references in the value",
                r#"<p>a</p><meta http-equiv="Content-Security-&#80;olicy" content="default-src *"><p>b</p>"#,
                "<p>a</p><p>b</p>",
            ),
            (
                "inside a comment",
                r#"<!-- <meta content="default-src *" http-equiv=Content-Security-Policy> --><p>a</p>"#,
                "<!--  --><p>a</p>",
            ),
            (
                "two tags, both dropped",
                r#"<p>a</p><meta content="default-src *" http-equiv="Content-Security-Policy"><p>b</p><meta http-equiv=Content-Security-Policy content='img-src *'><p>c</p>"#,
                "<p>a</p><p>b</p><p>c</p>",
            ),
            (
                "a `>` inside a quoted content value",
                r#"<p>a</p><meta content="default-src 'self'; x>y" http-equiv="Content-Security-Policy"><p>b</p>"#,
                "<p>a</p><p>b</p>",
            ),
        ];
        let mut failures = Vec::new();
        for (name, mail, body) in cases {
            for (remote_images, tag) in [(false, CSP_META), (true, CSP_META_REMOTE_IMAGES)] {
                let result = inject_csp_meta(mail, remote_images);
                if result != format!("{tag}{body}") {
                    failures.push(format!("{name}: {result}"));
                }
            }
        }
        assert!(failures.is_empty(), "{failures:#?}");
    }

    /// A meta tag that is not a CSP one stays byte for byte as the mail has
    /// it, a near-miss name or value included, and so does every byte
    /// around a dropped one (PERSO-412).
    #[test]
    fn test_inject_csp_meta_keeps_every_other_meta_tag_byte_for_byte() {
        let before = concat!(
            r#"<META charset='utf-8' >"#,
            r#"<meta name=viewport content="width=device-width">"#,
            "<meta\n http-equiv=\"Content-Type\"\n content=\"text/html; charset=utf-8\" />",
            r#"<meta http-equiv="Content-Security-Policy-Report-Only" content="default-src *">"#,
            r#"<meta http-equiv="Content-Security-Policy x" content="default-src *">"#,
        );
        let after = concat!(
            r#"<meta name="Content-Security-Policy" content="default-src *">"#,
            r#"<meta content="Content-Security-Policy">"#,
            r#"<meta data-http-equiv="Content-Security-Policy" content="default-src *">"#,
            r#"<meta http-equivx=Content-Security-Policy content="default-src *">"#,
            r#"<metax http-equiv="Content-Security-Policy" content="default-src *">"#,
            // Unclosed: the document ends inside it, so a browser reads no tag.
            r#"<meta http-equiv="Content-Security-Policy" content="default-src *""#,
        );
        for (remote_images, tag) in [(false, CSP_META), (true, CSP_META_REMOTE_IMAGES)] {
            let others = format!("{before}{after}");
            assert_eq!(
                inject_csp_meta(&others, remote_images),
                format!("{tag}{others}")
            );
            let with_a_policy =
                format!("{before} \n<meta content=x http-equiv=Content-Security-Policy>\n {after}");
            assert_eq!(
                inject_csp_meta(&with_a_policy, remote_images),
                format!("{tag}{before} \n\n {after}")
            );
        }
    }

    #[test]
    fn the_name_is_the_day_and_the_subject() {
        assert_eq!(
            eml_name(
                "Re: Elsevier DEAL open access",
                Some("Wed, 21 Oct 2026 09:12:00 +0200")
            ),
            "2026-10-21_Re Elsevier DEAL open access.eml"
        );
    }

    #[test]
    fn a_name_drops_what_a_file_system_refuses_and_keeps_the_rest() {
        assert_eq!(
            eml_name("a/b\\c: \"d\" <e>? *f* |g|\t\nh", None),
            "a-b-c d e f g h.eml"
        );
        assert_eq!(
            eml_name("Bericht über Anträge", None),
            "Bericht über Anträge.eml"
        );
    }

    #[test]
    fn an_empty_subject_or_an_odd_date_still_names_a_file() {
        assert_eq!(eml_name("", None), "message.eml");
        assert_eq!(eml_name(" ... ", Some("(unknown date)")), "message.eml");
        assert_eq!(eml_name("..", None), "message.eml");
        let long = "x".repeat(300);
        assert_eq!(eml_name(&long, None).len(), MAX_NAME_BYTES + ".eml".len());
    }

    /// A CJK or emoji subject is three or four bytes a character: the cut is
    /// by bytes, on a char boundary, so the name fits a file system's 255 and
    /// never splits a character.
    #[test]
    fn a_long_cjk_or_emoji_subject_is_cut_by_bytes_on_a_char_boundary() {
        let date = Some("Wed, 21 Oct 2026 09:12:00 +0200");
        for subject in ["会議の議事録".repeat(40), "📬🎉".repeat(80)] {
            let name = eml_name(&subject, date);
            let stem = name
                .strip_prefix("2026-10-21_")
                .and_then(|n| n.strip_suffix(".eml"))
                .expect("the day and the extension frame the stem");
            assert!(stem.len() <= MAX_NAME_BYTES, "{} bytes", stem.len());
            assert!(stem.len() > MAX_NAME_BYTES - 4, "{} bytes", stem.len());
            assert!(subject.starts_with(stem));
            assert!(name.len() <= 255);
        }
    }

    /// A copy's mark round-trips its hashes; only the last comment of the
    /// part counts, and a mark embedded above it, as a planted one in a
    /// quoted original is, is never read (#0143).
    #[test]
    fn a_copys_mark_is_only_the_last_comment() {
        let file = "a".repeat(64);
        let src = "b".repeat(64);
        let mark = draft_copy_comment(&file, Some(&src));
        let html = format!("<html><body><p>x</p></body></html>\n{mark}\n");
        let read = draft_copy_mark(&html).expect("a mark");
        assert_eq!(
            (read.file_hash, read.source_hash),
            (file.clone(), Some(src))
        );
        let inside = format!(
            "<html><body><p>x</p>{}</body></html>",
            draft_copy_comment(&file, None)
        );
        assert_eq!(draft_copy_mark(&inside).unwrap().source_hash, None);

        assert_eq!(draft_copy_mark("<p>x</p>"), None);
        let planted = format!("<blockquote>{mark}</blockquote><p>my reply</p>");
        assert_eq!(draft_copy_mark(&planted), None, "text after it");
        let below = format!("{mark}<!-- mp:quote --></div>");
        assert_eq!(draft_copy_mark(&below), None, "another comment after it");
        assert_eq!(draft_copy_mark("<!-- mp:copy v2 file=zz -->"), None);
    }

    /// Embedded HTML loses every carrier comment it held, and keeps the rest.
    #[test]
    fn embedded_html_loses_its_carrier_comments() {
        let html =
            "<p>mp:copy is text</p><!-- mp:copy v2 file=00 --><!--mp:source v1 QQ== --><!-- x -->";
        let out = neutralize_draft_marks(html);
        assert!(out.starts_with("<p>mp:copy is text</p>"), "{out}");
        assert!(
            !out.contains("<!-- mp:copy") && !out.contains("mp:source"),
            "{out}"
        );
        assert!(out.ends_with("<!-- x -->"));
    }

    /// The draft's own text ends at the first quote wrapper: mp's marker,
    /// Apple Mail's cited block quote, Outlook's reply header or its
    /// append-on-send block.
    #[test]
    fn the_reply_boundary_is_the_first_quote_wrapper() {
        assert_eq!(draft_reply_boundary("<p>hi</p>"), None);
        for html in [
            "<p>hi</p><!-- mp:quote --><p>q</p>",
            "<p>hi</p><blockquote type=\"cite\"><p>q</p></blockquote>",
            "<p>hi</p><div id=\"divRplyFwdMsg\" dir=\"ltr\">From</div>",
            "<p>hi</p><div class=x id=appendonsend></div>",
            "<p>hi</p><div id=\"mail-editor-reference-message-container\"><div>From</div></div>",
            "<p>hi</p><div style=\"border:none;border-top:solid #E1E1E1 1.0pt;padding:3.0pt 0cm 0cm 0cm\">\
             <p class=MsoNormal><b>From:</b> Robin<br><b>Sent:</b> Monday</p></div><p>q</p>",
            "<p>hi</p><div style=\"padding: 3pt 0in 0in; border-width: 1pt medium medium; \
             border-style: solid none none;\"><div><b>Von:</b> Robin<br><b>Gesendet:</b> \
             Montag</div></div>",
        ] {
            assert_eq!(draft_reply_boundary(html), Some(9), "{html}");
        }
        // A bordered block that is no quoted header is the draft's own text.
        assert_eq!(
            draft_reply_boundary(
                "<p>hi</p><div style=\"border-top:solid #ccc 1pt\"><p>Termine: Montag</p></div>"
            ),
            None
        );
    }

    /// A foreign edit's HTML becomes the Markdown a draft has: emphasis,
    /// links and `- ` lists kept, `<style>` skipped, Word's fake bullets
    /// turned into items, trailing non-breaking spaces trimmed, and nothing
    /// below the quote boundary.
    #[test]
    fn a_foreign_drafts_html_converts_to_draft_markdown() {
        let html = "<html><head><style>p { color: red }</style></head><body>\
            <p>Hallo <b>Robin</b>,&nbsp;</p>\
            <p class=MsoListParagraph>·&nbsp;&nbsp;erstens</p>\
            <ul><li>zwei</li></ul>\
            <p><a href=\"https://example.com\">Link</a></p>\
            <div id=\"divRplyFwdMsg\">From: Robin</div><p>alter Text</p></body></html>";
        let md = draft_html_to_markdown(html);
        assert!(md.starts_with("Hallo **Robin**,"), "{md}");
        assert!(md.contains("- erstens"), "{md}");
        assert!(md.contains("- zwei"), "{md}");
        assert!(md.contains("[Link](https://example.com)"), "{md}");
        assert!(!md.contains("color"), "{md}");
        assert!(!md.contains("alter Text"), "{md}");
        assert!(
            md.lines()
                .all(|l| !l.ends_with('\u{a0}') && !l.ends_with(' ')),
            "{md:?}"
        );
    }
}
