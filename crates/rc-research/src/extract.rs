//! Text, title, anchor, license and link extraction for retrieved documents.
//!
//! Retrieved HTML is **untrusted data**. This module never executes, fetches,
//! evaluates or resolves anything it reads: it produces text, a title, anchors and
//! links, and it drops everything else. Scripts, styles, embedded frames and
//! comments are discarded before any text is taken, so a document cannot smuggle
//! instructions in a `<script>` that a later reader would mistake for content.
//!
//! The parser is a small explicit state machine over the byte stream rather than a
//! full HTML5 tree builder. That is a deliberate trade: it handles the shapes that
//! real documentation pages have (block structure, entities, attributes, headings,
//! `rel="license"`) and it is fully deterministic and cheap to test. Anything it
//! cannot understand becomes text, which is the safe failure direction — no markup
//! is ever interpreted as an instruction.

use crate::contracts::{Anchor, DocumentFormat, Link};

/// Elements whose content is never part of the document text.
const SKIPPED: [&str; 7] = [
    "script", "style", "template", "noscript", "iframe", "object", "svg",
];

/// Elements that start a new line, so paragraphs stay paragraphs.
const BLOCK: [&str; 26] = [
    "p",
    "div",
    "br",
    "li",
    "tr",
    "td",
    "th",
    "section",
    "article",
    "header",
    "footer",
    "main",
    "aside",
    "nav",
    "blockquote",
    "pre",
    "figure",
    "figcaption",
    "table",
    "ul",
    "ol",
    "dl",
    "dt",
    "dd",
    "hr",
    "form",
];

/// Headings, which become anchors.
const HEADINGS: [&str; 6] = ["h1", "h2", "h3", "h4", "h5", "h6"];

/// What extraction produced.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Extracted {
    /// Visible text with paragraphs preserved and runs of whitespace collapsed.
    pub text: String,
    pub title: Option<String>,
    /// Headings in document order.
    pub anchors: Vec<Anchor>,
    /// Links in document order.
    pub links: Vec<Link>,
    /// Publication date the document states, when it states one.
    pub published: Option<String>,
    /// License the document declares, when it declares one.
    pub license: Option<String>,
    /// True when the document embedded script or a frame that was discarded.
    pub had_active_content: bool,
}

impl Extracted {
    /// Keep at most `chars` characters of text, on a character boundary.
    fn truncate(mut self, chars: usize) -> Extracted {
        if self.text.chars().count() > chars {
            self.text = self.text.chars().take(chars).collect();
        }
        self
    }
}

/// Extract readable content from a document body.
pub fn extract(format: DocumentFormat, body: &str, base_url: &str) -> Extracted {
    match format {
        DocumentFormat::Html => extract_html(body, base_url),
        DocumentFormat::Markdown => extract_markdown(body, base_url),
        DocumentFormat::PlainText => Extracted {
            text: collapse_whitespace(body),
            ..Extracted::default()
        },
    }
}

/// Bound an extracted document to `chars`.
pub fn extract_bounded(
    format: DocumentFormat,
    body: &str,
    base_url: &str,
    chars: usize,
) -> Extracted {
    extract(format, body, base_url).truncate(chars)
}

// ---------------------------------------------------------------------- HTML

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Text,
    Skipped,
    Tag,
}

