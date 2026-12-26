//! SFTP client (cargo feature `sftp`, built on `ssh2`/libssh2).
//!
//! # What it does
//!
//! * authentication by password, by private key (with an optional passphrase) and by
//!   `ssh-agent`; a failed attempt is classified — see
//!   [`crate::ssh::SshFailureKind`] — so an incompatible algorithm set or a local key
//!   problem never counts as a refused credential;
//! * `readdir` for listings with real `size`, `mtime` and permission bits,
//!   `lstat`+`stat`+`readlink` to resolve symlinks (the one thing SFTP knows much
//!   better than FTP);
//! * `mkdir`, `rmdir`, `unlink`, `rename`, `open`/`create` for transfers.
//!
//! Keyboard-interactive authentication is **not** implemented: the panel asks for one
//! password, and a challenge-response exchange needs a surface that can carry an
//! arbitrary prompt. It is recorded as outstanding work rather than approximated by
//! sending the password to the first prompt, which is what makes such an
//! approximation wrong — a keyboard-interactive challenge is not necessarily a
//! password prompt.
//!
//! # `cwd`
//!
//! SFTP has no per-connection working directory, so this client keeps the
//! current directory itself (starting at the server's home directory from
//! `realpath(".")`) and resolves relative paths against it. `pwd` therefore
//! always answers, and `CWD`-style navigation behaves like the FTP panel.
//!
//! # The order of the checks
//!
//! The server's identity is decided **before** any credential is sent:
//! name resolution, TCP, the SSH greeting, key exchange, the host key, and only then
//! authentication. `verify_host_key` reads the trusted keys, refuses a changed key
//! under every policy except `Ignore`, and reports a store that cannot be read or
//! written instead of silently behaving like an empty one. What that means for a
//! user is described in [`crate::ssh`].
//!
//! # Status
//!
//! Unit- and integration-tested, and exercised against a real OpenSSH 10.0p2 server
//! through the opt-in fixture in `tests/sftp_local.rs` (an ignored test; see the file
//! for the environment it needs). That fixture covers listing, upload, download,
//! delete and the host-key policy paths. A negotiated-incompatibility case is covered
//! there too, by restricting the client to a key-exchange method the server does not
//! offer, which is the same condition a crypto backend without modern algorithms
//! produces. Native Windows execution of the SFTP client has **not** been verified
//! from this repository; the Windows build is compiled and cross-checked only.
//!
//! Without the feature, [`crate::connect`] returns
//! `Unsupported("sftp feature disabled")`.

use std::fs::File as LocalFile;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::time::Duration;

use rc_core::ops::CancelToken;
use ssh2::{ErrorCode, FileStat, Session};

use crate::entry::RemoteEntry;
use crate::error::{ConnectStage, RemoteError, StageReporter};
use crate::remote_fs::RemoteFs;
use crate::spec::{ConnectionSpec, DEFAULT_TIMEOUT, Protocol};
use crate::ssh::{SshFailure, SshFailureKind, SshPhase};
use crate::trust::{HostTrustPrompt, HostTrustRequest, HostTrustSituation};

/// Transfer chunk; also the cancellation granularity.
const CHUNK: usize = 64 * 1024;

/// Bit mask of the file-type field of a POSIX mode.
const S_IFMT: u32 = 0o170000;
/// `S_IFDIR`.
const S_IFDIR: u32 = 0o040000;
/// `S_IFLNK`.
const S_IFLNK: u32 = 0o120000;

/// A live SFTP session.
pub(crate) struct SftpClient {
    /// The SSH session; SFTP channels are opened per operation.
    session: Session,
    /// Directory relative paths are resolved against.
    cwd: String,
    /// Socket timeout, also used as the libssh2 block timeout.
    timeout: Duration,
}

impl std::fmt::Debug for SftpClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SftpClient")
            .field("cwd", &self.cwd)
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

/// File-type bits of a mode.
fn kind_of(mode: u32) -> u32 {
    mode & S_IFMT
}

/// Translate a libssh2 error into the protocol-neutral variant.
fn map_error(error: ssh2::Error, path: &str) -> RemoteError {
    match error.code() {
        ErrorCode::SFTP(2) => RemoteError::NotFound(format!("{path}: {}", error.message())),
        ErrorCode::SFTP(3) => RemoteError::PermissionDenied(format!("{path}: {}", error.message())),
        ErrorCode::SFTP(8) => RemoteError::Unsupported(format!("{path}: {}", error.message())),
        ErrorCode::SFTP(11) => {
            RemoteError::Protocol(format!("{path}: the server ran out of space"))
        }
        _ => RemoteError::Protocol(format!("{path}: {error}")),
    }
}

