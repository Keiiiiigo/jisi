#![cfg(feature = "mcp-test-support")]
use base64::{engine::general_purpose::STANDARD as BASE64, Engine};
use rmcp::{
    model::CallToolRequestParams,
    transport::{ConfigureCommandExt, TokioChildProcess},
    ServiceExt,
};
use sha2::{Digest, Sha256};
use std::process::Stdio;
use std::time::Duration;
use jisi_lib::control::{ControlStore, Scope};
use jisi_lib::data::store::StoreBootstrap;

fn tool_json(result: &rmcp::model::CallToolResult) -> Result<serde_json::Value, serde_json::Error> {
    serde_json::from_str(&result.content[0].as_text().unwrap().text)
}

#[tokio::test]
async fn restore_driver_official_rmcp_success_history_scope_and_actor(
) -> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?.keep().canonicalize()?;
    eprintln!("restore driver rmcp retained root: {}", root.display());
    std::fs::write(
        root.join(".restore-driver-fixture"),
        b"isolated-synthetic-restore-driver",
    )?;
    let control = ControlStore::open_test_root(&root)?;
    let owner = control.issue_credential(
        "restore owner",
        &[Scope::Read, Scope::Business, Scope::Destructive],
        1,
    )?;
    let other = control.issue_credential(
        "restore other",
        &[Scope::Read, Scope::Business, Scope::Destructive],
        1,
    )?;
    let reader = control.issue_credential("restore reader", &[Scope::Read], 1)?;
    let business_only =
        control.issue_credential("restore business only", &[Scope::Read, Scope::Business], 1)?;
    let destructive_only = control.issue_credential(
        "restore destructive only",
        &[Scope::Read, Scope::Destructive],
        1,
    )?;
    drop(StoreBootstrap::open_for_mcp_test(&root)?);
    let connect = |token: &str, label: &str| -> Result<_, Box<dyn std::error::Error>> {
        Ok(TokioChildProcess::new(
            tokio::process::Command::new(env!("CARGO_BIN_EXE_jisi")).configure(|cmd| {
                cmd.arg("--mcp-stdio")
                    .arg("--mcp-test-root")
                    .arg(&root)
                    .env("JISI_WORKBENCH_MCP_TOKEN", token)
                    .stderr(Stdio::from(
                        std::fs::File::create(root.join(format!("{label}.stderr.log"))).unwrap(),
                    ));
            }),
        )?)
    };
    let client = ().serve(connect(&owner.token, "owner")?).await?;
    let stranger = ().serve(connect(&other.token, "other")?).await?;
    let read = ().serve(connect(&reader.token, "reader")?).await?;
    let business = ().serve(connect(&business_only.token, "business-only")?).await?;
    let destructive = ().serve(connect(&destructive_only.token, "destructive-only")?).await?;
    let boot = tool_json(
        &client
            .call_tool(CallToolRequestParams::new("workbench_bootstrap_v2"))
            .await?,
    )?;
    let generation = boot["result"]["storeGeneration"].clone();
    let created=tool_json(&client.call_tool(CallToolRequestParams::new("workbench_backup_create_v1").with_arguments(serde_json::json!({"schemaVersion":1,"operationId":uuid::Uuid::new_v4().to_string(),"storeGeneration":generation}).as_object().unwrap().clone())).await?)?;
    let preview_args = serde_json::json!({"schemaVersion":1,"backupId":created["result"]["backup"]["backupId"],"artifactDigest":created["result"]["backup"]["artifactDigest"],"storeGeneration":generation});
    let preview = tool_json(
        &client
            .call_tool(
                CallToolRequestParams::new("workbench_backup_restore_preview_v1")
                    .with_arguments(preview_args.as_object().unwrap().clone()),
            )
            .await?,
    )?;
    let mut request = preview_args;
    request["operationId"] = serde_json::json!(uuid::Uuid::new_v4().to_string());
    request["previewToken"] = preview["result"]["previewToken"].clone();
    let denied = read
        .call_tool(
            CallToolRequestParams::new("workbench_backup_restore_v1")
                .with_arguments(request.as_object().unwrap().clone()),
        )
        .await?;
    assert_eq!(denied.content[0].as_text().unwrap().text, "scope_denied");
    let protected = rusqlite::Connection::open(root.join("protection/protection.sqlite3"))?;
    let effects = || {
        protected.query_row("SELECT (SELECT count(*) FROM protection_operations),(SELECT count(*) FROM protection_audit),(SELECT count(*) FROM maintenance_sessions),(SELECT count(*) FROM restore_attempts),(SELECT count(*) FROM backup_artifacts),(SELECT catalog_version FROM protection_metadata WHERE id=1)", [], |r| Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?,r.get::<_,i64>(2)?,r.get::<_,i64>(3)?,r.get::<_,i64>(4)?,r.get::<_,i64>(5)?)))
    };
    let before = effects()?;
    let rows = || -> rusqlite::Result<Vec<Vec<String>>> {
        let mut result = Vec::new();
        let mut tables=protected.prepare("SELECT name FROM sqlite_schema WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name")?;
        let names = tables
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for name in names {
            let mut statement = protected.prepare(&format!(
                "SELECT * FROM \"{}\" ORDER BY rowid",
                name.replace('"', "\"\"")
            ))?;
            let columns = statement.column_count();
            result.push(vec![name]);
            result.extend(
                statement
                    .query_map([], |r| {
                        (0..columns)
                            .map(|i| r.get_ref(i).map(|v| format!("{v:?}")))
                            .collect::<rusqlite::Result<Vec<_>>>()
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?,
            );
        }
        Ok(result)
    };
    let rows_before = rows()?;
    let live_before = std::fs::read(root.join("data/workbench.sqlite3"))?;
    for peer in [&business, &destructive] {
        let denied = peer
            .call_tool(
                CallToolRequestParams::new("workbench_backup_restore_v1")
                    .with_arguments(request.as_object().unwrap().clone()),
            )
            .await?;
        assert_eq!(denied.is_error, Some(true));
        assert_eq!(denied.content.len(), 1);
        assert_eq!(denied.content[0].as_text().unwrap().text, "scope_denied");
        assert_eq!(effects()?, before);
        assert!(
            rows()? == rows_before,
            "scope rejection preserves every protection row"
        );
        assert_eq!(
            std::fs::read(root.join("data/workbench.sqlite3"))?,
            live_before
        );
    }
    drop(protected);
    let result = tool_json(
        &client
            .call_tool(
                CallToolRequestParams::new("workbench_backup_restore_v1")
                    .with_arguments(request.as_object().unwrap().clone()),
            )
            .await?,
    )?;
    assert_eq!(result["result"]["outcome"], "committed");
    let replay = tool_json(
        &client
            .call_tool(
                CallToolRequestParams::new("workbench_backup_restore_v1")
                    .with_arguments(request.as_object().unwrap().clone()),
            )
            .await?,
    )?;
    assert_eq!(replay["result"]["replayed"], true);
    assert_eq!(
        replay["result"]["newStoreGeneration"],
        result["result"]["newStoreGeneration"]
    );
    let conflict = stranger
        .call_tool(
            CallToolRequestParams::new("workbench_backup_restore_v1")
                .with_arguments(request.as_object().unwrap().clone()),
        )
        .await?;
    assert!(conflict.content[0]
        .as_text()
        .unwrap()
        .text
        .contains("operation_conflict"));
    let mut changed = request.clone();
    changed["previewToken"] = serde_json::json!("a".repeat(64));
    let conflict = client
        .call_tool(
            CallToolRequestParams::new("workbench_backup_restore_v1")
                .with_arguments(changed.as_object().unwrap().clone()),
        )
        .await?;
    assert!(conflict.content[0]
        .as_text()
        .unwrap()
        .text
        .contains("operation_conflict"));
    let db = rusqlite::Connection::open(root.join("protection/protection.sqlite3"))?;
    let counts:(i64,i64)=db.query_row("SELECT (SELECT count(*) FROM protection_operations WHERE operation_id=?1),(SELECT count(*) FROM protection_audit WHERE operation_id=?1)",[request["operationId"].as_str().unwrap()],|r|Ok((r.get(0)?,r.get(1)?)))?;
    assert_eq!(counts, (1, 1));
    let control_db = rusqlite::Connection::open(root.join("control/control.sqlite3"))?;
    let counts:(i64,i64,i64)=control_db.query_row("SELECT (SELECT count(*) FROM inflight_leases WHERE capability_id='workbench.v2.backup.restore'),(SELECT count(*) FROM audit_entries WHERE capability_id='workbench.v2.backup.restore' AND outcome='committed'),(SELECT count(*) FROM audit_entries WHERE capability_id='workbench.v2.backup.restore' AND error_code='dispatch_aborted')",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
    assert_eq!(counts, (0, 2, 0));
    let denied_count:i64=control_db.query_row("SELECT count(*) FROM audit_entries WHERE capability_id='workbench.v2.backup.restore' AND error_code='scope_denied'", [], |r| r.get(0))?;
    assert_eq!(
        denied_count, 3,
        "all three legitimate scope rejections are control audit only"
    );
    client.cancel().await?;
    stranger.cancel().await?;
    read.cancel().await?;
    business.cancel().await?;
    destructive.cancel().await?;
    Ok(())
}

#[tokio::test]
async fn restore_driver_official_rmcp_disconnect_worker_owns_audit(
) -> Result<(), Box<dyn std::error::Error>> {
    use jisi_lib::data::protection::*;
    let root = tempfile::tempdir()?.keep().canonicalize()?;
    eprintln!(
        "restore driver disconnected rmcp retained root: {}",
        root.display()
    );
    std::fs::write(
        root.join(".restore-driver-fixture"),
        b"isolated-synthetic-restore-driver",
    )?;
    std::fs::write(root.join(".restore-3c1-fixture"), b"isolated-synthetic-3c1")?;
    std::fs::write(
        root.join(".restore-3c1-pause-mcp-driver_detached"),
        b"pause",
    )?;
    let control = ControlStore::open_test_root(&root)?;
    let owner = control.issue_credential(
        "disconnected restore",
        &[Scope::Read, Scope::Business, Scope::Destructive],
        1,
    )?;
    let service = StoreBootstrap::open_for_mcp_test(&root)?;
    let generation = service.store_generation()?;
    let backup = service
        .create_manual_backup_v1(&CreateManualBackupV1Request {
            schema_version: 1,
            operation_id: uuid::Uuid::new_v4().to_string(),
            store_generation: generation.clone(),
        })?
        .backup;
    let preview = service.preview_restore_backup_v1(&PreviewRestoreBackupV1Request {
        schema_version: 1,
        backup_id: backup.backup_id.clone(),
        artifact_digest: backup.artifact_digest.clone().unwrap(),
        store_generation: generation.clone(),
    })?;
    drop(service);
    let operation = uuid::Uuid::new_v4().to_string();
    let request = serde_json::json!({"schemaVersion":1,"operationId":operation,"backupId":backup.backup_id,"artifactDigest":backup.artifact_digest.unwrap(),"storeGeneration":generation,"previewToken":preview.preview_token});
    // Keep the child handle separately: disconnect must not use rmcp's kill-on-drop child wrapper.
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_jisi"))
        .arg("--mcp-stdio")
        .arg("--mcp-test-root")
        .arg(&root)
        .env("JISI_WORKBENCH_MCP_TOKEN", &owner.token)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::from(std::fs::File::create(
            root.join("disconnect.stderr.log"),
        )?))
        .spawn()?;
    std::fs::write(
        root.join("child.json"),
        serde_json::to_vec(&serde_json::json!({"pid":child.id()}))?,
    )?;
    let client = ().serve((child.stdout.take().unwrap(), child.stdin.take().unwrap())).await?;
    let waiting = tokio::time::timeout(
        Duration::from_millis(200),
        client.call_tool(
            CallToolRequestParams::new("workbench_backup_restore_v1")
                .with_arguments(request.as_object().unwrap().clone()),
        ),
    )
    .await;
    assert!(
        waiting.is_err(),
        "response should still wait at detached barrier"
    );
    let db = rusqlite::Connection::open(root.join("protection/protection.sqlite3"))?;
    let state: String = db.query_row(
        "SELECT state FROM maintenance_sessions WHERE operation_id=?1",
        [&operation],
        |r| r.get(0),
    )?;
    assert_eq!(state, "coordinator_detached");
    let control_db = rusqlite::Connection::open(root.join("control/control.sqlite3"))?;
    let before:(i64,i64)=control_db.query_row("SELECT (SELECT count(*) FROM inflight_leases WHERE capability_id='workbench.v2.backup.restore'),(SELECT count(*) FROM audit_entries WHERE capability_id='workbench.v2.backup.restore' AND outcome IN('committed','failed'))",[],|r|Ok((r.get(0)?,r.get(1)?)))?;
    assert_eq!(before, (1, 0));
    client.cancel().await?;
    assert!(
        child.try_wait()?.is_none(),
        "disconnect must not kill coordinator owner"
    );
    std::fs::write(
        root.join(".restore-3c1-resume-mcp-driver_detached"),
        b"resume",
    )?;
    let status = tokio::time::timeout(Duration::from_secs(20), child.wait()).await??;
    assert!(status.success());
    let after:(i64,i64,i64)=control_db.query_row("SELECT (SELECT count(*) FROM inflight_leases WHERE capability_id='workbench.v2.backup.restore'),(SELECT count(*) FROM audit_entries WHERE capability_id='workbench.v2.backup.restore' AND outcome='committed'),(SELECT count(*) FROM audit_entries WHERE capability_id='workbench.v2.backup.restore' AND error_code='dispatch_aborted')",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
    assert_eq!(after, (0, 1, 0));
    let receipt:(String,i64)=db.query_row("SELECT outcome,(SELECT count(*) FROM protection_audit WHERE operation_id=?1) FROM protection_operations WHERE operation_id=?1",[operation],|r|Ok((r.get(0)?,r.get(1)?)))?;
    assert_eq!(receipt, ("committed".into(), 1));
    Ok(())
}

#[tokio::test]
async fn restore_driver_official_rmcp_fail_unknown_retry_finish_audit(
) -> Result<(), Box<dyn std::error::Error>> {
    use jisi_lib::data::protection::*;
    for point in [
        "safety_staging",
        "candidate_closed_verified",
        "pre_switch_pending_durable",
        "pre_switch_terminal_committed",
    ] {
        let root = tempfile::tempdir()?.keep().canonicalize()?;
        eprintln!(
            "restore driver {point} rmcp retained root: {}",
            root.display()
        );
        std::fs::write(
            root.join(".restore-driver-fixture"),
            b"isolated-synthetic-restore-driver",
        )?;
        std::fs::write(root.join(".restore-driver-fail"), point.as_bytes())?;
        if point.starts_with("pre_switch") {
            std::fs::write(root.join(".restore-driver-stage-fail"), b"safety_staging")?;
        }
        let control = ControlStore::open_test_root(&root)?;
        let owner = control.issue_credential(
            "failed restore",
            &[Scope::Read, Scope::Business, Scope::Destructive],
            1,
        )?;
        let service = StoreBootstrap::open_for_mcp_test(&root)?;
        let generation = service.store_generation()?;
        let backup = service
            .create_manual_backup_v1(&CreateManualBackupV1Request {
                schema_version: 1,
                operation_id: uuid::Uuid::new_v4().to_string(),
                store_generation: generation.clone(),
            })?
            .backup;
        let preview = service.preview_restore_backup_v1(&PreviewRestoreBackupV1Request {
            schema_version: 1,
            backup_id: backup.backup_id.clone(),
            artifact_digest: backup.artifact_digest.clone().unwrap(),
            store_generation: generation.clone(),
        })?;
        drop(service);
        let operation = uuid::Uuid::new_v4().to_string();
        let request = serde_json::json!({"schemaVersion":1,"operationId":operation,"backupId":backup.backup_id,"artifactDigest":backup.artifact_digest.unwrap(),"storeGeneration":generation,"previewToken":preview.preview_token});
        let client = ()
            .serve(TokioChildProcess::new(
                tokio::process::Command::new(env!("CARGO_BIN_EXE_jisi")).configure(
                    |cmd| {
                        cmd.arg("--mcp-stdio")
                            .arg("--mcp-test-root")
                            .arg(&root)
                            .env("JISI_WORKBENCH_MCP_TOKEN", &owner.token)
                            .stderr(Stdio::from(
                                std::fs::File::create(root.join("owner.stderr.log")).unwrap(),
                            ));
                    },
                ),
            )?)
            .await?;
        let result = client
            .call_tool(
                CallToolRequestParams::new("workbench_backup_restore_v1")
                    .with_arguments(request.as_object().unwrap().clone()),
            )
            .await?;
        let expected = if point.starts_with("pre_switch") {
            "result_unknown"
        } else if point == "safety_staging" {
            "safety_backup_required"
        } else {
            "candidate_stage_failed"
        };
        assert_eq!(result.content[0].as_text().unwrap().text, expected);
        let receipt = tool_json(
            &client
                .call_tool(
                    CallToolRequestParams::new("workbench_backup_operation_get_v1").with_arguments(
                        serde_json::json!({"schemaVersion":1,"operationId":operation})
                            .as_object()
                            .unwrap()
                            .clone(),
                    ),
                )
                .await?,
        )?;
        assert_eq!(
            receipt["result"]["outcome"],
            if point == "pre_switch_pending_durable" {
                "prepared"
            } else {
                "explicit_failed"
            }
        );
        if point.starts_with("pre_switch") {
            std::fs::write(root.join(".restore-driver-fail"), b"disabled")?;
            std::fs::write(root.join(".restore-driver-stage-fail"), b"disabled")?;
            let retry = client
                .call_tool(
                    CallToolRequestParams::new("workbench_backup_restore_v1")
                        .with_arguments(request.as_object().unwrap().clone()),
                )
                .await?;
            assert_eq!(
                retry.content[0].as_text().unwrap().text,
                "safety_backup_required"
            );
        }
        let db = rusqlite::Connection::open(root.join("control/control.sqlite3"))?;
        let counts:(i64,i64,i64,i64)=db.query_row("SELECT (SELECT count(*) FROM inflight_leases WHERE capability_id='workbench.v2.backup.restore'),(SELECT count(*) FROM audit_entries WHERE capability_id='workbench.v2.backup.restore' AND outcome='committed'),(SELECT count(*) FROM audit_entries WHERE capability_id='workbench.v2.backup.restore' AND outcome='failed'),(SELECT count(*) FROM audit_entries WHERE capability_id='workbench.v2.backup.restore' AND error_code='dispatch_aborted')",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))?;
        assert_eq!(
            counts,
            (
                0,
                0,
                if point.starts_with("pre_switch") {
                    2
                } else {
                    1
                },
                0
            )
        );
        let protection = rusqlite::Connection::open(root.join("protection/protection.sqlite3"))?;
        assert_eq!(
            protection.query_row(
                "SELECT count(*) FROM protection_audit WHERE operation_id=?1",
                [operation],
                |r| r.get::<_, i64>(0)
            )?,
            1
        );
        client.cancel().await?;
    }
    Ok(())
}

#[tokio::test]
async fn restore_driver_official_rmcp_two_os_startups_recovery_only_original_actor(
) -> Result<(), Box<dyn std::error::Error>> {
    use jisi_lib::data::protection::*;
    for point in [
        "pre_switch_pending_durable",
        "pre_switch_terminal_committed",
    ] {
        let root = tempfile::tempdir()?.keep().canonicalize()?;
        eprintln!(
            "restore driver cold {point} rmcp retained root: {}",
            root.display()
        );
        std::fs::write(
            root.join(".restore-driver-fixture"),
            b"isolated-synthetic-restore-driver",
        )?;
        std::fs::write(root.join(".restore-driver-stage-fail"), b"safety_staging")?;
        std::fs::write(root.join(".restore-driver-fail"), point.as_bytes())?;
        let control = ControlStore::open_test_root(&root)?;
        let owner = control.issue_credential(
            "cold original actor",
            &[Scope::Read, Scope::Business, Scope::Destructive],
            1,
        )?;
        let service = StoreBootstrap::open_for_mcp_test(&root)?;
        let generation = service.store_generation()?;
        let manual_operation = uuid::Uuid::new_v4().to_string();
        let backup = service
            .create_manual_backup_v1_for_actor(
                &CreateManualBackupV1Request {
                    schema_version: 1,
                    operation_id: manual_operation.clone(),
                    store_generation: generation.clone(),
                },
                &format!("agent:{}", owner.credential_id),
            )?
            .backup;
        let preview = service.preview_restore_backup_v1(&PreviewRestoreBackupV1Request {
            schema_version: 1,
            backup_id: backup.backup_id.clone(),
            artifact_digest: backup.artifact_digest.clone().unwrap(),
            store_generation: generation.clone(),
        })?;
        drop(service);
        let operation = uuid::Uuid::new_v4().to_string();
        let request = serde_json::json!({"schemaVersion":1,"operationId":operation,"backupId":backup.backup_id,"artifactDigest":backup.artifact_digest.unwrap(),"storeGeneration":generation,"previewToken":preview.preview_token});
        let spawn = |label: &str| {
            tokio::process::Command::new(env!("CARGO_BIN_EXE_jisi"))
                .arg("--mcp-stdio")
                .arg("--mcp-test-root")
                .arg(&root)
                .env("JISI_WORKBENCH_MCP_TOKEN", &owner.token)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::from(
                    std::fs::File::create(root.join(format!("{label}.stderr.log"))).unwrap(),
                ))
                .spawn()
        };
        let mut first = spawn("first")?;
        let first_pid = first.id().unwrap();
        let client = ().serve((first.stdout.take().unwrap(), first.stdin.take().unwrap())).await?;
        let result = client
            .call_tool(
                CallToolRequestParams::new("workbench_backup_restore_v1")
                    .with_arguments(request.as_object().unwrap().clone()),
            )
            .await?;
        assert_eq!(result.content[0].as_text().unwrap().text, "result_unknown");
        client.cancel().await?;
        assert!(tokio::time::timeout(Duration::from_secs(20), first.wait())
            .await??
            .success());
        std::fs::write(root.join(".restore-driver-stage-fail"), b"disabled")?;
        std::fs::write(root.join(".restore-driver-fail"), b"disabled")?;
        let mut second = spawn("second")?;
        let second_pid = second.id().unwrap();
        std::fs::write(
            root.join("children.json"),
            serde_json::to_vec(&serde_json::json!({"first":first_pid,"second":second_pid}))?,
        )?;
        let client = ().serve((second.stdout.take().unwrap(), second.stdin.take().unwrap())).await?;
        let db = rusqlite::Connection::open(root.join("protection/protection.sqlite3"))?;
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM business_participants WHERE process_id=?1 AND state='active'",
                [second_pid as i64],
                |r| r.get::<_, i64>(0)
            )?,
            0
        );
        let fds = std::process::Command::new("lsof")
            .args(["-p", &second_pid.to_string(), "-Fn"])
            .output()?;
        std::fs::write(root.join("second.lsof.log"), &fds.stdout)?;
        assert!(fds.status.success());
        assert!(
            !String::from_utf8_lossy(&fds.stdout)
                .contains(&root.join("data").to_string_lossy().to_string()),
            "recovery shell must hold no live/SH FD"
        );
        let original = tool_json(
            &client
                .call_tool(
                    CallToolRequestParams::new("workbench_backup_operation_get_v1").with_arguments(
                        serde_json::json!({"schemaVersion":1,"operationId":operation})
                            .as_object()
                            .unwrap()
                            .clone(),
                    ),
                )
                .await?,
        )?;
        assert_eq!(
            original["result"]["outcome"],
            if point == "pre_switch_pending_durable" {
                "prepared"
            } else {
                "explicit_failed"
            }
        );
        let normal = client
            .call_tool(CallToolRequestParams::new("workbench_bootstrap_v2"))
            .await?;
        assert_eq!(normal.content[0].as_text().unwrap().text, "restore_busy");
        for (name, arguments) in [
            (
                "workbench_backup_list_v1",
                serde_json::json!({"schemaVersion":1,"filter":"all","cursor":null,"limit":20}),
            ),
            (
                "workbench_backup_get_v1",
                serde_json::json!({"schemaVersion":1,"backupId":request["backupId"]}),
            ),
            (
                "workbench_backup_operation_get_v1",
                serde_json::json!({"schemaVersion":1,"operationId":manual_operation}),
            ),
        ] {
            let denied = client
                .call_tool(
                    CallToolRequestParams::new(name)
                        .with_arguments(arguments.as_object().unwrap().clone()),
                )
                .await?;
            assert_eq!(denied.content[0].as_text().unwrap().text, "restore_busy");
        }
        let mut fresh = request.clone();
        fresh["operationId"] = serde_json::json!(uuid::Uuid::new_v4().to_string());
        let denied = client
            .call_tool(
                CallToolRequestParams::new("workbench_backup_restore_v1")
                    .with_arguments(fresh.as_object().unwrap().clone()),
            )
            .await?;
        assert_eq!(denied.content[0].as_text().unwrap().text, "restore_busy");
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM protection_operations WHERE operation_id=?1",
                [fresh["operationId"].as_str().unwrap()],
                |r| r.get::<_, i64>(0)
            )?,
            0
        );
        let retry = client
            .call_tool(
                CallToolRequestParams::new("workbench_backup_restore_v1")
                    .with_arguments(request.as_object().unwrap().clone()),
            )
            .await?;
        assert_eq!(
            retry.content[0].as_text().unwrap().text,
            "safety_backup_required"
        );
        let evidence:(i64,i64)=db.query_row("SELECT leader_epoch,(SELECT count(*) FROM protection_audit WHERE operation_id=?1) FROM maintenance_sessions WHERE operation_id=?1",[&operation],|r|Ok((r.get(0)?,r.get(1)?)))?;
        assert_eq!(
            evidence,
            (
                if point == "pre_switch_pending_durable" {
                    2
                } else {
                    1
                },
                1
            )
        );
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM business_participants WHERE process_id=?1 AND state='active'",
                [second_pid as i64],
                |r| r.get::<_, i64>(0)
            )?,
            0
        );
        client.cancel().await?;
        assert!(tokio::time::timeout(Duration::from_secs(20), second.wait())
            .await??
            .success());
    }
    Ok(())
}

