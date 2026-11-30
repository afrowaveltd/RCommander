//! Owner-scoped research registration for the application's stdio MCP server.
use rc_agent::{ResearchHost, ToolDescriptor};
use rc_core::{audit::AuditLog, config::ResearchScope, policy::Policy};
use rc_network::egress::{
    CallerScope, DownloadEffect, EgressBroker, EgressGrant, LogicalDestination, OriginScope,
    WebOperation, Zone,
};
use rc_research::{ResearchLimits, ResearchService, tool_descriptions};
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
}

impl AppResearch {
    pub(crate) fn new(
        config: &ResearchScope,
        policy: Policy,
        proxy: rc_core::network::ProxySettings,
        audit: AuditLog,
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
        Self::register(config, proxy, approved, zone, broker)
    }

    fn register(
        config: &ResearchScope,
        proxy: rc_core::network::ProxySettings,
        approved: Vec<LogicalDestination>,
        zone: Zone,
        broker: Arc<EgressBroker>,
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
            proxy,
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
        let tools = tool_descriptions()
            .into_iter()
            .filter(|tool| {
                !tool.publishes_query && (tool.name != "web.download" || config.workspace.is_some())
            })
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
        })
    }
}

impl ResearchHost for AppResearch {
    fn tools(&self) -> Vec<ToolDescriptor> {
        self.tools.clone()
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
        let approved = arguments["url"]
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
        self.transport
            .call("web", name.trim_start_matches("web."), arguments)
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
        )
        .unwrap();
        let names: Vec<String> = host.tools().into_iter().map(|tool| tool.name).collect();
        assert!(
            !names.iter().any(|name| name == "web.download"),
            "{names:?}"
        );
        assert!(names.iter().any(|name| name == "web.fetch"), "{names:?}");
    }

    #[test]
    fn an_unapproved_url_is_refused_before_any_request() {
        let directory = tempfile::tempdir().unwrap();
        let host = AppResearch::new(
            &scoped_config(None),
            Policy::for_user_profile(None),
            rc_core::network::ProxySettings::Direct,
            AuditLog::new(directory.path().join("audit.log"), false),
        )
        .unwrap();
        let error = host
            .call("web.fetch", &json!({"url": "https://example.test/other"}))
            .unwrap_err();
        assert!(error.contains("research.destination_denied"), "{error}");
    }
}
