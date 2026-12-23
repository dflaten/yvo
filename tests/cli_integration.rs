use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread::{self, JoinHandle};

use serde_json::{Value, json};
use tempfile::TempDir;

fn yvo_bin() -> &'static str {
    env!("CARGO_BIN_EXE_yvo")
}

fn yvo_command(root: &Path) -> Command {
    let mut command = Command::new(yvo_bin());
    command
        .env("YVO_HOME", root)
        .env_remove("YVO_SOCKET")
        .env_remove("YVO_SESSION_ID")
        .env_remove("YVO_AGENT_ID")
        .env_remove("YVO_DELEGATION_ID")
        .env_remove("YVO_RESULT_FILE")
        .env_remove("YVO_BIN")
        .stdin(Stdio::null());
    command
}

fn run_yvo(root: &Path, args: &[&str]) -> Output {
    yvo_command(root)
        .args(args)
        .output()
        .expect("run yvo binary")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).to_string()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).to_string()
}

/// Start a one-shot fake control server that captures the request JSON and
/// returns `response`.
fn fake_control_server(root: &Path, response: Value) -> (PathBuf, JoinHandle<Value>) {
    fs::create_dir_all(root).expect("workspace root");
    let socket_path = root.join("yvo.sock");
    let _ = fs::remove_file(&socket_path);
    let listener = UnixListener::bind(&socket_path).expect("bind fake control socket");
    listener
        .set_nonblocking(true)
        .expect("set fake control socket nonblocking");
    let handle = thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    if std::time::Instant::now() >= deadline {
                        panic!("timed out waiting for yvo to connect to the fake control socket");
                    }
                    thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(err) => panic!("accept control connection: {err}"),
            }
        };
        let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
        let mut line = String::new();
        reader.read_line(&mut line).expect("read request line");
        let request: Value = serde_json::from_str(&line).expect("parse request json");
        let mut stream = stream;
        stream
            .write_all(response.to_string().as_bytes())
            .expect("write response");
        stream.write_all(b"\n").expect("write newline");
        stream.flush().expect("flush response");
        request
    });
    (socket_path, handle)
}

fn run_with_fake_server(args: &[&str], response: Value) -> (TempDir, Output, Value) {
    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path();
    let (_socket, server) = fake_control_server(root, response);
    let output = run_yvo(root, args);
    let request = server.join().expect("fake control server join");
    (tmp, output, request)
}

fn empty_delegation(state: &str) -> Value {
    json!({
        "id": "delegation-1",
        "parent_session_id": "parent-1",
        "child_session_id": "child-1",
        "title": "Fix auth",
        "state": state,
        "base_mode": "leading",
        "depth": 1,
        "iteration": 1,
        "created_at": "2026-01-01T00:00:00Z",
        "updated_at": "2026-01-01T00:00:00Z"
    })
}

#[test]
fn help_and_version_run_without_a_workspace() {
    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path();

    let help = run_yvo(root, &["--help"]);
    assert!(help.status.success(), "stderr: {}", stderr(&help));
    assert!(stdout(&help).contains("Usage:"));
    assert!(stdout(&help).contains("yvo agent"));

    let version = run_yvo(root, &["--version"]);
    assert!(version.status.success(), "stderr: {}", stderr(&version));
    assert!(stdout(&version).starts_with("yvo "));
}

#[test]
fn config_path_and_regenerate_diff_cover_the_config_subcommands() {
    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path();

    let path = run_yvo(root, &["config", "path"]);
    assert!(path.status.success(), "stderr: {}", stderr(&path));
    assert_eq!(
        stdout(&path).trim(),
        root.join("config.toml").to_string_lossy()
    );

    let regenerate = run_yvo(root, &["config", "regenerate", "--yes"]);
    assert!(
        regenerate.status.success(),
        "stderr: {}",
        stderr(&regenerate)
    );
    assert!(root.join("config.toml").exists());

    let diff = run_yvo(root, &["config", "diff"]);
    assert!(diff.status.success(), "stderr: {}", stderr(&diff));
    assert!(stdout(&diff).contains("config matches defaults"));

    let unknown = run_yvo(root, &["config", "--definitely-not-a-flag"]);
    assert!(!unknown.status.success());
}

#[test]
fn agent_help_lists_delegation_commands_and_rejects_unknown_subcommands() {
    let tmp = TempDir::new().expect("tempdir");

    let help = run_yvo(tmp.path(), &["agent", "--help"]);
    assert!(help.status.success(), "stderr: {}", stderr(&help));
    assert!(stdout(&help).contains("yvo agent delegate"));
    assert!(stdout(&help).contains("yvo agent wait"));

    let unknown = run_yvo(tmp.path(), &["agent", "not-a-command"]);
    assert!(!unknown.status.success());
    assert!(stderr(&unknown).contains("unknown agent subcommand"));
}