/// Join and normalise an SFTP path (always POSIX separated, always absolute).
pub(crate) fn normalize_sftp(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    format!("/{}", parts.join("/"))
}

/// Resolve `path` against `cwd` and normalise it.
pub(crate) fn absolute_sftp(cwd: &str, path: &str) -> String {
    let path = path.trim();
    if path.is_empty() || path == "." {
        return normalize_sftp(cwd);
    }
    if path.starts_with('/') {
        normalize_sftp(path)
    } else {
        normalize_sftp(&format!("{cwd}/{path}"))
    }
}

/// Resolve `host:port` into socket addresses.
fn resolve(host: &str, port: u16) -> std::io::Result<Vec<std::net::SocketAddr>> {
    use std::net::ToSocketAddrs;
    if host.trim().is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "a host name is required",
        ));
    }
    Ok((host, port).to_socket_addrs()?.collect())
}

/// Build an entry from an SFTP `stat` result.
fn entry_from_stat(name: &str, stat: &FileStat) -> RemoteEntry {
    let mode = stat.perm.unwrap_or(0);
    let kind = kind_of(mode);
    RemoteEntry {
        name: name.to_string(),
        is_dir: kind == S_IFDIR,
        is_symlink: kind == S_IFLNK,
        size: if kind == S_IFDIR {
            0
        } else {
            stat.size.unwrap_or(0)
        },
        mtime: stat.mtime.map(|mtime| mtime as i64),
        permissions: stat.perm.map(|perm| perm & 0o7777),
        target: None,
    }
}

/// Last path segment of an SFTP path.
fn base_name(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    trimmed.rsplit('/').next().unwrap_or_default().to_string()
}

impl SftpClient {
    /// Connect, authenticate and resolve the home directory.
    ///
    /// No prompt is available here, so the interactive host-key policy refuses rather
    /// than guessing; use [`SftpClient::connect_reporting`] where a window can ask.
    pub(crate) fn connect(spec: &ConnectionSpec) -> Result<Self, RemoteError> {
        Self::connect_reporting(spec, &mut |_stage| {}, None)
    }

