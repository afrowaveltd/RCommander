//! Stable managed-block markers for ORD.2 Order documents.
//!
//! Markdown outside managed markers belongs to participants and is preserved byte-for-byte by
//! synchronization. Managed block ids are stable identifiers; content inside them is a generated
//! projection of authoritative structured Order state.

use std::collections::BTreeMap;

pub const MANAGED_BEGIN_PREFIX: &str = "<!-- rcommander:managed:begin block=\"";
pub const MANAGED_END_LINE: &str = "<!-- rcommander:managed:end -->";
pub const DOCUMENT_HEADER_PREFIX: &str = "<!-- rcommander:document ";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedManagedBlock {
    pub id: String,
    pub inner: String,
    pub start: usize,
    pub end: usize,
}

pub fn normalize_newlines(content: &str) -> String {
    content.replace("\r\n", "\n").replace('\r', "\n")
}

fn trimmed_line(line: &str) -> &str {
    line.trim_end_matches('\n').trim_end_matches('\r')
}

pub fn parse_managed_blocks(content: &str) -> Result<Vec<ParsedManagedBlock>, String> {
    let mut blocks: Vec<ParsedManagedBlock> = Vec::new();
    let mut open: Option<(String, usize, usize)> = None;
    let mut offset = 0usize;
    for line in content.split_inclusive('\n') {
        let text = trimmed_line(line);
        let line_start = offset;
        let line_end = offset + line.len();
        if text.starts_with(MANAGED_BEGIN_PREFIX) {
            if open.is_some() {
                return Err("nested managed block markers".into());
            }
            let Some(rest) = text.strip_prefix(MANAGED_BEGIN_PREFIX) else {
                return Err("invalid managed block begin marker".into());
            };
            let Some(id) = rest.strip_suffix("\" -->").map(str::trim) else {
                return Err("managed block begin marker is not terminated".into());
            };
            if id.is_empty()
                || id.len() > 64
                || !id
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
            {
                return Err("managed block id is invalid".into());
            }
            if blocks.iter().any(|block| block.id == id) {
                return Err(format!("duplicate managed block `{id}`"));
            }
            open = Some((id.to_string(), line_start, line_end));
        } else if text == MANAGED_END_LINE {
            let Some((id, start, inner_start)) = open.take() else {
                return Err("managed block end marker without a begin marker".into());
            };
            blocks.push(ParsedManagedBlock {
                id,
                inner: content[inner_start..line_start].to_string(),
                start,
                end: line_end,
            });
        } else if text.starts_with("<!-- rcommander:managed:") {
            return Err("malformed managed block marker".into());
        }
        offset = line_end;
    }
    if open.is_some() {
        return Err("unterminated managed block marker".into());
    }
    blocks.sort_by_key(|block| block.start);
    Ok(blocks)
}

pub fn render_managed_block(id: &str, inner: &str) -> String {
    let inner = normalize_newlines(inner);
    let inner = if inner.ends_with('\n') {
        inner
    } else {
        format!("{inner}\n")
    };
    format!("{MANAGED_BEGIN_PREFIX}{id}\" -->\n{inner}{MANAGED_END_LINE}\n")
}

pub fn replace_managed_blocks(
    content: &str,
    replacements: &BTreeMap<String, String>,
) -> Result<String, String> {
    let blocks = parse_managed_blocks(content)?;
    let mut out = String::with_capacity(content.len() + 256);
    let mut cursor = 0usize;
    for block in blocks {
        out.push_str(&content[cursor..block.start]);
        if let Some(inner) = replacements.get(&block.id) {
            out.push_str(&render_managed_block(&block.id, inner));
        } else {
            out.push_str(&content[block.start..block.end]);
        }
        cursor = block.end;
    }
    out.push_str(&content[cursor..]);
    Ok(out)
}

/// Prevent projected values from injecting document markers that would confuse parsing.
pub fn escape_markers(text: &str) -> String {
    text.replace("<!-- rcommander:managed:", "&lt;!-- rcommander:managed:")
        .replace("<!-- rcommander:document", "&lt;!-- rcommander:document")
}