fn extract_html(html: &str, base_url: &str) -> Extracted {
    let bytes = html.as_bytes();
    let mut out = Extracted::default();
    let mut text = String::new();
    let mut mode = Mode::Text;
    let mut skip_until: Option<String> = None;
    let mut pending_link: Option<(String, String, Option<String>)> = None;
    let mut current_heading: Option<(String, String)> = None;
    let mut index = 0;
    while index < bytes.len() {
        match mode {
            Mode::Text => {
                if bytes[index] == b'<' {
                    mode = Mode::Tag;
                    continue;
                }
                let start = index;
                while index < bytes.len() && bytes[index] != b'<' {
                    index += 1;
                }
                let chunk = String::from_utf8_lossy(&bytes[start..index]);
                let decoded = decode_entities(&chunk);
                push_text(&mut text, &decoded);
                if let Some(link) = pending_link.as_mut() {
                    link.1.push_str(&decoded);
                }
                if let Some(heading) = current_heading.as_mut() {
                    heading.1.push_str(&decoded);
                }
            }
            Mode::Skipped => {
                // Look for the closing tag of the element being skipped.
                if bytes[index] == b'<'
                    && let Some(end) = html[index..].find('>')
                {
                    let candidate = html[index + 1..index + end].to_ascii_lowercase();
                    let name = candidate
                        .trim_start_matches('/')
                        .split(['>', ' ', '/'])
                        .next()
                        .unwrap_or_default();
                    let expected = skip_until.clone().unwrap_or_default();
                    if name == expected {
                        index += end + 1;
                        mode = Mode::Text;
                        skip_until = None;
                        continue;
                    }
                    index += end + 1;
                    continue;
                }
                index += 1;
            }
            Mode::Tag => {
                // `index` points at '<', so the character that decides the kind of
                // tag is the one after it.
                if bytes.get(index + 1) == Some(&b'!') {
                    // A comment or a doctype: skip to the closing '>'.
                    match html[index..].find('>') {
                        Some(end) => index += end + 1,
                        None => index = bytes.len(),
                    }
                    mode = Mode::Text;
                    continue;
                }
                if bytes.get(index + 1) == Some(&b'/') {
                    // Closing tag: flush block structure and any finished link.
                    match html[index..].find('>') {
                        Some(end) => {
                            let name = html[index + 2..index + end].trim().to_ascii_lowercase();
                            index += end + 1;
                            if BLOCK.contains(&name.as_str()) {
                                newline(&mut text);
                            }
                            if HEADINGS.contains(&name.as_str())
                                && let Some((id, label)) = current_heading.take()
                            {
                                let label = collapse_whitespace(&label);
                                if !label.is_empty() {
                                    out.anchors.push(Anchor { id, text: label });
                                }
                                newline(&mut text);
                            }
                            if name == "a"
                                && let Some(link) = pending_link.take()
                            {
                                push_link(&mut out, link, base_url);
                            }
                            mode = Mode::Text;
                            continue;
                        }
                        None => index = bytes.len(),
                    }
                    mode = Mode::Text;
                    continue;
                }
                // Opening tag with attributes.
                let end = match html[index..].find('>') {
                    Some(end) => end,
                    None => bytes.len(),
                };
                let raw = &html[index + 1..index + end];
                index += end + 1;
                let (name, attributes) = parse_tag(raw);
                let self_closing = raw.trim_end().ends_with('/');
                if SKIPPED.contains(&name.as_str()) {
                    if matches!(name.as_str(), "script" | "iframe" | "object" | "svg") {
                        out.had_active_content = true;
                    }
                    if !self_closing {
                        mode = Mode::Skipped;
                        // `head` is skipped as a whole only until its closing tag;
                        // the body that follows is what matters.
                        skip_until = Some(name);
                        continue;
                    }
                }
                if BLOCK.contains(&name.as_str()) {
                    newline(&mut text);
                }
                if HEADINGS.contains(&name.as_str()) {
                    let id = attributes
                        .get("id")
                        .cloned()
                        .unwrap_or_else(|| format!("heading-{}", out.anchors.len() + 1));
                    current_heading = Some((id, String::new()));
                    newline(&mut text);
                }
                if name == "title"
                    && let Some(end) = html[index..].find("</title")
                {
                    let title = collapse_whitespace(&decode_entities(
                        String::from_utf8_lossy(&bytes[index..index + end]).as_ref(),
                    ));
                    if !title.is_empty() && out.title.is_none() {
                        out.title = Some(title);
                    }
                    index += end;
                    mode = Mode::Tag;
                    continue;
                }
                if name == "meta" {
                    let property = attributes
                        .get("property")
                        .or_else(|| attributes.get("name"))
                        .map(|value| value.to_ascii_lowercase());
                    let content = attributes.get("content").cloned();
                    if let (Some(property), Some(content)) = (property, content)
                        && out.published.is_none()
                        && matches!(
                            property.as_str(),
                            "article:published_time"
                                | "article:modified_time"
                                | "date"
                                | "dc.date"
                                | "dcterms.created"
                                | "citation_publication_date"
                                | "citation_date"
                        )
                    {
                        out.published = Some(content.trim().to_string());
                    }
                }
                if name == "a"
                    && let Some(href) = attributes.get("href")
                {
                    pending_link =
                        Some((href.clone(), String::new(), attributes.get("rel").cloned()));
                }
                if matches!(name.as_str(), "br" | "hr") {
                    newline(&mut text);
                }
                mode = Mode::Text;
            }
        }
    }
    if let Some(link) = pending_link.take() {
        push_link(&mut out, link, base_url);
    }
    if let Some((id, label)) = current_heading.take() {
        let label = collapse_whitespace(&label);
        if !label.is_empty() {
            out.anchors.push(Anchor { id, text: label });
        }
    }
    // A document that declares a license does so with `<a rel="license">`.
    if out.license.is_none()
        && let Some(link) = out.links.iter().find(|link| {
            link.rel
                .as_deref()
                .is_some_and(|rel| rel.eq_ignore_ascii_case("license"))
        })
    {
        out.license = Some(link.url.clone());
    }
    out.text = collapse_lines(&text);
    out
}

