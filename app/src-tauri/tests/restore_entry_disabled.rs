#![cfg(feature = "mcp-test-support")]

use rmcp::{
    model::CallToolRequestParams,
    transport::{ConfigureCommandExt, TokioChildProcess},
    ServiceExt,
};
use rusqlite::{params, Connection, OpenFlags};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;
use jisi_lib::control::{ControlStore, Scope};
use jisi_lib::data::protection::{
    GetProtectionOperationV1Request, RestoreBackupV1Request, RestoreBackupV1Result,
};
use jisi_lib::data::store::StoreBootstrap;
use jisi_lib::data::ErrorCode;

fn request(operation_id: String) -> RestoreBackupV1Request {
    RestoreBackupV1Request {
        schema_version: 1,
        operation_id,
        backup_id: uuid::Uuid::new_v4().to_string(),
        artifact_digest: "a".repeat(64),
        store_generation: uuid::Uuid::new_v4().to_string(),
        preview_token: "b".repeat(64),
    }
}

fn payload_digest(value: &RestoreBackupV1Request) -> String {
    fn canonicalize(value: &Value) -> Value {
        match value {
            Value::Object(object) => {
                let mut keys = object.keys().collect::<Vec<_>>();
                keys.sort();
                let mut result = Map::new();
                for key in keys {
                    result.insert(key.clone(), canonicalize(&object[key]));
                }
                Value::Object(result)
            }
            Value::Array(items) => Value::Array(items.iter().map(canonicalize).collect()),
            _ => value.clone(),
        }
    }
    let canonical = canonicalize(&serde_json::to_value(value).expect("serialize request"));
    format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&canonical).expect("serialize canonical request"))
    )
}

fn precondition(value: &RestoreBackupV1Request) -> String {
    format!(
        "store_generation={};artifact={}",
        value.store_generation, value.artifact_digest
    )
}

fn protection_counts(root: &Path) -> (i64, i64, i64, i64) {
    let connection = Connection::open_with_flags(
        root.join("protection/protection.sqlite3"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .expect("open protection read only");
    let count = |table: &str| {
        connection
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                row.get::<_, i64>(0)
            })
            .expect("count table")
    };
    (
        count("protection_operations"),
        count("restore_attempts"),
        count("protection_audit"),
        count("backup_artifacts"),
    )
}

