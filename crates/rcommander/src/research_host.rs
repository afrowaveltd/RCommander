//! Owner-scoped research registration for the application's stdio MCP server.
use rc_agent::{ResearchHost, ToolDescriptor};
use rc_core::github_connection::GitHubRead;
use rc_core::secrets::SecretStore;
use rc_core::{
    audit::AuditLog,
    config::{GitHubScope, ResearchScope},
    policy::Policy,
};
use rc_network::egress::{
    CallerScope, CallerSession, DownloadEffect, EgressBroker, EgressGrant, LogicalDestination,
    OriginScope, WebOperation, Zone,
};
use rc_research::{
    GitHubConnectionGate, GitHubConnectionService, GitHubResearch, GitHubToken, RepositoryRef,
    ResearchLimits, ResearchService, github_tool_descriptions, tool_descriptions,
};
use rc_runtime::{ResearchTransport, ToolTransport};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;

const GRANT: &str = "stdio-research";
const MAX_SOURCES: usize = 32;

pub(crate) struct AppResearch {
    transport: ResearchTransport,
    approved: Vec<LogicalDestination>,
    tools: Vec<ToolDescriptor>,
    github: Option<GitHubRuntime>,
}

struct GitHubRuntime {
    gate: Arc<GitHubConnectionGate>,
    broker: Arc<EgressBroker>,
    caller: CallerSession,
    proxy: rc_core::network::ProxySettings,
    secrets: Option<Arc<dyn SecretStore>>,
}

struct GitHubRuntimeInputs<'a> {
    scope: &'a GitHubScope,
    owner: &'a str,
    broker: &'a Arc<EgressBroker>,
    caller: &'a CallerSession,
    proxy: rc_core::network::ProxySettings,
    zone: Zone,
    secrets: Option<Arc<dyn SecretStore>>,
    gate: Option<Arc<GitHubConnectionGate>>,
}

#[cfg(test)]
fn default_owner() -> String {
    rc_core::github_connection::profile_owner()
}

impl AppResearch {
    #[cfg(test)]
    pub(crate) fn new(
        config: &ResearchScope,
        policy: Policy,
        proxy: rc_core::network::ProxySettings,
        audit: AuditLog,
        secrets: Option<Arc<dyn SecretStore>>,
    ) -> Result<Self, String> {
        Self::new_for_owner_with_gate(
            config,
            policy,
            proxy,
            audit,
            secrets,
            &default_owner(),
            None,
        )
    }

    pub(crate) fn new_for_owner_with_gate(
        config: &ResearchScope,
        policy: Policy,
        proxy: rc_core::network::ProxySettings,
        audit: AuditLog,
        secrets: Option<Arc<dyn SecretStore>>,
        owner: &str,
        gate: Option<Arc<GitHubConnectionGate>>,
    ) -> Result<Self, String> {
        use rc_core::policy::Operation;
        if !rc_runtime::broker::profile_offers(policy.profile, Operation::Network) {
            return Err("the current profile cannot offer research network access".into());
        }
        let zone = match config.zone.as_str() {
            "loopback" => Zone::Loopback,
            "public" => Zone::Public,
            _ => return Err("set the research zone to loopback or public".into()),
        };
        if !(1..=MAX_SOURCES).contains(&config.urls.len()) {
            return Err(format!("approve between 1 and {MAX_SOURCES} research URLs"));
        }
        let approved = config
            .urls
            .iter()
            .map(|url| {
                let destination =
                    LogicalDestination::parse(url).map_err(|error| error.to_string())?;
                if zone == Zone::Public && !destination.is_tls() {
                    return Err("public research sources require HTTPS".into());
                }
                Ok(destination)
            })
            .collect::<Result<Vec<_>, String>>()?;

        let broker = Arc::new(
            EgressBroker::new(Arc::new(policy), Arc::new(rc_network::dns::SystemResolver))
                .with_audit(audit),
        );
        Self::register(config, proxy, approved, zone, broker, secrets, owner, gate)
    }