#[test]
fn agent_delegate_validates_arguments_before_connecting() {
    let tmp = TempDir::new().expect("tempdir");

    let missing_target = run_yvo(tmp.path(), &["agent", "delegate", "--brief", "do it"]);
    assert!(!missing_target.status.success());
    assert!(stderr(&missing_target).contains("delegate requires --repo"));

    let conflicting_targets = run_yvo(
        tmp.path(),
        &[
            "agent",
            "delegate",
            "--same-repo",
            "--repo",
            "/tmp",
            "--brief",
            "do it",
        ],
    );
    assert!(!conflicting_targets.status.success());
    assert!(stderr(&conflicting_targets).contains("--same-repo"));

    let missing_source = run_yvo(
        tmp.path(),
        &["agent", "delegate", "--same-repo", "--brief", "do it"],
    );
    assert!(!missing_source.status.success());
    assert!(stderr(&missing_source).contains("delegate must run inside"));

    let json_error = run_yvo(
        tmp.path(),
        &[
            "agent",
            "delegate",
            "--same-repo",
            "--brief",
            "do it",
            "--json",
        ],
    );
    assert!(!json_error.status.success());
    let payload: Value = serde_json::from_str(&stdout(&json_error)).expect("json error payload");
    assert_eq!(payload["ok"], false);
    assert_eq!(payload["code"], "invalid_request");
}

#[test]
fn agent_delegate_sends_a_delegate_request_and_prints_json() {
    let response = json!({
        "protocol": 1,
        "ok": true,
        "message": "Queued delegation \"Fix auth\" (queued).",
        "delegation_id": "delegation-1",
        "delegation_state": "queued",
        "project": "demo",
        "branch": "fix-auth",
        "worktree": "/tmp/worktree"
    });
    let (_tmp, output, request) = run_with_fake_server(
        &[
            "agent",
            "delegate",
            "--same-repo",
            "--name",
            "fix-auth",
            "--title",
            "Fix auth",
            "--brief",
            "do the work",
            "--source",
            "source-1",
            "--mode",
            "build",
            "--no-wait",
            "--json",
        ],
        response,
    );
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    let parsed: Value = serde_json::from_str(&stdout(&output)).expect("json response");
    assert_eq!(parsed["delegation_id"], "delegation-1");

    assert_eq!(request["protocol"], 1);
    assert_eq!(request["command"], "delegate");
    assert_eq!(request["source_session_id"], "source-1");
    assert_eq!(request["name"], "fix-auth");
    assert_eq!(request["title"], "Fix auth");
    assert_eq!(request["prompt"], "do the work");
    assert_eq!(request["mode"], "build");
    assert_eq!(request["no_wait"], true);
    assert_eq!(request["wait_for_launch"], false);
    assert!(request["repo"].is_null());
    assert!(request["project"].is_null());
}

#[test]
fn agent_status_tree_and_result_cover_read_only_commands() {
    let response = json!({
        "protocol": 1,
        "ok": true,
        "message": "1 delegation(s).",
        "delegations": [empty_delegation("completed")]
    });
    let (_tmp, status, request) = run_with_fake_server(
        &["agent", "status", "--delegation", "delegation-1", "--json"],
        response.clone(),
    );
    assert!(status.status.success(), "stderr: {}", stderr(&status));
    assert_eq!(request["command"], "delegation_status");
    assert_eq!(request["delegation_id"], "delegation-1");

    let (_tmp, tree, request) =
        run_with_fake_server(&["agent", "tree", "--delegation", "delegation-1"], response);
    assert!(tree.status.success(), "stderr: {}", stderr(&tree));
    assert!(stdout(&tree).contains("Fix auth"));
    assert!(stdout(&tree).contains("completed"));
    assert_eq!(request["command"], "delegation_status");

    let result_tmp = TempDir::new().expect("result tempdir");
    let result_path = result_tmp.path().join("result.json");
    fs::write(&result_path, "{\"status\":\"success\"}").expect("write result");
    let result_response = json!({
        "protocol": 1,
        "ok": true,
        "message": "Delegation \"Fix auth\" is completed.",
        "result_summary": "Everything passed.",
        "result_path": result_path.to_string_lossy(),
        "delegations": [empty_delegation("completed")]
    });
    let (_tmp, summary, request) = run_with_fake_server(
        &["agent", "result", "--delegation", "delegation-1"],
        result_response.clone(),
    );
    assert!(summary.status.success(), "stderr: {}", stderr(&summary));
    assert!(stdout(&summary).contains("Everything passed."));
    assert!(stdout(&summary).contains("result file:"));
    assert_eq!(request["command"], "delegation_result");
    assert_eq!(request["delegation_id"], "delegation-1");

    let (_tmp, full, _request) = run_with_fake_server(
        &["agent", "result", "--delegation", "delegation-1", "--full"],
        result_response,
    );
    assert!(full.status.success(), "stderr: {}", stderr(&full));
    assert!(stdout(&full).contains("{\"status\":\"success\"}"));
}