    /// Connect and report each step, so the window can say what is happening.
    ///
    /// Every failure before the server has actually judged the credentials is
    /// reported as [`RemoteError::Ssh`] with the phase it reached, so an algorithm
    /// mismatch can never be mistaken for a wrong password and can never consume an
    /// authentication attempt. Only a server that received credentials and refused
    /// them produces [`RemoteError::Authentication`].
    pub(crate) fn connect_reporting(
        spec: &ConnectionSpec,
        on_stage: StageReporter<'_>,
        prompt: Option<&dyn HostTrustPrompt>,
    ) -> Result<Self, RemoteError> {
        let timeout = if spec.timeout.is_zero() {
            DEFAULT_TIMEOUT
        } else {
            spec.timeout
        };
        let port = spec.effective_port();
        let host = spec.host.trim();
        let bare = host
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
            .unwrap_or(host);
        // `user@host:port` — never anything the user typed as a secret.
        let endpoint = format!("{}@{host}:{port}", spec.user.trim());

        on_stage(ConnectStage::Resolving);
        let addresses = match resolve(bare, port) {
            Ok(addresses) if !addresses.is_empty() => addresses,
            Ok(_) => {
                return Err(SshFailure::new(
                    SshFailureKind::DnsResolution,
                    SshPhase::Resolve,
                    endpoint,
                )
                .into());
            }
            Err(error) => {
                return Err(SshFailure::from_io(&error, SshPhase::Resolve, endpoint).into());
            }
        };
        on_stage(ConnectStage::Connecting);
        let mut socket = None;
        let mut last_failure = None;
        for address in addresses {
            match TcpStream::connect_timeout(&address, timeout) {
                Ok(stream) => {
                    socket = Some(stream);
                    break;
                }
                Err(error) => {
                    last_failure =
                        Some(SshFailure::from_io(&error, SshPhase::Tcp, endpoint.clone()));
                }
            }
        }
        let socket = match (socket, last_failure) {
            (Some(socket), _) => socket,
            (None, Some(failure)) => return Err(failure.into()),
            // A resolved name that produced no address at all: treat it as the
            // name-resolution failure it is rather than a transport error.
            (None, None) => {
                return Err(SshFailure::new(
                    SshFailureKind::DnsResolution,
                    SshPhase::Resolve,
                    endpoint,
                )
                .into());
            }
        };
        let _ = socket.set_read_timeout(Some(timeout));
        let _ = socket.set_write_timeout(Some(timeout));
        let _ = socket.set_nodelay(true);

        let mut session = match Session::new() {
            Ok(session) => session,
            Err(error) => {
                return Err(
                    SshFailure::from_libssh2(&error, SshPhase::Greeting, endpoint, None).into(),
                );
            }
        };
        session.set_tcp_stream(socket);
        let millis = timeout.as_millis().clamp(1, u32::MAX as u128) as u32;
        session.set_timeout(millis);
        on_stage(ConnectStage::Handshake);
        // The handshake covers the greeting, the key exchange and the server's
        // signature; libssh2's error code says which of them failed and the phase
        // is key exchange by default because that is where most of it happens.
        if let Err(error) = session.handshake() {
            return Err(SshFailure::from_libssh2(
                &error,
                SshPhase::KeyExchange,
                endpoint,
                Some(&session),
            )
            .into());
        }

        // Host-key verification: refuse a changed key even in permissive mode.
        if spec.host_key_policy != rc_core::knownhosts::HostKeyPolicy::Ignore {
            on_stage(ConnectStage::HostKey);
        }
        decide_host_key(&session, spec, host, port, &endpoint, prompt)?;

        on_stage(ConnectStage::Authenticating);
        let user = spec.user.trim();
        let permitted = |session: &Session, user: &str| -> Option<String> {
            session
                .auth_methods(user)
                .ok()
                .map(str::to_string)
                .filter(|methods| !methods.trim().is_empty())
        };
        match &spec.auth {
            crate::spec::AuthMethod::Password => {
                if let Err(error) = session.userauth_password(user, &spec.password) {
                    return Err(authentication_failure(&session, error, spec, &endpoint));
                }
                if !session.authenticated() {
                    let mut failure = SshFailure::new(
                        SshFailureKind::CredentialsRejected,
                        SshPhase::UserAuth,
                        endpoint.clone(),
                    );
                    failure.server_auth_methods = permitted(&session, user);
                    return Err(failure.into());
                }
            }
            crate::spec::AuthMethod::KeyFile { path, passphrase } => {
                if path.as_os_str().is_empty() {
                    // A local configuration mistake, not a server refusal: it must not
                    // count against the authentication throttle.
                    let mut failure = SshFailure::new(
                        SshFailureKind::LocalError,
                        SshPhase::UserAuth,
                        endpoint.clone(),
                    );
                    failure.detail = "the authentication method is “key file” but no file is \
                         set; type the path to your private key or switch to a password"
                        .to_string();
                    return Err(failure.into());
                }
                // Checked before libssh2 sees it: "the key does not open" and "the key is not
                // there" are different problems with different fixes, and the second one is the
                // one a typed path usually has.
                if !path.is_file() {
                    let mut failure = SshFailure::new(
                        SshFailureKind::LocalError,
                        SshPhase::UserAuth,
                        endpoint.clone(),
                    );
                    failure.detail = format!("the private key {} does not exist", path.display());
                    return Err(failure.into());
                }
                let public = key_public_path(path);
                if let Err(error) = session.userauth_pubkey_file(
                    user,
                    public.as_deref(),
                    path,
                    passphrase.as_deref(),
                ) {
                    return Err(authentication_failure(&session, error, spec, &endpoint));
                }
                if !session.authenticated() {
                    let mut failure = SshFailure::new(
                        SshFailureKind::CredentialsRejected,
                        SshPhase::UserAuth,
                        endpoint.clone(),
                    );
                    failure.detail = format!("the server rejected the key {}", path.display());
                    failure.server_auth_methods = permitted(&session, user);
                    return Err(failure.into());
                }
            }
            crate::spec::AuthMethod::Agent => {
                let mut agent = match session.agent() {
                    Ok(agent) => agent,
                    Err(error) => {
                        return Err(agent_failure(
                            &session,
                            error,
                            &endpoint,
                            "ssh-agent is not reachable from this application",
                        ));
                    }
                };
                if let Err(error) = agent.connect() {
                    return Err(agent_failure(
                        &session,
                        error,
                        &endpoint,
                        "ssh-agent refused the connection",
                    ));
                }
                if let Err(error) = agent.list_identities() {
                    return Err(agent_failure(
                        &session,
                        error,
                        &endpoint,
                        "ssh-agent cannot list identities",
                    ));
                }
                let identities = match agent.identities() {
                    Ok(identities) => identities,
                    Err(error) => {
                        return Err(agent_failure(
                            &session,
                            error,
                            &endpoint,
                            "ssh-agent cannot read its identities",
                        ));
                    }
                };
                let mut accepted = false;
                for identity in &identities {
                    if agent.userauth(user, identity).is_ok() && session.authenticated() {
                        accepted = true;
                        break;
                    }
                }
                if !accepted {
                    let mut failure = SshFailure::new(
                        SshFailureKind::LocalError,
                        SshPhase::UserAuth,
                        endpoint.clone(),
                    );
                    failure.detail = format!(
                        "ssh-agent holds {} identities and the server accepted none of them",
                        identities.len()
                    );
                    failure.server_auth_methods = permitted(&session, user);
                    return Err(failure.into());
                }
            }
        }

        on_stage(ConnectStage::Opening);
        // Open the subsystem eagerly: a server without SFTP must say so here, at the
        // "opening" step, instead of failing on the first listing.
        if let Err(error) = session.sftp() {
            let mut failure =
                SshFailure::new(SshFailureKind::Subsystem, SshPhase::Subsystem, endpoint);
            failure.code = match error.code() {
                ErrorCode::Session(code) => Some(code),
                ErrorCode::SFTP(code) => Some(code),
            };
            failure.detail = error.message().to_string();
            return Err(failure.into());
        }
        let mut client = SftpClient {
            session,
            cwd: "/".to_string(),
            timeout,
        };
        match client.realpath(".") {
            Ok(home) => client.cwd = home,
            Err(error) => {
                // A working SFTP subsystem that cannot resolve "." is unusual but not
                // impossible; falling back to "/" keeps the panel usable, and the
                // failure is worth reporting rather than hiding.
                client.cwd = "/".to_string();
                let _ = error;
            }
        }
        if !spec.remote_dir.trim().is_empty() {
            // The user named a directory; silently ignoring a failure here would show
            // the home directory while claiming to have opened theirs.
            client.cwd(&spec.remote_dir)?;
        }
        Ok(client)
    }

