//! HTML sanitising and conversion for message bodies.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

thread_local! {
    static CLEAN_CALLS: Cell<usize> = const { Cell::new(0) };
    static FILTER_DROPPED_REMOTE: Cell<bool> = const { Cell::new(false) };
}

fn reset_remote_drop() {
    FILTER_DROPPED_REMOTE.with(|flag| flag.set(false));
}

struct RemoteDropGuard;

impl RemoteDropGuard {
    fn begin() -> Self {
        reset_remote_drop();
        Self
    }

    fn dropped(&self) -> bool {
        FILTER_DROPPED_REMOTE.with(Cell::get)
    }
}

impl Drop for RemoteDropGuard {
    fn drop(&mut self) {
        reset_remote_drop();
    }
}

fn clean_html(builder: &ammonia::Builder<'_>, html: &str) -> String {
    CLEAN_CALLS.with(|calls| calls.set(calls.get() + 1));
    builder.clean(html).to_string()
}

/// Runs `f` and returns its result alongside the number of ammonia clean passes
/// performed on the current thread.
#[doc(hidden)]
pub fn count_cleans_on_thread<R>(f: impl FnOnce() -> R) -> (R, usize) {
    let before = CLEAN_CALLS.with(Cell::get);
    let result = f();
    let after = CLEAN_CALLS.with(Cell::get);
    (result, after - before)
}

/// Sanitised HTML plus whether remote content was removed.
pub struct Sanitised {
    /// Safe HTML.
    pub html: String,
    /// True when a remote resource reference was dropped.
    pub had_remote: bool,
}

/// Rendered mail Markdown plus whether remote content was removed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenderedMail {
    /// Escaped CommonMark/GFM Markdown (with Posto surface/block markers in rich mode).
    pub markdown: String,
    /// True when a remote resource reference was dropped.
    pub had_remote: bool,
}

const TAGS: &[&str] = &[
    "img",
    "table",
    "tr",
    "td",
    "th",
    "thead",
    "tbody",
    "a",
    "p",
    "br",
    "div",
    "span",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "ul",
    "ol",
    "li",
    "blockquote",
    "pre",
    "code",
    "em",
    "strong",
    "b",
    "i",
    "u",
    "hr",
    "font",
    "center",
    "del",
    "s",
    "input",
    "small",
    "footer",
    "section",
    "article",
    "header",
    "main",
    "address",
];

const GENERIC_ATTRIBUTES: &[&str] = &[
    "style",
    "class",
    "width",
    "height",
    "align",
    "valign",
    "bgcolor",
    "color",
    "border",
    "cellpadding",
    "cellspacing",
    "colspan",
    "rowspan",
    "title",
    "alt",
    "dir",
    "role",
    "hidden",
];

/// Attributes that load a resource when the browser renders them.
const RESOURCE_ATTRIBUTES: &[&str] = &["src", "srcset", "background", "poster"];

/// Generic attributes kept in Reader Mode.
const READER_ATTRIBUTES: &[&str] = &["colspan", "rowspan", "title", "alt", "dir"];

static SANITIZE_ALLOW_REMOTE: OnceLock<ammonia::Builder<'static>> = OnceLock::new();
static SANITIZE_BLOCK_REMOTE: OnceLock<ammonia::Builder<'static>> = OnceLock::new();
static READER_ALLOW_REMOTE: OnceLock<ammonia::Builder<'static>> = OnceLock::new();
static READER_BLOCK_REMOTE: OnceLock<ammonia::Builder<'static>> = OnceLock::new();

fn base_builder(
    tags: HashSet<&'static str>,
    generic_attributes: HashSet<&'static str>,
) -> ammonia::Builder<'static> {
    let mut builder = ammonia::Builder::default();
    builder
        .tags(tags)
        .clean_content_tags(["script", "style"].into_iter().collect())
        .generic_attributes(generic_attributes)
        .tag_attributes(HashMap::from([
            ("a", HashSet::from(["href"])),
            ("img", HashSet::from(["src"])),
            // Task-list checkboxes only; `type` is limited to "checkbox" below.
            ("input", HashSet::from(["checked", "disabled"])),
        ]))
        .tag_attribute_values(HashMap::from([(
            "input",
            HashMap::from([("type", HashSet::from(["checkbox"]))]),
        )]))
        .set_tag_attribute_value("input", "disabled", "")
        .url_schemes(
            ["http", "https", "mailto", "cid", "data"]
                .into_iter()
                .collect(),
        )
        .link_rel(Some("noopener noreferrer"));
    builder
}

