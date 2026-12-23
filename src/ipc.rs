//! Local control channel for agents running inside yvo.
//!
//! The TUI owns all workspace state, so an agent process cannot safely write
//! SQLite or git worktrees on its own. Instead, agents invoke the `yvo` CLI,
//! which connects to a user-only Unix socket under the yvo config directory.
//! The TUI receives the request on its event loop, performs the work through
//! its normal workers, and returns a JSON response to the waiting CLI.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Sender};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};

use crate::model::DelegationResult;

pub const CONTROL_PROTOCOL: u32 = 1;

/// Maximum accepted request or response size. Prompts can be large, but not
/// unbounded.
pub const MAX_CONTROL_MESSAGE_BYTES: usize = 256 * 1024;

/// How long a CLI request waits for the TUI to finish the operation.
pub const DEFAULT_CONTROL_TIMEOUT: Duration = Duration::from_secs(120);

/// Maximum number of simultaneously connected control clients.
const MAX_CONTROL_CONNECTIONS: usize = 32;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ControlRequest {
    pub protocol: u32,
    #[serde(flatten)]
    pub command: ControlCommand,
}

impl ControlRequest {
    pub fn split_out(params: SplitOutParams) -> Self {
        Self {
            protocol: CONTROL_PROTOCOL,
            command: ControlCommand::SplitOut(params),
        }
    }

    pub fn delegate(params: SplitOutParams) -> Self {
        Self {
            protocol: CONTROL_PROTOCOL,
            command: ControlCommand::Delegate(params),
        }
    }

    pub fn delegation_status(
        source_session_id: Option<String>,
        session_id: Option<String>,
        delegation_id: Option<String>,
    ) -> Self {
        Self {
            protocol: CONTROL_PROTOCOL,
            command: ControlCommand::DelegationStatus {
                source_session_id,
                session_id,
                delegation_id,
            },
        }
    }

    pub fn delegation_result(
        source_session_id: Option<String>,
        session_id: Option<String>,
        delegation_id: Option<String>,
    ) -> Self {
        Self {
            protocol: CONTROL_PROTOCOL,
            command: ControlCommand::DelegationResult {
                source_session_id,
                session_id,
                delegation_id,
            },
        }
    }

    pub fn delegation_finish(
        source_session_id: Option<String>,
        session_id: Option<String>,
        delegation_id: Option<String>,
        result: DelegationResult,
        result_path: Option<String>,
    ) -> Self {
        Self {
            protocol: CONTROL_PROTOCOL,
            command: ControlCommand::DelegationFinish {
                source_session_id,
                session_id,
                delegation_id,
                result,
                result_path,
            },
        }
    }

    pub fn delegation_followup(
        source_session_id: Option<String>,
        session_id: Option<String>,
        delegation_id: Option<String>,
        text: String,
        submit: bool,
    ) -> Self {
        Self {
            protocol: CONTROL_PROTOCOL,
            command: ControlCommand::DelegationFollowup {
                source_session_id,
                session_id,
                delegation_id,
                text,
                submit,
                message_only: false,
            },
        }
    }

    pub fn delegation_message(
        source_session_id: Option<String>,
        session_id: Option<String>,
        delegation_id: Option<String>,
        text: String,
        submit: bool,
    ) -> Self {
        Self {
            protocol: CONTROL_PROTOCOL,
            command: ControlCommand::DelegationFollowup {
                source_session_id,
                session_id,
                delegation_id,
                text,
                submit,
                message_only: true,
            },
        }
    }

    pub fn delegation_cancel(
        source_session_id: Option<String>,
        session_id: Option<String>,
        delegation_id: Option<String>,
        subtree: bool,
    ) -> Self {
        Self {
            protocol: CONTROL_PROTOCOL,
            command: ControlCommand::DelegationCancel {
                source_session_id,
                session_id,
                delegation_id,
                subtree,
            },
        }
    }

    pub fn delegation_retry(delegation_id: String) -> Self {
        Self {
            protocol: CONTROL_PROTOCOL,
            command: ControlCommand::DelegationRetry { delegation_id },
        }
    }

    pub fn delegation_integrate(source_session_id: Option<String>, session_id: String) -> Self {
        Self {
            protocol: CONTROL_PROTOCOL,
            command: ControlCommand::DelegationIntegrate {
                source_session_id,
                session_id,
            },
        }
    }

    pub fn related(source_session_id: Option<String>) -> Self {
        Self {
            protocol: CONTROL_PROTOCOL,
            command: ControlCommand::Related { source_session_id },
        }
    }