    #[allow(clippy::too_many_arguments)]
    fn register(
        config: &ResearchScope,
        proxy: rc_core::network::ProxySettings,
        approved: Vec<LogicalDestination>,
        zone: Zone,
        broker: Arc<EgressBroker>,
        secrets: Option<Arc<dyn SecretStore>>,
        owner: &str,
        gate: Option<Arc<GitHubConnectionGate>>,
    ) -> Result<Self, String> {
        let operations = if config.workspace.is_some() {
            vec![WebOperation::Fetch, WebOperation::Download]
        } else {
            vec![WebOperation::Fetch]
        };
        let mut grant = EgressGrant::new(GRANT, "owner-configured research sources", &operations)
            .zones(&[zone])
            .requests(128)
            .total_bytes(128 * 1024 * 1024);
        for destination in &approved {
            grant = grant.origin(
                OriginScope::from_url(&destination.normalized())
                    .map_err(|error| error.to_string())?,
            );
        }
        broker.grant(grant).map_err(|error| error.to_string())?;
        let caller = broker.admit(CallerScope::new("mcp:stdio:research").allowing(&operations));
        let mut service = ResearchService::new(
            broker.clone(),
            caller.clone(),
            proxy.clone(),
            ResearchLimits::default(),
        )
        .map_err(|error| error.to_string())?;
        if let Some(workspace) = config.workspace.as_deref() {
            let canonical = std::fs::canonicalize(workspace).map_err(|error| error.to_string())?;
            broker
                .with_download_destination(&caller, None, &canonical, DownloadEffect::Create, || ())
                .map_err(|error| error.to_string())?;
            service = service
                .with_download_workspace(workspace)
                .map_err(|error| error.to_string())?;
        }
        let mut tools: Vec<_> = tool_descriptions()
            .into_iter()
            .filter(|tool| {
                !tool.publishes_query && (tool.name != "web.download" || config.workspace.is_some())
            })
            .collect();
        let mut github = None;
        if let Some(scope) = config.github.as_ref() {
            let runtime = Self::github_runtime(GitHubRuntimeInputs {
                scope,
                owner,
                broker: &broker,
                caller: &caller,
                proxy: proxy.clone(),
                zone,
                secrets: secrets.clone(),
                gate: gate.clone(),
            })?;
            tools.extend(github_tool_descriptions());
            github = Some(runtime);
        }
        let tools: Vec<ToolDescriptor> = tools
            .into_iter()
            .map(|tool| ToolDescriptor {
                name: tool.name,
                title: tool.title,
                description: tool.description,
                input_schema: tool.input_schema,
                // `destructive` means "can destroy or overwrite user data".
                // `web.download` creates one new file in the owner-configured
                // workspace and refuses to replace an existing one, so it is
                // mutating (see `ResearchTransport::danger`) but not destructive,
                // and publishing it as destructive would make every download
                // unusable in a headless stdio session with no approval handler.
                destructive: false,
                requires_confirmation: false,
            })
            .collect();
        Ok(Self {
            transport: ResearchTransport::new(Arc::new(service)),
            approved,
            tools,
            github,
        })
    }
}

impl ResearchHost for AppResearch {
    fn tools(&self) -> Vec<ToolDescriptor> {
        self.tools.clone()
    }

    /// Whether this host answers `name`, using one table for listing and calling.
    fn owns(&self, name: &str) -> bool {
        self.tools.iter().any(|tool| tool.name == name)
    }

    fn call(&self, name: &str, arguments: &Value) -> Result<Value, String> {
        let descriptor = self
            .tools
            .iter()
            .find(|tool| tool.name == name)
            .ok_or_else(|| "research capability is unavailable".to_string())?;
        let validator = jsonschema::options()
            .offline()
            .build(&descriptor.input_schema)
            .map_err(|_| "research capability schema is unavailable".to_string())?;
        if !validator.is_valid(arguments) {
            return Err("arguments do not match the research capability schema".to_string());
        }
        // The exact-URL allowlist guards the `web.*` tools. A `github.*` tool names a
        // repository instead, and the adapter's own approved-repository list plus
        // its single-origin grant are the equivalent boundary.
        let needs_url_approval = name.starts_with("web.");
        let approved = !needs_url_approval
            || arguments["url"]
                .as_str()
                .and_then(|url| LogicalDestination::parse(url).ok())
                .is_some_and(|destination| self.approved.contains(&destination));
        if !approved {
            return Err(json!({
                "code": "research.destination_denied",
                "message": "this exact research URL is outside the approved session scope",
            })
            .to_string());
        }
        let (server, tool) = name
            .split_once('.')
            .ok_or_else(|| "research capability names need a namespace".to_string())?;
        if server == "github" {
            return self.call_github(tool, arguments);
        }
        self.transport.call(server, tool, arguments)
    }
}