fn sanitize_builder(allow_remote: bool) -> &'static ammonia::Builder<'static> {
    if allow_remote {
        SANITIZE_ALLOW_REMOTE.get_or_init(|| {
            base_builder(
                TAGS.iter().copied().collect(),
                GENERIC_ATTRIBUTES.iter().copied().collect(),
            )
        })
    } else {
        SANITIZE_BLOCK_REMOTE.get_or_init(|| {
            let mut builder = base_builder(
                TAGS.iter().copied().collect(),
                GENERIC_ATTRIBUTES.iter().copied().collect(),
            );
            builder.attribute_filter(|_element, attribute, value| {
                if RESOURCE_ATTRIBUTES.contains(&attribute) {
                    if is_local_resource(value) {
                        return Some(value.into());
                    }
                    FILTER_DROPPED_REMOTE.with(|flag| flag.set(true));
                    return None;
                }
                if attribute == "style" {
                    let (kept, dropped) = strip_style_urls(value);
                    if dropped {
                        FILTER_DROPPED_REMOTE.with(|flag| flag.set(true));
                    }
                    return (!kept.is_empty()).then(|| kept.into());
                }
                Some(value.into())
            });
            builder
        })
    }
}

fn reader_builder(allow_remote: bool) -> &'static ammonia::Builder<'static> {
    let reader_tags = || {
        TAGS.iter()
            .copied()
            .filter(|t| !matches!(*t, "font" | "center"))
            .collect()
    };
    let reader_attrs = || READER_ATTRIBUTES.iter().copied().collect();

    if allow_remote {
        READER_ALLOW_REMOTE.get_or_init(|| base_builder(reader_tags(), reader_attrs()))
    } else {
        READER_BLOCK_REMOTE.get_or_init(|| {
            let mut builder = base_builder(reader_tags(), reader_attrs());
            builder.attribute_filter(|_element, attribute, value| {
                if RESOURCE_ATTRIBUTES.contains(&attribute) {
                    if is_local_resource(value) {
                        return Some(value.into());
                    }
                    FILTER_DROPPED_REMOTE.with(|flag| flag.set(true));
                    return None;
                }
                Some(value.into())
            });
            builder
        })
    }
}

/// Shared single-pass ammonia sanitiser for [`sanitize`] and [`reader`].
fn clean_with(builder: &ammonia::Builder<'static>, html: &str, allow_remote: bool) -> Sanitised {
    if allow_remote {
        // `attribute_filter` cannot add attributes, so add the target afterwards.
        // Text can't contain a literal "<a " (it is escaped), so this only hits tags.
        let html = clean_html(builder, html).replace("<a ", "<a target=\"_top\" ");
        return Sanitised {
            html,
            had_remote: false,
        };
    }

    // Ammonia drops disallowed attributes and schemes before the filter below
    // runs, so look for resource references in the raw input first.
    let pre_detected = has_remote_resource(html);
    let guard = RemoteDropGuard::begin();
    // `attribute_filter` cannot add attributes, so add the target afterwards.
    // Text can't contain a literal "<a " (it is escaped), so this only hits tags.
    let html = clean_html(builder, html).replace("<a ", "<a target=\"_top\" ");
    let had_remote = pre_detected || guard.dropped();

    Sanitised { html, had_remote }
}

/// Removes active content, event handlers and (unless `allow_remote`)
/// remote resources from `html`. Links open in a new window. `del`, `s` and
/// inert (always `disabled`) checkbox `input`s survive so GFM strikethrough
/// and task lists render.
pub fn sanitize(html: &str, allow_remote: bool) -> Sanitised {
    clean_with(sanitize_builder(allow_remote), html, allow_remote)
}

/// Reader-mode variant: single-pass sanitisation that strips active content,
/// remote resources (unless `allow_remote`), and the sender's presentation
/// (inline styles, classes, colours, sizes, alignment, `font`/`center`) so
/// the viewer's own stylesheet governs typography while the document
/// structure (headings, lists, tables, links, images) survives intact.
pub fn reader(html: &str, allow_remote: bool) -> Sanitised {
    clean_with(reader_builder(allow_remote), html, allow_remote)
}

