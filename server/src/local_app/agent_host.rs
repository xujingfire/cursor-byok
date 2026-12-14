//! Check the actual Grok Build Agent Host after the IDE has reloaded settings.
//! Two windows can race to start the shared host with different HTTP modes.
use std::{
    io,
    os::unix::fs::{FileTypeExt, MetadataExt},
    path::Path,
    time::Duration,
};

use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
};
use hudsucker::{
    hyper::client::conn::http2::{self, SendRequest},
    hyper_util::rt::{TokioExecutor, TokioIo},
};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::{
    net::UnixStream,
    time::{timeout, Instant},
};

use crate::{Error, Result};

const GUARD: &str = "agent_host_shutdown_unless_working.v1";
const SOCKET: &str = ".grok/agent-host-daemon/daemon.sock";
type SocketIdentity = (u64, u64, i64, i64);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DaemonInfo {
    api_schema_revision: String,
    process_pid: u32,
    local_loop_enabled: bool,
    build_identity: String,
    #[serde(default)]
    capabilities: Vec<String>,
}

impl DaemonInfo {
    // Grok Build omits the compatibility flag for HTTP/2. An opaque identity
    // (e.g. an older commit hash), remote host or future format is not evidence.
    fn uses_sse(&self) -> Option<bool> {
        let mut parts = self.build_identity.split(':');
        if self.api_schema_revision != "1"
            || !self.local_loop_enabled
            || !matches!(parts.next(), Some("cursor-ide-shared" | "molten-glass"))
            || !parts.clone().any(|s| s == "--local-loop")
        {
            return None;
        }
        if parts
            .clone()
            .any(|s| s.starts_with("--http-compatibility="))
        {
            return None;
        }
        if !parts.any(|s| s == "--http-compatibility") {
            return Some(false);
        }
        match parts.next() {
            Some("http1.1") => Some(true),
            Some("http1.0" | "http2") => Some(false),
            _ => None,
        }
    }
}

#[derive(Default)]
pub(super) struct Monitor {
    healthy_socket: Option<SocketIdentity>,
    suspect: Option<u32>,
    last_reloaded: Option<u32>,
    attempts: u8,
    retry_after: Option<Instant>,
}

impl Monitor {
    pub(super) fn ready(&self) -> bool {
        self.suspect.is_none()
    }

    pub(super) async fn check(&mut self, home: &Path) -> Result<()> {
        let path = home.join(SOCKET);
        let metadata = match path.symlink_metadata() {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                self.suspect = None;
                self.healthy_socket = None;
                return Ok(());
            }
            Err(e) => return Err(e.into()),
        };
        if !metadata.file_type().is_socket() || metadata.uid() != home.metadata()?.uid() {
            return Ok(());
        }
        // HTTP mode is fixed at launch. Do not keep an idle host alive with RPCs.
        let socket_id = (
            metadata.dev(),
            metadata.ino(),
            metadata.ctime(),
            metadata.ctime_nsec(),
        );
        if self.healthy_socket == Some(socket_id) {
            return Ok(());
        }
        self.healthy_socket = None;
        timeout(Duration::from_secs(2), async {
            let socket = UnixStream::connect(path).await?;
            let peer = socket.peer_cred()?;
            if peer.uid() != metadata.uid() {
                return Ok(());
            }
            let Some(pid) = peer.pid().and_then(|id| u32::try_from(id).ok()) else {
                return Ok(());
            };
            // Keep the check and guarded shutdown on the very same local connection.
            // A replacement process must never receive its predecessor's shutdown.
            let (mut sender, connection) =
                http2::handshake(TokioExecutor::new(), TokioIo::new(socket))
                    .await
                    .map_err(io::Error::other)?;
            tokio::select! {
                result = self.inspect(pid, &mut sender, socket_id) => result,
                result = connection => result.map_err(|e| io::Error::other(e).into()),
            }
        })
        .await
        .map_err(|_| Error::Protocol("Grok Build Agent Host check timed out".into()))?
    }

    async fn inspect(
        &mut self,
        pid: u32,
        sender: &mut SendRequest<Body>,
        socket_id: SocketIdentity,
    ) -> Result<()> {
        let (status, response) = rpc(
            sender,
            "GetDaemonInfo",
            json!({
                "expectedApiSchemaRevision": "1", "desiredLocalLoopEnabled": true
            }),
        )
        .await?;
        if status != StatusCode::OK {
            return Ok(());
        }
        let info: DaemonInfo = serde_json::from_value(response)?;
        if info.process_pid != pid {
            return Ok(());
        }
        match info.uses_sse() {
            None => return Ok(()),
            Some(true) => {
                if !self.ready() {
                    tracing::info!(pid, "Grok Build Agent Host is using HTTP/1.1 SSE");
                }
                *self = Self::default();
                self.healthy_socket = Some(socket_id);
                return Ok(());
            }
            Some(false) => {}
        }
        // Let a normal IDE restart settle first. Limit replacements until a
        // healthy host is observed, even if an upgrade keeps launching HTTP/2.
        if self.suspect.replace(pid) != Some(pid) {
            tracing::warn!(pid, "Grok Build Agent Host is not using HTTP/1.1 SSE");
            return Ok(());
        }
        if self.last_reloaded == Some(pid)
            || self.attempts >= 2
            || self
                .retry_after
                .is_some_and(|deadline| Instant::now() < deadline)
            || !info.capabilities.iter().any(|c| c == GUARD)
        {
            return Ok(());
        }
        // The daemon atomically checks turns, pending user input, shells and
        // subagents. Loaded sessions alone don't indicate whether work is active.
        // Reserve the attempt before sending. A disconnect may mean that the
        // request succeeded even when we did not receive the response.
        self.last_reloaded = Some(pid);
        self.attempts += 1;
        let (status, response) = rpc(
            sender,
            "ShutdownDaemon",
            json!({
                "reason": "Reload Grok Build HTTP compatibility settings for local BYOK",
                "onlyIfNoRunningWork": true, "endShells": false
            }),
        )
        .await?;
        if response["code"] == "failed_precondition" {
            self.last_reloaded = None;
            self.attempts -= 1;
            self.retry_after = Some(Instant::now() + Duration::from_secs(30));
            return Ok(());
        }
        if status == StatusCode::OK && response["shutdownScheduled"] == true {
            tracing::info!(
                pid,
                "idle Grok Build Agent Host scheduled for HTTP/1.1 reload"
            );
        } else {
            tracing::warn!(pid, %status, "Grok Build declined Agent Host reload");
        }
        Ok(())
    }
}

async fn rpc(
    sender: &mut SendRequest<Body>,
    method: &str,
    body: Value,
) -> Result<(StatusCode, Value)> {
    let request = Request::post(format!(
        "http://localhost/agent.v1.AgentHostService/{method}"
    ))
    .header("content-type", "application/json")
    .header("connect-protocol-version", "1")
    .body(Body::from(body.to_string()))
    .expect("static Agent Host request");
    let response = sender
        .send_request(request)
        .await
        .map_err(io::Error::other)?;
    let status = response.status();
    let bytes = to_bytes(Body::new(response.into_body()), 128 * 1024)
        .await
        .map_err(io::Error::other)?;
    Ok((status, serde_json::from_slice(&bytes)?))
}

#[cfg(test)]
mod tests;