fn push_link(out: &mut Extracted, link: (String, String, Option<String>), base_url: &str) {
    let (href, label, rel) = link;
    let Some(url) = resolve_url(base_url, &href) else {
        return;
    };
    let same_origin = origin_of(&url) == origin_of(base_url);
    let label = collapse_whitespace(&label);
    if !out
        .links
        .iter()
        .any(|existing| existing.url == url && existing.label == label)
    {
        out.links.push(Link {
            url,
            label,
            rel,
            same_origin,
        });
    }
}

/// Split a tag body into its name and attributes.
fn parse_tag(raw: &str) -> (String, std::collections::BTreeMap<String, String>) {
    let mut attributes = std::collections::BTreeMap::new();
    let mut chars = raw.char_indices().peekable();
    let mut name = String::new();
    for (_, character) in chars.by_ref() {
        if character.is_whitespace() || character == '/' {
            break;
        }
        name.push(character.to_ascii_lowercase());
    }
    let mut rest = String::new();
    for (_, character) in chars {
        rest.push(character);
    }
    let bytes = rest.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        while index < bytes.len() && (bytes[index].is_ascii_whitespace() || bytes[index] == b'/') {
            index += 1;
        }
        let start = index;
        while index < bytes.len()
            && !bytes[index].is_ascii_whitespace()
            && bytes[index] != b'='
            && bytes[index] != b'/'
        {
            index += 1;
        }
        if start == index {
            break;
        }
        let key = rest[start..index].to_ascii_lowercase();
        while index < bytes.len() && bytes[index].is_ascii_whitespace() {
            index += 1;
        }
        let mut value = String::new();
        if index < bytes.len() && bytes[index] == b'=' {
            index += 1;
            while index < bytes.len() && bytes[index].is_ascii_whitespace() {
                index += 1;
            }
            if index < bytes.len() && (bytes[index] == b'"' || bytes[index] == b'\'') {
                let quote = bytes[index];
                index += 1;
                let start = index;
                while index < bytes.len() && bytes[index] != quote {
                    index += 1;
                }
                value = decode_entities(&rest[start..index]);
                index += 1;
            } else {
                let start = index;
                while index < bytes.len() && !bytes[index].is_ascii_whitespace() {
                    index += 1;
                }
                value = decode_entities(&rest[start..index]);
            }
        }
        attributes.entry(key).or_insert(value);
    }
    (name, attributes)
}

// ------------------------------------------------------------------ Markdown

