use super::*;
use crate::data::idea_attachments::{synthetic_png_bytes, UploadIdeaImageV1Request};
use crate::data::ideas::IdeaPayload;
use crate::data::store::{StoreBootstrap, TestStoreRoot};

fn fixture() -> (TestStoreRoot, D2Service) {
    let root = TestStoreRoot::new();
    let store = StoreBootstrap::open_for_test(&root).unwrap();
    (root, D2Service::from_store(store))
}

#[test]
#[ignore = "isolated OS fcntl probe child"]
#[cfg(all(unix, feature = "mcp-test-support"))]
fn backup_main_lock_probe_child() {
    use std::os::fd::AsRawFd;
    let path = PathBuf::from(std::env::var("JISI_MAIN_LOCK_PROBE_PATH").unwrap());
    let start: i64 = std::env::var("JISI_MAIN_LOCK_PROBE_START")
        .unwrap()
        .parse()
        .unwrap();
    let length: i64 = std::env::var("JISI_MAIN_LOCK_PROBE_LENGTH")
        .unwrap()
        .parse()
        .unwrap();
    let file = File::options().read(true).write(true).open(path).unwrap();
    let mut lock: libc::flock = unsafe { std::mem::zeroed() };
    lock.l_type = libc::F_WRLCK as _;
    lock.l_whence = libc::SEEK_SET as _;
    lock.l_start = start as _;
    lock.l_len = length as _;
    let acquired = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETLK, &lock) } == 0;
    eprintln!("fcntl exclusive acquired={acquired}, start={start}, length={length}");
    std::process::exit(if acquired { 0 } else { 2 });
}

#[test]
#[cfg(all(unix, feature = "mcp-test-support"))]
fn backup_public_checkpoint_preserves_sqlite_main_shared_lock() {
    let root = tempfile::tempdir().unwrap().keep();
    eprintln!("main lock retained root: {}", root.display());
    let service = StoreBootstrap::open_for_mcp_test(&root).unwrap();
    let request = CreateManualBackupV1Request {
        schema_version: 1,
        operation_id: Uuid::new_v4().to_string(),
        store_generation: service.store_generation().unwrap(),
    };
    service
        .create_manual_backup_v1_for_actor(&request, "synthetic-owner")
        .unwrap();
    let protection = ProtectionStore::open(&root).unwrap();
    protection
        .connection
        .execute_batch("BEGIN; SELECT * FROM protection_metadata;")
        .unwrap();
    let probe = |label: &str, path: &Path, start: i64, length: i64| {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "data::protection::tests::backup_main_lock_probe_child",
                "--ignored",
                "--nocapture",
            ])
            .env("JISI_MAIN_LOCK_PROBE_PATH", path)
            .env("JISI_MAIN_LOCK_PROBE_START", start.to_string())
            .env("JISI_MAIN_LOCK_PROBE_LENGTH", length.to_string())
            .output()
            .unwrap();
        write_synced(&root.join(format!("{label}.stderr")), &output.stderr).unwrap();
        eprintln!("{label}: exit={:?}", output.status.code());
        output.status.code().unwrap()
    };
    let main = protection.root.join("protection.sqlite3");
    let shm = protection.root.join("protection.sqlite3-shm");
    assert_eq!(probe("before-main", &main, 0x40000002, 510), 2);
    assert_eq!(probe("before-shm", &shm, 120, 8), 2);
    // Keep a same-process SQLite read transaction across the real public
    // backup. It remains logically SHARED even after another connection's
    // checkpoint; the shm read lock is a separate control oracle.
    let result = service.create_manual_backup_v1_for_actor(&request, "synthetic-owner");
    assert!(
        result.is_ok(),
        "public terminal replay must reach its successful checkpoint"
    );
    eprintln!(
        "public backup result: {:?}",
        result
            .as_ref()
            .map(|r| &r.backup.backup_id)
            .map_err(|e| &e.code)
    );
    assert_eq!(
        probe("after-shm", &shm, 120, 8),
        2,
        "WAL shm lock must remain held"
    );
    assert_eq!(
        probe("after-main", &main, 0x40000002, 510),
        2,
        "checkpoint must not close an extra main-inode FD and release SQLite SHARED locks"
    );
}

