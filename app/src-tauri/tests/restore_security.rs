#![cfg(feature = "mcp-test-support")]

use rmcp::{
    model::CallToolRequestParams, service::RunningService, transport::TokioChildProcess,
    RoleClient, ServiceExt,
};
use rusqlite::{types::ValueRef, Connection, OpenFlags};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::Arc,
};
use jisi_lib::{
    control::{ControlStore, NewOperation, Scope},
    data::{
        domain::OperationContext,
        ideas::IdeaPayload,
        protection::{
            restore_test_support::RestoreScenario, CreateManualBackupV1Request,
            PreviewRestoreBackupV1Request, RestoreBackupV1Request, UpdateBackupPolicyV1Request,
        },
        runtime::BusinessRuntime,
        store::StoreBootstrap,
    },
};
use uuid::Uuid;

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;
type Client = RunningService<RoleClient, ()>;

// Deliberately no Debug: credentials/token digests and leader lease tokens are
// compared in memory, and may never be dumped by a failed row assertion.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Cell {
    Null,
    Integer(i64),
    Real(u64),
    Text(String),
    InvalidText(Vec<u8>),
    Blob(Vec<u8>),
}
type Row = Vec<Cell>;
#[derive(Clone, PartialEq, Eq)]
struct Table {
    columns: Vec<String>,
    rows: Vec<Row>,
}
#[derive(Clone)]
struct Snapshot {
    identity: (u64, u64),
    application: i64,
    version: i64,
    schema: Vec<Row>,
    tables: BTreeMap<String, Table>,
    observed_ms: i64,
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}
fn known_tables(snapshot: &Snapshot, expected: &[&str]) {
    let mut expected: Vec<_> = expected.iter().map(|s| s.to_string()).collect();
    expected.sort();
    assert!(
        snapshot.tables.keys().cloned().collect::<Vec<_>>() == expected,
        "contract table names/count differ"
    );
}