async fn mutation_receipt_probe(kind: &str) -> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?.keep();
    eprintln!("BR24 {kind} synthetic evidence root: {}", root.display());
    let control = ControlStore::open_test_root(&root)?;
    let owner = control.issue_credential(
        "mutation owner",
        &[Scope::Read, Scope::Business, Scope::Destructive],
        1,
    )?;
    // Independent expected identity: authenticate before every audit baseline.
    // authenticate_token zeroizes this memory-only clone; never print it.
    let authenticated_owner = control.authenticate_token(&mut owner.token.clone())?;
    let other = control.issue_credential(
        "mutation other",
        &[Scope::Read, Scope::Business, Scope::Destructive],
        1,
    )?;
    let read_only = control.issue_credential("mutation read-only", &[Scope::Read], 1)?;
    let business_only = if kind == "delete" {
        Some(control.issue_credential(
            "delete business only",
            &[Scope::Read, Scope::Business],
            1,
        )?)
    } else {
        None
    };
    let connect = |token: &str, label: &str| -> Result<_, Box<dyn std::error::Error>> {
        Ok(TokioChildProcess::new(
            tokio::process::Command::new(env!("CARGO_BIN_EXE_jisi")).configure(|cmd| {
                cmd.arg("--mcp-stdio")
                    .arg("--mcp-test-root")
                    .arg(&root)
                    .env("JISI_WORKBENCH_MCP_TOKEN", token)
                    .stderr(Stdio::from(
                        std::fs::File::create(root.join(format!("{label}.stderr.log"))).unwrap(),
                    ));
            }),
        )?)
    };
    let client = ().serve(connect(&owner.token, "owner")?).await?;
    let stranger = ().serve(connect(&other.token, "other")?).await?;
    let reader = ().serve(connect(&read_only.token, "read-only")?).await?;
    let business_peer = if let Some(credential) = &business_only {
        Some(
            ().serve(connect(&credential.token, "business-only")?)
                .await?,
        )
    } else {
        None
    };
    let bootstrap = tool_json(
        &client
            .call_tool(CallToolRequestParams::new("workbench_bootstrap_v2"))
            .await?,
    )?;
    let db = rusqlite::Connection::open(root.join("protection/protection.sqlite3"))?;
    let operation = uuid::Uuid::new_v4().to_string();
    let (tool, args) = if kind == "policy" {
        let version: i64 =
            db.query_row("SELECT version FROM backup_policy WHERE id=1", [], |r| {
                r.get(0)
            })?;
        (
            "workbench_backup_policy_update_v1",
            serde_json::json!({"schemaVersion":1,"operationId":operation,"enabled":false,"policyVersion":version}),
        )
    } else {
        tokio::time::sleep(Duration::from_millis(65)).await;
        let created = tool_json(&client.call_tool(CallToolRequestParams::new("workbench_backup_create_v1").with_arguments(serde_json::json!({"schemaVersion":1,"operationId":uuid::Uuid::new_v4().to_string(),"storeGeneration":bootstrap["result"]["storeGeneration"]}).as_object().unwrap().clone())).await?)?;
        (
            if kind == "delete" {
                "workbench_backup_delete_v1"
            } else {
                "workbench_backup_verify_v1"
            },
            serde_json::json!({"schemaVersion":1,"operationId":operation,"backupId":created["result"]["backup"]["backupId"],"artifactDigest":created["result"]["backup"]["artifactDigest"]}),
        )
    };
    // Logical snapshots include every persistent row, not just counters/hashes.
    // Compare silently so participant identities never leak into failure logs.
    let snapshot =
        |connection: &rusqlite::Connection| -> rusqlite::Result<Vec<(String, Vec<String>)>> {
            let mut tables = connection
                .prepare("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")?;
            let names = tables
                .query_map([], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            names
                .into_iter()
                .map(|name| {
                    let mut statement = connection
                        .prepare(&format!("SELECT * FROM \"{}\"", name.replace('"', "\"\"")))?;
                    let columns = statement.column_count();
                    let mut rows = statement
                        .query_map([], |row| {
                            (0..columns)
                                .map(|column| row.get_ref(column).map(|value| format!("{value:?}")))
                                .collect::<rusqlite::Result<Vec<_>>>()
                                .map(|values| values.join("|"))
                        })?
                        .collect::<rusqlite::Result<Vec<_>>>()?;
                    rows.sort();
                    Ok((name, rows))
                })
                .collect()
        };
    let business = rusqlite::Connection::open(root.join("data/workbench.sqlite3"))?;
    let control_db = rusqlite::Connection::open(root.join("control/control.sqlite3"))?;
    let protection_before = snapshot(&db)?;
    let business_before = snapshot(&business)?;
    let audit_before: i64 =
        control_db.query_row("SELECT count(*) FROM audit_entries", [], |r| r.get(0))?;
    let denied = reader
        .call_tool(
            CallToolRequestParams::new(tool).with_arguments(args.as_object().unwrap().clone()),
        )
        .await?;
    assert_eq!(denied.is_error, Some(true));
    assert_eq!(denied.content[0].as_text().unwrap().text, "scope_denied");
    assert!(
        snapshot(&db)? == protection_before,
        "scope rejection must preserve all protection rows"
    );
    assert!(
        snapshot(&business)? == business_before,
        "scope rejection must preserve all business rows"
    );
    let audit_after: i64 =
        control_db.query_row("SELECT count(*) FROM audit_entries", [], |r| r.get(0))?;
    assert_eq!(audit_after, audit_before + 1);
    let capability = match kind {
        "policy" => "workbench.v2.backup.policy.update",
        "delete" => "workbench.v2.backup.delete",
        _ => "workbench.v2.backup.verify",
    };
    let denial_count: i64 = control_db.query_row("SELECT count(*) FROM audit_entries WHERE credential_id=?1 AND capability_id=?2 AND outcome='denied' AND error_code='scope_denied'", rusqlite::params![read_only.credential_id, capability], |r| r.get(0))?;
    assert_eq!(denial_count, 1);
    if let Some(peer) = &business_peer {
        let source = root
            .join("protection/backups")
            .join(args["backupId"].as_str().unwrap());
        let manifest_before = std::fs::read(source.join("manifest.json"))?;
        let payload_before = std::fs::read(source.join("business.sqlite3"))?;
        let denied = peer
            .call_tool(
                CallToolRequestParams::new(tool).with_arguments(args.as_object().unwrap().clone()),
            )
            .await?;
        assert_eq!(denied.is_error, Some(true));
        assert_eq!(denied.content.len(), 1);
        assert_eq!(denied.content[0].as_text().unwrap().text, "scope_denied");
        assert!(snapshot(&db)? == protection_before);
        assert!(snapshot(&business)? == business_before);
        assert_eq!(
            std::fs::read(source.join("manifest.json"))?,
            manifest_before
        );
        assert_eq!(
            std::fs::read(source.join("business.sqlite3"))?,
            payload_before
        );
        let count:i64=control_db.query_row("SELECT count(*) FROM audit_entries WHERE credential_id=?1 AND capability_id=?2 AND outcome='denied' AND error_code='scope_denied'",rusqlite::params![business_only.as_ref().unwrap().credential_id,capability],|r|r.get(0))?;
        assert_eq!(count, 1);
        assert_eq!(
            control_db.query_row("SELECT count(*) FROM audit_entries", [], |r| r
                .get::<_, i64>(0))?,
            audit_before + 2
        );
    }
    tokio::time::sleep(Duration::from_millis(65)).await;
    let first = client
        .call_tool(
            CallToolRequestParams::new(tool).with_arguments(args.as_object().unwrap().clone()),
        )
        .await?;
    assert_ne!(
        first.is_error,
        Some(true),
        "{kind} mutation must commit: {first:?}"
    );
    let first = tool_json(&first)?;
    assert_eq!(first["result"]["outcome"], "committed");
    assert_eq!(first["result"]["replayed"], false);
    let get = serde_json::json!({"schemaVersion":1,"operationId":operation});
    tokio::time::sleep(Duration::from_millis(65)).await;
    let own = tool_json(
        &client
            .call_tool(
                CallToolRequestParams::new("workbench_backup_operation_get_v1")
                    .with_arguments(get.as_object().unwrap().clone()),
            )
            .await?,
    )?;
    assert!(!own["result"].is_null(), "{kind} creator must see receipt");
    let authority = StoreBootstrap::open_for_mcp_test(&root)?;
    let mut authoritative_result = match kind {
        "policy" => serde_json::to_value(authority.update_backup_policy_v1_for_actor(
            &serde_json::from_value(args.clone())?,
            &authenticated_owner.actor_id,
        )?)?,
        "delete" => serde_json::to_value(authority.delete_backup_v1_for_actor(
            &serde_json::from_value(args.clone())?,
            &authenticated_owner.actor_id,
        )?)?,
        "verify" => serde_json::to_value(authority.verify_backup_v1_for_actor(
            &serde_json::from_value(args.clone())?,
            &authenticated_owner.actor_id,
        )?)?,
        _ => unreachable!("three existing mutation probes"),
    };
    assert_eq!(authoritative_result["replayed"], true);
    authoritative_result["replayed"] = serde_json::json!(false);
    assert_eq!(first["result"], authoritative_result);
    assert_eq!(
        own["result"],
        serde_json::to_value(authority.get_protection_operation_v1_for_actor(
            &serde_json::from_value(get.clone())?,
            &authenticated_owner.actor_id
        )?)?
    );
    drop(authority);
    let invisible = tool_json(
        &stranger
            .call_tool(
                CallToolRequestParams::new("workbench_backup_operation_get_v1")
                    .with_arguments(get.as_object().unwrap().clone()),
            )
            .await?,
    )?;
    assert!(invisible["result"].is_null());
    tokio::time::sleep(Duration::from_millis(65)).await;
    let replay = client
        .call_tool(
            CallToolRequestParams::new(tool).with_arguments(args.as_object().unwrap().clone()),
        )
        .await?;
    assert_ne!(replay.is_error, Some(true), "{kind} replay: {replay:?}");
    let replay = tool_json(&replay)?;
    assert_eq!(replay["result"]["replayed"], true);
    let mut replay_result = replay["result"].clone();
    replay_result["replayed"] = serde_json::json!(false);
    assert_eq!(replay_result, first["result"]);
    let mut changed_binding = args.clone();
    if kind == "policy" {
        changed_binding["enabled"] = serde_json::json!(true);
    } else {
        changed_binding["artifactDigest"] = serde_json::json!("0".repeat(64));
    }
    tokio::time::sleep(Duration::from_millis(65)).await;
    let changed = client
        .call_tool(
            CallToolRequestParams::new(tool)
                .with_arguments(changed_binding.as_object().unwrap().clone()),
        )
        .await?;
    assert_eq!(changed.is_error, Some(true));
    assert_eq!(
        changed.content[0].as_text().unwrap().text,
        "operation_conflict"
    );
    tokio::time::sleep(Duration::from_millis(65)).await;
    let conflict = stranger
        .call_tool(
            CallToolRequestParams::new(tool).with_arguments(args.as_object().unwrap().clone()),
        )
        .await?;
    assert_eq!(conflict.is_error, Some(true));
    assert_eq!(
        conflict.content[0].as_text().unwrap().text,
        "operation_conflict"
    );
    let (receipt_actor, audit_actor, audits): (String,String,i64) = db.query_row("SELECT actor_id,(SELECT actor_id FROM protection_audit WHERE operation_id=?1 LIMIT 1),(SELECT count(*) FROM protection_audit WHERE operation_id=?1) FROM protection_operations WHERE operation_id=?1", [&operation], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
    assert!(
        receipt_actor == authenticated_owner.actor_id
            && audit_actor == authenticated_owner.actor_id
            && authenticated_owner.actor_id != "local_ui"
    );
    assert_eq!(audits, 1);
    if kind == "policy" {
        let (enabled, version): (bool, i64) = db.query_row(
            "SELECT enabled,version FROM backup_policy WHERE id=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        assert!(!enabled);
        assert_eq!(version, args["policyVersion"].as_i64().unwrap() + 1);
    }
    if kind == "delete" {
        let resurrected = root
            .join("protection/backups")
            .join(args["backupId"].as_str().unwrap());
        assert!(!resurrected.exists());
        std::fs::create_dir(&resurrected)?;
        std::fs::write(
            resurrected.join("synthetic-sentinel"),
            b"preserve-new-object",
        )?;
        tokio::time::sleep(Duration::from_millis(65)).await;
        let uncertain = client
            .call_tool(
                CallToolRequestParams::new(tool).with_arguments(args.as_object().unwrap().clone()),
            )
            .await?;
        assert_eq!(uncertain.is_error, Some(true));
        assert_eq!(
            uncertain.content[0].as_text().unwrap().text,
            "result_unknown"
        );
        assert_eq!(
            std::fs::read(resurrected.join("synthetic-sentinel"))?,
            b"preserve-new-object"
        );
    }
    client.cancel().await?;
    stranger.cancel().await?;
    reader.cancel().await?;
    if let Some(peer) = business_peer {
        peer.cancel().await?;
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn policy_mutation_receipt_parity() -> Result<(), Box<dyn std::error::Error>> {
    mutation_receipt_probe("policy").await
}
#[tokio::test(flavor = "multi_thread")]
async fn delete_mutation_receipt_parity() -> Result<(), Box<dyn std::error::Error>> {
    mutation_receipt_probe("delete").await
}
#[tokio::test(flavor = "multi_thread")]
async fn verify_mutation_receipt_parity() -> Result<(), Box<dyn std::error::Error>> {
    mutation_receipt_probe("verify").await
}

#[tokio::test(flavor = "multi_thread")]
async fn manual_backup_receipt_is_owned_by_authenticated_actor_over_official_protocol(
) -> Result<(), Box<dyn std::error::Error>> {
    // Retain synthetic evidence even on an assertion failure; never log credentials.
    let root = tempfile::tempdir()?.keep();
    eprintln!("BR24 synthetic evidence root: {}", root.display());
    let control = ControlStore::open_test_root(&root)?;
    let owner = control.issue_credential("BR24 owner", &[Scope::Read, Scope::Business], 1)?;
    let authenticated_owner = control.authenticate_token(&mut owner.token.clone())?;
    let other = control.issue_credential("BR24 other", &[Scope::Read, Scope::Business], 1)?;
    let connect = |token: &str, label: &str| -> Result<_, Box<dyn std::error::Error>> {
        let stderr = std::fs::File::create(root.join(format!("{label}.stderr.log")))?;
        Ok(TokioChildProcess::new(
            tokio::process::Command::new(env!("CARGO_BIN_EXE_jisi")).configure(|cmd| {
                cmd.arg("--mcp-stdio")
                    .arg("--mcp-test-root")
                    .arg(&root)
                    .env("JISI_WORKBENCH_MCP_TOKEN", token)
                    .stderr(Stdio::from(stderr));
            }),
        )?)
    };
    let client = ().serve(connect(&owner.token, "owner")?).await?;
    let stranger = ().serve(connect(&other.token, "other")?).await?;
    let bootstrap = tool_json(
        &client
            .call_tool(CallToolRequestParams::new("workbench_bootstrap_v2"))
            .await?,
    )?;
    let operation = uuid::Uuid::new_v4().to_string();
    let args = serde_json::json!({"schemaVersion":1,"operationId":operation,"storeGeneration":bootstrap["result"]["storeGeneration"]});
    tokio::time::sleep(Duration::from_millis(65)).await;
    let created = tool_json(
        &client
            .call_tool(
                CallToolRequestParams::new("workbench_backup_create_v1")
                    .with_arguments(args.as_object().unwrap().clone()),
            )
            .await?,
    )?;
    assert_eq!(created["result"]["outcome"], "committed");
    assert_eq!(created["result"]["replayed"], false);
    let get = serde_json::json!({"schemaVersion":1,"operationId":operation});
    tokio::time::sleep(Duration::from_millis(65)).await;
    let receipt = tool_json(
        &client
            .call_tool(
                CallToolRequestParams::new("workbench_backup_operation_get_v1")
                    .with_arguments(get.as_object().unwrap().clone()),
            )
            .await?,
    )?;
    assert!(
        !receipt["result"].is_null(),
        "creator must be able to read its receipt"
    );
    let authority = StoreBootstrap::open_for_mcp_test(&root)?;
    let mut authoritative_result =
        serde_json::to_value(authority.create_manual_backup_v1_for_actor(
            &serde_json::from_value(args.clone())?,
            &authenticated_owner.actor_id,
        )?)?;
    assert_eq!(authoritative_result["replayed"], true);
    authoritative_result["replayed"] = serde_json::json!(false);
    assert_eq!(created["result"], authoritative_result);
    assert_eq!(
        receipt["result"],
        serde_json::to_value(authority.get_protection_operation_v1_for_actor(
            &serde_json::from_value(get.clone())?,
            &authenticated_owner.actor_id
        )?)?
    );
    drop(authority);
    let denied = tool_json(
        &stranger
            .call_tool(
                CallToolRequestParams::new("workbench_backup_operation_get_v1")
                    .with_arguments(get.as_object().unwrap().clone()),
            )
            .await?,
    )?;
    assert!(
        denied["result"].is_null(),
        "other actor must not read owner receipt"
    );
    tokio::time::sleep(Duration::from_millis(65)).await;
    let replay_reply = client
        .call_tool(
            CallToolRequestParams::new("workbench_backup_create_v1")
                .with_arguments(args.as_object().unwrap().clone()),
        )
        .await?;
    assert_ne!(
        replay_reply.is_error,
        Some(true),
        "manual replay: {replay_reply:?}"
    );
    let replay = tool_json(&replay_reply)?;
    assert_eq!(replay["result"]["replayed"], true);
    let mut replay_result = replay["result"].clone();
    replay_result["replayed"] = serde_json::json!(false);
    assert_eq!(replay_result, created["result"]);
    tokio::time::sleep(Duration::from_millis(65)).await;
    let cross_actor = stranger
        .call_tool(
            CallToolRequestParams::new("workbench_backup_create_v1")
                .with_arguments(args.as_object().unwrap().clone()),
        )
        .await?;
    assert_eq!(cross_actor.is_error, Some(true));
    assert_eq!(
        cross_actor.content[0].as_text().unwrap().text,
        "operation_conflict"
    );
    let db = rusqlite::Connection::open(root.join("protection/protection.sqlite3"))?;
    let (receipt_actor, audit_actor, audit_count): (String,String,i64) = db.query_row(
        "SELECT p.actor_id,(SELECT actor_id FROM protection_audit WHERE operation_id=p.operation_id LIMIT 1),(SELECT count(*) FROM protection_audit WHERE operation_id=p.operation_id) FROM protection_operations p WHERE operation_id=?1",
        [&operation], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?)),
    )?;
    assert!(
        receipt_actor == authenticated_owner.actor_id
            && audit_actor == authenticated_owner.actor_id
            && authenticated_owner.actor_id != "local_ui"
    );
    assert_eq!(audit_count, 1);
    for field in ["path", "basename", "selector", "kind", "purpose"] {
        let mut invalid = args.clone();
        invalid[field] = match field {
            "kind" => serde_json::json!("automatic"),
            "purpose" => args["operationId"].clone(),
            _ => serde_json::json!("synthetic-forbidden"),
        };
        tokio::time::sleep(Duration::from_millis(65)).await;
        let rejected = client
            .call_tool(
                CallToolRequestParams::new("workbench_backup_create_v1")
                    .with_arguments(invalid.as_object().unwrap().clone()),
            )
            .await?;
        assert_eq!(rejected.is_error, Some(true), "unknown field {field}");
    }
    tokio::time::sleep(Duration::from_millis(65)).await;
    let missing = client
        .call_tool(
            CallToolRequestParams::new("workbench_backup_save_as_v1")
                .with_arguments(args.as_object().unwrap().clone()),
        )
        .await;
    let error = missing.expect_err("save-as must not be a registered backup tool");
    assert!(error.to_string().contains("tool not found"));
    let effects: (i64, i64, i64) = db.query_row(
        "SELECT (SELECT count(*) FROM protection_operations WHERE capability='CreateBackupV1'),(SELECT count(*) FROM protection_audit WHERE operation_id=?1),(SELECT count(*) FROM backup_artifacts WHERE backup_id=?2)",
        rusqlite::params![operation, created["result"]["backup"]["backupId"].as_str().unwrap()],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    assert_eq!(
        effects,
        (1, 1, 1),
        "replays and rejected calls must add no backup effects"
    );
    client.cancel().await?;
    stranger.cancel().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn restore_reconcile_is_read_only_and_matches_the_authoritative_domain(
) -> Result<(), Box<dyn std::error::Error>> {
    use jisi_lib::data::domain::{
        OperationContext, Priority, TaskDraft, TaskStatus, TimePlan, TimePlanKind,
    };
    let root = tempfile::tempdir()?;
    let mut service = StoreBootstrap::open_for_mcp_test(root.path())?;
    let generation = service.store_generation()?;
    let context = || OperationContext {
        operation_id: uuid::Uuid::new_v4().to_string(),
        store_generation: generation.clone(),
    };
    let task = TaskDraft {
        id: uuid::Uuid::new_v4().to_string(),
        title: "Synthetic restore".into(),
        status: TaskStatus::Todo,
        priority: Priority::Normal,
        time_plan: TimePlan {
            kind: TimePlanKind::Unscheduled,
            date: None,
        },
        next_action: None,
        project_id: None,
        area_id: None,
        task_type_id: None,
    };
    service.create_task(&context(), &task)?;
    let complete = context();
    service.complete_task(&complete, &task.id, 1)?;
    let restore = context();
    service.restore_task(&restore, &task.id, 2)?;
    let before = service.query_reference_data()?.read_boundary;
    let control = ControlStore::open_test_root(root.path())?;
    let issued = control.issue_credential("restore readonly probe", &[Scope::Read], 1)?;
    let transport = TokioChildProcess::new(
        tokio::process::Command::new(env!("CARGO_BIN_EXE_jisi")).configure(|cmd| {
            cmd.arg("--mcp-stdio")
                .arg("--mcp-test-root")
                .arg(root.path())
                .env("JISI_WORKBENCH_MCP_TOKEN", &issued.token);
        }),
    )?;
    let client = ().serve(transport).await?;
    for (operation_id, task_id, version) in [
        (restore.operation_id.clone(), task.id.clone(), 2),
        (restore.operation_id.clone(), task.id.clone(), 1),
        (
            restore.operation_id.clone(),
            uuid::Uuid::new_v4().to_string(),
            2,
        ),
        (complete.operation_id.clone(), task.id.clone(), 1),
        (uuid::Uuid::new_v4().to_string(), task.id.clone(), 2),
    ] {
        let args = serde_json::json!({"storeGeneration":generation,"operationId":operation_id,"taskId":task_id,"baseTaskVersion":version});
        let reply = client
            .call_tool(
                CallToolRequestParams::new("workbench_task_restore_operation_reconcile_v2")
                    .with_arguments(args.as_object().unwrap().clone()),
            )
            .await?;
        assert_ne!(reply.is_error, Some(true), "{reply:?}");
        let result = tool_json(&reply)?;
        assert_eq!(result["protocolVersion"], "workbench.v2");
        let expected = service.reconcile_task_restore_operation(
            &generation,
            &operation_id,
            &task_id,
            version,
        )?;
        assert_eq!(result["result"], serde_json::to_value(expected)?);
        tokio::time::sleep(Duration::from_millis(65)).await;
    }
    assert_eq!(service.query_reference_data()?.read_boundary, before);
    assert_eq!(service.task_write_snapshot(&task.id)?.version, 3);
    client.cancel().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn official_client_keeps_backup_reads_and_delete_but_refuses_new_restore(
) -> Result<(), Box<dyn std::error::Error>> {
    let root = std::mem::ManuallyDrop::new(tempfile::tempdir()?);
    eprintln!(
        "backup reads/orphan terminal retained root: {}",
        root.path().display()
    );
    let control = ControlStore::open_test_root(root.path())?;
    let issued = control.issue_credential(
        "backup protocol probe",
        &[Scope::Read, Scope::Business, Scope::Destructive],
        1,
    )?;
    let transport = TokioChildProcess::new(
        tokio::process::Command::new(env!("CARGO_BIN_EXE_jisi")).configure(|cmd| {
            cmd.arg("--mcp-stdio")
                .arg("--mcp-test-root")
                .arg(root.path())
                .env("JISI_WORKBENCH_MCP_TOKEN", &issued.token);
        }),
    )?;
    let client = ().serve(transport).await?;
    let bootstrap = client
        .call_tool(CallToolRequestParams::new("workbench_bootstrap_v2"))
        .await?;
    let bootstrap = tool_json(&bootstrap)?;
    let generation = bootstrap["result"]["storeGeneration"].as_str().unwrap();
    tokio::time::sleep(Duration::from_millis(65)).await;

    let create_operation = uuid::Uuid::new_v4().to_string();
    let created = client.call_tool(
        CallToolRequestParams::new("workbench_backup_create_v1").with_arguments(
            serde_json::json!({"schemaVersion":1,"operationId":create_operation,"storeGeneration":generation}).as_object().unwrap().clone(),
        ),
    ).await?;
    assert_ne!(
        created.is_error,
        Some(true),
        "backup create failed: {created:?}"
    );
    let created = tool_json(&created)?;
    assert_eq!(created["protocolVersion"], "workbench.v2");
    assert_eq!(created["result"]["outcome"], "committed");
    assert_eq!(created["result"]["backup"]["validationStatus"], "verified");
    let backup_id = created["result"]["backup"]["backupId"]
        .as_str()
        .unwrap()
        .to_owned();
    let artifact_digest = created["result"]["backup"]["artifactDigest"]
        .as_str()
        .unwrap()
        .to_owned();
    tokio::time::sleep(Duration::from_millis(65)).await;

    let listed = client.call_tool(
        CallToolRequestParams::new("workbench_backup_list_v1").with_arguments(
            serde_json::json!({"schemaVersion":1,"filter":"available","cursor":null,"limit":20}).as_object().unwrap().clone(),
        ),
    ).await?;
    let listed = tool_json(&listed)?;
    assert_eq!(listed["result"]["items"][0]["backupId"], backup_id);
    tokio::time::sleep(Duration::from_millis(65)).await;

    let got = client
        .call_tool(
            CallToolRequestParams::new("workbench_backup_get_v1").with_arguments(
                serde_json::json!({"schemaVersion":1,"backupId":backup_id})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
        )
        .await?;
    let got = tool_json(&got)?;
    assert_eq!(got["result"]["summary"]["artifactDigest"], artifact_digest);
    assert!(got["result"]["businessDigest"].is_string());
    tokio::time::sleep(Duration::from_millis(65)).await;

    let verify_operation = uuid::Uuid::new_v4().to_string();
    let verified = client.call_tool(
        CallToolRequestParams::new("workbench_backup_verify_v1").with_arguments(
            serde_json::json!({"schemaVersion":1,"operationId":verify_operation,"backupId":backup_id,"artifactDigest":artifact_digest}).as_object().unwrap().clone(),
        ),
    ).await?;
    assert_ne!(verified.is_error, Some(true));
    assert_eq!(tool_json(&verified)?["result"]["outcome"], "committed");
    tokio::time::sleep(Duration::from_millis(65)).await;

    let preview = client.call_tool(
        CallToolRequestParams::new("workbench_backup_restore_preview_v1").with_arguments(
            serde_json::json!({"schemaVersion":1,"backupId":backup_id,"artifactDigest":artifact_digest,"storeGeneration":generation}).as_object().unwrap().clone(),
        ),
    ).await?;
    assert_ne!(preview.is_error, Some(true));
    let preview = tool_json(&preview)?;
    assert_eq!(preview["result"]["controlDomainPreserved"], true);
    assert_eq!(preview["result"]["safetyBackupRequired"], true);
    let preview_token = preview["result"]["previewToken"].as_str().unwrap();
    tokio::time::sleep(Duration::from_millis(65)).await;

    let capabilities = client
        .call_tool(CallToolRequestParams::new(
            "workbench_control_capabilities_list_v1",
        ))
        .await?;
    let capabilities = tool_json(&capabilities)?;
    let restore_capability = capabilities["result"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["capabilityId"] == "workbench.v2.backup.restore")
        .unwrap();
    assert_eq!(restore_capability["available"], false);

    let restore_operation = uuid::Uuid::new_v4().to_string();
    let restore_payload = serde_json::json!({"schemaVersion":1,"operationId":restore_operation,"backupId":backup_id,"artifactDigest":artifact_digest,"storeGeneration":generation,"previewToken":preview_token});
    let restored = client
        .call_tool(
            CallToolRequestParams::new("workbench_backup_restore_v1")
                .with_arguments(restore_payload.as_object().unwrap().clone()),
        )
        .await?;
    assert_eq!(restored.is_error, Some(true));
    assert!(restored.content[0]
        .as_text()
        .unwrap()
        .text
        .contains("restore_busy"));
    tokio::time::sleep(Duration::from_millis(65)).await;

    let operation = client
        .call_tool(
            CallToolRequestParams::new("workbench_backup_operation_get_v1").with_arguments(
                serde_json::json!({"schemaVersion":1,"operationId":restore_operation})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
        )
        .await?;
    assert!(tool_json(&operation)?["result"].is_null());
    tokio::time::sleep(Duration::from_millis(65)).await;

    let historic_operation = uuid::Uuid::new_v4().to_string();
    let historic_payload = serde_json::json!({"schemaVersion":1,"operationId":historic_operation,"backupId":backup_id,"artifactDigest":artifact_digest,"storeGeneration":generation,"previewToken":preview_token});
    let historic_result = serde_json::json!({
        "operationId": historic_operation,
        "outcome": "committed",
        "backupId": backup_id,
        "safetyBackupId": uuid::Uuid::new_v4().to_string(),
        "oldStoreGeneration": generation,
        "newStoreGeneration": uuid::Uuid::new_v4().to_string(),
        "state": "committed",
        "replayed": false
    });
    let payload_digest = format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&historic_payload)?)
    );
    let protection = rusqlite::Connection::open(root.path().join("protection/protection.sqlite3"))?;
    protection.execute(
        "INSERT INTO protection_operations(operation_id,actor_id,capability,target_type,target_id,precondition_canonical,payload_digest,outcome,result_canonical,prepared_at,finished_at) VALUES(?1,?2,'RestoreBackupV1','backup',?3,?4,?5,'committed',?6,'2026-09-05T00:00:00Z','2026-09-05T00:00:01Z')",
        rusqlite::params![
            historic_operation,
            format!("agent:{}", issued.credential_id),
            backup_id,
            format!("store_generation={generation};artifact={artifact_digest}"),
            payload_digest,
            serde_json::to_string(&historic_result)?,
        ],
    )?;
    drop(protection);
    let replayed = client
        .call_tool(
            CallToolRequestParams::new("workbench_backup_restore_v1")
                .with_arguments(historic_payload.as_object().unwrap().clone()),
        )
        .await?;
    // This deliberately orphaned row is not a lawful historical restore:
    // no attempt/session/audit/journal/release binds its invented result.
    // A terminal string alone must not confer execution or publication authority.
    assert_eq!(replayed.is_error, Some(true));
    assert_eq!(replayed.content.len(), 1);
    assert_eq!(
        replayed.content[0].as_text().unwrap().text,
        "result_unknown"
    );
    tokio::time::sleep(Duration::from_millis(65)).await;

    let operation = client
        .call_tool(
            CallToolRequestParams::new("workbench_backup_operation_get_v1").with_arguments(
                serde_json::json!({"schemaVersion":1,"operationId":historic_operation})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
        )
        .await?;
    assert_eq!(tool_json(&operation)?["result"]["outcome"], "committed");
    tokio::time::sleep(Duration::from_millis(65)).await;

    let delete_operation = uuid::Uuid::new_v4().to_string();
    let deleted = client.call_tool(
        CallToolRequestParams::new("workbench_backup_delete_v1").with_arguments(
            serde_json::json!({"schemaVersion":1,"operationId":delete_operation,"backupId":backup_id,"artifactDigest":artifact_digest}).as_object().unwrap().clone(),
        ),
    ).await?;
    assert_ne!(deleted.is_error, Some(true), "delete failed: {deleted:?}");
    assert_eq!(tool_json(&deleted)?["result"]["storageState"], "deleted");
    client.cancel().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn official_client_initializes_lists_and_calls_read_tools(
) -> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let control = ControlStore::open_test_root(root.path())?;
    let issued = control.issue_credential(
        "protocol probe",
        &[
            Scope::Read,
            Scope::Business,
            Scope::Destructive,
            Scope::Admin,
        ],
        1,
    )?;
    let cursor_alternate = control.issue_credential("cursor alternate", &[Scope::Read], 1)?;
    let binary = env!("CARGO_BIN_EXE_jisi");
    let transport =
        TokioChildProcess::new(tokio::process::Command::new(binary).configure(|cmd| {
            cmd.arg("--mcp-stdio")
                .arg("--mcp-test-root")
                .arg(root.path())
                .env("JISI_WORKBENCH_MCP_TOKEN", &issued.token);
        }))?;
    let client = ().serve(transport).await?;
    let tools = client.list_all_tools().await?;
    assert_eq!(tools.len(), 99);
    let status = client
        .call_tool(CallToolRequestParams::new(
            "workbench_control_status_get_v1",
        ))
        .await?;
    assert_ne!(status.is_error, Some(true));
    let bootstrap = client
        .call_tool(CallToolRequestParams::new("workbench_bootstrap_v2"))
        .await?;
    assert_ne!(bootstrap.is_error, Some(true));
    let bootstrap_text = bootstrap.content[0].as_text().unwrap().text.clone();
    let outer: serde_json::Value = serde_json::from_str(&bootstrap_text)?;
    assert_eq!(outer["protocolVersion"], "workbench.v2");
    let event_cursor = outer["result"]["eventCursor"].as_str().unwrap().to_owned();
    assert_eq!(outer["result"]["snapshotBoundary"]["sequence"], 0);
    assert_eq!(
        outer["result"]["snapshotBoundary"]["storeGeneration"],
        outer["result"]["storeGeneration"]
    );
    let generation = outer["result"]["storeGeneration"]
        .as_str()
        .unwrap()
        .to_owned();
    let legacy = client
        .call_tool(CallToolRequestParams::new("workbench_bootstrap_v1"))
        .await?;
    assert_eq!(legacy.is_error, Some(true));
    assert!(legacy.content[0]
        .as_text()
        .unwrap()
        .text
        .contains("protocol_upgrade_required"));
    let rejected_operation = uuid::Uuid::new_v4().to_string();
    let rejected_task = uuid::Uuid::new_v4().to_string();
    let rejected = client
        .call_tool(
            CallToolRequestParams::new("workbench_task_create_v2").with_arguments(
                serde_json::json!({"context":{"operationId":rejected_operation,"storeGeneration":generation},"taskId":rejected_task,"title":"invalid dated task","priority":"normal","timePlan":{"kind":"dated","date":null},"nextAction":null,"projectId":null,"areaId":null,"taskTypeId":null})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
        )
        .await?;
    assert_eq!(rejected.is_error, Some(true));
    assert!(rejected.content[0]
        .as_text()
        .unwrap()
        .text
        .contains("validation_failed"));
    assert!(control.operation_get(&rejected_operation)?.is_none());
    tokio::time::sleep(Duration::from_millis(65)).await;
    let task_id = uuid::Uuid::new_v4().to_string();
    let detail_draft = uuid::Uuid::new_v4().to_string();
    let discarded_detail_draft = uuid::Uuid::new_v4().to_string();
    let card_id = uuid::Uuid::new_v4().to_string();
    let knowledge_draft = uuid::Uuid::new_v4().to_string();
    let update_knowledge_draft = uuid::Uuid::new_v4().to_string();
    let discarded_knowledge_draft = uuid::Uuid::new_v4().to_string();
    let detail = serde_json::json!({"notes":"stdio detail","links":[]});
    let knowledge = serde_json::json!({"title":"MCP synthetic card","body":"stdio knowledge","links":[],"tags":["integration"],"relations":[]});
    let mut operation_ids = Vec::new();
    macro_rules! write_call {
        ($name:literal, $payload:expr) => {{
            let operation_id = uuid::Uuid::new_v4().to_string();
            let mut payload = $payload;
            payload["context"] = serde_json::json!({
                "operationId": operation_id,
                "storeGeneration": generation,
            });
            let response = client
                .call_tool(
                    CallToolRequestParams::new($name)
                        .with_arguments(payload.as_object().unwrap().clone()),
                )
                .await?;
            assert_ne!(response.is_error, Some(true), "{} failed: {:?}", $name, response);
            let text = response.content[0].as_text().unwrap().text.clone();
            let value: serde_json::Value = serde_json::from_str(&text)?;
            assert_eq!(value["result"]["operation"]["status"], "committed");
            operation_ids.push(operation_id);
            tokio::time::sleep(Duration::from_millis(65)).await;
        }};
    }

    write_call!(
        "workbench_task_create_v2",
        serde_json::json!({"taskId":task_id,"title":"MCP synthetic integration task","priority":"normal","timePlan":{"kind":"short_term","date":null},"nextAction":"verify stdio write","projectId":null,"areaId":null,"taskTypeId":null})
    );
    write_call!(
        "workbench_task_update_v2",
        serde_json::json!({"version":1,"taskId":task_id,"title":"MCP synthetic integration task edited","priority":"high","timePlan":{"kind":"long_term","date":null},"nextAction":"verify all writes","projectId":null,"areaId":null,"taskTypeId":null})
    );
    let snapshot = client
        .call_tool(
            CallToolRequestParams::new("workbench_task_write_snapshot_get_v2").with_arguments(
                serde_json::json!({"taskId":task_id})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
        )
        .await?;
    assert_ne!(snapshot.is_error, Some(true));
    let snapshot: serde_json::Value =
        serde_json::from_str(&snapshot.content[0].as_text().unwrap().text)?;
    assert_eq!(snapshot["result"]["version"], 2);
    assert_eq!(
        snapshot["result"]["task"]["title"],
        "MCP synthetic integration task edited"
    );
    tokio::time::sleep(Duration::from_millis(65)).await;
    let recovery_payload = serde_json::json!({"storeGeneration":generation,"operationId":operation_ids[1],"baseTaskVersion":1,"status":"todo","taskId":task_id,"title":"MCP synthetic integration task edited","priority":"high","timePlan":{"kind":"long_term","date":null},"nextAction":"verify all writes","projectId":null,"areaId":null,"taskTypeId":null});
    let recovery = client
        .call_tool(
            CallToolRequestParams::new("workbench_task_field_operation_reconcile_v2")
                .with_arguments(recovery_payload.as_object().unwrap().clone()),
        )
        .await?;
    assert_ne!(recovery.is_error, Some(true));
    let recovery: serde_json::Value =
        serde_json::from_str(&recovery.content[0].as_text().unwrap().text)?;
    assert_eq!(recovery["result"]["status"], "committed");
    assert_eq!(recovery["result"]["snapshot"]["version"], 2);
    tokio::time::sleep(Duration::from_millis(65)).await;
    let mut conflicting_payload = recovery_payload;
    conflicting_payload["title"] = serde_json::json!("different frozen payload");
    let conflict = client
        .call_tool(
            CallToolRequestParams::new("workbench_task_field_operation_reconcile_v2")
                .with_arguments(conflicting_payload.as_object().unwrap().clone()),
        )
        .await?;
    assert_ne!(conflict.is_error, Some(true));
    let conflict: serde_json::Value =
        serde_json::from_str(&conflict.content[0].as_text().unwrap().text)?;
    assert_eq!(conflict["result"]["status"], "operation_conflict");
    tokio::time::sleep(Duration::from_millis(65)).await;
    write_call!(
        "workbench_task_detail_draft_create_v1",
        serde_json::json!({"draftId":detail_draft,"taskId":task_id,"expectedDraftVersion":null,"baseVersion":0,"payload":detail})
    );
    write_call!(
        "workbench_task_detail_draft_update_v1",
        serde_json::json!({"draftId":detail_draft,"taskId":task_id,"expectedDraftVersion":1,"baseVersion":0,"payload":detail})
    );
    write_call!(
        "workbench_task_detail_draft_rebase_v1",
        serde_json::json!({"draftId":detail_draft,"expectedDraftVersion":2,"newBaseVersion":0})
    );
    write_call!(
        "workbench_task_detail_save_v1",
        serde_json::json!({"draftId":detail_draft,"expectedDraftVersion":3,"taskId":task_id,"baseVersion":0,"payload":detail})
    );
    write_call!(
        "workbench_task_detail_draft_create_v1",
        serde_json::json!({"draftId":discarded_detail_draft,"taskId":task_id,"expectedDraftVersion":null,"baseVersion":1,"payload":detail})
    );
    write_call!(
        "workbench_task_detail_draft_discard_v1",
        serde_json::json!({"draftId":discarded_detail_draft,"expectedDraftVersion":1})
    );
    write_call!(
        "workbench_task_status_set_v2",
        serde_json::json!({"taskId":task_id,"version":2,"status":"in_progress"})
    );
    write_call!(
        "workbench_task_status_set_v2",
        serde_json::json!({"taskId":task_id,"version":3,"status":"todo"})
    );
    write_call!(
        "workbench_task_complete_v2",
        serde_json::json!({"taskId":task_id,"version":4})
    );
    write_call!(
        "workbench_task_archive_v2",
        serde_json::json!({"taskId":task_id,"version":5})
    );

    write_call!(
        "workbench_knowledge_draft_create_v1",
        serde_json::json!({"draftId":knowledge_draft,"cardId":card_id,"expectedDraftVersion":null,"baseVersion":0,"payload":knowledge})
    );
    write_call!(
        "workbench_knowledge_draft_update_v1",
        serde_json::json!({"draftId":knowledge_draft,"cardId":card_id,"expectedDraftVersion":1,"baseVersion":0,"payload":knowledge})
    );
    write_call!(
        "workbench_knowledge_draft_rebase_v1",
        serde_json::json!({"draftId":knowledge_draft,"expectedDraftVersion":2,"newBaseVersion":0})
    );
    write_call!(
        "workbench_knowledge_create_v1",
        serde_json::json!({"draftId":knowledge_draft,"expectedDraftVersion":3,"cardId":card_id,"baseVersion":0,"payload":knowledge})
    );
    write_call!(
        "workbench_knowledge_draft_create_v1",
        serde_json::json!({"draftId":update_knowledge_draft,"cardId":card_id,"expectedDraftVersion":null,"baseVersion":1,"payload":knowledge})
    );
    write_call!(
        "workbench_knowledge_draft_update_v1",
        serde_json::json!({"draftId":update_knowledge_draft,"cardId":card_id,"expectedDraftVersion":1,"baseVersion":1,"payload":knowledge})
    );
    write_call!(
        "workbench_knowledge_update_v1",
        serde_json::json!({"draftId":update_knowledge_draft,"expectedDraftVersion":2,"cardId":card_id,"baseVersion":1,"payload":knowledge})
    );
    write_call!(
        "workbench_knowledge_draft_create_v1",
        serde_json::json!({"draftId":discarded_knowledge_draft,"cardId":card_id,"expectedDraftVersion":null,"baseVersion":2,"payload":knowledge})
    );
    write_call!(
        "workbench_knowledge_draft_discard_v1",
        serde_json::json!({"draftId":discarded_knowledge_draft,"expectedDraftVersion":1})
    );
    write_call!(
        "workbench_knowledge_archive_v1",
        serde_json::json!({"cardId":card_id,"version":2})
    );
    write_call!(
        "workbench_knowledge_restore_v1",
        serde_json::json!({"cardId":card_id,"version":3})
    );

    control.settle_operation(
        &operation_ids[0],
        "result_unknown",
        None,
        Some(1),
        None,
        None,
    )?;
    for operation_id in &operation_ids {
        let response = client
            .call_tool(
                CallToolRequestParams::new("workbench_operation_get_v1").with_arguments(
                    serde_json::json!({"operationId":operation_id})
                        .as_object()
                        .unwrap()
                        .clone(),
                ),
            )
            .await?;
        assert_ne!(response.is_error, Some(true));
        let text = response.content[0].as_text().unwrap().text.clone();
        let value: serde_json::Value = serde_json::from_str(&text)?;
        assert_eq!(value["result"]["status"], "committed");
        assert_eq!(value["result"]["currentGeneration"], generation);
        assert!(value["result"]["targetId"].is_string());
        assert!(value["result"]["impactSummary"]["affectedCount"].is_number());
        assert!(value["result"].get("replayDisposition").is_some());
        tokio::time::sleep(Duration::from_millis(65)).await;
    }
    let events = client
        .call_tool(
            CallToolRequestParams::new("workbench_control_events_poll_v2").with_arguments(
                serde_json::json!({"cursor":event_cursor,"limit":100})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
        )
        .await?;
    assert_ne!(events.is_error, Some(true));
    let events: serde_json::Value =
        serde_json::from_str(&events.content[0].as_text().unwrap().text)?;
    assert_eq!(events["result"]["status"], "ok");
    assert_eq!(events["result"]["events"].as_array().unwrap().len(), 23);
    let first_event = &events["result"]["events"][0];
    assert_eq!(first_event["status"], "committed");
    assert!(first_event.get("beforeVersion").is_some());
    assert!(first_event.get("afterVersion").is_some());
    assert_eq!(first_event["impactSummary"]["affectedCount"], 1);

    let audit = client
        .call_tool(
            CallToolRequestParams::new("workbench_control_audit_query_v1")
                .with_arguments(serde_json::json!({"limit":50}).as_object().unwrap().clone()),
        )
        .await?;
    let audit: serde_json::Value = serde_json::from_str(&audit.content[0].as_text().unwrap().text)?;
    let operation_audit = audit["result"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["operationId"].is_string())
        .unwrap();
    assert!(operation_audit["actorId"].is_string());
    assert!(operation_audit["scopeSnapshot"].is_array());
    assert!(operation_audit["targetId"].is_string());
    assert!(operation_audit.get("beforeVersion").is_some());
    assert!(operation_audit.get("afterVersion").is_some());
    assert!(operation_audit["impactSummary"]["affectedCount"].is_number());

    let capabilities = client
        .call_tool(CallToolRequestParams::new(
            "workbench_control_capabilities_list_v1",
        ))
        .await?;
    let capabilities: serde_json::Value =
        serde_json::from_str(&capabilities.content[0].as_text().unwrap().text)?;
    let operation_catalog = capabilities["result"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["toolName"] == "workbench_operation_get_v1")
        .unwrap();
    let required = operation_catalog["resultSchema"]["properties"]["result"]["required"]
        .as_array()
        .unwrap();
    assert!(required.iter().any(|field| field == "currentGeneration"));
    assert!(required.iter().any(|field| field == "impactSummary"));

    for (reason, mutate) in [
        ("credential_changed", 0_u8),
        ("scope_changed", 1_u8),
        ("store_generation_changed", 2_u8),
    ] {
        let mut stale = control.decode_event_cursor(&event_cursor)?;
        match mutate {
            0 => stale.credential_id = cursor_alternate.credential_id.clone(),
            1 => stale.scope_snapshot.push("admin".into()),
            _ => stale.store_generation = uuid::Uuid::new_v4().to_string(),
        }
        let stale = control.encode_event_cursor(&stale)?;
        let response = client
            .call_tool(
                CallToolRequestParams::new("workbench_control_events_poll_v2").with_arguments(
                    serde_json::json!({"cursor":stale,"limit":100})
                        .as_object()
                        .unwrap()
                        .clone(),
                ),
            )
            .await?;
        let response: serde_json::Value =
            serde_json::from_str(&response.content[0].as_text().unwrap().text)?;
        assert_eq!(response["result"]["status"], "resync_required");
        assert_eq!(response["result"]["reason"], reason);
    }

    tokio::time::sleep(Duration::from_millis(1_050)).await;
    control.issue_credential("policy resync probe", &[Scope::Read], 1)?;
    let resync = client
        .call_tool(
            CallToolRequestParams::new("workbench_control_events_poll_v2").with_arguments(
                serde_json::json!({"cursor":event_cursor,"limit":100})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
        )
        .await?;
    assert_ne!(
        resync.is_error,
        Some(true),
        "policy resync failed: {resync:?}"
    );
    let resync: serde_json::Value =
        serde_json::from_str(&resync.content[0].as_text().unwrap().text)?;
    assert_eq!(resync["result"]["status"], "resync_required");
    assert_eq!(resync["result"]["resyncRequired"], true);
    assert_eq!(resync["result"]["reason"], "policy_changed");
    client.cancel().await?;
    assert_eq!(operation_ids.len(), 23);
    assert_eq!(control.events_poll(0, 100)?.len(), 23);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn official_client_calls_classification_read_and_business_tools(
) -> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let control = ControlStore::open_test_root(root.path())?;
    let issued = control.issue_credential(
        "classification protocol probe",
        &[Scope::Read, Scope::Business, Scope::Destructive],
        1,
    )?;
    let transport = TokioChildProcess::new(
        tokio::process::Command::new(env!("CARGO_BIN_EXE_jisi")).configure(|cmd| {
            cmd.arg("--mcp-stdio")
                .arg("--mcp-test-root")
                .arg(root.path())
                .env("JISI_WORKBENCH_MCP_TOKEN", &issued.token);
        }),
    )?;
    let client = ().serve(transport).await?;
    assert_eq!(client.list_all_tools().await?.len(), 99);
    let initial = client
        .call_tool(CallToolRequestParams::new(
            "workbench_classification_management_get_v1",
        ))
        .await?;
    assert_ne!(initial.is_error, Some(true));
    let initial: serde_json::Value =
        serde_json::from_str(&initial.content[0].as_text().unwrap().text)?;
    let result = &initial["result"];
    let generation = result["storeGeneration"].as_str().unwrap().to_owned();
    let work_area = result["areas"][0]["id"].as_str().unwrap().to_owned();
    let life_area = result["areas"][1]["id"].as_str().unwrap().to_owned();
    let project_source = uuid::Uuid::new_v4().to_string();
    let project_target = uuid::Uuid::new_v4().to_string();
    let area_source = uuid::Uuid::new_v4().to_string();
    let type_source = uuid::Uuid::new_v4().to_string();
    let mut operation_ids = Vec::new();
    macro_rules! write_call {
        ($name:literal, $payload:expr) => {{
            let operation_id = uuid::Uuid::new_v4().to_string();
            let mut payload = $payload;
            payload["context"] = serde_json::json!({"operationId":operation_id,"storeGeneration":generation});
            let response = client.call_tool(CallToolRequestParams::new($name).with_arguments(payload.as_object().unwrap().clone())).await?;
            assert_ne!(response.is_error, Some(true), "{} failed: {:?}", $name, response);
            operation_ids.push(operation_id);
            tokio::time::sleep(Duration::from_millis(65)).await;
        }};
    }

    write_call!(
        "workbench_project_create_v1",
        serde_json::json!({"projectId":project_source,"name":"MCP source","position":0,"collectionVersion":1})
    );
    let create_recovery = client
        .call_tool(
            CallToolRequestParams::new("workbench_reference_create_operation_reconcile_v1")
                .with_arguments(
                    serde_json::json!({"storeGeneration":generation,"operationId":operation_ids[0],"kind":"project","id":project_source,"name":"MCP source","position":0,"collectionVersion":1})
                        .as_object()
                        .unwrap()
                        .clone(),
                ),
        )
        .await?;
    assert_ne!(create_recovery.is_error, Some(true));
    let create_recovery: serde_json::Value =
        serde_json::from_str(&create_recovery.content[0].as_text().unwrap().text)?;
    assert_eq!(create_recovery["result"]["status"], "committed");
    assert!(create_recovery["result"]["snapshot"]["projects"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["id"] == project_source));
    tokio::time::sleep(Duration::from_millis(65)).await;
    write_call!(
        "workbench_project_create_v1",
        serde_json::json!({"projectId":project_target,"name":"MCP target","position":1,"collectionVersion":2})
    );
    write_call!(
        "workbench_project_rename_v1",
        serde_json::json!({"projectId":project_source,"name":"MCP source renamed","version":1})
    );
    write_call!(
        "workbench_project_reorder_v1",
        serde_json::json!({"projectIds":[project_target,project_source],"collectionVersion":3})
    );
    write_call!(
        "workbench_project_archive_v1",
        serde_json::json!({"projectId":project_source,"version":3,"collectionVersion":4})
    );
    write_call!(
        "workbench_project_restore_v1",
        serde_json::json!({"projectId":project_source,"version":4,"collectionVersion":5})
    );
    write_call!(
        "workbench_project_retire_v1",
        serde_json::json!({"sourceId":project_source,"targetId":project_target,"sourceVersion":5,"targetVersion":2,"collectionVersion":6})
    );

    write_call!(
        "workbench_category_create_v1",
        serde_json::json!({"kind":"area","categoryId":area_source,"name":"MCP area","position":2,"collectionVersion":1})
    );
    write_call!(
        "workbench_category_rename_v1",
        serde_json::json!({"kind":"area","categoryId":area_source,"name":"MCP area renamed","version":1})
    );
    write_call!(
        "workbench_category_reorder_v1",
        serde_json::json!({"kind":"area","categoryIds":[area_source,work_area,life_area],"collectionVersion":2})
    );
    write_call!(
        "workbench_category_merge_v1",
        serde_json::json!({"kind":"area","sourceId":area_source,"targetId":work_area,"sourceVersion":3,"targetVersion":2,"collectionVersion":3})
    );
    write_call!(
        "workbench_category_create_v1",
        serde_json::json!({"kind":"task_type","categoryId":type_source,"name":"MCP type","position":6,"collectionVersion":1})
    );
    write_call!(
        "workbench_category_retire_v1",
        serde_json::json!({"kind":"task_type","sourceId":type_source,"sourceVersion":1,"collectionVersion":2})
    );

    let final_snapshot = client
        .call_tool(CallToolRequestParams::new(
            "workbench_classification_management_get_v1",
        ))
        .await?;
    let final_snapshot: serde_json::Value =
        serde_json::from_str(&final_snapshot.content[0].as_text().unwrap().text)?;
    assert!(final_snapshot["result"]["projects"]
        .as_array()
        .unwrap()
        .iter()
        .all(|item| item["id"] != project_source));
    assert!(final_snapshot["result"]["areas"]
        .as_array()
        .unwrap()
        .iter()
        .all(|item| item["id"] != area_source));
    assert!(final_snapshot["result"]["taskTypes"]
        .as_array()
        .unwrap()
        .iter()
        .all(|item| item["id"] != type_source));
    assert_eq!(operation_ids.len(), 13);
    assert_eq!(control.events_poll(0, 100)?.len(), 13);
    client.cancel().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn independent_stdio_processes_enforce_one_business_cas_winner(
) -> Result<(), Box<dyn std::error::Error>> {
    struct Evidence {
        root: Option<tempfile::TempDir>,
        canonical: std::path::PathBuf,
        success: bool,
    }
    impl Evidence {
        fn path(&self) -> &std::path::Path {
            &self.canonical
        }
    }
    impl Drop for Evidence {
        fn drop(&mut self) {
            if !self.success {
                let path = self.root.take().unwrap().keep();
                eprintln!("CAS failed synthetic root retained: {}", path.display());
            }
        }
    }
    let temporary = tempfile::tempdir()?;
    let canonical = temporary.path().canonicalize()?;
    let mut root = Evidence {
        root: Some(temporary),
        canonical,
        success: false,
    };
    std::fs::write(
        root.path().join(".restore-3c1-fixture"),
        b"isolated-synthetic-3c1",
    )?;
    let control = ControlStore::open_test_root(root.path())?;
    drop(StoreBootstrap::open_for_mcp_test(root.path())?);
    let left_credential =
        control.issue_credential("left CAS probe", &[Scope::Read, Scope::Business], 1)?;
    let right_credential =
        control.issue_credential("right CAS probe", &[Scope::Read, Scope::Business], 1)?;
    let binary = env!("CARGO_BIN_EXE_jisi");
    let left_transport =
        TokioChildProcess::builder(tokio::process::Command::new(binary).configure(|cmd| {
            cmd.arg("--mcp-stdio")
                .arg("--mcp-test-root")
                .arg(root.path())
                .env("JISI_WORKBENCH_MCP_TOKEN", &left_credential.token);
        }))
        .stderr(std::fs::File::create(root.path().join("left-stderr.log"))?)
        .spawn()?
        .0;
    let right_transport =
        TokioChildProcess::builder(tokio::process::Command::new(binary).configure(|cmd| {
            cmd.arg("--mcp-stdio")
                .arg("--mcp-test-root")
                .arg(root.path())
                .env("JISI_WORKBENCH_MCP_TOKEN", &right_credential.token);
        }))
        .stderr(std::fs::File::create(root.path().join("right-stderr.log"))?)
        .spawn()?
        .0;
    std::fs::write(
        root.path().join("children.json"),
        serde_json::to_vec(
            &serde_json::json!({"left":left_transport.id(),"right":right_transport.id()}),
        )?,
    )?;
    let left = ().serve(left_transport).await?;
    let right = ().serve(right_transport).await?;
    let bootstrap = left
        .call_tool(CallToolRequestParams::new("workbench_bootstrap_v2"))
        .await?;
    let text = bootstrap.content[0].as_text().unwrap().text.clone();
    let value: serde_json::Value = serde_json::from_str(&text)?;
    let generation = value["result"]["storeGeneration"]
        .as_str()
        .unwrap()
        .to_owned();
    let task_id = uuid::Uuid::new_v4().to_string();
    let create_operation = uuid::Uuid::new_v4().to_string();
    let create = serde_json::json!({"context":{"operationId":create_operation,"storeGeneration":generation},"taskId":task_id,"title":"cross process CAS","priority":"normal","timePlan":{"kind":"unscheduled","date":null},"nextAction":null,"projectId":null,"areaId":null,"taskTypeId":null});
    let created = left
        .call_tool(
            CallToolRequestParams::new("workbench_task_create_v2")
                .with_arguments(create.as_object().unwrap().clone()),
        )
        .await?;
    assert_ne!(created.is_error, Some(true));

    let left_operation = uuid::Uuid::new_v4().to_string();
    let right_operation = uuid::Uuid::new_v4().to_string();
    let update = |operation_id: &str, title: &str| {
        serde_json::json!({"context":{"operationId":operation_id,"storeGeneration":generation},"version":1,"taskId":task_id,"title":title,"priority":"normal","timePlan":{"kind":"dated","date":"2026-09-01"},"nextAction":null,"projectId":null,"areaId":null,"taskTypeId":null}).as_object().unwrap().clone()
    };
    let left_call = left.call_tool(
        CallToolRequestParams::new("workbench_task_update_v2")
            .with_arguments(update(&left_operation, "left winner candidate")),
    );
    let right_call = right.call_tool(
        CallToolRequestParams::new("workbench_task_update_v2")
            .with_arguments(update(&right_operation, "right winner candidate")),
    );
    let (left_result, right_result) = tokio::join!(left_call, right_call);
    let left_result = left_result?;
    let right_result = right_result?;
    assert_ne!(
        left_result.is_error == Some(true),
        right_result.is_error == Some(true),
        "exactly one cross-process CAS update must fail"
    );
    left.cancel().await?;
    right.cancel().await?;
    let statuses = [left_operation, right_operation]
        .iter()
        .map(|id| control.operation_get(id).unwrap().unwrap().status)
        .collect::<Vec<_>>();
    assert_eq!(
        statuses
            .iter()
            .filter(|status| *status == "committed")
            .count(),
        1
    );
    assert_eq!(
        statuses
            .iter()
            .filter(|status| *status == "explicit_failed")
            .count(),
        1
    );
    root.success = true;
    Ok(())
}

#[tokio::test]
async fn official_stdio_rate_limit_returns_machine_readable_retry_after(
) -> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let control = ControlStore::open_test_root(root.path())?;
    drop(StoreBootstrap::open_for_mcp_test(root.path())?);
    let blocker = control.issue_credential("lease blocker", &[Scope::Read], 1)?;
    let client_credential = control.issue_credential("rate probe", &[Scope::Read], 1)?;
    let mut blocker_token = blocker.token;
    let blocker_auth = control.authenticate_token(&mut blocker_token)?;
    let mut leases = Vec::new();
    for index in 0..4 {
        leases.push(control.begin_call(
            &blocker_auth,
            &format!("synthetic.inflight.{index}"),
            &[Scope::Read],
        )?);
    }
    let transport = TokioChildProcess::new(
        tokio::process::Command::new(env!("CARGO_BIN_EXE_jisi")).configure(|cmd| {
            cmd.arg("--mcp-stdio")
                .arg("--mcp-test-root")
                .arg(root.path())
                .env("JISI_WORKBENCH_MCP_TOKEN", &client_credential.token);
        }),
    )?;
    let client = ().serve(transport).await?;
    let response = client
        .call_tool(CallToolRequestParams::new(
            "workbench_control_status_get_v1",
        ))
        .await?;
    assert_eq!(response.is_error, Some(true));
    let error: serde_json::Value =
        serde_json::from_str(&response.content[0].as_text().unwrap().text)?;
    assert_eq!(error["code"], "rate_limited");
    assert!(error["retry_after_ms"].as_i64().unwrap() > 0);
    client.cancel().await?;
    drop(leases);
    Ok(())
}

#[tokio::test]
async fn official_client_calls_all_quick_capture_and_idea_capabilities(
) -> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let control = ControlStore::open_test_root(root.path())?;
    let issued = control.issue_credential(
        "v5 protocol probe",
        &[Scope::Read, Scope::Business, Scope::Destructive],
        1,
    )?;
    let transport = TokioChildProcess::new(
        tokio::process::Command::new(env!("CARGO_BIN_EXE_jisi")).configure(|cmd| {
            cmd.arg("--mcp-stdio")
                .arg("--mcp-test-root")
                .arg(root.path())
                .env("JISI_WORKBENCH_MCP_TOKEN", &issued.token);
        }),
    )?;
    let client = ().serve(transport).await?;
    let bootstrap = client
        .call_tool(CallToolRequestParams::new("workbench_bootstrap_v2"))
        .await?;
    let outer: serde_json::Value =
        serde_json::from_str(&bootstrap.content[0].as_text().unwrap().text)?;
    let generation = outer["result"]["storeGeneration"]
        .as_str()
        .unwrap()
        .to_owned();
    tokio::time::sleep(Duration::from_millis(65)).await;
    macro_rules! write {($name:expr,$payload:expr)=>{{let mut payload=$payload;payload["context"]=serde_json::json!({"operationId":uuid::Uuid::new_v4().to_string(),"storeGeneration":generation});let response=client.call_tool(CallToolRequestParams::new($name).with_arguments(payload.as_object().unwrap().clone())).await?;assert_ne!(response.is_error,Some(true),"{}: {:?}",$name,response);tokio::time::sleep(Duration::from_millis(65)).await;response}}}
    macro_rules! read {
        ($name:expr,$payload:expr) => {{
            let response = client
                .call_tool(
                    CallToolRequestParams::new($name)
                        .with_arguments($payload.as_object().unwrap().clone()),
                )
                .await?;
            assert_ne!(response.is_error, Some(true), "{}: {:?}", $name, response);
            tokio::time::sleep(Duration::from_millis(65)).await;
            response
        }};
    }
    read!("workbench_capture_draft_get_v1", serde_json::json!({}));
    let capture = uuid::Uuid::new_v4().to_string();
    write!(
        "workbench_capture_draft_create_v1",
        serde_json::json!({"captureId":capture,"expectedVersion":null,"captureType":"task","text":"MCP durable capture"})
    );
    write!(
        "workbench_capture_draft_update_v1",
        serde_json::json!({"captureId":capture,"expectedVersion":1,"captureType":"idea","text":"MCP captured idea"})
    );
    let pending_operation = uuid::Uuid::new_v4().to_string();
    let business = rusqlite::Connection::open(root.path().join("data/workbench.sqlite3"))?;
    let pending_hash: String = business.query_row(
        "SELECT payload_hash FROM capture_drafts WHERE capture_id=?1",
        [&capture],
        |row| row.get(0),
    )?;
    business.execute(
        "UPDATE capture_drafts SET save_state='pending',pending_operation_id=?1,pending_type='idea',pending_text='MCP captured idea',pending_hash=?2 WHERE capture_id=?3",
        rusqlite::params![pending_operation, pending_hash, capture],
    )?;
    let pending = read!(
        "workbench_capture_pending_get_v1",
        serde_json::json!({"storeGeneration":generation,"captureId":capture,"operationId":pending_operation})
    );
    let pending = tool_json(&pending)?;
    assert_eq!(pending["result"]["captureId"], capture);
    assert_eq!(pending["result"]["operationId"], pending_operation);
    assert_eq!(pending["result"]["captureType"], "idea");
    assert_eq!(pending["result"]["text"], "MCP captured idea");
    assert_eq!(pending["result"]["payloadHash"], pending_hash);
    assert_eq!(pending["result"]["currentDraftVersion"], 2);
    business.execute(
        "UPDATE capture_drafts SET save_state='editing',pending_operation_id=NULL,pending_type=NULL,pending_text=NULL,pending_hash=NULL WHERE capture_id=?1",
        [&capture],
    )?;
    let captured_target = uuid::Uuid::new_v4().to_string();
    write!(
        "workbench_capture_commit_v1",
        serde_json::json!({"captureId":capture,"version":2,"captureType":"idea","text":"MCP captured idea","targetId":captured_target,"nextCaptureId":uuid::Uuid::new_v4().to_string()})
    );
    read!(
        "workbench_ideas_list_v1",
        serde_json::json!({"status":null,"query":null,"includeArchived":true})
    );
    read!(
        "workbench_ideas_search_v1",
        serde_json::json!({"status":null,"query":"captured","includeArchived":true})
    );
    read!(
        "workbench_idea_get_v1",
        serde_json::json!({"ideaId":captured_target})
    );
    read!(
        "workbench_capture_shortcut_state_get_v1",
        serde_json::json!({})
    );
    let discard = uuid::Uuid::new_v4().to_string();
    write!(
        "workbench_capture_draft_create_v1",
        serde_json::json!({"captureId":discard,"expectedVersion":null,"captureType":"task","text":"discard me"})
    );
    write!(
        "workbench_capture_draft_discard_v1",
        serde_json::json!({"captureId":discard,"expectedVersion":1,"captureType":"task","text":"discard me"})
    );
    let lifecycle = uuid::Uuid::new_v4().to_string();
    write!(
        "workbench_idea_create_v1",
        serde_json::json!({"ideaId":lifecycle,"version":null,"title":"lifecycle","notes":"one","tags":["mcp"]})
    );
    write!(
        "workbench_idea_update_v1",
        serde_json::json!({"ideaId":lifecycle,"version":1,"title":"lifecycle edited","notes":"two","tags":["mcp","v5"]})
    );
    write!(
        "workbench_idea_status_set_v1",
        serde_json::json!({"ideaId":lifecycle,"version":2,"status":"processed"})
    );
    write!(
        "workbench_idea_archive_v1",
        serde_json::json!({"ideaId":lifecycle,"version":3,"status":"archived"})
    );
    write!(
        "workbench_idea_restore_v1",
        serde_json::json!({"ideaId":lifecycle,"version":4,"status":"processed"})
    );
    write!(
        "workbench_idea_convert_task_v1",
        serde_json::json!({"ideaId":lifecycle,"ideaVersion":5,"conversionId":uuid::Uuid::new_v4().to_string(),"targetType":"task","targetId":uuid::Uuid::new_v4().to_string(),"title":"converted task","body":"","tags":[]})
    );
    write!(
        "workbench_idea_trash_v1",
        serde_json::json!({"ideaId":lifecycle,"version":6})
    );
    let trashed = read!(
        "workbench_idea_trash_list_v1",
        serde_json::json!({"query":"lifecycle"})
    );
    let trashed_outer: serde_json::Value =
        serde_json::from_str(&trashed.content[0].as_text().unwrap().text)?;
    let trashed_ideas = trashed_outer["result"]["ideas"].as_array().unwrap();
    assert_eq!(trashed_ideas.len(), 1);
    assert_eq!(trashed_ideas[0]["id"], lifecycle);
    assert!(trashed_ideas[0]["trashedAt"].is_string());
    assert_eq!(trashed_ideas[0]["conversion"]["targetType"], "task");
    write!(
        "workbench_idea_trash_restore_v1",
        serde_json::json!({"ideaId":lifecycle,"version":7})
    );
    let restored = read!(
        "workbench_idea_get_v1",
        serde_json::json!({"ideaId":lifecycle})
    );
    let restored_outer: serde_json::Value =
        serde_json::from_str(&restored.content[0].as_text().unwrap().text)?;
    assert_eq!(restored_outer["result"]["id"], lifecycle);
    assert!(restored_outer["result"]["trashedAt"].is_null());
    let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
    png.extend_from_slice(&320_u32.to_be_bytes());
    png.extend_from_slice(&180_u32.to_be_bytes());
    png.extend_from_slice(b"mcp-image");
    let uploaded = write!(
        "workbench_idea_image_upload_v1",
        serde_json::json!({"schemaVersion":1,"mimeType":"image/png","dataBase64":BASE64.encode(&png),"width":320,"height":180})
    );
    let uploaded: serde_json::Value =
        serde_json::from_str(&uploaded.content[0].as_text().unwrap().text)?;
    let descriptor = uploaded["result"]["businessResult"].clone();
    let image_idea = uuid::Uuid::new_v4().to_string();
    write!(
        "workbench_idea_create_with_image_v1",
        serde_json::json!({"ideaId":image_idea,"attachmentId":uuid::Uuid::new_v4().to_string(),"title":"MCP screenshot idea","notes":"","tags":["image"],"image":descriptor})
    );
    let image_read = read!(
        "workbench_idea_image_read_v1",
        serde_json::json!({"ideaId":image_idea})
    );
    let image_read: serde_json::Value =
        serde_json::from_str(&image_read.content[0].as_text().unwrap().text)?;
    assert_eq!(image_read["result"]["dataBase64"], BASE64.encode(&png));
    write!(
        "workbench_idea_image_set_v1",
        serde_json::json!({"ideaId":image_idea,"version":1,"attachmentId":null,"image":null})
    );
    for (tool, target, body) in [
        ("workbench_idea_convert_project_v1", "project", ""),
        (
            "workbench_idea_convert_knowledge_v1",
            "knowledge",
            "knowledge body",
        ),
    ] {
        let idea = uuid::Uuid::new_v4().to_string();
        write!(
            "workbench_idea_create_v1",
            serde_json::json!({"ideaId":idea,"version":null,"title":format!("{target} source"),"notes":"","tags":[]})
        );
        write!(
            tool,
            serde_json::json!({"ideaId":idea,"ideaVersion":1,"conversionId":uuid::Uuid::new_v4().to_string(),"targetType":target,"targetId":uuid::Uuid::new_v4().to_string(),"title":format!("converted {target}"),"body":body,"tags":["mcp"]})
        );
    }
    let shortcut=client.call_tool(CallToolRequestParams::new("workbench_capture_shortcut_update_v1").with_arguments(serde_json::json!({"context":{"operationId":uuid::Uuid::new_v4().to_string(),"storeGeneration":generation},"version":1,"enabled":true,"accelerator":"Command+Shift+KeyI"}).as_object().unwrap().clone())).await?;
    assert_eq!(shortcut.is_error, Some(true));
    assert!(shortcut.content[0]
        .as_text()
        .unwrap()
        .text
        .contains("shortcut_runtime_unavailable"));
    client.cancel().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn official_client_creates_gets_and_reassembles_managed_export(
) -> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let mut seeded = StoreBootstrap::open_for_mcp_test(root.path())?;
    seeded
        .seed_portable_export_probe_v1(&uuid::Uuid::new_v4().to_string(), &"x".repeat(600_000))?;
    let generation = seeded.store_generation()?;
    drop(seeded);
    let control = ControlStore::open_test_root(root.path())?;
    let issued =
        control.issue_credential("managed export probe", &[Scope::Read, Scope::Business], 1)?;
    let transport = TokioChildProcess::new(
        tokio::process::Command::new(env!("CARGO_BIN_EXE_jisi")).configure(|cmd| {
            cmd.arg("--mcp-stdio")
                .arg("--mcp-test-root")
                .arg(root.path())
                .env("JISI_WORKBENCH_MCP_TOKEN", &issued.token);
        }),
    )?;
    let client = ().serve(transport).await?;
    let mut export_ids = Vec::new();
    for (format, file_key, file_count) in [
        ("json", "export.json", 1),
        ("csv", "knowledge_cards.csv", 14),
        ("markdown", "export.md", 1),
    ] {
        let args = serde_json::json!({"schemaVersion":1,"format":format,"storeGeneration":generation,"operationId":uuid::Uuid::new_v4().to_string()});
        let created = client
            .call_tool(
                CallToolRequestParams::new("workbench_export_create_v1")
                    .with_arguments(args.as_object().unwrap().clone()),
            )
            .await?;
        assert_ne!(created.is_error, Some(true), "{format}: {created:?}");
        let created: serde_json::Value =
            serde_json::from_str(&created.content[0].as_text().unwrap().text)?;
        assert_eq!(
            created["result"]["files"].as_array().unwrap().len(),
            file_count
        );
        let export_id = created["result"]["exportId"].as_str().unwrap().to_owned();
        let got = client
            .call_tool(
                CallToolRequestParams::new("workbench_export_get_v1").with_arguments(
                    serde_json::json!({"schemaVersion":1,"exportId":export_id})
                        .as_object()
                        .unwrap()
                        .clone(),
                ),
            )
            .await?;
        assert_ne!(got.is_error, Some(true), "{got:?}");
        let got: serde_json::Value = serde_json::from_str(&got.content[0].as_text().unwrap().text)?;
        let descriptor = got["result"]["files"]
            .as_array()
            .unwrap()
            .iter()
            .find(|value| value["name"] == file_key)
            .unwrap();
        let expected_file_digest = descriptor["sha256"].as_str().unwrap();
        let mut cursor = 0_u64;
        let mut payload = Vec::new();
        let mut chunks = 0;
        loop {
            let part = client.call_tool(CallToolRequestParams::new("workbench_export_file_read_v1").with_arguments(serde_json::json!({"schemaVersion":1,"exportId":export_id,"fileKey":file_key,"cursor":cursor,"limit":256 * 1024}).as_object().unwrap().clone())).await?;
            assert_ne!(part.is_error, Some(true), "{part:?}");
            let part: serde_json::Value =
                serde_json::from_str(&part.content[0].as_text().unwrap().text)?;
            payload.extend(BASE64.decode(part["result"]["dataBase64"].as_str().unwrap())?);
            chunks += 1;
            if part["result"]["eof"] == true {
                assert!(part["result"]["nextCursor"].is_null());
                break;
            }
            cursor = part["result"]["nextCursor"].as_u64().unwrap();
        }
        assert!(chunks >= 2, "{format} did not exercise multi-chunk rmcp");
        assert_eq!(
            format!("{:x}", Sha256::digest(&payload)),
            expected_file_digest
        );
        export_ids.push(export_id);
    }
    client.cancel().await?;
    let rejection_credential =
        control.issue_credential("managed export rejection probe", &[Scope::Read], 1)?;
    let rejection_transport = TokioChildProcess::new(
        tokio::process::Command::new(env!("CARGO_BIN_EXE_jisi")).configure(|cmd| {
            cmd.arg("--mcp-stdio")
                .arg("--mcp-test-root")
                .arg(root.path())
                .env("JISI_WORKBENCH_MCP_TOKEN", &rejection_credential.token);
        }),
    )?;
    let client = ().serve(rejection_transport).await?;
    for file_key in [
        "../export.json",
        "x/export.json",
        "x\\export.json",
        "bad\0key",
        "manifest.json",
    ] {
        let rejected = client.call_tool(CallToolRequestParams::new("workbench_export_file_read_v1").with_arguments(serde_json::json!({"schemaVersion":1,"exportId":export_ids[0],"fileKey":file_key,"cursor":0,"limit":1}).as_object().unwrap().clone())).await?;
        assert_eq!(rejected.is_error, Some(true));
    }
    let missing = client
        .call_tool(
            CallToolRequestParams::new("workbench_export_get_v1").with_arguments(
                serde_json::json!({"schemaVersion":1,"exportId":uuid::Uuid::new_v4().to_string()})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
        )
        .await?;
    let missing: serde_json::Value =
        serde_json::from_str(&missing.content[0].as_text().unwrap().text)?;
    assert_eq!(missing["result"]["status"], "missing");
    client.cancel().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn official_client_export_scope_conflict_corrupt_and_unknown_parity(
) -> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let service = StoreBootstrap::open_for_mcp_test(root.path())?;
    let generation = service.store_generation()?;
    drop(service);
    let control = ControlStore::open_test_root(root.path())?;

    let read_only = control.issue_credential("export read only", &[Scope::Read], 1)?;
    let transport = TokioChildProcess::new(
        tokio::process::Command::new(env!("CARGO_BIN_EXE_jisi")).configure(|cmd| {
            cmd.arg("--mcp-stdio")
                .arg("--mcp-test-root")
                .arg(root.path())
                .env("JISI_WORKBENCH_MCP_TOKEN", &read_only.token);
        }),
    )?;
    let client = ().serve(transport).await?;
    let denied = client.call_tool(CallToolRequestParams::new("workbench_export_create_v1").with_arguments(serde_json::json!({"schemaVersion":1,"format":"json","storeGeneration":generation,"operationId":uuid::Uuid::new_v4().to_string()}).as_object().unwrap().clone())).await?;
    assert_eq!(denied.is_error, Some(true));
    assert!(denied.content[0]
        .as_text()
        .unwrap()
        .text
        .contains("scope_denied"));
    client.cancel().await?;

    let writer = control.issue_credential("export conflict", &[Scope::Read, Scope::Business], 1)?;
    let transport = TokioChildProcess::new(
        tokio::process::Command::new(env!("CARGO_BIN_EXE_jisi")).configure(|cmd| {
            cmd.arg("--mcp-stdio")
                .arg("--mcp-test-root")
                .arg(root.path())
                .env("JISI_WORKBENCH_MCP_TOKEN", &writer.token);
        }),
    )?;
    let client = ().serve(transport).await?;
    let operation_id = uuid::Uuid::new_v4().to_string();
    let created = client.call_tool(CallToolRequestParams::new("workbench_export_create_v1").with_arguments(serde_json::json!({"schemaVersion":1,"format":"json","storeGeneration":generation,"operationId":operation_id}).as_object().unwrap().clone())).await?;
    let created: serde_json::Value =
        serde_json::from_str(&created.content[0].as_text().unwrap().text)?;
    let export_id = created["result"]["exportId"].as_str().unwrap().to_owned();
    let bytes = created["result"]["files"][0]["bytes"].as_u64().unwrap();
    let conflict = client.call_tool(CallToolRequestParams::new("workbench_export_create_v1").with_arguments(serde_json::json!({"schemaVersion":1,"format":"markdown","storeGeneration":generation,"operationId":operation_id}).as_object().unwrap().clone())).await?;
    assert_eq!(conflict.is_error, Some(true));
    assert!(conflict.content[0]
        .as_text()
        .unwrap()
        .text
        .contains("operation_conflict"));
    let beyond = client.call_tool(CallToolRequestParams::new("workbench_export_file_read_v1").with_arguments(serde_json::json!({"schemaVersion":1,"exportId":export_id,"fileKey":"export.json","cursor":bytes+1,"limit":1}).as_object().unwrap().clone())).await?;
    assert_eq!(beyond.is_error, Some(true));
    client.cancel().await?;

    std::fs::write(
        root.path()
            .join("exports")
            .join(&export_id)
            .join("export.json"),
        b"tampered",
    )?;
    let reader = control.issue_credential("export corrupt", &[Scope::Read], 1)?;
    let transport = TokioChildProcess::new(
        tokio::process::Command::new(env!("CARGO_BIN_EXE_jisi")).configure(|cmd| {
            cmd.arg("--mcp-stdio")
                .arg("--mcp-test-root")
                .arg(root.path())
                .env("JISI_WORKBENCH_MCP_TOKEN", &reader.token);
        }),
    )?;
    let client = ().serve(transport).await?;
    let corrupt = client
        .call_tool(
            CallToolRequestParams::new("workbench_export_get_v1").with_arguments(
                serde_json::json!({"schemaVersion":1,"exportId":export_id})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
        )
        .await?;
    let corrupt: serde_json::Value =
        serde_json::from_str(&corrupt.content[0].as_text().unwrap().text)?;
    assert_eq!(corrupt["result"]["status"], "corrupt");
    let no_chunk = client.call_tool(CallToolRequestParams::new("workbench_export_file_read_v1").with_arguments(serde_json::json!({"schemaVersion":1,"exportId":export_id,"fileKey":"export.json","cursor":0,"limit":1}).as_object().unwrap().clone())).await?;
    assert_eq!(no_chunk.is_error, Some(true));
    client.cancel().await?;

    for (injection, expected) in [
        ("after_prepared", "result_unknown"),
        ("before_final_rename", "storage_unavailable"),
    ] {
        let operation_id = uuid::Uuid::new_v4().to_string();
        let injected = control.issue_credential(
            &format!("export {injection}"),
            &[Scope::Read, Scope::Business],
            1,
        )?;
        let transport = TokioChildProcess::new(
            tokio::process::Command::new(env!("CARGO_BIN_EXE_jisi")).configure(|cmd| {
                cmd.arg("--mcp-stdio")
                    .arg("--mcp-test-root")
                    .arg(root.path())
                    .env("JISI_WORKBENCH_MCP_TOKEN", &injected.token)
                    .env("JISI_WORKBENCH_EXPORT_INJECTION", injection);
            }),
        )?;
        let client = ().serve(transport).await?;
        let failed = client.call_tool(CallToolRequestParams::new("workbench_export_create_v1").with_arguments(serde_json::json!({"schemaVersion":1,"format":"json","storeGeneration":generation,"operationId":operation_id}).as_object().unwrap().clone())).await?;
        assert_eq!(failed.is_error, Some(true));
        assert!(failed.content[0].as_text().unwrap().text.contains(expected));
        client.cancel().await?;

        let replay_credential = control.issue_credential(
            &format!("export replay {injection}"),
            &[Scope::Read, Scope::Business],
            1,
        )?;
        let transport = TokioChildProcess::new(
            tokio::process::Command::new(env!("CARGO_BIN_EXE_jisi")).configure(|cmd| {
                cmd.arg("--mcp-stdio")
                    .arg("--mcp-test-root")
                    .arg(root.path())
                    .env("JISI_WORKBENCH_MCP_TOKEN", &replay_credential.token);
            }),
        )?;
        let client = ().serve(transport).await?;
        let replay = client.call_tool(CallToolRequestParams::new("workbench_export_create_v1").with_arguments(serde_json::json!({"schemaVersion":1,"format":"json","storeGeneration":generation,"operationId":operation_id}).as_object().unwrap().clone())).await?;
        if injection == "after_prepared" {
            assert_ne!(replay.is_error, Some(true), "{replay:?}");
            let replay: serde_json::Value =
                serde_json::from_str(&replay.content[0].as_text().unwrap().text)?;
            assert_eq!(replay["result"]["replayed"], true);
        } else {
            assert_eq!(replay.is_error, Some(true));
            assert!(replay.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("storage_unavailable"));
        }
        client.cancel().await?;
    }
    Ok(())
}

#[tokio::test]
async fn s1_mcp_process_drains_reopens_fixed_identity_and_keeps_operation_acks_isolated(
) -> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let control = ControlStore::open_test_root(root.path())?;
    let issued =
        control.issue_credential("s1 lifecycle probe", &[Scope::Read, Scope::Business], 1)?;
    let transport = TokioChildProcess::new(
        tokio::process::Command::new(env!("CARGO_BIN_EXE_jisi")).configure(|cmd| {
            cmd.arg("--mcp-stdio")
                .arg("--mcp-test-root")
                .arg(root.path())
                .env("JISI_WORKBENCH_MCP_TOKEN", &issued.token);
        }),
    )?;
    let client = ().serve(transport).await?;
    let bootstrap = client
        .call_tool(CallToolRequestParams::new("workbench_bootstrap_v2"))
        .await?;
    assert_ne!(bootstrap.is_error, Some(true));
    let generation = tool_json(&bootstrap)?["result"]["storeGeneration"]
        .as_str()
        .unwrap()
        .to_owned();
    let protection_path = root.path().join("protection/protection.sqlite3");
    let participant = rusqlite::Connection::open(&protection_path)?.query_row(
        "SELECT instance_id,process_id,process_start_nonce,state FROM business_participants WHERE process_kind='mcp'",
        [],
        |row| Ok((row.get::<_,String>(0)?,row.get::<_,i64>(1)?,row.get::<_,String>(2)?,row.get::<_,String>(3)?)),
    )?;
    assert_eq!(participant.3, "active");

    let begin = |operation_id: &str| -> Result<(), rusqlite::Error> {
        let mut connection = rusqlite::Connection::open(&protection_path)?;
        let tx = connection.transaction()?;
        tx.execute(
            "INSERT INTO maintenance_sessions(operation_id,state,leader_epoch,leader_id,leader_process_id,leader_process_start_nonce,leader_lease_token,leader_boot_id,leader_lease_until_continuous_ns,handoff_ack_at,requested_at,updated_at) VALUES(?1,'requested',1,'integration-leader',?2,'integration-start','integration-token','integration-boot',1,NULL,'2026-09-05T00:00:00.000000Z','2026-09-05T00:00:00.000000Z')",
            rusqlite::params![operation_id,std::process::id() as i64],
        )?;
        tx.execute(
            "INSERT INTO maintenance_participant_acks(operation_id,instance_id,process_id,process_start_nonce,state,inflight_count,close_ack_at) SELECT ?1,instance_id,process_id,process_start_nonce,'draining',0,NULL FROM business_participants WHERE state='active'",
            [operation_id],
        )?;
        tx.commit()
    };
    let wait_closed = |operation_id: String| {
        let protection_path = protection_path.clone();
        async move {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
            loop {
                let facts: (String, String) = rusqlite::Connection::open(&protection_path)
                .unwrap()
                .query_row(
                    "SELECT p.state,a.state FROM business_participants p JOIN maintenance_participant_acks a ON a.instance_id=p.instance_id WHERE a.operation_id=?1",
                    [&operation_id],
                    |row| Ok((row.get(0)?,row.get(1)?)),
                )
                .unwrap();
                if facts == ("closed".into(), "closed".into()) {
                    break;
                }
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "MCP participant did not drain"
                );
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    };

    let op_a = uuid::Uuid::new_v4().to_string();
    begin(&op_a)?;
    wait_closed(op_a.clone()).await;
    let status = client
        .call_tool(CallToolRequestParams::new(
            "workbench_control_status_get_v1",
        ))
        .await?;
    assert_ne!(status.is_error, Some(true));
    assert_eq!(tool_json(&status)?["result"]["storeGeneration"], generation);
    let blocked = client
        .call_tool(CallToolRequestParams::new("workbench_bootstrap_v2"))
        .await?;
    assert_eq!(blocked.is_error, Some(true));
    assert!(blocked.content[0]
        .as_text()
        .unwrap()
        .text
        .contains("restore_busy"));

    rusqlite::Connection::open(&protection_path)?.execute(
        "UPDATE maintenance_sessions SET state='rolled_back' WHERE operation_id=?1",
        [&op_a],
    )?;
    let reopened = client
        .call_tool(CallToolRequestParams::new("workbench_bootstrap_v2"))
        .await?;
    assert_ne!(reopened.is_error, Some(true));
    let reopened_participant: (String, String) = rusqlite::Connection::open(&protection_path)?
        .query_row(
            "SELECT instance_id,state FROM business_participants WHERE process_kind='mcp'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
    assert_eq!(
        reopened_participant,
        (participant.0.clone(), "active".into())
    );

    let op_b = uuid::Uuid::new_v4().to_string();
    begin(&op_b)?;
    wait_closed(op_b.clone()).await;
    let ack_states: (String, String) = rusqlite::Connection::open(&protection_path)?.query_row(
        "SELECT (SELECT state FROM maintenance_participant_acks WHERE operation_id=?1),(SELECT state FROM maintenance_participant_acks WHERE operation_id=?2)",
        rusqlite::params![op_a,op_b],
        |row| Ok((row.get(0)?,row.get(1)?)),
    )?;
    assert_eq!(ack_states, ("closed".into(), "closed".into()));
    client.cancel().await?;
    Ok(())
}

#[tokio::test]
async fn missing_token_without_handshake_has_pure_stdout_and_redacted_stderr(
) -> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let output = tokio::process::Command::new(env!("CARGO_BIN_EXE_jisi"))
        .arg("--mcp-stdio")
        .arg("--mcp-test-root")
        .arg(root.path())
        .env_remove("JISI_WORKBENCH_MCP_TOKEN")
        .stdin(Stdio::null())
        .output()
        .await?;
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8(output.stderr)?;
    // 没有凭证不再立即退出（要等握手拿到 AI 助手名字去配对）；这里 stdin 直接结束，握手失败。
    assert_eq!(stderr.trim(), "JISI_MCP_ERROR=mcp_start_failed");
    assert!(!stderr.contains(root.path().to_string_lossy().as_ref()));
    assert!(!root.path().join("data/workbench.sqlite3").exists());
    assert!(!root.path().join("agent-pairing").exists());
    let participant_state: String =
        rusqlite::Connection::open(root.path().join("protection/protection.sqlite3"))?.query_row(
            "SELECT state FROM business_participants WHERE process_kind='mcp'",
            [],
            |row| row.get(0),
        )?;
    assert_eq!(participant_state, "closed");
    Ok(())
}

#[tokio::test]
async fn s1_session_first_rejects_before_token_auth_audit_or_business_open(
) -> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let control = ControlStore::open_test_root(root.path())?;
    let initial = StoreBootstrap::open_for_mcp_test(root.path())?;
    initial.protection_overview_v1()?;
    drop(initial);
    let operation_id = uuid::Uuid::new_v4().to_string();
    rusqlite::Connection::open(root.path().join("protection/protection.sqlite3"))?.execute(
        "INSERT INTO maintenance_sessions(operation_id,state,leader_epoch,leader_id,leader_process_id,leader_process_start_nonce,leader_lease_token,leader_boot_id,leader_lease_until_continuous_ns,handoff_ack_at,requested_at,updated_at) VALUES(?1,'requested',1,'session-first',?2,'test-start','test-token','test-boot',1,NULL,'2026-09-05T00:00:00.000000Z','2026-09-05T00:00:00.000000Z')",
        rusqlite::params![operation_id,std::process::id() as i64],
    )?;
    let output = tokio::process::Command::new(env!("CARGO_BIN_EXE_jisi"))
        .arg("--mcp-stdio")
        .arg("--mcp-test-root")
        .arg(root.path())
        .env("JISI_WORKBENCH_MCP_TOKEN", "must-not-be-authenticated")
        .stdin(Stdio::null())
        .output()
        .await?;
    assert!(output.stdout.is_empty());
    assert_eq!(
        String::from_utf8(output.stderr)?.trim(),
        "JISI_MCP_ERROR=restore_busy"
    );
    let audit_count: i64 = rusqlite::Connection::open(root.path().join("control/control.sqlite3"))?
        .query_row("SELECT count(*) FROM audit_entries", [], |row| row.get(0))?;
    assert_eq!(audit_count, 0);
    let participant_count: i64 = rusqlite::Connection::open(
        root.path().join("protection/protection.sqlite3"),
    )?
    .query_row("SELECT count(*) FROM business_participants", [], |row| {
        row.get(0)
    })?;
    assert_eq!(participant_count, 0);
    drop(control);
    Ok(())
}

#[test]
fn stdio_process_opens_no_network_listener_and_leaves_no_child(
) -> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let control = ControlStore::open_test_root(root.path())?;
    let issued = control.issue_credential("listener probe", &[Scope::Read], 1)?;
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_jisi"))
        .arg("--mcp-stdio")
        .arg("--mcp-test-root")
        .arg(root.path())
        .env("JISI_WORKBENCH_MCP_TOKEN", issued.token)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    std::thread::sleep(Duration::from_millis(250));
    let sockets = std::process::Command::new("lsof")
        .args(["-Pan", "-a", "-p", &child.id().to_string(), "-i"])
        .output()?;
    assert!(
        sockets.stdout.is_empty(),
        "MCP child must not own network sockets"
    );
    drop(child.stdin.take());
    let status = child.wait()?;
    assert!(status.success());
    Ok(())
}

fn pairing_client(
    root: &std::path::Path,
    env_token: Option<&str>,
) -> Result<TokioChildProcess, std::io::Error> {
    TokioChildProcess::new(
        tokio::process::Command::new(env!("CARGO_BIN_EXE_jisi")).configure(|cmd| {
            cmd.arg("--mcp-stdio").arg("--mcp-test-root").arg(root);
            match env_token {
                Some(token) => cmd.env("JISI_WORKBENCH_MCP_TOKEN", token),
                None => cmd.env_remove("JISI_WORKBENCH_MCP_TOKEN"),
            };
        }),
    )
}

fn pairing_info(name: &str) -> rmcp::model::ClientInfo {
    rmcp::model::ClientInfo::new(
        rmcp::model::ClientCapabilities::default(),
        rmcp::model::Implementation::new(name, "9.9.9"),
    )
}

#[tokio::test]
async fn agent_pairing_holds_calls_until_allowed_then_reuses_the_key(
) -> Result<(), Box<dyn std::error::Error>> {
    use jisi_lib::pairing::{
        approve, list_requests, remove_keys_for_credential, PairingAccess, PairingDirs, PairingKind,
    };
    let root = tempfile::tempdir()?;
    drop(StoreBootstrap::open_for_mcp_test(root.path())?);
    let control = ControlStore::open_test_root(root.path())?;
    let dirs = PairingDirs::at_root(root.path());

    // 配置里残留一个无效的环境变量凭证：不退出，照样走配对。
    let client = pairing_info("claude-code")
        .serve(pairing_client(root.path(), Some("swb_mcp_v1.bogus.x"))?)
        .await?;
    assert_eq!(client.list_all_tools().await?.len(), 99);
    let held = client
        .call_tool(CallToolRequestParams::new(
            "workbench_control_status_get_v1",
        ))
        .await?;
    assert_eq!(held.is_error, Some(true));
    let text = held.content[0].as_text().unwrap().text.clone();
    assert!(text.contains("还没允许 Claude Code"), "{text}");
    let requests = list_requests(&dirs);
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].client_id, "claude-code");
    assert_eq!(requests[0].display_name, "Claude Code");
    assert_eq!(requests[0].kind, PairingKind::First);
    assert_ne!(requests[0].pid, std::process::id());
    assert!(control.snapshot()?.credentials.is_empty());

    approve(
        &control,
        &dirs,
        &requests[0].request_id,
        PairingAccess::ReadWrite,
    )?;
    // 同一个进程，不重启就能用。
    let allowed = client
        .call_tool(CallToolRequestParams::new("workbench_bootstrap_v2"))
        .await?;
    assert_ne!(allowed.is_error, Some(true));
    client.cancel().await?;

    // 下一次启动直接读钥匙。
    let next = pairing_info("claude-code")
        .serve(pairing_client(root.path(), None)?)
        .await?;
    let status = next
        .call_tool(CallToolRequestParams::new(
            "workbench_control_status_get_v1",
        ))
        .await?;
    assert_ne!(status.is_error, Some(true));
    assert!(list_requests(&dirs).is_empty());
    next.cancel().await?;

    // 在工作台里断开后，再连就要重新允许。
    let credential_id = control.snapshot()?.credentials[0].credential_id.clone();
    control.revoke(&credential_id)?;
    remove_keys_for_credential(&dirs, &credential_id);
    let again = pairing_info("claude-code")
        .serve(pairing_client(root.path(), None)?)
        .await?;
    let held = again
        .call_tool(CallToolRequestParams::new(
            "workbench_control_status_get_v1",
        ))
        .await?;
    assert_eq!(held.is_error, Some(true));
    assert_eq!(list_requests(&dirs).len(), 1);
    again.cancel().await?;
    // 进程退出时删掉自己的请求。
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(list_requests(&dirs).is_empty());
    Ok(())
}

#[tokio::test]
async fn valid_env_token_never_creates_a_pairing_request() -> Result<(), Box<dyn std::error::Error>>
{
    let root = tempfile::tempdir()?;
    drop(StoreBootstrap::open_for_mcp_test(root.path())?);
    let control = ControlStore::open_test_root(root.path())?;
    let issued = control.issue_credential("Codex", &[Scope::Read], 1)?;
    let client = pairing_info("codex-mcp-client")
        .serve(pairing_client(root.path(), Some(&issued.token))?)
        .await?;
    let status = client
        .call_tool(CallToolRequestParams::new(
            "workbench_control_status_get_v1",
        ))
        .await?;
    assert_ne!(status.is_error, Some(true));
    assert!(!root.path().join("agent-pairing").exists());
    client.cancel().await?;
    Ok(())
}