#[test]
fn backup_sqlite_main_sync_unavailable_vfs_fails_closed() {
    let connection = Connection::open_in_memory().unwrap();
    connection
        .execute_batch("CREATE TABLE sample(value INTEGER); INSERT INTO sample VALUES(1)")
        .unwrap();
    assert_eq!(
        sync_protection_main(&connection).unwrap_err().code,
        ErrorCode::StorageUnavailable
    );
    assert_eq!(
        connection
            .query_row("SELECT value FROM sample", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1,
        "helper must not close SQLite-owned handle on error"
    );
}

#[test]
fn backup_busy_budget_real_lock_bounded_and_unlock() {
    for (hold, must_fail) in [
        (Duration::from_secs(11), true),
        (Duration::from_millis(100), false),
    ] {
        let root = tempfile::tempdir().unwrap().keep();
        eprintln!("backup contention retained root: {}", root.display());
        let source_path = root.join("source.sqlite3");
        let source = Connection::open(&source_path).unwrap();
        source
            .execute_batch("CREATE TABLE sample(value INTEGER); INSERT INTO sample VALUES(1);")
            .unwrap();
        source.busy_timeout(Duration::ZERO).unwrap();
        let (locked_tx, locked_rx) = std::sync::mpsc::channel();
        let writer = std::thread::spawn(move || {
            let connection = Connection::open(source_path).unwrap();
            connection
                .execute_batch("BEGIN EXCLUSIVE; UPDATE sample SET value=2;")
                .unwrap();
            locked_tx.send(()).unwrap();
            std::thread::sleep(hold);
            connection.execute_batch("COMMIT").unwrap();
        });
        locked_rx.recv().unwrap();
        let mut destination = Connection::open(root.join("candidate.sqlite3")).unwrap();
        destination.busy_timeout(Duration::ZERO).unwrap();
        let backup = Backup::new(&source, &mut destination).unwrap();
        let started = std::time::Instant::now();
        let result = online_backup_to_completion(&backup);
        let elapsed = started.elapsed();
        drop(backup);
        writer.join().unwrap();
        if must_fail {
            assert!(result.is_err(), "persistent real BUSY must exhaust its budget, not wait for late unlock: {elapsed:?}");
            assert!(
                elapsed < Duration::from_millis(10_500),
                "contention budget must be bounded: {elapsed:?}"
            );
        } else {
            result.unwrap();
            assert_eq!(
                destination
                    .query_row("SELECT value FROM sample", [], |row| row.get::<_, i64>(0))
                    .unwrap(),
                2
            );
        }
    }
}

#[test]
fn backup_locked_shared_destination_exact_rc262_and_source_busy_control() {
    let root = tempfile::tempdir().unwrap().keep();
    eprintln!("BR02 LOCKED retained root {}", root.display());
    let source = Connection::open(root.join("source.sqlite3")).unwrap();
    source
        .execute_batch("CREATE TABLE sample(value INTEGER); INSERT INTO sample VALUES(1);")
        .unwrap();
    source.busy_timeout(Duration::ZERO).unwrap();
    let source_before = fs::read(root.join("source.sqlite3")).unwrap();
    let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE
        | rusqlite::OpenFlags::SQLITE_OPEN_CREATE
        | rusqlite::OpenFlags::SQLITE_OPEN_SHARED_CACHE;
    let path = root.join("destination.sqlite3");
    let mut destination = Connection::open_with_flags(&path, flags).unwrap();
    destination
        .execute_batch("CREATE TABLE sample(value INTEGER); INSERT INTO sample VALUES(9);")
        .unwrap();
    destination.busy_timeout(Duration::ZERO).unwrap();
    let reader = Connection::open_with_flags(&path, flags).unwrap();
    reader.busy_timeout(Duration::ZERO).unwrap();
    reader.execute_batch("BEGIN;").unwrap();
    assert_eq!(
        reader
            .query_row("SELECT value FROM sample", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        9
    );
    let backup = Backup::new(&source, &mut destination).unwrap();
    match backup.step(1) {
        Err(rusqlite::Error::SqliteFailure(error, _)) => {
            assert_eq!(error.code, rusqlite::ErrorCode::DatabaseLocked);
            assert_eq!(error.extended_code, 262);
            eprintln!(
                "BR02 actual step error code={:?} extended={}",
                error.code, error.extended_code
            );
        }
        other => panic!("expected real SQLITE_LOCKED_SHAREDCACHE 262, got {other:?}"),
    }
    drop(backup);
    assert_eq!(
        reader
            .query_row("SELECT value FROM sample", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        9
    );
    let backup = Backup::new(&source, &mut destination).unwrap();
    let started = std::time::Instant::now();
    let error = online_backup_to_completion(&backup).unwrap_err();
    assert_eq!(error.code, ErrorCode::StorageUnavailable);
    assert!(started.elapsed() < Duration::from_secs(10));
    eprintln!(
        "BR02 original helper code={:?}, elapsed={:?}",
        error.code,
        started.elapsed()
    );
    drop(backup);
    assert_eq!(
        destination
            .query_row("SELECT value FROM sample", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        9
    );
    reader.execute_batch("ROLLBACK;").unwrap();
    let backup = Backup::new(&source, &mut destination).unwrap();
    online_backup_to_completion(&backup).unwrap();
    drop(backup);
    assert_eq!(
        destination
            .query_row("SELECT value FROM sample", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert_eq!(
        fs::read(root.join("source.sqlite3")).unwrap(),
        source_before
    );
    assert_eq!(
        source
            .query_row("SELECT value FROM sample", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
    source
        .execute_batch("BEGIN IMMEDIATE; UPDATE sample SET value=2;")
        .unwrap();
    let backup = Backup::new(&source, &mut destination).unwrap();
    assert!(
        matches!(backup.step(1).unwrap(), rusqlite::backup::StepResult::Busy),
        "fixed bundled source write transaction is BUSY, not a fabricated LOCKED enum"
    );
    drop(backup);
    source.execute_batch("ROLLBACK;").unwrap();
    assert_eq!(
        source
            .query_row("SELECT value FROM sample", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert_eq!(
        destination
            .query_row("SELECT value FROM sample", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert_eq!(
        fs::read(root.join("source.sqlite3")).unwrap(),
        source_before
    );
    eprintln!("BR02 unlocked helper dest=1/source=1, source bytes unchanged; source-write step=Busy; precise StepResult::Locked(6) remains untriggered");
}

#[test]
#[cfg(feature = "mcp-test-support")]
fn backup_manifest_exact_legacy_empty_assets_and_new_v2_closed_fields() {
    let root = tempfile::tempdir().unwrap().keep();
    eprintln!("manifest compatibility retained root: {}", root.display());
    let service = StoreBootstrap::open_for_mcp_test(&root).unwrap();
    let created = service
        .create_manual_backup_v1(&CreateManualBackupV1Request {
            schema_version: 1,
            operation_id: Uuid::new_v4().to_string(),
            store_generation: service.store_generation().unwrap(),
        })
        .unwrap();
    let store = ProtectionStore::open(&root).unwrap();
    let id = &created.backup.backup_id;
    let directory = store.root.join("backups").join(id);
    let path = directory.join("manifest.json");
    let original: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(
        original.get("assets"),
        Some(&json!([])),
        "new v2 explicitly serializes empty assets"
    );
    let bind = |mut value: Value| {
        value.as_object_mut().unwrap().remove("artifactDigest");
        let digest = canonical_digest(&value).unwrap();
        value["artifactDigest"] = json!(digest);
        fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
        store.connection.execute("UPDATE backup_artifacts SET artifact_digest=?1,manifest_digest=?1 WHERE backup_id=?2",params![digest,id]).unwrap();
        value
    };
    // These are raw representation/catalog binding compatibility fixtures,
    // not a claim that a rewritten v8 artifact is historical v7 data.
    for version in [1, 2] {
        let mut legacy = original.clone();
        legacy["manifestVersion"] = json!(version);
        legacy["artifactFormatVersion"] = json!(version);
        legacy.as_object_mut().unwrap().remove("assets");
        let legacy = bind(legacy);
        let before = fs::read(&path).unwrap();
        let summary = query_summary(&store.connection, id).unwrap().unwrap();
        let manifest = bound_candidate_manifest(
            &store,
            &summary,
            &directory,
            &service.store_generation().unwrap(),
            None,
        )
        .unwrap()
        .unwrap();
        assert!(manifest.legacy_empty_assets_omitted);
        assert_eq!(
            manifest.artifact_digest,
            legacy["artifactDigest"].as_str().unwrap()
        );
        assert_eq!(
            fs::read(&path).unwrap(),
            before,
            "read preserves exact historical selfdigest representation"
        );
        let mut mixed = legacy.clone();
        mixed["assets"] = json!([]);
        fs::write(&path, serde_json::to_vec(&mixed).unwrap()).unwrap();
        assert!(
            backup_files::read_manifest(&path).is_err(),
            "explicit [] cannot borrow omit-assets digest"
        );
    }
    let mut unknown = original.clone();
    unknown["unknownField"] = json!(true);
    bind(unknown);
    assert!(
        backup_files::read_manifest(&path).is_err(),
        "even matching digest does not admit unknown fields"
    );
    let mut missing = original.clone();
    missing
        .as_object_mut()
        .unwrap()
        .remove("purposeOperationId");
    bind(missing);
    assert!(
        backup_files::read_manifest(&path).is_err(),
        "nullable binding is not an optional field"
    );
    bind(original);
    assert!(
        !backup_files::read_manifest(&path)
            .unwrap()
            .legacy_empty_assets_omitted
    );
}

#[test]
#[cfg(feature = "mcp-test-support")]
fn backup_twenty_online_snapshots_four_committed_ledger_conditions() {
    for condition in [
        "quiet",
        "just_committed",
        "uncommitted",
        "continuous_commits",
    ] {
        let root = tempfile::tempdir().unwrap().keep();
        eprintln!("20 snapshot {condition} retained root: {}", root.display());
        let service = StoreBootstrap::open_for_mcp_test(&root).unwrap();
        let path = root.join("data/workbench.sqlite3");
        let facts = snapshot_facts(&service.store.connection).unwrap();
        let ledger = std::sync::Arc::new(std::sync::Mutex::new(vec![(
            facts.generation,
            facts.commit_seq,
            facts.digest,
            facts.counts,
        )]));
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let commits = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let writer = if condition == "continuous_commits" {
            let ledger = ledger.clone();
            let path = path.clone();
            let stop = stop.clone();
            let commits = commits.clone();
            Some(std::thread::spawn(move || {
                let connection = Connection::open(path).unwrap();
                connection.busy_timeout(Duration::from_secs(1)).unwrap();
                while !stop.load(std::sync::atomic::Ordering::Acquire) {
                    connection.execute_batch("BEGIN IMMEDIATE; UPDATE store_metadata SET commit_seq=commit_seq+1 WHERE id=1;").unwrap();
                    let facts = snapshot_facts(&connection).unwrap();
                    connection.execute_batch("COMMIT").unwrap();
                    ledger.lock().unwrap().push((
                        facts.generation,
                        facts.commit_seq,
                        facts.digest,
                        facts.counts,
                    ));
                    commits.fetch_add(1, std::sync::atomic::Ordering::Release);
                    std::thread::yield_now();
                }
            }))
        } else {
            None
        };
        let writer_connection = Connection::open(&path).unwrap();
        let mut artifacts = Vec::new();
        let mut intervals = Vec::new();
        for round in 0..5 {
            if condition == "just_committed" {
                writer_connection.execute_batch("BEGIN IMMEDIATE; UPDATE store_metadata SET commit_seq=commit_seq+1 WHERE id=1; COMMIT;").unwrap();
                let facts = snapshot_facts(&writer_connection).unwrap();
                ledger.lock().unwrap().push((
                    facts.generation,
                    facts.commit_seq,
                    facts.digest,
                    facts.counts,
                ));
            }
            if condition == "uncommitted" {
                writer_connection
                    .execute_batch(
                        "BEGIN IMMEDIATE; UPDATE store_metadata SET commit_seq=999999 WHERE id=1;",
                    )
                    .unwrap();
            }
            let begin_seq = service
                .store
                .connection
                .query_row(
                    "SELECT commit_seq FROM store_metadata WHERE id=1",
                    [],
                    |r| r.get::<_, i64>(0),
                )
                .unwrap();
            let gate = if condition == "continuous_commits" {
                let probe = crate::data::s1_io_probe::install(&root, "manual_backup");
                let commits = commits.clone();
                Some(std::thread::spawn(move || {
                    probe.observed.wait();
                    let before = commits.load(std::sync::atomic::Ordering::Acquire);
                    let deadline = std::time::Instant::now() + Duration::from_secs(5);
                    while commits.load(std::sync::atomic::Ordering::Acquire) == before {
                        assert!(
                            std::time::Instant::now() < deadline,
                            "writer must actually commit while this backup is admitted"
                        );
                        std::thread::yield_now();
                    }
                    let after = commits.load(std::sync::atomic::Ordering::Acquire);
                    probe.resume.wait();
                    (before, after)
                }))
            } else {
                None
            };
            let result = service
                .create_manual_backup_v1(&CreateManualBackupV1Request {
                    schema_version: 1,
                    operation_id: Uuid::new_v4().to_string(),
                    store_generation: service.store_generation().unwrap(),
                })
                .unwrap();
            let end_seq = service
                .store
                .connection
                .query_row(
                    "SELECT commit_seq FROM store_metadata WHERE id=1",
                    [],
                    |r| r.get::<_, i64>(0),
                )
                .unwrap();
            let during = gate.map(|gate| gate.join().unwrap());
            let directory = root
                .join("protection/backups")
                .join(&result.backup.backup_id);
            let manifest = backup_files::read_manifest(&directory.join("manifest.json")).unwrap();
            let candidate = open_read_only(&directory.join("business.sqlite3")).unwrap();
            assert_eq!(
                candidate
                    .query_row(
                        "SELECT count(*) FROM store_metadata WHERE commit_seq=999999",
                        [],
                        |r| r.get::<_, i64>(0)
                    )
                    .unwrap(),
                0
            );
            verify_business_database(
                &directory.join("business.sqlite3"),
                &manifest,
                Some(&service.store.connection),
                None,
            )
            .unwrap();
            artifacts.push((
                manifest.source_store_generation,
                manifest.source_commit_seq,
                manifest.business_digest,
                manifest.counts,
            ));
            assert!(
                (begin_seq..=end_seq).contains(&manifest.source_commit_seq),
                "each candidate must lie within its own committed begin/end interval"
            );
            if let Some((before, after)) = during {
                assert!(after > before);
            }
            intervals.push(json!({"round":round,"beginCommitSeq":begin_seq,"endCommitSeq":end_seq,"commitsDuringAdmittedBackup":during}));
            if condition == "uncommitted" {
                writer_connection.execute_batch("ROLLBACK").unwrap();
            }
            if condition == "just_committed" && round == 0 {
                let negative = root.join("main-copy-negative.sqlite3");
                fs::copy(&path, &negative).unwrap();
                let original =
                    backup_files::read_manifest(&directory.join("manifest.json")).unwrap();
                assert!(
                    verify_business_database(&negative, &original, None, None).is_err(),
                    "main alone cannot stand in for its WAL committed snapshot"
                );
            }
        }
        stop.store(true, std::sync::atomic::Ordering::Release);
        if let Some(writer) = writer {
            writer.join().unwrap();
        }
        let ledger = ledger.lock().unwrap();
        assert_eq!(artifacts.len(), 5);
        for artifact in &artifacts {
            assert!(
                ledger.contains(artifact),
                "Online Backup must equal one complete committed ledger"
            );
        }
        write_synced(&root.join("snapshot-oracle.json"),&serde_json::to_vec(&json!({"condition":condition,"snapshots":artifacts.len(),"allowedCommittedLedgers":ledger.len(),"intervals":intervals,"uncommittedSentinels":0})).unwrap()).unwrap();
    }
}

#[test]
#[cfg(feature = "mcp-test-support")]
fn backup_manual_original_prepared_staging_resumes_same_binding() {
    let root = tempfile::tempdir().unwrap().keep();
    eprintln!("manual prepared retained root: {}", root.display());
    let service = crate::data::store::StoreBootstrap::open_for_mcp_test(&root).unwrap();
    let request = CreateManualBackupV1Request {
        schema_version: 1,
        operation_id: Uuid::new_v4().to_string(),
        store_generation: service.store_generation().unwrap(),
    };
    let initial = service
        .create_manual_backup_v1_for_actor(&request, "synthetic-owner")
        .unwrap();
    let id = initial.backup.backup_id;
    let store = ProtectionStore::open(&root).unwrap();
    store.connection.execute("UPDATE protection_operations SET outcome='prepared',result_canonical=NULL,finished_at=NULL WHERE operation_id=?1", [&request.operation_id]).unwrap();
    store
        .connection
        .execute(
            "DELETE FROM protection_audit WHERE operation_id=?1",
            [&request.operation_id],
        )
        .unwrap();
    store
        .connection
        .execute(
            "UPDATE backup_artifacts SET storage_state='staging' WHERE backup_id=?1",
            [&id],
        )
        .unwrap();
    fs::rename(
        store.root.join("backups").join(&id),
        store
            .root
            .join(".staging")
            .join(format!("{}-{id}", request.operation_id)),
    )
    .unwrap();
    checkpoint(&store.connection, &store.root).unwrap();
    assert_eq!(
        service
            .create_manual_backup_v1_for_actor(&request, "synthetic-other")
            .unwrap_err()
            .code,
        ErrorCode::OperationConflict
    );
    let resumed = service
        .create_manual_backup_v1_for_actor(&request, "synthetic-owner")
        .unwrap();
    assert_eq!(resumed.backup.backup_id, id);
    assert!(resumed.replayed);
    assert_eq!(
        store
            .connection
            .query_row(
                "SELECT count(*) FROM protection_audit WHERE operation_id=?1",
                [&request.operation_id],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        1
    );
}

#[test]
#[cfg(feature = "mcp-test-support")]
fn backup_unverified_final_is_unknown_without_self_publication() {
    let root = tempfile::tempdir().unwrap().keep();
    eprintln!("unverified final retained root: {}", root.display());
    let service = StoreBootstrap::open_for_mcp_test(&root).unwrap();
    let request = CreateManualBackupV1Request {
        schema_version: 1,
        operation_id: Uuid::new_v4().to_string(),
        store_generation: service.store_generation().unwrap(),
    };
    let initial = service
        .create_manual_backup_v1_for_actor(&request, "synthetic-owner")
        .unwrap();
    let store = ProtectionStore::open(&root).unwrap();
    store.connection.execute("UPDATE protection_operations SET outcome='prepared',result_canonical=NULL,finished_at=NULL WHERE operation_id=?1",[&request.operation_id]).unwrap();
    store
        .connection
        .execute(
            "DELETE FROM protection_audit WHERE operation_id=?1",
            [&request.operation_id],
        )
        .unwrap();
    store.connection.execute("UPDATE backup_artifacts SET validation_status='unverified',storage_state='staging' WHERE backup_id=?1",[&initial.backup.backup_id]).unwrap();
    let manifest = store
        .root
        .join("backups")
        .join(&initial.backup.backup_id)
        .join("manifest.json");
    let before = file_sha256(&manifest).unwrap();
    assert_eq!(
        service
            .create_manual_backup_v1_for_actor(&request, "synthetic-owner")
            .unwrap_err()
            .code,
        ErrorCode::ResultUnknown
    );
    assert_eq!(file_sha256(&manifest).unwrap(), before);
    assert_eq!(
        store
            .connection
            .query_row(
                "SELECT count(*) FROM protection_audit WHERE operation_id=?1",
                [&request.operation_id],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        0
    );
}

#[test]
#[cfg(feature = "mcp-test-support")]
fn backup_prepared_staging_without_manifest_missing_v8_table_never_available() {
    let root = tempfile::tempdir().unwrap().keep();
    eprintln!("missing v8 table S retained root: {}", root.display());
    let service = StoreBootstrap::open_for_mcp_test(&root).unwrap();
    let request = CreateManualBackupV1Request {
        schema_version: 1,
        operation_id: Uuid::new_v4().to_string(),
        store_generation: service.store_generation().unwrap(),
    };
    let initial = service
        .create_manual_backup_v1_for_actor(&request, "synthetic-owner")
        .unwrap();
    let store = ProtectionStore::open(&root).unwrap();
    let id = initial.backup.backup_id;
    let staging = store
        .root
        .join(".staging")
        .join(format!("{}-{id}", request.operation_id));
    fs::rename(store.root.join("backups").join(&id), &staging).unwrap();
    fs::rename(
        staging.join("manifest.json"),
        root.join("original-manifest.json"),
    )
    .unwrap();
    Connection::open(staging.join("business.sqlite3"))
        .unwrap()
        .execute_batch("DROP TABLE data_issues;")
        .unwrap();
    store.connection.execute("UPDATE protection_operations SET outcome='prepared',result_canonical=NULL,finished_at=NULL WHERE operation_id=?1",[&request.operation_id]).unwrap();
    store
        .connection
        .execute(
            "DELETE FROM protection_audit WHERE operation_id=?1",
            [&request.operation_id],
        )
        .unwrap();
    store.connection.execute("UPDATE backup_artifacts SET validation_status='unverified',storage_state='staging',manifest_digest=NULL,artifact_digest=NULL,database_digest=NULL,database_bytes=NULL WHERE backup_id=?1",[&id]).unwrap();
    checkpoint(&store.connection, &store.root).unwrap();
    assert_eq!(
        service
            .create_manual_backup_v1_for_actor(&request, "synthetic-owner")
            .unwrap_err()
            .code,
        ErrorCode::BackupValidationFailed
    );
    assert_eq!(
        query_summary(&store.connection, &id)
            .unwrap()
            .unwrap()
            .storage_state,
        "quarantined"
    );
    assert!(!store.root.join("backups").join(&id).exists());
}

#[cfg(feature = "mcp-test-support")]
fn protection_full_rows(connection: &Connection) -> BTreeMap<String, Vec<Vec<String>>> {
    let tables=connection.prepare("SELECT name FROM sqlite_schema WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name").unwrap().query_map([],|r|r.get::<_,String>(0)).unwrap().collect::<Result<Vec<_>,_>>().unwrap();
    tables
        .into_iter()
        .map(|table| {
            let mut statement = connection
                .prepare(&format!(
                    "SELECT * FROM \"{}\" ORDER BY rowid",
                    table.replace('"', "\"\"")
                ))
                .unwrap();
            let columns = statement.column_count();
            let rows = statement
                .query_map([], |r| {
                    (0..columns)
                        .map(|i| r.get_ref(i).map(|value| format!("{value:?}")))
                        .collect::<rusqlite::Result<Vec<_>>>()
                })
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            (table, rows)
        })
        .collect()
}

#[cfg(feature = "mcp-test-support")]
fn backup_evidence_tree(path: &Path) -> Vec<(PathBuf, u64, u64, Vec<u8>)> {
    use std::os::unix::fs::MetadataExt;
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return vec![],
        Err(error) => panic!("{error}"),
    };
    assert!(!metadata.file_type().is_symlink());
    let mut result = vec![(
        path.to_path_buf(),
        metadata.dev(),
        metadata.ino(),
        if metadata.is_file() {
            fs::read(path).unwrap()
        } else {
            vec![]
        },
    )];
    if metadata.is_dir() {
        for entry in fs::read_dir(path).unwrap() {
            result.extend(backup_evidence_tree(&entry.unwrap().path()));
        }
    }
    result.sort_by(|a, b| a.0.cmp(&b.0));
    result
}

#[cfg(feature = "mcp-test-support")]
fn backup_bound_rows(
    connection: &Connection,
    table: &str,
    key: &str,
    id: &str,
) -> Vec<Vec<String>> {
    assert!(matches!(
        table,
        "backup_artifacts" | "protection_operations" | "protection_audit"
    ));
    assert!(matches!(key, "backup_id" | "operation_id"));
    let mut statement = connection
        .prepare(&format!(
            "SELECT * FROM {table} WHERE {key}=?1 ORDER BY rowid"
        ))
        .unwrap();
    let columns = statement.column_count();
    statement
        .query_map([id], |row| {
            (0..columns)
                .map(|column| row.get_ref(column).map(|value| format!("{value:?}")))
                .collect::<rusqlite::Result<Vec<_>>>()
        })
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap()
}

#[test]
#[cfg(feature = "mcp-test-support")]
fn backup_terminal_replay_checkpoint_busy_preserves_full_history() {
    let root = tempfile::tempdir().unwrap().keep();
    eprintln!(
        "terminal replay checkpoint retained root: {}",
        root.display()
    );
    let service = StoreBootstrap::open_for_mcp_test(&root).unwrap();
    let request = CreateManualBackupV1Request {
        schema_version: 1,
        operation_id: Uuid::new_v4().to_string(),
        store_generation: service.store_generation().unwrap(),
    };
    let result = service
        .create_manual_backup_v1_for_actor(&request, "synthetic-owner")
        .unwrap();
    let store = ProtectionStore::open(&root).unwrap();
    let reader = open_read_only(&store.root.join("protection.sqlite3")).unwrap();
    reader.execute_batch("BEGIN").unwrap();
    reader
        .query_row("SELECT count(*) FROM protection_operations", [], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap();
    store
        .connection
        .execute(
            "UPDATE protection_metadata SET updated_at=?1 WHERE id=1",
            [timestamp().unwrap()],
        )
        .unwrap();
    let before = protection_full_rows(&store.connection);
    let _owner = backup_files::owner(&store.root).unwrap();
    assert_eq!(
        service
            .create_manual_backup_v1_for_actor(&request, "synthetic-other")
            .unwrap_err()
            .code,
        ErrorCode::OperationConflict
    );
    assert_eq!(
        service
            .create_manual_backup_v1_for_actor(&request, "synthetic-owner")
            .unwrap_err()
            .code,
        ErrorCode::ResultUnknown
    );
    assert_eq!(protection_full_rows(&store.connection), before);
    reader.execute_batch("ROLLBACK").unwrap();
    drop(reader);
    let replay = service
        .create_manual_backup_v1_for_actor(&request, "synthetic-owner")
        .unwrap();
    assert!(replay.replayed);
    assert_eq!(replay.backup.backup_id, result.backup.backup_id);
    assert_eq!(protection_full_rows(&store.connection), before);
}

#[test]
#[cfg(feature = "mcp-test-support")]
fn backup_prune_existing_prepared_is_resumed_before_new_plan() {
    let root = tempfile::tempdir().unwrap().keep();
    eprintln!("prune prepared retained root: {}", root.display());
    let service = StoreBootstrap::open_for_mcp_test(&root).unwrap();
    let generation = service.store_generation().unwrap();
    let operation = Uuid::new_v4().to_string();
    let id = Uuid::new_v4().to_string();
    service
        .create_backup_bound(
            BackupKindV1::Automatic,
            &operation,
            &id,
            None,
            &generation,
            "automatic_scheduler",
            None,
        )
        .unwrap();
    let store = ProtectionStore::open(&root).unwrap();
    store
        .connection
        .execute(
            "UPDATE backup_artifacts SET storage_state='prune_prepared' WHERE backup_id=?1",
            [&id],
        )
        .unwrap();
    fs::rename(
        store.root.join("backups").join(&id),
        store.root.join(".pruning").join(&id),
    )
    .unwrap();
    checkpoint(&store.connection, &store.root).unwrap();
    assert!(prune_automatic(&store).unwrap().is_empty());
    assert_eq!(
        query_summary(&store.connection, &id)
            .unwrap()
            .unwrap()
            .storage_state,
        "pruned"
    );
    assert!(!store.root.join(".pruning").join(&id).exists());
}

#[test]
#[cfg(feature = "mcp-test-support")]
fn backup_delete_prepared_deleting_original_binding_resumes() {
    let root = tempfile::tempdir().unwrap().keep();
    eprintln!("delete prepared retained root: {}", root.display());
    let service = StoreBootstrap::open_for_mcp_test(&root).unwrap();
    let initial = service
        .create_manual_backup_v1(&CreateManualBackupV1Request {
            schema_version: 1,
            operation_id: Uuid::new_v4().to_string(),
            store_generation: service.store_generation().unwrap(),
        })
        .unwrap();
    let request = DeleteBackupV1Request {
        schema_version: 1,
        operation_id: Uuid::new_v4().to_string(),
        backup_id: initial.backup.backup_id,
        artifact_digest: initial.backup.artifact_digest.unwrap(),
    };
    let mut store = ProtectionStore::open(&root).unwrap();
    let tx = store
        .connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    insert_prepared_operation(
        &tx,
        &request.operation_id,
        "synthetic-owner",
        "DeleteBackupV1",
        "backup",
        &request.backup_id,
        &format!("artifact={}", request.artifact_digest),
        &canonical_digest(&serde_json::to_value(&request).unwrap()).unwrap(),
        &timestamp().unwrap(),
    )
    .unwrap();
    tx.execute("UPDATE backup_artifacts SET storage_state='delete_prepared',delete_source_state='available' WHERE backup_id=?1",[&request.backup_id]).unwrap();
    tx.commit().unwrap();
    checkpoint(&store.connection, &store.root).unwrap();
    fs::rename(
        store.root.join("backups").join(&request.backup_id),
        store
            .root
            .join(".deleting")
            .join(format!("{}-{}", request.operation_id, request.backup_id)),
    )
    .unwrap();
    assert_eq!(
        service
            .delete_backup_v1_for_actor(&request, "synthetic-other")
            .unwrap_err()
            .code,
        ErrorCode::OperationConflict
    );
    let result = service
        .delete_backup_v1_for_actor(&request, "synthetic-owner")
        .unwrap();
    assert_eq!(result.storage_state, "deleted");
    assert!(result.replayed);
    assert_eq!(
        store
            .connection
            .query_row(
                "SELECT count(*) FROM protection_audit WHERE operation_id=?1",
                [&request.operation_id],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        1
    );
}

#[cfg(feature = "mcp-test-support")]
fn br11_prune_interleave(reader: bool) {
    use std::process::{Command, Stdio};
    use std::time::Instant;
    let root = fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
    eprintln!("BR11 retained root {} reader={reader}", root.display());
    let service = StoreBootstrap::open_for_mcp_test(&root).unwrap();
    let generation = service.store_generation().unwrap();
    let mut ids = Vec::new();
    for _ in 0..10 {
        let id = Uuid::new_v4().to_string();
        service
            .create_backup_bound(
                BackupKindV1::Automatic,
                &Uuid::new_v4().to_string(),
                &id,
                None,
                &generation,
                "automatic_scheduler",
                None,
            )
            .unwrap();
        ids.push(id);
    }
    let first_request = ListBackupsV1Request {
        schema_version: 1,
        filter: "available".into(),
        limit: 6,
        cursor: None,
    };
    let first = service.list_backups_v1(&first_request).unwrap();
    let request = ListBackupsV1Request {
        cursor: first.next_cursor.clone(),
        ..first_request
    };
    let expected = serde_json::to_value(service.list_backups_v1(&request).unwrap()).unwrap();
    write_synced(
        &root.join("original-list-snapshot.json"),
        &serde_json::to_vec(&expected).unwrap(),
    )
    .unwrap();
    write_synced(
        &root.join("list-request.json"),
        &serde_json::to_vec(&request).unwrap(),
    )
    .unwrap();
    let spawn = |action: &str, operation: &str, point: &str| {
        Command::new(std::env::current_exe().unwrap())
            .args([
                "data::protection::tests::backup_process_owner",
                "--ignored",
                "--exact",
                "--nocapture",
            ])
            .env("JISI_BACKUP_UNIT_ROOT", &root)
            .env("JISI_BACKUP_UNIT_ACTION", action)
            .env("JISI_BACKUP_UNIT_OPERATION", operation)
            .env("JISI_BACKUP_UNIT_PAUSE_POINT", point)
            .stdout(Stdio::from(
                fs::File::create(root.join(format!("{action}.log"))).unwrap(),
            ))
            .stderr(Stdio::from(
                fs::File::create(root.join(format!("{action}.stderr.log"))).unwrap(),
            ))
            .spawn()
            .unwrap()
    };
    let wait = |point: &str| {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !root.join(format!("{point}.reached")).exists() {
            assert!(
                Instant::now() < deadline,
                "missing {point}; retained {}",
                root.display()
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    let mut list = spawn(
        if reader { "list_reader" } else { "list_d2" },
        "catalog-list",
        "list_catalog_read",
    );
    wait("list_catalog_read");
    let mut prune = spawn("prune", &ids[0], "prune_prepared_committed");
    wait("prune_prepared_committed");
    let store = ProtectionStore::open(&root).unwrap();
    assert!(store.catalog_version().unwrap() > first.catalog_version);
    assert_eq!(
        store
            .connection
            .query_row(
                "SELECT count(*) FROM backup_artifacts WHERE storage_state='prune_prepared'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        3
    );
    let changed = serde_json::to_value(
        service
            .list_backups_v1(&ListBackupsV1Request {
                cursor: None,
                schema_version: 1,
                filter: "available".into(),
                limit: 200,
            })
            .unwrap(),
    )
    .unwrap();
    write_synced(
        &root.join("committed-prune-snapshot.json"),
        &serde_json::to_vec(&changed).unwrap(),
    )
    .unwrap();
    write_synced(&root.join("list_catalog_read.resume"), b"continue").unwrap();
    assert!(list.wait().unwrap().success());
    let response: Result<serde_json::Value, String> =
        serde_json::from_slice(&fs::read(root.join("list-response.json")).unwrap()).unwrap();
    write_synced(&root.join("prune_prepared_committed.resume"), b"continue").unwrap();
    assert!(prune.wait().unwrap().success());
    assert_eq!(
        store
            .connection
            .query_row(
                "SELECT count(*) FROM backup_artifacts WHERE storage_state='pruned'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        3
    );
    assert_eq!(
        service.list_backups_v1(&request).unwrap_err().code,
        ErrorCode::ResyncRequired
    );
    assert_eq!(
        ProtectionReaderV1::new(root.clone())
            .list_backups(&request)
            .unwrap_err()
            .code,
        ErrorCode::ResyncRequired
    );
    assert_eq!(
        response.unwrap(),
        expected,
        "one readonly snapshot must include version AND items; retained {}",
        root.display()
    );
}

#[test]
#[cfg(feature = "mcp-test-support")]
fn br11_d2_list_real_prune_interleave_uses_one_snapshot() {
    br11_prune_interleave(false);
}

#[test]
#[cfg(feature = "mcp-test-support")]
fn br03_public_verify_rejects_managed_main_only_copy_without_receipt() {
    let root = fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
    eprintln!("BR03 managed negative retained root {}", root.display());
    let control = crate::control::ControlStore::open_test_root(&root).unwrap();
    drop(control);
    let control_path = root.join("control/control.sqlite3");
    let control_before = fs::read(&control_path).unwrap();
    let mut service = StoreBootstrap::open_for_mcp_test(&root).unwrap();
    let generation = service.store_generation().unwrap();
    let main = root.join("data/workbench.sqlite3");
    let reader = Connection::open_with_flags(
        maintenance::sqlite_path(&main).unwrap(),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .unwrap();
    reader
        .execute_batch("BEGIN; SELECT commit_seq FROM store_metadata")
        .unwrap();
    service
        .create_project(
            &crate::data::domain::OperationContext {
                operation_id: Uuid::new_v4().to_string(),
                store_generation: generation.clone(),
            },
            &Uuid::new_v4().to_string(),
            "BR03 WAL-only sentinel",
            0,
            1,
        )
        .unwrap();
    let live = snapshot_facts(&service.store.connection).unwrap();
    assert_eq!(live.counts.len(), 24);
    let copy = root.join("main-only-negative.sqlite3");
    fs::copy(&main, &copy).unwrap();
    let copied = Connection::open_with_flags(&copy, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let stale = snapshot_facts(&copied).unwrap();
    assert!(stale.commit_seq < live.commit_seq);
    assert_ne!(stale.digest, live.digest);
    drop(copied);
    let created = service
        .create_manual_backup_v1(&CreateManualBackupV1Request {
            schema_version: 1,
            operation_id: Uuid::new_v4().to_string(),
            store_generation: generation,
        })
        .unwrap();
    let payload = root
        .join("protection/backups")
        .join(&created.backup.backup_id)
        .join("business.sqlite3");
    let artifact = Connection::open_with_flags(
        &payload,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .unwrap();
    let good = snapshot_facts(&artifact).unwrap();
    assert_eq!(
        (good.generation, good.commit_seq, good.digest, good.counts),
        (
            live.generation.clone(),
            live.commit_seq,
            live.digest.clone(),
            live.counts.clone()
        )
    );
    drop(artifact);
    let protection = ProtectionStore::open(&root).unwrap();
    let before = protection_full_rows(&protection.connection);
    let manifest_path = payload.parent().unwrap().join("manifest.json");
    let manifest_before = fs::read(&manifest_path).unwrap();
    fs::copy(&copy, &payload).unwrap();
    let verify = VerifyBackupV1Request {
        schema_version: 1,
        operation_id: Uuid::new_v4().to_string(),
        backup_id: created.backup.backup_id.clone(),
        artifact_digest: created.backup.artifact_digest.clone().unwrap(),
    };
    write_synced(
        &root.join("verify-negative-request.json"),
        &serde_json::to_vec(&verify).unwrap(),
    )
    .unwrap();
    assert_eq!(
        service.verify_backup_v1(&verify).unwrap_err().code,
        ErrorCode::BackupValidationFailed
    );
    assert_eq!(
        protection_full_rows(&protection.connection),
        before,
        "failed fresh Verify creates no receipt/audit and cannot rewrite historical Create"
    );
    assert_eq!(fs::read(manifest_path).unwrap(), manifest_before);
    assert_eq!(fs::read(control_path).unwrap(), control_before);
    let after = snapshot_facts(&service.store.connection).unwrap();
    assert_eq!(
        (
            after.generation,
            after.commit_seq,
            after.digest,
            after.counts
        ),
        (live.generation, live.commit_seq, live.digest, live.counts)
    );
    reader.execute_batch("ROLLBACK").unwrap();
}

#[test]
#[cfg(feature = "mcp-test-support")]
fn br11_reader_list_real_prune_interleave_uses_one_snapshot() {
    br11_prune_interleave(true);
}

#[test]
#[ignore = "isolated OS backup owner child"]
#[cfg(feature = "mcp-test-support")]
fn backup_process_owner() {
    let root = PathBuf::from(std::env::var("JISI_BACKUP_UNIT_ROOT").unwrap());
    if let Ok(action) = std::env::var("JISI_BACKUP_UNIT_ACTION") {
        if action == "delete" {
            let request: DeleteBackupV1Request =
                serde_json::from_slice(&fs::read(root.join("delete-request.json")).unwrap())
                    .unwrap();
            let service = StoreBootstrap::open_for_mcp_test(&root).unwrap();
            service
                .delete_backup_v1_for_actor(&request, "synthetic-owner")
                .unwrap();
        } else if action == "prune" {
            let store = ProtectionStore::open(&root).unwrap();
            assert!(prune_automatic(&store).unwrap().is_empty());
        } else if action == "list_reader" || action == "list_d2" {
            let request: ListBackupsV1Request =
                serde_json::from_slice(&fs::read(root.join("list-request.json")).unwrap()).unwrap();
            let result = if action == "list_reader" {
                ProtectionReaderV1::new(root.clone()).list_backups(&request)
            } else {
                StoreBootstrap::open_for_mcp_test(&root)
                    .unwrap()
                    .list_backups_v1(&request)
            };
            let response = result
                .map(|value| serde_json::to_value(value).unwrap())
                .map_err(|error| error.code.as_str().to_owned());
            write_synced(
                &root.join("list-response.json"),
                &serde_json::to_vec(&response).unwrap(),
            )
            .unwrap();
        } else if action == "restore_prepare_recheck" {
            let request: RestoreBackupV1Request =
                serde_json::from_slice(&fs::read(root.join("restore-request.json")).unwrap())
                    .unwrap();
            let service = StoreBootstrap::open_for_mcp_test(&root).unwrap();
            let error = restore_coordination::RestoreCoordinator::prepare(
                &service,
                &request,
                "synthetic-owner",
            )
            .err()
            .expect("frozen source must be refused inside transaction");
            assert_eq!(error.code, ErrorCode::BackupUnavailable);
            std::process::exit(0);
        } else {
            panic!("unknown isolated child action");
        }
        if std::env::var("JISI_BACKUP_UNIT_PAUSE_POINT").is_ok() {
            std::process::exit(0);
        }
        panic!("specified cleanup OS exit point was not reached");
    }
    let request_file = if std::env::var("JISI_BACKUP_UNIT_OTHER").is_ok() {
        "other-request.json"
    } else {
        "request.json"
    };
    let request: CreateManualBackupV1Request =
        serde_json::from_slice(&fs::read(root.join(request_file)).unwrap()).unwrap();
    let service = StoreBootstrap::open_for_mcp_test(&root).unwrap();
    let result = service.create_manual_backup_v1_for_actor(&request, "synthetic-owner");
    if std::env::var("JISI_BACKUP_UNIT_EXPECT_BUSY").is_ok() {
        assert_eq!(result.unwrap_err().code, ErrorCode::ResultUnknown);
        std::process::exit(0);
    }
    if std::env::var("JISI_BACKUP_UNIT_PAUSE_POINT").is_ok() {
        result.unwrap();
        std::process::exit(0);
    }
    panic!("specified actual OS exit point was not reached");
}

#[test]
#[cfg(feature = "mcp-test-support")]
fn backup_artifact_owner_two_os_same_and_other_operation_no_second_writer() {
    let root = tempfile::tempdir().unwrap().keep();
    eprintln!("artifact owner retained root: {}", root.display());
    let service = StoreBootstrap::open_for_mcp_test(&root).unwrap();
    let request = CreateManualBackupV1Request {
        schema_version: 1,
        operation_id: Uuid::new_v4().to_string(),
        store_generation: service.store_generation().unwrap(),
    };
    let other = CreateManualBackupV1Request {
        operation_id: Uuid::new_v4().to_string(),
        ..request.clone()
    };
    write_synced(
        &root.join("request.json"),
        &serde_json::to_vec(&request).unwrap(),
    )
    .unwrap();
    write_synced(
        &root.join("other-request.json"),
        &serde_json::to_vec(&other).unwrap(),
    )
    .unwrap();
    drop(service);
    let spawn = |label: &str, other: bool, busy: bool| {
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "data::protection::tests::backup_process_owner",
                "--ignored",
                "--nocapture",
            ])
            .env("JISI_BACKUP_UNIT_ROOT", &root)
            .env("JISI_BACKUP_UNIT_OPERATION", &request.operation_id)
            .stdout(std::process::Stdio::from(
                File::create(root.join(format!("{label}.stdout.log"))).unwrap(),
            ))
            .stderr(std::process::Stdio::from(
                File::create(root.join(format!("{label}.stderr.log"))).unwrap(),
            ));
        if busy {
            command.env("JISI_BACKUP_UNIT_EXPECT_BUSY", "1");
        } else {
            command.env("JISI_BACKUP_UNIT_PAUSE_POINT", "backup_manifest_fsynced");
        }
        if other {
            command.env("JISI_BACKUP_UNIT_OTHER", "1");
        }
        command.spawn().unwrap()
    };
    let mut owner = spawn("owner", false, false);
    let started = std::time::Instant::now();
    while !root.join("backup_manifest_fsynced.reached").exists() {
        assert!(started.elapsed() < Duration::from_secs(20));
        std::thread::sleep(Duration::from_millis(10));
    }
    let store = ProtectionStore::open(&root).unwrap();
    let id: String = store
        .connection
        .query_row(
            "SELECT target_id FROM protection_operations WHERE operation_id=?1",
            [&request.operation_id],
            |r| r.get(0),
        )
        .unwrap();
    let staging = store
        .root
        .join(".staging")
        .join(format!("{}-{id}", request.operation_id));
    let before = file_sha256(&staging.join("manifest.json")).unwrap();
    let mut same = spawn("same", false, true);
    let mut different = spawn("different", true, true);
    write_synced(
        &root.join("children.json"),
        &serde_json::to_vec(
            &json!({"owner":owner.id(),"same":same.id(),"different":different.id()}),
        )
        .unwrap(),
    )
    .unwrap();
    assert!(same.wait().unwrap().success());
    assert!(different.wait().unwrap().success());
    assert_eq!(file_sha256(&staging.join("manifest.json")).unwrap(), before);
    assert_eq!(
        store
            .connection
            .query_row(
                "SELECT count(*) FROM protection_operations WHERE operation_id=?1",
                [&other.operation_id],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        0
    );
    write_synced(&root.join("backup_manifest_fsynced.resume"), b"resume").unwrap();
    assert!(owner.wait().unwrap().success());
    let service = StoreBootstrap::open_for_mcp_test(&root).unwrap();
    let _owner = backup_files::owner(&store.root).unwrap();
    let replay = service
        .create_manual_backup_v1_for_actor(&request, "synthetic-owner")
        .unwrap();
    assert!(replay.replayed);
    assert_eq!(replay.backup.backup_id, id);
    assert!(store.root.join("backups").join(&id).exists());
    assert!(!store.root.join(".quarantine").join(&id).exists());
    assert_eq!(
        store
            .connection
            .query_row(
                "SELECT count(*) FROM protection_audit WHERE operation_id=?1",
                [&request.operation_id],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        1
    );
}

#[test]
#[cfg(all(unix, feature = "mcp-test-support"))]
fn backup_var_alias_parent_and_final_symlink_foreign_database_zero_change() {
    let root = tempfile::tempdir().unwrap().keep();
    eprintln!("candidate alias/symlink retained root: {}", root.display());
    let service = StoreBootstrap::open_for_mcp_test(&root).unwrap();
    let make_request = || CreateManualBackupV1Request {
        schema_version: 1,
        operation_id: Uuid::new_v4().to_string(),
        store_generation: service.store_generation().unwrap(),
    };
    let initial = service
        .create_manual_backup_v1_for_actor(&make_request(), "synthetic-owner")
        .unwrap();
    assert!(
        root.join("protection/backups")
            .join(&initial.backup.backup_id)
            .join("business.sqlite3")
            .is_file(),
        "normal OS /var alias is normalized at parent only"
    );
    let request = make_request();
    write_synced(
        &root.join("request.json"),
        &serde_json::to_vec(&request).unwrap(),
    )
    .unwrap();
    let foreign = root.join("foreign.sqlite3");
    let connection = Connection::open(&foreign).unwrap();
    connection
        .execute_batch("CREATE TABLE sentinel(value INTEGER);INSERT INTO sentinel VALUES(4711)")
        .unwrap();
    connection.close().unwrap();
    let before = file_sha256(&foreign).unwrap();
    drop(service);
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "data::protection::tests::backup_process_owner",
            "--ignored",
            "--nocapture",
        ])
        .env("JISI_BACKUP_UNIT_ROOT", &root)
        .env("JISI_BACKUP_UNIT_OPERATION", &request.operation_id)
        .env("JISI_BACKUP_UNIT_PAUSE_POINT", "backup_prepared")
        .env("JISI_BACKUP_UNIT_EXPECT_BUSY", "1")
        .stdout(std::process::Stdio::from(
            File::create(root.join("child.stdout.log")).unwrap(),
        ))
        .stderr(std::process::Stdio::from(
            File::create(root.join("child.stderr.log")).unwrap(),
        ))
        .spawn()
        .unwrap();
    write_synced(&root.join("child.pid"), child.id().to_string().as_bytes()).unwrap();
    let until = std::time::Instant::now() + Duration::from_secs(10);
    while !root.join("backup_prepared.reached").exists() {
        assert!(std::time::Instant::now() < until);
        std::thread::sleep(Duration::from_millis(5));
    }
    let store = ProtectionStore::open(&root).unwrap();
    let id: String = store
        .connection
        .query_row(
            "SELECT target_id FROM protection_operations WHERE operation_id=?1",
            [&request.operation_id],
            |r| r.get(0),
        )
        .unwrap();
    let candidate = store
        .root
        .join(".staging")
        .join(format!("{}-{id}", request.operation_id))
        .join("business.sqlite3");
    std::os::unix::fs::symlink(&foreign, &candidate).unwrap();
    write_synced(&root.join("backup_prepared.resume"), b"continue").unwrap();
    assert!(child.wait().unwrap().success());
    assert_eq!(file_sha256(&foreign).unwrap(), before);
    assert!(fs::symlink_metadata(&candidate)
        .unwrap()
        .file_type()
        .is_symlink());
    assert_eq!(
        query_summary(&store.connection, &id)
            .unwrap()
            .unwrap()
            .storage_state,
        "staging"
    );
    assert_eq!(
        store
            .connection
            .query_row(
                "SELECT outcome FROM protection_operations WHERE operation_id=?1",
                [&request.operation_id],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
        "prepared"
    );
    assert_eq!(
        store
            .connection
            .query_row(
                "SELECT count(*) FROM protection_audit WHERE operation_id=?1",
                [&request.operation_id],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        0
    );
}

#[test]
#[cfg(feature = "mcp-test-support")]
fn backup_creation_and_quarantine_real_os_exit_original_resume() {
    let publishing = [
        "backup_prepared",
        "backup_copy_closed",
        "backup_database_fsynced",
        "backup_manifest_file_fsynced",
        "backup_manifest_renamed",
        "backup_manifest_fsynced",
        "backup_verified_staging",
        "backup_publish_renamed",
        "backup_published_fsynced",
        "backup_receipt_committed_before_checkpoint",
        "backup_receipt_committed",
    ];
    let quarantining = [
        "quarantine_prepared_committed",
        "quarantine_prepared_checkpoint",
        "quarantine_renamed",
        "quarantine_staging_fsynced",
        "quarantine_backups_fsynced",
        "quarantine_roots_fsynced",
        "quarantine_terminal_committed",
        "quarantine_terminal",
    ];
    for point in publishing.into_iter().chain(quarantining) {
        let root = tempfile::tempdir().unwrap().keep();
        eprintln!("backup real OS {point} retained root: {}", root.display());
        let service = StoreBootstrap::open_for_mcp_test(&root).unwrap();
        let good_operation = Uuid::new_v4().to_string();
        let good = service
            .create_manual_backup_v1_for_actor(
                &CreateManualBackupV1Request {
                    schema_version: 1,
                    operation_id: good_operation.clone(),
                    store_generation: service.store_generation().unwrap(),
                },
                "synthetic-owner",
            )
            .unwrap()
            .backup;
        let baseline_store = ProtectionStore::open(&root).unwrap();
        let good_catalog = backup_bound_rows(
            &baseline_store.connection,
            "backup_artifacts",
            "backup_id",
            &good.backup_id,
        );
        let good_receipt = backup_bound_rows(
            &baseline_store.connection,
            "protection_operations",
            "operation_id",
            &good_operation,
        );
        let good_audit = backup_bound_rows(
            &baseline_store.connection,
            "protection_audit",
            "operation_id",
            &good_operation,
        );
        let good_tree =
            backup_evidence_tree(&baseline_store.root.join("backups").join(&good.backup_id));
        let old_success = service.protection_overview_v1().unwrap().latest_success_at;
        assert!(old_success.is_some());
        drop(baseline_store);
        let request = CreateManualBackupV1Request {
            schema_version: 1,
            operation_id: Uuid::new_v4().to_string(),
            store_generation: service.store_generation().unwrap(),
        };
        write_synced(
            &root.join("request.json"),
            &serde_json::to_vec(&request).unwrap(),
        )
        .unwrap();
        drop(service);
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "data::protection::tests::backup_process_owner",
                "--ignored",
                "--nocapture",
            ])
            .env("JISI_BACKUP_UNIT_ROOT", &root)
            .env("JISI_BACKUP_UNIT_OPERATION", &request.operation_id)
            .env("JISI_BACKUP_UNIT_EXIT_POINT", point)
            .stdout(std::process::Stdio::from(
                File::create(root.join("child.stdout.log")).unwrap(),
            ))
            .stderr(std::process::Stdio::from(
                File::create(root.join("child.stderr.log")).unwrap(),
            ));
        if point.starts_with("quarantine_") {
            command.env("JISI_BACKUP_UNIT_ERROR_POINT", "backup_before_verify");
        }
        let mut child = command.spawn().unwrap();
        write_synced(&root.join("child.pid"), child.id().to_string().as_bytes()).unwrap();
        assert_eq!(child.wait().unwrap().code(), Some(71));
        assert!(root.join(format!("{point}.reached")).exists());
        let store = ProtectionStore::open(&root).unwrap();
        let (id, outcome): (String, String) = store
            .connection
            .query_row(
                "SELECT target_id,outcome FROM protection_operations WHERE operation_id=?1",
                [&request.operation_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        let before = query_summary(&store.connection, &id).unwrap().unwrap();
        let assert_good = || {
            assert_eq!(
                backup_bound_rows(
                    &store.connection,
                    "backup_artifacts",
                    "backup_id",
                    &good.backup_id
                ),
                good_catalog
            );
            assert_eq!(
                backup_bound_rows(
                    &store.connection,
                    "protection_operations",
                    "operation_id",
                    &good_operation
                ),
                good_receipt
            );
            assert_eq!(
                backup_bound_rows(
                    &store.connection,
                    "protection_audit",
                    "operation_id",
                    &good_operation
                ),
                good_audit
            );
            assert_eq!(
                backup_evidence_tree(&store.root.join("backups").join(&good.backup_id)),
                good_tree
            );
        };
        assert_good();
        let expected_success = || {
            if query_summary(&store.connection, &id)
                .unwrap()
                .unwrap()
                .validation_status
                == "verified"
                && query_summary(&store.connection, &id)
                    .unwrap()
                    .unwrap()
                    .storage_state
                    == "available"
            {
                let outcome: String = store
                    .connection
                    .query_row(
                        "SELECT outcome FROM protection_operations WHERE operation_id=?1",
                        [&request.operation_id],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(outcome, "committed");
                store
                    .connection
                    .query_row(
                        "SELECT published_at FROM backup_artifacts WHERE backup_id=?1",
                        [&id],
                        |r| r.get::<_, Option<String>>(0),
                    )
                    .unwrap()
            } else {
                old_success.clone()
            }
        };
        assert_eq!(
            ProtectionReaderV1::new(root.clone())
                .overview()
                .unwrap()
                .latest_success_at,
            expected_success(),
            "post-exit {point}"
        );
        if point.starts_with("quarantine_") {
            assert_eq!(before.validation_status, "invalid");
            assert_eq!(
                outcome,
                if matches!(
                    point,
                    "quarantine_terminal" | "quarantine_terminal_committed"
                ) {
                    "explicit_failed"
                } else {
                    "prepared"
                }
            );
        }
        let service = StoreBootstrap::open_for_mcp_test(&root).unwrap();
        let resumed = service.create_manual_backup_v1_for_actor(&request, "synthetic-owner");
        if point == "backup_prepared" || point.starts_with("quarantine_") {
            assert!(resumed.is_err());
            let after = query_summary(&store.connection, &id).unwrap().unwrap();
            assert_eq!(after.storage_state, "quarantined");
        } else {
            let resumed = resumed.unwrap();
            assert_eq!(resumed.backup.backup_id, id);
            assert!(resumed.replayed);
        }
        assert_eq!(
            store
                .connection
                .query_row(
                    "SELECT count(*) FROM protection_operations WHERE operation_id=?1",
                    [&request.operation_id],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
            1
        );
        assert_eq!(
            store
                .connection
                .query_row(
                    "SELECT count(*) FROM protection_audit WHERE operation_id=?1",
                    [&request.operation_id],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
            1
        );
        assert_good();
        assert_eq!(
            service.protection_overview_v1().unwrap().latest_success_at,
            expected_success(),
            "post-resume {point}"
        );
        eprintln!("BR04/05 {point}: exit71; previous full artifact/history preserved; outcome={}; latest_success={:?}",store.connection.query_row("SELECT outcome FROM protection_operations WHERE operation_id=?1",[&request.operation_id],|r|r.get::<_,String>(0)).unwrap(),expected_success());
    }
}

#[cfg(feature = "mcp-test-support")]
fn prepared_backup_exit_fixture(
    point: &str,
    fail_verify: bool,
) -> (PathBuf, CreateManualBackupV1Request, String) {
    let root = tempfile::tempdir().unwrap().keep();
    eprintln!("BR04/05 prepared {point} retained root {}", root.display());
    let service = StoreBootstrap::open_for_mcp_test(&root).unwrap();
    let request = CreateManualBackupV1Request {
        schema_version: 1,
        operation_id: Uuid::new_v4().to_string(),
        store_generation: service.store_generation().unwrap(),
    };
    write_synced(
        &root.join("request.json"),
        &serde_json::to_vec(&request).unwrap(),
    )
    .unwrap();
    drop(service);
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            "data::protection::tests::backup_process_owner",
            "--ignored",
            "--nocapture",
        ])
        .env("JISI_BACKUP_UNIT_ROOT", &root)
        .env("JISI_BACKUP_UNIT_OPERATION", &request.operation_id)
        .env("JISI_BACKUP_UNIT_EXIT_POINT", point)
        .stdout(std::process::Stdio::from(
            File::create(root.join("child.stdout.log")).unwrap(),
        ))
        .stderr(std::process::Stdio::from(
            File::create(root.join("child.stderr.log")).unwrap(),
        ));
    if fail_verify {
        command.env("JISI_BACKUP_UNIT_ERROR_POINT", "backup_before_verify");
    }
    let mut child = command.spawn().unwrap();
    write_synced(&root.join("child.pid"), child.id().to_string().as_bytes()).unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(71));
    assert!(root.join(format!("{point}.reached")).is_file());
    let store = ProtectionStore::open(&root).unwrap();
    let id=store.connection.query_row("SELECT target_id FROM protection_operations WHERE operation_id=?1 AND outcome='prepared'",[&request.operation_id],|r|r.get::<_,String>(0)).unwrap();
    (root, request, id)
}

#[test]
#[cfg(feature = "mcp-test-support")]
fn backup_quarantine_prepared_empty_set_original_failure_evidence_missing() {
    let (root, request, id) = prepared_backup_exit_fixture("quarantine_prepared_checkpoint", true);
    let staging = root
        .join("protection/.staging")
        .join(format!("{}-{id}", request.operation_id));
    let retained = root.join("retained-original-staging");
    let original = backup_evidence_tree(&staging);
    assert!(!original.is_empty());
    fs::rename(&staging, &retained).unwrap();
    let retained_before = backup_evidence_tree(&retained);
    assert_eq!(
        retained_before,
        original
            .into_iter()
            .map(|(path, dev, ino, bytes)| (
                retained.join(path.strip_prefix(&staging).unwrap()),
                dev,
                ino,
                bytes
            ))
            .collect::<Vec<_>>(),
        "moving the complete S preserves every inode and byte"
    );
    let service = StoreBootstrap::open_for_mcp_test(&root).unwrap();
    let store = ProtectionStore::open(&root).unwrap();
    assert_eq!(
        service
            .create_manual_backup_v1_for_actor(&request, "synthetic-owner")
            .unwrap_err()
            .code,
        ErrorCode::StorageUnavailable
    );
    let summary = query_summary(&store.connection, &id).unwrap().unwrap();
    assert_eq!(summary.validation_status, "invalid");
    assert_eq!(summary.storage_state, "quarantined");
    assert_eq!(
        summary.diagnostic_code.as_deref(),
        Some("storage_unavailable")
    );
    let terminal:(String,String,i64,i64)=store.connection.query_row("SELECT outcome,error_code,(SELECT count(*) FROM protection_operations WHERE operation_id=?1),(SELECT count(*) FROM protection_audit WHERE operation_id=?1) FROM protection_operations WHERE operation_id=?1",[&request.operation_id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).unwrap();
    assert_eq!(
        terminal,
        ("explicit_failed".into(), "storage_unavailable".into(), 1, 1)
    );
    let impact: String = store
        .connection
        .query_row(
            "SELECT impact_canonical FROM protection_audit WHERE operation_id=?1",
            [&request.operation_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&impact).unwrap()["evidenceMissing"],
        true
    );
    assert!(!staging.exists());
    assert!(!root.join("protection/backups").join(&id).exists());
    assert!(!root.join("protection/.quarantine").join(&id).exists());
    assert_eq!(backup_evidence_tree(&retained), retained_before);
    let preview_error = if summary.artifact_digest.is_some() {
        ErrorCode::BackupNotVerified
    } else {
        ErrorCode::ArtifactIdentityConflict
    };
    assert_eq!(
        service
            .preview_restore_backup_v1(&PreviewRestoreBackupV1Request {
                schema_version: 1,
                backup_id: id.clone(),
                artifact_digest: summary.artifact_digest.unwrap_or_else(|| "a".repeat(64)),
                store_generation: request.store_generation
            })
            .unwrap_err()
            .code,
        preview_error
    );
    assert!(!service
        .list_backups_v1(&ListBackupsV1Request {
            schema_version: 1,
            filter: "available".into(),
            cursor: None,
            limit: 100
        })
        .unwrap()
        .items
        .iter()
        .any(|backup| backup.backup_id == id));
    eprintln!("BR05 empty set: original explicit_failed/storage_unavailable, evidenceMissing=true, retained bytes/inodes unchanged");
}

#[test]
#[cfg(feature = "mcp-test-support")]
fn backup_prepared_multiple_roots_original_unknown_full_evidence_preserved() {
    fn copy_tree(source: &Path, destination: &Path) {
        let metadata = fs::symlink_metadata(source).unwrap();
        assert!(!metadata.file_type().is_symlink());
        if metadata.is_dir() {
            fs::create_dir(destination).unwrap();
            for entry in fs::read_dir(source).unwrap() {
                let entry = entry.unwrap();
                copy_tree(&entry.path(), &destination.join(entry.file_name()));
            }
        } else {
            assert!(metadata.is_file());
            fs::copy(source, destination).unwrap();
        }
    }
    for set in ["S+F", "S+Q", "F+Q", "S+F+Q"] {
        let (root, request, id) = prepared_backup_exit_fixture("backup_verified_staging", false);
        eprintln!("BR04 set={set}, retained {}", root.display());
        let store = ProtectionStore::open(&root).unwrap();
        let staging = store
            .root
            .join(".staging")
            .join(format!("{}-{id}", request.operation_id));
        let final_dir = store.root.join("backups").join(&id);
        let quarantine = store.root.join(".quarantine").join(&id);
        if set == "F+Q" {
            fs::rename(&staging, &final_dir).unwrap();
            copy_tree(&final_dir, &quarantine);
        } else {
            if set.contains('F') {
                copy_tree(&staging, &final_dir);
            }
            if set.contains('Q') {
                copy_tree(&staging, &quarantine);
            }
        }
        let roots_before = [
            backup_evidence_tree(&staging),
            backup_evidence_tree(&final_dir),
            backup_evidence_tree(&quarantine),
        ];
        let rows_before = protection_full_rows(&store.connection);
        let service = StoreBootstrap::open_for_mcp_test(&root).unwrap();
        let latest_before = service.protection_overview_v1().unwrap().latest_success_at;
        for _ in 0..2 {
            assert_eq!(
                service
                    .create_manual_backup_v1_for_actor(&request, "synthetic-owner")
                    .unwrap_err()
                    .code,
                ErrorCode::ResultUnknown
            );
            assert_eq!(protection_full_rows(&store.connection), rows_before);
            assert_eq!(
                [
                    backup_evidence_tree(&staging),
                    backup_evidence_tree(&final_dir),
                    backup_evidence_tree(&quarantine)
                ],
                roots_before
            );
            assert_eq!(
                service.protection_overview_v1().unwrap().latest_success_at,
                latest_before
            );
        }
        eprintln!("BR04 {set}: result_unknown twice; complete ledger and same-identity managed trees unchanged");
    }
}

#[test]
#[cfg(feature = "mcp-test-support")]
fn backup_delete_and_prune_real_os_exit_manifest_last_resume() {
    for action in ["delete", "prune"] {
        let points = if action == "delete" {
            vec![
                "delete_prepared_committed",
                "delete_prepared_checkpoint",
                "delete_renamed",
                "delete_source_root_fsynced",
                "delete_target_root_fsynced",
                "deletion_file_removed",
                "deletion_manifest_removed",
                "deletion_directory_removed",
                "delete_terminal_committed",
            ]
        } else {
            vec![
                "prune_prepared_committed",
                "prune_prepared_checkpoint",
                "prune_renamed",
                "prune_source_root_fsynced",
                "prune_target_root_fsynced",
                "deletion_file_removed",
                "deletion_manifest_removed",
                "deletion_directory_removed",
                "prune_terminal_committed",
            ]
        };
        for point in points {
            let root = tempfile::tempdir().unwrap().keep();
            eprintln!(
                "cleanup OS {action}/{point} retained root: {}",
                root.display()
            );
            let service = StoreBootstrap::open_for_mcp_test(&root).unwrap();
            let generation = service.store_generation().unwrap();
            let mut ids = Vec::new();
            for _ in 0..if action == "prune" { 8 } else { 1 } {
                let id = Uuid::new_v4().to_string();
                let op = Uuid::new_v4().to_string();
                service
                    .create_backup_bound(
                        if action == "prune" {
                            BackupKindV1::Automatic
                        } else {
                            BackupKindV1::Manual
                        },
                        &op,
                        &id,
                        None,
                        &generation,
                        "synthetic-owner",
                        None,
                    )
                    .unwrap();
                ids.push(id);
            }
            let id = &ids[0];
            let store = ProtectionStore::open(&root).unwrap();
            let mut creation_history = protection_full_rows(&store.connection);
            creation_history.retain(|table, _| {
                matches!(
                    table.as_str(),
                    "protection_operations" | "protection_audit" | "automatic_backup_slots"
                )
            });
            let request = DeleteBackupV1Request {
                schema_version: 1,
                operation_id: Uuid::new_v4().to_string(),
                backup_id: id.clone(),
                artifact_digest: query_summary(&store.connection, id)
                    .unwrap()
                    .unwrap()
                    .artifact_digest
                    .unwrap(),
            };
            write_synced(
                &root.join("delete-request.json"),
                &serde_json::to_vec(&request).unwrap(),
            )
            .unwrap();
            let binding = if action == "delete" {
                &request.operation_id
            } else {
                id
            };
            drop(store);
            drop(service);
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "data::protection::tests::backup_process_owner",
                    "--ignored",
                    "--nocapture",
                ])
                .env("JISI_BACKUP_UNIT_ROOT", &root)
                .env("JISI_BACKUP_UNIT_OPERATION", binding)
                .env("JISI_BACKUP_UNIT_ACTION", action)
                .env("JISI_BACKUP_UNIT_EXIT_POINT", point)
                .stdout(std::process::Stdio::from(
                    File::create(root.join("child.stdout.log")).unwrap(),
                ))
                .stderr(std::process::Stdio::from(
                    File::create(root.join("child.stderr.log")).unwrap(),
                ))
                .spawn()
                .unwrap();
            write_synced(&root.join("child.pid"), child.id().to_string().as_bytes()).unwrap();
            assert_eq!(child.wait().unwrap().code(), Some(71));
            assert!(root.join(format!("{point}.reached")).exists());
            let service = StoreBootstrap::open_for_mcp_test(&root).unwrap();
            let store = ProtectionStore::open(&root).unwrap();
            if action == "delete" {
                assert_eq!(
                    service
                        .delete_backup_v1_for_actor(&request, "synthetic-other")
                        .unwrap_err()
                        .code,
                    ErrorCode::OperationConflict
                );
                assert!(
                    service
                        .delete_backup_v1_for_actor(&request, "synthetic-owner")
                        .unwrap()
                        .replayed
                );
                assert_eq!(
                    query_summary(&store.connection, id)
                        .unwrap()
                        .unwrap()
                        .storage_state,
                    "deleted"
                );
                assert_eq!(
                    store
                        .connection
                        .query_row(
                            "SELECT count(*) FROM protection_audit WHERE operation_id=?1",
                            [&request.operation_id],
                            |r| r.get::<_, i64>(0)
                        )
                        .unwrap(),
                    1
                );
            } else {
                assert!(prune_automatic(&store).unwrap().is_empty());
                assert_eq!(
                    query_summary(&store.connection, id)
                        .unwrap()
                        .unwrap()
                        .storage_state,
                    "pruned"
                );
                let mut history = protection_full_rows(&store.connection);
                history.retain(|table, _| {
                    matches!(
                        table.as_str(),
                        "protection_operations" | "protection_audit" | "automatic_backup_slots"
                    )
                });
                assert_eq!(
                    history, creation_history,
                    "prune must not change complete creation receipts/audit/slots"
                );
            }
            assert!(!store.root.join("backups").join(id).exists());
            assert!(!store.root.join(".pruning").join(id).exists());
            assert!(!store
                .root
                .join(".deleting")
                .join(format!("{}-{id}", request.operation_id))
                .exists());
        }
    }
}

#[test]
#[cfg(feature = "mcp-test-support")]
fn backup_prune_restore_transaction_both_orders_protect_source() {
    for restore_first in [false, true] {
        let root = tempfile::tempdir().unwrap().keep();
        eprintln!(
            "restore/prune order={restore_first} retained root: {}",
            root.display()
        );
        let service = StoreBootstrap::open_for_mcp_test(&root).unwrap();
        let generation = service.store_generation().unwrap();
        let mut ids = Vec::new();
        for _ in 0..8 {
            let id = Uuid::new_v4().to_string();
            service
                .create_backup_bound(
                    BackupKindV1::Automatic,
                    &Uuid::new_v4().to_string(),
                    &id,
                    None,
                    &generation,
                    "automatic_scheduler",
                    None,
                )
                .unwrap();
            ids.push(id);
        }
        let id = &ids[0];
        let store = ProtectionStore::open(&root).unwrap();
        let artifact_digest = query_summary(&store.connection, id)
            .unwrap()
            .unwrap()
            .artifact_digest
            .unwrap();
        let preview = service
            .preview_restore_backup_v1(&PreviewRestoreBackupV1Request {
                schema_version: 1,
                backup_id: id.clone(),
                artifact_digest: artifact_digest.clone(),
                store_generation: generation.clone(),
            })
            .unwrap();
        let request = RestoreBackupV1Request {
            schema_version: 1,
            operation_id: Uuid::new_v4().to_string(),
            backup_id: id.clone(),
            artifact_digest,
            store_generation: generation,
            preview_token: preview.preview_token,
        };
        if restore_first {
            let _coordinator = restore_coordination::RestoreCoordinator::prepare(
                &service,
                &request,
                "synthetic-owner",
            )
            .unwrap();
            assert!(prune_automatic(&store).unwrap().is_empty());
            assert_eq!(
                query_summary(&store.connection, id)
                    .unwrap()
                    .unwrap()
                    .storage_state,
                "available"
            );
            assert!(store.root.join("backups").join(id).exists());
            assert!(backup_has_active_restore(&store.connection, id).unwrap());
            continue;
        }
        write_synced(
            &root.join("restore-request.json"),
            &serde_json::to_vec(&request).unwrap(),
        )
        .unwrap();
        drop(store);
        drop(service);
        let spawn = |label: &str, action: &str, binding: &str, point: &str| {
            std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "data::protection::tests::backup_process_owner",
                    "--ignored",
                    "--nocapture",
                ])
                .env("JISI_BACKUP_UNIT_ROOT", &root)
                .env("JISI_BACKUP_UNIT_OPERATION", binding)
                .env("JISI_BACKUP_UNIT_ACTION", action)
                .env("JISI_BACKUP_UNIT_PAUSE_POINT", point)
                .stdout(std::process::Stdio::from(
                    File::create(root.join(format!("{label}.stdout.log"))).unwrap(),
                ))
                .stderr(std::process::Stdio::from(
                    File::create(root.join(format!("{label}.stderr.log"))).unwrap(),
                ))
                .spawn()
                .unwrap()
        };
        let wait = |point: &str| {
            let until = std::time::Instant::now() + Duration::from_secs(10);
            while !root.join(format!("{point}.reached")).exists() {
                assert!(std::time::Instant::now() < until);
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let mut restore = spawn(
            "restore",
            "restore_prepare_recheck",
            &request.operation_id,
            "restore_before_prepare_transaction",
        );
        wait("restore_before_prepare_transaction");
        let mut prune = spawn("prune", "prune", id, "prune_prepared_checkpoint");
        wait("prune_prepared_checkpoint");
        write_synced(
            &root.join("children.json"),
            &serde_json::to_vec(&json!({"restore":restore.id(),"prune":prune.id()})).unwrap(),
        )
        .unwrap();
        let store = ProtectionStore::open(&root).unwrap();
        assert_eq!(
            query_summary(&store.connection, id)
                .unwrap()
                .unwrap()
                .storage_state,
            "prune_prepared"
        );
        write_synced(
            &root.join("restore_before_prepare_transaction.resume"),
            b"continue",
        )
        .unwrap();
        assert!(restore.wait().unwrap().success());
        assert_eq!(
            store
                .connection
                .query_row(
                    "SELECT count(*) FROM protection_operations WHERE operation_id=?1",
                    [&request.operation_id],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
            0,
            "transaction rejection inserts no restore binding"
        );
        write_synced(&root.join("prune_prepared_checkpoint.resume"), b"continue").unwrap();
        assert!(prune.wait().unwrap().success());
        assert_eq!(
            query_summary(&store.connection, id)
                .unwrap()
                .unwrap()
                .storage_state,
            "pruned"
        );
    }
}

#[test]
#[cfg(feature = "mcp-test-support")]
fn backup_retention_twenty_cross_week_empty_week_and_active_reference() {
    let root = tempfile::tempdir().unwrap().keep();
    eprintln!("20 retention retained root: {}", root.display());
    let service = StoreBootstrap::open_for_mcp_test(&root).unwrap();
    let generation = service.store_generation().unwrap();
    let now = local_clock().unwrap();
    let weeks = previous_iso_weeks(&now.iso_week, 6).unwrap();
    let mut rows = Vec::new();
    for (index, count) in [(6, 2), (5, 2), (4, 2), (3, 2), (1, 2), (0, 10)] {
        let week = if index == 0 {
            now.iso_week.clone()
        } else {
            weeks[index - 1].clone()
        };
        let (year, week_number) = week.split_once("-W").unwrap();
        let monday = time::Date::from_iso_week_date(
            year.parse().unwrap(),
            week_number.parse().unwrap(),
            time::Weekday::Monday,
        )
        .unwrap();
        let local = LocalClock {
            date: format!(
                "{:04}-{:02}-{:02}",
                monday.year(),
                monday.month() as u8,
                monday.day()
            ),
            iso_week: week.clone(),
            offset_minutes: now.offset_minutes,
        };
        for _ in 0..count {
            let id = Uuid::new_v4().to_string();
            service
                .create_backup_bound(
                    BackupKindV1::Automatic,
                    &Uuid::new_v4().to_string(),
                    &id,
                    None,
                    &generation,
                    "automatic_scheduler",
                    Some(&local),
                )
                .unwrap();
            rows.push((id, week.clone()));
        }
    }
    assert_eq!(rows.len(), 20);
    let store = ProtectionStore::open(&root).unwrap();
    let protected = &rows[0].0;
    let digest = query_summary(&store.connection, protected)
        .unwrap()
        .unwrap()
        .artifact_digest
        .unwrap();
    let preview = service
        .preview_restore_backup_v1(&PreviewRestoreBackupV1Request {
            schema_version: 1,
            backup_id: protected.clone(),
            artifact_digest: digest.clone(),
            store_generation: generation.clone(),
        })
        .unwrap();
    let _coordinator = restore_coordination::RestoreCoordinator::prepare(
        &service,
        &RestoreBackupV1Request {
            schema_version: 1,
            operation_id: Uuid::new_v4().to_string(),
            backup_id: protected.clone(),
            artifact_digest: digest,
            store_generation: generation,
            preview_token: preview.preview_token,
        },
        "synthetic-owner",
    )
    .unwrap();
    let mut before = protection_full_rows(&store.connection);
    before.retain(|table, _| {
        matches!(
            table.as_str(),
            "protection_operations" | "protection_audit" | "automatic_backup_slots"
        )
    });
    assert!(prune_automatic(&store).unwrap().is_empty());
    // Sequence positions are deliberately explicit, independent of the
    // production weekly selection routine. W-2 is empty: no W-5 fill.
    let expected: BTreeSet<usize> = [0, 5, 7, 9, 13, 14, 15, 16, 17, 18, 19]
        .into_iter()
        .collect();
    for (position, (id, _)) in rows.iter().enumerate() {
        assert_eq!(
            query_summary(&store.connection, id)
                .unwrap()
                .unwrap()
                .storage_state,
            if expected.contains(&position) {
                "available"
            } else {
                "pruned"
            },
            "position {position}"
        );
    }
    let mut after = protection_full_rows(&store.connection);
    after.retain(|table, _| {
        matches!(
            table.as_str(),
            "protection_operations" | "protection_audit" | "automatic_backup_slots"
        )
    });
    assert_eq!(
        after, before,
        "all historical receipt, audit and slot rows must stay unchanged"
    );
    write_synced(&root.join("retention-oracle.json"),&serde_json::to_vec(&json!({"weeks":rows,"keptPositions":expected,"emptyWeek":weeks[1],"protectedSource":protected})).unwrap()).unwrap();
}

#[test]
#[cfg(feature = "mcp-test-support")]
fn retention_mixed_protected_kinds_and_manual_no_automatic_prune() {
    let root = tempfile::tempdir().unwrap().keep();
    eprintln!("BR06/10 mixed retained root {}", root.display());
    let service = StoreBootstrap::open_for_mcp_test(&root).unwrap();
    let generation = service.store_generation().unwrap();
    let local = local_clock().unwrap();
    let mut automatic = Vec::new();
    for _ in 0..8 {
        let id = Uuid::new_v4().to_string();
        service
            .create_backup_bound(
                BackupKindV1::Automatic,
                &Uuid::new_v4().to_string(),
                &id,
                None,
                &generation,
                "automatic_scheduler",
                Some(&local),
            )
            .unwrap();
        automatic.push(id);
    }
    let manual = service
        .create_manual_backup_v1(&CreateManualBackupV1Request {
            schema_version: 1,
            operation_id: Uuid::new_v4().to_string(),
            store_generation: generation.clone(),
        })
        .unwrap()
        .backup;
    let store = ProtectionStore::open(&root).unwrap();
    for id in &automatic {
        assert_eq!(
            query_summary(&store.connection, id)
                .unwrap()
                .unwrap()
                .storage_state,
            "available",
            "manual must not run automatic retention"
        );
    }
    drop(store);
    drop(service);
    let mut protected_ids = vec![manual.backup_id.clone()];
    for (label, point, invalid) in [
        ("unverified", "backup_copy_closed", false),
        ("invalid", "quarantine_terminal", true),
    ] {
        let request = CreateManualBackupV1Request {
            schema_version: 1,
            operation_id: Uuid::new_v4().to_string(),
            store_generation: generation.clone(),
        };
        write_synced(
            &root.join("request.json"),
            &serde_json::to_vec(&request).unwrap(),
        )
        .unwrap();
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "data::protection::tests::backup_process_owner",
                "--ignored",
                "--nocapture",
            ])
            .env("JISI_BACKUP_UNIT_ROOT", &root)
            .env("JISI_BACKUP_UNIT_OPERATION", &request.operation_id)
            .env("JISI_BACKUP_UNIT_EXIT_POINT", point)
            .stdout(std::process::Stdio::from(
                File::create(root.join(format!("{label}.stdout.log"))).unwrap(),
            ))
            .stderr(std::process::Stdio::from(
                File::create(root.join(format!("{label}.stderr.log"))).unwrap(),
            ));
        if invalid {
            command.env("JISI_BACKUP_UNIT_ERROR_POINT", "backup_before_verify");
        }
        let mut child = command.spawn().unwrap();
        assert_eq!(child.wait().unwrap().code(), Some(71));
        fs::rename(
            root.join("request.json"),
            root.join(format!("{label}-request.json")),
        )
        .unwrap();
        let store = ProtectionStore::open(&root).unwrap();
        let id: String = store
            .connection
            .query_row(
                "SELECT target_id FROM protection_operations WHERE operation_id=?1",
                [request.operation_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            query_summary(&store.connection, &id)
                .unwrap()
                .unwrap()
                .validation_status,
            if invalid { "invalid" } else { "unverified" }
        );
        protected_ids.push(id);
    }
    let path = root.clone();
    let runtime = crate::data::runtime::BusinessRuntime::start(root.clone(), "gui", move || {
        StoreBootstrap::open_d2_at_root(&path)
    })
    .unwrap();
    let lease = runtime.service().unwrap();
    let preview = lease
        .preview_restore_backup_v1(&PreviewRestoreBackupV1Request {
            schema_version: 1,
            backup_id: manual.backup_id.clone(),
            artifact_digest: manual.artifact_digest.clone().unwrap(),
            store_generation: generation.clone(),
        })
        .unwrap();
    let request = RestoreBackupV1Request {
        schema_version: 1,
        operation_id: Uuid::new_v4().to_string(),
        backup_id: manual.backup_id,
        artifact_digest: manual.artifact_digest.unwrap(),
        store_generation: generation,
        preview_token: preview.preview_token,
    };
    let mut coordinator = lease.detach_restore(&request, "local_ui").unwrap();
    coordinator.drain().unwrap();
    protected_ids.push(coordinator.prepare_safety().unwrap());
    coordinator
        .fail_pre_switch(ErrorCode::CandidateStageFailed)
        .unwrap();
    drop(coordinator);
    runtime.shutdown().unwrap();
    let store = ProtectionStore::open(&root).unwrap();
    for id in &automatic {
        let summary = query_summary(&store.connection, id).unwrap().unwrap();
        assert_eq!(summary.kind, BackupKindV1::Automatic);
        assert!(store
            .connection
            .query_row(
                "SELECT purpose_operation_id FROM backup_artifacts WHERE backup_id=?1",
                [id],
                |r| r.get::<_, Option<String>>(0)
            )
            .unwrap()
            .is_none());
    }
    for id in &protected_ids[..3] {
        let summary = query_summary(&store.connection, id).unwrap().unwrap();
        assert_eq!(summary.kind, BackupKindV1::Manual);
        assert!(store
            .connection
            .query_row(
                "SELECT purpose_operation_id FROM backup_artifacts WHERE backup_id=?1",
                [id],
                |r| r.get::<_, Option<String>>(0)
            )
            .unwrap()
            .is_none());
    }
    let safety = query_summary(&store.connection, &protected_ids[3])
        .unwrap()
        .unwrap();
    assert_eq!(safety.kind, BackupKindV1::Safety);
    assert_eq!(
        store
            .connection
            .query_row(
                "SELECT purpose_operation_id FROM backup_artifacts WHERE backup_id=?1",
                [&protected_ids[3]],
                |r| r.get::<_, Option<String>>(0)
            )
            .unwrap(),
        Some(request.operation_id.clone())
    );
    fn tree(path: &Path) -> Vec<(PathBuf, u64, u64, Vec<u8>)> {
        use std::os::unix::fs::MetadataExt;
        let metadata = match fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return vec![],
            Err(e) => panic!("{e}"),
        };
        assert!(!metadata.file_type().is_symlink());
        let mut result = vec![(
            path.to_path_buf(),
            metadata.dev(),
            metadata.ino(),
            if metadata.is_file() {
                fs::read(path).unwrap()
            } else {
                vec![]
            },
        )];
        if metadata.is_dir() {
            for entry in fs::read_dir(path).unwrap() {
                result.extend(tree(&entry.unwrap().path()));
            }
        }
        result.sort_by(|a, b| a.0.cmp(&b.0));
        result
    }
    let preserved = || {
        let rows = protected_ids
            .iter()
            .map(|id| {
                let mut statement = store
                    .connection
                    .prepare("SELECT * FROM backup_artifacts WHERE backup_id=?1")
                    .unwrap();
                let columns = statement.column_count();
                statement
                    .query_row([id], |r| {
                        (0..columns)
                            .map(|i| r.get_ref(i).map(|v| format!("{v:?}")))
                            .collect::<rusqlite::Result<Vec<_>>>()
                    })
                    .unwrap()
            })
            .collect::<Vec<_>>();
        let mut files = Vec::new();
        for id in &protected_ids {
            files.extend(tree(&store.root.join("backups").join(id)));
            files.extend(tree(&store.root.join(".quarantine").join(id)));
            for entry in fs::read_dir(store.root.join(".staging")).unwrap() {
                let entry = entry.unwrap();
                if entry.file_name().to_str().unwrap().ends_with(id) {
                    files.extend(tree(&entry.path()));
                }
            }
        }
        files.sort_by(|a, b| a.0.cmp(&b.0));
        let mut history = protection_full_rows(&store.connection);
        history.retain(|table, _| {
            matches!(
                table.as_str(),
                "protection_operations" | "protection_audit" | "automatic_backup_slots"
            )
        });
        (rows, files, history)
    };
    let preserved_before = preserved();
    let before = protected_ids
        .iter()
        .map(|id| {
            (
                id.clone(),
                serde_json::to_value(query_summary(&store.connection, id).unwrap().unwrap())
                    .unwrap(),
            )
        })
        .collect::<Vec<_>>();
    assert!(prune_automatic(&store).unwrap().is_empty());
    assert_eq!(
        query_summary(&store.connection, &automatic[0])
            .unwrap()
            .unwrap()
            .storage_state,
        "pruned"
    );
    for id in &automatic[1..] {
        assert_eq!(
            query_summary(&store.connection, id)
                .unwrap()
                .unwrap()
                .storage_state,
            "available"
        );
    }
    for (id, summary) in before {
        assert_eq!(
            serde_json::to_value(query_summary(&store.connection, &id).unwrap().unwrap()).unwrap(),
            summary
        );
    }
    assert_eq!(
        preserved(),
        preserved_before,
        "protected full catalog/trees/bytes/inodes and all historical receipts/audits/slots"
    );
}

#[test]
#[cfg(feature = "mcp-test-support")]
fn backup_published_slots_pruned_deleted_missing_never_reschedule() {
    for state in ["pruned", "deleted", "missing"] {
        let root = tempfile::tempdir().unwrap().keep();
        eprintln!("published slot {state} retained root: {}", root.display());
        let service = StoreBootstrap::open_for_mcp_test(&root).unwrap();
        let local = local_clock().unwrap();
        let created = service
            .run_automatic_backup_if_due_at_v1(&local)
            .unwrap()
            .unwrap();
        let id = &created.backup.backup_id;
        let store = ProtectionStore::open(&root).unwrap();
        if state == "pruned" {
            for _ in 0..7 {
                service
                    .create_backup_bound(
                        BackupKindV1::Automatic,
                        &Uuid::new_v4().to_string(),
                        &Uuid::new_v4().to_string(),
                        None,
                        &service.store_generation().unwrap(),
                        "automatic_scheduler",
                        Some(&local),
                    )
                    .unwrap();
            }
            assert!(prune_automatic(&store).unwrap().is_empty());
            assert_eq!(
                query_summary(&store.connection, id)
                    .unwrap()
                    .unwrap()
                    .storage_state,
                "pruned"
            );
        } else if state == "deleted" {
            service
                .delete_backup_v1_for_actor(
                    &DeleteBackupV1Request {
                        schema_version: 1,
                        operation_id: Uuid::new_v4().to_string(),
                        backup_id: id.clone(),
                        artifact_digest: created.backup.artifact_digest.clone().unwrap(),
                    },
                    "synthetic-owner",
                )
                .unwrap();
        } else {
            fs::rename(
                store.root.join("backups").join(id),
                root.join("preserved-missing-artifact"),
            )
            .unwrap();
        }
        let before = protection_full_rows(&store.connection);
        assert!(service
            .run_automatic_backup_if_due_at_v1(&local)
            .unwrap()
            .is_none());
        assert!(service
            .run_automatic_backup_if_due_at_v1(&local)
            .unwrap()
            .is_none());
        assert_eq!(
            protection_full_rows(&store.connection),
            before,
            "published daily slot and historical receipt are not released by cleanup/missing files"
        );
    }
}

#[test]
#[cfg(feature = "mcp-test-support")]
fn backup_delete_conflicting_roots_bad_identity_and_terminal_resurrection_zero_removal() {
    for condition in [
        "two_roots",
        "bad_bytes",
        "bad_manifest",
        "terminal_resurrection",
    ] {
        let root = tempfile::tempdir().unwrap().keep();
        eprintln!(
            "delete identity {condition} retained root: {}",
            root.display()
        );
        let service = StoreBootstrap::open_for_mcp_test(&root).unwrap();
        let created = service
            .create_manual_backup_v1(&CreateManualBackupV1Request {
                schema_version: 1,
                operation_id: Uuid::new_v4().to_string(),
                store_generation: service.store_generation().unwrap(),
            })
            .unwrap();
        let request = DeleteBackupV1Request {
            schema_version: 1,
            operation_id: Uuid::new_v4().to_string(),
            backup_id: created.backup.backup_id,
            artifact_digest: created.backup.artifact_digest.unwrap(),
        };
        let store = ProtectionStore::open(&root).unwrap();
        let source = store.root.join("backups").join(&request.backup_id);
        let deleting = store
            .root
            .join(".deleting")
            .join(format!("{}-{}", request.operation_id, request.backup_id));
        if condition == "terminal_resurrection" {
            service
                .delete_backup_v1_for_actor(&request, "synthetic-owner")
                .unwrap();
            fs::create_dir(&source).unwrap();
            write_synced(&source.join("foreign-object"), b"synthetic resurrection").unwrap();
        } else if condition == "two_roots" {
            fs::create_dir(&deleting).unwrap();
            for name in ["business.sqlite3", "manifest.json"] {
                fs::copy(source.join(name), deleting.join(name)).unwrap();
            }
        } else if condition == "bad_bytes" {
            fs::write(source.join("business.sqlite3"), b"synthetic bad bytes").unwrap();
        } else {
            let mut manifest: Value =
                serde_json::from_slice(&fs::read(source.join("manifest.json")).unwrap()).unwrap();
            manifest["backupId"] = json!(Uuid::new_v4().to_string());
            manifest.as_object_mut().unwrap().remove("artifactDigest");
            let digest = canonical_digest(&manifest).unwrap();
            manifest["artifactDigest"] = json!(digest);
            fs::write(
                source.join("manifest.json"),
                serde_json::to_vec(&manifest).unwrap(),
            )
            .unwrap();
        }
        let files = || {
            let mut values = BTreeMap::new();
            for (label, directory) in [("source", &source), ("deleting", &deleting)] {
                if directory.exists() {
                    for entry in fs::read_dir(directory).unwrap() {
                        let path = entry.unwrap().path();
                        if path.is_file() {
                            values.insert(
                                format!("{label}/{}", path.file_name().unwrap().to_str().unwrap()),
                                file_sha256(&path).unwrap(),
                            );
                        }
                    }
                }
            }
            values
        };
        let before = files();
        let history = protection_full_rows(&store.connection);
        assert_eq!(
            service
                .delete_backup_v1_for_actor(&request, "synthetic-owner")
                .unwrap_err()
                .code,
            ErrorCode::ResultUnknown
        );
        assert_eq!(files(), before, "unknown identity must delete zero bytes");
        if condition == "terminal_resurrection" {
            assert_eq!(
                protection_full_rows(&store.connection),
                history,
                "terminal receipt cannot resurrect or mutate"
            );
        } else {
            assert_eq!(
                store
                    .connection
                    .query_row(
                        "SELECT outcome FROM protection_operations WHERE operation_id=?1",
                        [&request.operation_id],
                        |r| r.get::<_, String>(0)
                    )
                    .unwrap(),
                "prepared"
            );
            assert_eq!(
                store
                    .connection
                    .query_row(
                        "SELECT count(*) FROM protection_audit WHERE operation_id=?1",
                        [&request.operation_id],
                        |r| r.get::<_, i64>(0)
                    )
                    .unwrap(),
                0
            );
        }
    }
}

#[test]
fn protection_cold_initializer_waits_on_the_stable_lock_then_opens_the_winner() {
    let (root, _service) = fixture();
    let app_root = root
        .database_path()
        .parent()
        .and_then(Path::parent)
        .unwrap()
        .to_path_buf();
    let protection_root = app_root.join("protection");
    ensure_directory(&protection_root).unwrap();
    let lock = open_stable_lock_file(&protection_root.join(".protection-init.lock")).unwrap();
    lock.lock().unwrap();
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (finished_tx, finished_rx) = std::sync::mpsc::channel();
    let contender_root = app_root.clone();
    let contender = std::thread::spawn(move || {
        started_tx.send(()).unwrap();
        let result = ProtectionStore::open(&contender_root).map(|_| ());
        finished_tx.send(result).unwrap();
    });
    started_rx.recv().unwrap();
    assert!(finished_rx.recv_timeout(Duration::from_millis(50)).is_err());
    lock.unlock().unwrap();
    finished_rx
        .recv_timeout(Duration::from_secs(5))
        .unwrap()
        .unwrap();
    contender.join().unwrap();
    assert!(protection_root.join("protection.sqlite3").is_file());
    assert!(!protection_root
        .join(".protection-init-candidate.sqlite3")
        .exists());
}

#[test]
#[cfg(feature = "mcp-test-support")]
fn br00_native_batch_thirty_eight_err_points_preserve_unpublished_candidate() {
    let mut points = Vec::new();
    for index in 1..=14 {
        points.extend([("init_ddl_before", index), ("init_ddl_after", index)]);
    }
    points.extend([
        ("init_migration_row_before", 0),
        ("init_migration_row_after", 0),
        ("init_metadata_seed_before", 0),
        ("init_metadata_seed_after", 0),
        ("init_policy_seed_before", 0),
        ("init_policy_seed_after", 0),
        ("init_user_version_before", 0),
        ("init_user_version_after", 0),
        ("init_commit_before", 0),
        ("init_commit_after", 0),
    ]);
    assert_eq!(points.len(), 38);
    assert_eq!(hex(PROTECTION_SCHEMA_SQL.as_bytes()), MIGRATION_CHECKSUM);
    for (point, index) in points.iter().copied().chain([("success", 0)]) {
        let root = tempfile::tempdir().unwrap().keep();
        eprintln!("BR00 {point}[{index}] retained root {}", root.display());
        drop(StoreBootstrap::open_for_mcp_test(&root).unwrap());
        drop(crate::control::ControlStore::open_test_root(&root).unwrap());
        let business = root.join("data/workbench.sqlite3");
        let control = root.join("control/control.sqlite3");
        let unchanged = (fs::read(&business).unwrap(), fs::read(&control).unwrap());
        let protection = root.join("protection");
        ensure_directory(&protection).unwrap();
        let path = protection.join("protection.sqlite3");
        let mut visited = Vec::new();
        let result =
            initialize_protection_database_with_probe(&protection, &path, &mut |name, ordinal| {
                visited.push((name, ordinal));
                if (name, ordinal) == (point, index) {
                    Err(storage("isolated BR00 initialization fault"))
                } else {
                    Ok(())
                }
            });
        assert_eq!(
            (fs::read(&business).unwrap(), fs::read(&control).unwrap()),
            unchanged
        );
        let candidate = protection.join(".protection-init-candidate.sqlite3");
        if point == "success" {
            result.unwrap();
            assert_eq!(visited, points);
            assert!(path.is_file());
            assert!(!candidate.exists());
            verify_protection_database(&open_read_only(&path).unwrap()).unwrap();
            eprintln!(
                "BR00 success: exact 38 callbacks, original SQL checksum, published v1 verified"
            );
        } else {
            assert_eq!(result.unwrap_err().code, ErrorCode::StorageUnavailable);
            assert_eq!(visited.last(), Some(&(point, index)));
            assert!(!path.exists());
            assert!(candidate.is_file());
            let connection = open_read_only(&candidate).unwrap();
            let version: i64 = connection
                .query_row("PRAGMA user_version", [], |r| r.get(0))
                .unwrap();
            if point == "init_commit_after" {
                assert_eq!(version, 1);
                verify_protection_database(&connection).unwrap();
                eprintln!("BR00 {point}[{index}]: committed full candidate retained, not published; no rollback claim");
            } else {
                assert_eq!(version, 0);
                assert_eq!(
                    connection
                        .query_row(
                            "SELECT count(*) FROM sqlite_schema WHERE name NOT LIKE 'sqlite_%'",
                            [],
                            |r| r.get::<_, i64>(0)
                        )
                        .unwrap(),
                    0
                );
                eprintln!("BR00 {point}[{index}]: rolled back DDL/seeds/version, no published DB, business/control bytes unchanged");
            }
        }
    }
}

#[test]
#[cfg(feature = "mcp-test-support")]
fn br00_existing_foreign_identity_and_high_version_reject_without_rewriting_bytes() {
    let mut changed = Vec::new();
    for (label, application, version, expected) in [
        ("foreign", 17, 1, ErrorCode::ForeignApplicationId),
        (
            "high_version",
            PROTECTION_APPLICATION_ID,
            2,
            ErrorCode::IncompatibleSchemaVersion,
        ),
    ] {
        let root = tempfile::tempdir().unwrap().keep();
        eprintln!("BR00 {label} existing retained root {}", root.display());
        drop(StoreBootstrap::open_for_mcp_test(&root).unwrap());
        drop(crate::control::ControlStore::open_test_root(&root).unwrap());
        let business = fs::read(root.join("data/workbench.sqlite3")).unwrap();
        let control = fs::read(root.join("control/control.sqlite3")).unwrap();
        let protection = root.join("protection");
        ensure_directory(&protection).unwrap();
        let path = protection.join("protection.sqlite3");
        let connection = Connection::open(&path).unwrap();
        connection.execute_batch("CREATE TABLE synthetic_sentinel(value INTEGER); INSERT INTO synthetic_sentinel VALUES(9);").unwrap();
        connection
            .pragma_update(None, "application_id", application)
            .unwrap();
        connection
            .pragma_update(None, "user_version", version)
            .unwrap();
        drop(connection);
        let before = fs::read(&path).unwrap();
        write_synced(&root.join("rejected-before.sqlite3"), &before).unwrap();
        let error = ProtectionStore::open(&root).unwrap_err();
        assert_eq!(error.code, expected);
        assert_eq!(
            fs::read(root.join("data/workbench.sqlite3")).unwrap(),
            business
        );
        assert_eq!(
            fs::read(root.join("control/control.sqlite3")).unwrap(),
            control
        );
        assert!(!protection
            .join(".protection-init-candidate.sqlite3")
            .exists());
        let after = fs::read(&path).unwrap();
        eprintln!("BR00 {label}: error={:?}; before journal header={:?}, after={:?}; changed byte count={}",error.code,&before[18..20],&after[18..20],before.iter().zip(&after).filter(|(a,b)|a!=b).count());
        if after != before {
            changed.push((label, root));
        }
    }
    assert!(
        changed.is_empty(),
        "rejected existing protection files were rewritten: {changed:?}"
    );
}

#[test]
fn protection_cold_initializer_preserves_an_abnormal_candidate_for_diagnosis() {
    let (root, _service) = fixture();
    let app_root = root
        .database_path()
        .parent()
        .and_then(Path::parent)
        .unwrap()
        .to_path_buf();
    let protection_root = app_root.join("protection");
    ensure_directory(&protection_root).unwrap();
    let candidate = protection_root.join(".protection-init-candidate.sqlite3");
    write_synced(&candidate, b"preserved-abnormal-candidate").unwrap();
    let error = ProtectionStore::open(&app_root).unwrap_err();
    assert_eq!(error.code, ErrorCode::StorageUnavailable);
    assert_eq!(
        fs::read(&candidate).unwrap(),
        b"preserved-abnormal-candidate"
    );
    assert!(!protection_root.join("protection.sqlite3").exists());
}

#[test]
fn manual_terminal_replay_and_actor_conflict_precede_current_generation() {
    let root = tempfile::tempdir().unwrap().keep();
    eprintln!(
        "manual generation priority retained root: {}",
        root.display()
    );
    let service = crate::data::store::StoreBootstrap::open_d2_at_root(&root).unwrap();
    let request = CreateManualBackupV1Request {
        schema_version: 1,
        operation_id: Uuid::new_v4().to_string(),
        store_generation: service.store_generation().unwrap(),
    };
    let first = service
        .create_manual_backup_v1_for_actor(&request, "synthetic-owner")
        .unwrap();
    service
        .store
        .connection
        .execute(
            "UPDATE store_metadata SET store_generation=?1 WHERE id=1",
            [Uuid::new_v4().to_string()],
        )
        .unwrap();
    let db = Connection::open(root.join("protection/protection.sqlite3")).unwrap();
    let snapshot = || {
        db.query_row("SELECT (SELECT count(*) FROM protection_operations),(SELECT count(*) FROM protection_audit),(SELECT count(*) FROM backup_artifacts),(SELECT catalog_version FROM protection_metadata WHERE id=1)",[],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?,r.get::<_,i64>(2)?,r.get::<_,i64>(3)?))).unwrap()
    };
    let before = snapshot();
    let replay = service.create_manual_backup_v1_for_actor(&request, "synthetic-owner");
    let conflict = service.create_manual_backup_v1_for_actor(&request, "synthetic-other");
    assert_eq!(conflict.unwrap_err().code, ErrorCode::OperationConflict);
    let replay = replay.unwrap();
    assert!(replay.replayed);
    assert_eq!(replay.backup.backup_id, first.backup.backup_id);
    assert_eq!(snapshot(), before);
}

#[test]
fn manual_unbound_generation_mismatch_adds_no_operation_or_artifact() {
    let root = tempfile::tempdir().unwrap().keep();
    eprintln!("manual unbound priority retained root: {}", root.display());
    let service = crate::data::store::StoreBootstrap::open_d2_at_root(&root).unwrap();
    service.protection_overview_v1().unwrap();
    let request = CreateManualBackupV1Request {
        schema_version: 1,
        operation_id: Uuid::new_v4().to_string(),
        store_generation: Uuid::new_v4().to_string(),
    };
    assert_eq!(
        service
            .create_manual_backup_v1_for_actor(&request, "synthetic-owner")
            .unwrap_err()
            .code,
        ErrorCode::StoreGenerationMismatch
    );
    let db = Connection::open(root.join("protection/protection.sqlite3")).unwrap();
    let effects: (i64,i64,i64) = db.query_row("SELECT (SELECT count(*) FROM protection_operations),(SELECT count(*) FROM protection_audit),(SELECT count(*) FROM backup_artifacts)",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();
    assert_eq!(effects, (0, 0, 0));
    assert_eq!(
        std::fs::read_dir(root.join("protection/.staging"))
            .unwrap()
            .count(),
        0
    );
    assert_eq!(
        std::fs::read_dir(root.join("protection/backups"))
            .unwrap()
            .count(),
        0
    );
}

#[test]
#[cfg(feature = "mcp-test-support")]
fn restore_execution_before_binding_priority_and_changed_facts() {
    for case in [
        "generation_missing",
        "identity_stale",
        "facts",
        "generation_changed",
    ] {
        let root = tempfile::tempdir().unwrap().keep();
        eprintln!("BR12 retained root {} case={case}", root.display());
        let mut service = StoreBootstrap::open_for_mcp_test(&root).unwrap();
        let generation = service.store_generation().unwrap();
        let backup = service
            .create_manual_backup_v1(&CreateManualBackupV1Request {
                schema_version: 1,
                operation_id: Uuid::new_v4().to_string(),
                store_generation: generation.clone(),
            })
            .unwrap()
            .backup;
        let preview = service
            .preview_restore_backup_v1(&PreviewRestoreBackupV1Request {
                schema_version: 1,
                backup_id: backup.backup_id.clone(),
                artifact_digest: backup.artifact_digest.clone().unwrap(),
                store_generation: generation.clone(),
            })
            .unwrap();
        let mut request = RestoreBackupV1Request {
            schema_version: 1,
            operation_id: Uuid::new_v4().to_string(),
            backup_id: backup.backup_id,
            artifact_digest: backup.artifact_digest.unwrap(),
            store_generation: generation.clone(),
            preview_token: preview.preview_token,
        };
        let expected = match case {
            "generation_missing" => {
                request.store_generation = Uuid::new_v4().to_string();
                request.backup_id = Uuid::new_v4().to_string();
                ErrorCode::StoreGenerationMismatch
            }
            "identity_stale" => {
                request.artifact_digest = "a".repeat(64);
                request.preview_token = "b".repeat(64);
                ErrorCode::ArtifactIdentityConflict
            }
            "facts" => {
                service
                    .create_idea(
                        &crate::data::domain::OperationContext {
                            operation_id: Uuid::new_v4().to_string(),
                            store_generation: generation,
                        },
                        &Uuid::new_v4().to_string(),
                        &IdeaPayload {
                            title: "legitimate write after preview".into(),
                            notes: String::new(),
                            tags: vec![],
                        },
                    )
                    .unwrap();
                ErrorCode::RestorePreviewStale
            }
            "generation_changed" => {
                // Synthetic pre-execution fact change, not a migration or a restore.
                service
                    .store
                    .connection
                    .execute(
                        "UPDATE store_metadata SET store_generation=?1 WHERE id=1",
                        [Uuid::new_v4().to_string()],
                    )
                    .unwrap();
                ErrorCode::StoreGenerationMismatch
            }
            _ => unreachable!(),
        };
        let store = ProtectionStore::open(&root).unwrap();
        let before = protection_full_rows(&store.connection);
        let facts_before = snapshot_facts(&service.store.connection).unwrap();
        let files_before = fs::read_dir(root.join("protection/backups"))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect::<BTreeSet<_>>();
        let error = match restore_coordination::RestoreCoordinator::prepare(
            &service,
            &request,
            "synthetic-owner",
        ) {
            Err(error) => error,
            Ok(_) => panic!("{case}: must reject before binding"),
        };
        assert_eq!(error.code, expected, "{case}");
        assert_eq!(protection_full_rows(&store.connection), before);
        let after = snapshot_facts(&service.store.connection).unwrap();
        assert_eq!(
            (
                after.generation,
                after.commit_seq,
                after.digest,
                after.counts
            ),
            (
                facts_before.generation,
                facts_before.commit_seq,
                facts_before.digest,
                facts_before.counts
            )
        );
        assert_eq!(
            fs::read_dir(root.join("protection/backups"))
                .unwrap()
                .map(|e| e.unwrap().file_name())
                .collect::<BTreeSet<_>>(),
            files_before
        );
        let effects:(i64,i64,i64)=store.connection.query_row("SELECT (SELECT count(*) FROM protection_operations WHERE operation_id=?1),(SELECT count(*) FROM restore_attempts WHERE operation_id=?1),(SELECT count(*) FROM backup_artifacts WHERE kind='safety')", [&request.operation_id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();
        assert_eq!(effects, (0, 0, 0));
        assert_eq!(
            fs::read_dir(root.join("protection/.staging"))
                .unwrap()
                .count(),
            0
        );
    }
}

#[test]
fn protection_schema_is_independent_and_manual_backup_verifies() {
    let (root, service) = fixture();
    let generation = service.store_generation().unwrap();
    let result = service
        .create_manual_backup_v1(&CreateManualBackupV1Request {
            schema_version: 1,
            operation_id: Uuid::new_v4().hyphenated().to_string(),
            store_generation: generation,
        })
        .unwrap();
    assert_eq!(result.outcome, "committed");
    assert_eq!(result.backup.validation_status, "verified");
    let app_root = root
        .database_path()
        .parent()
        .and_then(Path::parent)
        .unwrap()
        .to_path_buf();
    let protection = Connection::open(app_root.join("protection/protection.sqlite3")).unwrap();
    assert_eq!(
        protection
            .query_row(
                "SELECT actor_id FROM protection_operations WHERE capability='CreateBackupV1'",
                [],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
        "local_ui"
    );
    assert_eq!(
        protection
            .query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
    let business = Connection::open(root.database_path()).unwrap();
    assert_eq!(
        business
            .query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        crate::data::store::SCHEMA_VERSION
    );
}

#[test]
fn br_r0_rejects_a_new_restore_before_generation_or_backup_checks_without_writes() {
    let (root, mut service) = fixture();
    let database_path = root.database_path();
    let app_root = database_path.parent().unwrap().parent().unwrap();
    let protection = ProtectionStore::open(app_root).unwrap();
    let before = (
        protection
            .connection
            .query_row("SELECT count(*) FROM protection_operations", [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap(),
        protection
            .connection
            .query_row("SELECT count(*) FROM restore_attempts", [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap(),
        protection
            .connection
            .query_row("SELECT count(*) FROM protection_audit", [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap(),
        protection
            .connection
            .query_row("SELECT count(*) FROM backup_artifacts", [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap(),
        snapshot_facts(&service.store.connection).unwrap(),
    );
    drop(protection);
    let error = service
        .restore_backup_v1(&RestoreBackupV1Request {
            schema_version: 1,
            operation_id: Uuid::new_v4().to_string(),
            backup_id: Uuid::new_v4().to_string(),
            artifact_digest: "a".repeat(64),
            store_generation: Uuid::new_v4().to_string(),
            preview_token: "b".repeat(64),
        })
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::RestoreBusy);
    let protection = ProtectionStore::open(app_root).unwrap();
    let after = (
        protection
            .connection
            .query_row("SELECT count(*) FROM protection_operations", [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap(),
        protection
            .connection
            .query_row("SELECT count(*) FROM restore_attempts", [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap(),
        protection
            .connection
            .query_row("SELECT count(*) FROM protection_audit", [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap(),
        protection
            .connection
            .query_row("SELECT count(*) FROM backup_artifacts", [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap(),
        snapshot_facts(&service.store.connection).unwrap(),
    );
    assert_eq!(before.0, after.0);
    assert_eq!(before.1, after.1);
    assert_eq!(before.2, after.2);
    assert_eq!(before.3, after.3);
    assert_eq!(before.4.generation, after.4.generation);
    assert_eq!(before.4.commit_seq, after.4.commit_seq);
    assert_eq!(before.4.digest, after.4.digest);
}

#[test]
fn br_r0_cold_rejection_does_not_initialize_the_protection_domain() {
    let (root, mut service) = fixture();
    let database_path = root.database_path();
    let app_root = database_path.parent().unwrap().parent().unwrap();
    let protection_root = app_root.join("protection");
    assert!(!protection_root.exists());
    let error = service
        .restore_backup_v1(&RestoreBackupV1Request {
            schema_version: 1,
            operation_id: Uuid::new_v4().to_string(),
            backup_id: Uuid::new_v4().to_string(),
            artifact_digest: "a".repeat(64),
            store_generation: Uuid::new_v4().to_string(),
            preview_token: "b".repeat(64),
        })
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::RestoreBusy);
    assert!(!protection_root.exists());
}

#[test]
fn br_r0_replays_a_stale_generation_committed_restore_before_preview_checks() {
    let (root, mut service) = fixture();
    let request = RestoreBackupV1Request {
        schema_version: 1,
        operation_id: Uuid::new_v4().to_string(),
        backup_id: Uuid::new_v4().to_string(),
        artifact_digest: "a".repeat(64),
        store_generation: Uuid::new_v4().to_string(),
        preview_token: "b".repeat(64),
    };
    let expected = RestoreBackupV1Result {
        operation_id: request.operation_id.clone(),
        outcome: "committed".into(),
        backup_id: request.backup_id.clone(),
        safety_backup_id: Some(Uuid::new_v4().to_string()),
        old_store_generation: request.store_generation.clone(),
        new_store_generation: Some(Uuid::new_v4().to_string()),
        state: "committed".into(),
        replayed: false,
    };
    let database_path = root.database_path();
    let app_root = database_path.parent().unwrap().parent().unwrap();
    let mut protection = ProtectionStore::open(app_root).unwrap();
    let digest = canonical_digest(&serde_json::to_value(&request).unwrap()).unwrap();
    let now = timestamp().unwrap();
    let tx = protection.connection.transaction().unwrap();
    insert_committed_operation(
        &tx,
        &request.operation_id,
        "local_ui",
        "RestoreBackupV1",
        "backup",
        &request.backup_id,
        &format!(
            "store_generation={};artifact={}",
            request.store_generation, request.artifact_digest
        ),
        &digest,
        &expected,
        &now,
    )
    .unwrap();
    tx.commit().unwrap();
    drop(protection);

    let replayed = service.restore_backup_v1(&request).unwrap();
    assert_eq!(replayed.operation_id, expected.operation_id);
    assert_eq!(replayed.new_store_generation, expected.new_store_generation);
    assert!(replayed.replayed);
}

#[test]
fn br_r0_keeps_explicit_failure_and_prepared_restore_read_only_across_restart() {
    let (root, service) = fixture();
    let prepared = RestoreBackupV1Request {
        schema_version: 1,
        operation_id: Uuid::new_v4().to_string(),
        backup_id: Uuid::new_v4().to_string(),
        artifact_digest: "c".repeat(64),
        store_generation: Uuid::new_v4().to_string(),
        preview_token: "d".repeat(64),
    };
    let failed = RestoreBackupV1Request {
        operation_id: Uuid::new_v4().to_string(),
        ..prepared.clone()
    };
    let database_path = root.database_path();
    let app_root = database_path.parent().unwrap().parent().unwrap();
    let mut protection = ProtectionStore::open(app_root).unwrap();
    let now = timestamp().unwrap();
    let tx = protection.connection.transaction().unwrap();
    for request in [&prepared, &failed] {
        let digest = canonical_digest(&serde_json::to_value(request).unwrap()).unwrap();
        insert_prepared_operation(
            &tx,
            &request.operation_id,
            "local_ui",
            "RestoreBackupV1",
            "backup",
            &request.backup_id,
            &format!(
                "store_generation={};artifact={}",
                request.store_generation, request.artifact_digest
            ),
            &digest,
            &now,
        )
        .unwrap();
    }
    tx.execute(
            "UPDATE protection_operations SET outcome='explicit_failed',error_code='backup_validation_failed',finished_at=?1 WHERE operation_id=?2",
            params![now, failed.operation_id],
        ).unwrap();
    tx.commit().unwrap();
    drop(protection);
    drop(service);

    let store = StoreBootstrap::open_for_test(&root).unwrap();
    let mut restarted = D2Service::from_store(store);
    let prepared_error = restarted.restore_backup_v1(&prepared).unwrap_err();
    assert_eq!(prepared_error.code, ErrorCode::ResultUnknown);
    let failed_error = restarted.restore_backup_v1(&failed).unwrap_err();
    assert_eq!(failed_error.code, ErrorCode::BackupValidationFailed);
    let protection = ProtectionStore::open(app_root).unwrap();
    assert_eq!(
        protection
            .connection
            .query_row("SELECT count(*) FROM restore_attempts", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert_eq!(
        protection
            .connection
            .query_row("SELECT count(*) FROM protection_audit", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert_eq!(
        protection
            .connection
            .query_row(
                "SELECT outcome FROM protection_operations WHERE operation_id=?1",
                [&prepared.operation_id],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
        "prepared"
    );
}

#[test]
fn br_r0_binding_and_actor_mismatch_win_over_the_pause_without_writes() {
    let (root, mut service) = fixture();
    let request = RestoreBackupV1Request {
        schema_version: 1,
        operation_id: Uuid::new_v4().to_string(),
        backup_id: Uuid::new_v4().to_string(),
        artifact_digest: "e".repeat(64),
        store_generation: Uuid::new_v4().to_string(),
        preview_token: "f".repeat(64),
    };
    let database_path = root.database_path();
    let app_root = database_path.parent().unwrap().parent().unwrap();
    let mut protection = ProtectionStore::open(app_root).unwrap();
    let digest = canonical_digest(&serde_json::to_value(&request).unwrap()).unwrap();
    let now = timestamp().unwrap();
    let tx = protection.connection.transaction().unwrap();
    insert_prepared_operation(
        &tx,
        &request.operation_id,
        "local_ui",
        "RestoreBackupV1",
        "backup",
        &request.backup_id,
        &format!(
            "store_generation={};artifact={}",
            request.store_generation, request.artifact_digest
        ),
        &digest,
        &now,
    )
    .unwrap();
    tx.commit().unwrap();
    drop(protection);

    let mut changed = vec![];
    let mut value = request.clone();
    value.preview_token = "0".repeat(64);
    changed.push(value);
    let mut value = request.clone();
    value.store_generation = Uuid::new_v4().to_string();
    changed.push(value);
    let mut value = request.clone();
    value.artifact_digest = "1".repeat(64);
    changed.push(value);
    let mut value = request.clone();
    value.backup_id = Uuid::new_v4().to_string();
    changed.push(value);
    for value in changed {
        assert_eq!(
            service.restore_backup_v1(&value).unwrap_err().code,
            ErrorCode::OperationConflict
        );
    }
    assert_eq!(
        service
            .restore_backup_v1_for_actor(&request, "agent:different")
            .unwrap_err()
            .code,
        ErrorCode::OperationConflict,
    );
    assert!(service
        .get_protection_operation_v1(&GetProtectionOperationV1Request {
            schema_version: 1,
            operation_id: request.operation_id.clone()
        })
        .unwrap()
        .is_some());
    assert!(service
        .get_protection_operation_v1_for_actor(
            &GetProtectionOperationV1Request {
                schema_version: 1,
                operation_id: request.operation_id.clone()
            },
            "agent:different"
        )
        .unwrap()
        .is_none());
    let protection = ProtectionStore::open(app_root).unwrap();
    assert_eq!(
        protection
            .connection
            .query_row("SELECT count(*) FROM protection_operations", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert_eq!(
        protection
            .connection
            .query_row("SELECT count(*) FROM restore_attempts", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert_eq!(
        protection
            .connection
            .query_row("SELECT count(*) FROM protection_audit", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[test]
fn preview_remains_available_while_new_restore_creates_no_safety_or_generation_change() {
    let (_root, mut service) = fixture();
    let generation = service.store_generation().unwrap();
    let backup = service
        .create_manual_backup_v1(&CreateManualBackupV1Request {
            schema_version: 1,
            operation_id: Uuid::new_v4().hyphenated().to_string(),
            store_generation: generation.clone(),
        })
        .unwrap();
    service
        .store
        .connection
        .execute(
            "UPDATE tasks SET title='after backup' WHERE id=(SELECT id FROM tasks LIMIT 1)",
            [],
        )
        .unwrap();
    let current = service.store_generation().unwrap();
    let digest = backup.backup.artifact_digest.clone().unwrap();
    let preview = service
        .preview_restore_backup_v1(&PreviewRestoreBackupV1Request {
            schema_version: 1,
            backup_id: backup.backup.backup_id.clone(),
            artifact_digest: digest.clone(),
            store_generation: current.clone(),
        })
        .unwrap();
    let error = service
        .restore_backup_v1(&RestoreBackupV1Request {
            schema_version: 1,
            operation_id: Uuid::new_v4().hyphenated().to_string(),
            backup_id: backup.backup.backup_id,
            artifact_digest: digest,
            store_generation: current.clone(),
            preview_token: preview.preview_token,
        })
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::RestoreBusy);
    assert_eq!(service.store_generation().unwrap(), current);
    let database_path = _root.database_path();
    let app_root = database_path.parent().unwrap().parent().unwrap();
    let protection = ProtectionStore::open(app_root).unwrap();
    assert_eq!(
        protection
            .connection
            .query_row(
                "SELECT count(*) FROM backup_artifacts WHERE kind='safety'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        0
    );
}

#[test]
fn backup_and_restore_include_verified_idea_image_objects() {
    let (root, mut service) = fixture();
    let bytes = synthetic_png_bytes(120, 80, b"backup-image-object");
    let uploaded = service
        .upload_idea_image_v1(&UploadIdeaImageV1Request {
            schema_version: 1,
            mime_type: "image/png".into(),
            data_base64: base64::engine::general_purpose::STANDARD.encode(&bytes),
            width: 120,
            height: 80,
        })
        .unwrap();
    let idea_id = Uuid::new_v4().hyphenated().to_string();
    let context = crate::data::domain::OperationContext {
        operation_id: Uuid::new_v4().hyphenated().to_string(),
        store_generation: service.store_generation().unwrap(),
    };
    service
        .create_idea_with_image_v1(
            &context,
            &idea_id,
            &Uuid::new_v4().hyphenated().to_string(),
            &IdeaPayload {
                title: "备份截图".into(),
                notes: String::new(),
                tags: vec![],
            },
            &uploaded,
        )
        .unwrap();
    let generation = service.store_generation().unwrap();
    let backup = service
        .create_manual_backup_v1(&CreateManualBackupV1Request {
            schema_version: 1,
            operation_id: Uuid::new_v4().hyphenated().to_string(),
            store_generation: generation.clone(),
        })
        .unwrap();
    let database_path = root.database_path();
    let app_root = database_path.parent().unwrap().parent().unwrap();
    let backup_object = app_root
        .join("protection/backups")
        .join(&backup.backup.backup_id)
        .join("assets/ideas")
        .join(&uploaded.object_key);
    assert_eq!(fs::read(&backup_object).unwrap(), bytes);

    let backup_directory = backup_object
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let mut omitted = backup_files::read_manifest(&backup_directory.join("manifest.json")).unwrap();
    omitted.assets.clear();
    omitted.legacy_empty_assets_omitted = true;
    omitted.artifact_digest = manifest_digest(&omitted).unwrap();
    assert!(verify_business_database(&backup_directory.join("business.sqlite3"),&omitted,None,None).is_err(),"legacy empty-assets allowance cannot hide nonempty attachment rows even with its matching selfdigest");

    let digest = backup.backup.artifact_digest.clone().unwrap();
    let preview = service
        .preview_restore_backup_v1(&PreviewRestoreBackupV1Request {
            schema_version: 1,
            backup_id: backup.backup.backup_id.clone(),
            artifact_digest: digest.clone(),
            store_generation: generation.clone(),
        })
        .unwrap();
    let error = service
        .restore_backup_v1(&RestoreBackupV1Request {
            schema_version: 1,
            operation_id: Uuid::new_v4().hyphenated().to_string(),
            backup_id: backup.backup.backup_id,
            artifact_digest: digest,
            store_generation: generation,
            preview_token: preview.preview_token,
        })
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::RestoreBusy);
    assert_eq!(
        base64::engine::general_purpose::STANDARD
            .decode(service.read_idea_image_v1(&idea_id).unwrap().data_base64)
            .unwrap(),
        bytes
    );
}

#[test]
fn schema_v7_backup_is_verified_then_migrated_on_a_private_restore_candidate() {
    let (root, mut service) = fixture();
    let generation = service.store_generation().unwrap();
    let backup = service
        .create_manual_backup_v1(&CreateManualBackupV1Request {
            schema_version: 1,
            operation_id: Uuid::new_v4().hyphenated().to_string(),
            store_generation: generation.clone(),
        })
        .unwrap();
    let live_database_path = root.database_path();
    let app_root = live_database_path.parent().unwrap().parent().unwrap();
    let backup_dir = app_root
        .join("protection/backups")
        .join(&backup.backup.backup_id);
    let database_path = backup_dir.join("business.sqlite3");
    {
        let connection = Connection::open(&database_path).unwrap();
        connection
            .execute_batch(
                "DROP INDEX idea_attachments_asset_v8;\
                 DROP TABLE idea_attachments;\
                 DELETE FROM schema_migrations WHERE version=8;\
                 PRAGMA user_version=7;\
                 VACUUM;",
            )
            .unwrap();
    }
    let facts = snapshot_facts(&open_read_only(&database_path).unwrap()).unwrap();
    let mut manifest: BackupManifestV1 =
        serde_json::from_slice(&fs::read(backup_dir.join("manifest.json")).unwrap()).unwrap();
    manifest.user_version = 7;
    manifest.database.bytes = fs::metadata(&database_path).unwrap().len();
    manifest.database.sha256 = file_sha256(&database_path).unwrap();
    manifest.business_digest = facts.digest;
    manifest.counts = facts.counts;
    manifest.artifact_digest.clear();
    manifest.artifact_digest = manifest_digest(&manifest).unwrap();
    let temporary_manifest = backup_dir.join("manifest.legacy-test.tmp");
    write_synced(&temporary_manifest, &serde_json::to_vec(&manifest).unwrap()).unwrap();
    fs::rename(temporary_manifest, backup_dir.join("manifest.json")).unwrap();
    let protection_path = app_root.join("protection/protection.sqlite3");
    Connection::open(&protection_path)
            .unwrap()
            .execute(
                "UPDATE backup_artifacts SET manifest_digest=?1,artifact_digest=?1,database_digest=?2,database_bytes=?3,source_user_version=7 WHERE backup_id=?4",
                params![manifest.artifact_digest, manifest.database.sha256, manifest.database.bytes as i64, backup.backup.backup_id],
            )
            .unwrap();

    let preview = service
        .preview_restore_backup_v1(&PreviewRestoreBackupV1Request {
            schema_version: 1,
            backup_id: backup.backup.backup_id.clone(),
            artifact_digest: manifest.artifact_digest.clone(),
            store_generation: generation.clone(),
        })
        .unwrap();
    assert_eq!(preview.compatibility, "compatible_after_migration");
    let error = service
        .restore_backup_v1(&RestoreBackupV1Request {
            schema_version: 1,
            operation_id: Uuid::new_v4().hyphenated().to_string(),
            backup_id: backup.backup.backup_id,
            artifact_digest: manifest.artifact_digest,
            store_generation: generation,
            preview_token: preview.preview_token,
        })
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::RestoreBusy);
    assert!(!app_root.join("protection/.restore-candidates").exists());
    assert_eq!(
        service
            .store
            .connection
            .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        SCHEMA_VERSION
    );
    assert_eq!(
        service
            .store
            .connection
            .query_row("SELECT count(*) FROM idea_attachments", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

fn clock(date: &str, iso_week: &str, offset_minutes: i32) -> LocalClock {
    LocalClock {
        date: date.into(),
        iso_week: iso_week.into(),
        offset_minutes,
    }
}

#[test]
fn automatic_backup_uses_actual_local_day_without_backfill_or_duplicate_slots() {
    let (root, service) = fixture();
    let day_one = clock("2026-09-05", "2026-W36", 480);
    let day_two = clock("2026-09-06", "2026-W36", 480);
    assert!(service
        .run_automatic_backup_if_due_at_v1(&day_one)
        .unwrap()
        .is_some());
    assert!(service
        .run_automatic_backup_if_due_at_v1(&day_one)
        .unwrap()
        .is_none());
    assert!(service
        .run_automatic_backup_if_due_at_v1(&day_two)
        .unwrap()
        .is_some());
    // Clock rollback and timezone change revisit an existing calendar slot.
    assert!(service
        .run_automatic_backup_if_due_at_v1(&clock("2026-09-05", "2026-W36", -420))
        .unwrap()
        .is_none());
    let database_path = root.database_path();
    let app_root = database_path.parent().unwrap().parent().unwrap();
    let protection = ProtectionStore::open(app_root).unwrap();
    let counts: (i64, i64, i64) = protection
            .connection
            .query_row(
                "SELECT (SELECT count(*) FROM automatic_backup_slots),(SELECT count(*) FROM backup_artifacts WHERE kind='automatic'),(SELECT count(*) FROM protection_operations WHERE actor_id='automatic_scheduler')",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
    assert_eq!(counts, (2, 2, 2));
}

#[test]
fn automatic_backup_disabled_policy_creates_no_slot() {
    let (root, service) = fixture();
    service
        .update_backup_policy_v1(&UpdateBackupPolicyV1Request {
            schema_version: 1,
            operation_id: Uuid::new_v4().to_string(),
            enabled: false,
            policy_version: 1,
        })
        .unwrap();
    assert!(service
        .run_automatic_backup_if_due_at_v1(&clock("2026-09-05", "2026-W36", 480))
        .unwrap()
        .is_none());
    let database_path = root.database_path();
    let app_root = database_path.parent().unwrap().parent().unwrap();
    let protection = ProtectionStore::open(app_root).unwrap();
    assert_eq!(
        protection
            .connection
            .query_row("SELECT count(*) FROM automatic_backup_slots", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[test]
fn automatic_backup_reconciles_published_prepared_identity_without_a_second_write() {
    let (root, service) = fixture();
    let local = clock("2026-09-05", "2026-W36", 480);
    let first = service
        .run_automatic_backup_if_due_at_v1(&local)
        .unwrap()
        .unwrap();
    let database_path = root.database_path();
    let app_root = database_path.parent().unwrap().parent().unwrap();
    let protection = ProtectionStore::open(app_root).unwrap();
    // The real pre-receipt publish point is verified+staging, not
    // available+prepared (both available and receipt commit atomically).
    protection
        .connection
        .execute(
            "UPDATE backup_artifacts SET storage_state='staging' WHERE backup_id=?1",
            [&first.backup.backup_id],
        )
        .unwrap();
    protection
            .connection
            .execute(
                "UPDATE protection_operations SET outcome='prepared',result_canonical=NULL,finished_at=NULL WHERE operation_id=?1",
                [&first.operation_id],
            )
            .unwrap();
    protection
        .connection
        .execute(
            "UPDATE automatic_backup_slots SET state='reserved' WHERE operation_id=?1",
            [&first.operation_id],
        )
        .unwrap();
    drop(protection);
    let recovered = service
        .run_automatic_backup_if_due_at_v1(&local)
        .unwrap()
        .unwrap();
    assert_eq!(recovered.operation_id, first.operation_id);
    assert_eq!(recovered.backup.backup_id, first.backup.backup_id);
    assert!(recovered.replayed);
    let protection = ProtectionStore::open(app_root).unwrap();
    assert_eq!(
        protection
            .connection
            .query_row("SELECT count(*) FROM backup_artifacts", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        1
    );
}

#[test]
fn automatic_backup_keeps_incomplete_prepared_identity_unknown_without_duplicate_writes() {
    let (root, service) = fixture();
    let local = clock("2026-09-05", "2026-W36", 480);
    let first = service
        .run_automatic_backup_if_due_at_v1(&local)
        .unwrap()
        .unwrap();
    let database_path = root.database_path();
    let app_root = database_path.parent().unwrap().parent().unwrap();
    let protection = ProtectionStore::open(app_root).unwrap();
    let staging = app_root
        .join("protection/.staging")
        .join(format!("{}-{}", first.operation_id, first.backup.backup_id));
    fs::rename(
        app_root
            .join("protection/backups")
            .join(&first.backup.backup_id),
        &staging,
    )
    .unwrap();
    // A complete bound S is now resumable. An unbound extra object is not.
    fs::write(staging.join("foreign-object"), b"isolated unknown evidence").unwrap();
    protection
            .connection
            .execute(
                "UPDATE protection_operations SET outcome='prepared',result_canonical=NULL,finished_at=NULL WHERE operation_id=?1",
                [&first.operation_id],
            )
            .unwrap();
    protection
            .connection
            .execute(
                "UPDATE backup_artifacts SET validation_status='unverified',storage_state='staging' WHERE backup_id=?1",
                [&first.backup.backup_id],
            )
            .unwrap();
    protection
        .connection
        .execute(
            "UPDATE automatic_backup_slots SET state='reserved' WHERE operation_id=?1",
            [&first.operation_id],
        )
        .unwrap();
    drop(protection);
    assert_eq!(
        service
            .run_automatic_backup_if_due_at_v1(&local)
            .unwrap_err()
            .code,
        ErrorCode::ResultUnknown
    );
    let protection = ProtectionStore::open(app_root).unwrap();
    let identities: (String, String, i64, i64) = protection
            .connection
            .query_row(
                "SELECT operation_id,backup_id,(SELECT count(*) FROM protection_operations),(SELECT count(*) FROM backup_artifacts) FROM automatic_backup_slots WHERE local_date=?1",
                [&local.date],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
    assert_eq!(identities.0, first.operation_id);
    assert_eq!(identities.1, first.backup.backup_id);
    assert_eq!((identities.2, identities.3), (1, 1));
}

#[test]
fn automatic_backup_atomically_closes_a_conclusively_corrupt_final() {
    let (root, service) = fixture();
    let local = clock("2026-09-05", "2026-W36", 480);
    let first = service
        .run_automatic_backup_if_due_at_v1(&local)
        .unwrap()
        .unwrap();
    let database_path = root.database_path();
    let app_root = database_path.parent().unwrap().parent().unwrap();
    let protection = ProtectionStore::open(app_root).unwrap();
    protection
            .connection
            .execute(
                "UPDATE protection_operations SET outcome='prepared',result_canonical=NULL,finished_at=NULL WHERE operation_id=?1",
                [&first.operation_id],
            )
            .unwrap();
    protection
            .connection
            .execute(
                "UPDATE backup_artifacts SET validation_status='verified',storage_state='staging',diagnostic_code=NULL WHERE backup_id=?1",
                [&first.backup.backup_id],
            )
            .unwrap();
    protection
        .connection
        .execute(
            "UPDATE automatic_backup_slots SET state='reserved' WHERE operation_id=?1",
            [&first.operation_id],
        )
        .unwrap();
    // Keep the authoritative manifest identity; only its declared database
    // content is conclusively bad. A foreign/missing manifest is unknown.
    fs::write(
        app_root
            .join("protection/backups")
            .join(&first.backup.backup_id)
            .join("business.sqlite3"),
        b"invalid candidate contents",
    )
    .unwrap();
    drop(protection);

    assert_eq!(
        service
            .run_automatic_backup_if_due_at_v1(&local)
            .unwrap_err()
            .code,
        ErrorCode::BackupValidationFailed
    );
    assert!(service
        .run_automatic_backup_if_due_at_v1(&local)
        .unwrap()
        .is_none());
    let protection = ProtectionStore::open(app_root).unwrap();
    let state: (String, String, String, String, Option<String>, i64) = protection
            .connection
            .query_row(
                "SELECT s.state,o.outcome,a.validation_status,a.storage_state,a.diagnostic_code,(SELECT count(*) FROM protection_audit WHERE operation_id=s.operation_id AND outcome='explicit_failed') FROM automatic_backup_slots s JOIN protection_operations o ON o.operation_id=s.operation_id JOIN backup_artifacts a ON a.backup_id=s.backup_id WHERE s.local_date=?1",
                [&local.date],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            )
            .unwrap();
    assert_eq!(
        state,
        (
            "terminal_failed".into(),
            "explicit_failed".into(),
            "invalid".into(),
            "quarantined".into(),
            Some("backup_validation_failed".into()),
            1,
        )
    );
}

#[test]
fn automatic_failure_owner_excludes_another_filesystem_contender() {
    let (root, service) = fixture();
    let local = clock("2026-09-05", "2026-W36", 480);
    let first = service
        .run_automatic_backup_if_due_at_v1(&local)
        .unwrap()
        .unwrap();
    let database_path = root.database_path();
    let app_root = database_path.parent().unwrap().parent().unwrap();
    let protection = ProtectionStore::open(app_root).unwrap();
    protection
            .connection
            .execute(
                "UPDATE protection_operations SET outcome='prepared',result_canonical=NULL,finished_at=NULL WHERE operation_id=?1",
                [&first.operation_id],
            )
            .unwrap();
    protection
            .connection
            .execute(
                "UPDATE backup_artifacts SET validation_status='verified',storage_state='staging',diagnostic_code=NULL WHERE backup_id=?1",
                [&first.backup.backup_id],
            )
            .unwrap();
    protection
        .connection
        .execute(
            "UPDATE automatic_backup_slots SET state='reserved' WHERE operation_id=?1",
            [&first.operation_id],
        )
        .unwrap();
    let final_dir = app_root
        .join("protection/backups")
        .join(&first.backup.backup_id);
    fs::write(
        final_dir.join("business.sqlite3"),
        b"invalid bound database",
    )
    .unwrap();
    drop(protection);

    let barrier = std::sync::Arc::new(AutomaticFailureSettlementBarrier {
        operation_id: first.operation_id.clone(),
        observed: std::sync::Barrier::new(2),
        resume: std::sync::Barrier::new(2),
    });
    *AUTOMATIC_FAILURE_SETTLEMENT_BARRIER
        .get_or_init(|| std::sync::Mutex::new(None))
        .lock()
        .unwrap() = Some(barrier.clone());
    let peer = StoreBootstrap::open_internal_scheduler_peer(app_root).unwrap();
    let error_local = local.clone();
    let loser = std::thread::spawn(move || peer.run_automatic_backup_if_due_at_v1(&error_local));
    barrier.observed.wait();

    let excluded = service
        .run_automatic_backup_if_due_at_v1(&local)
        .unwrap_err();
    assert_eq!(excluded.code, ErrorCode::ResultUnknown);
    barrier.resume.wait();
    assert_eq!(
        loser.join().unwrap().unwrap_err().code,
        ErrorCode::BackupValidationFailed
    );
    *AUTOMATIC_FAILURE_SETTLEMENT_BARRIER
        .get()
        .unwrap()
        .lock()
        .unwrap() = None;

    let protection = ProtectionStore::open(app_root).unwrap();
    let state: (String, String, String, Option<String>, i64) = protection
            .connection
            .query_row(
                "SELECT s.state,o.outcome,a.validation_status,a.diagnostic_code,(SELECT count(*) FROM protection_audit WHERE operation_id=s.operation_id AND outcome='explicit_failed') FROM automatic_backup_slots s JOIN protection_operations o ON o.operation_id=s.operation_id JOIN backup_artifacts a ON a.backup_id=s.backup_id WHERE s.local_date=?1",
                [&local.date],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .unwrap();
    assert_eq!(
        state,
        (
            "terminal_failed".into(),
            "explicit_failed".into(),
            "invalid".into(),
            Some("backup_validation_failed".into()),
            1,
        )
    );
}

#[test]
fn automatic_success_owner_excludes_a_late_failure_contender() {
    let (root, service) = fixture();
    let local = clock("2026-09-05", "2026-W36", 480);
    let first = service
        .run_automatic_backup_if_due_at_v1(&local)
        .unwrap()
        .unwrap();
    let database_path = root.database_path();
    let app_root = database_path.parent().unwrap().parent().unwrap();
    let protection = ProtectionStore::open(app_root).unwrap();
    protection
            .connection
            .execute(
                "UPDATE protection_operations SET outcome='prepared',result_canonical=NULL,finished_at=NULL WHERE operation_id=?1",
                [&first.operation_id],
            )
            .unwrap();
    protection
            .connection
            .execute(
                "UPDATE backup_artifacts SET validation_status='verified',storage_state='staging',diagnostic_code=NULL WHERE backup_id=?1",
                [&first.backup.backup_id],
            )
            .unwrap();
    protection
        .connection
        .execute(
            "UPDATE automatic_backup_slots SET state='reserved' WHERE operation_id=?1",
            [&first.operation_id],
        )
        .unwrap();
    let catalog_before: i64 = protection
        .connection
        .query_row(
            "SELECT catalog_version FROM protection_metadata WHERE id=1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    drop(protection);

    let barrier = std::sync::Arc::new(AutomaticFailureSettlementBarrier {
        operation_id: first.operation_id.clone(),
        observed: std::sync::Barrier::new(2),
        resume: std::sync::Barrier::new(2),
    });
    *AUTOMATIC_SUCCESS_SETTLEMENT_BARRIER
        .get_or_init(|| std::sync::Mutex::new(None))
        .lock()
        .unwrap() = Some(barrier.clone());
    let success_peer = StoreBootstrap::open_internal_scheduler_peer(app_root).unwrap();
    let success_local = local.clone();
    let success_contender =
        std::thread::spawn(move || success_peer.run_automatic_backup_if_due_at_v1(&success_local));
    barrier.observed.wait();

    let final_dir = app_root
        .join("protection/backups")
        .join(&first.backup.backup_id);
    let failure = service
        .run_automatic_backup_if_due_at_v1(&local)
        .unwrap_err();
    assert_eq!(failure.code, ErrorCode::ResultUnknown);
    let protection_after_failure = ProtectionStore::open(app_root).unwrap();
    let authority_after_failure: (String, String, String, String, Option<String>, i64, i64, i64, i64) =
            protection_after_failure
                .connection
                .query_row(
                    "SELECT s.state,o.outcome,a.validation_status,a.storage_state,a.diagnostic_code,(SELECT count(*) FROM protection_operations),(SELECT count(*) FROM backup_artifacts),(SELECT count(*) FROM protection_audit WHERE operation_id=s.operation_id),m.catalog_version FROM automatic_backup_slots s JOIN protection_operations o ON o.operation_id=s.operation_id JOIN backup_artifacts a ON a.backup_id=s.backup_id JOIN protection_metadata m ON m.id=1 WHERE s.local_date=?1",
                    [&local.date],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?)),
                )
                .unwrap();
    drop(protection_after_failure);
    let files_after_failure: BTreeMap<String, String> = fs::read_dir(&final_dir)
        .unwrap()
        .map(|entry| {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            let digest = if path.is_file() {
                file_sha256(&path).unwrap()
            } else {
                "directory".into()
            };
            (name, digest)
        })
        .collect();
    barrier.resume.wait();
    let success_owner = success_contender.join().unwrap().unwrap().unwrap();
    assert_eq!(success_owner.operation_id, first.operation_id);
    *AUTOMATIC_SUCCESS_SETTLEMENT_BARRIER
        .get()
        .unwrap()
        .lock()
        .unwrap() = None;

    let files_after_loser: BTreeMap<String, String> = fs::read_dir(&final_dir)
        .unwrap()
        .map(|entry| {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            let digest = if path.is_file() {
                file_sha256(&path).unwrap()
            } else {
                "directory".into()
            };
            (name, digest)
        })
        .collect();
    assert_eq!(files_after_loser, files_after_failure);
    let protection = ProtectionStore::open(app_root).unwrap();
    let authority_after_loser: (String, String, String, String, Option<String>, i64, i64, i64, i64) =
            protection
                .connection
                .query_row(
                    "SELECT s.state,o.outcome,a.validation_status,a.storage_state,a.diagnostic_code,(SELECT count(*) FROM protection_operations),(SELECT count(*) FROM backup_artifacts),(SELECT count(*) FROM protection_audit WHERE operation_id=s.operation_id),m.catalog_version FROM automatic_backup_slots s JOIN protection_operations o ON o.operation_id=s.operation_id JOIN backup_artifacts a ON a.backup_id=s.backup_id JOIN protection_metadata m ON m.id=1 WHERE s.local_date=?1",
                    [&local.date],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?)),
                )
                .unwrap();
    assert_eq!(authority_after_failure.0, "reserved");
    assert_eq!(authority_after_failure.1, "prepared");
    assert_eq!(authority_after_failure.7, 1);
    assert_eq!(
        authority_after_loser,
        (
            "published".into(),
            "committed".into(),
            "verified".into(),
            "available".into(),
            None,
            1,
            1,
            2,
            catalog_before + 1,
        )
    );
}

#[test]
fn policy_cas_list_cursor_and_delete_are_authoritative() {
    let (root, service) = fixture();
    let generation = service.store_generation().unwrap();
    let backup = service
        .create_manual_backup_v1(&CreateManualBackupV1Request {
            schema_version: 1,
            operation_id: Uuid::new_v4().hyphenated().to_string(),
            store_generation: generation,
        })
        .unwrap();
    let policy = service
        .update_backup_policy_v1(&UpdateBackupPolicyV1Request {
            schema_version: 1,
            operation_id: Uuid::new_v4().hyphenated().to_string(),
            enabled: false,
            policy_version: 1,
        })
        .unwrap();
    assert!(!policy.enabled);
    let verify = service
        .verify_backup_v1(&VerifyBackupV1Request {
            schema_version: 1,
            operation_id: Uuid::new_v4().hyphenated().to_string(),
            backup_id: backup.backup.backup_id.clone(),
            artifact_digest: backup.backup.artifact_digest.clone().unwrap(),
        })
        .unwrap();
    assert_eq!(verify.outcome, "committed");
    let listed = service
        .list_backups_v1(&ListBackupsV1Request {
            schema_version: 1,
            filter: "all".into(),
            cursor: None,
            limit: 1,
        })
        .unwrap();
    assert_eq!(listed.items.len(), 1);
    let deleted = service
        .delete_backup_v1(&DeleteBackupV1Request {
            schema_version: 1,
            operation_id: Uuid::new_v4().hyphenated().to_string(),
            backup_id: backup.backup.backup_id,
            artifact_digest: backup.backup.artifact_digest.unwrap(),
        })
        .unwrap();
    assert_eq!(deleted.storage_state, "deleted");
    let app_root = root
        .database_path()
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_owned();
    let db = Connection::open(app_root.join("protection/protection.sqlite3")).unwrap();
    let effects: (i64,i64,i64) = db.query_row(
            "SELECT (SELECT count(*) FROM protection_operations WHERE actor_id='local_ui'),(SELECT count(*) FROM protection_audit WHERE actor_id='local_ui'),(SELECT count(*) FROM protection_operations WHERE actor_id<>'local_ui')",
            [], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?)),
        ).unwrap();
    assert_eq!(effects, (4, 4, 0));
}

#[test]
fn backup_asset_list_includes_knowledge_card_images_from_cards_and_drafts() {
    use crate::data::domain::OperationContext;
    use crate::data::knowledge::{KnowledgeLink, KnowledgePayload};
    let (_root, mut service) = fixture();
    let upload = |service: &D2Service, seed: &[u8]| {
        let bytes = synthetic_png_bytes(2, 2, seed);
        service
            .upload_idea_image_v1(&UploadIdeaImageV1Request {
                schema_version: 1,
                mime_type: "image/png".into(),
                data_base64: base64::engine::general_purpose::STANDARD.encode(&bytes),
                width: 2,
                height: 2,
            })
            .unwrap()
    };
    let saved = upload(&service, b"saved-card-image");
    let drafted = upload(&service, b"draft-only-image");
    let link = |image: &crate::data::idea_attachments::UploadedIdeaImageV1| KnowledgeLink {
        id: uuid::Uuid::new_v4().to_string(),
        label: None,
        url: format!("asset:{}#{}", image.object_key, image.byte_length),
    };
    let context = |service: &D2Service| OperationContext {
        operation_id: uuid::Uuid::new_v4().to_string(),
        store_generation: service.store_generation().unwrap(),
    };
    let payload = |links| KnowledgePayload {
        title: "带图".into(),
        body: "正文".into(),
        links,
        tags: vec![],
        relations: vec![],
    };
    let (card, draft) = (
        uuid::Uuid::new_v4().to_string(),
        uuid::Uuid::new_v4().to_string(),
    );
    let saved_payload = payload(vec![link(&saved)]);
    service
        .save_knowledge_draft(&context(&service), &draft, &card, None, 0, &saved_payload)
        .unwrap();
    let save = context(&service);
    service
        .prepare_knowledge_save(&save, &draft, 1, &card, 0, &saved_payload)
        .unwrap();
    service
        .commit_knowledge_save(&save, &draft, &card, 0, &saved_payload)
        .unwrap();
    let other_card = uuid::Uuid::new_v4().to_string();
    service
        .save_knowledge_draft(
            &context(&service),
            &uuid::Uuid::new_v4().to_string(),
            &other_card,
            None,
            0,
            &payload(vec![link(&drafted), link(&saved)]),
        )
        .unwrap();
    let keys: Vec<_> = attachment_manifest_rows(&service.store.connection)
        .unwrap()
        .into_iter()
        .map(|asset| (asset.object_key, asset.bytes))
        .collect();
    let mut expected = vec![
        (saved.object_key.clone(), saved.byte_length as u64),
        (drafted.object_key.clone(), drafted.byte_length as u64),
    ];
    expected.sort();
    assert_eq!(keys, expected);
}
