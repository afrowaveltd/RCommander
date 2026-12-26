use rc_agent::{McpClient, McpClientConfig, Transport};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::mpsc;
use std::time::{Duration, Instant};

#[test]
fn the_application_registers_and_dispatches_scoped_research() {
    let profile = tempfile::tempdir().unwrap();
    let workspace = profile.path().join("approved");
    std::fs::create_dir(&workspace).unwrap();
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&workspace, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let document = format!("{origin}/document");
    let artifact = format!("{origin}/artifact.bin");
    let (observed, requests) = mpsc::channel();
    let (stop, stopping) = mpsc::channel();
    let server = std::thread::spawn(move || {
        let until = Instant::now() + Duration::from_secs(8);
        while stopping.try_recv().is_err() && Instant::now() < until {
            let Ok((mut socket, _)) = listener.accept() else {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            };
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut reader = BufReader::new(&mut socket);
            let mut request = String::new();
            reader.read_line(&mut request).unwrap();
            let path = request.split_whitespace().nth(1).unwrap().to_string();
            loop {
                request.clear();
                if reader.read_line(&mut request).unwrap() == 0 || request == "\r\n" {
                    break;
                }
            }
            observed.send(path.clone()).unwrap();
            let body = if path == "/document" {
                "Source text for research."
            } else {
                "Inert artifact bytes."
            };
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nETag: \"fixture-v1\"\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
        }
    });
    let config_file = format!(
        "[agent]\nprofile = \"user\"\nsandbox_roots = [{}]\naudit = true\n\n[agent.research]\nurls = [{}, {}]\nzone = \"loopback\"\nworkspace = {}\n",
        json!(workspace),
        json!(document),
        json!(artifact),
        json!(workspace),
    );
    std::fs::write(profile.path().join("settings.toml"), config_file).unwrap();
    let mut config = McpClientConfig::stdio("app", env!("CARGO_BIN_EXE_rcommander"))
        .with_arg("mcp")
        .with_arg("--no-ask")
        .with_timeout_ms(3_000);
    if let Transport::Stdio { env, .. } = &mut config.transport {
        env.insert(
            "RCOMMANDER_CONFIG_DIR".into(),
            profile.path().to_str().unwrap().into(),
        );
    }
    let mut app = McpClient::connect(&config).unwrap();
    let names = app
        .tools()
        .into_iter()
        .map(|tool| tool.name)
        .collect::<Vec<_>>();
    assert!(names.iter().any(|name| name == "list_directory"));
    for expected in ["web.fetch", "web.extract", "web.links", "web.download"] {
        assert!(
            names.iter().any(|name| name == expected),
            "missing {expected}"
        );
    }
    assert!(names.iter().all(|name| name != "web.search"));

    let call = |app: &mut McpClient, tool, url: &str| {
        let reply = app.call_tool(tool, json!({"url":url})).unwrap();
        assert!(!reply.is_error, "{}", reply.text);
        serde_json::from_str::<Value>(&reply.text).unwrap()
    };
    let fetched = call(&mut app, "web.fetch", &document);
    assert_eq!(fetched["text"].as_str(), Some("Source text for research."));
    assert_eq!(fetched["source"]["revision"], "\"fixture-v1\"");
    assert_eq!(
        fetched["source"]["content_hash"].as_str().unwrap().len(),
        64
    );
    let excerpt = call(&mut app, "web.extract", &document);
    assert_eq!(excerpt["text"], fetched["text"]);
    let downloaded = call(&mut app, "web.download", &artifact);
    assert_eq!(downloaded["bytes"], 21);
    assert_eq!(
        std::fs::read(workspace.join("artifact.bin")).unwrap(),
        b"Inert artifact bytes."
    );

    let denied = app
        .call_tool("web.fetch", json!({"url": format!("{origin}/outside")}))
        .unwrap();
    assert!(denied.is_error);
    assert!(
        denied.text.contains("research.destination_denied"),
        "{}",
        denied.text
    );
    app.close().unwrap();
    stop.send(()).unwrap();
    server.join().unwrap();
    assert_eq!(
        requests.try_iter().collect::<Vec<_>>(),
        ["/document", "/artifact.bin"]
    );
    assert_eq!(std::fs::read_dir(workspace).unwrap().count(), 1);
    let audit = std::fs::read_dir(profile.path())
        .unwrap()
        .map(Result::unwrap)
        .find(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("research-egress-")
        })
        .unwrap()
        .path();
    let records = rc_core::audit::AuditLog::new(&audit, true).read();
    let receipts: Vec<_> = records
        .iter()
        .filter(|record| record.operation == "request")
        .collect();
    assert_eq!(receipts.len(), 2);
    assert!(receipts[0].note.contains("bytes=25"));
    assert!(receipts[1].note.contains("bytes=21"));
    assert!(rc_core::audit::verify(&audit).is_intact());
}
