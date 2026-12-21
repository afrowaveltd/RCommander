//! Decoding of GitHub REST answers.
//!
//! This module is deliberately boring. It turns JSON into the typed resources in
//! [`super::resource`] and nothing else: no request is made here, no policy is
//! consulted, and no text is interpreted as an instruction. Every failure is a
//! typed [`GitHubError`] rather than a default value, because a missing field that
//! is quietly filled in is the beginning of a fabricated citation.

use super::GitHubError;
use super::evidence::{RateLimit, RepositoryEvidence};
use super::resource::{
    CheckRunItem, ComparedCommit, ComparedFile, Comparison, DirectoryListing, IssueItem,
    LicenseInfo, PullRequestDetail, PullRequestItem, ReleaseItem, RepositoryFile,
    RepositoryMetadata, RepositoryTree, SourceLine, TreeEntry, TreeKind,
};
use rc_network::http::Headers;
use serde_json::{Value, json};

/// Most characters of a remote error message that are kept.
const MESSAGE_LIMIT: usize = 200;

/// Most characters of an issue body or release note that are kept.
const BODY_LIMIT: usize = 4000;

fn malformed(what: &str) -> GitHubError {
    GitHubError::MalformedResponse(what.to_string())
}

/// Decode standard base64 with padding, ignoring line breaks.
///
/// The GitHub contents API returns file bodies this way. A body that is not valid
/// base64 is a protocol error, never something to guess at.
pub fn decode_base64(text: &str) -> Result<Vec<u8>, GitHubError> {
    let cleaned: Vec<u8> = text
        .bytes()
        .filter(|byte| !byte.is_ascii_whitespace())
        .collect();
    if cleaned.is_empty() {
        return Ok(Vec::new());
    }
    if !cleaned.len().is_multiple_of(4) {
        return Err(malformed("the encoded body is not a whole base64 block"));
    }
    let mut out = Vec::with_capacity(cleaned.len() / 4 * 3);
    let mut buffer: u32 = 0;
    let mut bits: u32 = 0;
    let mut padding = 0_usize;
    for byte in cleaned {
        if byte == b'=' {
            padding += 1;
            continue;
        }
        if padding > 0 {
            return Err(malformed("the encoded body has data after its padding"));
        }
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return Err(malformed("the encoded body is not base64")),
        };
        buffer = (buffer << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
        }
    }
    if padding > 2 {
        return Err(malformed("the encoded body has too much padding"));
    }
    Ok(out)
}

/// A test-only encoder, so a fixture can build a realistic body.
#[cfg(test)]
pub(crate) mod tests_support {
    /// Encode bytes as standard padded base64.
    pub(crate) fn encode_base64(bytes: &[u8]) -> String {
        const ALPHABET: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for chunk in bytes.chunks(3) {
            let first = chunk[0];
            let second = chunk.get(1).copied();
            let third = chunk.get(2).copied();
            out.push(ALPHABET[(first >> 2) as usize] as char);
            out.push(
                ALPHABET[(((first & 0b11) << 4) | (second.unwrap_or(0) >> 4)) as usize] as char,
            );
            match second {
                Some(second) => out.push(
                    ALPHABET[(((second & 0b1111) << 2) | (third.unwrap_or(0) >> 6)) as usize]
                        as char,
                ),
                None => out.push('='),
            }
            match third {
                Some(third) => out.push(ALPHABET[(third & 0b111111) as usize] as char),
                None => out.push('='),
            }
        }
        out
    }
}

fn object<'a>(
    value: &'a Value,
    what: &str,
) -> Result<&'a serde_json::Map<String, Value>, GitHubError> {
    value
        .as_object()
        .ok_or_else(|| malformed(&format!("{what} is not a JSON object")))
}

fn array<'a>(value: &'a Value, what: &str) -> Result<&'a Vec<Value>, GitHubError> {
    value
        .as_array()
        .ok_or_else(|| malformed(&format!("{what} is not a JSON array")))
}

fn string_field(map: &serde_json::Map<String, Value>, name: &str) -> Result<String, GitHubError> {
    map.get(name)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| malformed(&format!("`{name}` is missing or is not a string")))
}