impl AppResearch {
    /// Build the live owner-scoped GitHub connection runtime. The scope is normalized
    /// (migrating legacy entries without touching their wallet reference) and the gate
    /// carries the current revision so revocation and replacement fence pending reads.
    fn github_runtime(inputs: GitHubRuntimeInputs<'_>) -> Result<GitHubRuntime, String> {
        let GitHubRuntimeInputs {
            scope,
            owner,
            broker,
            caller,
            proxy,
            zone,
            secrets,
            gate,
        } = inputs;
        let service = GitHubConnectionService::new(owner);
        let mut normalized = scope.clone();
        service.adopt(&mut normalized)?;
        let api_base = normalized
            .api_base
            .clone()
            .unwrap_or_else(|| rc_research::github::PUBLIC_API_BASE.to_string());
        let destination =
            LogicalDestination::parse(&api_base).map_err(|error| error.to_string())?;
        let api_zone = if destination.host().is_localhost() {
            Zone::Loopback
        } else {
            if zone != Zone::Public {
                return Err("GitHub research needs the research zone set to public".into());
            }
            if !destination.is_tls() {
                return Err("a GitHub API endpoint off this device must use HTTPS".into());
            }
            Zone::Public
        };
        broker
            .grant(
                EgressGrant::new(
                    "github-research",
                    "read the owner-approved GitHub repositories",
                    &[WebOperation::Fetch],
                )
                .zones(&[api_zone])
                .origin(OriginScope::from_url(&api_base).map_err(|error| error.to_string())?)
                .requests(512)
                .total_bytes(256 * 1024 * 1024),
            )
            .map_err(|error| error.to_string())?;
        if let Some(account) = normalized.token_account.as_deref() {
            let store = secrets.as_ref().ok_or_else(|| {
                "a GitHub token account is configured but no secret store is available".to_string()
            })?;
            let secret = store
                .get(account)
                .map_err(|error| error.to_string())?
                .ok_or_else(|| {
                    "the configured GitHub token account has no stored secret".to_string()
                })?;
            if secret.trim().is_empty() {
                return Err("the configured GitHub token account has no stored secret".to_string());
            }
        }
        let gate = match gate {
            Some(gate) => {
                if gate.owner() != normalized.owner {
                    return Err("the GitHub connection belongs to another owner".into());
                }
                gate.sync_scope(&normalized)?;
                gate
            }
            None => Arc::new(GitHubConnectionGate::from_scope(&normalized)?),
        };
        Ok(GitHubRuntime {
            gate,
            broker: Arc::clone(broker),
            caller: caller.clone(),
            proxy,
            secrets,
        })
    }