pub fn append_reconciliation_note(
    content: &str,
    block_id: &str,
    author: &str,
    time: i64,
    manual: &str,
) -> String {
    let mut out = normalize_newlines(content);
    if !out.ends_with('\n') {
        out.push('\n');
    }
    let heading = "## Reconciled manual notes";
    if !out.lines().any(|line| line.trim() == heading) {
        out.push('\n');
        out.push_str(heading);
        out.push('\n');
        out.push_str(
            "\nParticipant edits moved out of generated sections during document reconciliation.\n",
        );
    }
    out.push_str(&format!(
        "\n### Manual edit reconciled from block `{block_id}` — {author} at unix:{time}\n\n"
    ));
    let escaped = escape_markers(&normalize_newlines(manual));
    for line in escaped.lines() {
        out.push_str("> ");
        out.push_str(line);
        out.push('\n');
    }
    if escaped.is_empty() {
        out.push_str("> (empty)\n");
    }
    out
}

/// Extract a requested section by stable managed block id or by Markdown heading text.
pub fn extract_section(content: &str, section: &str, max_bytes: usize) -> Option<String> {
    let section = section.trim();
    if section.is_empty() {
        return None;
    }
    if let Ok(blocks) = parse_managed_blocks(content)
        && let Some(block) = blocks.iter().find(|block| block.id == section)
    {
        let mut text = block.inner.trim().to_string();
        if text.len() > max_bytes {
            let mut cut = max_bytes;
            while cut > 0 && !text.is_char_boundary(cut) {
                cut -= 1;
            }
            text.truncate(cut);
            text.push_str("\n… [section truncated]");
        }
        return Some(text);
    }
    let wanted = section.to_ascii_lowercase();
    let lines: Vec<&str> = content.lines().collect();
    let mut start = None;
    let mut level = 0usize;
    for (index, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        let hashes = trimmed.chars().take_while(|ch| *ch == '#').count();
        if hashes == 0 || hashes > 6 {
            continue;
        }
        let title = trimmed[hashes..].trim().trim_end_matches('#').trim();
        if title.to_ascii_lowercase().contains(&wanted) {
            start = Some(index);
            level = hashes;
            break;
        }
    }
    let start = start?;
    let mut end = lines.len();
    for (index, line) in lines.iter().enumerate().skip(start + 1) {
        let trimmed = line.trim_start();
        let hashes = trimmed.chars().take_while(|ch| *ch == '#').count();
        if hashes > 0 && hashes <= level {
            end = index;
            break;
        }
    }
    let mut text = lines[start..end].join("\n");
    if text.len() > max_bytes {
        let mut cut = max_bytes;
        while cut > 0 && !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
        text.push_str("\n… [section truncated]");
    }
    Some(text)
}

pub fn document_header(template_version: u32, variant: &str, doc_key: &str) -> String {
    format!(
        "{DOCUMENT_HEADER_PREFIX}template=\"{template_version}\" variant=\"{variant}\" doc=\"{doc_key}\" -->\n"
    )
}

pub fn set_document_header_version(content: &str, template_version: u32) -> String {
    let normalized = normalize_newlines(content);
    let mut lines: Vec<String> = normalized.lines().map(str::to_string).collect();
    for line in &mut lines {
        if line.starts_with(DOCUMENT_HEADER_PREFIX) {
            if let Some(index) = line.find("template=\"") {
                let rest = &line[index + "template=\"".len()..];
                if let Some(end) = rest.find('"') {
                    let mut updated = line.clone();
                    updated.replace_range(
                        index + "template=\"".len()..index + "template=\"".len() + end,
                        &template_version.to_string(),
                    );
                    *line = updated;
                }
            } else {
                *line = line.replacen(
                    DOCUMENT_HEADER_PREFIX,
                    &format!("{DOCUMENT_HEADER_PREFIX}template=\"{template_version}\" "),
                    1,
                );
            }
            let mut out = lines.join("\n");
            if normalized.ends_with('\n') {
                out.push('\n');
            }
            return out;
        }
    }
    let mut out = document_header(template_version, "unknown", "unknown");
    out.push_str(&normalized);
    out
}
