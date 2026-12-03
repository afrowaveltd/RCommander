//! Staged artifact download (Phase 37.5).
//!
//! Download a bounded inert artifact into a separately authorized workspace.
//! Scope checks bracket a network exchange and an atomic local placement.

use crate::contracts::{CacheState, ResearchError, ResearchLimits, SourceReference};
use crate::service::{ResearchService, transport_error};
use rc_core::staged_output::{self as destination, Directory, StagedFile};
use rc_network::egress::{
    DownloadEffect, EgressAccess, EgressDenial, EgressError, EgressRequest, WebOperation,
};
use rc_network::http::{HttpError, HttpErrorKind, StreamControl};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// What to do when the final file already exists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Overwrite {
    /// Refuse and report the existing file. The default, because a silent
    /// replacement of a downloaded artifact is how a verified file is lost.
    Refuse,
    /// Replace it, but only after the new bytes are complete and verified.
    Replace,
    /// Keep the existing file and add `-1`, `-2`, … to the new name.
    Rename,
}

/// One download the caller has authorized.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DownloadSpec {
    /// URL to retrieve.
    pub url: String,
    /// Directory the file must end up in. It must already exist.
    pub directory: PathBuf,
    /// File name to use instead of the one derived from the URL.
    pub file_name: Option<String>,
    pub overwrite: Overwrite,
    /// Expected SHA-256 of the body, lowercase or uppercase hex.
    pub expected_sha256: Option<String>,
    /// Most bytes accepted; the transfer is stopped at this size.
    pub max_bytes: u64,
}

impl DownloadSpec {
    /// A spec that refuses to overwrite and accepts up to 64 MiB.
    pub fn new(url: impl Into<String>, directory: impl Into<PathBuf>) -> DownloadSpec {
        DownloadSpec {
            url: url.into(),
            directory: directory.into(),
            file_name: None,
            overwrite: Overwrite::Refuse,
            expected_sha256: None,
            max_bytes: 64 * 1024 * 1024,
        }
    }

    pub fn with_name(mut self, name: impl Into<String>) -> Self {
        self.file_name = Some(name.into());
        self
    }

    pub fn with_overwrite(mut self, overwrite: Overwrite) -> Self {
        self.overwrite = overwrite;
        self
    }

    pub fn with_checksum(mut self, sha256: impl Into<String>) -> Self {
        self.expected_sha256 = Some(sha256.into());
        self
    }

    pub fn with_max_bytes(mut self, bytes: u64) -> Self {
        self.max_bytes = bytes;
        self
    }
}

/// A completed, verified download.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DownloadedArtifact {
    /// Where the bytes were retrieved from, with the evidence that proves it.
    pub source: SourceReference,
    /// Final path of the file inside the approved directory.
    pub path: PathBuf,
    /// SHA-256 of the bytes as written, lowercase hex.
    pub sha256: String,
    /// Size in bytes.
    pub bytes: u64,
    /// `Content-Type` the server declared, when it declared one.
    pub content_type: Option<String>,
    /// Result of comparing with an expected checksum, when one was given.
    pub checksum_matches: Option<bool>,
    /// True when the file name had to be adjusted (collision or unsafe name).
    pub renamed: bool,
    /// Honest notes: the file is data, not an approved program.
    pub limitations: Vec<String>,
}

/// Why a download did not produce a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DownloadError {
    /// The request itself is invalid.
    Invalid(String),
    /// The destination directory is not usable.
    Destination(String),
    /// A workspace or local policy refused the requested destination.
    DestinationDenied(String),
    /// The server answered with something other than a document.
    Refused(String),
    /// The transfer was cancelled; the partial file was removed.
    Cancelled,
    /// The transfer stopped before it completed.
    Interrupted(String),
    /// The body was larger than the limit.
    TooLarge,
    /// The bytes did not match the expected checksum; nothing was placed.
    ChecksumMismatch { expected: String, actual: String },
    /// A file with that name exists and the spec says not to replace it.
    Exists(PathBuf),
    /// Authorization or transport failure.
    Research(ResearchError),
}

