#![cfg(feature = "mcp-test-support")]

use rmcp::{model::CallToolRequestParams, ServiceExt};
use serde_json::{json, Value};
use std::{path::Path, sync::Arc};
use jisi_lib::{
    control::{ControlStore, Scope},
    data::{
        domain::OperationContext,
        ideas::IdeaPayload,
        protection::{
            restore_test_support::RestoreScenario, CreateManualBackupV1Request,
            PreviewRestoreBackupV1Request, RestoreBackupV1Request,
        },
        runtime::BusinessRuntime,
        store::StoreBootstrap,
    },
};
use uuid::Uuid;

struct EvidenceRoot {
    temporary: Option<tempfile::TempDir>,
    success: bool,
}
impl EvidenceRoot {
    fn new() -> Self {
        Self {
            temporary: Some(tempfile::tempdir().unwrap()),
            success: false,
        }
    }
    fn path(&self) -> std::path::PathBuf {
        self.temporary
            .as_ref()
            .unwrap()
            .path()
            .canonicalize()
            .unwrap()
    }
}
impl Drop for EvidenceRoot {
    fn drop(&mut self) {
        if !self.success {
            let path = self.temporary.take().unwrap().keep();
            eprintln!("3c1 failed fixture preserved: {}", path.display());
        }
    }
}

struct LoggedStdout {
    inner: tokio::process::ChildStdout,
    log: std::fs::File,
}
impl tokio::io::AsyncRead for LoggedStdout {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let old = buf.filled().len();
        let result = std::pin::Pin::new(&mut self.inner).poll_read(cx, buf);
        if let std::task::Poll::Ready(Ok(())) = &result {
            use std::io::Write;
            if let Err(error) = self.log.write_all(&buf.filled()[old..]) {
                return std::task::Poll::Ready(Err(error));
            }
        }
        result
    }
}

struct OwnedMcp {
    child: Option<tokio::process::Child>,
    root: std::path::PathBuf,
}
impl OwnedMcp {
    fn spawn(
        root: &Path,
        token: &str,
    ) -> std::io::Result<(Self, LoggedStdout, tokio::process::ChildStdin)> {
        let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_jisi"))
            .arg("--mcp-stdio")
            .arg("--mcp-test-root")
            .arg(root)
            .env("JISI_WORKBENCH_MCP_TOKEN", token)
            .kill_on_drop(true)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::fs::File::create(root.join("mcp-stderr.log"))?)
            .spawn()?;
        // Own the child immediately; any later setup failure still reaps it.
        let stdout = child.stdout.take().unwrap();
        let stdin = child.stdin.take().unwrap();
        let owned = Self {
            child: Some(child),
            root: root.into(),
        };
        let log = std::fs::File::create(root.join("mcp-stdout.log"))?;
        Ok((owned, LoggedStdout { inner: stdout, log }, stdin))
    }
    async fn wait(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        let status = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            self.child.as_mut().unwrap().wait(),
        )
        .await??;
        std::fs::write(
            self.root.join("mcp-exit.log"),
            format!("natural exit: {status}"),
        )?;
        assert!(status.success(), "child did not exit naturally: {status}");
        self.child.take();
        Ok(())
    }
}
impl Drop for OwnedMcp {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let root = self.root.clone();
            // Only this test-owned child; keep its status in the retained root.
            let _ = child.start_kill();
            tokio::spawn(async move {
                let status = child.wait().await;
                let _ = std::fs::write(
                    root.join("mcp-exit.log"),
                    format!("failure teardown: {status:?}"),
                );
            });
        }
    }
}

async fn wait_event(root: &Path, pid: i64, point: &str) {
    wait_event_for(root, pid, point, std::time::Duration::from_secs(5)).await;
}