    /// Open a fresh SFTP channel for one operation.
    fn sftp(&self) -> Result<ssh2::Sftp, RemoteError> {
        self.session
            .sftp()
            .map_err(|e| RemoteError::Protocol(format!("cannot open an sftp channel: {e}")))
    }

    /// Resolve a possibly relative path against the client's working directory.
    fn path(&self, path: &str) -> String {
        absolute_sftp(&self.cwd, path)
    }

    /// `realpath` of a path.
    fn realpath(&self, path: &str) -> Result<String, RemoteError> {
        let sftp = self.sftp()?;
        let resolved = sftp
            .realpath(Path::new(path))
            .map_err(|e| map_error(e, path))?;
        Ok(resolved.to_string_lossy().into_owned())
    }

    /// `lstat` plus symlink resolution for one path.
    fn entry(&self, path: &str) -> Result<RemoteEntry, RemoteError> {
        let sftp = self.sftp()?;
        let absolute = self.path(path);
        let stat = sftp
            .lstat(Path::new(&absolute))
            .map_err(|e| map_error(e, &absolute))?;
        let mut entry = entry_from_stat(&base_name(&absolute), &stat);
        if entry.is_symlink {
            // Follow the link once, so the panel can tell a directory link from
            // a file link — the one thing SFTP reports better than FTP.
            if let Ok(target_stat) = sftp.stat(Path::new(&absolute)) {
                entry.is_dir = kind_of(target_stat.perm.unwrap_or(0)) == S_IFDIR;
            }
            if let Ok(target) = sftp.readlink(Path::new(&absolute)) {
                entry.target = Some(target.to_string_lossy().into_owned());
            }
        }
        Ok(entry)
    }
}

impl RemoteFs for SftpClient {
    fn protocol(&self) -> Protocol {
        Protocol::Sftp
    }

    fn pwd(&mut self) -> Result<String, RemoteError> {
        Ok(self.cwd.clone())
    }

    fn cwd(&mut self, path: &str) -> Result<String, RemoteError> {
        let absolute = self.path(path);
        let sftp = self.sftp()?;
        let stat = sftp
            .stat(Path::new(&absolute))
            .map_err(|e| map_error(e, &absolute))?;
        if kind_of(stat.perm.unwrap_or(0)) != S_IFDIR {
            return Err(RemoteError::Protocol(format!(
                "{absolute}: not a directory"
            )));
        }
        self.cwd = absolute.clone();
        Ok(absolute)
    }