impl DownloadError {
    /// Stable machine-readable code.
    pub fn code(&self) -> &str {
        match self {
            DownloadError::Invalid(_) => "download.invalid",
            DownloadError::Destination(_) => "download.destination",
            DownloadError::DestinationDenied(_) => "download.destination_denied",
            DownloadError::Refused(_) => "download.refused",
            DownloadError::Cancelled => "download.cancelled",
            DownloadError::Interrupted(_) => "download.interrupted",
            DownloadError::TooLarge => "download.too_large",
            DownloadError::ChecksumMismatch { .. } => "download.checksum_mismatch",
            DownloadError::Exists(_) => "download.exists",
            DownloadError::Research(error) => error.code(),
        }
    }
}

impl std::fmt::Display for DownloadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DownloadError::Invalid(message) => f.write_str(message),
            DownloadError::Destination(message) | DownloadError::DestinationDenied(message) => {
                f.write_str(message)
            }
            DownloadError::Refused(message) => f.write_str(message),
            DownloadError::Cancelled => f.write_str("the download was cancelled"),
            DownloadError::Interrupted(message) => f.write_str(message),
            DownloadError::TooLarge => {
                f.write_str("the artifact is larger than the accepted limit")
            }
            DownloadError::ChecksumMismatch { expected, actual } => {
                write!(f, "the checksum is {actual}, expected {expected}")
            }
            DownloadError::Exists(path) => {
                write!(f, "{} already exists", path.display())
            }
            DownloadError::Research(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for DownloadError {}

impl From<ResearchError> for DownloadError {
    fn from(error: ResearchError) -> Self {
        match error {
            ResearchError::Cancelled => DownloadError::Cancelled,
            ResearchError::TooLarge => DownloadError::TooLarge,
            other => DownloadError::Research(other),
        }
    }
}

/// Reduce a server-supplied or URL-derived name to one safe path component.
///
/// The result never contains a separator, never starts with a dot and never names
/// a Windows device, so it cannot escape the directory it is joined to.
pub fn safe_file_name(raw: &str, fallback: &str) -> String {
    let last = raw
        .rsplit(['/', '\\'])
        .find(|part| !part.trim().is_empty())
        .unwrap_or(fallback);
    let mut out = String::with_capacity(last.len());
    for character in last.chars() {
        if character.is_alphanumeric()
            || matches!(character, '.' | '-' | '_' | '+' | '(' | ')' | ' ')
        {
            out.push(character);
        } else {
            out.push('_');
        }
    }
    let trimmed = out.trim_matches(['.', ' ']).to_string();
    let mut name = if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed
    };
    // Reserved device names would be unusable on Windows and confusing elsewhere.
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    ) {
        name = format!("_{name}");
    }
    if name.chars().count() > 150 {
        let truncated: String = name.chars().take(150).collect();
        name = truncated;
    }
    name
}

/// The file name a URL or `Content-Disposition` suggests.
pub fn suggested_name(url: &str, content_disposition: Option<&str>) -> String {
    if let Some(name) = content_disposition.and_then(file_name_from_disposition) {
        return name;
    }
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let last = path.rsplit('/').next().unwrap_or_default();
    safe_file_name(last, "download")
}

/// The `filename=` parameter of a `Content-Disposition` header.
fn file_name_from_disposition(value: &str) -> Option<String> {
    let lower = value.to_ascii_lowercase();
    let index = lower.find("filename=")?;
    let rest = &value[index + "filename=".len()..];
    let rest = rest
        .strip_prefix('"')
        .map_or(rest, |quoted| quoted.split('"').next().unwrap_or(quoted));
    let candidate = rest.split(';').next().unwrap_or(rest).trim();
    (!candidate.is_empty()).then(|| safe_file_name(candidate, "download"))
}

struct DownloadDestination<'a> {
    workspace: &'a Directory,
    directory: &'a Directory,
}

impl DownloadDestination<'_> {
    fn recheck(&self) -> Result<(), DownloadError> {
        if !self.directory.path().starts_with(self.workspace.path()) {
            return Err(DownloadError::DestinationDenied(
                "destination is outside the approved workspace".into(),
            ));
        }
        self.workspace.recheck().map_err(destination_error)?;
        self.directory.recheck().map_err(destination_error)
    }
}