#[test]
fn agent_finish_writes_the_result_file_and_sends_a_finish_request() {
    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path();
    let result_file = root.join("delegations/delegation-1/result.json");
    let response = json!({
        "protocol": 1,
        "ok": true,
        "message": "Delegation \"Fix auth\" reported success.",
        "delegation_id": "delegation-1",
        "delegation_state": "completed"
    });
    let (_socket, server) = fake_control_server(root, response);
    let output = yvo_command(root)
        .args([
            "agent",
            "finish",
            "--session",
            "child-1",
            "--delegation",
            "delegation-1",
            "--status",
            "success",
            "--summary",
            "Everything passed.",
            "--result-id",
            "result-7",
            "--blocker",
            "none",
            "--suggest-followup",
            "add tests",
            "--json",
        ])
        .env("YVO_RESULT_FILE", &result_file)
        .output()
        .expect("run finish");
    let request = server.join().expect("fake control server join");

    assert!(output.status.success(), "stderr: {}", stderr(&output));
    let saved: Value =
        serde_json::from_str(&fs::read_to_string(&result_file).expect("result file"))
            .expect("parse saved result");
    assert_eq!(saved["result_id"], "result-7");
    assert_eq!(saved["status"], "success");
    assert_eq!(saved["summary"], "Everything passed.");
    assert_eq!(saved["blockers"], json!(["none"]));
    assert_eq!(saved["suggested_followups"], json!(["add tests"]));

    assert_eq!(request["command"], "delegation_finish");
    assert_eq!(request["session_id"], "child-1");
    assert_eq!(request["delegation_id"], "delegation-1");
    assert_eq!(request["result"]["result_id"], "result-7");
    assert_eq!(request["result"]["status"], "success");
    assert_eq!(
        request["result_path"],
        result_file.to_string_lossy().to_string()
    );
}

#[test]
fn agent_followup_message_cancel_retry_integrate_and_related_requests() {
    let success = json!({"protocol": 1, "ok": true, "message": "ok"});

    let (_tmp, output, request) = run_with_fake_server(
        &[
            "agent",
            "followup",
            "--source",
            "parent-1",
            "--delegation",
            "delegation-1",
            "--text",
            "keep going",
            "--no-submit",
        ],
        success.clone(),
    );
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    assert_eq!(request["command"], "delegation_followup");
    assert_eq!(request["source_session_id"], "parent-1");
    assert_eq!(request["text"], "keep going");
    assert_eq!(request["submit"], false);
    assert_eq!(request["message_only"], false);

    let (_tmp, output, request) = run_with_fake_server(
        &[
            "agent",
            "message",
            "--delegation",
            "delegation-1",
            "--text",
            "status?",
        ],
        success.clone(),
    );
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    assert_eq!(request["command"], "delegation_followup");
    assert_eq!(request["message_only"], true);
    assert_eq!(request["text"], "status?");

    let (_tmp, output, request) = run_with_fake_server(
        &[
            "agent",
            "cancel",
            "--source",
            "parent-1",
            "--delegation",
            "delegation-1",
            "--subtree",
        ],
        success.clone(),
    );
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    assert_eq!(request["command"], "delegation_cancel");
    assert_eq!(request["subtree"], true);
    assert_eq!(request["delegation_id"], "delegation-1");

    let (_tmp, output, request) = run_with_fake_server(
        &["agent", "retry", "--delegation", "delegation-1"],
        success.clone(),
    );
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    assert_eq!(request["command"], "delegation_retry");
    assert_eq!(request["delegation_id"], "delegation-1");

    let (_tmp, output, request) = run_with_fake_server(
        &["agent", "integrate", "--session", "child-1"],
        success.clone(),
    );
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    assert_eq!(request["command"], "delegation_integrate");
    assert_eq!(request["session_id"], "child-1");

    let (_tmp, output, request) = run_with_fake_server(
        &["agent", "related", "--session", "source-1"],
        success.clone(),
    );
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    assert_eq!(request["command"], "related");
    assert_eq!(request["source_session_id"], "source-1");

    let (_tmp, output, request) =
        run_with_fake_server(&["pr", "list", "--session", "session-1"], success.clone());
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    assert_eq!(request["command"], "pull_requests");
    assert_eq!(request["source_session_id"], "session-1");

    let (_tmp, output, request) = run_with_fake_server(
        &[
            "pr",
            "link",
            "https://github.com/owner/repo/pull/42",
            "--session",
            "session-1",
        ],
        success,
    );
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    assert_eq!(request["command"], "link_pull_request");
    assert_eq!(request["source_session_id"], "session-1");
    assert_eq!(request["input"], "https://github.com/owner/repo/pull/42");
}