/// Sanitises `html` in one pass and renders it as structured Markdown for normal mail view.
pub fn render_mail(html: &str, allow_remote: bool) -> RenderedMail {
    render_with_mode(html, allow_remote, crate::mail_doc::MailRenderMode::Rich)
}

/// Sanitises `html` in one pass and renders it as flat Markdown for Reader Mode.
pub fn render_reader(html: &str, allow_remote: bool) -> RenderedMail {
    render_with_mode(html, allow_remote, crate::mail_doc::MailRenderMode::Reader)
}

fn render_with_mode(
    html: &str,
    allow_remote: bool,
    mode: crate::mail_doc::MailRenderMode,
) -> RenderedMail {
    let sanitised = sanitize(html, allow_remote);
    let prepared = preserve_pre_leading_newlines(&sanitised.html);
    let markdown = crate::mail_doc::to_markdown(&prepared, mode);
    RenderedMail {
        markdown,
        had_remote: sanitised.had_remote,
    }
}

/// Preserves any leading newline inside `<pre>` that survived ammonia's
/// first HTML5 parse so the second `html5ever` parse in `mail_doc` does not
/// consume it a second time.
fn preserve_pre_leading_newlines(html: &str) -> String {
    let bytes = html.as_bytes();
    if !bytes.contains(&b'<') {
        return html.to_string();
    }

    let mut out = String::with_capacity(html.len() + 8);
    let mut i = 0;

    while i < bytes.len() {
        let Some(rel_lt) = html[i..].find('<') else {
            out.push_str(&html[i..]);
            break;
        };
        let lt = i + rel_lt;
        out.push_str(&html[i..lt]);

        let rest = &bytes[lt..];
        let is_pre_open = rest.len() >= 5
            && rest[1..4].eq_ignore_ascii_case(b"pre")
            && (rest[4] == b'>' || rest[4].is_ascii_whitespace());

        if !is_pre_open {
            out.push('<');
            i = lt + 1;
            continue;
        }

        // Scan to the closing `>` of the `<pre ...>` open tag, respecting quotes.
        let mut j = lt + 4;
        let mut quote: Option<u8> = None;
        while j < bytes.len() {
            let b = bytes[j];
            if let Some(q) = quote {
                if b == q {
                    quote = None;
                }
            } else if b == b'"' || b == b'\'' {
                quote = Some(b);
            } else if b == b'>' {
                j += 1;
                break;
            }
            j += 1;
        }

        out.push_str(&html[lt..j]);
        if j < bytes.len() && bytes[j] == b'\n' {
            out.push('\n');
        }
        i = j;
    }

    out
}

/// True when a tag in `html` has a resource attribute whose value is not
/// `cid:` or `data:image/`.
///
/// Detection only: the sanitiser output never depends on this. It is a
/// tolerant scan that follows the HTML tag syntax (case-insensitive names,
/// `/` between attributes, quoted or bare values) and does not special-case
/// comments or raw-text elements, so it may flag more than ammonia drops,
/// never less for markup ammonia would parse as a tag.
fn has_remote_resource(html: &str) -> bool {
    let mut rest = html;

    while let Some(open) = rest.find('<') {
        rest = &rest[open + 1..];

        if !rest.starts_with(|c: char| c.is_ascii_alphabetic()) {
            continue;
        }

        let name_end = rest
            .find(|c: char| c.is_ascii_whitespace() || c == '/' || c == '>')
            .unwrap_or(rest.len());

        rest = &rest[name_end..];

        loop {
            rest = rest.trim_start_matches(|c: char| c.is_ascii_whitespace() || c == '/');

            if rest.is_empty() || rest.starts_with('>') {
                break;
            }

            // The first character is always part of the name, even `=`; step
            // over all of its bytes so the slice stays on a char boundary.
            let first = rest.chars().next().map_or(0, char::len_utf8);
            let name_end = rest[first..]
                .find(|c: char| c.is_ascii_whitespace() || matches!(c, '=' | '/' | '>'))
                .map_or(rest.len(), |i| i + first);
            let name = rest[..name_end].to_ascii_lowercase();

            rest = rest[name_end..].trim_start_matches(|c: char| c.is_ascii_whitespace());

            let mut value = "";

            if let Some(after) = rest.strip_prefix('=') {
                let after = after.trim_start_matches(|c: char| c.is_ascii_whitespace());
                let (v, tail) = match after.chars().next() {
                    Some(q @ ('"' | '\'')) => {
                        let body = &after[1..];

                        body.find(q)
                            .map_or((body, ""), |i| (&body[..i], &body[i + 1..]))
                    }
                    _ => {
                        let end = after
                            .find(|c: char| c.is_ascii_whitespace() || c == '>')
                            .unwrap_or(after.len());

                        (&after[..end], &after[end..])
                    }
                };

                value = v;
                rest = tail;
            }

            if RESOURCE_ATTRIBUTES.contains(&name.as_str())
                && !is_local_resource(&decode_char_refs(value))
            {
                return true;
            }

            if name == "style" && strip_style_urls(&decode_char_refs(value)).1 {
                return true;
            }
        }
    }

    false
}

