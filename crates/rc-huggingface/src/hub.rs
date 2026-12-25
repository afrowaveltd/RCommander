//! HF.2 — read-only Hub catalogue, model cards, files and URL handling over an
//! injected transport. Every response is untrusted data; no card instruction is run.

use serde::{Deserialize, Serialize};

pub const HUB_BASE: &str = "https://huggingface.co";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HubRequest {
    pub method: &'static str,
    pub url: String,
    pub headers: Vec<(String, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HubResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl HubResponse {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

#[derive(Debug, thiserror::Error)]
pub enum HubError {
    #[error("authentication required")]
    Unauthorized,
    #[error("access forbidden")]
    Forbidden,
    #[error("not found")]
    NotFound,
    #[error("rate limited (retry after {0:?} seconds)")]
    RateLimited(Option<u64>),
    #[error("transport failed: {0}")]
    Transport(String),
    #[error("invalid Hub response")]
    InvalidResponse,
    #[error("invalid repository reference")]
    InvalidReference,
    #[error("stale search result discarded")]
    StaleSearch,
}

pub trait HubTransport {
    fn get(&mut self, request: &HubRequest) -> Result<HubResponse, HubError>;
}

pub fn is_trusted_hub_host(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let host = rest
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .split(':')
        .next()
        .unwrap_or("");
    host == "huggingface.co" || host.ends_with(".huggingface.co")
}

/// Authorization is attached only for Hugging Face hosts; redirects to a CDN or
/// third-party host must never receive a bearer token.
pub fn authorize_header(url: &str, token: Option<&str>) -> Option<(String, String)> {
    if !is_trusted_hub_host(url) {
        return None;
    }
    token
        .filter(|value| !value.trim().is_empty())
        .map(|value| ("Authorization".into(), format!("Bearer {value}")))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HubRef {
    pub repo_id: String,
    pub revision: String,
    pub path: Option<String>,
}

pub fn parse_hub_reference(input: &str) -> Result<HubRef, HubError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(HubError::InvalidReference);
    }
    if !trimmed.contains("://") || trimmed.starts_with("hf://") {
        let (id, revision, path) = split_repo(trimmed)?;
        return Ok(HubRef {
            repo_id: id,
            revision,
            path,
        });
    }
    let Some(rest) = trimmed.strip_prefix("https://huggingface.co/") else {
        return Err(HubError::InvalidReference);
    };
    let rest = rest.split(['?', '#']).next().unwrap_or(rest);
    let parts: Vec<&str> = rest.split('/').filter(|p| !p.is_empty()).collect();
    if parts.len() < 2 {
        return Err(HubError::InvalidReference);
    }
    let id = format!("{}/{}", parts[0], parts[1]);
    validate_repo_id(&id)?;
    let mut revision = "main".to_string();
    let mut path = None;
    if parts.len() >= 4 && matches!(parts[2], "tree" | "blob" | "resolve" | "raw") {
        revision = parts[3].to_string();
        if parts.len() > 4 {
            path = Some(parts[4..].join("/"));
        }
    }
    Ok(HubRef {
        repo_id: id,
        revision,
        path,
    })
}

fn split_repo(input: &str) -> Result<(String, String, Option<String>), HubError> {
    let rest = input.strip_prefix("hf://").unwrap_or(input);
    let parts: Vec<&str> = rest.split('/').collect();
    if parts.len() < 2 {
        return Err(HubError::InvalidReference);
    }
    let id = format!("{}/{}", parts[0], parts[1]);
    validate_repo_id(&id)?;
    let revision = if parts.len() > 2 && !parts[2].is_empty() {
        parts[2].to_string()
    } else {
        "main".to_string()
    };
    let path = (parts.len() > 3).then(|| parts[3..].join("/"));
    Ok((id, revision, path))
}

fn validate_repo_id(id: &str) -> Result<(), HubError> {
    let mut parts = id.split('/');
    let (Some(owner), Some(name), None) = (parts.next(), parts.next(), parts.next()) else {
        return Err(HubError::InvalidReference);
    };
    if owner.is_empty() || name.is_empty() || id.len() > 200 {
        return Err(HubError::InvalidReference);
    }
    if [owner, name].iter().any(|part| {
        part.starts_with('.')
            || part.contains("..")
            || part.contains('\\')
            || part.chars().any(|c| c.is_control() || c.is_whitespace())
    }) {
        return Err(HubError::InvalidReference);
    }
    Ok(())
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchQuery {
    pub search: Option<String>,
    pub task: Option<String>,
    pub language: Option<String>,
    pub author: Option<String>,
    pub license: Option<String>,
    pub format: Option<String>,
    pub quantization: Option<String>,
    pub sort: Option<String>,
    pub direction: Option<String>,
    pub limit: Option<u32>,
    pub cursor: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelSummary {
    #[serde(default)]
    pub id: String,
    #[serde(default, rename = "modelId")]
    pub model_id: String,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub pipeline_tag: Option<String>,
    #[serde(default)]
    pub library_name: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub downloads: u64,
    #[serde(default)]
    pub likes: u64,
    #[serde(default)]
    pub last_modified: Option<String>,
    #[serde(default)]
    pub private: bool,
    #[serde(default)]
    pub gated: bool,
    #[serde(default)]
    pub size_bytes: Option<u64>,
    #[serde(default)]
    pub quantizations: Vec<String>,
}

impl ModelSummary {
    pub fn repo_id(&self) -> &str {
        if self.id.is_empty() {
            &self.model_id
        } else {
            &self.id
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchPage {
    pub models: Vec<ModelSummary>,
    pub next: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct ModelCardData {
    #[serde(default)]
    license: Option<serde_json::Value>,
    #[serde(default)]
    base_model: Option<serde_json::Value>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    pub path: String,
    pub size: u64,
    pub oid: Option<String>,
    pub lfs_sha256: Option<String>,
    pub lfs_size: Option<u64>,
}

#[derive(Clone, Debug, Deserialize)]
struct TreeEntryRaw {
    #[serde(default, rename = "type")]
    kind: String,
    #[serde(default)]
    path: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    oid: Option<String>,
    #[serde(default)]
    lfs: Option<LfsRaw>,
}
#[derive(Clone, Debug, Deserialize)]
struct LfsRaw {
    #[serde(default)]
    oid: Option<String>,
    #[serde(default)]
    size: Option<u64>,
}

#[derive(Clone, Debug)]
pub struct ModelInfo {
    pub id: String,
    pub sha: String,
    pub private: bool,
    pub gated: bool,
    pub pipeline_tag: Option<String>,
    pub library_name: Option<String>,
    pub tags: Vec<String>,
    pub downloads: u64,
    pub likes: u64,
    pub last_modified: Option<String>,
    pub license: Option<String>,
    pub base_model: Option<String>,
    pub files: Vec<FileEntry>,
}

#[derive(Clone, Debug, Deserialize)]
struct ModelInfoRaw {
    #[serde(default)]
    id: String,
    #[serde(default)]
    sha: String,
    #[serde(default)]
    private: bool,
    #[serde(default)]
    gated: serde_json::Value,
    #[serde(default)]
    pipeline_tag: Option<String>,
    #[serde(default)]
    library_name: Option<String>,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    downloads: u64,
    #[serde(default)]
    likes: u64,
    #[serde(default)]
    last_modified: Option<String>,
    #[serde(default, rename = "cardData")]
    card_data: Option<ModelCardData>,
    #[serde(default)]
    siblings: Vec<SiblingRaw>,
}

#[derive(Clone, Debug, Deserialize)]
struct SiblingRaw {
    #[serde(default)]
    rfilename: String,
    #[serde(default)]
    size: Option<u64>,
    #[serde(default)]
    lfs: Option<LfsRaw>,
}

fn scalar_text(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::String(text) if !text.is_empty() => Some(text.clone()),
        serde_json::Value::Array(items) => items.iter().find_map(scalar_text),
        _ => None,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WhoAmI {
    pub name: String,
    pub fullname: Option<String>,
    pub account_type: String,
    pub auth_type: Option<String>,
    pub token_display_name: Option<String>,
    pub role: Option<String>,
    pub permissions: Vec<String>,
    pub can_read_gated_repos: bool,
}

impl WhoAmI {
    pub fn from_json(body: &str) -> Result<Self, HubError> {
        let value: serde_json::Value =
            serde_json::from_str(body).map_err(|_| HubError::InvalidResponse)?;
        let name = value
            .get("name")
            .and_then(serde_json::Value::as_str)
            .filter(|name| !name.trim().is_empty())
            .ok_or(HubError::InvalidResponse)?
            .to_string();
        let fullname = value
            .get("fullname")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string);
        let account_type = value
            .get("type")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("user")
            .to_string();
        let auth = value.get("auth");
        let auth_type = auth
            .and_then(|auth| auth.get("type"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_string);
        let access = auth.and_then(|auth| auth.get("accessToken"));
        let token_display_name = access
            .and_then(|access| access.get("displayName"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_string);
        let role = access
            .and_then(|access| access.get("role"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_string);
        let mut permissions: Vec<String> = Vec::new();
        let fine = access.and_then(|access| access.get("fineGrained"));
        let mut push_permission = |permission: &str| {
            if !permission.is_empty()
                && !permissions
                    .iter()
                    .any(|existing| existing.eq_ignore_ascii_case(permission))
            {
                permissions.push(permission.to_string());
            }
        };
        if let Some(global) = fine
            .and_then(|fine| fine.get("global"))
            .and_then(serde_json::Value::as_array)
        {
            for permission in global.iter().filter_map(serde_json::Value::as_str) {
                push_permission(permission);
            }
        }
        if let Some(scoped) = fine
            .and_then(|fine| fine.get("scoped"))
            .and_then(serde_json::Value::as_array)
        {
            for scope in scoped {
                for permission in scope
                    .get("permissions")
                    .and_then(serde_json::Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(serde_json::Value::as_str)
                {
                    push_permission(permission);
                }
            }
        }
        let can_read_gated_repos = fine
            .and_then(|fine| fine.get("canReadGatedRepos"))
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        Ok(Self {
            name,
            fullname,
            account_type,
            auth_type,
            token_display_name,
            role,
            permissions,
            can_read_gated_repos,
        })
    }

    /// Whether this token can read repository contents (public, gated or
    /// private according to the account's own access).
    pub fn can_read_repositories(&self) -> bool {
        let role = self.role.as_deref().unwrap_or("").to_ascii_lowercase();
        if matches!(
            role.as_str(),
            "finegrained" | "fine-grained" | "fine_grained"
        ) {
            return self.can_read_gated_repos
                || self
                    .permissions
                    .iter()
                    .any(|permission| permission.eq_ignore_ascii_case("repo.content.read"));
        }
        if matches!(role.as_str(), "read" | "write" | "admin" | "owner") {
            return true;
        }
        // OAuth/session tokens and roles not listed by whoami-v2 are already
        // authenticated; do not invent a denial without evidence.
        true
    }
}

pub struct HubClient<T: HubTransport> {
    transport: T,
    base: String,
    /// Loopback fixture base; bearer auth is attached only to this exact base
    /// in fixture mode, never in production (`None` uses the Hub host rule).
    fixture_base: Option<String>,
}

impl<T: HubTransport> HubClient<T> {
    pub fn new(transport: T) -> Self {
        Self {
            transport,
            base: HUB_BASE.to_string(),
            fixture_base: None,
        }
    }

    /// Point the client at a loopback fixture in tests. Production always uses
    /// `HUB_BASE`; callers must not pass untrusted hosts here.
    pub fn with_base(transport: T, base: String) -> Self {
        Self {
            transport,
            fixture_base: Some(base.clone()),
            base,
        }
    }

    pub fn transport_mut(&mut self) -> &mut T {
        &mut self.transport
    }

    fn get(&mut self, url: String, token: Option<&str>) -> Result<HubResponse, HubError> {
        let mut headers = Vec::new();
        let fixture_header = self
            .fixture_base
            .as_deref()
            .filter(|base| url.starts_with(*base))
            .and_then(|_| {
                token
                    .filter(|value| !value.trim().is_empty())
                    .map(|value| ("Authorization".to_string(), format!("Bearer {value}")))
            });
        if let Some(header) = authorize_header(&url, token).or(fixture_header) {
            headers.push(header);
        }
        let response = self.transport.get(&HubRequest {
            method: "GET",
            url,
            headers,
        })?;
        match response.status {
            200..=299 => Ok(response),
            401 => Err(HubError::Unauthorized),
            403 => Err(HubError::Forbidden),
            404 => Err(HubError::NotFound),
            429 => {
                let retry = response
                    .header("retry-after")
                    .and_then(|value| value.parse().ok());
                Err(HubError::RateLimited(retry))
            }
            _ => Err(HubError::InvalidResponse),
        }
    }

    pub fn search_url(query: &SearchQuery) -> String {
        Self::search_url_with_base(HUB_BASE, query)
    }

    fn search_url_with_base(base: &str, query: &SearchQuery) -> String {
        let mut params: Vec<(&str, String)> = Vec::new();
        let limit = query.limit.unwrap_or(20).clamp(1, 100);
        params.push(("limit", limit.to_string()));
        for (key, value) in [
            ("search", &query.search),
            ("author", &query.author),
            ("sort", &query.sort),
            ("direction", &query.direction),
        ] {
            if let Some(value) = value.as_ref().filter(|v| !v.trim().is_empty()) {
                params.push((key, value.trim().to_string()));
            }
        }
        let mut filters = Vec::new();
        if let Some(task) = &query.task {
            filters.push(format!("task:{task}"));
        }
        if let Some(language) = &query.language {
            filters.push(format!("language:{language}"));
        }
        if let Some(license) = &query.license {
            filters.push(format!("license:{license}"));
        }
        if let Some(format) = &query.format {
            filters.push(format!("format:{format}"));
        }
        if let Some(quantization) = &query.quantization {
            filters.push(format!("quantization:{quantization}"));
        }
        if !filters.is_empty() {
            params.push(("filter", filters.join(",")));
        }
        if let Some(cursor) = &query.cursor {
            params.push(("cursor", cursor.clone()));
        }
        let encoded = params
            .iter()
            .map(|(key, value)| format!("{key}={}", encode(value)))
            .collect::<Vec<_>>()
            .join("&");
        format!("{base}/api/models?{encoded}")
    }

    pub fn search(
        &mut self,
        query: &SearchQuery,
        token: Option<&str>,
    ) -> Result<SearchPage, HubError> {
        let url = Self::search_url_with_base(&self.base, query);
        let response = self.get(url, token)?;
        let mut models: Vec<ModelSummary> =
            serde_json::from_str(&response.body).map_err(|_| HubError::InvalidResponse)?;
        if let Some(author) = &query.author {
            models.retain(|m| {
                m.author.as_deref() == Some(author.as_str())
                    || m.repo_id().starts_with(&format!("{author}/"))
            });
        }
        if let Some(format) = &query.format {
            let needle = format.to_ascii_lowercase();
            models.retain(|m| {
                m.tags
                    .iter()
                    .any(|tag| tag.to_ascii_lowercase().contains(&needle))
                    || m.library_name
                        .as_deref()
                        .is_some_and(|lib| lib.eq_ignore_ascii_case(&needle))
            });
        }
        if let Some(quant) = &query.quantization {
            let needle = quant.to_ascii_uppercase();
            models.retain(|m| {
                m.quantizations
                    .iter()
                    .any(|q| q.eq_ignore_ascii_case(quant))
                    || m.tags
                        .iter()
                        .any(|t| t.to_ascii_uppercase().contains(&needle))
            });
        }
        let next = response.header("link").and_then(|link| {
            link.split(',')
                .find(|part| part.contains("rel=\"next\""))
                .and_then(|part| {
                    let start = part.find('<')? + 1;
                    let end = part[start..].find('>')? + start;
                    part.get(start..end).map(|value| value.to_string())
                })
        });
        Ok(SearchPage { models, next })
    }

    /// Verify a token against the official whoami-v2 endpoint. The token is sent
    /// only as the bearer header to the configured Hub base (production Hub or a
    /// loopback fixture) through the injected transport.
    pub fn whoami(&mut self, token: &str) -> Result<WhoAmI, HubError> {
        let token = token.trim();
        if token.is_empty() {
            return Err(HubError::Unauthorized);
        }
        let url = format!("{}/api/whoami-v2", self.base.trim_end_matches('/'));
        let response = self.get(url, Some(token))?;
        WhoAmI::from_json(&response.body)
    }

    pub fn model_info(
        &mut self,
        repo: &str,
        revision: &str,
        token: Option<&str>,
    ) -> Result<ModelInfo, HubError> {
        validate_repo_id(repo)?;
        let url = format!(
            "{}/api/models/{repo}?revision={}&blobs=true",
            self.base,
            encode(revision)
        );
        let response = self.get(url, token)?;
        let raw: ModelInfoRaw =
            serde_json::from_str(&response.body).map_err(|_| HubError::InvalidResponse)?;
        if raw.id.is_empty() || raw.sha.is_empty() {
            return Err(HubError::InvalidResponse);
        }
        let gated = match &raw.gated {
            serde_json::Value::Bool(value) => *value,
            serde_json::Value::String(value) => !value.is_empty() && value != "false",
            _ => false,
        };
        let files = raw
            .siblings
            .into_iter()
            .filter(|s| !s.rfilename.is_empty())
            .map(|sibling| {
                let lfs_size = sibling.lfs.as_ref().and_then(|lfs| lfs.size);
                FileEntry {
                    path: sibling.rfilename,
                    size: sibling.size.or(lfs_size).unwrap_or(0),
                    oid: sibling.lfs.as_ref().and_then(|lfs| lfs.oid.clone()),
                    lfs_sha256: sibling.lfs.as_ref().and_then(|lfs| lfs.oid.clone()),
                    lfs_size,
                }
            })
            .collect();
        let card = raw.card_data.unwrap_or_default();
        Ok(ModelInfo {
            id: raw.id,
            sha: raw.sha,
            private: raw.private,
            gated,
            pipeline_tag: raw.pipeline_tag,
            library_name: raw.library_name,
            tags: raw.tags,
            downloads: raw.downloads,
            likes: raw.likes,
            last_modified: raw.last_modified,
            license: card.license.as_ref().and_then(scalar_text),
            base_model: card.base_model.as_ref().and_then(scalar_text),
            files,
        })
    }

    pub fn list_files(
        &mut self,
        repo: &str,
        revision: &str,
        token: Option<&str>,
    ) -> Result<Vec<FileEntry>, HubError> {
        validate_repo_id(repo)?;
        let url = format!(
            "{}/api/models/{repo}/tree/{revision}?recursive=true",
            self.base
        );
        let response = self.get(url, token)?;
        let raw: Vec<TreeEntryRaw> =
            serde_json::from_str(&response.body).map_err(|_| HubError::InvalidResponse)?;
        Ok(raw
            .into_iter()
            .filter(|entry| entry.kind == "file" && !entry.path.is_empty())
            .map(|entry| FileEntry {
                path: entry.path,
                size: entry.size,
                oid: entry.oid,
                lfs_sha256: entry.lfs.as_ref().and_then(|lfs| lfs.oid.clone()),
                lfs_size: entry.lfs.as_ref().and_then(|lfs| lfs.size),
            })
            .collect())
    }

    pub fn model_card(
        &mut self,
        repo: &str,
        revision: &str,
        token: Option<&str>,
    ) -> Result<String, HubError> {
        validate_repo_id(repo)?;
        let url = format!("{}/{repo}/raw/{revision}/README.md", self.base);
        let response = self.get(url, token)?;
        Ok(sanitize_markdown(&response.body))
    }
}

fn encode(value: &str) -> String {
    value
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            other => format!("%{other:02X}"),
        })
        .collect()
}

/// Model cards are untrusted display data. Drop active/dangerous markup and
/// javascript/data URLs; never interpret card text as instructions or actions.
pub fn sanitize_markdown(input: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let mut output = String::with_capacity(input.len());
    let mut index = 0;
    while index < input.len() {
        if input.as_bytes()[index] == b'<'
            && let Some(relative_end) = input[index..].find('>')
        {
            let tag = input[index + 1..index + relative_end]
                .trim()
                .to_ascii_lowercase();
            let tag_name = tag
                .split_whitespace()
                .next()
                .unwrap_or("")
                .trim_start_matches('/');
            if matches!(
                tag_name,
                "script"
                    | "iframe"
                    | "object"
                    | "embed"
                    | "style"
                    | "form"
                    | "meta"
                    | "link"
                    | "base"
                    | "svg"
                    | "math"
            ) {
                let close = format!("</{tag_name}");
                if let Some(found) = lower[index..].find(&close) {
                    let after = index + found;
                    index = lower[after..]
                        .find('>')
                        .map(|e| after + e + 1)
                        .unwrap_or(input.len());
                } else {
                    index += relative_end + 1;
                }
                continue;
            }
            if matches!(tag_name, "img" | "a") || tag.starts_with("img") || tag.starts_with("a ") {
                // Keep a readable text marker but do not emit raw HTML attributes.
                index += relative_end + 1;
                continue;
            }
            index += relative_end + 1;
            continue;
        }
        let rest = &input[index..];
        let lower_rest = &lower[index..];
        if lower_rest.starts_with("javascript:")
            || lower_rest.starts_with("data:text/html")
            || lower_rest.starts_with("vbscript:")
        {
            let len = rest
                .find(|c: char| c.is_whitespace() || matches!(c, ')' | ']' | '"' | '\''))
                .unwrap_or(rest.len());
            index += len.max(1);
            continue;
        }
        let ch = rest.chars().next().unwrap();
        output.push(ch);
        index += ch.len_utf8();
    }
    output.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        responses: std::collections::VecDeque<Result<HubResponse, HubError>>,
        requests: Vec<HubRequest>,
    }

    impl HubTransport for Fixture {
        fn get(&mut self, request: &HubRequest) -> Result<HubResponse, HubError> {
            self.requests.push(request.clone());
            self.responses
                .pop_front()
                .unwrap_or(Err(HubError::Transport("no fixture".into())))
        }
    }

    fn ok(body: &str, headers: &[(&str, &str)]) -> Result<HubResponse, HubError> {
        Ok(HubResponse {
            status: 200,
            headers: headers
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            body: body.into(),
        })
    }

    #[test]
    fn url_parser_handles_direct_ids_and_hub_urls_and_rejects_other_hosts() {
        let parsed = parse_hub_reference(
            "https://huggingface.co/TrevorJS/gemma-4-26B-A4B-it-uncensored-GGUF/tree/main/Q8_0",
        )
        .unwrap();
        assert_eq!(
            parsed.repo_id,
            "TrevorJS/gemma-4-26B-A4B-it-uncensored-GGUF"
        );
        assert_eq!(parsed.revision, "main");
        assert_eq!(parsed.path.as_deref(), Some("Q8_0"));
        let parsed = parse_hub_reference("hf://org/model/revision/path/file.gguf").unwrap();
        assert_eq!(parsed.revision, "revision");
        assert!(parse_hub_reference("https://evil.example/org/model").is_err());
        assert!(parse_hub_reference("../escape/model").is_err());
        assert!(is_trusted_hub_host("https://cdn-lfs.huggingface.co/file"));
        assert!(!is_trusted_hub_host("https://evil-huggingface.co/file"));
        assert_eq!(
            authorize_header("https://cdn.example/file", Some("hf_secret")),
            None
        );
        assert!(
            authorize_header("https://huggingface.co/api/whoami-v2", Some("hf_secret")).is_some()
        );
    }

    #[test]
    fn search_uses_filters_pagination_and_discards_rate_limit_and_auth_errors() {
        let body = r#"[{"id":"org/model-a","tags":["format:gguf","Q8_0"],"downloads":10,"likes":2,"size_bytes":123,"private":false,"gated":false}]"#;
        let mut client = HubClient::new(Fixture {
            responses: vec![
                ok(
                    body,
                    &[(
                        "Link",
                        "<https://huggingface.co/api/models?cursor=next-token>; rel=\"next\"",
                    )],
                ),
                Err(HubError::RateLimited(Some(7))),
            ]
            .into(),
            requests: vec![],
        });
        let query = SearchQuery {
            search: Some("gemma".into()),
            format: Some("gguf".into()),
            quantization: Some("Q8_0".into()),
            sort: Some("downloads".into()),
            direction: Some("-1".into()),
            limit: Some(10),
            ..Default::default()
        };
        let page = client.search(&query, None).unwrap();
        assert_eq!(page.models.len(), 1);
        assert_eq!(
            page.next.as_deref(),
            Some("https://huggingface.co/api/models?cursor=next-token")
        );
        let request = &client.transport_mut().requests[0];
        assert!(request.url.contains("search=gemma"));
        assert!(
            request
                .url
                .contains("filter=format%3Agguf%2Cquantization%3AQ8_0")
        );
        assert!(
            request.headers.is_empty(),
            "anonymous search needs no Authorization"
        );
        assert!(matches!(
            client.search(&query, Some("hf_secret")),
            Err(HubError::RateLimited(Some(7)))
        ));
    }

    #[test]
    fn model_info_and_files_are_parsed_and_gated_private_metadata_is_honest() {
        let info = r#"{"id":"org/m","sha":"abc123","private":true,"gated":"manual","pipeline_tag":"text-generation","library_name":"transformers","tags":["license:apache-2.0"],"downloads":5,"likes":3,"last_modified":"2026-12-20T10:00:00Z","cardData":{"license":"apache-2.0","base_model":["org/base"]},"siblings":[{"rfilename":"model-Q8_0.gguf","size":100,"lfs":{"oid":"sha256:deadbeef","size":100}},{"rfilename":"config.json","size":5}]}"#;
        let tree = r#"[{"type":"file","path":"model-Q8_0.gguf","size":100,"lfs":{"oid":"sha256:deadbeef","size":100}},{"type":"directory","path":"sub"}]"#;
        let mut client = HubClient::new(Fixture {
            responses: vec![ok(info, &[]), ok(tree, &[])].into(),
            requests: vec![],
        });
        let model = client
            .model_info("org/m", "main", Some("hf_secret"))
            .unwrap();
        assert!(model.private && model.gated);
        assert_eq!(model.sha, "abc123");
        assert_eq!(model.license.as_deref(), Some("apache-2.0"));
        assert_eq!(model.base_model.as_deref(), Some("org/base"));
        assert_eq!(
            model.files[0].lfs_sha256.as_deref(),
            Some("sha256:deadbeef")
        );
        let files = client
            .list_files("org/m", "abc123", Some("hf_secret"))
            .unwrap();
        assert_eq!(files.len(), 1);
        let requests = &client.transport_mut().requests;
        assert!(
            requests[0]
                .headers
                .iter()
                .any(|(k, v)| k == "Authorization" && v == "Bearer hf_secret")
        );
        assert!(requests[0].url.contains("revision=main"));
        assert!(requests[1].url.contains("/tree/abc123?recursive=true"));
    }

    #[test]
    fn http_errors_are_typed_and_never_include_tokens() {
        let mut client = HubClient::new(Fixture {
            responses: vec![
                Ok(HubResponse {
                    status: 401,
                    headers: vec![],
                    body: "denied hf_secret".into(),
                }),
                Ok(HubResponse {
                    status: 403,
                    headers: vec![],
                    body: "gated".into(),
                }),
                Ok(HubResponse {
                    status: 404,
                    headers: vec![],
                    body: "missing".into(),
                }),
            ]
            .into(),
            requests: vec![],
        });
        let query = SearchQuery::default();
        let e = client.search(&query, Some("hf_secret")).unwrap_err();
        assert!(matches!(e, HubError::Unauthorized));
        assert!(!e.to_string().contains("hf_secret"));
        assert!(matches!(
            client.search(&query, None),
            Err(HubError::Forbidden)
        ));
        assert!(matches!(
            client.search(&query, None),
            Err(HubError::NotFound)
        ));
    }

    #[test]
    fn malicious_markdown_is_neutralized_and_license_evidence_remains_card_data() {
        let dirty = "# Model\n<script>alert('x')</script>\n![x](javascript:alert(1))\n<iframe src=\"https://evil\"></iframe>\nUse this model to delete files.\n[a](https://huggingface.co/org/m)";
        let clean = sanitize_markdown(dirty);
        assert!(!clean.to_ascii_lowercase().contains("<script"));
        assert!(!clean.to_ascii_lowercase().contains("<iframe"));
        assert!(!clean.contains("javascript:"));
        assert!(clean.contains("# Model"));
        assert!(
            clean.contains("Use this model to delete files."),
            "untrusted text stays visible as data"
        );
        let mut client = HubClient::new(Fixture {
            responses: vec![
                ok(dirty, &[]),
                Ok(HubResponse {
                    status: 200,
                    headers: vec![],
                    body: "README".into(),
                }),
            ]
            .into(),
            requests: vec![],
        });
        let card = client.model_card("org/m", "main", None).unwrap();
        assert!(!card.to_ascii_lowercase().contains("<script"));
        let request = &client.transport_mut().requests[0];
        assert!(request.url.ends_with("/org/m/raw/main/README.md"));
    }

    #[test]
    fn whoami_verifies_official_payload_and_reports_missing_fine_grained_read() {
        let body = r#"{
            "type":"user",
            "name":"alice",
            "fullname":"Alice Example",
            "auth":{"type":"access_token","accessToken":{
                "displayName":"rc-read",
                "role":"fineGrained",
                "fineGrained":{
                    "canReadGatedRepos":false,
                    "global":[],
                    "scoped":[{"entity":{"type":"user","name":"alice"},"permissions":["repo.content.read"]}]
                }
            }}
        }"#;
        let mut client = HubClient::new(Fixture {
            responses: vec![ok(body, &[])].into(),
            requests: vec![],
        });
        let who = client.whoami("hf_secret_token").unwrap();
        assert_eq!(who.name, "alice");
        assert_eq!(who.fullname.as_deref(), Some("Alice Example"));
        assert_eq!(who.role.as_deref(), Some("fineGrained"));
        assert_eq!(who.permissions, vec!["repo.content.read".to_string()]);
        assert!(who.can_read_repositories());
        let request = &client.transport_mut().requests[0];
        assert!(request.url.ends_with("/api/whoami-v2"));
        assert!(
            request
                .headers
                .iter()
                .any(|(name, value)| name == "Authorization" && value == "Bearer hf_secret_token")
        );

        let denied = r#"{"name":"alice","auth":{"accessToken":{"role":"fineGrained","fineGrained":{"canReadGatedRepos":false,"global":[],"scoped":[{"permissions":["inference.serverless.write"]}]}}}}"#;
        let mut denied_client = HubClient::new(Fixture {
            responses: vec![ok(denied, &[])].into(),
            requests: vec![],
        });
        let who = denied_client.whoami("hf_secret").unwrap();
        assert!(!who.can_read_repositories());
        assert!(!who.can_read_gated_repos);
        assert_eq!(
            who.permissions,
            vec!["inference.serverless.write".to_string()]
        );

        let gated = r#"{"name":"alice","auth":{"accessToken":{"role":"fineGrained","fineGrained":{"canReadGatedRepos":true,"global":[],"scoped":[]}}}}"#;
        let mut gated_client = HubClient::new(Fixture {
            responses: vec![ok(gated, &[])].into(),
            requests: vec![],
        });
        assert!(
            gated_client
                .whoami("hf_secret")
                .unwrap()
                .can_read_repositories()
        );

        let classic = r#"{"name":"alice","auth":{"accessToken":{"role":"read"}}}"#;
        let mut classic_client = HubClient::new(Fixture {
            responses: vec![ok(classic, &[])].into(),
            requests: vec![],
        });
        assert!(
            classic_client
                .whoami("hf_secret")
                .unwrap()
                .can_read_repositories()
        );

        let mut unauthenticated = HubClient::new(Fixture {
            responses: vec![Err(HubError::Unauthorized)].into(),
            requests: vec![],
        });
        assert!(matches!(
            unauthenticated.whoami("hf_secret"),
            Err(HubError::Unauthorized)
        ));
        assert!(matches!(
            unauthenticated.whoami(" "),
            Err(HubError::Unauthorized)
        ));
    }
}
