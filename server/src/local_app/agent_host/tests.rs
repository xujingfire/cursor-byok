//! Exercise Connect over an isolated Unix socket. No IDE or provider is involved.
use std::{
    convert::Infallible,
    fs, process,
    sync::atomic::{AtomicUsize, Ordering},
    sync::Arc,
};

use axum::http::Response;
use hudsucker::hyper::{body::Incoming, server::conn::http2::Builder, service::service_fn};
use tokio::net::UnixListener;

use super::*;

const DEFAULT: &str = "cursor-ide-shared:3.34.14:commit:--detached:--local-loop";
const SSE: &str = "molten-glass:3.34.14:commit:--http-compatibility:http1.1:--local-loop";

fn info(identity: &str) -> Value {
    json!({
        "apiSchemaRevision": "1",
        "processPid": process::id(),
        "buildIdentity": identity,
        "localLoopEnabled": true,
        "runningSessionCount": 5,
        "capabilities": [GUARD]
    })
}

#[test]
fn only_recognizes_known_local_launch_formats() {
    let mode = |id: &str| {
        serde_json::from_value::<DaemonInfo>(info(id))
            .unwrap()
            .uses_sse()
    };
    assert_eq!(mode(DEFAULT), Some(false));
    assert_eq!(mode(SSE), Some(true));
    assert_eq!(mode(&SSE.replace("http1.1", "http1.0")), Some(false));
    for id in [
        "commit",
        "molten-glass-ssh:3.34:--local-loop",
        "cursor-ide-shared:3.34",
        "molten-glass:--local-loop:--http-compatibility",
        "molten-glass:--local-loop:--http-compatibility:new",
        "cursor-ide-shared:--local-loop:--http-compatibility=http1.1",
    ] {
        assert_eq!(mode(id), None, "{id}");
    }
}

async fn tick(monitor: &mut Monitor, report: Value, busy: bool) -> usize {
    // Keep below the macOS sockaddr_un path limit even with long system temp paths.
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let path = home.path().join(SOCKET);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let listener = UnixListener::bind(path).unwrap();
    let requests = Arc::new(AtomicUsize::new(0));
    let count = requests.clone();
    let service = service_fn(move |req: Request<Incoming>| {
        let requests = count.clone();
        let report = report.clone();
        async move {
            assert_eq!(req.headers()["connect-protocol-version"], "1");
            let (parts, body) = req.into_parts();
            let payload: Value =
                serde_json::from_slice(&to_bytes(Body::new(body), 4096).await.unwrap()).unwrap();
            let mut status = StatusCode::OK;
            let reply = match parts.uri.path() {
                "/agent.v1.AgentHostService/GetDaemonInfo" => {
                    assert_eq!(payload["expectedApiSchemaRevision"], "1");
                    report
                }
                "/agent.v1.AgentHostService/ShutdownDaemon" => {
                    requests.fetch_add(1, Ordering::Relaxed);
                    assert_eq!(payload["onlyIfNoRunningWork"], true);
                    assert_eq!(payload["endShells"], false);
                    if busy {
                        status = StatusCode::BAD_REQUEST;
                        json!({"code": "failed_precondition"})
                    } else {
                        json!({"shutdownScheduled": true})
                    }
                }
                _ => panic!("unexpected Agent Host request"),
            };
            Ok::<_, Infallible>(
                Response::builder()
                    .status(status)
                    .body(Body::from(reply.to_string()))
                    .unwrap(),
            )
        }
    });
    let serve = async {
        let (socket, _) = listener.accept().await.unwrap();
        let _ = Builder::new(TokioExecutor::new())
            .serve_connection(TokioIo::new(socket), service)
            .await;
    };
    tokio::select! {
        result = monitor.check(home.path()) => result.unwrap(),
        () = serve => panic!("test daemon connection ended unexpectedly"),
    }
    requests.load(Ordering::Relaxed)
}

#[tokio::test]
async fn rechecks_the_winning_host_and_stops_after_reconnect() {
    let mut monitor = Monitor::default();
    assert_eq!(tick(&mut monitor, info(DEFAULT), false).await, 0);
    assert!(!monitor.ready());
    assert_eq!(tick(&mut monitor, info(DEFAULT), false).await, 1);
    assert_eq!(tick(&mut monitor, info(DEFAULT), false).await, 0);
    assert!(!monitor.ready());
    assert_eq!(tick(&mut monitor, info(SSE), false).await, 0);
    assert!(monitor.ready());
    assert!(monitor.healthy_socket.is_some());
    assert_eq!(tick(&mut monitor, info(SSE), false).await, 0);
    // A subsequent upgrade can replace the healthy socket without changing settings.
    assert_eq!(tick(&mut monitor, info(DEFAULT), false).await, 0);
    assert!(!monitor.ready());
    assert_eq!(tick(&mut monitor, info(SSE), false).await, 0);
    assert!(monitor.ready());
}

#[tokio::test]
async fn busy_daemon_is_never_forced_and_retries_only_after_backoff() {
    let mut monitor = Monitor::default();
    assert_eq!(tick(&mut monitor, info(DEFAULT), true).await, 0);
    assert_eq!(tick(&mut monitor, info(DEFAULT), true).await, 1);
    assert_eq!(tick(&mut monitor, info(DEFAULT), false).await, 0);
    monitor.retry_after = Some(Instant::now());
    assert_eq!(tick(&mut monitor, info(DEFAULT), false).await, 1);
}

#[tokio::test]
async fn skips_foreign_hosts_unsupported_schemas_and_unguarded_shutdowns() {
    for (key, value) in [
        ("processPid", json!(process::id() + 1)),
        ("localLoopEnabled", json!(false)),
        ("apiSchemaRevision", json!("2")),
        ("capabilities", json!([])),
    ] {
        let mut report = info(DEFAULT);
        report[key] = value;
        let mut monitor = Monitor::default();
        for _ in 0..3 {
            assert_eq!(tick(&mut monitor, report.clone(), false).await, 0);
        }
    }
}

#[tokio::test]
async fn replacement_budget_prevents_restart_loops() {
    let mut monitor = Monitor {
        attempts: 2,
        ..Default::default()
    };
    for _ in 0..3 {
        assert_eq!(tick(&mut monitor, info(DEFAULT), false).await, 0);
    }
    assert_eq!(tick(&mut monitor, info(SSE), false).await, 0);
    assert_eq!(monitor.attempts, 0);
}

/// Opt-in compatibility check for a locally running Grok Build. Only GetDaemonInfo is sent.
#[tokio::test]
#[ignore = "requires a running Grok Build Agent Host on HTTP/1.1"]
async fn live_agent_host_reports_sse() {
    let socket = UnixStream::connect(dirs::home_dir().unwrap().join(SOCKET))
        .await
        .unwrap();
    let pid = socket.peer_cred().unwrap().pid().unwrap() as u32;
    let (mut sender, connection) = http2::handshake(TokioExecutor::new(), TokioIo::new(socket))
        .await
        .unwrap();
    let task = tokio::spawn(connection);
    let (status, response) = timeout(
        Duration::from_secs(2),
        rpc(
            &mut sender,
            "GetDaemonInfo",
            json!({"expectedApiSchemaRevision":"1","desiredLocalLoopEnabled":true}),
        ),
    )
    .await
    .unwrap()
    .unwrap();
    task.abort();
    assert_eq!(status, StatusCode::OK);
    let host: DaemonInfo = serde_json::from_value(response).unwrap();
    assert_eq!(host.process_pid, pid);
    assert!(host.capabilities.iter().any(|cap| cap == GUARD));
    assert_eq!(host.uses_sse(), Some(true));
}