/// Decodes the character references that can spell a `cid:` or
/// `data:image/` prefix: numeric ones (`&#105;`, `&#x69;`) and `&colon;`,
/// `&sol;`, `&Tab;`, `&NewLine;`, `&amp;`. Anything else stays as written,
/// which can only make the value look remote.
fn decode_char_refs(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut rest = value;

    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp..];

        let (decoded, len) = decode_char_ref(rest).unwrap_or(('&', 1));

        out.push(decoded);
        rest = &rest[len..];
    }

    out.push_str(rest);

    out
}

/// Decodes the reference at the start of `s` (which begins with `&`) and
/// returns the character and the byte length consumed.
fn decode_char_ref(s: &str) -> Option<(char, usize)> {
    const NAMED: &[(&str, char)] = &[
        ("&colon;", ':'),
        ("&sol;", '/'),
        ("&Tab;", '\t'),
        ("&NewLine;", '\n'),
        ("&amp;", '&'),
    ];

    if let Some(&(name, c)) = NAMED.iter().find(|(name, _)| s.starts_with(name)) {
        return Some((c, name.len()));
    }

    let num = s.strip_prefix("&#")?;
    let (radix, digits) = match num.strip_prefix(['x', 'X']) {
        Some(hex) => (16, hex),
        None => (10, num),
    };
    let count = digits
        .find(|c: char| !c.is_digit(radix))
        .unwrap_or(digits.len());
    let c = char::from_u32(u32::from_str_radix(&digits[..count], radix).ok()?)?;
    let prefix = s.len() - digits.len();
    let semi = usize::from(digits[count..].starts_with(';'));

    Some((c, prefix + count + semi))
}

/// True for the only resource values allowed without `allow_remote`.
fn is_local_resource(value: &str) -> bool {
    let lower = value.trim().to_ascii_lowercase();

    lower.starts_with("cid:") || lower.starts_with("data:image/")
}

/// Drops every CSS declaration that could load a resource. Escapes and
/// comments are dropped too since they can hide a `url(`.
fn strip_style_urls(style: &str) -> (String, bool) {
    let mut dropped = false;
    let kept: Vec<&str> = style
        .split(';')
        .filter(|decl| {
            let lower = decl.to_ascii_lowercase();
            let remote = ["url", "image-set", "\\", "/*"]
                .iter()
                .any(|needle| lower.contains(needle));
            dropped |= remote;
            !remote
        })
        .collect();
    (kept.join(";"), dropped)
}

/// Renders HTML as plain text wrapped at 78 columns.
pub fn to_text(html: &str) -> String {
    match html2text::from_read(html.as_bytes(), 78) {
        Ok(text) => text,
        Err(_) => strip_tags(html),
    }
}

fn strip_tags(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out
}