fn optional_string(map: &serde_json::Map<String, Value>, name: &str) -> Option<String> {
    map.get(name)
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|value| !value.is_empty())
}

fn optional_u64(map: &serde_json::Map<String, Value>, name: &str) -> Option<u64> {
    map.get(name).and_then(Value::as_u64)
}

fn u64_field(map: &serde_json::Map<String, Value>, name: &str) -> u64 {
    optional_u64(map, name).unwrap_or(0)
}

fn bool_field(map: &serde_json::Map<String, Value>, name: &str) -> bool {
    map.get(name).and_then(Value::as_bool).unwrap_or(false)
}

/// Cut a piece of untrusted text to a bound on character boundaries.
fn bounded(text: &str, limit: usize) -> (String, bool) {
    let count = text.chars().count();
    if count <= limit {
        return (text.to_string(), false);
    }
    let mut out: String = text.chars().take(limit.saturating_sub(1)).collect();
    out.push('…');
    (out, true)
}

/// A remote error message, stripped of control characters and bounded.
pub fn sanitized_message(body: &str) -> Option<String> {
    let value: Value = serde_json::from_str(body).ok()?;
    let message = value.get("message")?.as_str()?;
    let cleaned: String = message
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect();
    let cleaned = cleaned.trim();
    if cleaned.is_empty() {
        return None;
    }
    let (bounded, _) = bounded(cleaned, MESSAGE_LIMIT);
    Some(bounded)
}

/// The `page` number of a `rel="next"` link, when the answer has one.
pub fn next_page(headers: &Headers) -> Option<u32> {
    let link = headers.get("link")?;
    for part in link.split(',') {
        let mut segments = part.split(';');
        let target = segments.next()?.trim();
        let is_next = segments
            .any(|attribute| attribute.trim().replace(' ', "") == "rel=\"next\"".replace(' ', ""));
        if !is_next {
            continue;
        }
        let query = target
            .trim_start_matches('<')
            .split('>')
            .next()?
            .split_once('?')?
            .1;
        for pair in query.split('&') {
            if let Some(value) = pair.strip_prefix("page=") {
                return value.parse().ok();
            }
        }
    }
    None
}

/// The rate limit the server reported.
pub fn rate_limit(headers: &Headers) -> Option<RateLimit> {
    let limit = headers
        .get("x-ratelimit-limit")
        .and_then(|value| value.trim().parse().ok());
    let remaining = headers
        .get("x-ratelimit-remaining")
        .and_then(|value| value.trim().parse().ok());
    let reset = headers
        .get("x-ratelimit-reset")
        .and_then(|value| value.trim().parse().ok());
    if limit.is_none() && remaining.is_none() && reset.is_none() {
        None
    } else {
        Some(RateLimit {
            limit,
            remaining,
            reset,
        })
    }
}

/// The `sha` of a commit answer.
pub fn commit_sha(value: &Value) -> Result<String, GitHubError> {
    string_field(object(value, "the commit answer")?, "sha")
}

/// The `object.sha` of a git ref answer.
pub fn reference_object(value: &Value) -> Result<(String, String), GitHubError> {
    let map = object(value, "the reference answer")?;
    let object = map
        .get("object")
        .ok_or_else(|| malformed("the reference has no object"))?;
    let object = self::object(object, "the reference object")?;
    Ok((string_field(object, "type")?, string_field(object, "sha")?))
}

/// Decode the repository metadata endpoint.
pub fn repository(
    value: &Value,
    mut evidence: RepositoryEvidence,
) -> Result<RepositoryMetadata, GitHubError> {
    let map = object(value, "the repository answer")?;
    let full_name = string_field(map, "full_name")?;
    let default_branch = string_field(map, "default_branch")?;
    let license = map
        .get("license")
        .and_then(Value::as_object)
        .and_then(|license| optional_string(license, "spdx_id"));
    evidence.note("repository metadata describes a mutable default branch");
    Ok(RepositoryMetadata {
        evidence,
        full_name,
        default_branch,
        description: optional_string(map, "description"),
        private: bool_field(map, "private"),
        archived: bool_field(map, "archived"),
        fork: bool_field(map, "fork"),
        disabled: bool_field(map, "disabled"),
        language: optional_string(map, "language"),
        size_kb: u64_field(map, "size"),
        stars: u64_field(map, "stargazers_count"),
        open_issues: u64_field(map, "open_issues_count"),
        pushed_at: optional_string(map, "pushed_at"),
        html_url: optional_string(map, "html_url"),
        license,
    })
}