    /// Read a GitHub tool using the current gate snapshot. The token is read fresh from
    /// the wallet, so replacing the account reference cannot leave an old token active.
    fn call_github(&self, tool: &str, arguments: &Value) -> Result<Value, String> {
        let runtime = self
            .github
            .as_ref()
            .ok_or_else(|| "github research is not configured".to_string())?;
        let read = GitHubRead::from_tool(tool)
            .ok_or_else(|| format!("unknown GitHub research tool `github.{tool}`"))?;
        let repository = arguments
            .get("repository")
            .and_then(Value::as_str)
            .ok_or_else(|| "the repository argument is required".to_string())?;
        let repository = RepositoryRef::parse(repository).map_err(|error| error.to_string())?;
        let revision = runtime
            .gate
            .check_read_version(&repository, read)
            .map_err(|error| rc_research::github::error_json(&error))?;
        let api_base = runtime
            .gate
            .api_base()
            .unwrap_or_else(|| rc_research::github::PUBLIC_API_BASE.to_string());
        let repositories: Vec<RepositoryRef> = runtime
            .gate
            .repositories()
            .iter()
            .map(|text| RepositoryRef::parse(text).map_err(|error| error.to_string()))
            .collect::<Result<Vec<_>, _>>()?;
        let mut github = GitHubResearch::new(
            Arc::clone(&runtime.broker),
            runtime.caller.clone(),
            runtime.proxy.clone(),
            ResearchLimits::default(),
        )
        .map_err(|error| error.to_string())?
        .with_api_base(&api_base)
        .map_err(|error| error.to_string())?
        .with_repositories(&repositories)
        .with_connection_gate(Arc::clone(&runtime.gate));
        if let Some(account) = runtime.gate.token_account() {
            let store = runtime.secrets.as_ref().ok_or_else(|| {
                "a GitHub token account is configured but no secret store is available".to_string()
            })?;
            let secret = store
                .get(&account)
                .map_err(|error| error.to_string())?
                .ok_or_else(|| {
                    "the configured GitHub token account has no stored secret".to_string()
                })?;
            if secret.trim().is_empty() {
                return Err("the configured GitHub token account has no stored secret".to_string());
            }
            github = github.with_token(GitHubToken::new(secret));
        }
        let result = github.call_tool(tool, arguments)?;
        runtime
            .gate
            .check_read_at(revision, &repository, read)
            .map_err(|error| rc_research::github::error_json(&error))?;
        Ok(result)
    }
}