impl ResearchService {
    /// Bind an owner-selected workspace. Each download still requires local
    /// create/write policy and its own network grant. Replacement also requires
    /// delete permission for the chosen name.
    pub fn with_download_workspace(mut self, root: &Path) -> Result<Self, DownloadError> {
        self.download_workspace = Some(Directory::open(root).map_err(destination_error)?);
        Ok(self)
    }

    /// Download and atomically place one artifact inside the authorized workspace.
    pub fn download(
        &self,
        spec: &DownloadSpec,
        control: &StreamControl,
    ) -> Result<DownloadedArtifact, DownloadError> {
        self.download_observed(spec, control, |_| {})
    }

    fn download_observed(
        &self,
        spec: &DownloadSpec,
        control: &StreamControl,
        mut staged_bytes: impl FnMut(u64),
    ) -> Result<DownloadedArtifact, DownloadError> {
        if spec.max_bytes == 0 {
            return Err(DownloadError::Invalid(
                "a download needs a positive size limit".to_string(),
            ));
        }
        let expected = spec
            .expected_sha256
            .as_deref()
            .map(|value| value.trim().to_ascii_lowercase())
            .map(|value| {
                if value.len() == 64 && value.chars().all(|c| c.is_ascii_hexdigit()) {
                    Ok(value)
                } else {
                    Err(DownloadError::Invalid(
                        "an expected checksum must be 64 hexadecimal characters".to_string(),
                    ))
                }
            })
            .transpose()?;

        let workspace = self.download_workspace.as_ref().ok_or_else(|| {
            DownloadError::DestinationDenied("no download workspace is approved".into())
        })?;
        let root = Directory::open(&spec.directory).map_err(destination_error)?;
        let local = DownloadDestination {
            workspace,
            directory: &root,
        };
        local.recheck()?;
        self.with_download_destination(None, root.path(), DownloadEffect::Create, || ())
            .map_err(local_denial)?;
        let approved_replace = (spec.overwrite == Overwrite::Replace).then(|| {
            spec.file_name.as_deref().map_or_else(
                || suggested_name(&spec.url, None),
                |name| safe_file_name(name, "download"),
            )
        });
        if let Some(name) = &approved_replace {
            self.with_download_destination(
                None,
                &root.path().join(name),
                DownloadEffect::Replace,
                || (),
            )
            .map_err(local_denial)?;
        }

        let request = EgressRequest::parse(WebOperation::Download, &spec.url)
            .map_err(|error| DownloadError::Invalid(error.to_string()))?
            .with_timeout(self.limits().timeout)
            .with_response_limit(spec.max_bytes)
            .with_purpose("download an authorized artifact");
        let authorized = self
            .authorize(request, control)
            .map_err(|error| match error {
                ResearchError::Cancelled => DownloadError::Cancelled,
                other => DownloadError::Research(other),
            })?;
        let grant = authorized.grant_id();
        let access = authorized.access();

        let destination = authorized.destination().normalized();
        let (proxy, environment) = self.proxy_settings();
        let stream = authorized
            .get_stream(proxy, environment, control)
            .map_err(|error| match transport_error(error) {
                ResearchError::Cancelled => DownloadError::Cancelled,
                ResearchError::TooLarge => DownloadError::TooLarge,
                other => DownloadError::Research(other),
            })?;
        let head = stream.head();
        if !head.is_success() {
            return Err(DownloadError::Refused(format!(
                "the server answered HTTP {}",
                head.status
            )));
        }
        let content_type = head.headers.get("content-type").map(str::to_string);
        let revision = head
            .headers
            .get("etag")
            .or_else(|| head.headers.get("last-modified"))
            .map(str::to_string);
        let disposition = head.headers.get("content-disposition").map(str::to_string);
        let name = approved_replace.unwrap_or_else(|| match &spec.file_name {
            Some(name) => safe_file_name(name, "download"),
            None => suggested_name(&spec.url, disposition.as_deref()),
        });
        let reviewed_name =
            destination::join_within(root.path(), &name).map_err(destination_error)?;
        let effect = if spec.overwrite == Overwrite::Replace {
            DownloadEffect::Replace
        } else {
            DownloadEffect::Create
        };
        self.with_download_destination(Some(&access), &reviewed_name, effect, || ())
            .map_err(local_denial)?;

        let mut file = self
            .with_download_destination(Some(&access), root.path(), DownloadEffect::Create, || {
                local.recheck()?;
                if control.is_cancelled() {
                    return Err(DownloadError::Cancelled);
                }
                root.stage().map_err(destination_error)
            })
            .map_err(local_denial)??;

        let mut hasher = Sha256::new();
        let mut bytes = 0_u64;
        stream
            .for_each_chunk(&mut |chunk| {
                file.file().write_all(chunk).map_err(|_| {
                    HttpError::classified(
                        HttpErrorKind::Protocol,
                        "could not write the temporary file",
                    )
                })?;
                hasher.update(chunk);
                bytes += chunk.len() as u64;
                staged_bytes(bytes);
                Ok(())
            })
            .map_err(stream_error)?;
        file.file().sync_all().map_err(destination_error)?;
        let actual = format!("{:x}", hasher.finalize());
        if let Some(expected) = expected.as_deref()
            && expected != actual
        {
            return Err(DownloadError::ChecksumMismatch {
                expected: expected.to_string(),
                actual,
            });
        }

        let final_path =
            self.place_download(&local, &access, &mut file, &name, spec.overwrite, control)?;
        let renamed = final_path.file_name().and_then(|name| name.to_str()) != Some(name.as_str());
        let mut limitations = vec![
            "the artifact was downloaded but not inspected, installed, extracted or executed"
                .to_string(),
            "arriving intact is not proof that the file is trustworthy or correctly licensed"
                .to_string(),
        ];
        if expected.is_some() {
            limitations
                .push("the checksum was compared with the caller's expected value".to_string());
        } else {
            limitations.push("no expected checksum was supplied for comparison".to_string());
        }
        let source = SourceReference {
            requested_url: spec.url.clone(),
            final_url: destination,
            title: None,
            retrieved_at: self.now_public(),
            published: None,
            revision,
            content_hash: actual.clone(),
            status: head.status,
            content_type: content_type.clone(),
            bytes,
            cache: CacheState::Retrieved {
                retrieved_at: self.now_public(),
            },
            grant,
            anchors: Vec::new(),
            license: None,
            limitations: limitations.clone(),
        };
        Ok(DownloadedArtifact {
            source,
            path: final_path,
            sha256: actual,
            bytes,
            content_type,
            checksum_matches: expected.map(|_| true),
            renamed,
            limitations,
        })
    }