fn tree_kind(kind: &str, mode: Option<&str>) -> TreeKind {
    if mode == Some("120000") {
        return TreeKind::Symlink;
    }
    match kind {
        "blob" | "file" => TreeKind::File,
        "tree" | "dir" => TreeKind::Directory,
        "commit" | "submodule" => TreeKind::Submodule,
        other => TreeKind::Other(other.to_string()),
    }
}

/// Decode the recursive tree endpoint.
pub fn tree(
    value: &Value,
    evidence: RepositoryEvidence,
    max_entries: usize,
) -> Result<RepositoryTree, GitHubError> {
    let map = object(value, "the tree answer")?;
    let truncated_by_server = map
        .get("truncated")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let items = array(
        map.get("tree")
            .ok_or_else(|| malformed("the tree answer has no `tree` array"))?,
        "the tree answer",
    )?;
    let total = items.len();
    let mut entries = Vec::new();
    for item in items.iter().take(max_entries) {
        let entry = self::object(item, "a tree entry")?;
        entries.push(TreeEntry {
            path: string_field(entry, "path")?,
            kind: tree_kind(
                &string_field(entry, "type")?,
                entry.get("mode").and_then(Value::as_str),
            ),
            size: optional_u64(entry, "size"),
            object: optional_string(entry, "sha"),
        });
    }
    let cut_by_limit = total > entries.len();
    let mut evidence = evidence;
    if truncated_by_server {
        evidence.note("the server truncated this tree; entries are missing");
    }
    if cut_by_limit {
        let listed = entries.len();
        evidence.note(format!(
            "{} of {total} entries were dropped by the entry limit; {listed} are listed",
            total - listed
        ));
    }
    Ok(RepositoryTree {
        evidence,
        entries,
        truncated: truncated_by_server || cut_by_limit,
    })
}

/// Decode a directory listing from the contents endpoint.
pub fn directory(
    value: &Value,
    mut evidence: RepositoryEvidence,
    path: &str,
    max_entries: usize,
) -> Result<DirectoryListing, GitHubError> {
    let items = array(value, "the directory answer")?;
    let total = items.len();
    let mut entries = Vec::new();
    for item in items.iter().take(max_entries) {
        let entry = self::object(item, "a directory entry")?;
        let entry_path = string_field(entry, "path")?;
        // The listing endpoint may include the directory itself; it is not an entry.
        if entry_path == path {
            continue;
        }
        entries.push(TreeEntry {
            path: entry_path,
            kind: tree_kind(
                &string_field(entry, "type")?,
                entry.get("mode").and_then(Value::as_str),
            ),
            size: optional_u64(entry, "size"),
            object: optional_string(entry, "sha"),
        });
    }
    let cut_by_limit = total > entries.len() + 1;
    if cut_by_limit {
        let listed = entries.len();
        evidence.note(format!(
            "{} of {total} directory entries were dropped by the entry limit; {listed} are listed",
            total.saturating_sub(listed + 1)
        ));
    }
    Ok(DirectoryListing {
        evidence,
        entries,
        truncated: cut_by_limit,
    })
}

/// One decoded contents answer, before it becomes a [`RepositoryFile`].
pub struct DecodedContent {
    pub kind: String,
    pub path: String,
    pub blob: Option<String>,
    pub declared_size: u64,
    pub bytes: Vec<u8>,
}

/// Decode the contents endpoint for one file.
pub fn contents(value: &Value) -> Result<DecodedContent, GitHubError> {
    let map = object(value, "the contents answer")?;
    let kind = string_field(map, "type")?;
    let path = string_field(map, "path")?;
    let declared_size = u64_field(map, "size");
    let encoding = optional_string(map, "encoding").unwrap_or_default();
    let content = optional_string(map, "content").unwrap_or_default();
    let bytes = match encoding.as_str() {
        "base64" => decode_base64(&content)?,
        // The API reports `none` for a body it declines to inline.
        _ => Vec::new(),
    };
    Ok(DecodedContent {
        kind,
        path,
        blob: optional_string(map, "sha"),
        declared_size,
        bytes,
    })
}