pub(crate) fn audit_path(profile: &Path) -> std::path::PathBuf {
    profile.join(format!("research-egress-{}.log", std::process::id()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::time::{Duration, Instant};

    #[test]
    fn production_dispatch_rechecks_cached_source_after_revocation() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}/source", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let until = Instant::now() + Duration::from_secs(3);
            let mut socket = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < until =>
                    {
                        std::thread::sleep(Duration::from_millis(5))
                    }
                    Err(error) => panic!("research fixture: {error}"),
                }
            };
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut reader = BufReader::new(&mut socket);
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                    break;
                }
            }
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 4\r\n\r\ntext",
                )
                .unwrap();
            listener
        });
        let config = ResearchScope {
            urls: vec![url.clone()],
            zone: "loopback".into(),
            workspace: None,
            github: None,
        };
        let broker = Arc::new(EgressBroker::new(
            Arc::new(Policy::for_user_profile(None)),
            Arc::new(rc_network::dns::SystemResolver),
        ));
        let allowed = LogicalDestination::parse(&url).unwrap();
        let host = AppResearch::register(
            &config,
            rc_core::network::ProxySettings::Direct,
            vec![allowed],
            Zone::Loopback,
            broker.clone(),
            None,
            "local",
            None,
        )
        .unwrap();
        let args = json!({"url":url});
        assert_eq!(host.call("web.fetch", &args).unwrap()["text"], "text");
        assert_eq!(host.call("web.extract", &args).unwrap()["text"], "text");
        assert!(broker.revoke(GRANT));
        assert!(
            host.call("web.extract", &args)
                .unwrap_err()
                .contains("egress.deny.grant_revoked")
        );
        assert_eq!(broker.grants()[0].requests, 1);
        assert_eq!(broker.grants()[0].bytes_used, 4);
        assert_eq!(
            server.join().unwrap().accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }

    /// A policy that can also write inside the fixture workspace.
    fn writable_policy() -> Policy {
        use rc_core::policy::{Grant, Operation};
        let mut policy = Policy::for_user_profile(None);
        policy.grant(
            Grant::new(
                "test-write",
                "write inside the fixture workspace",
                &[Operation::Create, Operation::Write, Operation::Delete],
            )
            .any_root(),
        );
        policy
    }

    fn scoped_config(workspace: Option<std::path::PathBuf>) -> ResearchScope {
        ResearchScope {
            urls: vec!["https://api.github.com/".to_string()],
            zone: "public".into(),
            workspace,
            github: None,
        }
    }

    /// A temporary workspace that only the current user can write to.
    ///
    /// `tempfile` derives the mode from the umask, and this container runs with a
    /// permissive one, so the mode is set explicitly: a download destination has
    /// to exclude other writers on every platform that enforces it.
    fn private_workspace() -> tempfile::TempDir {
        let directory = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700))
                .unwrap();
        }
        directory
    }

    #[test]
    fn the_catalogue_is_mutating_for_a_download_and_never_destructive() {
        let directory = private_workspace();
        let host = AppResearch::new(
            &scoped_config(Some(directory.path().to_path_buf())),
            writable_policy(),
            rc_core::network::ProxySettings::Direct,
            AuditLog::new(directory.path().join("audit.log"), false),
            None,
        )
        .unwrap();
        let tools = host.tools();
        let download = tools
            .iter()
            .find(|tool| tool.name == "web.download")
            .expect("a configured workspace publishes the download tool");
        // The two vocabularies are deliberately different: `web.download` changes
        // the local file system (mutating) but never replaces or destroys an
        // existing file (`Overwrite::Refuse` is the only mode the tool offers).
        assert_eq!(
            ResearchTransport::danger("download"),
            Some(rc_core::mcptools::Danger::Mutating)
        );
        assert!(!download.destructive, "a download never overwrites a file");
        for tool in &tools {
            assert!(!tool.destructive, "{} is not destructive", tool.name);
        }
        assert!(
            download.description.contains("without overwriting"),
            "the description states the no-overwrite behaviour"
        );
    }

    #[test]
    fn without_a_workspace_the_download_tool_is_not_published() {
        let directory = tempfile::tempdir().unwrap();
        let host = AppResearch::new(
            &scoped_config(None),
            Policy::for_user_profile(None),
            rc_core::network::ProxySettings::Direct,
            AuditLog::new(directory.path().join("audit.log"), false),
            None,
        )
        .unwrap();
        let names: Vec<String> = host.tools().into_iter().map(|tool| tool.name).collect();
        assert!(
            !names.iter().any(|name| name == "web.download"),
            "{names:?}"
        );
        assert!(names.iter().any(|name| name == "web.fetch"), "{names:?}");
    }

    type RequestHook = Arc<dyn Fn(&str) + Send + Sync>;

    /// A loopback GitHub API fixture: enough routes for a real dispatch.
    struct GitHubApi {
        port: u16,
        seen: Arc<std::sync::Mutex<Vec<String>>>,
        stop: Arc<std::sync::atomic::AtomicBool>,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl GitHubApi {
        fn start() -> GitHubApi {
            GitHubApi::start_with_hook(None)
        }

        fn start_with_hook(hook: Option<RequestHook>) -> GitHubApi {
            use std::io::{BufRead, BufReader, Write};
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            listener.set_nonblocking(true).unwrap();
            let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
            let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let journal = Arc::clone(&seen);
            let flag = Arc::clone(&stop);
            let (ready_tx, ready_rx) = std::sync::mpsc::channel::<()>();
            let handle = std::thread::spawn(move || {
                let _ = ready_tx.send(());
                while !flag.load(std::sync::atomic::Ordering::Acquire) {
                    match listener.accept() {
                        Ok((mut socket, _)) => {
                            // Windows accepts inherit the listener's non-blocking mode; switch
                            // back so the request line/headers are read instead of dropped.
                            let _ = socket.set_nonblocking(false);
                            let _ =
                                socket.set_read_timeout(Some(std::time::Duration::from_secs(3)));
                            let mut reader = BufReader::new(socket.try_clone().unwrap());
                            let mut request_line = String::new();
                            if reader.read_line(&mut request_line).is_err() {
                                continue;
                            }
                            loop {
                                let mut line = String::new();
                                match reader.read_line(&mut line) {
                                    Ok(0) => break,
                                    Ok(_) if line == "\r\n" => break,
                                    Ok(_) => {}
                                    Err(_) => break,
                                }
                            }
                            let target = request_line
                                .split_whitespace()
                                .nth(1)
                                .unwrap_or_default()
                                .to_string();
                            journal.lock().unwrap().push(target.clone());
                            if let Some(hook) = &hook {
                                hook(&target);
                            }
                            let body = if target.ends_with("/repos/acme/widget") {
                                r#"{"full_name":"acme/widget","default_branch":"main","description":"a widget","license":{"spdx_id":"Apache-2.0"}}"#
                            } else if target == "/repos/acme/widget/pulls/7" {
                                r#"{"number":7,"title":"Checks read","state":"open","head":{"ref":"feature","sha":"00112233445566778899aabbccddeeff00112233"},"base":{"ref":"main","sha":"4f9c8b1b7f1d2f3a4b5c6d7e8f90a1b2c3d4e5f6"}}"#
                            } else if target.starts_with(
                                "/repos/acme/widget/commits/00112233445566778899aabbccddeeff00112233/check-runs",
                            ) {
                                r#"{"total_count":1,"check_runs":[{"id":9,"name":"Linux workspace","status":"completed","conclusion":"success","app":{"slug":"github-actions"}}]}"#
                            } else {
                                r#"{"message":"Not Found"}"#
                            };
                            let status = if body.starts_with("{\"message\"") {
                                404
                            } else {
                                200
                            };
                            let head = format!(
                                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                body.len()
                            );
                            let _ = socket.write_all(head.as_bytes());
                            let _ = socket.write_all(body.as_bytes());
                        }
                        Err(_) => std::thread::sleep(std::time::Duration::from_millis(3)),
                    }
                }
            });
            // The fixture must be accepting before the client connects; otherwise a very fast
            // first request can race the accept loop on Windows and see a reset connection.
            let _ = ready_rx.recv();
            GitHubApi {
                port,
                seen,
                stop,
                handle: Some(handle),
            }
        }

        fn base(&self) -> String {
            format!("http://127.0.0.1:{}", self.port)
        }

        fn requests(&self) -> Vec<String> {
            self.seen.lock().unwrap().clone()
        }
    }

    impl Drop for GitHubApi {
        fn drop(&mut self) {
            self.stop.store(true, std::sync::atomic::Ordering::Release);
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    fn github_scope(
        api: &GitHubApi,
        repositories: &[&str],
        token_account: Option<&str>,
    ) -> ResearchScope {
        ResearchScope {
            urls: vec![api.base()],
            zone: "loopback".into(),
            workspace: None,
            github: Some(GitHubScope {
                repositories: repositories
                    .iter()
                    .map(|name| (*name).to_string())
                    .collect(),
                api_base: Some(api.base()),
                token_account: token_account.map(str::to_string),
                ..GitHubScope::default()
            }),
        }
    }

    #[test]
    fn the_application_publishes_the_github_tools_and_dispatches_them() {
        let api = GitHubApi::start();
        let directory = private_workspace();
        let host = AppResearch::new(
            &github_scope(&api, &["acme/widget"], None),
            Policy::for_user_profile(None),
            rc_core::network::ProxySettings::Direct,
            AuditLog::new(directory.path().join("audit.log"), false),
            None,
        )
        .unwrap();

        let names: Vec<String> = host.tools().into_iter().map(|tool| tool.name).collect();
        for expected in rc_research::GITHUB_TOOL_NAMES {
            assert!(
                names.iter().any(|name| name == expected),
                "missing {expected} in {names:?}"
            );
        }

        let metadata = host
            .call("github.repository", &json!({"repository": "acme/widget"}))
            .unwrap();
        assert_eq!(metadata["default_branch"], "main");
        assert_eq!(metadata["evidence"]["untrusted"], true);
        assert_eq!(metadata["evidence"]["repository"], "acme/widget");
        assert_eq!(
            metadata["evidence"]["content_hash"].as_str().unwrap().len(),
            64
        );
        assert_eq!(
            api.requests(),
            vec!["/repos/acme/widget".to_string()],
            "exactly the approved repository was read"
        );

        // Another repository is outside the approved scope and never reaches the API.
        let error = host
            .call("github.repository", &json!({"repository": "acme/other"}))
            .unwrap_err();
        assert!(error.contains("github.repository_not_approved"), "{error}");
        assert_eq!(api.requests().len(), 1);
    }

    #[test]
    fn a_configured_token_is_read_from_the_secret_store_and_never_printed() {
        let api = GitHubApi::start();
        let directory = private_workspace();
        let mut store = rc_core::secrets::MemoryStore::new();
        rc_core::secrets::SecretStore::set(&mut store, "github/research", "ghp_stored_secret")
            .unwrap();
        let host = AppResearch::new(
            &github_scope(&api, &["acme/widget"], Some("github/research")),
            Policy::for_user_profile(None),
            rc_core::network::ProxySettings::Direct,
            AuditLog::new(directory.path().join("audit.log"), false),
            Some(Arc::new(store)),
        )
        .unwrap();
        let metadata = host
            .call("github.repository", &json!({"repository": "acme/widget"}))
            .unwrap();
        let rendered = metadata.to_string();
        assert!(!rendered.contains("ghp_stored_secret"), "the token leaked");
        assert_eq!(metadata["evidence"]["untrusted"], true);
    }

    #[test]
    fn a_missing_token_account_fails_registration_instead_of_sending_nothing_quietly() {
        let api = GitHubApi::start();
        let store = rc_core::secrets::MemoryStore::new();
        let error = AppResearch::new(
            &github_scope(&api, &["acme/widget"], Some("github/missing")),
            Policy::for_user_profile(None),
            rc_core::network::ProxySettings::Direct,
            AuditLog::new(std::env::temp_dir().join("rc-audit.log"), false),
            Some(Arc::new(store)),
        )
        .err()
        .expect("a missing token account must fail registration");
        assert!(error.contains("no stored secret"), "{error}");
        assert!(api.requests().is_empty());
    }

    #[test]
    fn a_github_tool_needs_no_url_allowlist_and_a_web_tool_still_does() {
        let api = GitHubApi::start();
        let directory = private_workspace();
        let host = AppResearch::new(
            &github_scope(&api, &["acme/widget"], None),
            Policy::for_user_profile(None),
            rc_core::network::ProxySettings::Direct,
            AuditLog::new(directory.path().join("audit.log"), false),
            None,
        )
        .unwrap();
        // A repository argument is not a URL, and the exact-URL list must not be
        // consulted for a GitHub call.
        let metadata = host
            .call("github.repository", &json!({"repository": "acme/widget"}))
            .unwrap();
        assert_eq!(metadata["full_name"], "acme/widget");
        let error = host
            .call("web.fetch", &json!({"url": "https://example.test/x"}))
            .unwrap_err();
        assert!(error.contains("research.destination_denied"), "{error}");
    }

    #[test]
    fn the_application_dispatches_pull_request_checks_through_the_approved_scope() {
        let api = GitHubApi::start();
        let directory = private_workspace();
        let host = AppResearch::new(
            &github_scope(&api, &["acme/widget"], None),
            Policy::for_user_profile(None),
            rc_core::network::ProxySettings::Direct,
            AuditLog::new(directory.path().join("audit.log"), false),
            None,
        )
        .unwrap();
        let answer = host
            .call(
                "github.pull_request_checks",
                &json!({"repository": "acme/widget", "number": 7}),
            )
            .unwrap();
        assert_eq!(answer["pull_request"]["number"], 7);
        assert_eq!(answer["checks"][0]["conclusion"], "success");
        assert_eq!(answer["checks_evidence"]["untrusted"], true);
        assert_eq!(
            answer["pull_request_evidence"]["resolved_commit"],
            "00112233445566778899aabbccddeeff00112233"
        );
        assert_eq!(api.requests().len(), 2);
        let error = host
            .call(
                "github.pull_request_checks",
                &json!({"repository": "acme/widget", "number": 0}),
            )
            .unwrap_err();
        assert!(error.contains("schema"), "{error}");
        assert_eq!(
            api.requests().len(),
            2,
            "invalid arguments never reach the API"
        );
    }

    #[test]
    fn two_isolated_users_cannot_read_each_others_account_or_repository() {
        let api = GitHubApi::start();
        let directory = private_workspace();
        let alice_store = Arc::new(rc_core::secrets::MemoryStore::new());
        let bob_store = Arc::new(rc_core::secrets::MemoryStore::new());
        let alice = AppResearch::new_for_owner_with_gate(
            &github_scope(&api, &["acme/widget"], None),
            Policy::for_user_profile(None),
            rc_core::network::ProxySettings::Direct,
            AuditLog::new(directory.path().join("alice-audit.log"), false),
            Some(alice_store),
            "alice",
            None,
        )
        .unwrap();
        let bob_scope = ResearchScope {
            urls: vec![api.base()],
            zone: "loopback".into(),
            workspace: None,
            github: Some(GitHubScope {
                repositories: vec!["bob/project".into()],
                api_base: Some(api.base()),
                ..GitHubScope::default()
            }),
        };
        let bob = AppResearch::new_for_owner_with_gate(
            &bob_scope,
            Policy::for_user_profile(None),
            rc_core::network::ProxySettings::Direct,
            AuditLog::new(directory.path().join("bob-audit.log"), false),
            Some(bob_store),
            "bob",
            None,
        )
        .unwrap();
        let alice_read = alice
            .call("github.repository", &json!({"repository": "acme/widget"}))
            .unwrap();
        assert_eq!(alice_read["full_name"], "acme/widget");
        let before = api.requests().len();
        let error = bob
            .call("github.repository", &json!({"repository": "acme/widget"}))
            .unwrap_err();
        assert!(error.contains("github.repository_not_approved"), "{error}");
        assert_eq!(
            api.requests().len(),
            before,
            "Bob sends no request for Alice's repository"
        );

        // A host built for Bob cannot adopt Alice's connection scope at all.
        let mut alice_scope = github_scope(&api, &["acme/widget"], None);
        alice_scope.github.as_mut().unwrap().owner = "alice".into();
        let error = AppResearch::new_for_owner_with_gate(
            &alice_scope,
            Policy::for_user_profile(None),
            rc_core::network::ProxySettings::Direct,
            AuditLog::new(directory.path().join("bob-audit.log"), false),
            Some(Arc::new(rc_core::secrets::MemoryStore::new())),
            "bob",
            None,
        )
        .err()
        .expect("another owner's scope must be refused");
        assert!(error.contains("another owner"), "{error}");
    }

    #[test]
    fn revocation_at_the_host_boundary_withholds_a_pending_read_and_blocks_further_requests() {
        let mut scope = GitHubScope {
            id: "github".into(),
            owner: "alice".into(),
            label: "GitHub".into(),
            repositories: vec!["acme/widget".into()],
            api_base: None,
            token_account: None,
            reads: Some(rc_core::github_connection::all_github_reads()),
            enabled: true,
            revoked_at: None,
            revision: 1,
        };
        let gate = Arc::new(GitHubConnectionGate::from_scope(&scope).unwrap());
        let hook_gate = Arc::clone(&gate);
        let api = GitHubApi::start_with_hook(Some(Arc::new(move |target: &str| {
            if target == "/repos/acme/widget/pulls/7" {
                hook_gate.revoke(55);
            }
        })));
        scope.api_base = Some(api.base());
        let directory = private_workspace();
        let scope = ResearchScope {
            urls: vec![api.base()],
            zone: "loopback".into(),
            workspace: None,
            github: Some(scope),
        };
        let host = AppResearch::new_for_owner_with_gate(
            &scope,
            Policy::for_user_profile(None),
            rc_core::network::ProxySettings::Direct,
            AuditLog::new(directory.path().join("audit.log"), false),
            Some(Arc::new(rc_core::secrets::MemoryStore::new())),
            "alice",
            Some(Arc::clone(&gate)),
        )
        .unwrap();
        let error = host
            .call(
                "github.pull_request_checks",
                &json!({"repository": "acme/widget", "number": 7}),
            )
            .unwrap_err();
        assert!(error.contains("github.grant_revoked"), "{error}");
        assert_eq!(
            api.requests().len(),
            1,
            "checks request never left after revocation"
        );
        let before = api.requests().len();
        let error = host
            .call("github.repository", &json!({"repository": "acme/widget"}))
            .unwrap_err();
        assert!(error.contains("github.grant_revoked"), "{error}");
        assert_eq!(api.requests().len(), before, "no request after revocation");
    }

    #[test]
    fn an_unapproved_url_is_refused_before_any_request() {
        let directory = tempfile::tempdir().unwrap();
        let host = AppResearch::new(
            &scoped_config(None),
            Policy::for_user_profile(None),
            rc_core::network::ProxySettings::Direct,
            AuditLog::new(directory.path().join("audit.log"), false),
            None,
        )
        .unwrap();
        let error = host
            .call("web.fetch", &json!({"url": "https://example.test/other"}))
            .unwrap_err();
        assert!(error.contains("research.destination_denied"), "{error}");
    }
}