fn extract_markdown(body: &str, base_url: &str) -> Extracted {
    let mut out = Extracted::default();
    let mut text = String::new();
    for line in body.lines() {
        let line = line.trim_end();
        if let Some(rest) = line.strip_prefix('#') {
            let level_text = rest.trim_start_matches('#').trim();
            if !level_text.is_empty() {
                out.anchors.push(Anchor {
                    id: slug(level_text),
                    text: level_text.to_string(),
                });
            }
            text.push_str(level_text);
            text.push_str("\n\n");
            continue;
        }
        if line.starts_with("```") || line.starts_with("~~~") {
            continue;
        }
        // `[label](url)` becomes the label, and the target is recorded as a link.
        let mut line_out = String::new();
        let mut rest = line;
        while let Some(open) = rest.find('[') {
            let Some(middle) = rest[open..].find("](") else {
                break;
            };
            let Some(close) = rest[open + middle..].find(')') else {
                break;
            };
            line_out.push_str(&rest[..open]);
            let label = &rest[open + 1..open + middle];
            let target = rest[open + middle + 2..open + middle + close].trim();
            if let Some(url) = resolve_url(base_url, target) {
                let same_origin = origin_of(&url) == origin_of(base_url);
                if !out.links.iter().any(|existing| existing.url == url) {
                    out.links.push(Link {
                        url,
                        label: label.to_string(),
                        rel: None,
                        same_origin,
                    });
                }
            }
            line_out.push_str(label);
            rest = &rest[open + middle + close + 1..];
        }
        line_out.push_str(rest);
        text.push_str(line_out.trim_end());
        text.push('\n');
    }
    out.text = collapse_lines(&text);
    out
}

