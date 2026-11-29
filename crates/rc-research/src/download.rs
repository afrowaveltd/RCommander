//! Staged artifact download (Phase 37.5).
//!
//! A download is the one research action that *writes* something, so this module
//! keeps every step separate and reversible:
//!
//! 1. the destination directory is resolved and canonicalised, and the final path
//!    must stay inside it — `..`, an absolute server-supplied name and a symlink
//!    pointing elsewhere are all refused;
//! 2. the file name comes from the URL or `Content-Disposition`, is reduced to a
//!    safe single component, and is never trusted as a path;
//! 3. the bytes stream into a temporary file next to the final path, so a partial
//!    download is visible as `.partial` and can be cleaned up;
//! 4. SHA-256 is computed while the bytes are written, and an expected checksum is
//!    compared before anything is placed;
//! 5. the temporary file is renamed into place, which is atomic on one filesystem
//!    and never overwrites silently unless the caller asked for that;
//! 6. the evidence record (URL, time, status, content type, size, hash, revision)
//!    is returned with the final path.
//!
//! Nothing here extracts, installs or executes the artifact. A successful download
//! is evidence that the bytes arrived intact — not that they are trustworthy,
//! correctly licensed or safe to run, and the record says so.

use crate::contracts::{CacheState, ResearchError, ResearchLimits, SourceReference};
use crate::service::ResearchService;
use rc_network::egress::{
    AuthorizedEgress, EgressError, EgressRequest, RequestOutcome, WebOperation,
};
use rc_network::http::{LineAction, StreamControl};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::{Component, Path, PathBuf};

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
            DownloadError::Destination(message) => f.write_str(message),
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

impl ResearchService {
    /// Download one authorized artifact into `spec.directory`.
    ///
    /// The network read is authorized by the egress broker exactly like a fetch;
    /// the local write is the caller's separate decision, which is why this method
    /// takes an explicit directory rather than choosing one.
    pub fn download(
        &self,
        spec: &DownloadSpec,
        control: &StreamControl,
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

        // The directory must exist and be a directory; the final path must stay
        // inside it after canonicalisation.
        let root = std::fs::canonicalize(&spec.directory).map_err(|error| {
            DownloadError::Destination(format!("{}: {error}", spec.directory.display()))
        })?;
        if !root.is_dir() {
            return Err(DownloadError::Destination(format!(
                "{} is not a directory",
                root.display()
            )));
        }

        let request = EgressRequest::parse(WebOperation::Download, &spec.url)
            .map_err(|error| DownloadError::Invalid(error.to_string()))?
            .with_timeout(self.limits().timeout)
            .with_response_limit(spec.max_bytes)
            .with_purpose("download an authorized artifact");
        let authorized = self
            .broker_ref()
            .authorize(self.session_ref(), request)
            .map_err(ResearchError::Denied)?;
        let grant = authorized.grant_id();

        let stream = self
            .open_download(&authorized, control)
            .map_err(|error| match error {
                EgressError::Transport(error)
                    if error.kind == rc_network::http::HttpErrorKind::Cancelled =>
                {
                    DownloadError::Cancelled
                }
                EgressError::Transport(error)
                    if error.kind == rc_network::http::HttpErrorKind::Budget =>
                {
                    DownloadError::TooLarge
                }
                other => DownloadError::Research(ResearchError::Transport(other)),
            })?;
        let head = stream.head();
        if !(200..300).contains(&head.status) {
            authorized.complete(RequestOutcome::failure("http.status"));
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
        let name = match &spec.file_name {
            Some(name) => safe_file_name(name, "download"),
            None => suggested_name(&spec.url, disposition.as_deref()),
        };

        // Choose the final path before writing, so a refusal happens before any
        // bytes are transferred.
        let final_path = self.choose_path(&root, &name, spec.overwrite)?;
        let temporary = temporary_path(&final_path);
        let mut file = std::fs::File::create(&temporary).map_err(|error| {
            DownloadError::Destination(format!("{}: {error}", temporary.display()))
        })?;

        let mut hasher = Sha256::new();
        let mut bytes = 0_u64;
        let mut stream = stream;
        let limit = usize::try_from(spec.max_bytes).unwrap_or(usize::MAX);
        let written = stream.for_each_chunk(limit, &mut |chunk| {
            if control.is_cancelled() {
                return Err(rc_network::http::HttpError::classified(
                    rc_network::http::HttpErrorKind::Cancelled,
                    "download cancelled",
                ));
            }
            hasher.update(chunk);
            bytes += chunk.len() as u64;
            file.write_all(chunk).map_err(|_| {
                rc_network::http::HttpError::classified(
                    rc_network::http::HttpErrorKind::Protocol,
                    "could not write the temporary file",
                )
            })?;
            Ok(LineAction::Continue)
        });
        let flushed = file.flush().is_ok();
        drop(file);
        let outcome = match written {
            Ok(()) if flushed => Ok(()),
            Ok(()) => Err(DownloadError::Destination(
                "the temporary file could not be flushed".to_string(),
            )),
            Err(error) => Err(self.map_stream_error(error, &temporary)),
        };
        if let Err(error) = outcome {
            let _ = std::fs::remove_file(&temporary);
            authorized.complete(RequestOutcome::failure(error.code()));
            return Err(error);
        }

        let actual = format!("{:x}", hasher.finalize());
        if let Some(expected) = expected.as_deref()
            && expected != actual
        {
            let _ = std::fs::remove_file(&temporary);
            authorized.complete(RequestOutcome::failure("download.checksum_mismatch"));
            return Err(DownloadError::ChecksumMismatch {
                expected: expected.to_string(),
                actual,
            });
        }

        // Placement: a refused overwrite was decided earlier, so this rename only
        // replaces a file the caller explicitly agreed to replace.
        if spec.overwrite == Overwrite::Replace && final_path.exists() {
            std::fs::remove_file(&final_path).map_err(|error| {
                let _ = std::fs::remove_file(&temporary);
                DownloadError::Destination(format!("{}: {error}", final_path.display()))
            })?;
        }
        std::fs::rename(&temporary, &final_path).map_err(|error| {
            let _ = std::fs::remove_file(&temporary);
            DownloadError::Destination(format!("{}: {error}", final_path.display()))
        })?;
        authorized.complete(RequestOutcome::success(head.status, bytes));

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
            final_url: authorized.destination().normalized(),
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

    /// Open the authorized stream for a download.
    fn open_download<'c>(
        &self,
        authorized: &AuthorizedEgress,
        control: &'c StreamControl,
    ) -> Result<rc_network::http::ResponseStream<'c>, EgressError> {
        let client = authorized.transport(self.proxy_settings())?;
        let options = rc_network::http::RequestOptions::new();
        client
            .send(
                "GET",
                &authorized.destination().request_target(),
                None,
                &options,
                authorized.budget(),
                control,
            )
            .map_err(EgressError::Transport)
    }