    fn place_download(
        &self,
        local: &DownloadDestination<'_>,
        access: &EgressAccess,
        file: &mut StagedFile,
        name: &str,
        overwrite: Overwrite,
        control: &StreamControl,
    ) -> Result<PathBuf, DownloadError> {
        let root = local.directory;
        let replace = overwrite == Overwrite::Replace;
        let effect = if replace {
            DownloadEffect::Replace
        } else {
            DownloadEffect::Create
        };
        for index in 0..1000 {
            let candidate = collision_name(name, index);
            let final_path =
                destination::join_within(root.path(), &candidate).map_err(destination_error)?;
            let result = self
                .with_download_destination(Some(access), &final_path, effect, || {
                    local.recheck()?;
                    if control.is_cancelled() {
                        return Err(DownloadError::Cancelled);
                    }
                    root.commit(file, &candidate, replace).map_err(|error| {
                        if error.kind() == io::ErrorKind::AlreadyExists {
                            DownloadError::Exists(final_path.clone())
                        } else {
                            destination_error(error)
                        }
                    })
                })
                .map_err(local_denial)?;
            match result {
                Ok(()) => return Ok(final_path),
                Err(DownloadError::Exists(_)) if overwrite == Overwrite::Rename => continue,
                Err(error) => return Err(error),
            }
        }
        Err(DownloadError::Destination(
            "no free file name was found".into(),
        ))
    }
}

fn collision_name(name: &str, index: usize) -> String {
    if index == 0 {
        return name.to_string();
    }
    let base = Path::new(name);
    let stem = base
        .file_stem()
        .and_then(|part| part.to_str())
        .unwrap_or("download");
    match base.extension().and_then(|part| part.to_str()) {
        Some(extension) => format!("{stem}-{index}.{extension}"),
        None => format!("{stem}-{index}"),
    }
}