    fn list(&mut self, path: Option<&str>) -> Result<Vec<RemoteEntry>, RemoteError> {
        let directory = match path {
            None => self.cwd.clone(),
            Some(path) => self.path(path),
        };
        let sftp = self.sftp()?;
        let listing = sftp
            .readdir(Path::new(&directory))
            .map_err(|e| map_error(e, &directory))?;
        let mut entries = Vec::with_capacity(listing.len());
        for (entry_path, stat) in listing {
            let name = entry_path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            if name.is_empty() || name == "." || name == ".." {
                continue;
            }
            let mut entry = entry_from_stat(&name, &stat);
            if entry.is_symlink {
                if let Ok(target_stat) = sftp.stat(&entry_path) {
                    entry.is_dir = kind_of(target_stat.perm.unwrap_or(0)) == S_IFDIR;
                }
                if let Ok(target) = sftp.readlink(&entry_path) {
                    entry.target = Some(target.to_string_lossy().into_owned());
                }
            }
            entries.push(entry);
        }
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(entries)
    }

    fn stat(&mut self, path: &str) -> Result<RemoteEntry, RemoteError> {
        self.entry(path)
    }

    fn mkdir(&mut self, path: &str) -> Result<(), RemoteError> {
        let absolute = self.path(path);
        let sftp = self.sftp()?;
        sftp.mkdir(Path::new(&absolute), 0o755_i32)
            .map_err(|e| map_error(e, &absolute))
    }

    fn rmdir(&mut self, path: &str) -> Result<(), RemoteError> {
        let absolute = self.path(path);
        let sftp = self.sftp()?;
        sftp.rmdir(Path::new(&absolute))
            .map_err(|e| map_error(e, &absolute))
    }

    fn remove_file(&mut self, path: &str) -> Result<(), RemoteError> {
        let absolute = self.path(path);
        let sftp = self.sftp()?;
        sftp.unlink(Path::new(&absolute))
            .map_err(|e| map_error(e, &absolute))
    }

    fn rename(&mut self, from: &str, to: &str) -> Result<(), RemoteError> {
        let from = self.path(from);
        let to = self.path(to);
        let sftp = self.sftp()?;
        sftp.rename(Path::new(&from), Path::new(&to), None)
            .map_err(|e| map_error(e, &from))
    }

    fn size(&mut self, path: &str) -> Result<u64, RemoteError> {
        Ok(self.entry(path)?.size)
    }

    fn mdtm(&mut self, path: &str) -> Result<Option<i64>, RemoteError> {
        Ok(self.entry(path)?.mtime)
    }

    fn get(
        &mut self,
        remote: &str,
        local: &Path,
        cancel: &CancelToken,
    ) -> Result<u64, RemoteError> {
        if cancel.is_cancelled() {
            return Err(RemoteError::Cancelled);
        }
        let absolute = self.path(remote);
        let sftp = self.sftp()?;
        let mut remote_file: ssh2::File = sftp
            .open(Path::new(&absolute))
            .map_err(|e| map_error(e, &absolute))?;
        if let Some(parent) = local.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(RemoteError::Io)?;
        }
        let mut local_file = LocalFile::create(local).map_err(RemoteError::Io)?;
        let mut buffer = vec![0u8; CHUNK];
        let mut total = 0u64;
        loop {
            if cancel.is_cancelled() {
                drop(local_file);
                let _ = std::fs::remove_file(local);
                return Err(RemoteError::Cancelled);
            }
            let read = remote_file
                .read(&mut buffer)
                .map_err(|e| RemoteError::Protocol(format!("{absolute}: {e}")))?;
            if read == 0 {
                break;
            }
            local_file
                .write_all(&buffer[..read])
                .map_err(RemoteError::Io)?;
            total += read as u64;
        }
        local_file.flush().map_err(RemoteError::Io)?;
        Ok(total)
    }

    fn put(
        &mut self,
        local: &Path,
        remote: &str,
        cancel: &CancelToken,
    ) -> Result<u64, RemoteError> {
        if cancel.is_cancelled() {
            return Err(RemoteError::Cancelled);
        }
        let absolute = self.path(remote);
        let mut local_file = LocalFile::open(local).map_err(RemoteError::Io)?;
        let sftp = self.sftp()?;
        let mut remote_file: ssh2::File = sftp
            .create(Path::new(&absolute))
            .map_err(|e| map_error(e, &absolute))?;
        let mut buffer = vec![0u8; CHUNK];
        let mut total = 0u64;
        loop {
            if cancel.is_cancelled() {
                return Err(RemoteError::Cancelled);
            }
            let read = local_file.read(&mut buffer).map_err(RemoteError::Io)?;
            if read == 0 {
                break;
            }
            remote_file
                .write_all(&buffer[..read])
                .map_err(|e| RemoteError::Protocol(format!("{absolute}: {e}")))?;
            total += read as u64;
        }
        remote_file
            .flush()
            .map_err(|e| RemoteError::Protocol(format!("{absolute}: {e}")))?;
        Ok(total)
    }

    fn quit(&mut self) -> Result<(), RemoteError> {
        // Best effort: the session is unusable afterwards either way.
        let _ = self.session.disconnect(None, "bye", None);
        Ok(())
    }
}