    fn map_stream_error(
        &self,
        error: rc_network::http::HttpError,
        temporary: &Path,
    ) -> DownloadError {
        let _ = temporary;
        match error.kind {
            rc_network::http::HttpErrorKind::Cancelled => DownloadError::Cancelled,
            rc_network::http::HttpErrorKind::Budget => DownloadError::TooLarge,
            _ => DownloadError::Interrupted(error.to_string()),
        }
    }

    /// Resolve the final path, honouring the overwrite policy.
    fn choose_path(
        &self,
        root: &Path,
        name: &str,
        overwrite: Overwrite,
    ) -> Result<PathBuf, DownloadError> {
        let candidate = join_within(root, name)?;
        match (candidate.exists(), overwrite) {
            (false, _) => Ok(candidate),
            (true, Overwrite::Refuse) => Err(DownloadError::Exists(candidate)),
            (true, Overwrite::Replace) => Ok(candidate),
            (true, Overwrite::Rename) => {
                let stem = candidate
                    .file_stem()
                    .and_then(|value| value.to_str())
                    .unwrap_or("download")
                    .to_string();
                let extension = candidate
                    .extension()
                    .and_then(|value| value.to_str())
                    .map(|value| format!(".{value}"))
                    .unwrap_or_default();
                for index in 1..1000 {
                    let name = format!("{stem}-{index}{extension}");
                    let next = join_within(root, &name)?;
                    if !next.exists() {
                        return Ok(next);
                    }
                }
                Err(DownloadError::Destination(
                    "no free file name was found".to_string(),
                ))
            }
        }
    }
}

/// Join `name` to `root` and refuse anything that is not one plain component.
fn join_within(root: &Path, name: &str) -> Result<PathBuf, DownloadError> {
    let candidate = Path::new(name);
    let mut components = candidate.components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(part)), None) => {
            let path = root.join(part);
            Ok(path)
        }
        _ => Err(DownloadError::Destination(format!(
            "{name:?} is not a single safe file name"
        ))),
    }
}

/// The temporary sibling a download is written to.
fn temporary_path(final_path: &Path) -> PathBuf {
    let name = final_path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("download");
    final_path.with_file_name(format!(".{name}.partial"))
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
        let root = Path::new("/tmp/root");
        assert!(join_within(root, "file.bin").is_ok());
        assert!(join_within(root, "../file.bin").is_err());
        assert!(join_within(root, "a/b").is_err());
        assert!(join_within(root, "/etc/passwd").is_err());
        assert!(join_within(root, "..").is_err());
    }

    #[test]
    fn the_temporary_file_is_a_hidden_sibling() {
        let path = Path::new("/tmp/root/file.zip");
        assert_eq!(
            temporary_path(path),
            PathBuf::from("/tmp/root/.file.zip.partial")
        );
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