fn business_facts(root: &Path) -> (String, i64, String) {
    let database = root.join("data/workbench.sqlite3");
    let connection = Connection::open_with_flags(&database, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .expect("open business read only");
    let (generation, commit_seq) = connection
        .query_row(
            "SELECT store_generation,commit_seq FROM store_metadata WHERE id=1",
            [],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
        )
        .expect("business metadata");
    drop(connection);
    let digest = format!(
        "{:x}",
        Sha256::digest(fs::read(database).expect("read business"))
    );
    (generation, commit_seq, digest)
}

fn tree(root: &Path) -> BTreeMap<PathBuf, (u64, String)> {
    fn visit(base: &Path, path: &Path, out: &mut BTreeMap<PathBuf, (u64, String)>) {
        if !path.exists() {
            return;
        }
        for entry in fs::read_dir(path).expect("read tree") {
            let entry = entry.expect("tree entry");
            let path = entry.path();
            if path.is_dir() {
                visit(base, &path, out);
            } else if path.is_file() {
                let bytes = fs::read(&path).expect("tree file");
                out.insert(
                    path.strip_prefix(base).expect("relative").to_path_buf(),
                    (bytes.len() as u64, format!("{:x}", Sha256::digest(bytes))),
                );
            }
        }
    }
    let mut out = BTreeMap::new();
    visit(root, root, &mut out);
    out
}

fn insert_operation(
    connection: &Connection,
    value: &RestoreBackupV1Request,
    actor: &str,
    capability: &str,
    target_type: &str,
    outcome: &str,
    result: Option<&RestoreBackupV1Result>,
    error_code: Option<&str>,
) {
    connection
        .execute(
            "INSERT INTO protection_operations(operation_id,actor_id,capability,target_type,target_id,precondition_canonical,payload_digest,outcome,result_canonical,error_code,prepared_at,finished_at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,'2026-09-05T00:00:00Z',?11)",
            params![
                value.operation_id,
                actor,
                capability,
                target_type,
                value.backup_id,
                precondition(value),
                payload_digest(value),
                outcome,
                result.map(|item| serde_json::to_string(item).expect("result serialize")),
                error_code,
                if outcome == "prepared" { None::<String> } else { Some("2026-09-05T00:00:01Z".to_owned()) },
            ],
        )
        .expect("seed protection operation");
}

#[test]
fn direct_cold_hot_terminal_and_binding_paths_are_read_only() {
    let cold = tempfile::tempdir().expect("cold root");
    let mut cold_service = StoreBootstrap::open_for_mcp_test(cold.path()).expect("cold business");
    let cold_request = request(uuid::Uuid::new_v4().to_string());
    assert!(!cold.path().join("protection").exists());
    assert_eq!(
        cold_service
            .restore_backup_v1(&cold_request)
            .unwrap_err()
            .code,
        ErrorCode::RestoreBusy
    );
    assert!(!cold.path().join("protection").exists());

    let root = tempfile::tempdir().expect("hot root");
    let mut service = StoreBootstrap::open_for_mcp_test(root.path()).expect("hot business");
    service
        .protection_overview_v1()
        .expect("initialize protection");
    let before_counts = protection_counts(root.path());
    let before_business = business_facts(root.path());
    let before_backups = tree(&root.path().join("protection/backups"));
    let before_assets = tree(&root.path().join("data/idea-assets"));

    let fresh = request(uuid::Uuid::new_v4().to_string());
    assert_eq!(
        service.restore_backup_v1(&fresh).unwrap_err().code,
        ErrorCode::RestoreBusy
    );
    assert_eq!(protection_counts(root.path()), before_counts);

    let committed = request(uuid::Uuid::new_v4().to_string());
    let committed_result = RestoreBackupV1Result {
        operation_id: committed.operation_id.clone(),
        outcome: "committed".into(),
        backup_id: committed.backup_id.clone(),
        safety_backup_id: Some(uuid::Uuid::new_v4().to_string()),
        old_store_generation: committed.store_generation.clone(),
        new_store_generation: Some(uuid::Uuid::new_v4().to_string()),
        state: "committed".into(),
        replayed: false,
    };
    let failed = request(uuid::Uuid::new_v4().to_string());
    let prepared = request(uuid::Uuid::new_v4().to_string());
    let capability_mismatch = request(uuid::Uuid::new_v4().to_string());
    let target_type_mismatch = request(uuid::Uuid::new_v4().to_string());
    let protection = Connection::open(root.path().join("protection/protection.sqlite3"))
        .expect("seed protection");
    insert_operation(
        &protection,
        &committed,
        "local_ui",
        "RestoreBackupV1",
        "backup",
        "committed",
        Some(&committed_result),
        None,
    );
    insert_operation(
        &protection,
        &failed,
        "local_ui",
        "RestoreBackupV1",
        "backup",
        "explicit_failed",
        None,
        Some("backup_validation_failed"),
    );
    insert_operation(
        &protection,
        &prepared,
        "local_ui",
        "RestoreBackupV1",
        "backup",
        "prepared",
        None,
        None,
    );
    insert_operation(
        &protection,
        &capability_mismatch,
        "local_ui",
        "DeleteBackupV1",
        "backup",
        "prepared",
        None,
        None,
    );
    insert_operation(
        &protection,
        &target_type_mismatch,
        "local_ui",
        "RestoreBackupV1",
        "project",
        "prepared",
        None,
        None,
    );
    drop(protection);
    let seeded_counts = protection_counts(root.path());
    let seeded_business = business_facts(root.path());
    let seeded_backups = tree(&root.path().join("protection/backups"));
    let seeded_assets = tree(&root.path().join("data/idea-assets"));

    let replayed = service
        .restore_backup_v1(&committed)
        .expect("committed replay");
    assert!(replayed.replayed);
    assert_eq!(
        replayed.new_store_generation,
        committed_result.new_store_generation
    );
    assert_eq!(
        service.restore_backup_v1(&failed).unwrap_err().code,
        ErrorCode::BackupValidationFailed
    );
    assert_eq!(
        service.restore_backup_v1(&prepared).unwrap_err().code,
        ErrorCode::ResultUnknown
    );

    for changed in [
        RestoreBackupV1Request {
            preview_token: "0".repeat(64),
            ..prepared.clone()
        },
        RestoreBackupV1Request {
            store_generation: uuid::Uuid::new_v4().to_string(),
            ..prepared.clone()
        },
        RestoreBackupV1Request {
            artifact_digest: "1".repeat(64),
            ..prepared.clone()
        },
        RestoreBackupV1Request {
            backup_id: uuid::Uuid::new_v4().to_string(),
            ..prepared.clone()
        },
    ] {
        assert_eq!(
            service.restore_backup_v1(&changed).unwrap_err().code,
            ErrorCode::OperationConflict
        );
    }
    assert_eq!(
        service
            .restore_backup_v1(&capability_mismatch)
            .unwrap_err()
            .code,
        ErrorCode::OperationConflict
    );
    assert_eq!(
        service
            .restore_backup_v1(&target_type_mismatch)
            .unwrap_err()
            .code,
        ErrorCode::OperationConflict
    );
    assert_eq!(
        service
            .restore_backup_v1_for_actor(&prepared, "agent:other")
            .unwrap_err()
            .code,
        ErrorCode::OperationConflict
    );
    assert!(service
        .get_protection_operation_v1_for_actor(
            &GetProtectionOperationV1Request {
                schema_version: 1,
                operation_id: prepared.operation_id.clone()
            },
            "agent:other",
        )
        .expect("cross actor query")
        .is_none());

    assert_eq!(protection_counts(root.path()), seeded_counts);
    assert_eq!(business_facts(root.path()), seeded_business);
    assert_eq!(
        tree(&root.path().join("protection/backups")),
        seeded_backups
    );
    assert_eq!(tree(&root.path().join("data/idea-assets")), seeded_assets);
    assert_eq!(before_business, seeded_business);
    assert_eq!(before_backups, seeded_backups);
    assert_eq!(before_assets, seeded_assets);
    println!(
        "BR_R0_DIRECT_OK cold_protection_created=0 hot_fresh={:?} seeded={:?} final={:?} committed_replay=1 explicit_failed=1 prepared_unknown=1 binding_conflicts=7 protection_delta=(0,0,0,0) business_delta=(0,0,unchanged) backup_file_delta=0 attachment_file_delta=0",
        before_counts,
        seeded_counts,
        protection_counts(root.path()),
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn prepared_survives_two_stdio_processes_and_authorization_precedes_replay(
) -> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let service = StoreBootstrap::open_for_mcp_test(root.path())?;
    service.protection_overview_v1()?;
    drop(service);
    let control = ControlStore::open_test_root(root.path())?;
    let owner = control.issue_credential(
        "owner",
        &[Scope::Read, Scope::Business, Scope::Destructive],
        1,
    )?;
    let other = control.issue_credential(
        "other",
        &[Scope::Read, Scope::Business, Scope::Destructive],
        1,
    )?;
    let reader = control.issue_credential("reader", &[Scope::Read], 1)?;
    let prepared = request(uuid::Uuid::new_v4().to_string());
    let legacy_local_ui = request(uuid::Uuid::new_v4().to_string());
    let protection = Connection::open(root.path().join("protection/protection.sqlite3"))?;
    insert_operation(
        &protection,
        &prepared,
        &format!("agent:{}", owner.credential_id),
        "RestoreBackupV1",
        "backup",
        "prepared",
        None,
        None,
    );
    insert_operation(
        &protection,
        &legacy_local_ui,
        "local_ui",
        "RestoreBackupV1",
        "backup",
        "prepared",
        None,
        None,
    );
    drop(protection);
    let before_counts = protection_counts(root.path());
    let before_business = business_facts(root.path());
    let before_backups = tree(&root.path().join("protection/backups"));
    let before_assets = tree(&root.path().join("data/idea-assets"));
    let prepared_json = serde_json::to_value(&prepared)?
        .as_object()
        .unwrap()
        .clone();

    for process_index in 1..=2 {
        let transport = TokioChildProcess::new(
            tokio::process::Command::new(env!("CARGO_BIN_EXE_jisi")).configure(|cmd| {
                cmd.arg("--mcp-stdio")
                    .arg("--mcp-test-root")
                    .arg(root.path())
                    .env("JISI_WORKBENCH_MCP_TOKEN", &owner.token);
            }),
        )?;
        let client = ().serve(transport).await?;
        let response = client
            .call_tool(
                CallToolRequestParams::new("workbench_backup_restore_v1")
                    .with_arguments(prepared_json.clone()),
            )
            .await?;
        assert_eq!(
            response.is_error,
            Some(true),
            "process {process_index}: {response:?}"
        );
        assert!(response.content[0]
            .as_text()
            .unwrap()
            .text
            .contains("result_unknown"));
        client.cancel().await?;
    }

    let other_transport = TokioChildProcess::new(
        tokio::process::Command::new(env!("CARGO_BIN_EXE_jisi")).configure(|cmd| {
            cmd.arg("--mcp-stdio")
                .arg("--mcp-test-root")
                .arg(root.path())
                .env("JISI_WORKBENCH_MCP_TOKEN", &other.token);
        }),
    )?;
    let other_client = ().serve(other_transport).await?;
    let conflict = other_client
        .call_tool(
            CallToolRequestParams::new("workbench_backup_restore_v1")
                .with_arguments(prepared_json.clone()),
        )
        .await?;
    assert_eq!(conflict.is_error, Some(true));
    assert!(conflict.content[0]
        .as_text()
        .unwrap()
        .text
        .contains("operation_conflict"));
    tokio::time::sleep(Duration::from_millis(65)).await;
    let hidden = other_client
        .call_tool(
            CallToolRequestParams::new("workbench_backup_operation_get_v1").with_arguments(
                serde_json::json!({"schemaVersion":1,"operationId":prepared.operation_id})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
        )
        .await?;
    let hidden: serde_json::Value =
        serde_json::from_str(&hidden.content[0].as_text().unwrap().text)?;
    assert!(hidden["result"].is_null());
    tokio::time::sleep(Duration::from_millis(65)).await;
    let legacy_conflict = other_client
        .call_tool(
            CallToolRequestParams::new("workbench_backup_restore_v1").with_arguments(
                serde_json::to_value(&legacy_local_ui)?
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
        )
        .await?;
    assert_eq!(legacy_conflict.is_error, Some(true));
    assert!(legacy_conflict.content[0]
        .as_text()
        .unwrap()
        .text
        .contains("operation_conflict"));
    other_client.cancel().await?;

    let read_transport = TokioChildProcess::new(
        tokio::process::Command::new(env!("CARGO_BIN_EXE_jisi")).configure(|cmd| {
            cmd.arg("--mcp-stdio")
                .arg("--mcp-test-root")
                .arg(root.path())
                .env("JISI_WORKBENCH_MCP_TOKEN", &reader.token);
        }),
    )?;
    let read_client = ().serve(read_transport).await?;
    let denied = read_client
        .call_tool(
            CallToolRequestParams::new("workbench_backup_restore_v1").with_arguments(
                serde_json::to_value(request(uuid::Uuid::new_v4().to_string()))?
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
        )
        .await?;
    assert_eq!(denied.is_error, Some(true));
    assert!(denied.content[0]
        .as_text()
        .unwrap()
        .text
        .contains("scope_denied"));
    read_client.cancel().await?;

    let owner_transport = TokioChildProcess::new(
        tokio::process::Command::new(env!("CARGO_BIN_EXE_jisi")).configure(|cmd| {
            cmd.arg("--mcp-stdio")
                .arg("--mcp-test-root")
                .arg(root.path())
                .env("JISI_WORKBENCH_MCP_TOKEN", &owner.token);
        }),
    )?;
    let owner_client = ().serve(owner_transport).await?;
    control.set_locked(true)?;
    let locked = owner_client
        .call_tool(
            CallToolRequestParams::new("workbench_backup_restore_v1").with_arguments(
                serde_json::to_value(request(uuid::Uuid::new_v4().to_string()))?
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
        )
        .await?;
    assert_eq!(locked.is_error, Some(true));
    assert!(locked.content[0]
        .as_text()
        .unwrap()
        .text
        .contains("workbench_locked"));
    control.set_locked(false)?;
    control.revoke(&owner.credential_id)?;
    tokio::time::sleep(Duration::from_millis(65)).await;
    let revoked = owner_client
        .call_tool(
            CallToolRequestParams::new("workbench_backup_restore_v1").with_arguments(prepared_json),
        )
        .await?;
    assert_eq!(revoked.is_error, Some(true));
    assert!(revoked.content[0]
        .as_text()
        .unwrap()
        .text
        .contains("credential_revoked"));
    owner_client.cancel().await?;

    assert_eq!(protection_counts(root.path()), before_counts);
    assert_eq!(business_facts(root.path()), before_business);
    assert_eq!(
        tree(&root.path().join("protection/backups")),
        before_backups
    );
    assert_eq!(tree(&root.path().join("data/idea-assets")), before_assets);
    println!(
        "BR_R0_MCP_OK prepared_stdio_processes=2 result_unknown=2 cross_actor_conflict=1 cross_actor_hidden=1 legacy_local_ui_conflict=1 scope_denied=1 workbench_locked=1 credential_revoked=1 protection_counts={:?} protection_delta=(0,0,0,0) business_delta=(0,0,unchanged) backup_file_delta=0 attachment_file_delta=0",
        protection_counts(root.path()),
    );
    Ok(())
}