async fn wait_event_for(root: &Path, pid: i64, point: &str, budget: std::time::Duration) {
    let deadline = tokio::time::Instant::now() + budget;
    loop {
        if trace(root, "mcp", pid).iter().any(|v| v["event"] == point) {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "missing barrier {point}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
}

fn pause(root: &Path, point: &str) {
    std::fs::write(
        root.join(format!(".restore-3c1-pause-mcp-{point}")),
        b"pause",
    )
    .unwrap();
}
fn resume(root: &Path, point: &str) {
    std::fs::write(
        root.join(format!(".restore-3c1-resume-mcp-{point}")),
        b"resume",
    )
    .unwrap();
}

fn participants(root: &Path) -> Vec<(String, String, i64, String, String)> {
    let db = rusqlite::Connection::open(root.join("protection/protection.sqlite3")).unwrap();
    let mut q=db.prepare("SELECT instance_id,process_kind,process_id,process_start_nonce,state FROM business_participants ORDER BY process_kind").unwrap();
    q.query_map([], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
    })
    .unwrap()
    .map(Result::unwrap)
    .collect()
}

fn history(root: &Path, op: &str) -> Value {
    let db = rusqlite::Connection::open(root.join("protection/protection.sqlite3")).unwrap();
    let mut q=db.prepare("SELECT instance_id,process_id,process_start_nonce,state,inflight_count,close_ack_at FROM maintenance_participant_acks WHERE operation_id=?1 ORDER BY instance_id").unwrap();
    let acks: Vec<Value> = q
        .query_map([op], |r| {
            Ok(json!([
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, Option<String>>(5)?
            ]))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let receipt: (String, String) = db
        .query_row(
            "SELECT outcome,result_canonical FROM protection_operations WHERE operation_id=?1",
            [op],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    let audit: i64 = db
        .query_row(
            "SELECT count(*) FROM protection_audit WHERE operation_id=?1",
            [op],
            |r| r.get(0),
        )
        .unwrap();
    json!({"acks":acks,"receipt":receipt,"audit":audit})
}

fn trace(root: &Path, kind: &str, pid: i64) -> Vec<Value> {
    let contents =
        std::fs::read_to_string(root.join(format!(".restore-3c1-{kind}-{pid}.jsonl"))).unwrap();
    parse_trace(&contents, false)
}

fn parse_trace(contents: &str, writer_closed: bool) -> Vec<Value> {
    if writer_closed {
        assert!(
            contents.is_empty() || contents.ends_with('\n'),
            "closed trace has a partial final record"
        );
    }
    // A concurrent append may not have completed its final newline yet.
    // Malformed *complete* records must still fail, never be filtered out.
    let end = contents.rfind('\n').map_or(0, |position| position + 1);
    contents[..end]
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect()
}

fn verify_closed_traces(root: &Path) {
    for participant in participants(root) {
        let contents = std::fs::read_to_string(root.join(format!(
            ".restore-3c1-{}-{}.jsonl",
            participant.1, participant.2
        )))
        .unwrap();
        parse_trace(&contents, true);
    }
}

fn count(events: &[Value], point: &str) -> usize {
    events.iter().filter(|e| e["event"] == point).count()
}

fn next_restore(gui: &Arc<BusinessRuntime>) -> RestoreBackupV1Request {
    let mut service = gui.service().unwrap();
    let generation = service.store_generation().unwrap();
    let backup = service
        .create_manual_backup_v1(&CreateManualBackupV1Request {
            schema_version: 1,
            operation_id: Uuid::new_v4().to_string(),
            store_generation: generation.clone(),
        })
        .unwrap()
        .backup;
    // Make safety logically distinct from the source backup, using a real write.
    service
        .create_idea(
            &OperationContext {
                operation_id: Uuid::new_v4().to_string(),
                store_generation: generation.clone(),
            },
            &Uuid::new_v4().to_string(),
            &IdeaPayload {
                title: "safety-only synthetic idea".into(),
                notes: String::new(),
                tags: vec![],
            },
        )
        .unwrap();
    let digest = backup.artifact_digest.unwrap();
    let preview = service
        .preview_restore_backup_v1(&PreviewRestoreBackupV1Request {
            schema_version: 1,
            backup_id: backup.backup_id.clone(),
            artifact_digest: digest.clone(),
            store_generation: generation.clone(),
        })
        .unwrap();
    RestoreBackupV1Request {
        schema_version: 1,
        operation_id: Uuid::new_v4().to_string(),
        backup_id: backup.backup_id,
        artifact_digest: digest,
        store_generation: generation,
        preview_token: preview.preview_token,
    }
}

async fn scenario(rollback: bool) -> Result<(), Box<dyn std::error::Error>> {
    let mut evidence = EvidenceRoot::new();
    let root = evidence.path();
    std::fs::write(root.join(".restore-3c1-fixture"), b"isolated-synthetic-3c1")?;
    let opener = root.clone();
    let gui = BusinessRuntime::start(root.clone(), "gui", move || {
        StoreBootstrap::open_for_mcp_test(&opener)
    })?;
    let control = ControlStore::open_test_root(&root)?;
    let issued = control.issue_credential("synthetic 3c1", &[Scope::Read, Scope::Business], 1)?;
    let (mut child, stdout, stdin) = OwnedMcp::spawn(&root, &issued.token)?;
    let client = ().serve((stdout, stdin)).await?;
    let boot = client
        .call_tool(CallToolRequestParams::new("workbench_bootstrap_v2"))
        .await?;
    assert_ne!(boot.is_error, Some(true));
    let initial = participants(&root);
    assert_eq!(initial.len(), 2);
    assert_ne!(initial[0].2, initial[1].2);
    let mut previous: Option<(String, Value)> = None;
    for round in 0..2 {
        let before: Vec<_> = initial.iter().map(|p| trace(&root, &p.1, p.2)).collect();
        let request = next_restore(&gui);
        let mut restore = RestoreScenario::begin(&gui, &request)?;
        restore.prepare_and_switch()?;
        if rollback {
            std::fs::write(
                root.join("data/workbench.sqlite3"),
                b"synthetic damaged candidate live",
            )?;
            assert!(restore.rollback_to_held_release().is_err());
        } else {
            assert!(restore.stop_finish_at("before_completion_unlock").is_err());
        }
        let expected = if rollback {
            "explicit_failed"
        } else {
            "committed"
        };
        let settled = history(&root, &request.operation_id);
        assert_eq!(settled["receipt"][0], expected);
        assert_eq!(settled["audit"], 1);
        assert_eq!(settled["acks"].as_array().unwrap().len(), 2);
        // Both original objects must actually attempt SH while released but EX held.
        assert!(gui.service().is_err());
        let blocked = client
            .call_tool(CallToolRequestParams::new("workbench_bootstrap_v2"))
            .await?;
        assert_eq!(blocked.is_error, Some(true));
        for (index, p) in initial.iter().enumerate() {
            let events = trace(&root, &p.1, p.2);
            assert_eq!(
                count(&events, "shared_gate_acquired"),
                count(&before[index], "shared_gate_acquired")
            );
            assert_eq!(
                count(&events, "shared_gate_blocked"),
                count(&before[index], "shared_gate_blocked") + 1
            );
        }
        // Unlock is real; close is faulted. Another OS process may now read/write.
        assert!(restore
            .stop_finish_at(if round == 0 {
                "after_completion_unlock"
            } else {
                "completion_unlock_returned"
            })
            .is_err());
        let boot = client
            .call_tool(CallToolRequestParams::new("workbench_bootstrap_v2"))
            .await?;
        assert_ne!(
            boot.is_error,
            Some(true),
            "same MCP object did not recover from EWOULDBLOCK"
        );
        let body: Value = serde_json::from_str(&boot.content[0].as_text().unwrap().text)?;
        let generation = body["result"]["storeGeneration"]
            .as_str()
            .unwrap()
            .to_owned();
        if rollback {
            assert_eq!(generation, request.store_generation);
        } else {
            assert_ne!(generation, request.store_generation);
        }
        let write = json!({"context":{"operationId":Uuid::new_v4().to_string(),"storeGeneration":generation},"ideaId":Uuid::new_v4().to_string(),"version":null,"title":format!("MCP new business {rollback}-{round}"),"notes":"","tags":[]});
        let result = client
            .call_tool(
                CallToolRequestParams::new("workbench_idea_create_v1")
                    .with_arguments(write.as_object().unwrap().clone()),
            )
            .await?;
        assert_ne!(result.is_error, Some(true), "{result:?}");
        assert!(
            gui.service().is_err(),
            "same-process GUI admitted before coordinator FD close"
        );
        assert_eq!(restore.finish()?, expected);
        assert_eq!(gui.service()?.store_generation()?, generation);
        assert_eq!(restore.finish()?, expected);
        let current = participants(&root);
        for (index, p) in current.iter().enumerate() {
            assert_eq!(
                (&p.0, &p.1, p.2, &p.3),
                (
                    &initial[index].0,
                    &initial[index].1,
                    initial[index].2,
                    &initial[index].3
                )
            );
            assert_eq!(p.4, "active");
            let events = trace(&root, &p.1, p.2);
            for name in [
                "shared_gate_acquired",
                "participant_registered",
                "watcher_started",
                "service_opened",
                "shared_gate_closed",
            ] {
                assert_eq!(
                    count(&events, name),
                    count(&before[index], name) + 1,
                    "{name} {p:?}"
                );
            }
            let old = before[index]
                .iter()
                .filter(|v| v["event"] == "service_opened")
                .last()
                .unwrap()["generation"]
                .as_u64()
                .unwrap();
            let new = events
                .iter()
                .filter(|v| v["event"] == "service_opened")
                .last()
                .unwrap()["generation"]
                .as_u64()
                .unwrap();
            assert!(new > old);
        }
        assert_eq!(history(&root, &request.operation_id), settled);
        if let Some((op, facts)) = &previous {
            assert_eq!(&history(&root, op), facts);
        }
        previous = Some((request.operation_id, settled));
    }
    client.cancel().await?;
    child.wait().await?;
    gui.shutdown()?;
    assert!(participants(&root).iter().all(|p| p.4 == "closed"));
    verify_closed_traces(&root);
    evidence.success = true;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn readmission_3c1_success_two_operations_same_gui_and_real_mcp(
) -> Result<(), Box<dyn std::error::Error>> {
    scenario(false).await
}

#[tokio::test(flavor = "multi_thread")]
async fn readmission_3c1_safety_rollback_two_operations_same_gui_and_real_mcp(
) -> Result<(), Box<dyn std::error::Error>> {
    scenario(true).await
}

// All three races start from a real terminal on the same long-lived pair.
async fn terminal_race(mode: &str) -> Result<(), Box<dyn std::error::Error>> {
    let mut evidence = EvidenceRoot::new();
    let root = evidence.path();
    std::fs::write(root.join(".restore-3c1-fixture"), b"isolated-synthetic-3c1")?;
    let opener = root.clone();
    let gui = BusinessRuntime::start(root.clone(), "gui", move || {
        StoreBootstrap::open_for_mcp_test(&opener)
    })?;
    let control = ControlStore::open_test_root(&root)?;
    let issued = control.issue_credential("synthetic race", &[Scope::Read, Scope::Business], 1)?;
    let (mut child, stdout, stdin) = OwnedMcp::spawn(&root, &issued.token)?;
    let client = ().serve((stdout, stdin)).await?;
    assert_ne!(
        client
            .call_tool(CallToolRequestParams::new("workbench_bootstrap_v2"))
            .await?
            .is_error,
        Some(true)
    );
    let mcp = participants(&root)
        .into_iter()
        .find(|p| p.1 == "mcp")
        .unwrap();
    let first = next_restore(&gui);
    let mut restore = RestoreScenario::begin(&gui, &first)?;
    restore.prepare_and_switch()?;
    restore.finish()?;
    let first_facts = history(&root, &first.operation_id);
    let before = trace(&root, "mcp", mcp.2);
    let point = match mode {
        "eof" => "before_reopen_resources",
        "session_first" => "before_participant_commit",
        _ => "after_participant_commit",
    };
    pause(&root, point);
    let peer = client.peer().clone();
    let request = tokio::spawn(async move {
        peer.call_tool(CallToolRequestParams::new("workbench_bootstrap_v2"))
            .await
    });
    wait_event(&root, mcp.2, &format!("paused_{point}")).await;
    if mode == "eof" {
        let closing = std::time::Instant::now();
        client.cancel().await?;
        let close_completed_ms = closing.elapsed().as_millis();
        eprintln!("3c1 EOF client transport close completed at {close_completed_ms}ms");
        std::fs::write(
            root.join("mcp-eof-observation.json"),
            serde_json::to_vec(&json!({"client_close_completed_ms":close_completed_ms}))?,
        )?;
        // rmcp 3.1.4 gives server EOF a fixed 5s in-flight-response drain.
        // This observation budget starts only after client transport.close,
        // and does not change a product timeout or assert instantaneous EOF.
        wait_event_for(
            &root,
            mcp.2,
            "shutdown_admission_stopped",
            std::time::Duration::from_secs(8),
        )
        .await;
        eprintln!(
            "3c1 EOF shutdown admission observed at {}ms",
            closing.elapsed().as_millis()
        );
        std::fs::write(
            root.join("mcp-eof-observation.json"),
            serde_json::to_vec(
                &json!({"client_close_completed_ms":close_completed_ms,"shutdown_observed_ms":closing.elapsed().as_millis()}),
            )?,
        )?;
        let stopped = trace(&root, "mcp", mcp.2);
        resume(&root, point);
        let _ = request.await?;
        child.wait().await?;
        let after = trace(&root, "mcp", mcp.2);
        for event in [
            "shared_gate_acquired",
            "participant_registered",
            "watcher_started",
            "service_opened",
        ] {
            assert_eq!(
                count(&after, event),
                count(&before, event),
                "post-EOF new {event}"
            );
            assert_eq!(count(&after, event), count(&stopped, event));
        }
        assert_eq!(
            participants(&root)
                .into_iter()
                .find(|p| p.1 == "mcp")
                .unwrap()
                .4,
            "closed"
        );
    } else {
        let second = next_restore(&gui);
        let mut next = RestoreScenario::begin(&gui, &second)?;
        let connection = rusqlite::Connection::open(root.join("protection/protection.sqlite3"))?;
        let snapshotted:i64=connection.query_row("SELECT count(*) FROM maintenance_participant_acks WHERE operation_id=?1 AND instance_id=?2",rusqlite::params![second.operation_id,mcp.0],|r|r.get(0))?;
        assert_eq!(snapshotted, if mode == "session_first" { 0 } else { 1 });
        drop(connection);
        resume(&root, point);
        let result = request.await??;
        assert_eq!(result.is_error, Some(true));
        let events = trace(&root, "mcp", mcp.2);
        assert_eq!(
            count(&events, "service_opened"),
            count(&before, "service_opened")
        );
        assert_eq!(
            count(&events, "participant_registered"),
            count(&before, "participant_registered") + if mode == "session_first" { 0 } else { 1 }
        );
        next.prepare_and_switch()?;
        next.finish()?;
        assert_ne!(
            client
                .call_tool(CallToolRequestParams::new("workbench_bootstrap_v2"))
                .await?
                .is_error,
            Some(true)
        );
        let now = participants(&root)
            .into_iter()
            .find(|p| p.1 == "mcp")
            .unwrap();
        assert_eq!((&now.0, now.2, &now.3), (&mcp.0, mcp.2, &mcp.3));
        client.cancel().await?;
        child.wait().await?;
    }
    assert_eq!(history(&root, &first.operation_id), first_facts);
    gui.shutdown()?;
    verify_closed_traces(&root);
    evidence.success = true;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn readmission_3c1_real_eof_wins_paused_reopening() -> Result<(), Box<dyn std::error::Error>>
{
    terminal_race("eof").await
}
#[tokio::test(flavor = "multi_thread")]
async fn readmission_3c1_next_session_first_rejects_unregistered_mcp(
) -> Result<(), Box<dyn std::error::Error>> {
    terminal_race("session_first").await
}
#[tokio::test(flavor = "multi_thread")]
async fn readmission_3c1_next_participant_first_enters_exact_ack_snapshot(
) -> Result<(), Box<dyn std::error::Error>> {
    terminal_race("participant_first").await
}

#[test]
fn readmission_3c1_trace_reader_only_tolerates_inflight_tail() {
    let complete = "{\"event\":\"ok\"}\n";
    assert_eq!(
        parse_trace(&format!("{complete}{{\"event\":"), false).len(),
        1
    );
    assert!(parse_trace("{\"event\":", false).is_empty());
    assert_eq!(parse_trace(complete, true).len(), 1);
    assert!(std::panic::catch_unwind(|| parse_trace("{\"event\":\n", false)).is_err());
    assert!(std::panic::catch_unwind(|| parse_trace("{\"event\":", true)).is_err());
}

#[test]
fn readmission_3c1_failure_evidence_survives_fixture_unwind() {
    let evidence = EvidenceRoot::new();
    let path = evidence.path();
    std::fs::write(
        path.join("synthetic-failure.log"),
        b"controlled evidence retention probe",
    )
    .unwrap();
    let caught = std::panic::catch_unwind(move || {
        let _evidence = evidence;
        panic!("synthetic first-failure preservation probe");
    });
    assert!(caught.is_err());
    assert_eq!(
        std::fs::read(path.join("synthetic-failure.log")).unwrap(),
        b"controlled evidence retention probe"
    );
    // Deliberately retained proof, not removed by the harness.
}