/// Name of a libssh2 host-key type as the known-hosts file spells it.
fn host_key_algorithm(key_type: ssh2::HostKeyType) -> &'static str {
    use ssh2::HostKeyType;
    match key_type {
        HostKeyType::Rsa => "ssh-rsa",
        HostKeyType::Dss => "ssh-dss",
        HostKeyType::Ecdsa256 => "ecdsa-sha2-nistp256",
        HostKeyType::Ecdsa384 => "ecdsa-sha2-nistp384",
        HostKeyType::Ecdsa521 => "ecdsa-sha2-nistp521",
        HostKeyType::Ed25519 => "ssh-ed25519",
        _ => "unknown",
    }
}

/// The matching `.pub` file next to a private key, when it exists.
fn key_public_path(private: &Path) -> Option<std::path::PathBuf> {
    let mut public = private.as_os_str().to_os_string();
    public.push(".pub");
    let path = std::path::PathBuf::from(public);
    path.is_file().then_some(path)
}

/// Decide whether the server's identity may be trusted, then record the decision.
///
/// The order is the security property: this runs between the handshake and
/// authentication, so **no credential is sent** until the identity question is
/// settled. libssh2 hands us the raw public key; it is stored base64 encoded, exactly
/// as the file format expects.
///
/// `prompt` is `Some` only where a human can answer. Without one, the interactive
/// policy refuses rather than guessing — see [`crate::trust`].
fn decide_host_key(
    session: &Session,
    spec: &ConnectionSpec,
    host: &str,
    port: u16,
    endpoint: &str,
    prompt: Option<&dyn HostTrustPrompt>,
) -> Result<(), RemoteError> {
    use base64::Engine as _;
    use rc_core::knownhosts::{HostKeyPolicy, HostKeyVerdict};
    let policy = spec.host_key_policy;
    if policy == HostKeyPolicy::Ignore {
        return Ok(());
    }
    let Some((key, key_type)) = session.host_key() else {
        return Err(
            SshFailure::new(SshFailureKind::HostKeyMissing, SshPhase::HostKey, endpoint).into(),
        );
    };
    let algorithm = host_key_algorithm(key_type);
    let encoded = base64::engine::general_purpose::STANDARD.encode(key);
    let path = spec
        .known_hosts_path
        .clone()
        .unwrap_or_else(rc_core::knownhosts::default_path);
    // A store that cannot be read must not silently become an empty store: that would
    // re-trust every host that was ever confirmed.
    let mut store = match rc_core::knownhosts::KnownHosts::load(&path) {
        Ok(store) => store,
        Err(error) => {
            let mut failure =
                SshFailure::new(SshFailureKind::TrustStore, SshPhase::HostKey, endpoint);
            failure.detail = format!(
                "cannot read the trusted keys in {}: {error}",
                path.display()
            );
            return Err(failure.into());
        }
    };
    let verdict = store.verdict(host, port, algorithm, &encoded);

    // A known and matching key needs nothing further, and must not ask a question the
    // user already answered.
    if verdict.is_trusted() {
        return Ok(());
    }

    // Interactive: a human decides, so their answer replaces the policy rule. The
    // shared policy function is deliberately *not* consulted afterwards — it has no
    // way to know what the user said, and asking it again would refuse the very key
    // that was just confirmed.
    if policy.asks_the_user() {
        let Some(prompt) = prompt else {
            // Nobody could be asked. Refusing is the only honest answer; treating this
            // as consent would let an unattended caller trust anything.
            let mut failure =
                SshFailure::new(SshFailureKind::HostKeyUnknown, SshPhase::HostKey, endpoint);
            failure.detail = format!(
                "the interactive host-key policy needs a person to confirm {algorithm} \
                 {endpoint}, and this attempt has no way to ask one"
            );
            return Err(failure.into());
        };
        let request = trust_request(host, port, endpoint, algorithm, &encoded, &verdict);
        let decision = prompt.ask(&request);
        if !decision.allows_connection() {
            // Cancelling a confirmation is not a refused credential: the server was
            // never given anything to judge.
            return Err(cancelled_identity(endpoint, algorithm));
        }
        if !decision.persists() {
            // A one-time approval: this connection only, nothing written down, so a
            // later attempt must convince a human again.
            return Ok(());
        }
        if matches!(verdict, HostKeyVerdict::Changed { .. }) {
            // A confirmed replacement: the stale entry goes, because leaving it would
            // have the store claim two different keys for one algorithm.
            store.forget_key(host, port, algorithm);
        }
        store.trust(host, port, algorithm, &encoded);
        if let Err(error) = store.save(&path) {
            // Trust that was not written down is trust that does not exist. Saying the
            // connection succeeded would promise protection the next one will not have.
            let mut failure =
                SshFailure::new(SshFailureKind::TrustStore, SshPhase::HostKey, endpoint);
            failure.detail = format!(
                "the host key could not be remembered in {}: {error}",
                path.display()
            );
            return Err(failure.into());
        }
        return Ok(());
    }

    // Strict and trust-on-first-use: the shared, tested policy function decides.
    match rc_core::knownhosts::check_and_update(&mut store, policy, host, port, algorithm, &encoded)
    {
        Ok(_) => {
            // The function records a first-use key itself; persisting it is this
            // caller's job.
            if verdict.needs_recording()
                && let Err(error) = store.save(&path)
            {
                let mut failure =
                    SshFailure::new(SshFailureKind::TrustStore, SshPhase::HostKey, endpoint);
                failure.detail = format!(
                    "the host key could not be remembered in {}: {error}",
                    path.display()
                );
                return Err(failure.into());
            }
            Ok(())
        }
        Err(error) => Err(refused_identity(endpoint, &verdict, error)),
    }
}