fn page_items<Item>(
    value: &Value,
    mut decoder: impl FnMut(&serde_json::Map<String, Value>) -> Result<Option<Item>, GitHubError>,
    max_items: usize,
) -> Result<(Vec<Item>, bool, usize), GitHubError> {
    let items = array(value, "the listing answer")?;
    let mut out = Vec::new();
    let mut skipped = 0;
    for item in items {
        if out.len() >= max_items {
            break;
        }
        let map = self::object(item, "a listing entry")?;
        match decoder(map)? {
            Some(decoded) => out.push(decoded),
            None => skipped += 1,
        }
    }
    let cut = items.len() > out.len() + skipped;
    Ok((out, cut, skipped))
}

/// Decode one page of the issues endpoint, excluding pull requests.
pub fn issues(
    value: &Value,
    max_items: usize,
) -> Result<(Vec<IssueItem>, bool, usize), GitHubError> {
    page_items(
        value,
        |map| {
            // The issues endpoint reports pull requests too; they have their own
            // tool and are not issues.
            if map.contains_key("pull_request") {
                return Ok(None);
            }
            let labels = map
                .get("labels")
                .and_then(Value::as_array)
                .map(|labels| {
                    labels
                        .iter()
                        .filter_map(|label| {
                            label
                                .get("name")
                                .and_then(Value::as_str)
                                .map(str::to_string)
                        })
                        .collect()
                })
                .unwrap_or_default();
            Ok(Some(IssueItem {
                number: u64_field(map, "number"),
                title: optional_string(map, "title").unwrap_or_default(),
                state: optional_string(map, "state").unwrap_or_default(),
                url: optional_string(map, "html_url"),
                author: map
                    .get("user")
                    .and_then(Value::as_object)
                    .and_then(|user| optional_string(user, "login")),
                labels,
                comments: u64_field(map, "comments"),
                created_at: optional_string(map, "created_at"),
                updated_at: optional_string(map, "updated_at"),
                body: optional_string(map, "body").map(|body| bounded(&body, BODY_LIMIT).0),
            }))
        },
        max_items,
    )
}

/// Decode one page of the pull request endpoint.
pub fn pull_requests(
    value: &Value,
    max_items: usize,
) -> Result<(Vec<PullRequestItem>, bool, usize), GitHubError> {
    page_items(value, |map| Ok(Some(pull_request_fields(map))), max_items)
}

fn pull_request_fields(map: &serde_json::Map<String, Value>) -> PullRequestItem {
    let head = map.get("head").and_then(Value::as_object);
    let base = map.get("base").and_then(Value::as_object);
    PullRequestItem {
        number: u64_field(map, "number"),
        title: optional_string(map, "title").unwrap_or_default(),
        state: optional_string(map, "state").unwrap_or_default(),
        draft: bool_field(map, "draft"),
        merged: map.get("merged").and_then(Value::as_bool).unwrap_or(false),
        url: optional_string(map, "html_url"),
        author: map
            .get("user")
            .and_then(Value::as_object)
            .and_then(|user| optional_string(user, "login")),
        head_ref: head.and_then(|head| optional_string(head, "ref")),
        head_sha: head.and_then(|head| optional_string(head, "sha")),
        base_ref: base.and_then(|base| optional_string(base, "ref")),
        base_sha: base.and_then(|base| optional_string(base, "sha")),
        created_at: optional_string(map, "created_at"),
        updated_at: optional_string(map, "updated_at"),
    }
}

/// Decode one pull request detail answer.
pub fn pull_request_detail(value: &Value) -> Result<PullRequestDetail, GitHubError> {
    let map = object(value, "the pull request answer")?;
    let item = pull_request_fields(map);
    if item.number == 0 {
        return Err(malformed("the pull request answer has no number"));
    }
    Ok(PullRequestDetail {
        number: item.number,
        title: item.title,
        state: item.state,
        draft: item.draft,
        merged: item.merged,
        url: item.url,
        author: item.author,
        head_ref: item.head_ref,
        head_sha: item.head_sha,
        base_ref: item.base_ref,
        base_sha: item.base_sha,
        created_at: item.created_at,
        updated_at: item.updated_at,
        body: optional_string(map, "body").map(|body| bounded(&body, BODY_LIMIT).0),
    })
}