/// A stable fragment identifier for a heading.
fn slug(text: &str) -> String {
    let mut out = String::new();
    for character in text.chars() {
        if character.is_alphanumeric() {
            for lower in character.to_lowercase() {
                out.push(lower);
            }
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "section".to_string()
    } else {
        out
    }
}

// ----------------------------------------------------------------- utilities

/// Decode the entities that carry meaning in documentation text.
fn decode_entities(text: &str) -> String {
    if !text.contains('&') {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(index) = rest.find('&') {
        out.push_str(&rest[..index]);
        let tail = &rest[index..];
        let Some(semicolon) = tail[..tail.len().min(12)].find(';') else {
            out.push('&');
            rest = &tail[1..];
            continue;
        };
        let entity = &tail[1..semicolon];
        let decoded = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" | "#39" => Some('\''),
            "nbsp" | "#160" => Some(' '),
            "mdash" => Some('—'),
            "ndash" => Some('–'),
            "hellip" => Some('…'),
            "copy" => Some('©'),
            "reg" => Some('®'),
            "trade" => Some('™'),
            _ => entity
                .strip_prefix('#')
                .and_then(|number| {
                    if let Some(hex) = number
                        .strip_prefix('x')
                        .or_else(|| number.strip_prefix('X'))
                    {
                        u32::from_str_radix(hex, 16).ok()
                    } else {
                        number.parse::<u32>().ok()
                    }
                })
                .and_then(char::from_u32),
        };
        match decoded {
            Some(character) => {
                out.push(character);
                rest = &tail[semicolon + 1..];
            }
            None => {
                out.push('&');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn push_text(text: &mut String, chunk: &str) {
    for character in chunk.chars() {
        if character.is_whitespace() {
            if !text.ends_with(' ') && !text.is_empty() {
                text.push(' ');
            }
        } else {
            text.push(character);
        }
    }
}

fn newline(text: &mut String) {
    if !text.ends_with('\n') {
        if text.ends_with(' ') {
            text.pop();
        }
        text.push('\n');
    }
}

/// Collapse whitespace in one line, keeping the words.
fn collapse_whitespace(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for character in text.chars() {
        if character.is_whitespace() {
            if !out.ends_with(' ') && !out.is_empty() {
                out.push(' ');
            }
        } else {
            out.push(character);
        }
    }
    out.trim().to_string()
}

/// Collapse runs of blank lines and trailing spaces, so text reads as paragraphs.
fn collapse_lines(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut blank = 0;
    for line in text.lines() {
        let line = line.trim_end();
        if line.trim().is_empty() {
            blank += 1;
            continue;
        }
        if !out.is_empty() {
            out.push('\n');
            if blank > 0 {
                out.push('\n');
            }
        }
        blank = 0;
        out.push_str(line.trim());
    }
    out
}

/// Resolve a link target against the document URL.
///
/// Only absolute `http`/`https` targets and rooted or relative paths are accepted;
/// a scheme such as `javascript:` or `data:` is dropped rather than propagated.
fn resolve_url(base: &str, target: &str) -> Option<String> {
    let target = target.trim();
    if target.is_empty() || target.starts_with('#') {
        return None;
    }
    let lower = target.to_ascii_lowercase();
    if lower.starts_with("javascript:")
        || lower.starts_with("data:")
        || lower.starts_with("vbscript:")
        || lower.starts_with("file:")
        || lower.starts_with("mailto:")
        || lower.starts_with("tel:")
        || lower.starts_with("blob:")
    {
        return None;
    }
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return Some(target.to_string());
    }
    let origin = origin_of(base);
    if target.starts_with("//") {
        return Some(format!("{}:{target}", scheme_of(base)));
    }
    if target.starts_with('/') {
        return Some(format!("{origin}{target}"));
    }
    // A relative path resolves against the directory of the base document.
    let base_path = base.split(['?', '#']).next().unwrap_or(base);
    let directory = match base_path.rfind('/') {
        Some(index) if index > origin.len() => &base_path[..=index],
        _ => &format!("{origin}/")[..],
    };
    Some(format!("{directory}{target}"))
}

/// `scheme://host[:port]` of an absolute URL.
fn origin_of(url: &str) -> String {
    let (scheme, rest) = url.split_once("://").unwrap_or(("http", url));
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    format!("{scheme}://{authority}")
}

fn scheme_of(url: &str) -> &str {
    url.split_once("://")
        .map(|(scheme, _)| scheme)
        .unwrap_or("http")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html_text_title_and_anchors_are_extracted() {
        let html = r#"<html><head><title>Release notes</title>
            <meta property="article:published_time" content="2024-08-01T10:00:00Z">
            <style>body{color:red}</style></head>
            <body><h1 id="intro">Introduction</h1>
            <p>First paragraph with <b>bold</b> text.</p>
            <h2>Details</h2><ul><li>One</li><li>Two</li></ul>
            <p>Ampere &amp; volt &lt;ok&gt; &#8212; done.</p></body></html>"#;
        let extracted = extract(DocumentFormat::Html, html, "https://docs.test/page");
        assert_eq!(extracted.title.as_deref(), Some("Release notes"));
        assert_eq!(extracted.published.as_deref(), Some("2024-08-01T10:00:00Z"));
        assert_eq!(extracted.anchors.len(), 2);
        assert_eq!(extracted.anchors[0].id, "intro");
        assert_eq!(extracted.anchors[0].text, "Introduction");
        assert_eq!(extracted.anchors[1].id, "heading-2");
        assert!(
            extracted.text.contains("First paragraph with bold text."),
            "{}",
            extracted.text
        );
        assert!(extracted.text.contains("One"), "{}", extracted.text);
        assert!(
            extracted.text.contains("Ampere & volt <ok> — done."),
            "{}",
            extracted.text
        );
        // The stylesheet is not document text.
        assert!(!extracted.text.contains("color:red"), "{}", extracted.text);
    }

    #[test]
    fn active_content_is_discarded_and_reported() {
        let html = r#"<body><p>safe</p><script>steal()</script>
            <iframe src="https://evil.test/"></iframe>
            <noscript>enable js</noscript></body>"#;
        let extracted = extract(DocumentFormat::Html, html, "https://docs.test/");
        assert!(extracted.had_active_content);
        assert_eq!(extracted.text, "safe");
        assert!(!extracted.text.contains("steal"));
        assert!(!extracted.text.contains("enable js"));
    }

    #[test]
    fn links_are_resolved_and_dangerous_schemes_are_dropped() {
        let html = r##"<body>
            <a href="/docs/next">Next</a>
            <a href="guide.html">Guide</a>
            <a href="https://other.test/x">Other</a>
            <a href="javascript:alert(1)">Bad</a>
            <a href="mailto:someone@test">Mail</a>
            <a href="#local">Anchor</a>
            <a rel="license" href="https://creativecommons.org/licenses/by/4.0/">CC BY</a>
            </body>"##;
        let extracted = extract(DocumentFormat::Html, html, "https://docs.test/api/page");
        let urls: Vec<&str> = extracted
            .links
            .iter()
            .map(|link| link.url.as_str())
            .collect();
        assert!(urls.contains(&"https://docs.test/docs/next"));
        assert!(urls.contains(&"https://docs.test/api/guide.html"));
        assert!(urls.contains(&"https://other.test/x"));
        assert!(!urls.iter().any(|url| url.contains("javascript")));
        assert!(!urls.iter().any(|url| url.contains("mailto")));
        assert_eq!(extracted.links.len(), 4);
        assert!(extracted.links.iter().any(|link| link.same_origin));
        assert!(extracted.links.iter().any(|link| !link.same_origin));
        assert_eq!(
            extracted.license.as_deref(),
            Some("https://creativecommons.org/licenses/by/4.0/")
        );
    }

    #[test]
    fn markdown_headings_links_and_fences_are_understood() {
        let body = "# Install\n\nRun `cargo build`.\n\n```sh\ncargo test\n```\n\n[Guide](https://docs.test/guide)\n";
        let extracted = extract(DocumentFormat::Markdown, body, "https://docs.test/readme");
        assert_eq!(extracted.anchors.len(), 1);
        assert_eq!(extracted.anchors[0].id, "install");
        assert!(
            extracted.text.contains("Run `cargo build`."),
            "{}",
            extracted.text
        );
        assert!(extracted.text.contains("Guide"));
        assert_eq!(extracted.links.len(), 1);
        assert_eq!(extracted.links[0].url, "https://docs.test/guide");
    }

    #[test]
    fn plain_text_is_preserved_apart_from_whitespace() {
        let extracted = extract(
            DocumentFormat::PlainText,
            "line one\n\nline two   with spaces",
            "https://docs.test/file.txt",
        );
        assert!(
            extracted.text.contains("line two with spaces"),
            "{}",
            extracted.text
        );
        assert!(extracted.anchors.is_empty());
        assert!(extracted.links.is_empty());
    }

    #[test]
    fn entities_are_decoded_without_inventing_characters() {
        assert_eq!(decode_entities("a &amp; b"), "a & b");
        assert_eq!(decode_entities("&lt;tag&gt;"), "<tag>");
        assert_eq!(decode_entities("&#65;&#x42;"), "AB");
        assert_eq!(decode_entities("&unknown;"), "&unknown;");
        assert_eq!(decode_entities("100% & rising"), "100% & rising");
        assert_eq!(decode_entities("&"), "&");
    }

    #[test]
    fn relative_resolution_handles_every_shape() {
        assert_eq!(
            resolve_url("https://a.test/b/c", "d"),
            Some("https://a.test/b/d".to_string())
        );
        assert_eq!(
            resolve_url("https://a.test/b/c", "/d"),
            Some("https://a.test/d".to_string())
        );
        assert_eq!(
            resolve_url("https://a.test/b/c", "//other.test/x"),
            Some("https://other.test/x".to_string())
        );
        assert_eq!(resolve_url("https://a.test/", "#x"), None);
        assert_eq!(resolve_url("https://a.test/", ""), None);
        assert_eq!(resolve_url("https://a.test/", "data:text/html,x"), None);
        assert_eq!(origin_of("https://a.test:8443/x?y"), "https://a.test:8443");
    }

    #[test]
    fn extraction_is_bounded_on_a_character_boundary() {
        let body = format!("<p>{}</p>", "á".repeat(1000));
        let extracted = extract_bounded(DocumentFormat::Html, &body, "https://docs.test/", 100);
        assert_eq!(extracted.text.chars().count(), 100);
        // Cutting a multi-byte character would make the string invalid UTF-8; Rust
        // guarantees it is not.
        assert!(extracted.text.chars().all(|character| character == 'á'));
    }

    #[test]
    fn malformed_html_is_text_not_markup() {
        let html = "<p>before <b>unclosed <h1 id=x>heading<p>after";
        let extracted = extract(DocumentFormat::Html, html, "https://docs.test/");
        assert!(extracted.text.contains("before"), "{}", extracted.text);
        assert!(extracted.text.contains("after"), "{}", extracted.text);
        assert!(!extracted.text.contains('<'));
    }

    #[test]
    fn a_document_without_structure_still_produces_text() {
        let extracted = extract(DocumentFormat::Html, "just words", "https://docs.test/");
        assert_eq!(extracted.text, "just words");
        assert!(extracted.title.is_none());
        assert!(extracted.anchors.is_empty());
    }

    #[test]
    fn slugs_are_stable_and_readable() {
        assert_eq!(slug("Get Started!"), "get-started");
        assert_eq!(slug("  "), "section");
        assert_eq!(slug("Čeština 1"), "čeština-1");
    }
}