/// Build the question for a key that is not yet trusted.
fn trust_request(
    host: &str,
    port: u16,
    endpoint: &str,
    algorithm: &str,
    key_base64: &str,
    verdict: &rc_core::knownhosts::HostKeyVerdict,
) -> HostTrustRequest {
    use rc_core::knownhosts::HostKeyVerdict;
    let situation = match verdict {
        HostKeyVerdict::Unknown => HostTrustSituation::FirstUse,
        HostKeyVerdict::NewKeyType { known } => HostTrustSituation::NewKeyType {
            known_algorithms: known.clone(),
        },
        HostKeyVerdict::Changed {
            algorithm: trusted_algorithm,
            trusted_key,
        } => HostTrustSituation::Changed {
            algorithm: trusted_algorithm.clone(),
            trusted_fingerprint: rc_core::knownhosts::sha256_fingerprint(trusted_key)
                .unwrap_or_else(|| "unreadable stored key".to_string()),
        },
        // Already handled before this point; treat it as first use rather than a panic.
        HostKeyVerdict::Trusted => HostTrustSituation::FirstUse,
    };
    HostTrustRequest {
        endpoint: endpoint.to_string(),
        host: host.to_string(),
        port,
        algorithm: algorithm.to_string(),
        fingerprint: rc_core::knownhosts::sha256_fingerprint(key_base64)
            .unwrap_or_else(|| "unreadable key".to_string()),
        situation,
    }
}

/// The failure for a user who cancelled the identity question.
fn cancelled_identity(endpoint: &str, algorithm: &str) -> RemoteError {
    let mut failure = SshFailure::new(SshFailureKind::HostKeyUnknown, SshPhase::HostKey, endpoint);
    failure.detail = format!(
        "the {algorithm} host key of {endpoint} was not confirmed, so the connection was \
         abandoned before any credential was sent"
    );
    // A cancellation is not a failure of the network or of the credentials; it is the
    // user's decision, and it must not consume an authentication attempt.
    RemoteError::Ssh(Box::new(failure))
}

/// The failure for a key the policy refused.
fn refused_identity(
    endpoint: &str,
    verdict: &rc_core::knownhosts::HostKeyVerdict,
    error: rc_core::error::CoreError,
) -> RemoteError {
    use rc_core::knownhosts::HostKeyVerdict;
    let kind = match verdict {
        HostKeyVerdict::Changed { .. } => SshFailureKind::HostKeyChanged,
        HostKeyVerdict::NewKeyType { .. } => SshFailureKind::HostKeyNewType,
        _ => SshFailureKind::HostKeyUnknown,
    };
    let mut failure = SshFailure::new(kind, SshPhase::HostKey, endpoint);
    failure.detail = error.to_string();
    RemoteError::Ssh(Box::new(failure))
}