/// Decode one page of check runs and its reported total.
pub fn check_runs(
    value: &Value,
    max_items: usize,
) -> Result<(Vec<CheckRunItem>, u64, bool, usize), GitHubError> {
    let map = object(value, "the check-runs answer")?;
    let runs = map
        .get("check_runs")
        .and_then(Value::as_array)
        .ok_or_else(|| malformed("the check-runs answer has no check_runs list"))?;
    let total = map
        .get("total_count")
        .and_then(Value::as_u64)
        .unwrap_or(runs.len() as u64);
    let truncated = runs.len() > max_items;
    let mut items = Vec::new();
    let mut skipped = 0;
    for run in runs.iter().take(max_items) {
        let Some(run_map) = run.as_object() else {
            skipped += 1;
            continue;
        };
        let name = optional_string(run_map, "name").unwrap_or_default();
        if name.is_empty() {
            skipped += 1;
            continue;
        }
        let output = run_map.get("output").and_then(Value::as_object);
        items.push(CheckRunItem {
            id: u64_field(run_map, "id"),
            name,
            status: optional_string(run_map, "status").unwrap_or_else(|| "unknown".into()),
            conclusion: optional_string(run_map, "conclusion"),
            app: run_map
                .get("app")
                .and_then(Value::as_object)
                .and_then(|app| optional_string(app, "slug")),
            url: optional_string(run_map, "html_url"),
            details_url: optional_string(run_map, "details_url"),
            started_at: optional_string(run_map, "started_at"),
            completed_at: optional_string(run_map, "completed_at"),
            output_title: output
                .and_then(|output| optional_string(output, "title"))
                .map(|title| bounded(&title, BODY_LIMIT).0),
            output_summary: output
                .and_then(|output| optional_string(output, "summary"))
                .map(|summary| bounded(&summary, BODY_LIMIT).0),
        });
    }
    Ok((items, total, truncated, skipped))
}

/// Decode one page of the release endpoint.
pub fn releases(
    value: &Value,
    max_items: usize,
) -> Result<(Vec<ReleaseItem>, bool, usize), GitHubError> {
    page_items(
        value,
        |map| {
            let tag = optional_string(map, "tag_name").unwrap_or_default();
            if tag.is_empty() {
                // A release without a tag cannot be pinned to a revision, so it is
                // reported as a limitation by the caller rather than invented.
                return Ok(None);
            }
            Ok(Some(ReleaseItem {
                tag,
                name: optional_string(map, "name"),
                draft: bool_field(map, "draft"),
                prerelease: bool_field(map, "prerelease"),
                published_at: optional_string(map, "published_at"),
                url: optional_string(map, "html_url"),
                notes: optional_string(map, "body").map(|body| bounded(&body, BODY_LIMIT).0),
                assets: map
                    .get("assets")
                    .and_then(Value::as_array)
                    .map(Vec::len)
                    .unwrap_or(0),
            }))
        },
        max_items,
    )
}