    pub fn pull_requests(source_session_id: Option<String>) -> Self {
        Self {
            protocol: CONTROL_PROTOCOL,
            command: ControlCommand::PullRequests { source_session_id },
        }
    }

    pub fn link_pull_request(source_session_id: Option<String>, input: String) -> Self {
        Self {
            protocol: CONTROL_PROTOCOL,
            command: ControlCommand::LinkPullRequest {
                source_session_id,
                input,
            },
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case")]
pub enum ControlCommand {
    SplitOut(SplitOutParams),
    Delegate(SplitOutParams),
    DelegationStatus {
        source_session_id: Option<String>,
        session_id: Option<String>,
        delegation_id: Option<String>,
    },
    DelegationResult {
        source_session_id: Option<String>,
        session_id: Option<String>,
        delegation_id: Option<String>,
    },
    DelegationFinish {
        source_session_id: Option<String>,
        session_id: Option<String>,
        delegation_id: Option<String>,
        result: DelegationResult,
        result_path: Option<String>,
    },
    DelegationFollowup {
        source_session_id: Option<String>,
        session_id: Option<String>,
        delegation_id: Option<String>,
        text: String,
        submit: bool,
        #[serde(default)]
        message_only: bool,
    },
    DelegationCancel {
        source_session_id: Option<String>,
        session_id: Option<String>,
        delegation_id: Option<String>,
        subtree: bool,
    },
    DelegationRetry {
        delegation_id: String,
    },
    DelegationIntegrate {
        source_session_id: Option<String>,
        session_id: String,
    },
    Related {
        source_session_id: Option<String>,
    },
    PullRequests {
        source_session_id: Option<String>,
    },
    LinkPullRequest {
        source_session_id: Option<String>,
        input: String,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct PullRequestInfo {
    pub host: String,
    pub owner_repo: String,
    pub number: u64,
    pub state: String,
    pub is_draft: bool,
    pub title: String,
    pub url: String,
    pub head_ref: String,
    pub base_ref: String,
    pub project_id: String,
    pub project_name: String,
    pub session_id: String,
    pub session_label: String,
    pub depth: usize,
    pub is_current: bool,
    pub is_related: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct SplitOutParams {
    /// Defaults to the `YVO_SESSION_ID` inherited from the yvo-launched agent.
    pub source_session_id: Option<String>,
    /// Target git checkout. Ignored when `project` is also supplied.
    pub repo: Option<String>,
    /// Registered project id or name. Takes precedence over `repo`.
    pub project: Option<String>,
    /// Branch and worktree name. Generated when omitted.
    pub name: Option<String>,
    /// Base branch or ref. Defaults to the target project's leading branch.
    pub base: Option<String>,
    /// Provider override. Defaults to the target project's default provider.
    pub provider: Option<String>,
    /// Provider launch mode for the child. Defaults to
    /// `[orchestration] delegated_agent_mode`. `"none"` disables mode args.
    #[serde(default)]
    pub mode: Option<String>,
    /// Optional initial handoff prompt for the child agent.
    pub prompt: Option<String>,
    /// Client-side timeout in milliseconds. Informational for the server.
    pub timeout_ms: Option<u64>,
    /// Human-readable delegation title.
    #[serde(default)]
    pub title: Option<String>,
    /// Base mode: leading, ref, parent-head, parent-snapshot, sibling-head.
    #[serde(default)]
    pub base_mode: Option<String>,
    /// Sibling session for sibling-head.
    #[serde(default)]
    pub base_session: Option<String>,
    /// Idempotency key. Defaults to the requested branch name.
    #[serde(default)]
    pub request_key: Option<String>,
    /// Leave the child queued and return immediately when true.
    #[serde(default)]
    pub no_wait: bool,
    /// Caller explicitly asked to wait for launch (legacy split-out behavior).
    #[serde(default)]
    pub wait_for_launch: bool,
    /// Brief staged by the CLI under <config>/delegations/pending.
    #[serde(default)]
    pub brief_path: Option<String>,
    #[serde(default)]
    pub brief_sha256: Option<String>,
}

impl SplitOutParams {
    pub fn timeout(&self) -> Duration {
        self.timeout_ms
            .map(Duration::from_millis)
            .unwrap_or(DEFAULT_CONTROL_TIMEOUT)
    }
}

impl ControlCommand {
    pub fn timeout(&self) -> Duration {
        match self {
            Self::SplitOut(params) | Self::Delegate(params) => params.timeout(),
            Self::Related { .. }
            | Self::PullRequests { .. }
            | Self::LinkPullRequest { .. }
            | Self::DelegationStatus { .. }
            | Self::DelegationResult { .. }
            | Self::DelegationFinish { .. }
            | Self::DelegationFollowup { .. }
            | Self::DelegationCancel { .. }
            | Self::DelegationRetry { .. }
            | Self::DelegationIntegrate { .. } => DEFAULT_CONTROL_TIMEOUT,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct RelatedAgentInfo {
    pub session_id: String,
    pub project_id: String,
    pub project_name: String,
    pub label: String,
    pub branch_name: String,
    pub worktree_path: String,
    pub provider: String,
    pub role: String,
    pub launch_mode: Option<String>,
    pub status: String,
    pub is_origin: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct DelegationInfo {
    pub id: String,
    pub parent_session_id: String,
    pub child_session_id: Option<String>,
    pub title: String,
    pub state: String,
    pub state_reason: Option<String>,
    pub project_id: Option<String>,
    pub project_name: Option<String>,
    pub repo_path: Option<String>,
    pub branch: Option<String>,
    pub worktree: Option<String>,
    pub base_mode: String,
    pub base_ref: Option<String>,
    pub base_label: Option<String>,
    pub depth: u32,
    pub iteration: u32,
    pub provider: Option<String>,
    pub launch_mode: Option<String>,
    pub result_status: Option<String>,
    pub result_summary: Option<String>,
    pub result_path: Option<String>,
    pub error: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub integrated_at: Option<String>,
    pub integration_commit: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ControlResponse {
    pub protocol: u32,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_added: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delegation_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delegation_state: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result_summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result_path: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub delegations: Vec<DelegationInfo>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub related: Vec<RelatedAgentInfo>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pull_requests: Vec<PullRequestInfo>,
}

impl ControlResponse {
    pub fn success() -> Self {
        Self {
            protocol: CONTROL_PROTOCOL,
            ok: true,
            ..Self::default()
        }
    }

    pub fn error(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            protocol: CONTROL_PROTOCOL,
            ok: false,
            code: Some(code.into()),
            error: Some(message.into()),
            ..Self::default()
        }
    }

    pub fn with_message(mut self, message: impl Into<String>) -> Self {
        self.message = Some(message.into());
        self
    }
}

impl Default for ControlResponse {
    fn default() -> Self {
        Self {
            protocol: CONTROL_PROTOCOL,
            ok: false,
            code: None,
            error: None,
            message: None,
            session_id: None,
            group_id: None,
            group_label: None,
            project: None,
            project_added: None,
            branch: None,
            worktree: None,
            provider: None,
            status: None,
            delegation_id: None,
            delegation_state: None,
            result_summary: None,
            result_path: None,
            delegations: Vec::new(),
            related: Vec::new(),
            pull_requests: Vec::new(),
        }
    }
}

/// A request forwarded from the socket listener to the TUI event loop.
pub struct IncomingControlRequest {
    pub request: ControlRequest,
    pub respond: Sender<ControlResponse>,
}

/// Owns the listening socket and the accept thread. Dropping it removes the
/// socket file and stops the accept loop.
pub struct ControlServer {
    path: PathBuf,
    shutdown: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl ControlServer {
    pub fn start(path: PathBuf, tx: Sender<IncomingControlRequest>) -> Result<Self> {
        prepare_socket_path(&path)?;
        let listener = UnixListener::bind(&path)
            .with_context(|| format!("failed to bind control socket {}", path.display()))?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))
            .with_context(|| format!("failed to secure control socket {}", path.display()))?;
        listener
            .set_nonblocking(true)
            .context("failed to configure control socket")?;

        let shutdown = Arc::new(AtomicBool::new(false));
        let thread_shutdown = Arc::clone(&shutdown);
        let active_connections = Arc::new(AtomicUsize::new(0));
        let handle = thread::spawn(move || {
            while !thread_shutdown.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _addr)) => {
                        if active_connections.fetch_add(1, Ordering::AcqRel)
                            >= MAX_CONTROL_CONNECTIONS
                        {
                            active_connections.fetch_sub(1, Ordering::AcqRel);
                            let _ = write_response(
                                stream,
                                &ControlResponse::error(
                                    "busy",
                                    "yvo is handling too many agent control requests. Try again shortly.",
                                ),
                            );
                            continue;
                        }
                        let tx = tx.clone();
                        let connections = Arc::clone(&active_connections);
                        thread::spawn(move || {
                            handle_connection(stream, tx);
                            connections.fetch_sub(1, Ordering::AcqRel);
                        });
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(50));
                    }
                    Err(err) => {
                        crate::logger::debug(&format!("control socket accept failed: {err}"));
                        thread::sleep(Duration::from_millis(100));
                    }
                }
            }
        });

        Ok(Self {
            path,
            shutdown,
            handle: Some(handle),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ControlServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        match fs::symlink_metadata(&self.path) {
            Ok(metadata) if metadata.file_type().is_socket() => {
                let _ = fs::remove_file(&self.path);
            }
            _ => {}
        }
    }
}

fn prepare_socket_path(path: &Path) -> Result<()> {
    if !path.exists() {
        return Ok(());
    }
    let metadata = fs::symlink_metadata(path)
        .with_context(|| format!("failed to inspect {}", path.display()))?;
    if !metadata.file_type().is_socket() {
        bail!(
            "control socket path {} already exists and is not a socket. Remove it or set YVO_SOCKET to a different path.",
            path.display()
        );
    }
    // The single-instance lock guarantees no other yvo owns this directory, so
    // any pre-existing socket is left over from a previous process.
    fs::remove_file(path)
        .with_context(|| format!("failed to remove stale control socket {}", path.display()))?;
    Ok(())
}

fn handle_connection(stream: UnixStream, tx: Sender<IncomingControlRequest>) {
    if let Err(err) = prepare_connection(&stream) {
        let _ = write_response(
            stream,
            &ControlResponse::error(
                "io_error",
                format!("failed to configure the control connection: {err}"),
            ),
        );
        return;
    }

    let request = match read_request(&stream) {
        Ok(request) => request,
        Err(err) => {
            let _ = write_response(
                stream,
                &ControlResponse::error("invalid_request", err.to_string()),
            );
            return;
        }
    };
    if request.protocol != CONTROL_PROTOCOL {
        let _ = write_response(
            stream,
            &ControlResponse::error(
                "protocol_mismatch",
                format!(
                    "This yvo CLI speaks control protocol {} but yvo speaks {}. Use the YVO_BIN path injected by yvo or update yvo.",
                    request.protocol, CONTROL_PROTOCOL
                ),
            ),
        );
        return;
    }

    let timeout = request.command.timeout().min(Duration::from_secs(600));
    let (response_tx, response_rx) = mpsc::channel();
    if tx
        .send(IncomingControlRequest {
            request,
            respond: response_tx,
        })
        .is_err()
    {
        let _ = write_response(
            stream,
            &ControlResponse::error("not_running", "yvo is shutting down."),
        );
        return;
    }

    match response_rx.recv_timeout(timeout) {
        Ok(response) => {
            let _ = write_response(stream, &response);
        }
        Err(mpsc::RecvTimeoutError::Timeout) => {
            let _ = write_response(
                stream,
                &ControlResponse::error(
                    "timeout",
                    "yvo did not finish the request in time. The operation may still complete; check yvo before retrying.",
                ),
            );
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            let _ = write_response(
                stream,
                &ControlResponse::error("not_running", "yvo closed the control channel."),
            );
        }
    }
}

/// Put an accepted connection into blocking mode with bounded I/O timeouts.
///
/// The listener is nonblocking so the accept loop can poll for shutdown. On
/// Linux the accepted socket starts blocking, but BSD-derived systems
/// (including macOS) inherit `O_NONBLOCK` from the listener. Without resetting
/// it, the first read can return `WouldBlock` before the client's request
/// arrives, and timeout configuration is not enough to fix that.
fn prepare_connection(stream: &UnixStream) -> std::io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(15)))?;
    stream.set_write_timeout(Some(Duration::from_secs(15)))?;
    Ok(())
}

fn read_request(stream: &UnixStream) -> Result<ControlRequest> {
    let mut reader = BufReader::new(stream);
    let line = read_limited_line(&mut reader, MAX_CONTROL_MESSAGE_BYTES)?;
    if line.is_empty() {
        bail!("empty control request");
    }
    serde_json::from_str(&line).context("invalid control request JSON")
}

fn read_limited_line(reader: &mut impl BufRead, limit: usize) -> Result<String> {
    let mut bytes = Vec::new();
    let mut limited = reader.take(limit as u64 + 1);
    limited
        .read_until(b'\n', &mut bytes)
        .context("failed to read control message")?;
    if bytes.len() > limit {
        bail!("control message exceeds {limit} bytes");
    }
    if bytes.is_empty() {
        return Ok(String::new());
    }
    if let Some(stripped) = bytes.strip_suffix(b"\n") {
        bytes = stripped.to_vec();
    }
    if let Some(stripped) = bytes.strip_suffix(b"\r") {
        bytes = stripped.to_vec();
    }
    Ok(String::from_utf8_lossy(&bytes).to_string())
}

fn write_response(mut stream: UnixStream, response: &ControlResponse) -> Result<()> {
    let encoded = serde_json::to_vec(response)?;
    if encoded.len() > MAX_CONTROL_MESSAGE_BYTES {
        let fallback = serde_json::to_vec(&ControlResponse::error(
            "response_too_large",
            "control response was too large",
        ))?;
        stream.write_all(&fallback)?;
    } else {
        stream.write_all(&encoded)?;
    }
    stream.write_all(b"\n")?;
    stream.flush()?;
    Ok(())
}

/// Send a request to the running yvo TUI and wait for its response.
pub fn send_request(
    socket_path: &Path,
    request: &ControlRequest,
    timeout: Duration,
) -> Result<ControlResponse> {
    let mut stream = UnixStream::connect(socket_path).map_err(|err| {
        anyhow!(
            "could not connect to yvo at {}: {err}. Is yvo running with agent control enabled?",
            socket_path.display()
        )
    })?;
    stream
        .set_read_timeout(Some(timeout + Duration::from_secs(5)))
        .context("failed to configure control socket timeout")?;
    stream
        .set_write_timeout(Some(Duration::from_secs(15)))
        .context("failed to configure control socket timeout")?;

    let mut encoded = serde_json::to_vec(request).context("failed to encode control request")?;
    encoded.push(b'\n');
    if encoded.len() > MAX_CONTROL_MESSAGE_BYTES {
        bail!(
            "control request is too large ({} bytes, limit {}). Shorten the handoff prompt.",
            encoded.len(),
            MAX_CONTROL_MESSAGE_BYTES
        );
    }
    stream
        .write_all(&encoded)
        .context("failed to send control request to yvo")?;
    stream.flush()?;

    let mut reader = BufReader::new(stream);
    let line = read_limited_line(&mut reader, MAX_CONTROL_MESSAGE_BYTES)?;
    if line.is_empty() {
        bail!("yvo closed the control connection without a response");
    }
    let response: ControlResponse =
        serde_json::from_str(&line).context("yvo returned invalid control response JSON")?;
    if response.protocol != CONTROL_PROTOCOL {
        bail!(
            "yvo responded with control protocol {}, expected {}. Update yvo or the CLI binary.",
            response.protocol,
            CONTROL_PROTOCOL
        );
    }
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::Receiver;
    use tempfile::tempdir;

    fn test_server(dir: &Path) -> (ControlServer, Receiver<IncomingControlRequest>) {
        let (tx, rx) = mpsc::channel();
        let server = ControlServer::start(dir.join("yvo.sock"), tx).expect("start server");
        (server, rx)
    }

    fn respond_once(rx: &Receiver<IncomingControlRequest>, response: ControlResponse) {
        let incoming = rx.recv_timeout(Duration::from_secs(2)).expect("request");
        incoming.respond.send(response).expect("respond");
    }

    #[test]
    fn split_out_request_round_trips_over_the_socket() {
        let dir = tempdir().unwrap();
        let (server, rx) = test_server(dir.path());
        let socket = server.path().to_path_buf();
        let client = thread::spawn(move || {
            send_request(
                &socket,
                &ControlRequest::split_out(SplitOutParams {
                    repo: Some("/tmp/example".to_string()),
                    name: Some("fix-auth".to_string()),
                    ..Default::default()
                }),
                Duration::from_secs(5),
            )
        });
        respond_once(
            &rx,
            ControlResponse::success()
                .with_message("created")
                .to_owned(),
        );
        let response = client.join().unwrap().unwrap();
        assert!(response.ok);
        assert_eq!(response.message.as_deref(), Some("created"));
    }

    #[test]
    fn pr_requests_round_trip_over_the_socket() {
        let dir = tempdir().unwrap();
        let (server, rx) = test_server(dir.path());
        let socket = server.path().to_path_buf();
        let client = thread::spawn(move || {
            send_request(
                &socket,
                &ControlRequest::link_pull_request(
                    Some("session-1".to_string()),
                    "https://github.com/owner/repo/pull/42".to_string(),
                ),
                Duration::from_secs(5),
            )
        });
        respond_once(&rx, ControlResponse::success().with_message("linked"));
        let response = client.join().unwrap().unwrap();
        assert!(response.ok);
        assert_eq!(response.message.as_deref(), Some("linked"));

        let (server, rx) = test_server(dir.path());
        let socket = server.path().to_path_buf();
        let client = thread::spawn(move || {
            send_request(
                &socket,
                &ControlRequest::pull_requests(Some("session-1".to_string())),
                Duration::from_secs(5),
            )
        });
        let mut response = ControlResponse::success();
        response.pull_requests.push(PullRequestInfo {
            owner_repo: "owner/repo".to_string(),
            number: 42,
            state: "OPEN".to_string(),
            ..Default::default()
        });
        respond_once(&rx, response);
        let response = client.join().unwrap().unwrap();
        assert_eq!(response.pull_requests.len(), 1);
        assert_eq!(response.pull_requests[0].number, 42);
    }

    #[test]
    fn malformed_request_returns_an_error_without_reaching_the_app() {
        let dir = tempdir().unwrap();
        let (server, rx) = test_server(dir.path());
        let mut stream = UnixStream::connect(server.path()).unwrap();
        stream.write_all(b"not json\n").unwrap();
        let mut response = String::new();
        BufReader::new(stream)
            .read_to_string(&mut response)
            .unwrap();
        let response: ControlResponse = serde_json::from_str(response.trim()).unwrap();
        assert!(!response.ok);
        assert_eq!(response.code.as_deref(), Some("invalid_request"));
        assert!(rx.recv_timeout(Duration::from_millis(50)).is_err());
    }

    #[test]
    fn stale_socket_is_replaced_but_regular_files_are_rejected() {
        let dir = tempdir().unwrap();
        let socket_path = dir.path().join("yvo.sock");
        let stale = UnixListener::bind(&socket_path).unwrap();
        drop(stale);
        let _server = ControlServer::start(socket_path.clone(), mpsc::channel().0).unwrap();
        assert!(socket_path.exists());
        drop(_server);

        let regular = dir.path().join("not-a-socket");
        fs::write(&regular, "keep me").unwrap();
        let err = match ControlServer::start(regular.clone(), mpsc::channel().0) {
            Ok(_) => panic!("regular file should not be accepted as a socket"),
            Err(err) => err,
        };
        assert!(err.to_string().contains("not a socket"));
        assert_eq!(fs::read_to_string(regular).unwrap(), "keep me");
    }

    #[test]
    fn socket_is_user_only() {
        let dir = tempdir().unwrap();
        let (server, _rx) = test_server(dir.path());
        let mode = fs::metadata(server.path()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn prepared_connections_block_until_the_client_sends_data() {
        let (server, client) = UnixStream::pair().expect("socket pair");
        // Simulate BSD/macOS accept(), which inherits O_NONBLOCK from the
        // nonblocking listener.
        server.set_nonblocking(true).expect("set nonblocking");
        prepare_connection(&server).expect("prepare connection");

        let writer = thread::spawn(move || {
            thread::sleep(Duration::from_millis(50));
            (&client)
                .write_all(b"{\"protocol\":1}\n")
                .expect("client write");
        });

        let mut reader = BufReader::new(server);
        let mut line = String::new();
        reader.read_line(&mut line).expect("blocking read");
        assert_eq!(line, "{\"protocol\":1}\n");
        writer.join().expect("writer thread");
    }

    #[test]
    fn oversized_request_is_rejected() {
        let dir = tempdir().unwrap();
        let (server, _rx) = test_server(dir.path());
        let mut stream = UnixStream::connect(server.path()).unwrap();
        let junk = vec![b'{'; MAX_CONTROL_MESSAGE_BYTES + 1];
        let _ = stream.write_all(&junk);
        let mut response = String::new();
        let _ = BufReader::new(stream).read_to_string(&mut response);
        let response: ControlResponse = serde_json::from_str(response.trim()).unwrap();
        assert_eq!(response.code.as_deref(), Some("invalid_request"));
    }
    fn round_trip_request(request: ControlRequest) -> serde_json::Value {
        let encoded = serde_json::to_string(&request).expect("encode request");
        let decoded: ControlRequest = serde_json::from_str(&encoded).expect("decode request");
        let re_encoded = serde_json::to_string(&decoded).expect("re-encode request");
        assert_eq!(encoded, re_encoded);
        serde_json::from_str(&encoded).expect("parse request value")
    }

    #[test]
    fn every_control_request_constructor_round_trips_with_expected_tags() {
        let params = SplitOutParams {
            source_session_id: Some("source-1".to_string()),
            repo: Some("/tmp/repo".to_string()),
            project: None,
            name: Some("child".to_string()),
            base: Some("main".to_string()),
            provider: Some("codex".to_string()),
            mode: Some("build".to_string()),
            prompt: Some("do it".to_string()),
            timeout_ms: Some(1234),
            title: Some("Child".to_string()),
            base_mode: Some("leading".to_string()),
            base_session: None,
            request_key: Some("key".to_string()),
            no_wait: true,
            wait_for_launch: false,
            brief_path: Some("/tmp/brief.md".to_string()),
            brief_sha256: Some("abc".to_string()),
        };
        let value = round_trip_request(ControlRequest::split_out(params.clone()));
        assert_eq!(value["command"], "split_out");
        assert_eq!(value["protocol"], CONTROL_PROTOCOL);
        let value = round_trip_request(ControlRequest::delegate(params.clone()));
        assert_eq!(value["command"], "delegate");
        assert_eq!(value["name"], "child");
        assert_eq!(
            ControlCommand::Delegate(params.clone())
                .timeout()
                .as_millis(),
            1234
        );
        assert_eq!(
            ControlCommand::Related {
                source_session_id: None
            }
            .timeout(),
            DEFAULT_CONTROL_TIMEOUT
        );

        let result = DelegationResult {
            result_id: "result-1".to_string(),
            status: "success".to_string(),
            summary: "done".to_string(),
            details: "details".to_string(),
            tests: Vec::new(),
            blockers: Vec::new(),
            suggested_followups: Vec::new(),
            artifacts: Vec::new(),
            reported_at: None,
        };
        let cases = [
            (
                ControlRequest::delegation_status(
                    Some("source".to_string()),
                    Some("session".to_string()),
                    Some("delegation".to_string()),
                ),
                "delegation_status",
            ),
            (
                ControlRequest::delegation_result(
                    Some("source".to_string()),
                    None,
                    Some("delegation".to_string()),
                ),
                "delegation_result",
            ),
            (
                ControlRequest::delegation_finish(
                    Some("source".to_string()),
                    None,
                    Some("delegation".to_string()),
                    result.clone(),
                    Some("/tmp/result.json".to_string()),
                ),
                "delegation_finish",
            ),
            (
                ControlRequest::delegation_followup(
                    Some("source".to_string()),
                    None,
                    Some("delegation".to_string()),
                    "follow up".to_string(),
                    true,
                ),
                "delegation_followup",
            ),
            (
                ControlRequest::delegation_message(
                    Some("source".to_string()),
                    None,
                    Some("delegation".to_string()),
                    "hello".to_string(),
                    false,
                ),
                "delegation_followup",
            ),
            (
                ControlRequest::delegation_cancel(
                    Some("source".to_string()),
                    None,
                    Some("delegation".to_string()),
                    true,
                ),
                "delegation_cancel",
            ),
            (
                ControlRequest::delegation_retry("delegation".to_string()),
                "delegation_retry",
            ),
            (
                ControlRequest::delegation_integrate(
                    Some("source".to_string()),
                    "session".to_string(),
                ),
                "delegation_integrate",
            ),
            (
                ControlRequest::related(Some("source".to_string())),
                "related",
            ),
            (
                ControlRequest::pull_requests(Some("source".to_string())),
                "pull_requests",
            ),
            (
                ControlRequest::link_pull_request(Some("source".to_string()), "42".to_string()),
                "link_pull_request",
            ),
        ];
        for (request, expected_tag) in cases {
            let value = round_trip_request(request);
            assert_eq!(value["command"], expected_tag);
            assert_eq!(value["protocol"], CONTROL_PROTOCOL);
        }

        let followup = round_trip_request(ControlRequest::delegation_followup(
            None,
            None,
            None,
            "text".to_string(),
            true,
        ));
        assert_eq!(followup["message_only"], false);
        let message = round_trip_request(ControlRequest::delegation_message(
            None,
            None,
            None,
            "text".to_string(),
            true,
        ));
        assert_eq!(message["message_only"], true);

        // Older clients may omit message_only; it must default to a plain follow-up.
        let legacy_followup: ControlRequest = serde_json::from_str(
            r#"{"protocol":1,"command":"delegation_followup","source_session_id":null,"session_id":null,"delegation_id":"d1","text":"hi","submit":true}"#,
        )
        .expect("legacy followup parses");
        match legacy_followup.command {
            ControlCommand::DelegationFollowup { message_only, .. } => assert!(!message_only),
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn control_server_rejects_protocol_mismatch_and_shutdown_requests() {
        let dir = tempdir().unwrap();
        let (server, rx) = test_server(dir.path());
        let mut stream = UnixStream::connect(server.path()).unwrap();
        let request = serde_json::json!({
            "protocol": 999,
            "command": "related",
            "source_session_id": "s1"
        });
        writeln!(stream, "{request}").unwrap();
        let mut response = String::new();
        BufReader::new(stream)
            .read_to_string(&mut response)
            .unwrap();
        let response: ControlResponse = serde_json::from_str(response.trim()).unwrap();
        assert_eq!(response.code.as_deref(), Some("protocol_mismatch"));
        assert!(rx.recv_timeout(Duration::from_millis(50)).is_err());

        let (tx, rx2) = mpsc::channel();
        let dir = tempdir().unwrap();
        let server2 = ControlServer::start(dir.path().join("yvo.sock"), tx).unwrap();
        drop(rx2);
        let response = send_request(
            server2.path(),
            &ControlRequest::related(Some("s1".to_string())),
            Duration::from_secs(2),
        )
        .unwrap();
        assert!(!response.ok);
        assert_eq!(response.code.as_deref(), Some("not_running"));
    }

    #[test]
    fn control_server_reports_timeouts_for_slow_handlers() {
        let dir = tempdir().unwrap();
        let (server, rx) = test_server(dir.path());
        let socket = server.path().to_path_buf();
        let client = thread::spawn(move || {
            let request = ControlRequest::split_out(SplitOutParams {
                timeout_ms: Some(20),
                ..Default::default()
            });
            send_request(&socket, &request, Duration::from_secs(2))
        });
        let incoming = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        // Intentionally keep `incoming.respond` alive and unanswered so the
        // server's response timeout branch is exercised.
        let response = client.join().unwrap().unwrap();
        assert!(!response.ok);
        assert_eq!(response.code.as_deref(), Some("timeout"));
        drop(incoming);
    }

    #[test]
    fn write_response_replaces_oversized_responses_with_an_error() {
        let (server, client) = UnixStream::pair().unwrap();
        let huge =
            ControlResponse::success().with_message("x".repeat(MAX_CONTROL_MESSAGE_BYTES + 10));
        write_response(server, &huge).unwrap();
        let mut line = String::new();
        BufReader::new(client).read_line(&mut line).unwrap();
        let response: ControlResponse = serde_json::from_str(line.trim()).unwrap();
        assert!(!response.ok);
        assert_eq!(response.code.as_deref(), Some("response_too_large"));
    }

    #[test]
    fn send_request_reports_connection_closed_and_invalid_responses() {
        let dir = tempdir().unwrap();
        let missing = dir.path().join("missing.sock");
        let err = send_request(
            &missing,
            &ControlRequest::related(Some("s1".to_string())),
            Duration::from_secs(1),
        )
        .unwrap_err();
        assert!(err.to_string().contains("could not connect to yvo"));

        let socket = dir.path().join("closed.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let handle = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            drop(reader);
        });
        let err = send_request(
            &socket,
            &ControlRequest::related(Some("s1".to_string())),
            Duration::from_secs(1),
        )
        .unwrap_err();
        handle.join().unwrap();
        assert!(err.to_string().contains("without a response"));

        let socket = dir.path().join("bad-json.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.write_all(b"not json\n").unwrap();
            stream.flush().unwrap();
        });
        let err = send_request(
            &socket,
            &ControlRequest::related(Some("s1".to_string())),
            Duration::from_secs(1),
        )
        .unwrap_err();
        handle.join().unwrap();
        assert!(err.to_string().contains("invalid control response JSON"));

        let socket = dir.path().join("wrong-protocol.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut response = serde_json::to_vec(&ControlResponse::success()).unwrap();
            let mut value: serde_json::Value = serde_json::from_slice(&response).unwrap();
            value["protocol"] = serde_json::json!(2);
            response = serde_json::to_vec(&value).unwrap();
            stream.write_all(&response).unwrap();
            stream.write_all(b"\n").unwrap();
            stream.flush().unwrap();
        });
        let err = send_request(
            &socket,
            &ControlRequest::related(Some("s1".to_string())),
            Duration::from_secs(1),
        )
        .unwrap_err();
        handle.join().unwrap();
        assert!(err.to_string().contains("control protocol"));
    }
}