/// Escapes `&`, `<`, `>`, `"` and `'` for HTML text and attribute values.
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reader_strips_presentation_keeps_structure() {
        let src = r##"<table style="width:600px" bgcolor="#fff" cellpadding="4"><tr><td align="left" style="color:red"><font color="blue">Electricity</font></td><td colspan="2">$18</td></tr></table><center><h3 class="x">Hi</h3></center><script>x()</script>"##;
        let out = reader(src, false).html;
        assert!(
            out.contains("<table><tbody><tr><td>Electricity</td><td colspan=\"2\">$18</td></tr></tbody></table>"),
            "{out}"
        );
        assert!(out.contains("<h3>Hi</h3>"), "{out}");
        assert!(
            !out.contains("style=")
                && !out.contains("bgcolor")
                && !out.contains("<font")
                && !out.contains("<script"),
            "{out}"
        );
        let img = reader(r#"<img src="https://x/y.png" width="1">"#, false);
        assert!(img.had_remote && !img.html.contains("src="), "{}", img.html);
    }

    #[test]
    fn sanitize_strips_script_and_handlers() {
        let out = sanitize(
            r#"<p onclick="evil()">Hello</p><script>alert(1)</script><a href="javascript:evil()">link</a>"#,
            false,
        )
        .html;
        assert!(out.contains("Hello"));
        assert!(out.contains("link"));
        assert!(!out.contains("script"));
        assert!(!out.contains("alert"));
        assert!(!out.contains("onclick"));
        assert!(!out.contains("javascript"));
    }

    #[test]
    fn sanitize_blocks_remote_images_by_default() {
        for src in ["https://x/y.png", "//x/y.png", "HTTP://x/y.png"] {
            let s = sanitize(&format!(r#"<img src="{src}">"#), false);
            assert!(!s.html.contains("src"), "{src} kept: {}", s.html);
            assert!(s.had_remote, "{src} not flagged");
        }

        for src in ["cid:abc", "data:image/png;base64,AA=="] {
            let s = sanitize(&format!(r#"<img src="{src}">"#), false);
            assert!(s.html.contains(src), "{src} dropped: {}", s.html);
            assert!(!s.had_remote);
        }

        let s = sanitize(r#"<img src="https://x/y.png">"#, true);
        assert!(s.html.contains("https://x/y.png"));
        assert!(!s.had_remote);
    }

    #[test]
    fn sanitize_strips_remote_css_url() {
        let s = sanitize(
            r#"<p style="background:url(https://x/a.png);color:red">a</p>"#,
            false,
        );
        assert!(s.html.contains("color:red"), "{}", s.html);
        assert!(!s.html.contains("url"), "{}", s.html);
        assert!(s.had_remote);

        for style in [
            "background: URL ( //x/a.png )",
            "background:u\\72 l(https://x/a.png)",
        ] {
            let s = sanitize(&format!(r#"<p style="{style}">a</p>"#), false);
            assert!(!s.html.contains("background"), "{style}: {}", s.html);
            assert!(s.had_remote);
        }
    }

    #[test]
    fn sanitize_flags_resources_ammonia_drops_first() {
        for html in [
            r#"<img srcset="https://example.com/pixel 1x">"#,
            r#"<img src="ftp://example.com/pixel">"#,
            r#"<td background="https://example.com/b.png">x</td>"#,
            r#"<img poster="//example.com/p.png">"#,
            "<IMG SRC=//example.com/y.png>",
            r#"<img/alt="a"/src='http://example.com/y.png'>"#,
            r#"<img src=" ">"#,
        ] {
            let s = sanitize(html, false);
            assert!(s.had_remote, "{html} not flagged: {}", s.html);
            for attr in ["src", "srcset", "background", "poster"] {
                assert!(!s.html.contains(attr), "{html} kept {attr}: {}", s.html);
            }
            assert!(
                !sanitize(html, true).had_remote,
                "{html} flagged when allowed"
            );
        }

        for html in [
            r#"<img src="cid:abc" alt="x">"#,
            r#"<img src=" DATA:image/png;base64,AA==">"#,
            r#"<p title="src=http://example.com">text</p>"#,
            "<p>&lt;img src=\"http://example.com/y.png\"&gt;</p>",
            "<p>a < b and src=http://example.com</p>",
        ] {
            let s = sanitize(html, false);
            assert!(!s.had_remote, "{html} flagged: {}", s.html);
        }
    }

    #[test]
    fn sanitize_keeps_encoded_local_resources() {
        for src in [
            "c&#105;d:abc",
            "&#x63;id:abc",
            "cid&colon;abc",
            "data&#58;image/png;base64,AA==",
            "&#100;ata&colon;image&sol;png;base64,AA==",
        ] {
            let s = sanitize(&format!(r#"<img src="{src}">"#), false);
            assert!(s.html.contains("src="), "{src} dropped: {}", s.html);
            assert!(!s.had_remote, "{src} flagged: {}", s.html);
        }

        for src in ["h&#116;tps://x/y.png", "&#x68;ttp&colon;&sol;&sol;x/y.png"] {
            let s = sanitize(&format!(r#"<img src="{src}">"#), false);
            assert!(!s.html.contains("src"), "{src} kept: {}", s.html);
            assert!(s.had_remote, "{src} not flagged");
        }
    }

    #[test]
    fn sanitize_survives_unicode_markup() {
        for html in [
            "<p é=x>hello</p>",
            "<p\u{a0}src=x>hello</p>",
            "<p \u{a0}é=\"ü\" title=ü>hello</p>",
            "<p 💥=1 💥>hello</p>",
            "<p =é>hello</p>",
            "<p é",
            "<p é=",
            "<p é='",
            "<p title=é",
            "<é src=http://x/y.png>hello",
            "<💥>hello</💥>",
            "é<",
            "<é",
            "<",
        ] {
            let s = sanitize(html, false);
            assert!(!s.had_remote, "{html:?} flagged: {}", s.html);
            assert!(
                !s.html.contains('<') || s.html.contains("hello"),
                "{html:?}: {}",
                s.html
            );
        }

        let s = sanitize("<p é=x>hello</p>", false);
        assert_eq!(s.html, "<p>hello</p>");

        // A non-ASCII attribute name does not hide a following remote image.
        for html in [
            "<img é=1 src=http://x/y.png>",
            "<img\u{a0}é=1 src='http://x/y.png'>",
            "<img 💥 src=\"http://x/y.png\">",
            "<p é=\"ü\"><img src=http://x/y.png>",
        ] {
            let s = sanitize(html, false);
            assert!(s.had_remote, "{html:?} not flagged: {}", s.html);
            assert!(!s.html.contains("src"), "{html:?} kept src: {}", s.html);
        }
    }

    #[test]
    fn sanitize_keeps_inert_checkboxes_and_strikethrough() {
        let s = sanitize(
            r#"<del>a</del><s>b</s><input type="checkbox" checked name="n" onclick="x()"><input type="text" value="v">"#,
            false,
        );
        assert!(s.html.contains("<del>a</del>"), "{}", s.html);
        assert!(s.html.contains("<s>b</s>"), "{}", s.html);
        assert!(s.html.contains(r#"type="checkbox""#), "{}", s.html);
        assert!(s.html.contains("checked"), "{}", s.html);
        assert!(!s.html.contains("name="), "{}", s.html);
        assert!(!s.html.contains("onclick"), "{}", s.html);
        assert!(!s.html.contains("value="), "{}", s.html);
        assert!(!s.html.contains(r#"type="text""#), "{}", s.html);
        assert_eq!(s.html.matches("disabled").count(), 2, "{}", s.html);
    }

    #[test]
    fn links_target_the_top_frame() {
        let out = sanitize(r#"<a href="https://example.com">x</a>"#, false).html;
        assert!(out.contains(r#"target="_top""#), "{out}");
        assert!(out.contains(r#"rel="noopener noreferrer""#), "{out}");
    }

    #[test]
    fn to_text_and_escape() {
        let text = to_text("<p>Hi<br>there</p>");
        let lines: Vec<&str> = text.lines().map(str::trim).collect();
        assert!(lines.contains(&"Hi"), "{text:?}");
        assert!(lines.contains(&"there"), "{text:?}");
        assert_eq!(escape("<a&b>"), "&lt;a&amp;b&gt;");
        assert_eq!(escape(r#""it's""#), "&quot;it&#39;s&quot;");
    }

    #[test]
    fn reader_single_pass_detects_remote_css_and_strips_presentation() {
        let input = r#"<font style="background:url(https://x/a.png)">Hi</font><center style="color:red"><p style="color:blue"><a href="https://x">go</a><input type="checkbox" checked onclick="bad()"></p></center>"#;
        let (res, cleans) = count_cleans_on_thread(|| reader(input, false));

        assert_eq!(cleans, 1, "reader must perform a single ammonia clean pass");
        assert!(
            res.had_remote,
            "remote CSS on dropped <font> tag must set had_remote"
        );
        assert!(
            !res.html.contains("<font")
                && !res.html.contains("<center")
                && !res.html.contains("style=")
                && !res.html.contains("onclick"),
            "{}",
            res.html
        );
        assert!(
            res.html.contains(r#"target="_top""#) && res.html.contains("disabled"),
            "{}",
            res.html
        );

        let center_remote = reader(
            r#"<center style="background:url(https://x/b.png)">x</center>"#,
            false,
        );
        assert!(center_remote.had_remote);

        let para_remote = reader(r#"<p style="background:url(https://x/c.png)">x</p>"#, false);
        assert!(para_remote.had_remote);

        let font_local = reader(r#"<font style="color:red">x</font>"#, false);
        assert!(!font_local.had_remote);

        let allowed = reader(
            r#"<font style="background:url(https://x/a.png)">Hi</font>"#,
            true,
        );
        assert!(!allowed.had_remote);

        // Numeric character-reference CSS on dropped presentation tags.
        let encoded_font = r#"<font style="background:&#117;rl(https://x/a.png)">Hi</font>"#;
        let encoded_center = r#"<center style="background:&#x75;rl(https://x/b.png)">Hi</center>"#;
        for html in [encoded_font, encoded_center] {
            let blocked = reader(html, false);
            assert!(
                blocked.had_remote,
                "encoded remote CSS {html:?} must set had_remote when blocked"
            );
            assert!(
                !blocked.html.contains("<font")
                    && !blocked.html.contains("<center")
                    && !blocked.html.contains("style="),
                "{}",
                blocked.html
            );
            let allowed = reader(html, true);
            assert!(
                !allowed.had_remote,
                "encoded remote CSS {html:?} must not set had_remote when allowed"
            );
        }

        assert!(!reader("", false).had_remote);
        assert!(!reader("   ", false).had_remote);
    }

    #[test]
    fn render_mail_single_pass_and_had_remote_contract() {
        let remote_img = r#"<p>Hi</p><img src="https://x.example/pic.png" width="400">"#;
        let (res, cleans) = count_cleans_on_thread(|| render_mail(remote_img, false));
        assert_eq!(cleans, 1, "render_mail must run a single ammonia pass");
        assert!(res.had_remote);
        assert_eq!(res.markdown, "Hi");

        let (reader_res, reader_cleans) =
            count_cleans_on_thread(|| render_reader(remote_img, false));
        assert_eq!(
            reader_cleans, 1,
            "render_reader must run a single ammonia pass"
        );
        assert!(reader_res.had_remote);
        assert_eq!(reader_res.markdown, "Hi");

        // Hidden-only remote image, tracking-only remote image, and remote CSS url(...)
        // all report had_remote == true when blocked and false when allowed.
        for snippet in [
            r#"<div style="display:none"><img src="https://x.example/h.png" width="400"></div><p>Body</p>"#,
            r#"<img src="https://x.example/t.gif" width="1" height="1"><p>Body</p>"#,
            r#"<p style="background:url(https://x.example/bg.png)">Body</p>"#,
        ] {
            let blocked = render_mail(snippet, false);
            assert!(blocked.had_remote, "{snippet} must set had_remote");
            assert_eq!(blocked.markdown, "Body");

            let allowed = render_mail(snippet, true);
            assert!(
                !allowed.had_remote,
                "{snippet} must clear had_remote when allowed"
            );
        }

        // Local rejected data:image/svg+xml sets had_remote == false and drops the image.
        let svg = r#"<p>Safe</p><img src="data:image/svg+xml;base64,PHN2Zy8+" width="400">"#;
        let svg_res = render_mail(svg, false);
        assert!(!svg_res.had_remote);
        assert_eq!(svg_res.markdown, "Safe");
    }

    #[test]
    fn render_mail_three_input_contract_and_reader_parity() {
        assert_eq!(
            render_mail("", false),
            RenderedMail {
                markdown: String::new(),
                had_remote: false,
            }
        );
        assert_eq!(
            render_reader("", false),
            RenderedMail {
                markdown: String::new(),
                had_remote: false,
            }
        );
        assert_eq!(
            render_mail("   \n\t  ", false),
            RenderedMail {
                markdown: String::new(),
                had_remote: false,
            }
        );
        assert_eq!(
            render_reader("   \n\t  ", false),
            RenderedMail {
                markdown: String::new(),
                had_remote: false,
            }
        );
        assert_eq!(
            render_mail("<p>Hello</p><p>Hello</p>", false).markdown,
            "Hello\n\nHello"
        );
        assert_eq!(
            render_reader("<p>Hello</p><p>Hello</p>", false).markdown,
            "Hello\n\nHello"
        );
        assert_eq!(render_mail("<hr>", false).markdown, "");
        assert_eq!(render_mail("<hr><hr>", false).markdown, "");
        assert_eq!(
            render_mail("<p>A</p><hr><hr><p>B</p>", false).markdown,
            "A\n\n---\n\nB"
        );
    }

    #[test]
    fn cached_sanitizer_matches_remote_and_reader_modes() {
        let rich = concat!(
            r#"<script>alert(1)</script>"#,
            r#"<font color="red">hi</font>"#,
            r#"<img src="https://x.test/p.png">"#,
            r#"<div style="color:blue;background:url(https://x.test/bg.png)">x</div>"#,
            r#"<a href="https://ok.test">link</a>"#,
            r#"<input type="checkbox" checked>"#,
        );
        let local_only = r#"<p>Clean local text</p><img src="cid:local-img">"#;

        let ((s_block, s_allow, r_block, r_allow, s_clean, r_clean), cleans) =
            count_cleans_on_thread(|| {
                let s_block = sanitize(rich, false);
                let s_clean = sanitize(local_only, false);
                let s_allow = sanitize(rich, true);
                let r_block = reader(rich, false);
                let r_clean = reader(local_only, false);
                let r_allow = reader(rich, true);
                (s_block, s_allow, r_block, r_allow, s_clean, r_clean)
            });

        assert_eq!(cleans, 6, "exact ammonia clean pass count");

        for out in [&s_block, &s_allow, &r_block, &r_allow] {
            assert!(!out.html.contains("<script"), "{}", out.html);
            assert!(!out.html.contains("alert(1)"), "{}", out.html);
            assert!(out.html.contains(r#"<a target="_top" "#), "{}", out.html);
            assert!(out.html.contains(r#"type="checkbox""#), "{}", out.html);
            assert!(out.html.contains("disabled"), "{}", out.html);
        }

        // sanitize retains <font> and style=, stripping remote url(...) when allow_remote=false.
        assert!(s_block.html.contains("<font"), "{}", s_block.html);
        assert!(
            s_block.html.contains("style=\"color:blue\""),
            "{}",
            s_block.html
        );
        assert!(!s_block.html.contains("url("), "{}", s_block.html);
        assert!(
            !s_block.html.contains("https://x.test/p.png"),
            "{}",
            s_block.html
        );
        assert!(s_block.had_remote);

        assert!(s_allow.html.contains("<font"), "{}", s_allow.html);
        assert!(s_allow.html.contains("style="), "{}", s_allow.html);
        assert!(
            s_allow.html.contains("https://x.test/p.png"),
            "{}",
            s_allow.html
        );
        assert!(!s_allow.had_remote);

        // reader strips <font> and style= in both modes.
        assert!(!r_block.html.contains("<font"), "{}", r_block.html);
        assert!(!r_block.html.contains("style="), "{}", r_block.html);
        assert!(
            !r_block.html.contains("https://x.test/p.png"),
            "{}",
            r_block.html
        );
        assert!(r_block.had_remote);

        assert!(!r_allow.html.contains("<font"), "{}", r_allow.html);
        assert!(!r_allow.html.contains("style="), "{}", r_allow.html);
        assert!(
            r_allow.html.contains("https://x.test/p.png"),
            "{}",
            r_allow.html
        );
        assert!(!r_allow.had_remote);

        // Subsequent remote-free calls must never inherit a leaked FILTER_DROPPED_REMOTE flag.
        assert!(!s_clean.had_remote, "remote flag leaked into sanitize");
        assert!(!r_clean.had_remote, "remote flag leaked into reader");

        // render_mail and render_reader produce Markdown with link and no script text.
        let mail_md = render_mail(rich, false);
        assert!(mail_md.had_remote);
        assert!(
            mail_md.markdown.contains("https://ok.test"),
            "{}",
            mail_md.markdown
        );
        assert!(
            !mail_md.markdown.contains("alert(1)"),
            "{}",
            mail_md.markdown
        );

        let reader_md = render_reader(rich, false);
        assert!(reader_md.had_remote);
        assert!(
            reader_md.markdown.contains("https://ok.test"),
            "{}",
            reader_md.markdown
        );
        assert!(
            !reader_md.markdown.contains("alert(1)"),
            "{}",
            reader_md.markdown
        );
    }
}