/// Decode a comparison of two commits.
pub fn comparison(
    value: &Value,
    mut evidence: RepositoryEvidence,
    max_items: usize,
) -> Result<Comparison, GitHubError> {
    let map = object(value, "the comparison answer")?;
    let commits = map
        .get("commits")
        .and_then(Value::as_array)
        .map(|commits| {
            commits
                .iter()
                .take(max_items)
                .filter_map(|commit| {
                    let map = commit.as_object()?;
                    let sha = optional_string(map, "sha")?;
                    let message = map
                        .get("commit")
                        .and_then(Value::as_object)
                        .and_then(|inner| optional_string(inner, "message"));
                    Some(ComparedCommit {
                        sha,
                        message: message.map(|message| bounded(message.as_str(), 200).0),
                    })
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let files = map
        .get("files")
        .and_then(Value::as_array)
        .map(|files| {
            files
                .iter()
                .take(max_items)
                .filter_map(|file| {
                    let map = file.as_object()?;
                    Some(ComparedFile {
                        path: optional_string(map, "filename")?,
                        status: optional_string(map, "status").unwrap_or_default(),
                        additions: u64_field(map, "additions"),
                        deletions: u64_field(map, "deletions"),
                        changes: u64_field(map, "changes"),
                    })
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let total_commits = u64_field(map, "total_commits");
    let truncated = commits.len() < total_commits as usize;
    if truncated {
        evidence.note(format!(
            "{} of {total_commits} commits are listed; the rest were cut by the item limit",
            commits.len()
        ));
    }
    Ok(Comparison {
        evidence,
        status: optional_string(map, "status").unwrap_or_default(),
        ahead_by: u64_field(map, "ahead_by"),
        behind_by: u64_field(map, "behind_by"),
        total_commits,
        commits,
        files,
        truncated,
    })
}

/// Decode the license endpoint.
pub fn license(
    value: &Value,
    mut evidence: RepositoryEvidence,
) -> Result<LicenseInfo, GitHubError> {
    let map = object(value, "the license answer")?;
    let license = map.get("license").and_then(Value::as_object);
    let spdx = license.and_then(|license| optional_string(license, "spdx_id"));
    let name = license.and_then(|license| optional_string(license, "name"));
    let detected = spdx.as_deref().is_some_and(|spdx| spdx != "NOASSERTION");
    if !detected {
        evidence.note("no license was detected by the API for this repository");
    }
    Ok(LicenseInfo {
        evidence,
        detected,
        spdx,
        name,
        path: optional_string(map, "path"),
    })
}

/// Build the JSON the tool interface returns for a comparison.
pub fn comparison_json(comparison: &Comparison) -> Value {
    json!({
        "evidence": comparison.evidence,
        "status": comparison.status,
        "ahead_by": comparison.ahead_by,
        "behind_by": comparison.behind_by,
        "total_commits": comparison.total_commits,
        "commits": comparison.commits,
        "files": comparison.files,
        "truncated": comparison.truncated,
    })
}

/// Build the [`RepositoryFile`] from one decoded body.
///
/// `window` is the caller's request; `None` means "the first `max_lines` lines".
#[allow(clippy::too_many_arguments)]
pub fn file_from_body(
    mut evidence: RepositoryEvidence,
    path: String,
    blob: Option<String>,
    declared_size: u64,
    bytes: Vec<u8>,
    window: Option<super::reference::LineWindow>,
    limits: &super::resource::GitHubLimits,
) -> Result<RepositoryFile, GitHubError> {
    if bytes.len() as u64 > limits.max_file_bytes {
        return Err(GitHubError::FileTooLarge {
            path,
            bytes: bytes.len() as u64,
            limit: limits.max_file_bytes,
        });
    }
    evidence.path = Some(path.clone());
    let mut file = RepositoryFile {
        evidence,
        path,
        blob,
        text: String::new(),
        lines: Vec::new(),
        total_lines: 0,
        total_bytes: bytes.len(),
        start_line: None,
        end_line: None,
        truncated: false,
        binary: false,
    };
    if bytes.contains(&0) {
        file.binary = true;
        file.evidence
            .note("the file is binary, so no text or line reference is claimed");
        return Ok(file);
    }
    let text = match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(_) => {
            file.binary = true;
            file.evidence
                .note("the file is not valid UTF-8 text, so no line reference is claimed");
            return Ok(file);
        }
    };
    let (text, text_cut) = bounded(&text, limits.max_text_chars);
    if text_cut {
        file.truncated = true;
        file.evidence.note(format!(
            "the file text was cut at {} characters",
            limits.max_text_chars
        ));
    }
    let mut total_lines = 0;
    let mut lines = Vec::new();
    for (index, line) in text.split('\n').enumerate() {
        let number = index + 1;
        total_lines = number;
        lines.push(SourceLine {
            number,
            text: line.trim_end_matches('\r').to_string(),
        });
    }
    if text.ends_with('\n') {
        // A trailing newline does not start an extra line.
        lines.pop();
        total_lines = total_lines.saturating_sub(1);
    }
    file.total_lines = total_lines;
    let clamped = match window {
        Some(window) => {
            if window.start > total_lines.max(1) {
                return Err(GitHubError::InvalidRequest(format!(
                    "line {} is beyond the {} lines in `{}`",
                    window.start, total_lines, file.path
                )));
            }
            window.clamp_to(total_lines, limits.max_lines)
        }
        None => {
            let end = total_lines.min(limits.max_lines);
            super::reference::ClampedWindow {
                start: 1,
                end: end.max(1),
                clamped: total_lines > limits.max_lines,
            }
        }
    };
    if clamped.clamped {
        file.truncated = true;
        file.evidence.note(format!(
            "the window was clamped to lines {}-{} of {total_lines}",
            clamped.start, clamped.end
        ));
    }
    if clamped.start != 1 || clamped.end != total_lines.max(1) {
        // The window is not the whole file, so this answer is a partial view of it
        // even when the window itself was exactly what the caller asked for.
        file.truncated = true;
        file.evidence.note(format!(
            "lines {}-{} of {total_lines} are included; the rest of the file was not returned",
            clamped.start, clamped.end
        ));
    }
    file.evidence.line_range = Some(super::resource::line_range(clamped.start, clamped.end));
    file.start_line = Some(clamped.start);
    file.end_line = Some(clamped.end);
    file.lines = lines
        .into_iter()
        .filter(|line| line.number >= clamped.start && line.number <= clamped.end)
        .collect();
    file.text = text;
    if declared_size > file.total_bytes as u64 {
        file.evidence.note(format!(
            "the API declared {declared_size} bytes and {} were decoded",
            file.total_bytes
        ));
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_round_trips_and_refuses_noise() {
        for text in ["", "a", "ab", "abc", "abcd", "line 1\nline 2\n"] {
            let encoded = tests_support::encode_base64(text.as_bytes());
            assert_eq!(
                decode_base64(&encoded).unwrap(),
                text.as_bytes().to_vec(),
                "{text:?}"
            );
        }
        assert!(decode_base64("abc").is_err());
        assert!(decode_base64("====").is_err());
        assert!(decode_base64("a===").is_err());
        assert_eq!(decode_base64("bGluZSAxCg==").unwrap(), b"line 1\n".to_vec());
    }

    #[test]
    fn a_link_header_yields_only_the_next_page() {
        let mut headers = Headers::default();
        headers.push(
            "link",
            "<https://api.github.com/x?page=3>; rel=\"next\", <https://api.github.com/x?page=9>; rel=\"last\"",
        );
        assert_eq!(next_page(&headers), Some(3));
        let mut headers = Headers::default();
        headers.push("link", "<https://api.github.com/x?page=9>; rel=\"last\"");
        assert_eq!(next_page(&headers), None);
        assert_eq!(next_page(&Headers::default()), None);
    }

    #[test]
    fn a_rate_limit_header_block_is_optional() {
        assert!(rate_limit(&Headers::default()).is_none());
        let mut headers = Headers::default();
        headers.push("x-ratelimit-remaining", "0");
        headers.push("x-ratelimit-reset", "1800000000");
        let parsed = rate_limit(&headers).unwrap();
        assert!(parsed.is_exhausted());
        assert_eq!(parsed.reset, Some(1_800_000_000));
        assert_eq!(parsed.limit, None);
    }

    #[test]
    fn a_remote_message_is_sanitized_and_bounded() {
        assert_eq!(
            sanitized_message(r#"{"message":"Not Found"}"#),
            Some("Not Found".to_string())
        );
        assert_eq!(sanitized_message("<html>no</html>"), None);
        let long = format!(r#"{{"message":"{}"}}"#, "a".repeat(500));
        assert!(sanitized_message(&long).unwrap().chars().count() <= MESSAGE_LIMIT);
        assert_eq!(
            sanitized_message("{\"message\":\"a\\u0000b\"}"),
            Some("a b".to_string())
        );
    }

    #[test]
    fn a_tree_entry_mode_120000_is_a_symlink() {
        assert_eq!(tree_kind("blob", Some("120000")), TreeKind::Symlink);
        assert_eq!(tree_kind("blob", Some("100644")), TreeKind::File);
        assert_eq!(tree_kind("tree", None), TreeKind::Directory);
        assert_eq!(tree_kind("commit", None), TreeKind::Submodule);
        assert_eq!(
            tree_kind("weird", None),
            TreeKind::Other("weird".to_string())
        );
    }
}