fn text(value: &str) -> Cell {
    Cell::Text(value.into())
}
fn integer(value: &Cell) -> i64 {
    if let Cell::Integer(v) = value {
        *v
    } else {
        panic!("expected integer cell")
    }
}
fn string(value: &Cell) -> &str {
    if let Cell::Text(v) = value {
        v
    } else {
        panic!("expected text cell")
    }
}
fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}
impl Table {
    fn column(&self, name: &str) -> usize {
        self.columns
            .iter()
            .position(|v| v == name)
            .expect("required snapshot column missing")
    }
    fn value<'a>(&self, row: &'a Row, name: &str) -> &'a Cell {
        &row[self.column(name)]
    }
    fn by(&self, name: &str, value: &Cell) -> &Row {
        let rows: Vec<_> = self
            .rows
            .iter()
            .filter(|r| self.value(r, name) == value)
            .collect();
        assert_eq!(rows.len(), 1, "expected exactly one opaque row");
        rows[0]
    }
}
fn rows(connection: &Connection, sql: &str) -> Result<(Vec<String>, Vec<Row>)> {
    let mut statement = connection.prepare(sql)?;
    let columns = statement
        .column_names()
        .iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>();
    let count = columns.len();
    let values = statement
        .query_map([], |row| {
            (0..count)
                .map(|n| {
                    Ok(match row.get_ref(n)? {
                        ValueRef::Null => Cell::Null,
                        ValueRef::Integer(v) => Cell::Integer(v),
                        ValueRef::Real(v) => Cell::Real(v.to_bits()),
                        ValueRef::Text(v) => match std::str::from_utf8(v) {
                            Ok(v) => Cell::Text(v.to_owned()),
                            Err(_) => Cell::InvalidText(v.to_vec()),
                        },
                        ValueRef::Blob(v) => Cell::Blob(v.to_vec()),
                    })
                })
                .collect::<rusqlite::Result<Row>>()
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok((columns, values))
}
fn snapshot(path: &Path) -> Result<Snapshot> {
    let metadata = std::fs::symlink_metadata(path)?;
    assert!(metadata.is_file() && !metadata.file_type().is_symlink());
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    connection.execute_batch("PRAGMA query_only=ON; BEGIN")?;
    let application = connection.query_row("PRAGMA application_id", [], |r| r.get(0))?;
    let version = connection.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    let (_, schema) = rows(
        &connection,
        "SELECT type,name,tbl_name,sql FROM sqlite_schema ORDER BY type,name,tbl_name,sql",
    )?;
    let mut tables = BTreeMap::new();
    for row in &schema {
        if row[0] == text("table") {
            let name = string(&row[1]);
            let (columns, mut values) =
                rows(&connection, &format!("SELECT * FROM {}", quote(name)))?;
            values.sort();
            tables.insert(
                name.into(),
                Table {
                    columns,
                    rows: values,
                },
            );
        }
    }
    connection.execute_batch("COMMIT")?;
    Ok(Snapshot {
        identity: (metadata.dev(), metadata.ino()),
        application,
        version,
        schema,
        tables,
        observed_ms: now_ms(),
    })
}
fn structure(a: &Snapshot, b: &Snapshot, same_file: bool) {
    assert_eq!(
        (a.application, a.version),
        (b.application, b.version),
        "database identity/schema version changed"
    );
    if same_file {
        assert_eq!(
            a.identity, b.identity,
            "non-business database file was replaced"
        );
    }
    assert!(a.schema == b.schema, "schema objects changed");
    assert!(
        a.tables.keys().eq(b.tables.keys()),
        "snapshot table set changed"
    );
    for (name, table) in &a.tables {
        assert!(
            table.columns == b.tables[name].columns,
            "column set changed: {name}"
        );
    }
}
fn equal(a: &Snapshot, b: &Snapshot, same_file: bool) {
    structure(a, b, same_file);
    for (name, table) in &a.tables {
        assert!(table == &b.tables[name], "full-table mismatch: {name}");
    }
}
fn old_rows_unchanged(a: &Table, b: &Table, table: &str) -> Vec<Row> {
    let mut remaining = b.rows.clone();
    for row in &a.rows {
        let pos = remaining
            .iter()
            .position(|r| r == row)
            .unwrap_or_else(|| panic!("baseline row changed: {table}"));
        remaining.remove(pos);
    }
    remaining
}
fn same_except(a: &Table, b: &Table, left: &Row, right: &Row, allowed: &[&str], name: &str) {
    for (n, column) in a.columns.iter().enumerate() {
        if !allowed.contains(&column.as_str()) {
            assert!(
                left[n] == right[b.column(column)],
                "unexpected column change: {name}.{column}"
            );
        }
    }
}
fn business_equal(expected: &Snapshot, actual: &Snapshot, new_generation: Option<&str>) {
    let mut expected = expected.clone();
    if let Some(generation) = new_generation {
        let t = expected.tables.get_mut("store_metadata").unwrap();
        let c = t.column("store_generation");
        t.rows[0][c] = text(generation);
    }
    equal(&expected, actual, false);
}

struct Fixture {
    directory: Option<tempfile::TempDir>,
    root: PathBuf,
    success: bool,
}
impl Fixture {
    fn new() -> Result<Self> {
        let directory = tempfile::tempdir()?;
        let root = directory.path().canonicalize()?;
        std::fs::write(root.join(".restore-3c1-fixture"), b"isolated-synthetic-3c1")?;
        Ok(Self {
            directory: Some(directory),
            root,
            success: false,
        })
    }
    fn business(&self) -> Result<Snapshot> {
        snapshot(&self.root.join("data/workbench.sqlite3"))
    }
    fn control(&self) -> Result<Snapshot> {
        let s = snapshot(&self.root.join("control/control.sqlite3"))?;
        known_tables(
            &s,
            &[
                "control_schema_migrations",
                "control_metadata",
                "credentials",
                "credential_scopes",
                "external_operations",
                "audit_entries",
                "control_events",
                "inflight_leases",
                "rate_windows",
            ],
        );
        Ok(s)
    }
    fn protection(&self) -> Result<Snapshot> {
        let s = snapshot(&self.root.join("protection/protection.sqlite3"))?;
        known_tables(
            &s,
            &[
                "protection_schema_migrations",
                "protection_metadata",
                "backup_policy",
                "protection_operations",
                "automatic_backup_slots",
                "backup_artifacts",
                "business_participants",
                "maintenance_sessions",
                "maintenance_participant_acks",
                "restore_attempts",
                "protection_audit",
            ],
        );
        Ok(s)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        if !self.success {
            let path = self.directory.take().unwrap().keep();
            eprintln!("BR22 failed synthetic fixture retained: {}", path.display());
        }
    }
}
fn gui(root: &Path) -> Result<Arc<BusinessRuntime>> {
    let path = root.to_path_buf();
    let opener = path.clone();
    let runtime = BusinessRuntime::start(path, "gui", move || {
        StoreBootstrap::open_for_mcp_test(&opener)
    })?;
    {
        let service = runtime.service()?;
        // Real authoritative history, not SQL-fabricated restore/slot states.
        assert!(service.run_automatic_backup_if_due_v1()?.is_some());
        let updated = service.update_backup_policy_v1(&UpdateBackupPolicyV1Request {
            schema_version: 1,
            operation_id: Uuid::new_v4().to_string(),
            enabled: false,
            policy_version: 1,
        })?;
        assert!(!updated.enabled);
        assert_eq!(updated.policy_version, 2);
    }
    Ok(runtime)
}
async fn client(root: &Path, token: &str, label: &str) -> Result<Client> {
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_jisi"));
    command
        .arg("--mcp-stdio")
        .arg("--mcp-test-root")
        .arg(root)
        .env("JISI_WORKBENCH_MCP_TOKEN", token);
    let transport = TokioChildProcess::builder(command)
        .stderr(std::fs::File::create(
            root.join(format!("{label}-stderr.log")),
        )?)
        .spawn()?
        .0;
    std::fs::write(
        root.join(format!("{label}-pid.json")),
        serde_json::to_vec(&transport.id())?,
    )?;
    Ok(().serve(transport).await?)
}
async fn call(client: &Client, name: &str, input: Value) -> Result<(bool, String)> {
    let mut request = CallToolRequestParams::new(name.to_owned());
    if let Some(map) = input.as_object() {
        request = request.with_arguments(map.clone());
    }
    let result = client.call_tool(request).await?;
    Ok((
        result.is_error == Some(true),
        result.content[0]
            .as_text()
            .ok_or("missing text")?
            .text
            .clone(),
    ))
}
async fn ok(client: &Client, name: &str, input: Value) -> Result<Value> {
    let (failed, body) = call(client, name, input).await?;
    assert!(!failed, "expected MCP success: {name}");
    Ok(serde_json::from_str::<Value>(&body)?["result"].clone())
}
fn idea(generation: &str) -> Value {
    json!({"context":{"operationId":Uuid::new_v4().to_string(),"storeGeneration":generation},"ideaId":Uuid::new_v4().to_string(),"version":null,"title":"BR22 synthetic","notes":"","tags":[]})
}
fn generation(snapshot: &Snapshot) -> String {
    let t = &snapshot.tables["store_metadata"];
    string(t.value(&t.rows[0], "store_generation")).into()
}
fn prepare(
    gui: &Arc<BusinessRuntime>,
    f: &Fixture,
) -> Result<(RestoreBackupV1Request, Snapshot, Snapshot)> {
    let mut s = gui.service()?;
    let generation = s.store_generation()?;
    let backup = s
        .create_manual_backup_v1(&CreateManualBackupV1Request {
            schema_version: 1,
            operation_id: Uuid::new_v4().to_string(),
            store_generation: generation.clone(),
        })?
        .backup;
    let source = f.business()?;
    s.create_idea(
        &OperationContext {
            operation_id: Uuid::new_v4().to_string(),
            store_generation: generation.clone(),
        },
        &Uuid::new_v4().to_string(),
        &IdeaPayload {
            title: "BR22 safety-only".into(),
            notes: String::new(),
            tags: vec![],
        },
    )?;
    let safety = f.business()?;
    let digest = backup.artifact_digest.unwrap();
    let preview = s.preview_restore_backup_v1(&PreviewRestoreBackupV1Request {
        schema_version: 1,
        backup_id: backup.backup_id.clone(),
        artifact_digest: digest.clone(),
        store_generation: generation.clone(),
    })?;
    Ok((
        RestoreBackupV1Request {
            schema_version: 1,
            operation_id: Uuid::new_v4().to_string(),
            backup_id: backup.backup_id,
            artifact_digest: digest,
            store_generation: generation,
            preview_token: preview.preview_token,
        },
        source,
        safety,
    ))
}

fn protection_delta(
    before: &Snapshot,
    after: &Snapshot,
    request: &RestoreBackupV1Request,
    rollback: bool,
) {
    structure(before, after, true);
    assert_eq!(before.tables.len(), 11);
    let op = text(&request.operation_id);
    let outcome = if rollback {
        "explicit_failed"
    } else {
        "committed"
    };
    let terminal = if rollback { "rolled_back" } else { "committed" };
    let attempt = &after.tables["restore_attempts"];
    let row = attempt.by("operation_id", &op);
    assert!(attempt.value(row, "state") == &text(terminal));
    assert!(attempt.value(row, "backup_id") == &text(&request.backup_id));
    assert!(attempt.value(row, "artifact_digest") == &text(&request.artifact_digest));
    assert!(attempt.value(row, "expected_generation") == &text(&request.store_generation));
    let safety = attempt.value(row, "safety_backup_id").clone();
    let new_generation = attempt.value(row, "candidate_generation").clone();
    assert!(new_generation != text(&request.store_generation));
    for (name, a) in &before.tables {
        let b = &after.tables[name];
        match name.as_str() {
            "protection_metadata" => {
                assert_eq!((a.rows.len(), b.rows.len()), (1, 1));
                same_except(
                    a,
                    b,
                    &a.rows[0],
                    &b.rows[0],
                    &["catalog_version", "updated_at"],
                    name,
                );
                assert_eq!(
                    integer(b.value(&b.rows[0], "catalog_version")),
                    integer(a.value(&a.rows[0], "catalog_version")) + 1
                );
                assert!(b.value(&b.rows[0], "updated_at") >= a.value(&a.rows[0], "updated_at"));
            }
            "business_participants" => {
                assert_eq!(a.rows.len(), b.rows.len());
                for old in &a.rows {
                    let new = b.by("instance_id", a.value(old, "instance_id"));
                    if a.value(old, "state") == &text("active") {
                        same_except(a, b, old, new, &["state", "closed_at"], name);
                        assert!(b.value(new, "state") == &text("closed"));
                        assert!(*b.value(new, "closed_at") != Cell::Null);
                    } else {
                        assert!(old == new, "previously closed participant changed");
                    }
                }
            }
            "protection_operations"
            | "restore_attempts"
            | "maintenance_sessions"
            | "backup_artifacts"
            | "protection_audit" => {
                let added = old_rows_unchanged(a, b, name);
                assert_eq!(added.len(), 1, "unexpected added rows: {name}");
                let added = &added[0];
                let binding = if name == "backup_artifacts" {
                    "purpose_operation_id"
                } else {
                    "operation_id"
                };
                assert!(
                    b.value(added, binding) == &op,
                    "foreign operation inserted: {name}"
                );
                match name.as_str() {
                    "protection_operations" => {
                        assert!(b.value(added, "outcome") == &text(outcome));
                        assert!(b.value(added, "actor_id") == &text("local_ui"));
                        assert!(b.value(added, "finished_at") != &Cell::Null);
                    }
                    "maintenance_sessions" => {
                        assert!(b.value(added, "state") == &text(terminal));
                        assert_eq!(integer(b.value(added, "leader_epoch")), 1);
                    }
                    "backup_artifacts" => {
                        assert!(b.value(added, "backup_id") == &safety);
                        assert!(b.value(added, "kind") == &text("safety"));
                        assert!(b.value(added, "validation_status") == &text("verified"));
                        assert!(b.value(added, "storage_state") == &text("available"));
                        assert!(
                            b.value(added, "source_store_generation")
                                == &text(&request.store_generation)
                        );
                    }
                    "protection_audit" => {
                        assert!(b.value(added, "outcome") == &text(outcome));
                        assert!(
                            b.value(added, "old_generation") == &text(&request.store_generation)
                        );
                        let expected = if rollback {
                            Cell::Null // failed restore created no new generation
                        } else {
                            new_generation.clone()
                        };
                        assert!(b.value(added, "new_generation") == &expected);
                        let prior = a
                            .rows
                            .iter()
                            .map(|r| integer(a.value(r, "sequence")))
                            .max()
                            .unwrap_or(0);
                        assert_eq!(integer(b.value(added, "sequence")), prior + 1);
                    }
                    _ => {}
                }
            }
            "maintenance_participant_acks" => {
                let added = old_rows_unchanged(a, b, name);
                let p = &before.tables["business_participants"];
                let active: Vec<_> = p
                    .rows
                    .iter()
                    .filter(|r| p.value(r, "state") == &text("active"))
                    .collect();
                assert_eq!(added.len(), active.len());
                for old in active {
                    let new = added
                        .iter()
                        .find(|r| b.value(r, "instance_id") == p.value(old, "instance_id"))
                        .expect("missing original participant ACK");
                    assert!(b.value(new, "operation_id") == &op);
                    for col in ["process_id", "process_start_nonce"] {
                        assert!(b.value(new, col) == p.value(old, col));
                    }
                    assert!(b.value(new, "state") == &text("closed"));
                    assert_eq!(integer(b.value(new, "inflight_count")), 0);
                    assert!(b.value(new, "close_ack_at") != &Cell::Null);
                }
            }
            _ => assert!(a == b, "unapproved protection delta: {name}"),
        }
    }
}

fn execute_restore(
    f: &Fixture,
    gui: &Arc<BusinessRuntime>,
    request: &RestoreBackupV1Request,
    source: &Snapshot,
    safety: &Snapshot,
    rollback: bool,
) -> Result<RestoreScenario> {
    // Quiescent points: no outstanding MCP requests, no control call lease;
    // each domain gets its own short read transaction, never a 3-DB snapshot.
    let c0 = f.control()?;
    assert_eq!(c0.tables.len(), 9);
    assert!(c0.tables["inflight_leases"].rows.is_empty());
    let p0 = f.protection()?;
    let policy = &p0.tables["backup_policy"];
    assert!(policy.value(&policy.rows[0], "enabled") == &Cell::Integer(0));
    assert_eq!(integer(policy.value(&policy.rows[0], "version")), 2);
    let slots = &p0.tables["automatic_backup_slots"];
    assert_eq!(slots.rows.len(), 1);
    assert!(slots.value(&slots.rows[0], "state") == &text("published"));
    let mut restore = RestoreScenario::begin(gui, request)?;
    restore.prepare_and_switch()?;
    if rollback {
        std::fs::write(
            f.root.join("data/workbench.sqlite3"),
            b"BR22 synthetic corrupted new live",
        )?;
        assert!(restore.rollback_to_held_release().is_err());
    }
    restore.finish()?;
    equal(&c0, &f.control()?, true);
    protection_delta(&p0, &f.protection()?, request, rollback);
    let business = f.business()?;
    let current = generation(&business);
    if rollback {
        assert_eq!(current, request.store_generation);
        business_equal(safety, &business, None);
    } else {
        assert_ne!(current, request.store_generation);
        business_equal(source, &business, Some(&current));
    }
    // Closed terminal replay is read-only across every table and all domains.
    let p = f.protection()?;
    let c = f.control()?;
    restore.finish()?;
    restore.finish()?;
    equal(&p, &f.protection()?, true);
    equal(&c, &f.control()?, true);
    business_equal(&business, &f.business()?, None);
    Ok(restore)
}

// One completed MCP call may only alter these exact rows/columns. Existing
// audit rows, operation rows, events, expiry, scopes and lock/policy are frozen.
fn control_call_delta(
    before: &Snapshot,
    after: &Snapshot,
    credential: &str,
    capability: &str,
    outcome: &str,
    error: Option<&str>,
) {
    structure(before, after, true);
    let admitted = outcome != "denied";
    for (name, a) in &before.tables {
        let b = &after.tables[name];
        match name.as_str() {
            "credentials" => {
                assert_eq!(a.rows.len(), b.rows.len());
                for old in &a.rows {
                    let new = b.by("id", a.value(old, "id"));
                    if admitted && a.value(old, "id") == &text(credential) {
                        same_except(a, b, old, new, &["last_used_at_ms"], name);
                        assert!((before.observed_ms..=after.observed_ms)
                            .contains(&integer(b.value(new, "last_used_at_ms"))));
                        if let Cell::Integer(old_time) = a.value(old, "last_used_at_ms") {
                            assert!(integer(b.value(new, "last_used_at_ms")) >= *old_time);
                        }
                    } else {
                        assert!(old == new, "unapproved credential mutation");
                    }
                }
            }
            "audit_entries" => {
                let added = old_rows_unchanged(a, b, name);
                assert_eq!(added.len(), if admitted { 2 } else { 1 });
                let mut outcomes = Vec::new();
                for row in added {
                    assert!(b.value(&row, "credential_id") == &text(credential));
                    assert!(b.value(&row, "capability_id") == &text(capability));
                    assert!(b.value(&row, "target_id") == &Cell::Null);
                    assert!(b.value(&row, "operation_id") == &Cell::Null);
                    assert!(Uuid::parse_str(string(b.value(&row, "id"))).is_ok());
                    assert!((before.observed_ms..=after.observed_ms)
                        .contains(&integer(b.value(&row, "created_at_ms"))));
                    let result = string(b.value(&row, "outcome"));
                    outcomes.push(result.to_string());
                    let expected_error = if result == "admitted" {
                        Cell::Null
                    } else {
                        error.map(text).unwrap_or(Cell::Null)
                    };
                    assert!(b.value(&row, "error_code") == &expected_error);
                    if result == "admitted" {
                        let scopes = &before.tables["credential_scopes"];
                        let expected: Vec<_> = scopes
                            .rows
                            .iter()
                            .filter(|r| scopes.value(r, "credential_id") == &text(credential))
                            .map(|r| string(scopes.value(r, "scope")).to_owned())
                            .collect();
                        let actual: Vec<String> =
                            serde_json::from_str(string(b.value(&row, "scope_snapshot"))).unwrap();
                        assert!(actual == expected, "admitted scopes changed");
                    } else {
                        assert!(b.value(&row, "scope_snapshot") == &text("[]"));
                    }
                }
                outcomes.sort();
                let mut expected = if admitted {
                    vec!["admitted".to_string(), outcome.to_string()]
                } else {
                    vec![outcome.to_string()]
                };
                expected.sort();
                assert_eq!(outcomes, expected);
            }
            _ => assert!(a == b, "unapproved control-call table delta: {name}"),
        }
    }
}
async fn checked_read(
    f: &Fixture,
    client: &Client,
    credential: &str,
    name: &str,
    capability: &str,
    input: Value,
) -> Result<Value> {
    let before = f.control()?;
    let business = f.business()?;
    let protection = f.protection()?;
    let result = ok(client, name, input).await?;
    control_call_delta(
        &before,
        &f.control()?,
        credential,
        capability,
        "committed",
        None,
    );
    read_effects(
        &business,
        &f.business()?,
        &protection,
        &f.protection()?,
        name == "workbench_bootstrap_v2",
    );
    Ok(result)
}

fn read_effects(
    business_before: &Snapshot,
    business_after: &Snapshot,
    protection_before: &Snapshot,
    protection_after: &Snapshot,
    bootstrap: bool,
) {
    business_equal(business_before, business_after, None);
    if !bootstrap {
        equal(protection_before, protection_after, true);
        return;
    }
    // This harness has exactly one MCP identity for bootstrap. Only that
    // existing closed row may CAS to active; every other protection cell is
    // immutable. Subsequent active reads must have zero registry change.
    let a = &protection_before.tables["business_participants"];
    let b = &protection_after.tables["business_participants"];
    let mcps: Vec<_> = a
        .rows
        .iter()
        .filter(|r| a.value(r, "process_kind") == &text("mcp"))
        .collect();
    assert_eq!(mcps.len(), 1);
    let old = mcps[0];
    let new = b.by("instance_id", a.value(old, "instance_id"));
    let mut normalized = protection_after.clone();
    if a.value(old, "state") == &text("closed") {
        same_except(
            a,
            b,
            old,
            new,
            &["state", "registered_at", "closed_at"],
            "business_participants",
        );
        assert!(b.value(new, "state") == &text("active"));
        assert!(b.value(new, "closed_at") == &Cell::Null);
        assert!(b.value(new, "registered_at") >= a.value(old, "registered_at"));
        let t = normalized.tables.get_mut("business_participants").unwrap();
        let n = t.rows.iter().position(|r| r == new).unwrap();
        t.rows[n] = old.clone();
        t.rows.sort();
    }
    equal(protection_before, &normalized, true);
}
async fn denied(
    f: &Fixture,
    client: &Client,
    credential: &str,
    input: Value,
    code: &str,
    admitted: bool,
) -> Result {
    let c = f.control()?;
    let b = f.business()?;
    let p = f.protection()?;
    let (failed, body) = call(client, "workbench_idea_create_v1", input).await?;
    assert!(failed, "negative write unexpectedly succeeded");
    assert!(
        body == code || body.starts_with(&format!("{code}:")),
        "negative returned a different error code"
    );
    control_call_delta(
        &c,
        &f.control()?,
        credential,
        "workbench.v1.idea.create",
        if admitted { "failed" } else { "denied" },
        Some(if code == "operation_conflict" {
            "dispatch_aborted"
        } else {
            code
        }),
    );
    business_equal(&b, &f.business()?, None);
    equal(&p, &f.protection()?, true);
    Ok(())
}

fn exact_fields(table: &Table, row: &Row, fields: Vec<(&str, Cell)>, name: &str) {
    assert_eq!(
        table.columns.len(),
        fields.len(),
        "unvalidated new-row column: {name}"
    );
    for (column, value) in fields {
        assert!(
            table.value(row, column) == &value,
            "new-row mismatch: {name}.{column}"
        );
    }
}
fn time_cell(table: &Table, row: &Row, column: &str, before: &Snapshot, after: &Snapshot) -> Cell {
    let value = integer(table.value(row, column));
    assert!(
        (before.observed_ms..=after.observed_ms).contains(&value),
        "timestamp outside explicit call"
    );
    Cell::Integer(value)
}
fn scoped_values(snapshot: &Snapshot, credential: &str) -> String {
    let scopes = &snapshot.tables["credential_scopes"];
    serde_json::to_string(
        &scopes
            .rows
            .iter()
            .filter(|r| scopes.value(r, "credential_id") == &text(credential))
            .map(|r| string(scopes.value(r, "scope")))
            .collect::<Vec<_>>(),
    )
    .unwrap()
}
fn remove_exact(snapshot: &mut Snapshot, name: &str, row: &Row) {
    let t = snapshot.tables.get_mut(name).unwrap();
    let n = t
        .rows
        .iter()
        .position(|r| r == row)
        .expect("expected unique inserted row");
    t.rows.remove(n);
}
fn positive_control_delta(before: &Snapshot, after: &Snapshot, credential: &str, body: &Value) {
    structure(before, after, true);
    let id = body["context"]["operationId"].as_str().unwrap();
    let target = body["ideaId"].as_str().unwrap();
    let generation = body["context"]["storeGeneration"].as_str().unwrap();
    let cap = "workbench.v1.idea.create";
    let mut normalized = after.clone();
    let t = &after.tables["external_operations"];
    let added = old_rows_unchanged(
        &before.tables["external_operations"],
        t,
        "external_operations",
    );
    assert_eq!(added.len(), 1);
    let row = &added[0];
    exact_fields(
        t,
        row,
        vec![
            ("operation_id", text(id)),
            ("credential_id", text(credential)),
            ("actor_id", text(&format!("agent:{credential}"))),
            ("capability_id", text(cap)),
            ("target_type", text("idea")),
            ("target_id", text(target)),
            ("store_generation", text(generation)),
            ("precondition_canonical", text("must_not_exist")),
            (
                "payload_digest",
                text(&format!(
                    "{:x}",
                    Sha256::digest(body.to_string().as_bytes())
                )),
            ),
            ("status", text("committed")),
            ("before_version", Cell::Null),
            ("after_version", Cell::Integer(1)),
            ("error_code", Cell::Null),
            ("replay_disposition", text("terminal")),
            (
                "created_at_ms",
                time_cell(t, row, "created_at_ms", before, after),
            ),
            (
                "updated_at_ms",
                time_cell(t, row, "updated_at_ms", before, after),
            ),
        ],
        "external_operations",
    );
    remove_exact(&mut normalized, "external_operations", row);
    let t = &after.tables["control_events"];
    let added = old_rows_unchanged(&before.tables["control_events"], t, "control_events");
    assert_eq!(added.len(), 1);
    let row = &added[0];
    let prior = &before.tables["control_events"];
    let seq = prior
        .rows
        .iter()
        .map(|r| integer(prior.value(r, "sequence")))
        .max()
        .unwrap_or(0)
        + 1;
    exact_fields(t,row,vec![("id",text(&format!("{id}:idea.created.v1"))),("sequence",Cell::Integer(seq)),("store_generation",text(generation)),("event_type",text("idea.created.v1")),("target_type",text("idea")),("target_id",text(target)),("operation_id",text(id)),("summary",text(&json!({"affectedCount":1,"beforeVersion":null,"afterVersion":1,"status":"committed","targetType":"idea"}).to_string())),("created_at_ms",time_cell(t,row,"created_at_ms",before,after))],"control_events");
    remove_exact(&mut normalized, "control_events", row);
    let t = &after.tables["audit_entries"];
    let added = old_rows_unchanged(&before.tables["audit_entries"], t, "audit_entries");
    assert_eq!(added.len(), 3);
    let row = added
        .iter()
        .find(|r| t.value(r, "operation_id") == &text(id))
        .expect("write has no exact terminal audit");
    assert!(Uuid::parse_str(string(t.value(row, "id"))).is_ok());
    exact_fields(
        t,
        row,
        vec![
            ("id", t.value(row, "id").clone()),
            (
                "created_at_ms",
                time_cell(t, row, "created_at_ms", before, after),
            ),
            ("credential_id", text(credential)),
            ("scope_snapshot", text(&scoped_values(before, credential))),
            ("capability_id", text(cap)),
            ("target_id", text(target)),
            ("operation_id", text(id)),
            ("outcome", text("committed")),
            ("error_code", Cell::Null),
        ],
        "audit_entries",
    );
    remove_exact(&mut normalized, "audit_entries", row);
    control_call_delta(before, &normalized, credential, cap, "committed", None);
}
fn unlock_delta(before: &Snapshot, after: &Snapshot) {
    structure(before, after, true);
    let mut normalized = after.clone();
    let a = &before.tables["control_metadata"];
    let b = &after.tables["control_metadata"];
    assert_eq!((a.rows.len(), b.rows.len()), (1, 1));
    assert!(a.value(&a.rows[0], "locked") == &Cell::Integer(1));
    assert!(b.value(&b.rows[0], "locked") == &Cell::Integer(0));
    assert_eq!(
        integer(b.value(&b.rows[0], "policy_version")),
        integer(a.value(&a.rows[0], "policy_version")) + 1
    );
    time_cell(b, &b.rows[0], "updated_at_ms", before, after);
    same_except(
        a,
        b,
        &a.rows[0],
        &b.rows[0],
        &["locked", "policy_version", "updated_at_ms"],
        "control_metadata",
    );
    normalized
        .tables
        .insert("control_metadata".into(), a.clone());
    let t = &after.tables["audit_entries"];
    let added = old_rows_unchanged(&before.tables["audit_entries"], t, "audit_entries");
    assert_eq!(added.len(), 1);
    let row = &added[0];
    assert!(Uuid::parse_str(string(t.value(row, "id"))).is_ok());
    exact_fields(
        t,
        row,
        vec![
            ("id", t.value(row, "id").clone()),
            (
                "created_at_ms",
                time_cell(t, row, "created_at_ms", before, after),
            ),
            ("credential_id", Cell::Null),
            ("scope_snapshot", text("[]")),
            ("capability_id", text("workbench.v1.control.unlock")),
            ("target_id", Cell::Null),
            ("operation_id", Cell::Null),
            ("outcome", text("committed")),
            ("error_code", Cell::Null),
        ],
        "audit_entries",
    );
    remove_exact(&mut normalized, "audit_entries", row);
    equal(before, &normalized, true);
}

async fn permission_case(kind: &str) -> Result {
    for rollback in [false, true] {
        let mut f = Fixture::new()?;
        let gui = gui(&f.root)?;
        let control = ControlStore::open_test_root(&f.root)?;
        let scopes = if kind == "readonly" {
            vec![Scope::Read]
        } else {
            vec![Scope::Read, Scope::Business]
        };
        let bad = control.issue_credential("BR22 negative", &scopes, 1)?;
        let good = control.issue_credential("BR22 positive", &[Scope::Read, Scope::Business], 1)?;
        let bad_client = client(&f.root, &bad.token, "negative").await?;
        let good_client = client(&f.root, &good.token, "positive").await?;
        ok(&bad_client, "workbench_bootstrap_v2", json!({})).await?;
        ok(&good_client, "workbench_bootstrap_v2", json!({})).await?;
        let (request, source, safety) = prepare(&gui, &f)?;
        match kind {
            "revoked" => control.revoke(&bad.credential_id)?,
            "expired" => {
                Connection::open(control.database_path())?.execute(
                    "UPDATE credentials SET expires_at_ms=0 WHERE id=?1",
                    [&bad.credential_id],
                )?;
            }
            "locked" => control.set_locked(true)?,
            "readonly" => {}
            _ => unreachable!(),
        }
        let _restore = execute_restore(&f, &gui, &request, &source, &safety, rollback)?;
        let current = generation(&f.business()?);
        let code = match kind {
            "revoked" => "credential_revoked",
            "expired" => "credential_expired",
            "readonly" => "scope_denied",
            _ => "workbench_locked",
        };
        denied(
            &f,
            &bad_client,
            &bad.credential_id,
            idea(&current),
            code,
            false,
        )
        .await?;
        if kind == "locked" {
            let before = f.control()?;
            control.set_locked(false)?;
            unlock_delta(&before, &f.control()?);
        }
        // Effective positive control, using a separate valid credential in the
        // same restored root. This call is outside the pure-restore baseline.
        let before = f.business()?;
        let before_control = f.control()?;
        let body = idea(&current);
        ok(&good_client, "workbench_idea_create_v1", body.clone()).await?;
        positive_control_delta(&before_control, &f.control()?, &good.credential_id, &body);
        let after = f.business()?;
        let a = &before.tables["store_metadata"];
        let b = &after.tables["store_metadata"];
        assert_eq!(
            integer(b.value(&b.rows[0], "commit_seq")),
            integer(a.value(&a.rows[0], "commit_seq")) + 1
        );
        bad_client.cancel().await?;
        good_client.cancel().await?;
        gui.shutdown()?;
        f.success = true;
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn security_3c2_revoked_credential_never_returns_after_success_or_rollback() -> Result {
    permission_case("revoked").await
}
#[tokio::test(flavor = "multi_thread")]
async fn security_3c2_expired_credential_never_returns_after_success_or_rollback() -> Result {
    permission_case("expired").await
}
#[tokio::test(flavor = "multi_thread")]
async fn security_3c2_readonly_scope_never_expands_after_success_or_rollback() -> Result {
    permission_case("readonly").await
}
#[tokio::test(flavor = "multi_thread")]
async fn security_3c2_lock_never_reverts_after_success_or_rollback() -> Result {
    permission_case("locked").await
}

async fn history_case(rollback: bool) -> Result {
    let mut f = Fixture::new()?;
    let gui = gui(&f.root)?;
    let control = ControlStore::open_test_root(&f.root)?;
    let issued = control.issue_credential("BR22 history", &[Scope::Read, Scope::Business], 1)?;
    let client = client(&f.root, &issued.token, "history").await?;
    let mut token = issued.token.clone();
    let auth = control.authenticate_token(&mut token)?;
    let mut previous: Option<Snapshot> = None;
    for _round in 0..2 {
        let boot = ok(&client, "workbench_bootstrap_v2", json!({})).await?;
        let old_generation = boot["storeGeneration"].as_str().unwrap();
        // These control operations/events are newer than the source backup.
        // A successful restore removes their business writes, not their
        // independent security ledger or generation-bound replay decisions.
        let (mut request, source, _) = prepare(&gui, &f)?;
        let committed = idea(old_generation);
        ok(&client, "workbench_idea_create_v1", committed.clone()).await?;
        let mut failed = idea(old_generation);
        failed["ideaId"] = committed["ideaId"].clone();
        assert!(
            call(&client, "workbench_idea_create_v1", failed.clone())
                .await?
                .0
        );
        let mut old = vec![committed, failed];
        for status in ["prepared", "result_unknown"] {
            let body = idea(old_generation);
            let id = body["context"]["operationId"].as_str().unwrap();
            control.prepare_operation(
                &auth,
                NewOperation {
                    operation_id: id,
                    capability_id: "workbench.v1.idea.create",
                    target_type: "idea",
                    target_id: body["ideaId"].as_str().unwrap(),
                    store_generation: old_generation,
                    precondition: "must_not_exist",
                    payload_canonical: &body.to_string(),
                },
            )?;
            if status == "result_unknown" {
                control.settle_operation(id, status, None, None, None, None)?;
            }
            old.push(body);
        }
        for (body, status) in
            old.iter()
                .zip(["committed", "explicit_failed", "prepared", "result_unknown"])
        {
            assert_eq!(
                control
                    .operation_get(body["context"]["operationId"].as_str().unwrap())?
                    .unwrap()
                    .status,
                status
            );
        }
        let old_boot = ok(&client, "workbench_bootstrap_v2", json!({})).await?;
        let cursor = old_boot["eventCursor"].as_str().unwrap().to_string();
        let sequence = old_boot["snapshotBoundary"]["sequence"].as_i64().unwrap();
        let safety = f.business()?;
        // The real preview binds the current business snapshot. Writes made
        // after the source backup therefore require a fresh preview, not a
        // bypass of RestorePreviewStale.
        request.preview_token = gui
            .service()?
            .preview_restore_backup_v1(&PreviewRestoreBackupV1Request {
                schema_version: 1,
                backup_id: request.backup_id.clone(),
                artifact_digest: request.artifact_digest.clone(),
                store_generation: request.store_generation.clone(),
            })?
            .preview_token;
        let mut restore = execute_restore(&f, &gui, &request, &source, &safety, rollback)?;
        if let Some(previous) = &previous {
            for name in [
                "protection_operations",
                "restore_attempts",
                "maintenance_sessions",
                "maintenance_participant_acks",
                "protection_audit",
                "backup_artifacts",
            ] {
                old_rows_unchanged(&previous.tables[name], &f.protection()?.tables[name], name);
            }
        }
        let fresh = checked_read(
            &f,
            &client,
            &issued.credential_id,
            "workbench_bootstrap_v2",
            "workbench.v2.bootstrap",
            json!({}),
        )
        .await?;
        let new_generation = fresh["storeGeneration"].as_str().unwrap();
        assert!(fresh["snapshotBoundary"]["sequence"].as_i64().unwrap() >= sequence);
        let events = checked_read(
            &f,
            &client,
            &issued.credential_id,
            "workbench_control_events_poll_v2",
            "workbench.v2.control.events.poll",
            json!({"cursor":cursor,"limit":100}),
        )
        .await?;
        assert!(events["events"].as_array().unwrap().is_empty());
        if rollback {
            assert_eq!(events["status"], "ok");
            assert_eq!(new_generation, old_generation);
        } else {
            assert_eq!(events["status"], "resync_required");
            assert_eq!(events["reason"], "store_generation_changed");
            for body in &old {
                denied(
                    &f,
                    &client,
                    &issued.credential_id,
                    body.clone(),
                    "store_generation_mismatch",
                    true,
                )
                .await?;
                let mut rebound = body.clone();
                rebound["context"]["storeGeneration"] = json!(new_generation);
                denied(
                    &f,
                    &client,
                    &issued.credential_id,
                    rebound,
                    "operation_conflict",
                    true,
                )
                .await?;
            }
            for body in &old {
                let result = checked_read(
                    &f,
                    &client,
                    &issued.credential_id,
                    "workbench_operation_get_v1",
                    "workbench.v1.operation.get",
                    json!({"operationId":body["context"]["operationId"]}),
                )
                .await?;
                assert_eq!(result["storeGeneration"], old_generation);
                if matches!(
                    result["status"].as_str(),
                    Some("prepared" | "result_unknown")
                ) {
                    assert_eq!(
                        result["replayDisposition"],
                        "replay_forbidden_generation_changed"
                    );
                }
            }
        }
        let positive = idea(new_generation);
        let control_before = f.control()?;
        ok(&client, "workbench_idea_create_v1", positive.clone()).await?;
        positive_control_delta(
            &control_before,
            &f.control()?,
            &issued.credential_id,
            &positive,
        );
        let new_events = checked_read(
            &f,
            &client,
            &issued.credential_id,
            "workbench_control_events_poll_v2",
            "workbench.v2.control.events.poll",
            json!({"cursor":fresh["eventCursor"],"limit":100}),
        )
        .await?;
        assert_eq!(new_events["status"], "ok");
        let returned = new_events["events"].as_array().unwrap();
        assert_eq!(returned.len(), 1);
        assert_eq!(
            returned[0]["operationId"],
            positive["context"]["operationId"]
        );
        assert_eq!(returned[0]["storeGeneration"], new_generation);
        assert!(new_events["nextSequence"].as_i64().unwrap() > sequence);
        let p = f.protection()?;
        let c = f.control()?;
        let b = f.business()?;
        restore.finish()?;
        equal(&p, &f.protection()?, true);
        equal(&c, &f.control()?, true);
        business_equal(&b, &f.business()?, None);
        previous = Some(p);
    }
    client.cancel().await?;
    gui.shutdown()?;
    f.success = true;
    Ok(())
}
#[tokio::test(flavor = "multi_thread")]
async fn security_3c2_two_successes_preserve_security_old_operations_and_cursor() -> Result {
    history_case(false).await
}
#[tokio::test(flavor = "multi_thread")]
async fn security_3c2_two_rollbacks_preserve_security_history_and_same_generation_cursor() -> Result
{
    history_case(true).await
}

#[test]
fn security_3c2_snapshot_oracle_detects_hidden_fields_and_unknown_tables() -> Result {
    let mut f = Fixture::new()?;
    let _ = ControlStore::open_test_root(&f.root)?;
    let control = ControlStore::open_test_root(&f.root)?;
    control.issue_credential("synthetic oracle", &[Scope::Read], 1)?;
    let original = f.control()?;
    for column in [
        "token_digest",
        "expires_at_ms",
        "security_invalidated_at_ms",
    ] {
        let mut changed = original.clone();
        let t = changed.tables.get_mut("credentials").unwrap();
        let index = t.column(column);
        t.rows[0][index] = text("synthetic-mutant");
        assert!(std::panic::catch_unwind(|| equal(&original, &changed, true)).is_err());
    }
    let mut changed = original.clone();
    changed.tables.insert(
        "unexpected_table".into(),
        Table {
            columns: vec![],
            rows: vec![],
        },
    );
    assert!(std::panic::catch_unwind(|| equal(&original, &changed, true)).is_err());
    f.success = true;
    Ok(())
}

#[test]
fn security_3c2_protection_oracle_rejects_old_audit_and_terminal_secret_mutations() -> Result {
    let mut f = Fixture::new()?;
    let gui = gui(&f.root)?;
    ControlStore::open_test_root(&f.root)?;
    let (request, source, safety) = prepare(&gui, &f)?;
    let before = f.protection()?;
    let _restore = execute_restore(&f, &gui, &request, &source, &safety, false)?;
    let after = f.protection()?;
    let mut changed = after.clone();
    let original = &before.tables["protection_audit"].rows[0];
    let t = changed.tables.get_mut("protection_audit").unwrap();
    let n = t.rows.iter().position(|r| r == original).unwrap();
    let c = t.column("impact_canonical");
    t.rows[n][c] = text("synthetic-mutant");
    assert!(
        std::panic::catch_unwind(|| protection_delta(&before, &changed, &request, false)).is_err()
    );
    for (name, column) in [
        ("maintenance_sessions", "leader_lease_token"),
        ("protection_operations", "result_canonical"),
        ("maintenance_participant_acks", "process_start_nonce"),
        ("restore_attempts", "artifact_digest"),
    ] {
        let mut changed = after.clone();
        let t = changed.tables.get_mut(name).unwrap();
        let index = t.column(column);
        t.rows[0][index] = text("synthetic-mutant");
        assert!(std::panic::catch_unwind(|| equal(&after, &changed, true)).is_err());
    }
    let mut changed = after.clone();
    changed
        .tables
        .get_mut("backup_artifacts")
        .unwrap()
        .columns
        .push("unexpected_column".into());
    assert!(std::panic::catch_unwind(|| structure(&after, &changed, true)).is_err());
    let business = f.business()?;
    let mut written = business.clone();
    let t = written.tables.get_mut("store_metadata").unwrap();
    let c = t.column("commit_seq");
    t.rows[0][c] = Cell::Integer(integer(&t.rows[0][c]) + 1);
    assert!(
        std::panic::catch_unwind(|| read_effects(&business, &written, &after, &after, false))
            .is_err()
    );
    let mut written = after.clone();
    let t = written.tables.get_mut("maintenance_sessions").unwrap();
    let c = t.column("leader_lease_token");
    t.rows[0][c] = text("synthetic-mutant");
    assert!(std::panic::catch_unwind(|| read_effects(
        &business, &business, &after, &written, false
    ))
    .is_err());
    gui.shutdown()?;
    f.success = true;
    Ok(())
}