fn destination_error(error: io::Error) -> DownloadError {
    DownloadError::Destination(error.to_string())
}

fn local_denial(denial: EgressDenial) -> DownloadError {
    DownloadError::DestinationDenied(denial.to_string())
}

fn stream_error(error: EgressError) -> DownloadError {
    match error {
        EgressError::Transport(error) if error.kind == HttpErrorKind::Cancelled => {
            DownloadError::Cancelled
        }
        EgressError::Transport(error) if error.kind == HttpErrorKind::Budget => {
            DownloadError::TooLarge
        }
        error => DownloadError::Interrupted(error.to_string()),
    }
}

/// A bounded limit set for a download, so a caller cannot ask for unbounded work.
pub fn download_limits(limits: &ResearchLimits, max_bytes: u64) -> ResearchLimits {
    ResearchLimits {
        max_bytes: limits.max_bytes.min(max_bytes),
        ..limits.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_reduced_to_one_safe_component() {
        assert_eq!(safe_file_name("../../etc/passwd", "download"), "passwd");
        assert_eq!(safe_file_name("a/b/c.txt", "download"), "c.txt");
        assert_eq!(safe_file_name("..", "download"), "download");
        assert_eq!(safe_file_name("", "download"), "download");
        assert_eq!(safe_file_name("CON", "download"), "_CON");
        assert_eq!(safe_file_name("name?.zip", "download"), "name_.zip");
        assert_eq!(
            safe_file_name("report (final).pdf", "download"),
            "report (final).pdf"
        );
        // No separator survives, whatever the server sends.
        for hostile in ["a/b", "a\\b", "/abs", "C:\\x\\y", "//x//y"] {
            let name = safe_file_name(hostile, "download");
            assert!(!name.contains('/'), "{hostile} → {name}");
            assert!(!name.contains('\\'), "{hostile} → {name}");
        }
    }

    #[test]
    fn a_name_is_suggested_from_the_url_then_the_disposition() {
        assert_eq!(
            suggested_name("https://example.test/files/artifact-1.2.zip?token=x", None),
            "artifact-1.2.zip"
        );
        assert_eq!(
            suggested_name(
                "https://example.test/download",
                Some("attachment; filename=\"release.tar.gz\"")
            ),
            "release.tar.gz"
        );
        assert_eq!(suggested_name("https://example.test/", None), "download");
        // A disposition cannot inject a path.
        assert_eq!(
            suggested_name(
                "https://example.test/x",
                Some("attachment; filename=\"../escape.sh\"")
            ),
            "escape.sh"
        );
    }

    #[test]
    fn a_name_that_is_a_path_is_refused_when_joined() {
        use destination::join_within;
        let root = Path::new("/tmp/root");
        assert!(join_within(root, "file.bin").is_ok());
        assert!(join_within(root, "../file.bin").is_err());
        assert!(join_within(root, "a/b").is_err());
        assert!(join_within(root, "/etc/passwd").is_err());
        assert!(join_within(root, "..").is_err());
    }

    #[test]
    fn download_limits_never_widen_the_service_limits() {
        let limits = ResearchLimits::default();
        let tightened = download_limits(&limits, 1024);
        assert_eq!(tightened.max_bytes, 1024);
        let wider = download_limits(&limits, u64::MAX);
        assert_eq!(wider.max_bytes, limits.max_bytes);
    }

    #[test]
    fn error_codes_are_stable() {
        assert_eq!(DownloadError::Cancelled.code(), "download.cancelled");
        assert_eq!(
            DownloadError::ChecksumMismatch {
                expected: "a".into(),
                actual: "b".into()
            }
            .code(),
            "download.checksum_mismatch"
        );
        // A cancellation is normalized on the way in, so the caller only has to
        // match one variant.
        assert_eq!(
            DownloadError::from(ResearchError::Cancelled).code(),
            "download.cancelled"
        );
        assert_eq!(
            DownloadError::from(ResearchError::TooLarge).code(),
            "download.too_large"
        );
    }
}

#[cfg(test)]
#[path = "download_tests.rs"]
mod integration;