#[test]
fn agent_wait_exit_codes_follow_delegation_states() {
    let completed = json!({
        "protocol": 1,
        "ok": true,
        "delegations": [empty_delegation("completed")]
    });
    let (_tmp, output, _request) = run_with_fake_server(
        &[
            "agent",
            "wait",
            "--session",
            "parent-1",
            "--all",
            "--json",
            "--timeout",
            "5",
        ],
        completed,
    );
    assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));

    let failed = json!({
        "protocol": 1,
        "ok": true,
        "delegations": [empty_delegation("failed")]
    });
    let (_tmp, output, _request) = run_with_fake_server(
        &[
            "agent",
            "wait",
            "--session",
            "parent-1",
            "--all",
            "--json",
            "--timeout",
            "5",
        ],
        failed,
    );
    assert_eq!(output.status.code(), Some(1));

    let blocked = json!({
        "protocol": 1,
        "ok": true,
        "delegations": [empty_delegation("blocked")]
    });
    let (_tmp, output, _request) = run_with_fake_server(
        &[
            "agent",
            "wait",
            "--session",
            "parent-1",
            "--all",
            "--json",
            "--timeout",
            "5",
        ],
        blocked,
    );
    assert_eq!(output.status.code(), Some(4));

    let empty = json!({"protocol": 1, "ok": true, "delegations": []});
    let (_tmp, output, _request) = run_with_fake_server(
        &[
            "agent",
            "wait",
            "--session",
            "parent-1",
            "--allow-empty",
            "--json",
            "--timeout",
            "5",
        ],
        empty.clone(),
    );
    assert_eq!(output.status.code(), Some(0));

    let (_tmp, output, _request) = run_with_fake_server(
        &[
            "agent",
            "wait",
            "--session",
            "parent-1",
            "--json",
            "--timeout",
            "5",
        ],
        empty,
    );
    assert_eq!(output.status.code(), Some(1));
}

#[test]
fn pr_help_and_validation_errors_are_actionable() {
    let tmp = TempDir::new().expect("tempdir");

    let help = run_yvo(tmp.path(), &["pr", "--help"]);
    assert!(help.status.success(), "stderr: {}", stderr(&help));
    assert!(stdout(&help).contains("yvo pr list"));

    let unknown = run_yvo(tmp.path(), &["pr", "bogus"]);
    assert!(!unknown.status.success());
    assert!(stderr(&unknown).contains("unknown pr subcommand"));

    let missing_session = run_yvo(tmp.path(), &["pr", "list"]);
    assert!(!missing_session.status.success());
    assert!(stderr(&missing_session).contains("YVO_SESSION_ID"));

    let missing_pr = run_yvo(tmp.path(), &["pr", "link", "--session", "s1"]);
    assert!(!missing_pr.status.success());
    assert!(stderr(&missing_pr).contains("requires a PR URL or number"));
}

#[test]
fn connection_failure_reports_connection_failed_and_exits_nonzero() {
    let tmp = TempDir::new().expect("tempdir");
    let output = run_yvo(
        tmp.path(),
        &["agent", "related", "--session", "s1", "--json"],
    );
    assert!(!output.status.success());
    assert!(stderr(&output).contains("could not connect to yvo"));
}

#[test]
fn agent_delegate_stages_large_briefs_and_uses_split_out_alias() {
    let response = json!({"protocol": 1, "ok": true, "message": "queued"});
    let tmp = TempDir::new().expect("tempdir");
    let root = tmp.path();
    let (_socket, server) = fake_control_server(root, response);
    let brief = "x".repeat(70 * 1024);
    let brief_file = root.join("brief.md");
    fs::write(&brief_file, &brief).expect("write brief");
    let output = yvo_command(root)
        .args([
            "agent",
            "split-out",
            "--same-repo",
            "--brief-file",
            brief_file.to_str().unwrap(),
            "--source",
            "source-1",
            "--no-wait",
        ])
        .output()
        .expect("run split-out");
    let request = server.join().expect("fake control server join");
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    assert_eq!(request["command"], "split_out");
    assert!(request["prompt"].is_null());
    let staged = request["brief_path"].as_str().expect("staged brief path");
    assert!(
        staged.starts_with(
            &root
                .join("delegations/pending")
                .to_string_lossy()
                .to_string()
        )
    );
    assert_eq!(fs::read_to_string(staged).expect("read staged"), brief);
}