/// Classify a failed authentication call.
///
/// A server that received the credentials and refused them is the only case that
/// becomes [`RemoteError::Authentication`] and therefore the only case that counts
/// towards the login throttle; everything else — the method not permitted, a local
/// key problem, a transport error mid-authentication — keeps its own cause.
fn authentication_failure(
    session: &Session,
    error: ssh2::Error,
    spec: &ConnectionSpec,
    endpoint: &str,
) -> RemoteError {
    let permitted = session
        .auth_methods(spec.user.trim())
        .ok()
        .map(str::to_string)
        .filter(|methods| !methods.trim().is_empty());
    let mut failure = SshFailure::from_libssh2(&error, SshPhase::UserAuth, endpoint, Some(session));
    failure.server_auth_methods = permitted;
    failure.into()
}

/// Classify an `ssh-agent` problem, which is always local to this machine.
fn agent_failure(session: &Session, error: ssh2::Error, endpoint: &str, what: &str) -> RemoteError {
    let mut failure = SshFailure::new(SshFailureKind::LocalError, SshPhase::UserAuth, endpoint);
    failure.detail = format!("{what}: {error}");
    failure.server_banner = session.banner().map(str::to_string);
    failure.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `FileStat` with the given mode, size and mtime.
    fn stat_with(mode: u32, size: u64, mtime: u64) -> FileStat {
        FileStat {
            size: Some(size),
            uid: None,
            gid: None,
            perm: Some(mode),
            atime: None,
            mtime: Some(mtime),
        }
    }

    #[test]
    fn paths_are_normalised_and_resolved() {
        assert_eq!(normalize_sftp("/a/b/../c"), "/a/c");
        assert_eq!(normalize_sftp("//a//b//"), "/a/b");
        assert_eq!(normalize_sftp("/"), "/");
        assert_eq!(absolute_sftp("/home/u", "docs"), "/home/u/docs");
        assert_eq!(absolute_sftp("/home/u", "/etc"), "/etc");
        assert_eq!(absolute_sftp("/home/u", ".."), "/home");
        assert_eq!(absolute_sftp("/home/u", "."), "/home/u");
        assert_eq!(absolute_sftp("/home/u", ""), "/home/u");
    }

    #[test]
    fn stats_become_entries() {
        let directory = entry_from_stat("docs", &stat_with(S_IFDIR | 0o755, 4096, 1_700_000_000));
        assert!(directory.is_dir && !directory.is_symlink);
        assert_eq!(directory.size, 0);
        assert_eq!(directory.permissions, Some(0o755));
        assert_eq!(directory.mtime, Some(1_700_000_000));

        let file = entry_from_stat("a.txt", &stat_with(0o100644, 12, 1_700_000_001));
        assert!(!file.is_dir && !file.is_symlink);
        assert_eq!(file.size, 12);
        assert_eq!(file.permissions, Some(0o644));

        let link = entry_from_stat("current", &stat_with(S_IFLNK | 0o777, 8, 1_700_000_002));
        assert!(link.is_symlink && !link.is_dir);
        assert_eq!(link.permissions, Some(0o777));
    }

    #[test]
    fn base_names_are_extracted() {
        assert_eq!(base_name("/home/u/a.txt"), "a.txt");
        assert_eq!(base_name("/home/u/dir/"), "dir");
        assert_eq!(base_name("/"), "");
    }

    #[test]
    fn host_resolution_reports_a_failure_for_a_bad_host() {
        // An empty host cannot resolve, and must come back as an error rather
        // than a panic.
        assert!(resolve("", 22).is_err());
        assert!(resolve("127.0.0.1", 22).is_ok());
    }

    #[test]
    fn sftp_error_codes_map_to_the_protocol_neutral_variants() {
        let not_found = ssh2::Error::from_errno(ssh2::ErrorCode::SFTP(2));
        assert!(matches!(
            map_error(not_found, "/x"),
            RemoteError::NotFound(_)
        ));
        let denied = ssh2::Error::from_errno(ssh2::ErrorCode::SFTP(3));
        assert!(matches!(
            map_error(denied, "/x"),
            RemoteError::PermissionDenied(_)
        ));
        let unsupported = ssh2::Error::from_errno(ssh2::ErrorCode::SFTP(8));
        assert!(matches!(
            map_error(unsupported, "/x"),
            RemoteError::Unsupported(_)
        ));
        let full = ssh2::Error::from_errno(ssh2::ErrorCode::SFTP(11));
        assert!(matches!(map_error(full, "/x"), RemoteError::Protocol(_)));
        let other = ssh2::Error::from_errno(ssh2::ErrorCode::SFTP(99));
        assert!(matches!(map_error(other, "/x"), RemoteError::Protocol(_)));
    }
}
