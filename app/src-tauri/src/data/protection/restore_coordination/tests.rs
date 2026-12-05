use super::*;
use crate::data::{
    runtime::BusinessRuntime,
    store::{StoreBootstrap, TestStoreRoot},
};
use std::sync::Arc;

fn fixture() -> (TestStoreRoot, Arc<BusinessRuntime>, RestoreBackupV1Request) {
    let root = TestStoreRoot::new();
    let path = root.path().to_path_buf();
    let runtime = BusinessRuntime::start(path.clone(), "gui", move || {
        StoreBootstrap::open_d2_at_root(&path)
    })
    .unwrap();
    let lease = runtime.service().unwrap();
    let generation = lease.store_generation().unwrap();
    let backup = lease
        .create_manual_backup_v1(&CreateManualBackupV1Request {
            schema_version: 1,
            operation_id: Uuid::new_v4().to_string(),
            store_generation: generation.clone(),
        })
        .unwrap()
        .backup;
    let preview = lease
        .preview_restore_backup_v1(&PreviewRestoreBackupV1Request {
            schema_version: 1,
            backup_id: backup.backup_id.clone(),
            artifact_digest: backup.artifact_digest.clone().unwrap(),
            store_generation: generation.clone(),
        })
        .unwrap();
    let request = RestoreBackupV1Request {
        schema_version: 1,
        operation_id: Uuid::new_v4().to_string(),
        backup_id: backup.backup_id,
        artifact_digest: backup.artifact_digest.unwrap(),
        store_generation: generation,
        preview_token: preview.preview_token,
    };
    drop(lease);
    (root, runtime, request)
}
fn db(root: &Path) -> Connection {
    Connection::open(root.join("protection/protection.sqlite3")).unwrap()
}
fn expire(root: &Path, operation: &str) {
    db(root).execute("UPDATE maintenance_sessions SET leader_lease_until_continuous_ns=0 WHERE operation_id=?1",[operation]).unwrap();
}
fn old_requested(root: &Path, operation: &str) {
    db(root).execute("UPDATE maintenance_sessions SET requested_at='2020-01-01T00:00:00Z' WHERE operation_id=?1",[operation]).unwrap();
}
fn br14a_assert_no_business_fds(root: &Path) {
    let identities = [
        root.join("data/.business-write-gate"),
        root.join("data/workbench.sqlite3"),
    ]
    .into_iter()
    .map(|path| {
        let metadata = fs::metadata(path).unwrap();
        (metadata.dev(), metadata.ino())
    })
    .collect::<Vec<_>>();
    let mut retained = 0;
    for entry in fs::read_dir("/dev/fd").unwrap() {
        let Ok(entry) = entry else {
            continue;
        };
        let Some(fd) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<i32>().ok())
        else {
            continue;
        };
        let mut stat: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(fd, &mut stat) } == 0
            && identities.contains(&(stat.st_dev as u64, stat.st_ino))
        {
            retained += 1;
        }
    }
    assert_eq!(retained, 0, "denied process must retain no gate/live FD");
}
fn await_closed(root: &Path, operation: &str) {
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        let pending:i64=db(root).query_row("SELECT count(*) FROM maintenance_participant_acks WHERE operation_id=?1 AND state='draining'",[operation],|r|r.get(0)).unwrap();
        if pending == 0 {
            break;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn candidate_2b_v8_new_generation_main_file_and_original_operation_replay() {
    let (root, runtime, request) = fixture();
    let mut coordinator = runtime
        .service()
        .unwrap()
        .detach_restore(&request, "local_ui")
        .unwrap();
    assert_eq!(coordinator.drain().unwrap(), DrainProgress::Exclusive);
    coordinator.prepare_safety().unwrap();
    let live = root.path().join("data/workbench.sqlite3");
    let live_bytes = fs::read(&live).unwrap();
    let facts = coordinator.prepare_candidate().unwrap();
    assert_ne!(facts.generation, request.store_generation);
    assert_eq!(facts.commit_seq, 0);
    let replay = coordinator.prepare_candidate().unwrap();
    assert_eq!(replay.generation, facts.generation);
    assert_eq!(replay.digest, facts.digest);
    assert_eq!(fs::read(&live).unwrap(), live_bytes);
    assert!(active_maintenance_operation(root.path()).unwrap().is_some());
    assert_eq!(
        db(root.path())
            .query_row(
                "SELECT state FROM restore_attempts WHERE operation_id=?1",
                [&request.operation_id],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
        "candidate_verified"
    );
    assert!(!root
        .path()
        .join("data")
        .join(format!(".restore-{}.journal", request.operation_id))
        .exists());
    drop(coordinator);
    runtime.shutdown().unwrap();
}

fn journal_fixture() -> (
    TestStoreRoot,
    Arc<BusinessRuntime>,
    RestoreBackupV1Request,
    RestoreCoordinator,
) {
    let (root, runtime, request) = fixture();
    let mut coordinator = runtime
        .service()
        .unwrap()
        .detach_restore(&request, "local_ui")
        .unwrap();
    coordinator.drain().unwrap();
    coordinator.prepare_safety().unwrap();
    coordinator.prepare_candidate().unwrap();
    (root, runtime, request, coordinator)
}

fn completion_fixture(
    new: bool,
) -> (
    TestStoreRoot,
    Arc<BusinessRuntime>,
    RestoreBackupV1Request,
    RestoreCoordinator,
) {
    let (root, runtime, request, mut coordinator) = journal_fixture();
    coordinator.prepare_switch_ready().unwrap();
    if new {
        assert_eq!(coordinator.switch_once().unwrap(), SwitchProgress::Switched);
    } else {
        assert!(coordinator
            .switch_once_with_probe(&mut |point| if point == "switching_directory_fsynced" {
                Err(storage("synthetic before switch"))
            } else {
                Ok(())
            })
            .is_err());
    }
    (root, runtime, request, coordinator)
}

#[test]
fn release_3c1_held_ex_reentry_failure_is_retryable_for_both_runtime_kinds() {
    let (root, gui, request) = fixture();
    let path = root.path().to_path_buf();
    let mcp = BusinessRuntime::start_lazy(path.clone(), "mcp", move || {
        StoreBootstrap::open_d2_at_root(&path)
    })
    .unwrap();
    drop(mcp.service().unwrap());
    let mut coordinator = gui
        .service()
        .unwrap()
        .detach_restore(&request, "local_ui")
        .unwrap();
    coordinator.drain().unwrap();
    coordinator.prepare_safety().unwrap();
    coordinator.prepare_candidate().unwrap();
    coordinator.prepare_switch_ready().unwrap();
    coordinator.switch_once().unwrap();
    assert!(coordinator
        .finish_restore_with_probe(&mut |point| {
            if point == "before_completion_unlock" {
                Err(storage("synthetic held EX"))
            } else {
                Ok(())
            }
        })
        .is_err());
    assert!(release::released(root.path(), &db(root.path()), &request.operation_id).unwrap());
    assert!(gui.service().is_err());
    assert!(mcp.service().is_err());
    assert_eq!(coordinator.finish_restore().unwrap(), "committed");
    assert!(
        gui.service().is_ok(),
        "GUI stayed stuck after SH EWOULDBLOCK"
    );
    assert!(
        mcp.service().is_ok(),
        "MCP stayed stuck after SH EWOULDBLOCK"
    );
    gui.shutdown().unwrap();
    mcp.shutdown().unwrap();
}

#[test]
fn release_3c1_local_guard_until_close_then_historical_retry_ignores_live() {
    use crate::data::{domain::OperationContext, ideas::IdeaPayload};
    let (root, runtime, request, mut coordinator) = completion_fixture(true);
    assert!(coordinator
        .finish_restore_with_probe(&mut |point| {
            if point == "after_completion_unlock" {
                Err(storage("synthetic unlock success before close"))
            } else {
                Ok(())
            }
        })
        .is_err());
    let marker = fs::read(
        root.path()
            .join("protection")
            .join(format!(".restore-release-{}.json", request.operation_id)),
    )
    .unwrap();
    assert!(runtime.service().is_err());
    assert_eq!(coordinator.finish_restore().unwrap(), "committed");
    let mut service = runtime.service().unwrap();
    let generation = service.store_generation().unwrap();
    service
        .create_idea(
            &OperationContext {
                operation_id: Uuid::new_v4().to_string(),
                store_generation: generation,
            },
            &Uuid::new_v4().to_string(),
            &IdeaPayload {
                title: "new normal write after unlock".into(),
                notes: String::new(),
                tags: vec![],
            },
        )
        .unwrap();
    drop(service);
    assert_eq!(
        coordinator.finish_restore().unwrap(),
        "committed",
        "retry must only close original FD"
    );
    let counts = runtime.test_acquisition_counts();
    let rows = participant_rows(root.path());
    runtime
        .test_old_drain_callback(1, &request.operation_id)
        .unwrap();
    assert_eq!(runtime.test_acquisition_counts(), counts);
    assert_eq!(participant_rows(root.path()), rows);
    drop(runtime.service().unwrap());
    assert_eq!(
        fs::read(
            root.path()
                .join("protection")
                .join(format!(".restore-release-{}.json", request.operation_id))
        )
        .unwrap(),
        marker
    );
    runtime.shutdown().unwrap();
}

fn participant_rows(root: &Path) -> Vec<(String, String, Option<String>)> {
    let connection = db(root);
    let mut q = connection
        .prepare(
            "SELECT instance_id,state,closed_at FROM business_participants ORDER BY instance_id",
        )
        .unwrap();
    q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

#[test]
fn release_3c1_real_terminal_exit_wins_before_any_new_resource() {
    for rollback in [false, true] {
        let (root, runtime, _request, mut coordinator) = completion_fixture(true);
        if rollback {
            fs::write(
                root.path().join("data/workbench.sqlite3"),
                b"synthetic damaged new live",
            )
            .unwrap();
            coordinator.rollback_restore().unwrap();
        } else {
            coordinator.finish_restore().unwrap();
        }
        let barrier = runtime.test_install_reopen_barrier();
        let counts = runtime.test_acquisition_counts();
        let reopening = Arc::clone(&runtime);
        let worker = std::thread::spawn(move || reopening.service().map(|_| ()));
        barrier.wait_until_entered();
        let exiting = Arc::clone(&runtime);
        let exit = std::thread::spawn(move || exiting.shutdown());
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !runtime.is_shutting_down() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        barrier.resume();
        assert_eq!(
            worker.join().unwrap().unwrap_err().code,
            ErrorCode::RestoreBusy
        );
        exit.join().unwrap().unwrap();
        assert_eq!(runtime.test_acquisition_counts(), counts);
        assert_eq!(
            runtime.test_resource_state(),
            (false, false, false, false, 0, true)
        );
        assert!(participant_rows(root.path())
            .iter()
            .all(|r| r.1 == "closed"));
    }
}

#[test]
fn release_3c1_unknown_close_and_drop_keep_local_admission_closed() {
    for point in [
        "completion_unlock_call",
        "completion_unlock_returned",
        "after_completion_unlock",
        "after_completion_close",
    ] {
        let (root, runtime, request, mut coordinator) = completion_fixture(true);
        assert!(coordinator
            .finish_restore_with_probe(&mut |p| if p == point {
                Err(storage("synthetic local release failure"))
            } else {
                Ok(())
            })
            .is_err());
        assert!(runtime.service().is_err());
        let path = root.path().to_path_buf();
        assert!(BusinessRuntime::start_lazy(path.clone(), "mcp", move || {
            StoreBootstrap::open_d2_at_root(&path)
        })
        .is_err());
        assert!(release::released(root.path(), &db(root.path()), &request.operation_id).unwrap());
        drop(coordinator);
        drop(runtime.service().unwrap());
        runtime.shutdown().unwrap();
    }
}

#[test]
fn release_3c1_closed_legacy_normalization_is_narrow_and_read_only() {
    for rollback in [false, true] {
        let (root, runtime, request, mut coordinator) = completion_fixture(true);
        if rollback {
            fs::write(
                root.path().join("data/workbench.sqlite3"),
                b"synthetic damaged new live",
            )
            .unwrap();
            coordinator.rollback_restore().unwrap();
        } else {
            coordinator.finish_restore().unwrap();
        }
        let expected = if rollback {
            "explicit_failed"
        } else {
            "committed"
        };
        let original = release::read(root.path(), &request.operation_id).unwrap();
        let path = root
            .path()
            .join("protection")
            .join(format!(".restore-release-{}.json", request.operation_id));
        let mut legacy = original.clone();
        legacy.version = 1;
        legacy.initial_journal = None;
        fs::write(&path, serde_json::to_vec(&legacy).unwrap()).unwrap();
        let bytes = fs::read(&path).unwrap();
        assert_eq!(coordinator.finish_restore().unwrap(), expected);
        assert_eq!(fs::read(&path).unwrap(), bytes);
        coordinator.released_binding =
            Some(release::read(root.path(), &request.operation_id).unwrap());
        fs::write(&path, serde_json::to_vec(&original).unwrap()).unwrap();
        assert_eq!(coordinator.finish_restore().unwrap(), expected);
        coordinator.released_binding = Some(original.clone());
        for invalid in [
            "v3",
            "initial",
            "pending",
            "outcome",
            "generation",
            "payload",
        ] {
            let mut value = serde_json::to_value(&original).unwrap();
            match invalid {
                "v3" => value["version"] = json!(3),
                "initial" => value["initialJournal"] = Value::Null,
                "pending" => value["state"] = json!("pending"),
                "outcome" => value["outcome"] = json!("different"),
                "generation" => value["generation"] = json!(Uuid::new_v4().to_string()),
                _ => value["payloadDigest"] = json!("0".repeat(64)),
            }
            fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
            assert!(coordinator.finish_restore().is_err(), "accepted {invalid}");
        }
        // Same-v2 failure permits either initial state structurally,
        // but a cached owner must never rebind from one to the other.
        if rollback {
            let mut changed = original.clone();
            changed.initial_journal.as_mut().unwrap().state = journal::State::SwitchReady;
            fs::write(&path, serde_json::to_vec(&changed).unwrap()).unwrap();
            assert!(release::read(root.path(), &request.operation_id).is_ok());
            assert!(coordinator.finish_restore().is_err());
        }
        fs::write(&path, serde_json::to_vec(&original).unwrap()).unwrap();
        fs::write(
            path.with_file_name(format!(
                ".restore-release-{}.json.next",
                request.operation_id
            )),
            b"partial",
        )
        .unwrap();
        assert!(coordinator.finish_restore().is_err());
        // The runtime already drained; no attempt is made to admit past .next.
        runtime.shutdown().unwrap();
    }
    for point in ["completion_unlock_returned", "after_completion_unlock"] {
        let (root, runtime, request, mut coordinator) = completion_fixture(true);
        assert!(coordinator
            .finish_restore_with_probe(&mut |p| if p == point {
                Err(storage("synthetic before close"))
            } else {
                Ok(())
            })
            .is_err());
        let mut legacy = release::read(root.path(), &request.operation_id).unwrap();
        legacy.version = 1;
        legacy.initial_journal = None;
        fs::write(
            root.path()
                .join("protection")
                .join(format!(".restore-release-{}.json", request.operation_id)),
            serde_json::to_vec(&legacy).unwrap(),
        )
        .unwrap();
        assert!(coordinator.finish_restore().is_err());
        assert!(runtime.service().is_err());
        drop(coordinator);
        runtime.shutdown().unwrap();
    }
}

fn assert_completion_admitted(root: &Path) {
    assert!(active_maintenance_operation(root).unwrap().is_none());
    let path = root.to_path_buf();
    let runtime = BusinessRuntime::start_lazy(path.clone(), "mcp", move || {
        StoreBootstrap::open_d2_at_root(&path)
    })
    .unwrap();
    assert!(runtime.service().is_ok());
    runtime.shutdown().unwrap();
}

#[test]
fn completion_3b1_old_new_terminal_exact_once_and_admission() {
    for new in [false, true] {
        let (root, runtime, request, mut coordinator) = completion_fixture(new);
        let live = fs::read(root.path().join("data/workbench.sqlite3")).unwrap();
        let expected = if new { "committed" } else { "explicit_failed" };
        assert_eq!(coordinator.finish_restore().unwrap(), expected);
        assert_eq!(coordinator.finish_restore().unwrap(), expected);
        assert_eq!(
            db(root.path())
                .query_row(
                    "SELECT count(*) FROM protection_audit WHERE operation_id=?1",
                    [&request.operation_id],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
            1
        );
        assert_eq!(
            release::read(root.path(), &request.operation_id)
                .unwrap()
                .state,
            release::State::Released
        );
        assert_eq!(
            fs::read(root.path().join("data/workbench.sqlite3")).unwrap(),
            live
        );
        assert_completion_admitted(root.path());
        drop(coordinator);
        runtime.shutdown().unwrap();
    }
}

#[test]
fn completion_3b1_visible_commit_and_terminal_session_busy_never_admit() {
    for new in [false, true] {
        for barrier in ["before_terminal_commit", "before_terminal_session_commit"] {
            let (root, runtime, request, mut coordinator) = completion_fixture(new);
            let mut reader = None;
            let result = coordinator.finish_restore_with_probe(&mut |point| {
                if point == barrier {
                    let connection = db(root.path());
                    connection
                        .execute_batch("BEGIN; SELECT state FROM restore_attempts;")
                        .unwrap();
                    reader = Some(connection);
                }
                Ok(())
            });
            assert!(result.is_err(), "{new} {barrier}");
            assert_eq!(
                release::read(root.path(), &request.operation_id)
                    .unwrap()
                    .state,
                release::State::Pending
            );
            assert_journal_startup_blocked(root.path());
            drop(reader);
            drop(coordinator);
            expire(root.path(), &request.operation_id);
            assert!(RestoreCoordinator::take_over(root.path(), &request.operation_id).is_err());
            let mut recovered =
                RestoreCoordinator::take_over_terminal(root.path(), &request.operation_id).unwrap();
            recovered.finish_restore().unwrap();
            assert_completion_admitted(root.path());
            assert_eq!(
                db(root.path())
                    .query_row(
                        "SELECT count(*) FROM protection_audit WHERE operation_id=?1",
                        [&request.operation_id],
                        |r| r.get::<_, i64>(0)
                    )
                    .unwrap(),
                1
            );
            drop(recovered);
            runtime.shutdown().unwrap();
        }
    }
}

#[test]
fn completion_3b1_fifo_partial_links_orphan_and_oversize_bound_admission() {
    for case in [
        "fifo",
        "symlink",
        "hardlink",
        "partial",
        "oversize",
        "orphan_next",
        "conflict",
    ] {
        let (root, runtime, request, mut coordinator) = completion_fixture(true);
        coordinator.finish_restore().unwrap();
        drop(coordinator);
        runtime.shutdown().unwrap();
        let path = root
            .path()
            .join("protection")
            .join(format!(".restore-release-{}.json", request.operation_id));
        let retained = root.path().join("protection/retained-release");
        match case {
            "fifo" => {
                fs::rename(&path, &retained).unwrap();
                let name = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
                assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
            }
            "symlink" => {
                fs::rename(&path, &retained).unwrap();
                std::os::unix::fs::symlink(&retained, &path).unwrap();
            }
            "hardlink" => fs::hard_link(&path, &retained).unwrap(),
            "partial" => fs::write(&path, b"{").unwrap(),
            "oversize" => fs::write(&path, vec![b' '; 17000]).unwrap(),
            "orphan_next" => fs::write(
                root.path()
                    .join("protection")
                    .join(format!(".restore-release-{}.json.next", Uuid::new_v4())),
                b"unbound",
            )
            .unwrap(),
            _ => {
                let mut marker = release::read(root.path(), &request.operation_id).unwrap();
                marker.payload_digest = "0".repeat(64);
                fs::write(&path, serde_json::to_vec(&marker).unwrap()).unwrap();
            }
        }
        let started = std::time::Instant::now();
        assert_journal_startup_blocked(root.path());
        assert!(started.elapsed() < Duration::from_secs(2), "{case}");
        // A rejected shell must not retain SH and block arbitration.
        assert!(acquire_exclusive_gate(root.path()).is_ok());
    }
}

#[test]
fn completion_3b1_invalid_new_live_and_unknown_journal_never_commit() {
    for case in ["live", "journal_next"] {
        let (root, runtime, request, mut coordinator) = completion_fixture(true);
        if case == "live" {
            fs::write(
                root.path().join("data/workbench.sqlite3"),
                b"synthetic corrupted live",
            )
            .unwrap();
        } else {
            fs::write(
                root.path()
                    .join("data")
                    .join(format!("{}.next", journal::basename(&request.operation_id))),
                b"unknown",
            )
            .unwrap();
        }
        assert!(coordinator.finish_restore().is_err());
        assert_eq!(
            db(root.path())
                .query_row(
                    "SELECT outcome FROM protection_operations WHERE operation_id=?1",
                    [&request.operation_id],
                    |r| r.get::<_, String>(0)
                )
                .unwrap(),
            "prepared"
        );
        assert_journal_startup_blocked(root.path());
        drop(coordinator);
        runtime.shutdown().unwrap();
    }
}

const COMPLETION_CRASH_POINTS: &[&str] = &[
    "pending:release_temporary_created",
    "pending:release_written",
    "pending:release_file_fsynced",
    "pending:release_published",
    "pending:release_directory_fsynced",
    "terminal_committed",
    "terminal_checkpointed",
    "terminal_main_fsynced",
    "terminal_directory_fsynced",
    "terminal_session_committed",
    "terminal_session_checkpointed",
    "terminal_session_main_fsynced",
    "terminal_session_directory_fsynced",
    "released:release_temporary_created",
    "released:release_written",
    "released:release_file_fsynced",
    "released:release_published",
    "released:release_directory_fsynced",
];

const BR21_TAIL_POINTS: &[&str] = &[
    "before_reopen_commit",
    "reopen_committed",
    "reopen_directory_fsynced",
    "before_completion_unlock",
    "completion_unlock_call",
    "completion_unlock_returned",
    "after_completion_unlock",
    "after_completion_close",
];

fn save_child_output(root: &Path, label: &str, output: &std::process::Output) {
    fs::write(root.join(format!("{label}.stdout")), &output.stdout).unwrap();
    fs::write(root.join(format!("{label}.stderr")), &output.stderr).unwrap();
}

fn wait_crash_owner(mut child: std::process::Child) -> std::process::Output {
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while child.try_wait().unwrap().is_none() {
        if std::time::Instant::now() >= deadline {
            // Exact child created by this fixture only. Caller saves
            // both streams before asserting the expected crash code.
            child.kill().unwrap();
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    child.wait_with_output().unwrap()
}

#[test]
fn br21_tail_real_owner_exit_dual_contenders_and_new_mcp_gate() {
    for barrier in BR21_TAIL_POINTS {
        let (root, runtime, request, coordinator) = completion_fixture(true);
        let root = std::mem::ManuallyDrop::new(root);
        eprintln!(
            "BR21 retained-on-failure root={} tail={barrier}",
            root.path().display()
        );
        let live = fs::read(root.path().join("data/workbench.sqlite3")).unwrap();
        drop(coordinator);
        expire(root.path(), &request.operation_id);
        let crashed = wait_crash_owner(
            switch_process(root.path(), "completion_crash")
                .env("JISI_COMPLETION_POINT", barrier)
                .spawn()
                .unwrap(),
        );
        save_child_output(root.path(), "owner", &crashed);
        assert_eq!(
            crashed.status.code(),
            Some(86),
            "owner must exit at exact tail barrier"
        );
        let released =
            release::released(root.path(), &db(root.path()), &request.operation_id).unwrap();
        let epoch = read_fence(&db(root.path()), &request.operation_id)
            .unwrap()
            .0
            .epoch;
        let terminal_before = close_history_evidence(root.path(), &request.operation_id);
        let release_before = fs::read(
            root.path()
                .join("protection")
                .join(format!(".restore-release-{}.json", request.operation_id)),
        )
        .unwrap();
        let a = switch_process(root.path(), "completion_contender")
            .spawn()
            .unwrap();
        let b = switch_process(root.path(), "completion_contender")
            .spawn()
            .unwrap();
        for pid in [a.id(), b.id()] {
            wait_switch_file(&root.path().join(format!("completion-ready-{pid}")));
        }
        fs::write(root.path().join("completion-go"), b"go").unwrap();
        for pid in [a.id(), b.id()] {
            wait_switch_file(&root.path().join(format!("completion-result-ready-{pid}")));
        }
        let winners = [a.id(), b.id()]
            .iter()
            .filter(|pid| {
                fs::read(root.path().join(format!("completion-result-{pid}"))).unwrap() == b"winner"
            })
            .count();
        assert_eq!(
            winners,
            usize::from(!released),
            "released terminal has observers only; pending has one fenced publisher"
        );
        let probe = switch_process(
            root.path(),
            if released {
                "br21_mcp_admitted"
            } else {
                "probe_blocked"
            },
        )
        .output()
        .unwrap();
        save_child_output(root.path(), "mcp-during", &probe);
        assert!(
            probe.status.success(),
            "new MCP admission must match durable release plus OS SH"
        );
        fs::write(root.path().join("completion-release"), b"go").unwrap();
        for (index, child) in [a, b].into_iter().enumerate() {
            let output = child.wait_with_output().unwrap();
            save_child_output(root.path(), &format!("contender-{index}"), &output);
            assert!(output.status.success(), "tail contender failed");
        }
        assert_eq!(
            read_fence(&db(root.path()), &request.operation_id)
                .unwrap()
                .0
                .epoch,
            epoch + i64::from(!released)
        );
        if released {
            assert!(
                terminal_before == close_history_evidence(root.path(), &request.operation_id),
                "released observers never rewrite terminal authority"
            );
            assert!(
                release_before
                    == fs::read(
                        root.path()
                            .join("protection")
                            .join(format!(".restore-release-{}.json", request.operation_id))
                    )
                    .unwrap(),
                "released observers never rewrite journal release marker bytes"
            );
        }
        let probe = switch_process(root.path(), "br21_mcp_admitted")
            .output()
            .unwrap();
        save_child_output(root.path(), "mcp-final", &probe);
        assert!(probe.status.success());
        let c = db(root.path());
        let counts:(i64,i64)=c.query_row("SELECT (SELECT count(*) FROM protection_audit WHERE operation_id=?1),(SELECT count(*) FROM maintenance_sessions WHERE operation_id=?1 AND state='committed')",[&request.operation_id],|r|Ok((r.get(0)?,r.get(1)?))).unwrap();
        assert_eq!(counts, (1, 1));
        assert_eq!(
            fs::read(root.path().join("data/workbench.sqlite3")).unwrap(),
            live,
            "publication never replaces live again"
        );
        drop(c);
        runtime.shutdown().unwrap();
        drop(runtime);
        drop(std::mem::ManuallyDrop::into_inner(root));
    }
}

#[test]
fn br21_prefix_real_owner_exit_ack_sh_ex_and_dual_contenders() {
    for barrier in [
        "requested",
        "detached",
        "ack_before_sh",
        "sh_closed",
        "exclusive",
    ] {
        let (root, runtime, request) = fixture();
        let root = std::mem::ManuallyDrop::new(root);
        runtime.shutdown().unwrap();
        eprintln!(
            "BR21 retained-on-failure root={} prefix={barrier}",
            root.path().display()
        );
        let live = fs::read(root.path().join("data/workbench.sqlite3")).unwrap();
        let owner = wait_crash_owner(
            switch_process(root.path(), "br21_prefix_owner")
                .env("JISI_BR21_POINT", barrier)
                .env(
                    "JISI_BR21_REQUEST",
                    serde_json::to_string(&request).unwrap(),
                )
                .spawn()
                .unwrap(),
        );
        save_child_output(root.path(), "owner", &owner);
        assert_eq!(owner.status.code(), Some(86));
        let facts: Value =
            serde_json::from_slice(&fs::read(root.path().join("prefix-facts.json")).unwrap())
                .unwrap();
        assert_eq!(facts["inflightBefore"], 1);
        assert_eq!(
            facts["inflightAfter"],
            if barrier == "requested" { 1 } else { 0 }
        );
        assert_eq!(facts["leaderParticipantCount"], 0);
        let death_acks_before:i64=db(root.path()).query_row("SELECT count(*) FROM maintenance_participant_acks WHERE operation_id=?1 AND state='crashed_closed'",[&request.operation_id],|r|r.get(0)).unwrap();
        assert_eq!(
            death_acks_before, 0,
            "OS death alone never writes a crash ACK before contender EX"
        );
        let epoch = read_fence(&db(root.path()), &request.operation_id)
            .unwrap()
            .0
            .epoch;
        let a = switch_process(root.path(), "br21_prefix_contender")
            .spawn()
            .unwrap();
        let b = switch_process(root.path(), "br21_prefix_contender")
            .spawn()
            .unwrap();
        for pid in [a.id(), b.id()] {
            wait_switch_file(&root.path().join(format!("prefix-ready-{pid}")));
        }
        fs::write(root.path().join("prefix-go"), b"go").unwrap();
        for pid in [a.id(), b.id()] {
            wait_switch_file(&root.path().join(format!("prefix-result-{pid}")));
        }
        assert_eq!(
            [a.id(), b.id()]
                .iter()
                .filter(
                    |pid| fs::read(root.path().join(format!("prefix-result-{pid}"))).unwrap()
                        == b"winner"
                )
                .count(),
            1
        );
        let probe = switch_process(root.path(), "probe_blocked")
            .output()
            .unwrap();
        save_child_output(root.path(), "mcp-during", &probe);
        assert!(probe.status.success());
        let c = db(root.path());
        let state = read_fence(&c, &request.operation_id).unwrap();
        assert_eq!(state.0.epoch, epoch + 1);
        assert_eq!(state.1, "exclusive");
        let remaining:i64=c.query_row("SELECT count(*) FROM maintenance_participant_acks WHERE operation_id=?1 AND (state NOT IN('closed','crashed_closed') OR inflight_count<>0)",[&request.operation_id],|r|r.get(0)).unwrap();
        assert_eq!(remaining, 0);
        let death_acks_after:i64=c.query_row("SELECT count(*) FROM maintenance_participant_acks WHERE operation_id=?1 AND state='crashed_closed'",[&request.operation_id],|r|r.get(0)).unwrap();
        assert_eq!(
            death_acks_after,
            i64::from(matches!(barrier, "requested" | "detached")),
            "only unacknowledged genuinely dead participant becomes crashed_closed under winner EX"
        );
        assert!(
            acquire_exclusive_gate(root.path()).is_err(),
            "winner retains independent EX"
        );
        fs::write(root.path().join("prefix-release"), b"go").unwrap();
        for (index, child) in [a, b].into_iter().enumerate() {
            let output = child.wait_with_output().unwrap();
            save_child_output(root.path(), &format!("contender-{index}"), &output);
            assert!(output.status.success());
        }
        assert_eq!(
            fs::read(root.path().join("data/workbench.sqlite3")).unwrap(),
            live
        );
        let effects:(i64,i64)=c.query_row("SELECT (SELECT count(*) FROM protection_audit WHERE operation_id=?1),(SELECT count(*) FROM backup_artifacts WHERE purpose_operation_id=?1)",[&request.operation_id],|r|Ok((r.get(0)?,r.get(1)?))).unwrap();
        assert_eq!(effects, (0, 0));
        drop(c);
        drop(runtime);
        drop(std::mem::ManuallyDrop::into_inner(root));
    }
}

#[test]
fn completion_3b1_real_crashes_dual_contenders_and_mcp_admission() {
    for new in [false, true] {
        for barrier in COMPLETION_CRASH_POINTS {
            let (root, runtime, request, coordinator) = completion_fixture(new);
            let live = fs::read(root.path().join("data/workbench.sqlite3")).unwrap();
            drop(coordinator);
            expire(root.path(), &request.operation_id);
            let crashed = switch_process(root.path(), "completion_crash")
                .env("JISI_COMPLETION_POINT", barrier)
                .output()
                .unwrap();
            assert_eq!(
                crashed.status.code(),
                Some(86),
                "{new} {barrier}: {} {}",
                String::from_utf8_lossy(&crashed.stdout),
                String::from_utf8_lossy(&crashed.stderr)
            );
            let already_released =
                release::released(root.path(), &db(root.path()), &request.operation_id).unwrap();
            if already_released {
                // Rename-visible released is safe on restart because
                // all bound terminal prerequisites preceded publication.
                assert_completion_admitted(root.path());
            } else {
                let probe = switch_process(root.path(), "journal_probe_startup")
                    .output()
                    .unwrap();
                assert!(
                    probe.status.success(),
                    "{new} {barrier}: {}",
                    String::from_utf8_lossy(&probe.stderr)
                );
            }
            let receipt: Option<String> = db(root.path())
                .query_row(
                    "SELECT result_canonical FROM protection_operations WHERE operation_id=?1",
                    [&request.operation_id],
                    |r| r.get(0),
                )
                .unwrap();
            let epoch = read_fence(&db(root.path()), &request.operation_id)
                .unwrap()
                .0
                .epoch;
            if !already_released {
                let a = switch_process(root.path(), "completion_contender")
                    .spawn()
                    .unwrap();
                let b = switch_process(root.path(), "completion_contender")
                    .spawn()
                    .unwrap();
                for pid in [a.id(), b.id()] {
                    wait_switch_file(&root.path().join(format!("completion-ready-{pid}")));
                }
                fs::write(root.path().join("completion-go"), b"go").unwrap();
                for pid in [a.id(), b.id()] {
                    wait_switch_file(&root.path().join(format!("completion-result-ready-{pid}")));
                }
                let results = [a.id(), b.id()].map(|pid| {
                    fs::read_to_string(root.path().join(format!("completion-result-{pid}")))
                        .unwrap()
                });
                assert_eq!(
                    results.iter().filter(|r| r.as_str() == "winner").count(),
                    1,
                    "{new} {barrier}: {results:?}"
                );
                assert_eq!(results.iter().filter(|r| r.as_str() == "loser").count(), 1);
                fs::write(root.path().join("completion-release"), b"go").unwrap();
                for child in [a, b] {
                    let output = child.wait_with_output().unwrap();
                    assert!(
                        output.status.success(),
                        "{new} {barrier}: {}",
                        String::from_utf8_lossy(&output.stderr)
                    );
                }
                assert_eq!(
                    read_fence(&db(root.path()), &request.operation_id)
                        .unwrap()
                        .0
                        .epoch,
                    epoch + 1
                );
            }
            assert_completion_admitted(root.path());
            assert_eq!(
                fs::read(root.path().join("data/workbench.sqlite3")).unwrap(),
                live
            );
            assert_eq!(
                db(root.path())
                    .query_row(
                        "SELECT count(*) FROM protection_audit WHERE operation_id=?1",
                        [&request.operation_id],
                        |r| r.get::<_, i64>(0)
                    )
                    .unwrap(),
                1
            );
            if let Some(receipt) = receipt {
                assert_eq!(db(root.path()).query_row("SELECT result_canonical FROM protection_operations WHERE operation_id=?1",[&request.operation_id],|r|r.get::<_,String>(0)).unwrap(),receipt);
            }
            runtime.shutdown().unwrap();
        }
    }
}

#[test]
fn completion_3b1_real_expiry_after_terminal_commit_retains_ex_and_pending() {
    let (root, runtime, request, mut coordinator) = completion_fixture(true);
    let mut expired = false;
    assert!(coordinator
        .finish_restore_with_probe(&mut |point| {
            assert!(!expired, "I/O continued after expired terminal: {point}");
            if point == "terminal_committed" {
                std::thread::sleep(Duration::from_millis(3100));
                expired = true;
            }
            Ok(())
        })
        .is_err());
    assert!(expired);
    assert!(coordinator.exclusive.is_some());
    assert!(acquire_exclusive_gate(root.path()).is_err());
    assert_journal_startup_blocked(root.path());
    assert_eq!(
        release::read(root.path(), &request.operation_id)
            .unwrap()
            .state,
        release::State::Pending
    );
    drop(coordinator);
    let mut recovered =
        RestoreCoordinator::take_over_terminal(root.path(), &request.operation_id).unwrap();
    recovered.finish_restore().unwrap();
    assert_completion_admitted(root.path());
    runtime.shutdown().unwrap();
}

#[test]
fn completion_3b1_historical_release_allows_business_writes_and_second_restore() {
    use crate::data::{domain::OperationContext, ideas::IdeaPayload};
    let (root, runtime, request, mut coordinator) = completion_fixture(true);
    coordinator.finish_restore().unwrap();
    let marker_path = root
        .path()
        .join("protection")
        .join(format!(".restore-release-{}.json", request.operation_id));
    let historical = fs::read(&marker_path).unwrap();
    drop(coordinator);
    let mut service = runtime.service().unwrap();
    let generation = service.store_generation().unwrap();
    service
        .create_idea(
            &OperationContext {
                operation_id: Uuid::new_v4().to_string(),
                store_generation: generation.clone(),
            },
            &Uuid::new_v4().to_string(),
            &IdeaPayload {
                title: "after restore".into(),
                notes: String::new(),
                tags: vec![],
            },
        )
        .unwrap();
    drop(service);
    assert!(active_maintenance_operation(root.path()).unwrap().is_none());
    let service = runtime.service().unwrap();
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
    let second = RestoreBackupV1Request {
        schema_version: 1,
        operation_id: Uuid::new_v4().to_string(),
        backup_id: backup.backup_id,
        artifact_digest: backup.artifact_digest.unwrap(),
        store_generation: generation,
        preview_token: preview.preview_token,
    };
    let mut coordinator = service.detach_restore(&second, "local_ui").unwrap();
    assert_eq!(coordinator.drain().unwrap(), DrainProgress::Exclusive);
    coordinator.prepare_safety().unwrap();
    coordinator.prepare_candidate().unwrap();
    coordinator.prepare_switch_ready().unwrap();
    coordinator.switch_once().unwrap();
    coordinator.finish_restore().unwrap();
    assert_eq!(fs::read(&marker_path).unwrap(), historical);
    assert!(release::released(root.path(), &db(root.path()), &request.operation_id).unwrap());
    assert!(release::released(root.path(), &db(root.path()), &second.operation_id).unwrap());
    assert_completion_admitted(root.path());
    assert_ne!(
        runtime.service().unwrap().store_generation().unwrap(),
        second.store_generation
    );
    runtime.shutdown().unwrap();
}

#[test]
fn completion_3b1_wrong_fence_or_missing_ex_cannot_start_publication() {
    for missing_ex in [false, true] {
        let (root, runtime, request, mut coordinator) = completion_fixture(true);
        if missing_ex {
            coordinator.exclusive.take();
        } else {
            coordinator.fence.token = Uuid::new_v4().to_string();
        }
        let live = fs::read(root.path().join("data/workbench.sqlite3")).unwrap();
        assert!(coordinator.finish_restore().is_err());
        assert!(!root
            .path()
            .join("protection")
            .join(format!(".restore-release-{}.json", request.operation_id))
            .exists());
        assert_eq!(
            fs::read(root.path().join("data/workbench.sqlite3")).unwrap(),
            live
        );
        assert_eq!(
            db(root.path())
                .query_row(
                    "SELECT outcome FROM protection_operations WHERE operation_id=?1",
                    [&request.operation_id],
                    |r| r.get::<_, String>(0)
                )
                .unwrap(),
            "prepared"
        );
        assert_journal_startup_blocked(root.path());
        drop(coordinator);
        runtime.shutdown().unwrap();
    }
}

#[test]
fn completion_3b1_orphan_terminal_marker_never_initializes_protection() {
    let (root, runtime, request, mut coordinator) = completion_fixture(true);
    assert!(coordinator
        .finish_restore_with_probe(&mut |point| {
            if point == "terminal_committed" {
                Err(storage("synthetic terminal interruption"))
            } else {
                Ok(())
            }
        })
        .is_err());
    let marker = release::read(root.path(), &request.operation_id).unwrap();
    let orphan = TestStoreRoot::new();
    fs::create_dir_all(orphan.path().join("protection")).unwrap();
    fs::write(
        orphan
            .path()
            .join("protection")
            .join(format!(".restore-release-{}.json", request.operation_id)),
        serde_json::to_vec(&marker).unwrap(),
    )
    .unwrap();
    assert!(RestoreCoordinator::take_over_terminal(orphan.path(), &request.operation_id).is_err());
    assert!(!orphan.path().join("protection/protection.sqlite3").exists());
    assert!(!orphan.path().join("protection/backups").exists());
    assert_journal_startup_blocked(orphan.path());
    drop(coordinator);
    runtime.shutdown().unwrap();
}

#[test]
fn completion_3b1_neutral_pending_does_not_choose_or_rebind_outcome() {
    for new in [false, true] {
        let (root, runtime, request, mut coordinator) = completion_fixture(new);
        assert!(coordinator
            .finish_restore_with_probe(&mut |point| {
                if point == "release_verified" {
                    Err(storage("synthetic after neutral publication"))
                } else {
                    Ok(())
                }
            })
            .is_err());
        let pending = release::read(root.path(), &request.operation_id).unwrap();
        assert_eq!(pending.version, 2);
        let encoded = serde_json::to_value(&pending).unwrap();
        for field in ["outcome", "errorCode", "generation", "digest"] {
            assert!(encoded.get(field).is_none(), "pending preselected {field}");
        }
        let mut rolled_back = pending.journal.clone();
        rolled_back.state = journal::State::RolledBack;
        assert!(pending.select_terminal(rolled_back, false).is_ok());
        let mut switched = pending.journal.clone();
        switched.state = journal::State::Switched;
        assert_eq!(pending.select_terminal(switched, true).is_ok(), new);
        let mut changed = pending.clone();
        changed.journal.candidate_digest = "0".repeat(64);
        assert!(release::publish(root.path(), &changed, &mut |_| Ok(())).is_err());
        coordinator.finish_restore().unwrap();
        let released = release::read(root.path(), &request.operation_id).unwrap();
        assert_eq!(released.pending_binding().unwrap(), pending);
        runtime.shutdown().unwrap();
    }
}

#[test]
fn completion_3b1_legacy_released_read_only_and_legacy_pending_fail_closed() {
    for pending_state in [false, true] {
        let (root, runtime, request, mut coordinator) = completion_fixture(true);
        coordinator.finish_restore().unwrap();
        let mut legacy = release::read(root.path(), &request.operation_id).unwrap();
        legacy.version = 1;
        legacy.initial_journal = None;
        if pending_state {
            legacy.state = release::State::Pending;
        }
        let path = root
            .path()
            .join("protection")
            .join(format!(".restore-release-{}.json", request.operation_id));
        let bytes = serde_json::to_vec(&legacy).unwrap();
        fs::write(&path, &bytes).unwrap();
        if pending_state {
            assert_journal_startup_blocked(root.path());
            assert!(
                RestoreCoordinator::take_over_terminal(root.path(), &request.operation_id).is_err()
            );
            assert!(coordinator.finish_restore().is_err());
        } else {
            assert_completion_admitted(root.path());
            assert_eq!(coordinator.finish_restore().unwrap(), "committed");
        }
        assert_eq!(fs::read(&path).unwrap(), bytes);
        runtime.shutdown().unwrap();
    }
}

#[test]
fn rollback_3b2_bad_live_restores_old_logical_identity_and_one_failure_receipt() {
    for state in ["switch_ready", "switched", "reopen_verified"] {
        let (root, runtime, request, mut coordinator) = completion_fixture(true);
        if state == "reopen_verified" {
            assert!(coordinator
                .finish_restore_with_probe(&mut |point| if point == "reopen_directory_fsynced" {
                    Err(storage("synthetic after reopen"))
                } else {
                    Ok(())
                })
                .is_err());
        } else if state == "switch_ready" {
            db(root.path())
                .execute(
                    "UPDATE restore_attempts SET state='switch_ready' WHERE operation_id=?1",
                    [&request.operation_id],
                )
                .unwrap();
        }
        fs::write(
            root.path().join("data/workbench.sqlite3"),
            b"synthetic damaged new live",
        )
        .unwrap();
        assert_eq!(
            coordinator.reconcile_switch().unwrap(),
            SwitchProgress::RollbackEligible
        );
        assert_eq!(
            read_fence(&db(root.path()), &request.operation_id)
                .unwrap()
                .1,
            "switching"
        );
        let mut replacements = 0;
        assert_eq!(
            coordinator
                .rollback_restore_with_probe(&mut |point| {
                    if point == "before_live_rename" {
                        replacements += 1;
                    }
                    Ok(())
                })
                .unwrap(),
            "explicit_failed"
        );
        assert_eq!(replacements, 1);
        assert_eq!(coordinator.rollback_restore().unwrap(), "explicit_failed");
        assert_eq!(
            runtime.service().unwrap().store_generation().unwrap(),
            request.store_generation
        );
        assert_eq!(
            db(root.path())
                .query_row(
                    "SELECT count(*) FROM protection_audit WHERE operation_id=?1",
                    [&request.operation_id],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
            1
        );
        assert_completion_admitted(root.path());
        runtime.shutdown().unwrap();
    }
}

#[test]
fn rollback_3b2_old_proof_is_logical_not_backup_file_bytes() {
    let (root, runtime, request, mut coordinator) = completion_fixture(true);
    let (_, safety, path) = rollback_authorities(root.path(), &coordinator.fence).unwrap();
    let copy = root.path().join("data/logical-old-probe.sqlite3");
    fs::copy(&path, &copy).unwrap();
    let original = fs::read(&copy).unwrap();
    let connection = Connection::open(&copy).unwrap();
    connection
        .execute_batch("PRAGMA journal_mode=DELETE; VACUUM;")
        .unwrap();
    drop(connection);
    assert_ne!(fs::read(&copy).unwrap(), original);
    verify_old_database(&copy, &safety).unwrap();
    fs::write(root.path().join("data/workbench.sqlite3"), b"bad new").unwrap();
    coordinator.rollback_restore().unwrap();
    assert_eq!(
        runtime.service().unwrap().store_generation().unwrap(),
        request.store_generation
    );
    runtime.shutdown().unwrap();
}

#[test]
fn rollback_3b2_unknown_evidence_never_qualifies_or_overwrites() {
    for case in [
        "ready_journal",
        "journal_next",
        "candidate_present",
        "live_link",
        "safety_missing",
        "conflict_final",
        "conflict_part",
    ] {
        let (root, runtime, request, mut coordinator) = completion_fixture(true);
        let j = journal::read(root.path(), &request.operation_id).unwrap();
        let live = root.path().join("data/workbench.sqlite3");
        fs::write(&live, b"bad new").unwrap();
        match case {
            "ready_journal" => {
                let mut ready = j.clone();
                ready.state = journal::State::SwitchReady;
                fs::write(
                    root.path()
                        .join("data")
                        .join(journal::basename(&request.operation_id)),
                    serde_json::to_vec(&ready).unwrap(),
                )
                .unwrap();
            }
            "journal_next" => fs::write(
                root.path()
                    .join("data")
                    .join(format!("{}.next", journal::basename(&request.operation_id))),
                b"unknown",
            )
            .unwrap(),
            "candidate_present" => fs::write(
                root.path().join("data").join(&j.candidate_basename),
                b"unknown",
            )
            .unwrap(),
            "live_link" => fs::hard_link(&live, root.path().join("data/retained-live")).unwrap(),
            "safety_missing" => fs::rename(
                root.path()
                    .join("protection/backups")
                    .join(&j.safety_backup_id),
                root.path().join("protection/retained-safety"),
            )
            .unwrap(),
            "conflict_final" => fs::write(
                root.path().join("data").join(&j.rollback_basename),
                b"conflicting rollback",
            )
            .unwrap(),
            _ => fs::write(
                root.path()
                    .join("data")
                    .join(format!("{}.part", j.rollback_basename)),
                b"conflicting partial",
            )
            .unwrap(),
        }
        let before = fs::read(&live).unwrap();
        let mut replaces = 0;
        assert!(
            coordinator
                .rollback_restore_with_probe(&mut |p| {
                    if p == "before_live_rename" {
                        replaces += 1;
                    }
                    Ok(())
                })
                .is_err(),
            "{case}"
        );
        assert_eq!(replaces, 0);
        assert_eq!(fs::read(&live).unwrap(), before);
        assert_journal_startup_blocked(root.path());
        drop(coordinator);
        runtime.shutdown().unwrap();
    }
}

#[test]
fn rollback_3b2_validation_failures_and_valid_new_live_guard() {
    for case in [
        "valid",
        "open",
        "schema",
        "migration",
        "integrity",
        "foreign_key",
        "generation",
        "count",
        "digest",
    ] {
        let (root, runtime, request, mut coordinator) = completion_fixture(true);
        let live = root.path().join("data/workbench.sqlite3");
        if case == "open" {
            fs::write(&live, b"damaged sqlite").unwrap();
        } else if case != "valid" {
            let c = Connection::open(&live).unwrap();
            c.execute_batch("PRAGMA journal_mode=DELETE; PRAGMA foreign_keys=OFF;")
                .unwrap();
            match case {
                        "schema"=>c.execute_batch("PRAGMA user_version=99;").unwrap(),
                        "migration"=>{c.execute("UPDATE schema_migrations SET checksum='corrupt' WHERE version=8",[]).unwrap();},
                        "integrity"=>c.execute_batch("PRAGMA writable_schema=ON; UPDATE sqlite_master SET rootpage=999999 WHERE name='ideas'; PRAGMA writable_schema=OFF;").unwrap(),
                        "foreign_key"=>{c.execute("INSERT INTO idea_tags(idea_id,tag,normalized_tag,sort_order,created_at,updated_at) VALUES('missing','tag','tag',0,'2026-01-01','2026-01-01')",[]).unwrap();},
                        "generation"=>{c.execute("UPDATE store_metadata SET store_generation=?1",[Uuid::new_v4().to_string()]).unwrap();},
                        "count"=>{c.execute("INSERT INTO ideas(id,title,status,version,created_at,updated_at) VALUES(?1,'foreign new row','inbox',1,'2026-01-01','2026-01-01')",[Uuid::new_v4().to_string()]).unwrap();},
                        _=>{c.execute("UPDATE collection_revisions SET version=version+1 WHERE collection_key='ideas'",[]).unwrap();},
                    }
            drop(c);
        }
        if case == "valid" {
            assert!(coordinator.rollback_restore().is_err());
            assert_eq!(coordinator.finish_restore().unwrap(), "committed");
        } else {
            assert!(coordinator.finish_restore().is_err(), "{case}");
            assert_eq!(
                read_fence(&db(root.path()), &request.operation_id)
                    .unwrap()
                    .1,
                "switching",
                "{case}"
            );
            assert_eq!(
                coordinator.rollback_restore().unwrap(),
                "explicit_failed",
                "{case}"
            );
            assert_eq!(
                runtime.service().unwrap().store_generation().unwrap(),
                request.store_generation
            );
        }
        runtime.shutdown().unwrap();
    }
}

#[test]
fn rollback_3b2_source_only_images_do_not_block_verified_old_outcome() {
    use crate::data::idea_attachments::{synthetic_png_bytes, UploadIdeaImageV1Request};
    use crate::data::ideas::IdeaPayload;
    for case in [
        "new_missing",
        "new_corrupt",
        "old_unswitched",
        "artifact_corrupt",
        "old_missing",
    ] {
        let (root, runtime, mut request) = fixture();
        let mut lease = runtime.service().unwrap();
        let images: Vec<_> = [b"source-only-A", b"safety-only-B"]
            .iter()
            .map(|label| {
                lease
                    .upload_idea_image_v1(&UploadIdeaImageV1Request {
                        schema_version: 1,
                        mime_type: "image/png".into(),
                        data_base64: base64::engine::general_purpose::STANDARD
                            .encode(synthetic_png_bytes(120, 80, *label)),
                        width: 120,
                        height: 80,
                    })
                    .unwrap()
            })
            .collect();
        let context = || crate::data::domain::OperationContext {
            operation_id: Uuid::new_v4().to_string(),
            store_generation: request.store_generation.clone(),
        };
        let idea = Uuid::new_v4().to_string();
        lease
            .create_idea_with_image_v1(
                &context(),
                &idea,
                &Uuid::new_v4().to_string(),
                &IdeaPayload {
                    title: "different old and source images".into(),
                    notes: String::new(),
                    tags: vec![],
                },
                &images[0],
            )
            .unwrap();
        let backup = lease
            .create_manual_backup_v1(&CreateManualBackupV1Request {
                schema_version: 1,
                operation_id: Uuid::new_v4().to_string(),
                store_generation: request.store_generation.clone(),
            })
            .unwrap()
            .backup;
        lease
            .set_idea_image_v1(
                &context(),
                &idea,
                1,
                Some(&Uuid::new_v4().to_string()),
                Some(&images[1]),
            )
            .unwrap();
        request.backup_id = backup.backup_id;
        request.artifact_digest = backup.artifact_digest.unwrap();
        request.preview_token = lease
            .preview_restore_backup_v1(&PreviewRestoreBackupV1Request {
                schema_version: 1,
                backup_id: request.backup_id.clone(),
                artifact_digest: request.artifact_digest.clone(),
                store_generation: request.store_generation.clone(),
            })
            .unwrap()
            .preview_token;
        let mut coordinator = lease.detach_restore(&request, "local_ui").unwrap();
        coordinator.drain().unwrap();
        coordinator.prepare_safety().unwrap();
        coordinator.prepare_candidate().unwrap();
        coordinator.prepare_switch_ready().unwrap();
        let j = journal::read(root.path(), &request.operation_id).unwrap();
        let source_dir = root.path().join("protection/backups").join(&j.backup_id);
        let safety_dir = root
            .path()
            .join("protection/backups")
            .join(&j.safety_backup_id);
        let source: BackupManifestV1 =
            serde_json::from_slice(&fs::read(source_dir.join("manifest.json")).unwrap()).unwrap();
        let safety: BackupManifestV1 =
            serde_json::from_slice(&fs::read(safety_dir.join("manifest.json")).unwrap()).unwrap();
        assert_eq!(source.assets.len(), 1);
        assert_eq!(safety.assets.len(), 1);
        assert_eq!(source.assets[0].object_key, images[0].object_key);
        assert_eq!(safety.assets[0].object_key, images[1].object_key);
        assert_ne!(source.assets[0].object_key, safety.assets[0].object_key);
        if case == "old_unswitched" {
            assert!(coordinator
                .switch_once_with_probe(&mut |point| {
                    if point == "switching_directory_fsynced" {
                        Err(storage("synthetic before switch"))
                    } else {
                        Ok(())
                    }
                })
                .is_err());
        } else {
            coordinator.switch_once().unwrap();
        }
        let source_image = root
            .path()
            .join("data/assets/ideas")
            .join(&images[0].object_key);
        let old_image = root
            .path()
            .join("data/assets/ideas")
            .join(&images[1].object_key);
        let old_bytes = fs::read(&old_image).unwrap();
        if case == "new_corrupt" {
            fs::write(&source_image, b"damaged installed source-only image").unwrap();
        } else {
            fs::rename(
                &source_image,
                root.path().join("retained-source-only-image"),
            )
            .unwrap();
        }
        if case == "artifact_corrupt" {
            fs::write(
                source_dir.join("assets/ideas").join(&images[0].object_key),
                b"bad artifact",
            )
            .unwrap();
        } else {
            verify_backup_assets(&source_dir, &source).unwrap();
        }
        if case == "old_missing" {
            fs::rename(&old_image, root.path().join("retained-old-image")).unwrap();
        }
        if matches!(case, "artifact_corrupt" | "old_missing") {
            assert!(coordinator.rollback_restore().is_err(), "{case}");
            assert_journal_startup_blocked(root.path());
        } else {
            if case != "old_unswitched" {
                assert!(
                    coordinator.finish_restore().is_err(),
                    "new live lacks required image"
                );
                assert_eq!(
                    coordinator.reconcile_switch().unwrap(),
                    SwitchProgress::RollbackEligible,
                    "{case}"
                );
                assert_eq!(
                    coordinator.rollback_restore().unwrap(),
                    "explicit_failed",
                    "{case}"
                );
            } else {
                assert_eq!(
                    coordinator.reconcile_switch().unwrap(),
                    SwitchProgress::OldUnswitched
                );
                assert_eq!(coordinator.finish_restore().unwrap(), "explicit_failed");
            }
            verify_old_database(&root.path().join("data/workbench.sqlite3"), &safety).unwrap();
            assert_eq!(fs::read(&old_image).unwrap(), old_bytes);
            if case == "new_corrupt" {
                assert_eq!(
                    fs::read(&source_image).unwrap(),
                    b"damaged installed source-only image"
                );
            } else {
                assert!(root.path().join("retained-source-only-image").is_file());
            }
            assert_completion_admitted(root.path());
        }
        drop(coordinator);
        runtime.shutdown().unwrap();
    }
}

#[test]
fn rollback_3b2_preserves_images_and_missing_old_image_never_opens_gate() {
    for missing in [false, true] {
        let (root, runtime, request, key) = candidate_asset_fixture();
        let image_path = root.path().join("data/assets/ideas").join(&key);
        let image = fs::read(&image_path).unwrap();
        let unknown = root.path().join("data/assets/ideas/unreferenced-evidence");
        fs::write(&unknown, b"must be retained").unwrap();
        let mut coordinator = runtime
            .service()
            .unwrap()
            .detach_restore(&request, "local_ui")
            .unwrap();
        coordinator.drain().unwrap();
        coordinator.prepare_safety().unwrap();
        coordinator.prepare_candidate().unwrap();
        coordinator.prepare_switch_ready().unwrap();
        coordinator.switch_once().unwrap();
        fs::write(root.path().join("data/workbench.sqlite3"), b"bad new").unwrap();
        if missing {
            fs::rename(&image_path, root.path().join("retained-old-image")).unwrap();
        }
        if missing {
            assert!(coordinator.rollback_restore().is_err());
            assert_journal_startup_blocked(root.path());
        } else {
            assert_eq!(coordinator.rollback_restore().unwrap(), "explicit_failed");
            assert_eq!(fs::read(&image_path).unwrap(), image);
            assert_completion_admitted(root.path());
        }
        assert_eq!(fs::read(&unknown).unwrap(), b"must be retained");
        drop(coordinator);
        runtime.shutdown().unwrap();
    }
}

#[test]
fn rollback_3b2_expiry_lock_and_late_fd_sidecar_stop_before_replace() {
    for barrier in [
        "rollback_copy_created",
        "rollback_copy_written",
        "rollback_copy_fsynced",
        "rollback_candidate_verified",
        "rollback_receipt_committed",
        "live_renamed",
        "switched_live_fsynced",
    ] {
        let (root, runtime, request, mut coordinator) = completion_fixture(true);
        fs::write(root.path().join("data/workbench.sqlite3"), b"damaged new").unwrap();
        let mut expired = false;
        assert!(coordinator
            .rollback_restore_with_probe(&mut |point| {
                assert!(
                    !expired,
                    "continued after expired barrier {barrier}: {point}"
                );
                if point == barrier {
                    expire(root.path(), &request.operation_id);
                    expired = true;
                }
                Ok(())
            })
            .is_err());
        assert!(expired, "{barrier}");
        assert_journal_startup_blocked(root.path());
        drop(coordinator);
        runtime.shutdown().unwrap();
    }
    for case in ["no_ex", "wrong_token", "fd", "sidecar", "real_expiry"] {
        let (root, runtime, request, mut coordinator) = completion_fixture(true);
        let live = root.path().join("data/workbench.sqlite3");
        fs::write(&live, b"bad new").unwrap();
        let before = fs::read(&live).unwrap();
        if case == "no_ex" {
            coordinator.exclusive.take();
        }
        if case == "wrong_token" {
            coordinator.fence.token = Uuid::new_v4().to_string();
        }
        let mut held = None;
        let mut replacements = 0;
        assert!(
            coordinator
                .rollback_restore_with_probe(&mut |point| {
                    if point == "before_live_rename" {
                        if case == "fd" {
                            held = Some(File::open(&live).unwrap());
                        }
                        if case == "sidecar" {
                            fs::write(live.with_extension("sqlite3-wal"), b"unknown").unwrap();
                        }
                    }
                    if point == "rollback_copy_fsynced" && case == "real_expiry" {
                        std::thread::sleep(Duration::from_millis(3100));
                    }
                    if point == "live_renamed" {
                        replacements += 1;
                    }
                    Ok(())
                })
                .is_err(),
            "{case}"
        );
        assert_eq!(replacements, 0);
        assert_eq!(fs::read(&live).unwrap(), before);
        assert_journal_startup_blocked(root.path());
        drop(held);
        drop(coordinator);
        runtime.shutdown().unwrap();
        assert!(
            db(root.path())
                .query_row(
                    "SELECT outcome FROM protection_operations WHERE operation_id=?1",
                    [&request.operation_id],
                    |r| r.get::<_, String>(0)
                )
                .unwrap()
                == "prepared"
        );
    }
}

const ROLLBACK_CRASH_POINTS: &[&str] = &[
    "rollback_copy_created",
    "rollback_copy_written",
    "rollback_copy_fsynced",
    "rollback_copy_verified",
    "rollback_copy_published",
    "rollback_copy_directory_fsynced",
    "rollback_candidate_verified",
    "pending:release_temporary_created",
    "pending:release_written",
    "pending:release_file_fsynced",
    "pending:release_published",
    "pending:release_directory_fsynced",
    "intent:switched_journal_created",
    "intent:switched_journal_written",
    "intent:switched_journal_file_fsynced",
    "intent:switched_journal_published",
    "intent:switched_journal_directory_fsynced",
    "rollback_receipt_committed",
    "rollback_receipt_checkpointed",
    "rollback_receipt_main_fsynced",
    "rollback_receipt_directory_fsynced",
    "switch_candidate_fsynced",
    "before_live_rename",
    "live_replace_fenced",
    "live_renamed",
    "switched_live_fsynced",
    "switched_parent_fsynced",
    "rollback_old_verified",
    "rolled_back:switched_journal_created",
    "rolled_back:switched_journal_written",
    "rolled_back:switched_journal_file_fsynced",
    "rolled_back:switched_journal_published",
    "rolled_back:switched_journal_directory_fsynced",
    "terminal_committed",
    "terminal_session_committed",
    "released:release_file_fsynced",
    "released:release_published",
];

#[test]
fn rollback_3b2_real_crashes_dual_contenders_and_zero_early_admission() {
    for barrier in ROLLBACK_CRASH_POINTS {
        let (root, runtime, request, coordinator) = completion_fixture(true);
        let j = journal::read(root.path(), &request.operation_id).unwrap();
        let safety_path = root
            .path()
            .join("protection/backups")
            .join(&j.safety_backup_id)
            .join("business.sqlite3");
        let safety = fs::read(&safety_path).unwrap();
        fs::write(
            root.path().join("data/workbench.sqlite3"),
            b"synthetic bad new live",
        )
        .unwrap();
        drop(coordinator);
        expire(root.path(), &request.operation_id);
        let output = switch_process(root.path(), "rollback_crash")
            .env("JISI_ROLLBACK_POINT", barrier)
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(86),
            "{barrier}: {} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let was_released =
            release::released(root.path(), &db(root.path()), &request.operation_id).unwrap();
        let receipt: Option<String> = db(root.path())
            .query_row(
                "SELECT result_canonical FROM protection_operations WHERE operation_id=?1",
                [&request.operation_id],
                |r| r.get(0),
            )
            .unwrap();
        if !was_released {
            let blocked = switch_process(root.path(), "journal_probe_startup")
                .output()
                .unwrap();
            assert!(
                blocked.status.success(),
                "{barrier}: {}",
                String::from_utf8_lossy(&blocked.stderr)
            );
            let epoch = read_fence(&db(root.path()), &request.operation_id)
                .unwrap()
                .0
                .epoch;
            let a = switch_process(root.path(), "rollback_contender")
                .spawn()
                .unwrap();
            let b = switch_process(root.path(), "rollback_contender")
                .spawn()
                .unwrap();
            for pid in [a.id(), b.id()] {
                wait_switch_file(&root.path().join(format!("rollback-ready-{pid}")));
            }
            fs::write(root.path().join("rollback-go"), b"go").unwrap();
            for pid in [a.id(), b.id()] {
                wait_switch_file(&root.path().join(format!("rollback-result-ready-{pid}")));
            }
            let results = [a.id(), b.id()].map(|pid| {
                fs::read_to_string(root.path().join(format!("rollback-result-{pid}"))).unwrap()
            });
            assert_eq!(
                results.iter().filter(|s| s.as_str() == "winner").count(),
                1,
                "{barrier}: {results:?}"
            );
            assert_eq!(results.iter().filter(|s| s.as_str() == "loser").count(), 1);
            fs::write(root.path().join("rollback-release"), b"go").unwrap();
            for child in [a, b] {
                let out = child.wait_with_output().unwrap();
                assert!(
                    out.status.success(),
                    "{barrier}: {}",
                    String::from_utf8_lossy(&out.stderr)
                );
            }
            assert_eq!(
                read_fence(&db(root.path()), &request.operation_id)
                    .unwrap()
                    .0
                    .epoch,
                epoch + 1
            );
        }
        let closed = barrier.starts_with("intent:")
            || barrier.starts_with("rollback_receipt_")
            || matches!(
                *barrier,
                "switch_candidate_fsynced"
                    | "before_live_rename"
                    | "live_replace_fenced"
                    | "rolled_back:switched_journal_created"
                    | "rolled_back:switched_journal_written"
                    | "rolled_back:switched_journal_file_fsynced"
            );
        let outcome: String = db(root.path())
            .query_row(
                "SELECT outcome FROM protection_operations WHERE operation_id=?1",
                [&request.operation_id],
                |r| r.get(0),
            )
            .unwrap();
        if closed {
            assert_eq!(outcome, "prepared", "{barrier}");
            assert_eq!(
                read_fence(&db(root.path()), &request.operation_id)
                    .unwrap()
                    .1,
                "recovery_required",
                "{barrier}"
            );
            assert_journal_startup_blocked(root.path());
        } else {
            assert_eq!(outcome, "explicit_failed", "{barrier}");
            assert_completion_admitted(root.path());
            assert_eq!(
                snapshot_facts(
                    &candidate::open_immutable(&root.path().join("data/workbench.sqlite3"))
                        .unwrap()
                )
                .unwrap()
                .generation,
                request.store_generation
            );
        }
        assert_eq!(fs::read(&safety_path).unwrap(), safety);
        if let Some(receipt) = receipt {
            assert_eq!(
                db(root.path())
                    .query_row(
                        "SELECT result_canonical FROM protection_operations WHERE operation_id=?1",
                        [&request.operation_id],
                        |r| r.get::<_, String>(0)
                    )
                    .unwrap(),
                receipt
            );
        }
        let replacements = fs::read_to_string(root.path().join("rollback-attempts"))
            .unwrap_or_default()
            .lines()
            .count();
        assert!(
            replacements <= 1,
            "{barrier}: {replacements} rollback attempts"
        );
        assert_eq!(
            db(root.path())
                .query_row(
                    "SELECT count(*) FROM protection_audit WHERE operation_id=?1",
                    [&request.operation_id],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
            if closed { 0 } else { 1 }
        );
        runtime.shutdown().unwrap();
    }
}

fn assert_journal_startup_blocked(root: &Path) {
    let before = fs::read(root.join("data/workbench.sqlite3")).ok();
    let protection = fs::read(root.join("protection/protection.sqlite3")).ok();
    let runtime = BusinessRuntime::start(root.to_path_buf(), "gui", || {
        panic!("journal must block GUI before live open")
    })
    .unwrap();
    assert!(runtime.service().is_err());
    runtime.shutdown().unwrap();
    let result = BusinessRuntime::start_lazy(root.to_path_buf(), "mcp", || {
        panic!("journal must block MCP before live open")
    });
    assert!(matches!(result,Err(error) if error.code==ErrorCode::RestoreBusy));
    assert_eq!(fs::read(root.join("data/workbench.sqlite3")).ok(), before);
    assert_eq!(
        fs::read(root.join("protection/protection.sqlite3")).ok(),
        protection
    );
}

#[test]
fn switch_2b3a_single_replace_and_same_operation_replay_remain_nonterminal() {
    let (root, runtime, request, mut coordinator) = journal_fixture();
    coordinator.prepare_switch_ready().unwrap();
    let ready = journal::read(root.path(), &request.operation_id).unwrap();
    let old = fs::read(root.path().join("data/workbench.sqlite3")).unwrap();
    let new = fs::read(root.path().join("data").join(&ready.candidate_basename)).unwrap();
    let safety_path = root
        .path()
        .join("protection/backups")
        .join(&ready.safety_backup_id)
        .join("business.sqlite3");
    let safety = fs::read(&safety_path).unwrap();
    let mut renames = 0;
    assert_eq!(
        coordinator
            .switch_once_with_probe(&mut |point| {
                if point == "live_renamed" {
                    renames += 1;
                }
                Ok(())
            })
            .unwrap(),
        SwitchProgress::Switched
    );
    assert_eq!(
        coordinator
            .switch_once_with_probe(&mut |point| {
                if point == "live_renamed" {
                    renames += 1;
                }
                Ok(())
            })
            .unwrap(),
        SwitchProgress::Switched
    );
    assert_eq!(renames, 1);
    assert_ne!(old, new);
    assert_eq!(
        fs::read(root.path().join("data/workbench.sqlite3")).unwrap(),
        new
    );
    assert_eq!(fs::read(safety_path).unwrap(), safety);
    assert!(!root
        .path()
        .join("data")
        .join(&ready.candidate_basename)
        .exists());
    assert_eq!(
        journal::read(root.path(), &request.operation_id)
            .unwrap()
            .state,
        journal::State::Switched
    );
    assert_eq!(db(root.path()).query_row("SELECT a.state,p.outcome,s.state FROM restore_attempts a JOIN protection_operations p USING(operation_id) JOIN maintenance_sessions s USING(operation_id)",[],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?))).unwrap(),("switched".into(),"prepared".into(),"switching".into()));
    assert_journal_startup_blocked(root.path());
    drop(coordinator);
    runtime.shutdown().unwrap();
}

#[test]
fn switch_2b3a_durable_switching_consumes_permission_even_before_rename() {
    for barrier in [
        "switching_committed",
        "switching_checkpointed",
        "switching_main_fsynced",
        "switching_directory_fsynced",
        "switch_candidate_fsynced",
        "before_live_rename",
    ] {
        let (root, runtime, request, mut coordinator) = journal_fixture();
        coordinator.prepare_switch_ready().unwrap();
        let old = fs::read(root.path().join("data/workbench.sqlite3")).unwrap();
        let mut hit = false;
        assert!(coordinator
            .switch_once_with_probe(&mut |point| {
                if point == barrier {
                    hit = true;
                    return Err(storage("synthetic pre-rename loss"));
                }
                Ok(())
            })
            .is_err());
        assert!(hit, "{barrier}");
        assert_eq!(
            coordinator.switch_once().unwrap(),
            SwitchProgress::OldUnswitched
        );
        assert_eq!(
            fs::read(root.path().join("data/workbench.sqlite3")).unwrap(),
            old
        );
        drop(coordinator);
        expire(root.path(), &request.operation_id);
        let mut recovered =
            RestoreCoordinator::take_over(root.path(), &request.operation_id).unwrap();
        assert_eq!(
            recovered.switch_once().unwrap(),
            SwitchProgress::OldUnswitched
        );
        assert_journal_startup_blocked(root.path());
        drop(recovered);
        runtime.shutdown().unwrap();
    }
}

#[test]
fn switch_2b3a_three_authorities_missing_candidate_and_unknown_live_fail_closed() {
    for case in [
        "old_candidate_missing",
        "live_missing",
        "live_corrupt",
        "new_candidate_present",
        "journal_conflict",
        "safety_corrupt",
        "unknown_partial",
    ] {
        let (root, runtime, request, mut coordinator) = journal_fixture();
        coordinator.prepare_switch_ready().unwrap();
        let ready = journal::read(root.path(), &request.operation_id).unwrap();
        let data = root.path().join("data");
        let live = data.join(&ready.live_basename);
        let candidate_path = data.join(&ready.candidate_basename);
        assert!(coordinator
            .switch_once_with_probe(&mut |point| {
                if point
                    == if matches!(case, "new_candidate_present" | "unknown_partial") {
                        "live_renamed"
                    } else {
                        "switching_directory_fsynced"
                    }
                {
                    return Err(storage("synthetic interruption"));
                }
                Ok(())
            })
            .is_err());
        match case {
            "old_candidate_missing" => {
                fs::rename(&candidate_path, data.join("retained-candidate")).unwrap()
            }
            "live_missing" => fs::rename(&live, data.join("retained-live")).unwrap(),
            "live_corrupt" => fs::write(&live, b"synthetic corruption").unwrap(),
            "new_candidate_present" => {
                fs::copy(&live, &candidate_path).unwrap();
            }
            "journal_conflict" => {
                let mut wrong = ready.clone();
                wrong.old_digest = "0".repeat(64);
                fs::write(
                    data.join(journal::basename(&request.operation_id)),
                    serde_json::to_vec(&wrong).unwrap(),
                )
                .unwrap();
            }
            "safety_corrupt" => fs::write(
                root.path()
                    .join("protection/backups")
                    .join(&ready.safety_backup_id)
                    .join("business.sqlite3"),
                b"synthetic broken safety",
            )
            .unwrap(),
            _ => fs::write(
                data.join(format!("{}.next", journal::basename(&request.operation_id))),
                b"unknown partial",
            )
            .unwrap(),
        }
        let before = fs::read(&live).ok();
        drop(coordinator);
        expire(root.path(), &request.operation_id);
        let mut recovered =
            RestoreCoordinator::take_over(root.path(), &request.operation_id).unwrap();
        let result = recovered.reconcile_switch();
        if case == "old_candidate_missing" {
            assert_eq!(result.unwrap(), SwitchProgress::OldUnswitched);
        } else if case == "unknown_partial" {
            assert!(result.is_err());
        } else {
            assert_eq!(result.unwrap(), SwitchProgress::RecoveryRequired, "{case}");
        }
        assert_eq!(fs::read(&live).ok(), before, "{case}");
        assert_journal_startup_blocked(root.path());
        drop(recovered);
        runtime.shutdown().unwrap();
    }
}

#[test]
fn switch_2b3a_expired_fence_stops_every_following_action_and_real_clock() {
    for barrier in [
        "switching_committed",
        "switching_checkpointed",
        "switching_main_fsynced",
        "before_live_rename",
        "live_renamed",
        "switched_live_fsynced",
        "switched_parent_fsynced",
        "switched_journal_written",
        "switched_journal_published",
        "switched_journal_directory_fsynced",
        "switched_receipt_committed",
        "switched_receipt_checkpointed",
        "real_clock",
    ] {
        let (root, runtime, request, mut coordinator) = journal_fixture();
        coordinator.prepare_switch_ready().unwrap();
        let mut hit = false;
        let result = coordinator.switch_once_with_probe(&mut |point| {
            assert!(!hit, "action after fence loss: {barrier} -> {point}");
            if point == barrier || (barrier == "real_clock" && point == "live_renamed") {
                hit = true;
                if barrier == "real_clock" {
                    std::thread::sleep(Duration::from_millis(3100));
                } else {
                    expire(root.path(), &request.operation_id);
                }
            }
            Ok(())
        });
        assert!(hit && result.is_err(), "{barrier}: {result:?}");
        assert!(
            acquire_exclusive_gate(root.path()).is_err(),
            "old owner retains EX until dropped"
        );
        assert_journal_startup_blocked(root.path());
        drop(coordinator);
        let mut recovered =
            RestoreCoordinator::take_over(root.path(), &request.operation_id).unwrap();
        assert!(matches!(
            recovered.reconcile_switch().unwrap(),
            SwitchProgress::Switched | SwitchProgress::OldUnswitched
        ));
        drop(recovered);
        runtime.shutdown().unwrap();
    }
}

#[test]
fn switch_2b3a_real_reader_prevents_durable_switching_and_switched_receipt() {
    for barrier in ["before_switching_commit", "before_switched_receipt_commit"] {
        let (root, runtime, request, mut coordinator) = journal_fixture();
        coordinator.prepare_switch_ready().unwrap();
        let mut reader = None;
        let mut after = Vec::new();
        let result = coordinator.switch_once_with_probe(&mut |point| {
            if reader.is_some() {
                after.push(point);
            }
            if point == barrier {
                let connection = db(root.path());
                connection
                    .execute_batch("BEGIN; SELECT state FROM maintenance_sessions;")
                    .unwrap();
                reader = Some(connection);
            }
            Ok(())
        });
        assert!(result.is_err());
        assert_eq!(
            after,
            vec![if barrier == "before_switching_commit" {
                "switching_committed"
            } else {
                "switched_receipt_committed"
            }]
        );
        assert_journal_startup_blocked(root.path());
        drop(reader);
        assert_eq!(
            coordinator.reconcile_switch().unwrap(),
            if barrier == "before_switching_commit" {
                SwitchProgress::OldUnswitched
            } else {
                SwitchProgress::Switched
            }
        );
        assert_eq!(
            db(root.path())
                .query_row(
                    "SELECT outcome FROM protection_operations WHERE operation_id=?1",
                    [&request.operation_id],
                    |r| r.get::<_, String>(0)
                )
                .unwrap(),
            "prepared"
        );
        drop(coordinator);
        runtime.shutdown().unwrap();
    }
}

#[test]
fn switch_2b3a_last_moment_fd_sidecar_and_inode_change_prevent_replace() {
    for case in ["raw_fd", "sidecar", "inode"] {
        let (root, runtime, request, mut coordinator) = journal_fixture();
        coordinator.prepare_switch_ready().unwrap();
        let ready = journal::read(root.path(), &request.operation_id).unwrap();
        let data = root.path().join("data");
        let live = data.join(&ready.live_basename);
        let candidate = data.join(&ready.candidate_basename);
        let old = fs::read(&live).unwrap();
        let mut held = None;
        let mut hit = false;
        let result = coordinator.switch_once_with_probe(&mut |point| {
            if point == "before_live_rename" {
                hit = true;
                match case {
                    "raw_fd" => held = Some(File::open(&live).unwrap()),
                    "sidecar" => fs::write(
                        data.join(format!("{}-journal", ready.candidate_basename)),
                        b"unknown rollback journal",
                    )
                    .unwrap(),
                    _ => {
                        fs::rename(&candidate, data.join("retained-verified-candidate")).unwrap();
                        fs::write(
                            &candidate,
                            fs::read(data.join("retained-verified-candidate")).unwrap(),
                        )
                        .unwrap();
                    }
                }
            }
            assert_ne!(point, "live_renamed");
            Ok(())
        });
        assert!(hit && result.is_err(), "{case}");
        assert_eq!(fs::read(&live).unwrap(), old);
        assert_journal_startup_blocked(root.path());
        drop(held);
        drop(coordinator);
        runtime.shutdown().unwrap();
    }
}

#[test]
fn journal_2b2_durable_ready_replays_same_identity_without_business_or_terminal_write() {
    let (root, runtime, request, mut coordinator) = journal_fixture();
    let live = fs::read(root.path().join("data/workbench.sqlite3")).unwrap();
    let candidate = root
        .path()
        .join("data")
        .join(format!(".restore-{}.candidate", request.operation_id));
    let before = fs::read(&candidate).unwrap();
    coordinator.prepare_switch_ready().unwrap();
    let path = root
        .path()
        .join("data")
        .join(journal::basename(&request.operation_id));
    let bytes = fs::read(&path).unwrap();
    let value: journal::Journal = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value.operation_id, request.operation_id);
    assert_eq!(value.state, journal::State::SwitchReady);
    coordinator.prepare_switch_ready().unwrap();
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert_eq!(fs::read(&candidate).unwrap(), before);
    assert_eq!(
        fs::read(root.path().join("data/workbench.sqlite3")).unwrap(),
        live
    );
    assert_eq!(db(root.path()).query_row("SELECT a.state,p.outcome,s.state FROM restore_attempts a JOIN protection_operations p USING(operation_id) JOIN maintenance_sessions s USING(operation_id)",[],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?))).unwrap(),("switch_ready".into(),"prepared".into(),"exclusive".into()));
    assert_journal_startup_blocked(root.path());
    drop(coordinator);
    runtime.shutdown().unwrap();
}

#[test]
fn journal_2b2_each_fault_retains_evidence_and_real_startup_stays_read_only() {
    for barrier in [
        "journal_reservation_committed",
        "journal_reservation_checkpointed",
        "journal_reservation_main_fsynced",
        "journal_reservation_directory_fsynced",
        "journal_temporary_created",
        "journal_temporary_prefix_verified",
        "journal_written",
        "journal_file_fsynced",
        "journal_temporary_verified",
        "journal_published",
        "journal_final_fsynced",
        "journal_directory_fsynced",
        "journal_published_verified",
        "before_journal_receipt_commit",
        "journal_receipt_committed",
        "journal_receipt_checkpointed",
        "journal_receipt_main_fsynced",
        "journal_receipt_directory_fsynced",
    ] {
        let (root, runtime, request, mut coordinator) = journal_fixture();
        let mut hit = false;
        assert!(
            coordinator
                .prepare_switch_ready_with_probe(&mut |point| {
                    if point == barrier {
                        hit = true;
                        return Err(storage("synthetic journal failure"));
                    }
                    Ok(())
                })
                .is_err(),
            "{barrier}"
        );
        assert!(hit, "{barrier}");
        assert_eq!(
            db(root.path())
                .query_row(
                    "SELECT journal_basename FROM restore_attempts WHERE operation_id=?1",
                    [&request.operation_id],
                    |r| r.get::<_, String>(0)
                )
                .unwrap(),
            journal::basename(&request.operation_id)
        );
        assert_journal_startup_blocked(root.path());
        coordinator.prepare_switch_ready().unwrap();
        assert_journal_startup_blocked(root.path());
        drop(coordinator);
        runtime.shutdown().unwrap();
    }
}

#[test]
fn journal_2b2_unknown_orphan_temporary_fifo_and_links_block_normal_startup() {
    for case in [
        "partial",
        "temporary",
        "orphan",
        "foreign_name",
        "unknown_fields",
        "fifo",
        "symlink",
        "hardlink",
    ] {
        let (root, runtime, request) = fixture();
        runtime.shutdown().unwrap();
        let name = journal::basename(&request.operation_id);
        let path = root.path().join("data").join(if case == "temporary" {
            format!("{name}.next")
        } else {
            name
        });
        let value = journal::Journal {
            version: 1,
            operation_id: request.operation_id.clone(),
            backup_id: request.backup_id.clone(),
            safety_backup_id: Uuid::new_v4().to_string(),
            old_generation: request.store_generation.clone(),
            candidate_generation: Uuid::new_v4().to_string(),
            old_digest: "a".repeat(64),
            candidate_digest: "b".repeat(64),
            live_basename: "workbench.sqlite3".into(),
            candidate_basename: format!(".restore-{}.candidate", request.operation_id),
            rollback_basename: format!(".restore-{}.rollback", request.operation_id),
            state: journal::State::SwitchReady,
        };
        let mut bytes = serde_json::to_vec(&value).unwrap();
        match case {
            "partial" | "temporary" => fs::write(&path, b"{\"version\":").unwrap(),
            "fifo" => {
                use std::os::unix::ffi::OsStrExt;
                let name = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
                assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
            }
            "symlink" | "hardlink" => {
                let retained = root.path().join("retained-journal-fixture");
                fs::write(&retained, &bytes).unwrap();
                if case == "symlink" {
                    std::os::unix::fs::symlink(&retained, &path).unwrap();
                } else {
                    fs::hard_link(&retained, &path).unwrap();
                }
            }
            "unknown_fields" => {
                let mut value = serde_json::to_value(&value).unwrap();
                value["unexpected"] = json!(true);
                fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
            }
            "foreign_name" => {
                let mut value = value.clone();
                value.operation_id = Uuid::new_v4().to_string();
                bytes = serde_json::to_vec(&value).unwrap();
                fs::write(&path, &bytes).unwrap();
            }
            _ => fs::write(&path, &bytes).unwrap(),
        }
        let started = std::time::Instant::now();
        assert_journal_startup_blocked(root.path());
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{case} must not block on FIFO/unknown file"
        );
        assert!(fs::symlink_metadata(&path).is_ok());
    }
}

#[test]
fn journal_2b2_cold_orphan_never_initializes_protection_or_business() {
    let root = TestStoreRoot::new();
    fs::create_dir_all(root.path().join("data")).unwrap();
    let path = root
        .path()
        .join("data")
        .join(format!(".restore-{}.journal.next", Uuid::new_v4()));
    fs::write(&path, b"partial orphan").unwrap();
    assert_journal_startup_blocked(root.path());
    assert!(!root.path().join("protection").exists());
    assert!(!root.path().join("data/.business-write-gate").exists());
}

#[test]
fn journal_2b2_journal_still_blocks_when_session_looks_terminal_and_on_readmission() {
    let (root, runtime, request, mut coordinator) = journal_fixture();
    coordinator.prepare_switch_ready().unwrap();
    drop(coordinator);
    // Synthetic inconsistent terminal projection: old code would rely
    // on this alone and admit a new participant without any journal check.
    db(root.path())
        .execute(
            "UPDATE maintenance_sessions SET state='rolled_back' WHERE operation_id=?1",
            [&request.operation_id],
        )
        .unwrap();
    assert!(runtime.service().is_err());
    assert_journal_startup_blocked(root.path());
    assert_eq!(
        db(root.path())
            .query_row(
                "SELECT count(*) FROM business_participants WHERE state='active'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        0
    );
    runtime.shutdown().unwrap();
}

#[test]
fn journal_2b2_real_crash_and_two_startups_never_repair_or_open_business() {
    for mode in [
        "journal_crash_reserved",
        "journal_crash_created",
        "journal_crash_written",
        "journal_crash_published",
        "journal_crash_receipt",
    ] {
        let (root, runtime, request, coordinator) = journal_fixture();
        let live = fs::read(root.path().join("data/workbench.sqlite3")).unwrap();
        drop(coordinator);
        expire(root.path(), &request.operation_id);
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "data::protection::restore_coordination::tests::isolated_participant_process",
                "--ignored",
                "--nocapture",
            ])
            .env("JISI_COORDINATOR_FIXTURE_ROOT", root.path())
            .env("JISI_COORDINATOR_FIXTURE_MODE", mode)
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(86),
            "{mode}: {} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let mut peers = Vec::new();
        for _ in 0..2 {
            peers.push(std::process::Command::new(std::env::current_exe().unwrap()).args([
                        "--exact","data::protection::restore_coordination::tests::isolated_participant_process","--ignored","--nocapture"
                    ]).env("JISI_COORDINATOR_FIXTURE_ROOT",root.path()).env("JISI_COORDINATOR_FIXTURE_MODE","journal_probe_startup").stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().unwrap());
        }
        for peer in peers {
            let output = peer.wait_with_output().unwrap();
            assert!(
                output.status.success(),
                "{} {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        let mut recovered =
            RestoreCoordinator::take_over(root.path(), &request.operation_id).unwrap();
        recovered.prepare_switch_ready().unwrap();
        assert_eq!(
            db(root.path())
                .query_row("SELECT count(*) FROM restore_attempts", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            1
        );
        assert_eq!(
            fs::read(root.path().join("data/workbench.sqlite3")).unwrap(),
            live
        );
        drop(recovered);
        runtime.shutdown().unwrap();
    }
}

#[test]
fn journal_2b2_real_reader_blocks_receipt_checkpoint_without_opening_gate() {
    let (root, runtime, _, mut coordinator) = journal_fixture();
    let mut reader = None;
    let mut reached = false;
    let result = coordinator.prepare_switch_ready_with_probe(&mut |point| {
        if point == "before_journal_receipt_commit" {
            let connection = db(root.path());
            connection
                .execute_batch("BEGIN; SELECT * FROM restore_attempts;")
                .unwrap();
            reader = Some(connection);
            reached = true;
        }
        assert!(
            !(reached
                && matches!(
                    point,
                    "journal_receipt_checkpointed"
                        | "journal_receipt_main_fsynced"
                        | "journal_receipt_directory_fsynced"
                ))
        );
        Ok(())
    });
    assert!(reached);
    assert!(result.is_err());
    assert_eq!(
        db(root.path())
            .query_row("SELECT state FROM restore_attempts", [], |r| r
                .get::<_, String>(0))
            .unwrap(),
        "switch_ready"
    );
    assert_journal_startup_blocked(root.path());
    drop(reader);
    coordinator.prepare_switch_ready().unwrap();
    drop(coordinator);
    runtime.shutdown().unwrap();
}

#[test]
fn journal_2b2_expiry_after_file_and_checkpoint_stops_before_next_file_action() {
    for barrier in [
        "journal_written",
        "journal_file_fsynced",
        "journal_published",
        "journal_directory_fsynced",
        "journal_receipt_committed",
        "journal_receipt_checkpointed",
        "journal_receipt_main_fsynced",
    ] {
        let (root, runtime, request, mut coordinator) = journal_fixture();
        let mut hit = false;
        assert!(coordinator
            .prepare_switch_ready_with_probe(&mut |point| {
                assert!(!hit, "{barrier} continued at {point}");
                if point == barrier {
                    expire(root.path(), &request.operation_id);
                    hit = true;
                }
                Ok(())
            })
            .is_err());
        assert!(hit);
        assert_journal_startup_blocked(root.path());
        drop(coordinator);
        let mut recovered =
            RestoreCoordinator::take_over(root.path(), &request.operation_id).unwrap();
        recovered.prepare_switch_ready().unwrap();
        drop(recovered);
        runtime.shutdown().unwrap();
    }
}

fn rewrite_fixture_backup(root: &Path, request: &mut RestoreBackupV1Request, sql: &str) {
    let directory = root.join("protection/backups").join(&request.backup_id);
    let path = directory.join("business.sqlite3");
    let connection = Connection::open(&path).unwrap();
    connection.execute_batch(sql).unwrap();
    connection.close().unwrap();
    let connection = candidate::open_immutable(&path).unwrap();
    let facts = snapshot_facts(&connection).unwrap();
    let mut manifest: BackupManifestV1 =
        serde_json::from_slice(&fs::read(directory.join("manifest.json")).unwrap()).unwrap();
    manifest.user_version = connection
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    drop(connection);
    manifest.database.bytes = fs::metadata(&path).unwrap().len();
    manifest.database.sha256 = file_sha256(&path).unwrap();
    manifest.business_digest = facts.digest;
    manifest.counts = facts.counts;
    manifest.artifact_digest = manifest_digest(&manifest).unwrap();
    fs::write(
        directory.join("manifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    db(root).execute("UPDATE backup_artifacts SET artifact_digest=?1,manifest_digest=?1,database_digest=?2,database_bytes=?3,source_user_version=?4 WHERE backup_id=?5",params![manifest.artifact_digest,manifest.database.sha256,manifest.database.bytes as i64,manifest.user_version,request.backup_id]).unwrap();
    request.artifact_digest = manifest.artifact_digest;
}

#[test]
fn candidate_2b_v7_migrates_only_copy_and_keeps_all_business_content() {
    let (root, runtime, mut request) = fixture();
    rewrite_fixture_backup(root.path(), &mut request, "DROP INDEX idea_attachments_asset_v8; DROP TABLE idea_attachments; DELETE FROM schema_migrations WHERE version=8; PRAGMA user_version=7; VACUUM;");
    request.preview_token = runtime
        .service()
        .unwrap()
        .preview_restore_backup_v1(&PreviewRestoreBackupV1Request {
            schema_version: 1,
            backup_id: request.backup_id.clone(),
            artifact_digest: request.artifact_digest.clone(),
            store_generation: request.store_generation.clone(),
        })
        .unwrap()
        .preview_token;
    let source = root
        .path()
        .join("protection/backups")
        .join(&request.backup_id)
        .join("business.sqlite3");
    let source_before = fs::read(&source).unwrap();
    let mut coordinator = runtime
        .service()
        .unwrap()
        .detach_restore(&request, "local_ui")
        .unwrap();
    coordinator.drain().unwrap();
    coordinator.prepare_safety().unwrap();
    let live_before = fs::read(root.path().join("data/workbench.sqlite3")).unwrap();
    let facts = coordinator.prepare_candidate().unwrap();
    assert_eq!(facts.commit_seq, 0);
    assert_eq!(facts.counts["ideaAttachments"], 0);
    assert_eq!(facts.counts["schemaMigrations"], 8);
    assert_eq!(fs::read(&source).unwrap(), source_before);
    assert_eq!(
        fs::read(root.path().join("data/workbench.sqlite3")).unwrap(),
        live_before
    );
    drop(coordinator);
    runtime.shutdown().unwrap();
}

#[test]
fn candidate_2b_bad_versions_checksum_or_unknown_files_never_overwrite() {
    for case in [
        "version0", "version6", "version9", "checksum", "file", "symlink", "wal",
    ] {
        let (plain_root, runtime, mut request) = fixture();
        let root = std::mem::ManuallyDrop::new(plain_root);
        eprintln!("BR16 retained root {} case={case}", root.path().display());
        let mut coordinator = runtime
            .service()
            .unwrap()
            .detach_restore(&request, "local_ui")
            .unwrap();
        coordinator.drain().unwrap();
        coordinator.prepare_safety().unwrap();
        let path = root
            .path()
            .join("data")
            .join(format!(".restore-{}.candidate", request.operation_id));
        if case.starts_with("version") || case == "checksum" {
            let sql = match case {
                "version0" => "PRAGMA user_version=0",
                "version6" => "PRAGMA user_version=6",
                "version9" => "PRAGMA user_version=9",
                _ => "UPDATE schema_migrations SET checksum='unknown' WHERE version=8",
            };
            rewrite_fixture_backup(root.path(), &mut request, sql);
            db(root.path())
                .execute(
                    "UPDATE restore_attempts SET artifact_digest=?1 WHERE operation_id=?2",
                    params![request.artifact_digest, request.operation_id],
                )
                .unwrap();
        } else if case == "file" {
            fs::write(&path, b"unknown file preserved").unwrap();
        } else if case == "symlink" {
            std::os::unix::fs::symlink(root.path().join("data/workbench.sqlite3"), &path).unwrap();
        } else {
            fs::write(format!("{}-wal", path.display()), b"unknown WAL preserved").unwrap();
        }
        let live = fs::read(root.path().join("data/workbench.sqlite3")).unwrap();
        let error = coordinator.prepare_candidate().unwrap_err();
        if case.starts_with("version") {
            assert_eq!(error.code, ErrorCode::RestoreVersionUnsupported, "{case}");
            assert!(
                !path.exists(),
                "unsupported version must not copy candidate"
            );
        }
        assert!(!root
            .path()
            .join("data")
            .join(format!(".restore-{}.journal", request.operation_id))
            .exists());
        assert_eq!(
            fs::read(root.path().join("data/workbench.sqlite3")).unwrap(),
            live
        );
        assert_eq!(
            db(root.path())
                .query_row(
                    "SELECT state FROM restore_attempts WHERE operation_id=?1",
                    [&request.operation_id],
                    |r| r.get::<_, String>(0)
                )
                .unwrap(),
            "safety_verified"
        );
        if case == "file" {
            assert_eq!(fs::read(&path).unwrap(), b"unknown file preserved");
        }
        assert!(active_maintenance_operation(root.path()).unwrap().is_some());
        drop(coordinator);
        runtime.shutdown().unwrap();
    }
}

#[test]
fn candidate_2b_fault_barriers_never_publish_or_replace_live() {
    for barrier in [
        "candidate_created",
        "candidate_copy_chunk",
        "candidate_copy_fsynced",
        "candidate_copy_directory_fsynced",
        "candidate_open",
        "candidate_wal",
        "candidate_begin",
        "candidate_generation_written",
        "candidate_generation_committed",
        "candidate_converged",
        "candidate_closed",
        "candidate_closed_verified",
        "candidate_main_fsynced",
        "candidate_parent_fsynced",
        "candidate_readonly_reopened",
        "candidate_facts",
        "candidate_reopen_closed",
        "before_candidate_receipt",
    ] {
        let (root, runtime, request) = fixture();
        let mut coordinator = runtime
            .service()
            .unwrap()
            .detach_restore(&request, "local_ui")
            .unwrap();
        coordinator.drain().unwrap();
        coordinator.prepare_safety().unwrap();
        let live = fs::read(root.path().join("data/workbench.sqlite3")).unwrap();
        let mut hit = false;
        let result = coordinator.prepare_candidate_with_probe(&mut |point| {
            if point == barrier {
                hit = true;
                return Err(storage("synthetic candidate fault"));
            }
            Ok(())
        });
        assert!(hit, "{barrier}");
        assert!(result.is_err(), "{barrier}");
        assert_eq!(
            fs::read(root.path().join("data/workbench.sqlite3")).unwrap(),
            live,
            "{barrier}"
        );
        assert_eq!(
            db(root.path())
                .query_row(
                    "SELECT state FROM restore_attempts WHERE operation_id=?1",
                    [&request.operation_id],
                    |r| r.get::<_, String>(0)
                )
                .unwrap(),
            "safety_verified",
            "{barrier}"
        );
        assert!(active_maintenance_operation(root.path()).unwrap().is_some());
        assert!(!root
            .path()
            .join("data")
            .join(format!(".restore-{}.journal", request.operation_id))
            .exists());
        drop(coordinator);
        runtime.shutdown().unwrap();
    }
}

#[test]
fn candidate_2b_expired_after_wal_only_generation_does_no_cleanup_or_publish() {
    let (root, runtime, request) = fixture();
    let mut coordinator = runtime
        .service()
        .unwrap()
        .detach_restore(&request, "local_ui")
        .unwrap();
    coordinator.drain().unwrap();
    coordinator.prepare_safety().unwrap();
    let path = root
        .path()
        .join("data")
        .join(format!(".restore-{}.candidate", request.operation_id));
    let mut hit = false;
    let result = coordinator.prepare_candidate_with_probe(&mut |point| {
        assert!(!hit, "no I/O after expiry, saw {point}");
        if point == "candidate_generation_committed" {
            let immutable = candidate::open_immutable(&path).unwrap();
            assert_eq!(
                snapshot_facts(&immutable).unwrap().generation,
                request.store_generation,
                "negative control must still see old main generation"
            );
            drop(immutable);
            std::thread::sleep(Duration::from_millis(3100));
            hit = true;
        }
        Ok(())
    });
    assert!(hit);
    assert!(result.is_err());
    assert!(coordinator.candidate.is_some());
    let bytes = fs::read(&path).unwrap();
    let wal = fs::read(format!("{}-wal", path.display())).unwrap();
    drop(coordinator);
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert_eq!(fs::read(format!("{}-wal", path.display())).unwrap(), wal);
    assert!(acquire_exclusive_gate(root.path()).is_err());
    assert_eq!(
        db(root.path())
            .query_row(
                "SELECT state FROM restore_attempts WHERE operation_id=?1",
                [&request.operation_id],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
        "safety_verified"
    );
    runtime.shutdown().unwrap();
}

#[test]
fn candidate_2b_checkpoint_reader_and_raw_fd_prevent_verified_state() {
    for case in ["reader", "raw_fd"] {
        let (root, runtime, request) = fixture();
        let mut coordinator = runtime
            .service()
            .unwrap()
            .detach_restore(&request, "local_ui")
            .unwrap();
        coordinator.drain().unwrap();
        coordinator.prepare_safety().unwrap();
        let path = root
            .path()
            .join("data")
            .join(format!(".restore-{}.candidate", request.operation_id));
        let mut reader = None;
        let mut raw_fd = None;
        let result = coordinator.prepare_candidate_with_probe(&mut |point| {
            if case == "reader" && point == "candidate_wal" {
                let connection = open_read_only(&path).unwrap();
                connection
                    .execute_batch("BEGIN; SELECT * FROM store_metadata;")
                    .unwrap();
                reader = Some(connection);
            }
            if case == "raw_fd" && point == "candidate_closed" {
                raw_fd = Some(File::open(&path).unwrap());
            }
            Ok(())
        });
        assert!(result.is_err(), "{case}");
        assert_eq!(
            db(root.path())
                .query_row(
                    "SELECT state FROM restore_attempts WHERE operation_id=?1",
                    [&request.operation_id],
                    |r| r.get::<_, String>(0)
                )
                .unwrap(),
            "safety_verified"
        );
        drop(reader);
        drop(raw_fd);
        drop(coordinator);
        runtime.shutdown().unwrap();
    }
}

#[test]
fn candidate_2b_without_ex_or_safety_and_post_copy_corruption_stays_closed() {
    let (root, runtime, request) = fixture();
    let mut coordinator = runtime
        .service()
        .unwrap()
        .detach_restore(&request, "local_ui")
        .unwrap();
    assert!(coordinator.prepare_candidate().is_err());
    coordinator.drain().unwrap();
    assert!(coordinator.prepare_candidate().is_err());
    assert_eq!(
        db(root.path())
            .query_row(
                "SELECT candidate_generation FROM restore_attempts WHERE operation_id=?1",
                [&request.operation_id],
                |r| r.get::<_, Option<String>>(0)
            )
            .unwrap(),
        None
    );
    coordinator.prepare_safety().unwrap();
    let path = root
        .path()
        .join("data")
        .join(format!(".restore-{}.candidate", request.operation_id));
    let mut hit = false;
    let result = coordinator.prepare_candidate_with_probe(&mut |point| {
        if point == "candidate_generation_committed" {
            let connection = Connection::open(&path).unwrap();
            connection
                .execute(
                    "UPDATE store_metadata SET created_at='corrupted-fixture'",
                    [],
                )
                .unwrap();
            connection.close().unwrap();
            hit = true;
        }
        Ok(())
    });
    assert!(hit);
    assert!(result.is_err());
    assert_eq!(
        db(root.path())
            .query_row(
                "SELECT state FROM restore_attempts WHERE operation_id=?1",
                [&request.operation_id],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
        "safety_verified"
    );
    drop(coordinator);
    runtime.shutdown().unwrap();
}

#[test]
fn candidate_2b_v7_expiry_in_existing_migration_never_commits_or_closes() {
    let (root, runtime, mut request) = fixture();
    rewrite_fixture_backup(root.path(), &mut request, "DROP INDEX idea_attachments_asset_v8; DROP TABLE idea_attachments; DELETE FROM schema_migrations WHERE version=8; PRAGMA user_version=7; VACUUM;");
    request.preview_token = runtime
        .service()
        .unwrap()
        .preview_restore_backup_v1(&PreviewRestoreBackupV1Request {
            schema_version: 1,
            backup_id: request.backup_id.clone(),
            artifact_digest: request.artifact_digest.clone(),
            store_generation: request.store_generation.clone(),
        })
        .unwrap()
        .preview_token;
    let mut coordinator = runtime
        .service()
        .unwrap()
        .detach_restore(&request, "local_ui")
        .unwrap();
    coordinator.drain().unwrap();
    coordinator.prepare_safety().unwrap();
    let mut hit = false;
    assert!(coordinator
        .prepare_candidate_with_probe(&mut |point| {
            assert!(!hit, "expired migration continued at {point}");
            if point == "candidate_migration_statement" {
                expire(root.path(), &request.operation_id);
                hit = true;
            }
            Ok(())
        })
        .is_err());
    assert!(hit);
    assert!(!coordinator.candidate.as_ref().unwrap().is_autocommit());
    let path = root
        .path()
        .join("data")
        .join(format!(".restore-{}.candidate", request.operation_id));
    let bytes = fs::read(&path).unwrap();
    drop(coordinator);
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert!(acquire_exclusive_gate(root.path()).is_err());
    runtime.shutdown().unwrap();
}

#[test]
fn br17_fifteen_real_os_barriers_preserve_exact_candidate_and_journal_evidence() {
    for point in [
        "candidate_copy_chunk",
        "candidate_copy_fsynced",
        "candidate_generation_committed",
        "candidate_persist_wal_disabled",
        "candidate_truncated",
        "candidate_closed",
        "candidate_sidecars_absent",
        "candidate_local_fds_clear",
        "candidate_main_fsynced",
        "candidate_parent_fsynced",
        "candidate_readonly_reopened",
        "candidate_full_readonly_verified",
        "journal_file_fsynced",
        "journal_final_fsynced",
        "journal_directory_fsynced",
    ] {
        let (plain_root, runtime, request) = fixture();
        let root = std::mem::ManuallyDrop::new(plain_root);
        eprintln!("BR17 retained {} point={point}", root.path().display());
        let mut coordinator = runtime
            .service()
            .unwrap()
            .detach_restore(&request, "local_ui")
            .unwrap();
        coordinator.drain().unwrap();
        let safety_id = coordinator.prepare_safety().unwrap();
        let journal_point = point.starts_with("journal_");
        if journal_point {
            coordinator.prepare_candidate().unwrap();
        }
        let live_path = root.path().join("data/workbench.sqlite3");
        let live = fs::read(&live_path).unwrap();
        let safety_path = root.path().join("protection/backups").join(&safety_id);
        let safety_db = fs::read(safety_path.join("business.sqlite3")).unwrap();
        let safety_manifest = fs::read(safety_path.join("manifest.json")).unwrap();
        drop(coordinator);
        expire(root.path(), &request.operation_id);
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "data::protection::restore_coordination::tests::isolated_participant_process",
                "--ignored",
                "--nocapture",
            ])
            .env("JISI_COORDINATOR_FIXTURE_ROOT", root.path())
            .env(
                "JISI_COORDINATOR_FIXTURE_MODE",
                if journal_point {
                    "journal_barrier_exit"
                } else {
                    "candidate_barrier_exit"
                },
            )
            .env("JISI_CANDIDATE_EXIT_POINT", point)
            .output()
            .unwrap();
        write_synced(&root.path().join("exit.stdout.log"), &output.stdout).unwrap();
        write_synced(&root.path().join("exit.stderr.log"), &output.stderr).unwrap();
        assert_eq!(
            output.status.code(),
            Some(86),
            "{point}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let connection = db(root.path());
        let reserved: String = connection
            .query_row(
                "SELECT candidate_generation FROM restore_attempts WHERE operation_id=?1",
                [&request.operation_id],
                |r| r.get(0),
            )
            .unwrap();
        let candidate_path = root
            .path()
            .join("data")
            .join(format!(".restore-{}.candidate", request.operation_id));
        let before_candidate = fs::read(&candidate_path).unwrap();
        let sidecars: Vec<_> = ["-wal", "-shm", "-journal"]
            .iter()
            .map(|suffix| {
                let path = PathBuf::from(format!("{}{suffix}", candidate_path.display()));
                (suffix.to_string(), fs::read(path).ok())
            })
            .collect();
        for index in 0..2 {
            let peer = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "data::protection::restore_coordination::tests::isolated_participant_process",
                    "--ignored",
                    "--nocapture",
                ])
                .env("JISI_COORDINATOR_FIXTURE_ROOT", root.path())
                .env("JISI_COORDINATOR_FIXTURE_MODE", "journal_probe_startup")
                .output()
                .unwrap();
            write_synced(
                &root.path().join(format!("startup-{index}.stderr.log")),
                &peer.stderr,
            )
            .unwrap();
            assert!(
                peer.status.success(),
                "{point}: {}",
                String::from_utf8_lossy(&peer.stderr)
            );
        }
        let mut recovered =
            RestoreCoordinator::take_over(root.path(), &request.operation_id).unwrap();
        let expected_resume = journal_point
            || !matches!(
                point,
                "candidate_copy_chunk"
                    | "candidate_copy_fsynced"
                    | "candidate_generation_committed"
                    | "candidate_persist_wal_disabled"
                    | "candidate_truncated"
            );
        if journal_point {
            recovered.prepare_switch_ready().unwrap();
        } else {
            let result = recovered.prepare_candidate();
            if expected_resume {
                assert_eq!(result.unwrap().generation, reserved, "{point}");
            } else {
                assert!(
                    result.is_err(),
                    "partial/WAL or old-generation candidate must not resume: {point}"
                );
                assert_eq!(fs::read(&candidate_path).unwrap(), before_candidate);
                for (suffix, original) in &sidecars {
                    assert_eq!(
                        fs::read(format!("{}{suffix}", candidate_path.display())).ok(),
                        *original
                    );
                }
            }
        }
        assert_eq!(
            connection
                .query_row(
                    "SELECT candidate_generation FROM restore_attempts WHERE operation_id=?1",
                    [&request.operation_id],
                    |r| r.get::<_, String>(0)
                )
                .unwrap(),
            reserved
        );
        assert_eq!(
            connection
                .query_row("SELECT count(*) FROM restore_attempts", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            1
        );
        assert_eq!(
            connection
                .query_row(
                    "SELECT outcome FROM protection_operations WHERE operation_id=?1",
                    [&request.operation_id],
                    |r| r.get::<_, String>(0)
                )
                .unwrap(),
            "prepared"
        );
        assert_eq!(
            connection
                .query_row(
                    "SELECT count(*) FROM protection_audit WHERE operation_id=?1",
                    [&request.operation_id],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
            0
        );
        assert_eq!(fs::read(&live_path).unwrap(), live);
        assert_eq!(
            fs::read(safety_path.join("business.sqlite3")).unwrap(),
            safety_db
        );
        assert_eq!(
            fs::read(safety_path.join("manifest.json")).unwrap(),
            safety_manifest
        );
        if !journal_point {
            assert!(!root
                .path()
                .join("data")
                .join(format!(".restore-{}.journal", request.operation_id))
                .exists());
        }
        eprintln!("BR17_ORACLE point={point} exit=86 resume={expected_resume} operation=1 same_generation=true live_unchanged=true safety_unchanged=true replace=0 audit=0");
        drop(recovered);
        runtime.shutdown().unwrap();
    }
}

#[test]
fn candidate_2b_real_process_crash_preserves_binding_and_retries_only_complete_candidate() {
    for (mode, complete) in [
        ("candidate_crash_wal", false),
        ("candidate_crash_fsynced", true),
    ] {
        let (root, runtime, request) = fixture();
        let mut coordinator = runtime
            .service()
            .unwrap()
            .detach_restore(&request, "local_ui")
            .unwrap();
        coordinator.drain().unwrap();
        coordinator.prepare_safety().unwrap();
        let live = fs::read(root.path().join("data/workbench.sqlite3")).unwrap();
        drop(coordinator);
        expire(root.path(), &request.operation_id);
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "data::protection::restore_coordination::tests::isolated_participant_process",
                "--ignored",
                "--nocapture",
            ])
            .env("JISI_COORDINATOR_FIXTURE_ROOT", root.path())
            .env("JISI_COORDINATOR_FIXTURE_MODE", mode)
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(86),
            "{mode}: {} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let reserved: String = db(root.path())
            .query_row(
                "SELECT candidate_generation FROM restore_attempts WHERE operation_id=?1",
                [&request.operation_id],
                |r| r.get(0),
            )
            .unwrap();
        let mut recovered =
            RestoreCoordinator::take_over(root.path(), &request.operation_id).unwrap();
        let result = recovered.prepare_candidate();
        if complete {
            assert_eq!(result.unwrap().generation, reserved);
        } else {
            assert!(result.is_err());
        }
        assert_eq!(
            db(root.path())
                .query_row(
                    "SELECT candidate_generation FROM restore_attempts WHERE operation_id=?1",
                    [&request.operation_id],
                    |r| r.get::<_, String>(0)
                )
                .unwrap(),
            reserved
        );
        assert_eq!(
            db(root.path())
                .query_row("SELECT count(*) FROM restore_attempts", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            1
        );
        assert_eq!(
            fs::read(root.path().join("data/workbench.sqlite3")).unwrap(),
            live
        );
        assert!(!root
            .path()
            .join("data")
            .join(format!(".restore-{}.journal", request.operation_id))
            .exists());
        drop(recovered);
        runtime.shutdown().unwrap();
    }
}

#[test]
fn candidate_2b_each_expired_file_barrier_stops_all_following_io() {
    for barrier in [
        "candidate_created",
        "candidate_copy_chunk",
        "candidate_copy_fsynced",
        "candidate_open",
        "candidate_begin",
        "candidate_generation_written",
        "candidate_persist_wal_disabled",
        "candidate_truncated",
        "candidate_converged",
        "candidate_closed",
        "candidate_sidecars_absent",
        "candidate_local_fds_clear",
        "candidate_main_fsynced",
        "candidate_parent_fsynced",
        "candidate_readonly_reopened",
        "candidate_full_readonly_verified",
    ] {
        let (root, runtime, request) = fixture();
        let mut coordinator = runtime
            .service()
            .unwrap()
            .detach_restore(&request, "local_ui")
            .unwrap();
        coordinator.drain().unwrap();
        coordinator.prepare_safety().unwrap();
        let mut hit = false;
        assert!(coordinator
            .prepare_candidate_with_probe(&mut |point| {
                assert!(!hit, "{barrier} followed by {point}");
                if point == barrier {
                    expire(root.path(), &request.operation_id);
                    hit = true;
                }
                Ok(())
            })
            .is_err());
        assert!(hit, "{barrier}");
        assert_eq!(
            db(root.path())
                .query_row(
                    "SELECT state FROM restore_attempts WHERE operation_id=?1",
                    [&request.operation_id],
                    |r| r.get::<_, String>(0)
                )
                .unwrap(),
            "safety_verified"
        );
        drop(coordinator);
        runtime.shutdown().unwrap();
    }
}

fn candidate_asset_fixture() -> (
    TestStoreRoot,
    Arc<BusinessRuntime>,
    RestoreBackupV1Request,
    String,
) {
    use crate::data::idea_attachments::{synthetic_png_bytes, UploadIdeaImageV1Request};
    use crate::data::ideas::IdeaPayload;
    let (root, runtime, mut request) = fixture();
    let mut lease = runtime.service().unwrap();
    for label in [
        b"synthetic-candidate-asset-a",
        b"synthetic-candidate-asset-b",
    ] {
        let mut payload = vec![b'x'; 384 * 1024];
        payload[..label.len()].copy_from_slice(label);
        let bytes = synthetic_png_bytes(120, 80, &payload);
        let uploaded = lease
            .upload_idea_image_v1(&UploadIdeaImageV1Request {
                schema_version: 1,
                mime_type: "image/png".into(),
                data_base64: base64::engine::general_purpose::STANDARD.encode(&bytes),
                width: 120,
                height: 80,
            })
            .unwrap();
        lease
            .create_idea_with_image_v1(
                &crate::data::domain::OperationContext {
                    operation_id: Uuid::new_v4().to_string(),
                    store_generation: request.store_generation.clone(),
                },
                &Uuid::new_v4().to_string(),
                &Uuid::new_v4().to_string(),
                &IdeaPayload {
                    title: "synthetic candidate image".into(),
                    notes: String::new(),
                    tags: vec![],
                },
                &uploaded,
            )
            .unwrap();
    }
    let backup = lease
        .create_manual_backup_v1(&CreateManualBackupV1Request {
            schema_version: 1,
            operation_id: Uuid::new_v4().to_string(),
            store_generation: request.store_generation.clone(),
        })
        .unwrap()
        .backup;
    request.backup_id = backup.backup_id;
    request.artifact_digest = backup.artifact_digest.unwrap();
    request.preview_token = lease
        .preview_restore_backup_v1(&PreviewRestoreBackupV1Request {
            schema_version: 1,
            backup_id: request.backup_id.clone(),
            artifact_digest: request.artifact_digest.clone(),
            store_generation: request.store_generation.clone(),
        })
        .unwrap()
        .preview_token;
    let directory = root
        .path()
        .join("protection/backups")
        .join(&request.backup_id);
    let manifest: BackupManifestV1 =
        serde_json::from_slice(&fs::read(directory.join("manifest.json")).unwrap()).unwrap();
    drop(lease);
    (
        root,
        runtime,
        request,
        manifest.assets[0].object_key.clone(),
    )
}

fn two_source_assets_with_complete_current_live() -> (
    TestStoreRoot,
    Arc<BusinessRuntime>,
    RestoreBackupV1Request,
    BackupManifestV1,
    BTreeMap<String, Vec<u8>>,
) {
    use crate::data::idea_attachments::{synthetic_png_bytes, UploadIdeaImageV1Request};
    let (root, runtime, mut request, _) = candidate_asset_fixture();
    let source: BackupManifestV1 = serde_json::from_slice(
        &fs::read(
            root.path()
                .join("protection/backups")
                .join(&request.backup_id)
                .join("manifest.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(source.assets.len(), 2);
    let mut lease = runtime.service().unwrap();
    let rows = lease
        .store
        .connection
        .prepare("SELECT id,version FROM ideas ORDER BY id")
        .unwrap()
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(rows.len(), 2);
    let mut current = BTreeMap::new();
    for (index, (idea, version)) in rows.into_iter().enumerate() {
        let bytes = synthetic_png_bytes(
            120,
            80,
            format!("BR17A current live image {index}").as_bytes(),
        );
        let image = lease
            .upload_idea_image_v1(&UploadIdeaImageV1Request {
                schema_version: 1,
                mime_type: "image/png".into(),
                data_base64: base64::engine::general_purpose::STANDARD.encode(&bytes),
                width: 120,
                height: 80,
            })
            .unwrap();
        lease
            .set_idea_image_v1(
                &crate::data::domain::OperationContext {
                    operation_id: Uuid::new_v4().to_string(),
                    store_generation: request.store_generation.clone(),
                },
                &idea,
                version,
                Some(&Uuid::new_v4().to_string()),
                Some(&image),
            )
            .unwrap();
        current.insert(image.object_key, bytes);
    }
    let live_keys = attachment_manifest_rows(&lease.store.connection).unwrap();
    assert_eq!(live_keys.len(), 2);
    for asset in &source.assets {
        assert!(
            !live_keys
                .iter()
                .any(|live| live.object_key == asset.object_key),
            "must not move a currently referenced object"
        );
        let path = root
            .path()
            .join("data/assets/ideas")
            .join(&asset.object_key);
        verify_private_asset(&path, asset).unwrap();
        fs::rename(
            &path,
            root.path()
                .join(format!("retained-source-{}", asset.object_key)),
        )
        .unwrap();
    }
    request.preview_token = lease
        .preview_restore_backup_v1(&PreviewRestoreBackupV1Request {
            schema_version: 1,
            backup_id: request.backup_id.clone(),
            artifact_digest: request.artifact_digest.clone(),
            store_generation: request.store_generation.clone(),
        })
        .unwrap()
        .preview_token;
    drop(lease);
    (root, runtime, request, source, current)
}

#[test]
fn br17a_two_objects_five_layers_err_and_real_exit_keep_current_live_complete() {
    for point in [
        "candidate_asset_created",
        "candidate_asset_copied",
        "candidate_asset_partial_fsynced",
        "candidate_asset_publish_directory_fsynced",
        "candidate_asset_published_verified",
    ] {
        for ordinal in 1..=2 {
            for os_exit in [false, true] {
                let (plain_root, runtime, request, source, current) =
                    two_source_assets_with_complete_current_live();
                let root = std::mem::ManuallyDrop::new(plain_root);
                eprintln!(
                    "BR17A retained {} point={point} object={ordinal} exit={os_exit}",
                    root.path().display()
                );
                let mut coordinator = runtime
                    .service()
                    .unwrap()
                    .detach_restore(&request, "local_ui")
                    .unwrap();
                coordinator.drain().unwrap();
                let safety_id = coordinator.prepare_safety().unwrap();
                let live_path = root.path().join("data/workbench.sqlite3");
                let live = fs::read(&live_path).unwrap();
                let safety_path = root.path().join("protection/backups").join(&safety_id);
                let safety_db = fs::read(safety_path.join("business.sqlite3")).unwrap();
                let safety_bytes = fs::read(safety_path.join("manifest.json")).unwrap();
                let safety: BackupManifestV1 = serde_json::from_slice(&safety_bytes).unwrap();
                assert_eq!(safety.assets.len(), 2);
                verify_installed_assets(root.path(), &safety).unwrap();
                let mut seen = 0;
                if os_exit {
                    drop(coordinator);
                    expire(root.path(), &request.operation_id);
                    let output = std::process::Command::new(std::env::current_exe().unwrap()).args(["--exact","data::protection::restore_coordination::tests::isolated_participant_process","--ignored","--nocapture"])
                                .env("JISI_COORDINATOR_FIXTURE_ROOT",root.path()).env("JISI_COORDINATOR_FIXTURE_MODE","candidate_asset_barrier_exit").env("JISI_CANDIDATE_EXIT_POINT",point).env("JISI_CANDIDATE_ASSET_ORDINAL",ordinal.to_string()).output().unwrap();
                    write_synced(&root.path().join("asset-exit.stdout.log"), &output.stdout)
                        .unwrap();
                    write_synced(&root.path().join("asset-exit.stderr.log"), &output.stderr)
                        .unwrap();
                    assert_eq!(
                        output.status.code(),
                        Some(86),
                        "{point} object={ordinal}: {}",
                        String::from_utf8_lossy(&output.stderr)
                    );
                    coordinator =
                        RestoreCoordinator::take_over(root.path(), &request.operation_id).unwrap();
                } else {
                    assert!(coordinator
                        .prepare_candidate_with_probe(&mut |observed| {
                            if observed == "candidate_asset_created" {
                                seen += 1;
                            }
                            if observed == point && seen == ordinal {
                                return Err(storage("isolated per-object BR17A failure"));
                            }
                            Ok(())
                        })
                        .is_err());
                    assert_eq!(seen, ordinal);
                }
                let connection = db(root.path());
                let generation: String = connection
                    .query_row(
                        "SELECT candidate_generation FROM restore_attempts WHERE operation_id=?1",
                        [&request.operation_id],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(
                    connection
                        .query_row(
                            "SELECT state FROM restore_attempts WHERE operation_id=?1",
                            [&request.operation_id],
                            |r| r.get::<_, String>(0)
                        )
                        .unwrap(),
                    "safety_verified"
                );
                assert_eq!(fs::read(&live_path).unwrap(), live);
                verify_installed_assets(root.path(), &safety).unwrap();
                for (key, bytes) in &current {
                    assert_eq!(
                        fs::read(root.path().join("data/assets/ideas").join(key)).unwrap(),
                        *bytes
                    );
                }
                let mut published = BTreeMap::new();
                for asset in &source.assets {
                    let final_path = root
                        .path()
                        .join("data/assets/ideas")
                        .join(&asset.object_key);
                    if let Ok(metadata) = fs::symlink_metadata(&final_path) {
                        use std::os::unix::fs::MetadataExt;
                        verify_private_asset(&final_path, asset).unwrap();
                        published.insert(
                            asset.object_key.clone(),
                            (
                                metadata.dev(),
                                metadata.ino(),
                                fs::read(final_path).unwrap(),
                            ),
                        );
                    }
                }
                assert_eq!(
                    published.len(),
                    if matches!(
                        point,
                        "candidate_asset_created"
                            | "candidate_asset_copied"
                            | "candidate_asset_partial_fsynced"
                    ) {
                        ordinal - 1
                    } else {
                        ordinal
                    },
                    "selected object, not selected copy chunk, must match ordinal"
                );
                for index in 0..2 {
                    let peer = std::process::Command::new(std::env::current_exe().unwrap()).args(["--exact","data::protection::restore_coordination::tests::isolated_participant_process","--ignored","--nocapture"])
                                .env("JISI_COORDINATOR_FIXTURE_ROOT",root.path()).env("JISI_COORDINATOR_FIXTURE_MODE","journal_probe_startup").output().unwrap();
                    write_synced(
                        &root
                            .path()
                            .join(format!("asset-startup-{index}.stderr.log")),
                        &peer.stderr,
                    )
                    .unwrap();
                    assert!(
                        peer.status.success(),
                        "{}",
                        String::from_utf8_lossy(&peer.stderr)
                    );
                }
                assert_eq!(
                    coordinator.prepare_candidate().unwrap().generation,
                    generation
                );
                assert_eq!(
                    coordinator.prepare_candidate().unwrap().generation,
                    generation
                );
                verify_installed_assets(root.path(), &source).unwrap();
                for asset in &source.assets {
                    verify_private_asset(
                        &root
                            .path()
                            .join(format!("retained-source-{}", asset.object_key)),
                        asset,
                    )
                    .unwrap();
                }
                for (key, (dev, ino, bytes)) in &published {
                    use std::os::unix::fs::MetadataExt;
                    let path = root.path().join("data/assets/ideas").join(key);
                    let metadata = fs::symlink_metadata(&path).unwrap();
                    assert_eq!(
                        (metadata.dev(), metadata.ino()),
                        (*dev, *ino),
                        "published object must not be rewritten"
                    );
                    assert_eq!(fs::read(path).unwrap(), *bytes);
                }
                for (key, bytes) in &current {
                    assert_eq!(
                        fs::read(root.path().join("data/assets/ideas").join(key)).unwrap(),
                        *bytes
                    );
                }
                assert_eq!(fs::read(&live_path).unwrap(), live);
                assert_eq!(
                    fs::read(safety_path.join("business.sqlite3")).unwrap(),
                    safety_db
                );
                assert_eq!(
                    fs::read(safety_path.join("manifest.json")).unwrap(),
                    safety_bytes
                );
                assert_eq!(
                    connection
                        .query_row("SELECT count(*) FROM restore_attempts", [], |r| r
                            .get::<_, i64>(0))
                        .unwrap(),
                    1
                );
                assert_eq!(
                    connection
                        .query_row(
                            "SELECT count(*) FROM protection_audit WHERE operation_id=?1",
                            [&request.operation_id],
                            |r| r.get::<_, i64>(0)
                        )
                        .unwrap(),
                    0
                );
                assert!(!root
                    .path()
                    .join("data")
                    .join(format!(".restore-{}.journal", request.operation_id))
                    .exists());
                eprintln!("BR17A_ORACLE point={point} object={ordinal} mode={} same_operation_generation=true both_sources_verified=true current_live_assets=true safety_unchanged=true replace=0 journal=0 audit=0",if os_exit {"exit86"}else{"Err"});
                drop(coordinator);
                runtime.shutdown().unwrap();
            }
        }
    }
}

#[test]
fn candidate_2b_assets_existing_missing_conflict_links_and_faults() {
    for case in [
        "existing",
        "install",
        "conflict",
        "symlink",
        "hardlink",
        "missing_source",
        "candidate_asset_created",
        "candidate_asset_copied",
        "candidate_asset_fsynced",
        "candidate_asset_directory_fsynced",
        "candidate_asset_verified",
        "expire_asset_fsync",
    ] {
        let (root, runtime, request, key) = candidate_asset_fixture();
        let mut coordinator = runtime
            .service()
            .unwrap()
            .detach_restore(&request, "local_ui")
            .unwrap();
        coordinator.drain().unwrap();
        coordinator.prepare_safety().unwrap();
        let target = root.path().join("data/assets/ideas").join(&key);
        let retained = root.path().join("retained-synthetic-image");
        let original = fs::read(&target).unwrap();
        if !matches!(case, "existing" | "missing_source") {
            fs::rename(&target, &retained).unwrap();
            match case {
                "conflict" => fs::write(&target, b"different immutable bytes").unwrap(),
                "symlink" => std::os::unix::fs::symlink(&retained, &target).unwrap(),
                "hardlink" => fs::hard_link(&retained, &target).unwrap(),
                _ => {}
            }
        }
        if case == "missing_source" {
            fs::rename(
                root.path()
                    .join("protection/backups")
                    .join(&request.backup_id)
                    .join("assets/ideas")
                    .join(&key),
                root.path().join("retained-backup-image"),
            )
            .unwrap();
        }
        let live = fs::read(root.path().join("data/workbench.sqlite3")).unwrap();
        let mut hit = false;
        let result = coordinator.prepare_candidate_with_probe(&mut |point| {
            assert!(
                !(case == "expire_asset_fsync" && hit),
                "no file action after expiry"
            );
            if point == case {
                hit = true;
                return Err(storage("synthetic image install fault"));
            }
            if case == "expire_asset_fsync" && point == "candidate_asset_fsynced" {
                expire(root.path(), &request.operation_id);
                hit = true;
            }
            Ok(())
        });
        if matches!(case, "existing" | "install") {
            assert!(result.is_ok(), "{case}: {result:?}");
            assert_eq!(fs::read(&target).unwrap(), original);
            coordinator.prepare_candidate().unwrap();
        } else {
            assert!(result.is_err(), "{case}");
            if case.starts_with("candidate_") || case == "expire_asset_fsync" {
                assert!(hit, "{case}");
            }
            assert_eq!(
                db(root.path())
                    .query_row(
                        "SELECT state FROM restore_attempts WHERE operation_id=?1",
                        [&request.operation_id],
                        |r| r.get::<_, String>(0)
                    )
                    .unwrap(),
                "safety_verified"
            );
            assert!(active_maintenance_operation(root.path()).unwrap().is_some());
        }
        if matches!(
            case,
            "candidate_asset_created"
                | "candidate_asset_copied"
                | "candidate_asset_fsynced"
                | "candidate_asset_directory_fsynced"
                | "candidate_asset_verified"
                | "expire_asset_fsync"
        ) {
            let generation: String = db(root.path())
                .query_row(
                    "SELECT candidate_generation FROM restore_attempts WHERE operation_id=?1",
                    [&request.operation_id],
                    |r| r.get(0),
                )
                .unwrap();
            if case == "expire_asset_fsync" {
                drop(coordinator);
                coordinator =
                    RestoreCoordinator::take_over(root.path(), &request.operation_id).unwrap();
            }
            assert_eq!(
                coordinator.prepare_candidate().unwrap().generation,
                generation
            );
            assert_eq!(fs::read(&target).unwrap(), original);
        }
        assert_eq!(
            fs::read(root.path().join("data/workbench.sqlite3")).unwrap(),
            live,
            "{case}"
        );
        if retained.exists() {
            assert_eq!(fs::read(&retained).unwrap(), original);
        }
        assert!(!root
            .path()
            .join("data")
            .join(format!(".restore-{}.journal", request.operation_id))
            .exists());
        drop(coordinator);
        runtime.shutdown().unwrap();
    }
}

#[test]
fn candidate_2b_asset_created_and_multiblock_crash_resume_same_operation() {
    for mode in [
        "candidate_crash_asset_created",
        "candidate_crash_asset_copied",
    ] {
        let (root, runtime, request, key) = candidate_asset_fixture();
        let mut coordinator = runtime
            .service()
            .unwrap()
            .detach_restore(&request, "local_ui")
            .unwrap();
        coordinator.drain().unwrap();
        coordinator.prepare_safety().unwrap();
        let target = root.path().join("data/assets/ideas").join(&key);
        let retained = root.path().join("retained-original-object");
        let bytes = fs::read(&target).unwrap();
        assert!(bytes.len() > 256 * 1024);
        fs::rename(&target, &retained).unwrap();
        let live = fs::read(root.path().join("data/workbench.sqlite3")).unwrap();
        drop(coordinator);
        expire(root.path(), &request.operation_id);
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "data::protection::restore_coordination::tests::isolated_participant_process",
                "--ignored",
                "--nocapture",
            ])
            .env("JISI_COORDINATOR_FIXTURE_ROOT", root.path())
            .env("JISI_COORDINATOR_FIXTURE_MODE", mode)
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(86),
            "{} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let partial = target
            .parent()
            .unwrap()
            .join(format!(".restore-{}-{key}.part", request.operation_id));
        let prefix = fs::read(&partial).unwrap();
        assert!(
            !target.exists(),
            "partial bytes must never occupy final key"
        );
        if mode == "candidate_crash_asset_created" {
            assert!(prefix.is_empty());
        } else {
            assert_eq!(prefix.len(), 128 * 1024);
            assert_eq!(prefix, bytes[..prefix.len()]);
        }
        let generation: String = db(root.path())
            .query_row(
                "SELECT candidate_generation FROM restore_attempts WHERE operation_id=?1",
                [&request.operation_id],
                |r| r.get(0),
            )
            .unwrap();
        let mut recovered =
            RestoreCoordinator::take_over(root.path(), &request.operation_id).unwrap();
        assert_eq!(
            recovered.prepare_candidate().unwrap().generation,
            generation
        );
        assert_eq!(fs::read(&target).unwrap(), bytes);
        assert_eq!(fs::read(&retained).unwrap(), bytes);
        assert!(
            !partial.exists(),
            "owned partial was moved, not copied over a final key"
        );
        assert_eq!(
            db(root.path())
                .query_row("SELECT count(*) FROM restore_attempts", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            1
        );
        assert_eq!(
            fs::read(root.path().join("data/workbench.sqlite3")).unwrap(),
            live
        );
        drop(recovered);
        runtime.shutdown().unwrap();
    }
}

#[test]
fn candidate_2b_asset_partial_conflict_and_publish_collision_preserve_evidence() {
    for case in ["partial_conflict", "partial_symlink", "publish_collision"] {
        let (root, runtime, request, key) = candidate_asset_fixture();
        let mut coordinator = runtime
            .service()
            .unwrap()
            .detach_restore(&request, "local_ui")
            .unwrap();
        coordinator.drain().unwrap();
        coordinator.prepare_safety().unwrap();
        let target = root.path().join("data/assets/ideas").join(&key);
        let retained = root.path().join("retained-conflict-fixture");
        fs::rename(&target, &retained).unwrap();
        let partial = target
            .parent()
            .unwrap()
            .join(format!(".restore-{}-{key}.part", request.operation_id));
        if case == "partial_conflict" {
            fs::write(&partial, b"unknown conflicting prefix").unwrap();
        }
        if case == "partial_symlink" {
            std::os::unix::fs::symlink(&retained, &partial).unwrap();
        }
        assert!(coordinator
            .prepare_candidate_with_probe(&mut |point| {
                if case == "publish_collision" && point == "before_candidate_asset_publish" {
                    fs::write(&target, b"concurrent unknown final").unwrap();
                }
                Ok(())
            })
            .is_err());
        assert!(coordinator.prepare_candidate().is_err());
        if case == "partial_conflict" {
            assert_eq!(fs::read(&partial).unwrap(), b"unknown conflicting prefix");
        }
        if case == "publish_collision" {
            assert_eq!(fs::read(&target).unwrap(), b"concurrent unknown final");
            assert_eq!(fs::read(&partial).unwrap(), fs::read(&retained).unwrap());
        }
        assert_eq!(
            db(root.path())
                .query_row(
                    "SELECT state FROM restore_attempts WHERE operation_id=?1",
                    [&request.operation_id],
                    |r| r.get::<_, String>(0)
                )
                .unwrap(),
            "safety_verified"
        );
        drop(coordinator);
        runtime.shutdown().unwrap();
    }
}

#[test]
fn candidate_2b_existing_candidate_rollback_journal_blocks_replay_without_touching_files() {
    let (root, runtime, request) = fixture();
    let mut coordinator = runtime
        .service()
        .unwrap()
        .detach_restore(&request, "local_ui")
        .unwrap();
    coordinator.drain().unwrap();
    coordinator.prepare_safety().unwrap();
    coordinator.prepare_candidate().unwrap();
    let path = root
        .path()
        .join("data")
        .join(format!(".restore-{}.candidate", request.operation_id));
    let journal = PathBuf::from(format!("{}-journal", path.display()));
    fs::write(&journal, b"unknown rollback journal").unwrap();
    let main = fs::read(&path).unwrap();
    assert!(coordinator.prepare_candidate().is_err());
    assert_eq!(fs::read(&path).unwrap(), main);
    assert_eq!(fs::read(&journal).unwrap(), b"unknown rollback journal");
    drop(coordinator);
    runtime.shutdown().unwrap();
}

#[test]
fn candidate_2b_asset_stage_fence_expiry_prevents_every_following_file_action() {
    for barrier in [
        "candidate_asset_created",
        "candidate_asset_copied",
        "candidate_asset_prefix_verified",
        "candidate_asset_partial_fsynced",
        "candidate_asset_partial_verified",
        "before_candidate_asset_publish",
        "candidate_asset_published",
        "candidate_asset_publish_directory_fsynced",
    ] {
        let (root, runtime, request, key) = candidate_asset_fixture();
        let mut coordinator = runtime
            .service()
            .unwrap()
            .detach_restore(&request, "local_ui")
            .unwrap();
        coordinator.drain().unwrap();
        coordinator.prepare_safety().unwrap();
        let target = root.path().join("data/assets/ideas").join(&key);
        fs::rename(&target, root.path().join("retained-expiry-object")).unwrap();
        let mut hit = false;
        assert!(coordinator
            .prepare_candidate_with_probe(&mut |point| {
                assert!(!hit, "{barrier} followed by {point}");
                if point == barrier {
                    expire(root.path(), &request.operation_id);
                    hit = true;
                }
                Ok(())
            })
            .is_err());
        assert!(hit, "{barrier}");
        assert_eq!(
            db(root.path())
                .query_row(
                    "SELECT state FROM restore_attempts WHERE operation_id=?1",
                    [&request.operation_id],
                    |r| r.get::<_, String>(0)
                )
                .unwrap(),
            "safety_verified"
        );
        drop(coordinator);
        let mut recovered =
            RestoreCoordinator::take_over(root.path(), &request.operation_id).unwrap();
        recovered.prepare_candidate().unwrap();
        assert_eq!(
            fs::read(&target).unwrap(),
            fs::read(root.path().join("retained-expiry-object")).unwrap()
        );
        drop(recovered);
        runtime.shutdown().unwrap();
    }
}

#[test]
fn safety_2a_retry_after_midnight_keeps_the_original_catalog_time_binding() {
    let (root, runtime, request) = fixture();
    let mut coordinator = runtime
        .service()
        .unwrap()
        .detach_restore(&request, "local_ui")
        .unwrap();
    coordinator.drain().unwrap();
    let old = LocalClock {
        date: "2026-10-05".into(),
        iso_week: "2026-W41".into(),
        offset_minutes: 480,
    };
    let next = LocalClock {
        date: "2026-10-06".into(),
        iso_week: "2026-W41".into(),
        offset_minutes: 480,
    };
    let created = "2026-10-05T15:59:59Z";
    assert!(coordinator
        .prepare_safety_at(
            &mut |point| if point == "maintenance_open" {
                Err(storage("synthetic reservation failure"))
            } else {
                Ok(())
            },
            Some((created, &old))
        )
        .is_err());
    let id = coordinator
        .prepare_safety_at(&mut |_| Ok(()), Some(("2026-10-05T16:00:01Z", &next)))
        .unwrap();
    let store = ProtectionStore::open(root.path()).unwrap();
    let summary = query_summary(&store.connection, &id).unwrap().unwrap();
    let manifest = read_and_validate_manifest(&store, &summary).unwrap();
    assert_eq!(manifest.created_at, created);
    assert_eq!(manifest.created_at, summary.created_at);
    assert_eq!(manifest.local_date, old.date);
    assert_eq!(manifest.local_date, summary.local_date);
    assert_eq!(manifest.local_iso_week, summary.local_iso_week);
    assert_eq!(manifest.local_utc_offset_minutes, old.offset_minutes);
    assert_eq!(manifest.app_version, summary.app_version);
    assert_eq!(
        db(root.path())
            .query_row(
                "SELECT count(*) FROM backup_artifacts WHERE purpose_operation_id=?1",
                [&request.operation_id],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        1
    );
    drop(coordinator);
    runtime.shutdown().unwrap();
}

#[test]
fn safety_2a_is_bound_verified_idempotent_and_never_switches_live() {
    let (root, runtime, request) = fixture();
    let live = root.path().join("data/workbench.sqlite3");
    let before = snapshot_facts(&open_read_only(&live).unwrap()).unwrap();
    let mut coordinator = runtime
        .service()
        .unwrap()
        .detach_restore(&request, "local_ui")
        .unwrap();
    assert!(
        coordinator.prepare_safety().is_err(),
        "no EX means zero safety reservation"
    );
    assert_eq!(
        db(root.path())
            .query_row(
                "SELECT count(*) FROM backup_artifacts WHERE kind='safety'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        0
    );
    assert_eq!(coordinator.drain().unwrap(), DrainProgress::Exclusive);
    let id = coordinator.prepare_safety().unwrap();
    assert_eq!(coordinator.prepare_safety().unwrap(), id);
    let store = ProtectionStore::open(root.path()).unwrap();
    let summary = query_summary(&store.connection, &id).unwrap().unwrap();
    assert_eq!(summary.kind, BackupKindV1::Safety);
    let manifest = read_and_validate_manifest(&store, &summary).unwrap();
    assert_eq!(
        manifest.purpose_operation_id,
        Some(request.operation_id.clone())
    );
    assert_eq!(manifest.business_digest, before.digest);
    assert_eq!(manifest.source_store_generation, before.generation);
    assert_eq!(
        snapshot_facts(&open_read_only(&live).unwrap())
            .unwrap()
            .digest,
        before.digest
    );
    assert!(coordinator.maintenance.is_none());
    assert!(coordinator.exclusive.is_some());
    assert_eq!(
        read_fence(&db(root.path()), &request.operation_id)
            .unwrap()
            .1,
        "exclusive"
    );
    assert_eq!(
        db(root.path())
            .query_row(
                "SELECT state FROM restore_attempts WHERE operation_id=?1",
                [&request.operation_id],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
        "safety_verified"
    );
    for suffix in ["candidate", "journal", "rollback"] {
        assert!(!root
            .path()
            .join("data")
            .join(format!(".restore-{}.{suffix}", request.operation_id))
            .exists());
    }
    assert!(runtime.service().is_err());
    drop(coordinator);
    runtime.shutdown().unwrap();
}

#[test]
fn br14_real_backup_more_business_lease_blocks_ack_and_ex_until_drop_or_exit() {
    for real_exit in [false, true] {
        let (root, runtime, mut request) = fixture();
        let root = std::mem::ManuallyDrop::new(root);
        eprintln!(
            "BR14 MORE exit={real_exit} retained_root={}",
            root.path().display()
        );
        let mut lease = runtime.service().unwrap();
        for ordinal in 0..64 {
            lease
                .create_idea(
                    &crate::data::domain::OperationContext {
                        operation_id: Uuid::new_v4().to_string(),
                        store_generation: request.store_generation.clone(),
                    },
                    &Uuid::new_v4().to_string(),
                    &crate::data::ideas::IdeaPayload {
                        title: format!("more fixture {ordinal}"),
                        notes: "x".repeat(8192),
                        tags: vec![],
                    },
                )
                .unwrap();
        }
        let pages: i64 = lease
            .store
            .connection
            .query_row("PRAGMA page_count", [], |r| r.get(0))
            .unwrap();
        assert!(pages > 64, "must exercise actual More, pages={pages}");
        request.preview_token = lease
            .preview_restore_backup_v1(&PreviewRestoreBackupV1Request {
                schema_version: 1,
                backup_id: request.backup_id.clone(),
                artifact_digest: request.artifact_digest.clone(),
                store_generation: request.store_generation.clone(),
            })
            .unwrap()
            .preview_token;
        drop(lease);
        let live = root.path().join("data/workbench.sqlite3");
        let before = snapshot_facts(&open_read_only(&live).unwrap()).unwrap();
        let manual = CreateManualBackupV1Request {
            schema_version: 1,
            operation_id: Uuid::new_v4().to_string(),
            store_generation: request.store_generation.clone(),
        };
        write_synced(
            &root.path().join("more-manual-request.json"),
            &serde_json::to_vec(&manual).unwrap(),
        )
        .unwrap();
        let mut command = switch_process(root.path(), "br14_more_owner");
        command
            .env("JISI_BACKUP_UNIT_ROOT", root.path())
            .env("JISI_BACKUP_UNIT_OPERATION", &manual.operation_id)
            .env("JISI_BACKUP_UNIT_PAUSE_POINT", "backup_more_inflight");
        if real_exit {
            command.env("JISI_BACKUP_UNIT_EXIT_AFTER_PAUSE", "backup_more_inflight");
        }
        let mut child = command.spawn().unwrap();
        wait_switch_file(&root.path().join("backup_more_inflight.reached"));
        assert!(child.try_wait().unwrap().is_none());
        assert_eq!(
            fs::read(root.path().join("more-lease-before.json")).unwrap(),
            b"1"
        );
        let child_pid = child.id() as i64;
        let mut owner = runtime
            .service()
            .unwrap()
            .detach_restore(&request, "local_ui")
            .unwrap();
        runtime.shutdown().unwrap();
        assert_eq!(
            owner.try_exclusive().unwrap(),
            DrainProgress::WaitingForParticipants
        );
        assert!(owner.exclusive.is_none());
        assert_eq!(
            acquire_exclusive_gate(root.path()).unwrap_err().code,
            ErrorCode::RestoreBusy
        );
        let c = db(root.path());
        assert_eq!(c.query_row("SELECT count(*) FROM maintenance_participant_acks WHERE operation_id=?1 AND process_id=?2 AND state IN('closed','crashed_closed')", params![request.operation_id,child_pid], |r|r.get::<_,i64>(0)).unwrap(), 0);
        assert_eq!(
            c.query_row(
                "SELECT count(*) FROM business_participants WHERE process_id=?1 AND state='active'",
                [child_pid],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            1
        );
        assert_eq!(
            c.query_row(
                "SELECT count(*) FROM backup_artifacts WHERE kind='safety'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            0
        );
        drop(c);
        assert!(runtime.service().is_err());
        write_synced(
            &root.path().join("backup_more_inflight.resume"),
            b"continue",
        )
        .unwrap();
        if !real_exit {
            wait_switch_file(&root.path().join("more-lease-after.json"));
        }
        // Exit must be observed before using the legal PID-death branch.
        let exited = if real_exit {
            Some(child.wait().unwrap())
        } else {
            None
        };
        assert_eq!(owner.drain().unwrap(), DrainProgress::Exclusive);
        assert!(owner.exclusive.is_some());
        let c = db(root.path());
        let ack: (String,i64) = c.query_row("SELECT state,inflight_count FROM maintenance_participant_acks WHERE operation_id=?1 AND process_id=?2", params![request.operation_id,child_pid], |r|Ok((r.get(0)?,r.get(1)?))).unwrap();
        assert_eq!(
            ack,
            (
                if real_exit {
                    "crashed_closed"
                } else {
                    "closed"
                }
                .into(),
                0
            )
        );
        let outcome: String = c
            .query_row(
                "SELECT outcome FROM protection_operations WHERE operation_id=?1",
                [&manual.operation_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(outcome, if real_exit { "prepared" } else { "committed" });
        assert_eq!(
            c.query_row(
                "SELECT count(*) FROM protection_audit WHERE operation_id=?1",
                [&manual.operation_id],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            if real_exit { 0 } else { 1 }
        );
        assert_eq!(
            c.query_row(
                "SELECT state FROM restore_attempts WHERE operation_id=?1",
                [&request.operation_id],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
            "writes_drained"
        );
        drop(c);
        assert_eq!(
            snapshot_facts(&open_read_only(&live).unwrap())
                .unwrap()
                .digest,
            before.digest
        );
        if !real_exit {
            write_synced(&root.path().join("more-finish"), b"finish").unwrap();
        }
        let output = child.wait_with_output().unwrap();
        fs::write(root.path().join("more-child.stdout"), &output.stdout).unwrap();
        fs::write(root.path().join("more-child.stderr"), &output.stderr).unwrap();
        assert_eq!(
            exited.unwrap_or(output.status).code(),
            Some(if real_exit { 71 } else { 0 }),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        eprintln!("BR14 MORE pages={pages} exit={real_exit} actual_more=true before_inflight=1 before_closed_ack=0 before_ex=0 after_ack={} after_inflight=0 after_ex=1 manual={outcome} replace=0", ack.0);
        drop(owner);
    }
}

#[test]
fn br14_live_four_internal_barriers_err_and_real_exit_preserve_phase_resources() {
    for point in [
        "live_persist_wal_disabled",
        "live_truncated",
        "live_sidecars_absent",
        "live_local_fds_clear",
    ] {
        for real_exit in [false, true] {
            let (root, runtime, request) = fixture();
            let root = std::mem::ManuallyDrop::new(root);
            eprintln!(
                "BR14 live point={point} exit={real_exit} retained_root={}",
                root.path().display()
            );
            let live = root.path().join("data/workbench.sqlite3");
            let old = snapshot_facts(&open_read_only(&live).unwrap()).unwrap();
            let source_dir = root
                .path()
                .join("protection/backups")
                .join(&request.backup_id);
            let source_manifest = fs::read(source_dir.join("manifest.json")).unwrap();
            let source_database = fs::read(source_dir.join("business.sqlite3")).unwrap();
            let mut owner = runtime
                .service()
                .unwrap()
                .detach_restore(&request, "local_ui")
                .unwrap();
            assert_eq!(owner.drain().unwrap(), DrainProgress::Exclusive);
            runtime.shutdown().unwrap();
            if real_exit {
                drop(owner);
                expire(root.path(), &request.operation_id);
                let output = switch_process(root.path(), "br14_live_exit")
                    .env("JISI_BR14_OPERATION", &request.operation_id)
                    .env("JISI_BR14_POINT", point)
                    .output()
                    .unwrap();
                fs::write(root.path().join("live-child.stdout"), &output.stdout).unwrap();
                fs::write(root.path().join("live-child.stderr"), &output.stderr).unwrap();
                assert_eq!(
                    output.status.code(),
                    Some(86),
                    "{}",
                    String::from_utf8_lossy(&output.stderr)
                );
                assert_eq!(
                    fs::read(root.path().join("live-exit.reached")).unwrap(),
                    point.as_bytes()
                );
                assert_journal_startup_blocked(root.path());
                owner = RestoreCoordinator::take_over(root.path(), &request.operation_id).unwrap();
                assert_eq!(owner.drain().unwrap(), DrainProgress::Exclusive);
            } else {
                let mut hits = 0;
                assert!(owner
                    .prepare_safety_with_probe(&mut |actual| {
                        if actual == point {
                            hits += 1;
                            Err(storage("isolated live maintenance failure"))
                        } else {
                            Ok(())
                        }
                    })
                    .is_err());
                assert!(hits > 0);
                assert!(owner.exclusive.is_some());
                assert_eq!(
                    owner.maintenance.is_some(),
                    matches!(point, "live_persist_wal_disabled" | "live_truncated")
                );
            }
            let connection = db(root.path());
            let (state, safety, candidate, journal): (String, String, Option<String>, Option<String>) = connection.query_row("SELECT state,safety_backup_id,candidate_generation,journal_basename FROM restore_attempts WHERE operation_id=?1", [&request.operation_id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).unwrap();
            assert_eq!(state, "writes_drained");
            assert!(candidate.is_none() && journal.is_none());
            assert_eq!(connection.query_row("SELECT count(*) FROM backup_artifacts WHERE purpose_operation_id=?1 AND validation_status='verified'", [&request.operation_id], |r|r.get::<_,i64>(0)).unwrap(), 0);
            assert_eq!(
                snapshot_facts(&open_read_only(&live).unwrap())
                    .unwrap()
                    .digest,
                old.digest
            );
            assert_eq!(
                fs::read(source_dir.join("manifest.json")).unwrap(),
                source_manifest
            );
            assert_eq!(
                fs::read(source_dir.join("business.sqlite3")).unwrap(),
                source_database
            );
            assert!(runtime.service().is_err());
            assert_journal_startup_blocked(root.path());
            drop(connection);
            if owner.maintenance.is_some() {
                owner.close_maintenance(&live, &mut |_| Ok(())).unwrap();
            }
            assert_eq!(owner.prepare_safety().unwrap(), safety);
            assert_eq!(
                db(root.path())
                    .query_row(
                        "SELECT state FROM restore_attempts WHERE operation_id=?1",
                        [&request.operation_id],
                        |r| r.get::<_, String>(0)
                    )
                    .unwrap(),
                "safety_verified"
            );
            assert_eq!(
                db(root.path())
                    .query_row(
                        "SELECT count(*) FROM protection_operations WHERE operation_id=?1",
                        [&request.operation_id],
                        |r| r.get::<_, i64>(0)
                    )
                    .unwrap(),
                1
            );
            eprintln!("BR14 live point={point} exit={real_exit} same_id_safety_verified=true replace=0 journal=0");
            drop(owner);
        }
    }
}

#[test]
fn safety_2a_fault_barriers_retain_evidence_without_verified_state_or_switch() {
    for barrier in [
        "maintenance_open",
        "maintenance_checkpoint",
        "safety_staging",
        "safety_copy",
        "safety_database_fsync",
        "safety_assets",
        "safety_manifest_fsync",
        "safety_verified",
        "before_maintenance_close",
        "maintenance_closed",
        "before_safety_publish",
        "safety_published",
        "before_safety_receipt",
    ] {
        let (root, runtime, request) = fixture();
        let live = root.path().join("data/workbench.sqlite3");
        let before = snapshot_facts(&open_read_only(&live).unwrap()).unwrap();
        let mut coordinator = runtime
            .service()
            .unwrap()
            .detach_restore(&request, "local_ui")
            .unwrap();
        coordinator.drain().unwrap();
        let mut hit = false;
        let result = coordinator.prepare_safety_with_probe(&mut |point| {
            if point == barrier {
                hit = true;
                Err(storage("synthetic safety barrier failure"))
            } else {
                Ok(())
            }
        });
        assert!(hit, "barrier not reached: {barrier}");
        assert!(result.is_err(), "{barrier}");
        assert_eq!(db(root.path()).query_row("SELECT count(*) FROM backup_artifacts WHERE kind='safety' AND validation_status='verified'",[],|r|r.get::<_,i64>(0)).unwrap(),0,"{barrier}");
        assert_eq!(
            db(root.path())
                .query_row(
                    "SELECT state FROM restore_attempts WHERE operation_id=?1",
                    [&request.operation_id],
                    |r| r.get::<_, String>(0)
                )
                .unwrap(),
            "writes_drained"
        );
        assert_eq!(
            snapshot_facts(&open_read_only(&live).unwrap())
                .unwrap()
                .digest,
            before.digest,
            "{barrier}"
        );
        assert!(active_maintenance_operation(root.path()).unwrap().is_some());
        for suffix in ["candidate", "journal", "rollback"] {
            assert!(!root
                .path()
                .join("data")
                .join(format!(".restore-{}.{suffix}", request.operation_id))
                .exists());
        }
        drop(coordinator);
        runtime.shutdown().unwrap();
    }
}

#[test]
fn safety_2a_assets_missing_conflicting_or_interrupted_never_publish_verified() {
    use crate::data::idea_attachments::{synthetic_png_bytes, UploadIdeaImageV1Request};
    use crate::data::ideas::IdeaPayload;
    for case in [
        "intact",
        "missing",
        "conflict",
        "interrupted",
        "expire_copy",
        "expire_fsync",
        "expire_directory_fsync",
    ] {
        let (root, runtime, mut request) = fixture();
        let mut lease = runtime.service().unwrap();
        let bytes = synthetic_png_bytes(120, 80, b"synthetic-safety");
        let uploaded = lease
            .upload_idea_image_v1(&UploadIdeaImageV1Request {
                schema_version: 1,
                mime_type: "image/png".into(),
                data_base64: base64::engine::general_purpose::STANDARD.encode(&bytes),
                width: 120,
                height: 80,
            })
            .unwrap();
        lease
            .create_idea_with_image_v1(
                &crate::data::domain::OperationContext {
                    operation_id: Uuid::new_v4().to_string(),
                    store_generation: request.store_generation.clone(),
                },
                &Uuid::new_v4().to_string(),
                &Uuid::new_v4().to_string(),
                &IdeaPayload {
                    title: "synthetic safety asset".into(),
                    notes: String::new(),
                    tags: vec![],
                },
                &uploaded,
            )
            .unwrap();
        request.preview_token = lease
            .preview_restore_backup_v1(&PreviewRestoreBackupV1Request {
                schema_version: 1,
                backup_id: request.backup_id.clone(),
                artifact_digest: request.artifact_digest.clone(),
                store_generation: request.store_generation.clone(),
            })
            .unwrap()
            .preview_token;
        let mut coordinator = lease.detach_restore(&request, "local_ui").unwrap();
        coordinator.drain().unwrap();
        let source = root
            .path()
            .join("data/assets/ideas")
            .join(&uploaded.object_key);
        if case == "missing" {
            fs::rename(&source, source.with_extension("synthetic-held")).unwrap();
        }
        if case == "conflict" {
            fs::write(&source, b"synthetic conflicting bytes").unwrap();
        }
        let before =
            snapshot_facts(&open_read_only(&root.path().join("data/workbench.sqlite3")).unwrap())
                .unwrap();
        let mut expired = false;
        let result = coordinator.prepare_safety_with_probe(&mut |point| {
            if expired {
                panic!("new action after asset expiry: {point}");
            }
            if matches!(
                (case, point),
                ("expire_copy", "asset_copied")
                    | ("expire_fsync", "asset_fsynced")
                    | ("expire_directory_fsync", "asset_directory_fsynced")
            ) {
                expire(root.path(), &request.operation_id);
                expired = true;
            }
            if case == "interrupted" && point == "safety_assets" {
                Err(storage("synthetic interruption after asset fsync"))
            } else {
                Ok(())
            }
        });
        if case.starts_with("expire_") {
            assert!(expired, "expiry barrier not hit");
        }
        if case == "intact" {
            let id = result.unwrap();
            assert_eq!(
                fs::read(
                    root.path()
                        .join("protection/backups")
                        .join(id)
                        .join("assets/ideas")
                        .join(&uploaded.object_key)
                )
                .unwrap(),
                bytes
            );
        } else {
            assert!(result.is_err(), "{case}");
            assert_eq!(db(root.path()).query_row("SELECT count(*) FROM backup_artifacts WHERE kind='safety' AND validation_status='verified'",[],|r|r.get::<_,i64>(0)).unwrap(),0);
            if case == "interrupted" {
                let id: String = db(root.path())
                    .query_row(
                        "SELECT safety_backup_id FROM restore_attempts WHERE operation_id=?1",
                        [&request.operation_id],
                        |r| r.get(0),
                    )
                    .unwrap();
                assert_eq!(
                    fs::read(
                        root.path()
                            .join("protection/.staging")
                            .join(format!("{}-{id}", request.operation_id))
                            .join("assets/ideas")
                            .join(&uploaded.object_key)
                    )
                    .unwrap(),
                    bytes,
                    "completed immutable copy is retained"
                );
            }
        }
        assert_eq!(
            snapshot_facts(&open_read_only(&root.path().join("data/workbench.sqlite3")).unwrap())
                .unwrap()
                .digest,
            before.digest
        );
        assert!(runtime.service().is_err());
        drop(coordinator);
        runtime.shutdown().unwrap();
    }
}

#[test]
fn safety_2a_long_action_expiry_stops_before_the_next_artifact_action() {
    for barrier in [
        "safety_staging",
        "safety_backup_step",
        "safety_copy",
        "safety_database_fsync",
        "safety_database_digest",
        "safety_manifest_write",
        "safety_manifest_file_fsync",
        "safety_manifest_fsync",
        "safety_staging_database_verify",
        "safety_publish_rename",
        "safety_publish_source_fsync",
        "safety_published",
        "safety_published_assets_verify",
        "safety_published_database_verify",
        "safety_published_manifest_verify",
        "maintenance_converged",
        "before_maintenance_close",
        "maintenance_closed",
        "maintenance_closed_verified",
        "before_maintenance_main_fsync",
        "maintenance_main_fsynced",
        "before_maintenance_directory_fsync",
        "maintenance_directory_fsynced",
    ] {
        let (root, runtime, request) = fixture();
        let mut coordinator = runtime
            .service()
            .unwrap()
            .detach_restore(&request, "local_ui")
            .unwrap();
        coordinator.drain().unwrap();
        let mut hit = false;
        let result = coordinator.prepare_safety_with_probe(&mut |point| {
            if hit {
                panic!("{barrier}: continued into {point} after lease loss");
            }
            if point == barrier {
                hit = true;
                if barrier == "safety_database_fsync" {
                    // Emulate a syscall returning after the actual 3s
                    // monotonic deadline, not just a synthetic row edit.
                    std::thread::sleep(Duration::from_millis(3100));
                } else {
                    expire(root.path(), &request.operation_id);
                }
            }
            Ok(())
        });
        assert!(hit, "{barrier}");
        assert!(result.is_err(), "{barrier}");
        assert_eq!(db(root.path()).query_row("SELECT count(*) FROM backup_artifacts WHERE kind='safety' AND validation_status='verified'",[],|r|r.get::<_,i64>(0)).unwrap(),0);
        assert_eq!(
            db(root.path())
                .query_row(
                    "SELECT state FROM restore_attempts WHERE operation_id=?1",
                    [&request.operation_id],
                    |r| r.get::<_, String>(0)
                )
                .unwrap(),
            "writes_drained"
        );
        assert!(runtime.service().is_err());
        drop(coordinator);
        runtime.shutdown().unwrap();
    }
}

#[test]
fn safety_2a_expired_owner_cannot_publish_safety_or_advance_attempt() {
    let (root, runtime, request) = fixture();
    let mut coordinator = runtime
        .service()
        .unwrap()
        .detach_restore(&request, "local_ui")
        .unwrap();
    coordinator.drain().unwrap();
    let result = coordinator.prepare_safety_with_probe(&mut |point| {
        if point == "before_safety_publish" {
            expire(root.path(), &request.operation_id);
        }
        Ok(())
    });
    assert!(result.is_err());
    assert!(coordinator.maintenance.is_none());
    let id: String = db(root.path())
        .query_row(
            "SELECT safety_backup_id FROM restore_attempts WHERE operation_id=?1",
            [&request.operation_id],
            |r| r.get(0),
        )
        .unwrap();
    assert!(!root.path().join("protection/backups").join(&id).exists());
    assert!(root
        .path()
        .join("protection/.staging")
        .join(format!("{}-{id}", request.operation_id))
        .is_dir());
    assert_eq!(
        db(root.path())
            .query_row(
                "SELECT state FROM restore_attempts WHERE operation_id=?1",
                [&request.operation_id],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
        "writes_drained"
    );
    drop(coordinator);
    runtime.shutdown().unwrap();
}

#[test]
fn safety_2a_real_expiry_retains_connection_and_ex_without_live_close_writes() {
    let (root, runtime, request) = fixture();
    let mut coordinator = runtime
        .service()
        .unwrap()
        .detach_restore(&request, "local_ui")
        .unwrap();
    coordinator.drain().unwrap();
    let live = root.path().join("data/workbench.sqlite3");
    coordinator.maintenance = Some(maintenance::open(&live).unwrap());
    let connection = coordinator.maintenance.as_ref().unwrap();
    connection
        .pragma_update(None, "journal_mode", "WAL")
        .unwrap();
    connection
        .pragma_update(None, "wal_autocheckpoint", 0)
        .unwrap();
    connection
        .execute("UPDATE store_metadata SET commit_seq=commit_seq+1", [])
        .unwrap();
    let files = [
        live.clone(),
        PathBuf::from(format!("{}-wal", live.display())),
        PathBuf::from(format!("{}-shm", live.display())),
    ];
    let before = files
        .iter()
        .map(|path| fs::read(path).unwrap())
        .collect::<Vec<_>>();
    std::thread::sleep(Duration::from_millis(3100));
    let result =
        coordinator.close_maintenance(&live, &mut |point| panic!("expired owner entered {point}"));
    assert!(result.is_err());
    assert!(coordinator.maintenance.is_some());
    assert!(coordinator.exclusive.is_some());
    assert_eq!(
        files
            .iter()
            .map(|path| fs::read(path).unwrap())
            .collect::<Vec<_>>(),
        before
    );
    drop(coordinator);
    assert_eq!(
        files
            .iter()
            .map(|path| fs::read(path).unwrap())
            .collect::<Vec<_>>(),
        before,
        "Drop must not implicitly checkpoint WAL-only state"
    );
    assert!(
        acquire_exclusive_gate(root.path()).is_err(),
        "arbitration gate stays held after uncertain owner drop"
    );
    runtime.shutdown().unwrap();
}

#[test]
fn safety_2a_close_busy_retains_maintenance_and_ex_until_explicit_close_succeeds() {
    let (root, runtime, request) = fixture();
    let mut coordinator = runtime
        .service()
        .unwrap()
        .detach_restore(&request, "local_ui")
        .unwrap();
    coordinator.drain().unwrap();
    let live = root.path().join("data/workbench.sqlite3");
    coordinator.maintenance = Some(maintenance::open(&live).unwrap());
    let mut statement = std::ptr::null_mut();
    assert_eq!(
        unsafe {
            rusqlite::ffi::sqlite3_prepare_v2(
                coordinator.maintenance.as_ref().unwrap().handle(),
                c"SELECT 1".as_ptr(),
                -1,
                &mut statement,
                std::ptr::null_mut(),
            )
        },
        rusqlite::ffi::SQLITE_OK
    );
    assert!(coordinator
        .close_maintenance(&live, &mut |_| Ok(()))
        .is_err());
    assert!(coordinator.check().is_ok());
    assert!(coordinator.maintenance.is_some());
    assert!(coordinator.exclusive.is_some());
    assert!(acquire_exclusive_gate(root.path()).is_err());
    unsafe {
        rusqlite::ffi::sqlite3_finalize(statement);
    }
    coordinator
        .close_maintenance(&live, &mut |_| Ok(()))
        .unwrap();
    drop(coordinator);
    runtime.shutdown().unwrap();
}

#[test]
fn staged_detach_drains_own_lease_once_and_freezes_ack_snapshot() {
    let (root, runtime, request) = fixture();
    let identity: String = db(root.path())
        .query_row(
            "SELECT instance_id FROM business_participants WHERE state='active'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let mut coordinator = runtime
        .service()
        .unwrap()
        .detach_restore(&request, "local_ui")
        .unwrap();
    assert_eq!(coordinator.drain().unwrap(), DrainProgress::Exclusive);
    let facts:(String,String,i64,String)=db(root.path()).query_row("SELECT s.state,a.state,a.inflight_count,a.instance_id FROM maintenance_sessions s JOIN maintenance_participant_acks a USING(operation_id) WHERE operation_id=?1",[&request.operation_id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).unwrap();
    assert_eq!(facts, ("exclusive".into(), "closed".into(), 0, identity));
    assert_eq!(
        runtime.service().err().unwrap().code,
        ErrorCode::RestoreBusy
    );
    assert!(
        acquire_exclusive_gate(root.path()).is_err(),
        "coordinator owns independent EX"
    );
    assert_eq!(
        db(root.path())
            .query_row(
                "SELECT count(*) FROM backup_artifacts WHERE kind='safety'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        0
    );
    assert_eq!(
        runtime.test_resource_state().3,
        false,
        "no live service retained by response waiter"
    );
    drop(coordinator);
    assert!(
        active_maintenance_operation(root.path()).unwrap().is_some(),
        "dropping EX does not open admission"
    );
    runtime.shutdown().unwrap();
}

#[test]
fn fenced_owner_expiry_cas_loser_and_ex_first_takeover_are_zero_write() {
    let (root, runtime, request) = fixture();
    let mut first = runtime
        .service()
        .unwrap()
        .detach_restore(&request, "local_ui")
        .unwrap();
    assert_eq!(first.drain().unwrap(), DrainProgress::Exclusive);
    expire(root.path(), &request.operation_id);
    let before = read_fence(&db(root.path()), &request.operation_id).unwrap();
    assert!(
        RestoreCoordinator::take_over(root.path(), &request.operation_id).is_err(),
        "EX-busy contender must not change epoch"
    );
    assert_eq!(
        read_fence(&db(root.path()), &request.operation_id).unwrap(),
        before
    );
    assert!(
        first.renew().is_err(),
        "expired owner must release its EX and cannot resurrect"
    );
    assert!(first.exclusive.is_none());
    let mut second = RestoreCoordinator::take_over(root.path(), &request.operation_id).unwrap();
    let winner = read_fence(&db(root.path()), &request.operation_id).unwrap();
    assert_eq!(winner.0.epoch, before.0.epoch + 1);
    assert!(first.try_exclusive().is_err());
    assert_eq!(
        read_fence(&db(root.path()), &request.operation_id).unwrap(),
        winner
    );
    assert_eq!(second.try_exclusive().unwrap(), DrainProgress::Exclusive);
    drop(second);
    runtime.shutdown().unwrap();
}

#[test]
fn all_acks_plus_busy_ex_cannot_timeout_to_failure() {
    let (root, runtime, request) = fixture();
    let mut coordinator = runtime
        .service()
        .unwrap()
        .detach_restore(&request, "local_ui")
        .unwrap();
    await_closed(root.path(), &request.operation_id);
    let competing = acquire_exclusive_gate(root.path()).unwrap();
    old_requested(root.path(), &request.operation_id);
    coordinator.test_elapsed_adoption_wait();
    assert_eq!(
        coordinator.try_exclusive().unwrap(),
        DrainProgress::WaitingForExclusive
    );
    assert!(!coordinator.abort_timed_out().unwrap());
    assert_eq!(
        read_fence(&db(root.path()), &request.operation_id)
            .unwrap()
            .1,
        "coordinator_detached"
    );
    drop(competing);
    assert_eq!(
        coordinator.try_exclusive().unwrap(),
        DrainProgress::Exclusive
    );
    drop(coordinator);
    runtime.shutdown().unwrap();
}

fn late_close_terminal_case(before_proof: bool) {
    let (root, runtime, request) = fixture();
    let root = std::mem::ManuallyDrop::new(root);
    eprintln!(
        "3c3 retained-on-failure root={} before_proof={before_proof}",
        root.path().display()
    );
    let barrier = runtime.test_install_late_close_barrier(before_proof);
    let mut coordinator = runtime
        .service()
        .unwrap()
        .detach_restore(&request, "local_ui")
        .unwrap();
    barrier.wait_until_entered();
    old_requested(root.path(), &request.operation_id);
    coordinator.test_elapsed_adoption_wait();
    assert!(coordinator.abort_timed_out().unwrap());
    let historical_evidence = close_history_evidence(root.path(), &request.operation_id);
    let before: (String,i64,Option<String>) = db(root.path()).query_row("SELECT state,inflight_count,close_ack_at FROM maintenance_participant_acks WHERE operation_id=?1",[&request.operation_id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();
    assert_eq!(before.0, "draining");
    runtime.test_clear_late_close_barrier();
    barrier.resume();
    let observed = std::time::Instant::now();
    while runtime.test_closing_operation().is_none() && runtime.test_resource_state().0 {
        assert!(
            observed.elapsed() < Duration::from_secs(2),
            "original callback must return to its closing stage"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    let result = runtime.shutdown();
    eprintln!(
        "3c3 shutdown result={:?}",
        result.as_ref().err().map(|e| (&e.code, &e.detail))
    );
    assert!(
        result.is_ok(),
        "released no-switch abort must not strand the original runtime"
    );
    let after: (String,i64,Option<String>) = db(root.path()).query_row("SELECT state,inflight_count,close_ack_at FROM maintenance_participant_acks WHERE operation_id=?1",[&request.operation_id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();
    assert_eq!(before, after, "historical ACK must not be rewritten");
    assert!(
        historical_evidence == close_history_evidence(root.path(), &request.operation_id),
        "late runtime close preserves every historical authority row and marker"
    );
    assert!(!runtime.test_resource_state().0 && !runtime.test_resource_state().1);
    drop(coordinator);
    drop(runtime);
    drop(std::mem::ManuallyDrop::into_inner(root));
}

#[test]
fn late_close_3c3_terminal_before_proof_preserves_historical_ack() {
    late_close_terminal_case(true);
}

#[test]
fn late_close_3c3_terminal_before_close_preserves_historical_ack() {
    late_close_terminal_case(false);
}

fn late_coordinator(root: &Path, request: &RestoreBackupV1Request) -> RestoreCoordinator {
    let service = StoreBootstrap::open_d2_at_root(root).unwrap();
    let mut request = request.clone();
    request.operation_id = Uuid::new_v4().to_string();
    request.preview_token = service
        .preview_restore_backup_v1(&PreviewRestoreBackupV1Request {
            schema_version: 1,
            backup_id: request.backup_id.clone(),
            artifact_digest: request.artifact_digest.clone(),
            store_generation: request.store_generation.clone(),
        })
        .unwrap()
        .preview_token;
    let mut coordinator = RestoreCoordinator::prepare(&service, &request, "local_ui").unwrap();
    coordinator.detach().unwrap();
    drop(service);
    coordinator
}

#[test]
fn late_close_3c3_runtime_none_unknown_then_new_session_preserves_sh_and_reconciles() {
    for point in ["before_commit", "after_commit"] {
        let (root, runtime, request) = fixture();
        let root = std::mem::ManuallyDrop::new(root);
        eprintln!(
            "3c3 retained-on-failure root={} runtime-fault={point}",
            root.path().display()
        );
        let instance: String = db(root.path())
            .query_row(
                "SELECT instance_id FROM business_participants WHERE state='active'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        runtime.test_close_commit_fault(point);
        assert!(runtime.shutdown().is_err());
        assert!(
            runtime.test_resource_state().1,
            "unknown commit retains original SH"
        );
        assert!(
            acquire_exclusive_gate(root.path()).is_err(),
            "OS EX cannot pass retained runtime SH"
        );
        assert!(runtime.service().is_err());
        let target = late_coordinator(root.path(), &request);
        let before =
            participant_close::history_binding(&db(root.path()), &target.fence.operation).unwrap();
        assert!(
            runtime.shutdown().is_ok(),
            "same runtime must reconcile frozen none intent despite newly observed session"
        );
        let resources = runtime.test_resource_state();
        assert!(
            !resources.0 && !resources.1 && !resources.2 && !resources.3,
            "shutdown closes service/SH/participant/watcher"
        );
        let ack: Option<String> = db(root.path()).query_row("SELECT state FROM maintenance_participant_acks WHERE operation_id=?1 AND instance_id=?2",params![target.fence.operation,instance],|r|r.get(0)).optional().unwrap();
        if point == "before_commit" {
            assert_eq!(ack.as_deref(), Some("closed"));
        } else {
            assert!(
                ack.is_none(),
                "committed none intent never invents successor ACK"
            );
            assert!(
                before
                    == participant_close::history_binding(
                        &db(root.path()),
                        &target.fence.operation
                    )
                    .unwrap(),
                "committed intent does not mutate successor authority"
            );
        }
        let ex = acquire_exclusive_gate(root.path()).unwrap();
        drop(ex);
        drop(target);
        drop(runtime);
        drop(std::mem::ManuallyDrop::into_inner(root));
    }
}

#[test]
fn late_close_3c3_runtime_mixed_unknown_keeps_original_sh_and_authority() {
    let (root, runtime, request) = fixture();
    let root = std::mem::ManuallyDrop::new(root);
    eprintln!(
        "3c3 retained-on-failure root={} runtime-mixed",
        root.path().display()
    );
    let instance: String = db(root.path())
        .query_row(
            "SELECT instance_id FROM business_participants WHERE state='active'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    runtime.test_close_commit_fault("before_commit");
    let target = late_coordinator(root.path(), &request);
    assert!(runtime.shutdown().is_err());
    let c = db(root.path());
    c.execute("UPDATE maintenance_participant_acks SET state='closed',inflight_count=0,close_ack_at='synthetic-mixed' WHERE operation_id=?1 AND instance_id=?2", params![target.fence.operation, instance]).unwrap();
    let before = close_history_evidence(root.path(), &target.fence.operation);
    assert!(
        runtime.shutdown().is_err(),
        "mixed proof must remain unknown"
    );
    let resources = runtime.test_resource_state();
    assert!(
        resources.0 && resources.1 && !resources.3 && resources.4 == 0 && resources.5,
        "original participant/SH retained, service closed, shutdown wins"
    );
    assert!(runtime.service().is_err());
    assert!(
        acquire_exclusive_gate(root.path()).is_err(),
        "mixed proof never releases original OS SH"
    );
    assert!(
        before == close_history_evidence(root.path(), &target.fence.operation),
        "mixed proof never repairs authority"
    );
    drop(c);
    drop(target);
    drop(runtime);
    drop(std::mem::ManuallyDrop::into_inner(root));
}

fn close_history_evidence(root: &Path, op: &str) -> (Vec<Vec<rusqlite::types::Value>>, Vec<u8>) {
    let c = db(root);
    let mut evidence = participant_close::history_binding(&c, op).unwrap();
    let mut statement = c
        .prepare(
            "SELECT * FROM maintenance_participant_acks WHERE operation_id=?1 ORDER BY instance_id",
        )
        .unwrap();
    let columns = statement.column_count();
    evidence.extend(
        statement
            .query_map([op], |row| {
                (0..columns)
                    .map(|i| row.get(i))
                    .collect::<Result<Vec<rusqlite::types::Value>, _>>()
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap(),
    );
    let marker = fs::read(marker_path(&root.join("protection"), op)).unwrap_or_default();
    (evidence, marker)
}

#[test]
fn late_close_3c3_chain_and_unknown_intent_reselection_are_exact() {
    for scenario in [
        "chain_current",
        "none_committed",
        "none_uncommitted",
        "target_committed_terminal",
        "target_uncommitted_terminal",
    ] {
        let (root, runtime, request) = fixture();
        let root = std::mem::ManuallyDrop::new(root);
        eprintln!(
            "3c3 retained-on-failure root={} scenario={scenario}",
            root.path().display()
        );
        runtime.shutdown().unwrap();
        let shared = File::open(root.path().join("data/.business-write-gate")).unwrap();
        shared.try_lock_shared().unwrap();
        let pid = std::process::id() as i64;
        let participant = BusinessParticipantV1 {
            instance_id: Uuid::new_v4().to_string(),
            process_kind: "gui".into(),
            process_id: pid,
            process_start_nonce: process_start_nonce(pid as i32).unwrap(),
        };
        register_business_participant(root.path(), &participant).unwrap();
        let peer = BusinessParticipantV1 {
            instance_id: Uuid::new_v4().to_string(),
            ..participant.clone()
        };
        register_business_participant(root.path(), &peer).unwrap();
        let mut history = Vec::new();
        for _ in 0..2 {
            let mut owner = late_coordinator(root.path(), &request);
            old_requested(root.path(), &owner.fence.operation);
            owner.test_elapsed_adoption_wait();
            assert!(owner.abort_timed_out().unwrap());
            history.push(owner.fence.operation.clone());
        }
        let historical_evidence: Vec<_> = history
            .iter()
            .map(|op| close_history_evidence(root.path(), op))
            .collect();
        let mut target = if scenario.starts_with("target") || scenario == "chain_current" {
            Some(late_coordinator(root.path(), &request))
        } else {
            None
        };
        let mut intent = None;
        let failed_at =
            if scenario.ends_with("uncommitted") || scenario == "target_uncommitted_terminal" {
                "before_commit"
            } else {
                "after_commit"
            };
        let first = participant_close::close(
            root.path(),
            &participant,
            Some(&history[0]),
            1,
            &mut intent,
            &mut |point| {
                if scenario != "chain_current" && point == failed_at {
                    Err(err(
                        ErrorCode::ResultUnknown,
                        "synthetic close acknowledgement unavailable",
                    ))
                } else {
                    Ok(())
                }
            },
        );
        assert_eq!(first.is_ok(), scenario == "chain_current");
        if scenario == "none_committed" || scenario == "none_uncommitted" {
            target = Some(late_coordinator(root.path(), &request));
        }
        if scenario.starts_with("target") {
            let current = target.as_mut().unwrap();
            // The independently frozen living peer still lacks ACK;
            // this intent may already have closed its own target ACK.
            old_requested(root.path(), &current.fence.operation);
            current.test_elapsed_adoption_wait();
            assert!(current.abort_timed_out().unwrap());
            history.push(current.fence.operation.clone());
            target = Some(late_coordinator(root.path(), &request));
        }
        participant_close::close(
            root.path(),
            &participant,
            Some(&history[0]),
            1,
            &mut intent,
            &mut |_| Ok(()),
        )
        .unwrap();
        let closed: bool=db(root.path()).query_row("SELECT state='closed' AND closed_at IS NOT NULL FROM business_participants WHERE instance_id=?1",[&participant.instance_id],|r|r.get(0)).unwrap();
        assert!(closed);
        for operation in &history[..2] {
            let unchanged: bool=db(root.path()).query_row("SELECT state='draining' AND close_ack_at IS NULL FROM maintenance_participant_acks WHERE operation_id=?1 AND instance_id=?2",params![operation,participant.instance_id],|r|r.get(0)).unwrap();
            assert!(unchanged, "historical abort ACK must remain untouched");
        }
        for (op, before) in history[..2].iter().zip(&historical_evidence) {
            assert!(
                *before == close_history_evidence(root.path(), op),
                "all historical receipt/attempt/session/audit/ACK/marker evidence remains exact"
            );
        }
        if let Some(target) = target {
            let expected =
                if scenario == "none_committed" || scenario == "target_committed_terminal" {
                    "absent"
                } else {
                    "closed"
                };
            let state: Option<String>=db(root.path()).query_row("SELECT state FROM maintenance_participant_acks WHERE operation_id=?1 AND instance_id=?2",params![target.fence.operation,participant.instance_id],|r|r.get(0)).optional().unwrap();
            assert_eq!(state.as_deref().unwrap_or("absent"), expected);
        }
        drop(shared);
        drop(runtime);
        drop(std::mem::ManuallyDrop::into_inner(root));
    }
}

#[test]
fn late_close_3c3_unknown_mixed_and_identity_evidence_never_reselects() {
    for scenario in ["mixed", "registered", "history"] {
        let (root, runtime, request) = fixture();
        let root = std::mem::ManuallyDrop::new(root);
        eprintln!(
            "3c3 retained-on-failure root={} scenario={scenario}",
            root.path().display()
        );
        runtime.shutdown().unwrap();
        let pid = std::process::id() as i64;
        let p = BusinessParticipantV1 {
            instance_id: Uuid::new_v4().to_string(),
            process_kind: "gui".into(),
            process_id: pid,
            process_start_nonce: process_start_nonce(pid as i32).unwrap(),
        };
        register_business_participant(root.path(), &p).unwrap();
        let mut old = late_coordinator(root.path(), &request);
        old_requested(root.path(), &old.fence.operation);
        old.test_elapsed_adoption_wait();
        assert!(old.abort_timed_out().unwrap());
        let target = late_coordinator(root.path(), &request);
        let mut intent = None;
        assert!(participant_close::close(
            root.path(),
            &p,
            Some(&old.fence.operation),
            1,
            &mut intent,
            &mut |point| {
                if point == "before_commit" {
                    Err(err(ErrorCode::ResultUnknown, "synthetic unknown close"))
                } else {
                    Ok(())
                }
            }
        )
        .is_err());
        let c = db(root.path());
        match scenario {
            "mixed" => {
                c.execute("UPDATE maintenance_participant_acks SET state='closed',inflight_count=0,close_ack_at='fixture' WHERE operation_id=?1 AND instance_id=?2", params![target.fence.operation, p.instance_id]).unwrap();
            }
            "registered" => {
                c.execute("UPDATE business_participants SET registered_at='different-round' WHERE instance_id=?1", [&p.instance_id]).unwrap();
            }
            "history" => {
                c.execute(
                    "UPDATE protection_audit SET impact_canonical='{}' WHERE operation_id=?1",
                    [&old.fence.operation],
                )
                .unwrap();
            }
            _ => unreachable!(),
        }
        let before = participant_close::history_binding(&c, &target.fence.operation).unwrap();
        assert!(participant_close::close(
            root.path(),
            &p,
            Some(&old.fence.operation),
            1,
            &mut intent,
            &mut |_| Ok(())
        )
        .is_err());
        assert!(
            before == participant_close::history_binding(&c, &target.fence.operation).unwrap(),
            "unknown close must not mutate target authority"
        );
        assert!(
            intent.is_some(),
            "unknown intent remains owned rather than discarded"
        );
        drop(c);
        drop(target);
        drop(old);
        drop(runtime);
        drop(std::mem::ManuallyDrop::into_inner(root));
    }
}

#[test]
fn live_missing_ack_timeout_is_fenced_and_has_no_file_effects() {
    let (root, runtime, request) = fixture();
    let pid = std::process::id() as i64;
    db(root.path()).execute("INSERT INTO business_participants VALUES('synthetic-unresponsive','mcp',?1,?2,'active','fixture',NULL)",params![pid,process_start_nonce(pid as i32).unwrap()]).unwrap();
    let mut coordinator = runtime
        .service()
        .unwrap()
        .detach_restore(&request, "local_ui")
        .unwrap();
    old_requested(root.path(), &request.operation_id);
    assert_eq!(
        coordinator.try_exclusive().unwrap(),
        DrainProgress::WaitingForParticipants
    );
    coordinator.test_elapsed_adoption_wait();
    assert!(coordinator.abort_timed_out().unwrap());
    assert!(active_maintenance_operation(root.path()).unwrap().is_none());
    let result: (String, String) = db(root.path())
        .query_row(
            "SELECT outcome,error_code FROM protection_operations WHERE operation_id=?1",
            [&request.operation_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(
        result,
        ("explicit_failed".into(), "write_drain_failed".into())
    );
    assert!(fs::read_dir(root.path().join("data")).unwrap().all(|f| !f
        .unwrap()
        .file_name()
        .to_string_lossy()
        .starts_with(".restore-")));
    assert!(
        coordinator.renew().is_err(),
        "terminal operation never renews"
    );
    runtime.shutdown().unwrap();
}

#[test]
fn real_process_identity_same_pid_is_alive_and_reused_nonce_is_dead() {
    let pid = std::process::id() as i64;
    let nonce = process_start_nonce(pid as i32).unwrap();
    assert!(!proven_dead(pid, &nonce));
    assert!(proven_dead(pid, "0,0"));
    assert!(!proven_dead(-1, "0,0"));
    let first = clock().unwrap();
    let second = clock().unwrap();
    assert_eq!(first.boot, second.boot);
    assert!(second.ns >= first.ns);
}

#[test]
fn br23_clock_operation_overflow_and_failed_read_never_authorize_wait() {
    let now = clock().unwrap();
    let fence = fresh_fence(Uuid::new_v4().to_string(), 1, &now).unwrap();
    let mut wait = AdoptionWait::new(&fence).unwrap();
    let mut wrong = fence.clone();
    wrong.operation = Uuid::new_v4().to_string();
    assert!(wait.ready(&wrong, &now).is_err());
    wait.started_ns = i64::MIN;
    assert!(wait
        .ready(
            &fence,
            &Clock {
                boot: now.boot.clone(),
                ns: i64::MAX
            }
        )
        .is_err());
    assert!(
        fresh_fence(
            Uuid::new_v4().to_string(),
            1,
            &Clock {
                boot: now.boot.clone(),
                ns: i64::MAX
            }
        )
        .is_err(),
        "deadline overflow must fail closed"
    );
    let mut evaluated = false;
    let failed_read: Result<Clock, WorkbenchError> =
        Err(storage("synthetic continuous clock read failure"));
    assert!(failed_read
        .and_then(|sample| {
            evaluated = true;
            wait.ready(&fence, &sample)
        })
        .is_err());
    assert!(
        !evaluated,
        "clock read error cannot use a fallback sample or authorize timeout"
    );
}

#[test]
fn leader_3c3_wall_clock_alone_never_authorizes_abort() {
    let (root, runtime, request) = fixture();
    let root = std::mem::ManuallyDrop::new(root);
    eprintln!(
        "3c3 retained-on-failure root={} scenario=wall-only",
        root.path().display()
    );
    let pid = std::process::id() as i64;
    db(root.path()).execute("INSERT INTO business_participants VALUES('clock-unresponsive','mcp',?1,?2,'active','fixture',NULL)",params![pid,process_start_nonce(pid as i32).unwrap()]).unwrap();
    let mut coordinator = runtime
        .service()
        .unwrap()
        .detach_restore(&request, "local_ui")
        .unwrap();
    old_requested(root.path(), &request.operation_id);
    assert!(
        !coordinator.abort_timed_out().unwrap(),
        "wall-clock age alone cannot shorten this owner's wait"
    );
    // Nonterminal fixture deliberately remains closed; dropping the
    // process-local objects is not a graceful ACK or an operation abort.
    drop(coordinator);
    drop(runtime);
    drop(std::mem::ManuallyDrop::into_inner(root));
}

#[test]
fn death_3c3_invalid_persistent_start_is_never_proven_dead() {
    let pid = std::process::id() as i64;
    for invalid in ["bad", "", "01,0", "1,1000000", "-1,0", "1,0,0", "1, 0"] {
        assert!(
            !proven_dead(pid, invalid),
            "invalid persistent start must be uncertain"
        );
    }
}

#[test]
fn death_3c3_probe_evidence_is_fail_closed_and_canonical() {
    let n = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
    for errno in [0, libc::ESRCH, libc::EPERM, libc::EIO, libc::EINVAL] {
        assert_eq!(
            death_evidence(1, "10,20", 0, n, errno, None),
            matches!(errno, 0 | libc::ESRCH)
        );
    }
    assert!(!death_evidence(1, "10,20", n, n, 0, Some((10, 20))));
    assert!(death_evidence(1, "10,20", n, n, 0, Some((11, 20))));
    for read in [-1, 1, n - 1, n + 1] {
        assert!(!death_evidence(1, "10,20", read, n, 0, Some((11, 20))));
    }
    for pid in [-1, 0, i64::MAX] {
        assert!(!death_evidence(pid, "10,20", 0, n, libc::ESRCH, None));
    }
    for bad in ["bad", "01,0", "1,1000000", "18446744073709551616,0"] {
        assert!(!death_evidence(1, bad, 0, n, 0, None));
    }
    assert!(!death_evidence(1, "10,20", n, n, 0, Some((11, 1_000_000))));
}

#[test]
fn leader_3c3_dual_clock_wait_is_owner_bound_and_takeover_restarts_it() {
    let (root, runtime, request) = fixture();
    let root = std::mem::ManuallyDrop::new(root);
    eprintln!(
        "3c3 retained-on-failure root={} scenario=owner-clock",
        root.path().display()
    );
    let pid = std::process::id() as i64;
    db(root.path()).execute("INSERT INTO business_participants VALUES('clock-peer','mcp',?1,?2,'active','fixture',NULL)",params![pid,process_start_nonce(pid as i32).unwrap()]).unwrap();
    let mut old = runtime
        .service()
        .unwrap()
        .detach_restore(&request, "local_ui")
        .unwrap();
    let begin = old.adoption_wait.started_ns;
    old.renew().unwrap();
    assert_eq!(
        begin, old.adoption_wait.started_ns,
        "renew must not reset adoption wait"
    );
    old.test_elapsed_adoption_wait();
    // continuous age alone also cannot authorize a timeout.
    db(root.path()).execute("UPDATE maintenance_sessions SET requested_at='2099-01-01T00:00:00Z' WHERE operation_id=?1",[&request.operation_id]).unwrap();
    assert!(!old.abort_timed_out().unwrap());
    old_requested(root.path(), &request.operation_id);
    let mut wrong = clock().unwrap();
    wrong.boot = Uuid::new_v4().to_string();
    assert!(old.adoption_wait.ready(&old.fence, &wrong).is_err());
    let mut wrong_fence = old.fence.clone();
    wrong_fence.epoch += 1;
    assert!(old
        .adoption_wait
        .ready(&wrong_fence, &clock().unwrap())
        .is_err());
    wrong_fence = old.fence.clone();
    wrong_fence.token = Uuid::new_v4().to_string();
    assert!(old
        .adoption_wait
        .ready(&wrong_fence, &clock().unwrap())
        .is_err());
    wrong = clock().unwrap();
    wrong.ns = old.adoption_wait.started_ns - 1;
    assert!(old.adoption_wait.ready(&old.fence, &wrong).is_err());
    expire(root.path(), &request.operation_id);
    let mut winner = RestoreCoordinator::take_over(root.path(), &request.operation_id).unwrap();
    assert!(
        old.abort_timed_out().is_err(),
        "old epoch never writes timeout terminal"
    );
    assert!(
        !winner.abort_timed_out().unwrap(),
        "new owner does not inherit old waiting age"
    );
    winner.test_elapsed_adoption_wait();
    assert!(winner.abort_timed_out().unwrap());
    runtime.shutdown().unwrap();
    drop(old);
    drop(winner);
    drop(runtime);
    drop(std::mem::ManuallyDrop::into_inner(root));
}

#[test]
fn checkpoint_busy_is_not_a_durable_checkpoint() {
    let (root, runtime, _) = fixture();
    let store = ProtectionStore::open(root.path()).unwrap();
    store.connection.busy_timeout(Duration::ZERO).unwrap();
    let reader = db(root.path());
    reader
        .execute_batch("BEGIN; SELECT * FROM protection_metadata;")
        .unwrap();
    store
        .connection
        .execute(
            "UPDATE protection_metadata SET catalog_version=catalog_version+1",
            [],
        )
        .unwrap();
    assert!(checkpoint(&store.connection, &store.root).is_err());
    reader.execute_batch("ROLLBACK").unwrap();
    checkpoint(&store.connection, &store.root).unwrap();
    runtime.shutdown().unwrap();
}

#[test]
fn br23_boot_change_live_unexpired_owner_dual_os_contenders_still_keep_gate_closed() {
    let (root, runtime, request) = fixture();
    let root = std::mem::ManuallyDrop::new(root);
    eprintln!(
        "BR23 retained-on-failure root={} boot-change",
        root.path().display()
    );
    let mut old = runtime
        .service()
        .unwrap()
        .detach_restore(&request, "local_ui")
        .unwrap();
    let (before, state) = read_fence(&db(root.path()), &request.operation_id).unwrap();
    assert_eq!(state, "coordinator_detached");
    assert!(
        !proven_dead(before.pid, &before.start),
        "old owner is genuinely alive"
    );
    assert!(
        before.deadline > clock().unwrap().ns,
        "eligibility is not lease expiry"
    );
    let different_boot = Uuid::new_v4().to_string();
    assert_ne!(different_boot, before.boot);
    assert_eq!(
        Uuid::parse_str(&different_boot).unwrap().to_string(),
        different_boot
    );
    db(root.path())
        .execute(
            "UPDATE maintenance_sessions SET leader_boot_id=?1 WHERE operation_id=?2",
            params![different_boot, request.operation_id],
        )
        .unwrap();
    run_epoch_contenders(root.path(), "race", true);
    assert!(
        before.deadline > clock().unwrap().ns,
        "entire election completed before old lease expiry"
    );
    assert!(
        !proven_dead(before.pid, &before.start),
        "old owner remained alive throughout election"
    );
    let (after, state) = read_fence(&db(root.path()), &request.operation_id).unwrap();
    assert_eq!(after.epoch, before.epoch + 1);
    assert_eq!(after.boot, clock().unwrap().boot);
    assert_eq!(state, "coordinator_detached");
    assert!(
        old.renew().is_err(),
        "changed epoch/boot fences live old owner"
    );
    assert!(runtime.service().is_err());
    let probe = switch_process(root.path(), "probe_blocked")
        .output()
        .unwrap();
    save_child_output(root.path(), "boot-mcp-probe", &probe);
    assert!(probe.status.success());
    let effects:(i64,i64,i64)=db(root.path()).query_row("SELECT (SELECT count(*) FROM protection_audit WHERE operation_id=?1),(SELECT count(*) FROM backup_artifacts WHERE purpose_operation_id=?1),(SELECT count(*) FROM maintenance_sessions WHERE operation_id=?1 AND state IN('committed','rolled_back'))",[&request.operation_id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();
    assert_eq!(
        effects,
        (0, 0, 0),
        "boot eligibility never publishes terminal or starts restore side effects"
    );
    runtime.shutdown().unwrap();
    drop(old);
    drop(runtime);
    drop(std::mem::ManuallyDrop::into_inner(root));
}

#[test]
fn leader_3c3_four_stages_real_os_contenders_obey_ex_and_epoch() {
    for stage in [
        "requested",
        "coordinator_detached",
        "exclusive",
        "switching",
    ] {
        let (root, runtime, request) = fixture();
        let root = std::mem::ManuallyDrop::new(root);
        eprintln!(
            "3c3 retained-on-failure root={} stage={stage}",
            root.path().display()
        );
        let mut original = if stage == "requested" {
            RestoreCoordinator::prepare(&runtime.service().unwrap(), &request, "local_ui").unwrap()
        } else {
            runtime
                .service()
                .unwrap()
                .detach_restore(&request, "local_ui")
                .unwrap()
        };
        if matches!(stage, "exclusive" | "switching") {
            original.drain().unwrap();
        }
        if stage == "switching" {
            original.prepare_safety().unwrap();
            original.prepare_candidate().unwrap();
            original.prepare_switch_ready().unwrap();
            assert!(original
                .switch_once_with_probe(&mut |point| {
                    if point == "switching_directory_fsynced" {
                        Err(err(
                            ErrorCode::ResultUnknown,
                            "synthetic owner paused before rename",
                        ))
                    } else {
                        Ok(())
                    }
                })
                .is_err());
        }
        assert_eq!(
            read_fence(&db(root.path()), &request.operation_id)
                .unwrap()
                .1,
            stage
        );
        let before =
            participant_close::history_binding(&db(root.path()), &request.operation_id).unwrap();
        // A living, unexpired owner cannot be displaced at any stage.
        run_epoch_contenders(root.path(), "unexpired", false);
        assert!(
            before
                == participant_close::history_binding(&db(root.path()), &request.operation_id)
                    .unwrap(),
            "unexpired contenders must not mutate authority"
        );
        expire(root.path(), &request.operation_id);
        if matches!(stage, "exclusive" | "switching") {
            let expired =
                participant_close::history_binding(&db(root.path()), &request.operation_id)
                    .unwrap();
            // Even expired eligibility cannot bypass this owner's EX.
            run_epoch_contenders(root.path(), "held", false);
            assert!(
                expired
                    == participant_close::history_binding(&db(root.path()), &request.operation_id)
                        .unwrap(),
                "EX-busy contenders must not mutate authority"
            );
            original.exclusive.take();
        }
        run_epoch_contenders(root.path(), "race", true);
        assert_eq!(
            read_fence(&db(root.path()), &request.operation_id)
                .unwrap()
                .0
                .epoch,
            2
        );
        assert!(original.renew().is_err());
        let c = db(root.path());
        let counts: (i64,i64,i64) = c.query_row("SELECT (SELECT count(*) FROM protection_operations WHERE capability='RestoreBackupV1'),(SELECT count(*) FROM protection_audit WHERE operation_id=?1),(SELECT count(*) FROM maintenance_sessions WHERE state IN('committed','rolled_back'))", [&request.operation_id], |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();
        assert_eq!(
            counts,
            (1, 0, 0),
            "contenders never manufacture a terminal or second operation"
        );
        let path = root.path().to_path_buf();
        let opened = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = opened.clone();
        let probe = BusinessRuntime::start_lazy(path.clone(), "mcp", move || {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            StoreBootstrap::open_d2_at_root(&path)
        });
        assert!(probe.is_err(), "election alone never opens business");
        assert_eq!(opened.load(std::sync::atomic::Ordering::SeqCst), 0);
        drop(c);
        drop(original);
        drop(runtime);
        drop(std::mem::ManuallyDrop::into_inner(root));
    }
}

fn run_epoch_contenders(root: &Path, round: &str, winner: bool) {
    let mut children = Vec::new();
    for _ in 0..2 {
        let child = switch_process(root, "epoch_3c3_contender")
            .env("JISI_3C3_ROUND", round)
            .spawn()
            .unwrap();
        wait_switch_file(&root.join(format!("{round}-ready-{}", child.id())));
        children.push(child);
    }
    fs::write(root.join(format!("{round}-go")), b"go").unwrap();
    for child in &children {
        wait_switch_file(&root.join(format!("{round}-result-{}", child.id())));
    }
    fs::write(root.join(format!("{round}-release")), b"release").unwrap();
    let mut winners = 0;
    for child in children {
        let pid = child.id();
        let output = child.wait_with_output().unwrap();
        // Save both streams before any assertion, including first failure.
        fs::write(root.join(format!("{round}-stdout-{pid}")), &output.stdout).unwrap();
        fs::write(root.join(format!("{round}-stderr-{pid}")), &output.stderr).unwrap();
        assert!(
            output.status.success(),
            "3c3 child {pid}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        winners +=
            usize::from(fs::read(root.join(format!("{round}-result-{pid}"))).unwrap() == b"winner");
    }
    assert_eq!(winners, usize::from(winner));
}

#[test]
fn requested_double_contenders_only_one_epoch_writer_wins() {
    let (root, runtime, request) = fixture();
    let mut original = runtime
        .service()
        .unwrap()
        .detach_restore(&request, "local_ui")
        .unwrap();
    await_closed(root.path(), &request.operation_id);
    expire(root.path(), &request.operation_id);
    let barrier = Arc::new(std::sync::Barrier::new(3));
    let mut threads = Vec::new();
    for _ in 0..2 {
        let path = root.path().to_path_buf();
        let op = request.operation_id.clone();
        let ready = Arc::clone(&barrier);
        threads.push(std::thread::spawn(move || {
            ready.wait();
            RestoreCoordinator::take_over(&path, &op)
        }));
    }
    barrier.wait();
    let winners: Vec<_> = threads
        .into_iter()
        .filter_map(|t| t.join().unwrap().ok())
        .collect();
    assert_eq!(winners.len(), 1);
    assert_eq!(
        read_fence(&db(root.path()), &request.operation_id)
            .unwrap()
            .0
            .epoch,
        2
    );
    assert!(original.renew().is_err());
    drop(winners);
    runtime.shutdown().unwrap();
}

#[test]
fn prepared_before_detach_failure_recovers_only_the_original_operation() {
    let (root, runtime, request) = fixture();
    let lease = runtime.service().unwrap();
    let original = RestoreCoordinator::prepare(&lease, &request, "local_ui").unwrap();
    assert_eq!(
        read_fence(&db(root.path()), &request.operation_id)
            .unwrap()
            .1,
        "requested"
    );
    expire(root.path(), &request.operation_id);
    drop(original); // lost response/owner before durable detach, no implicit rollback
    let mut recovered = RestoreCoordinator::take_over(root.path(), &request.operation_id).unwrap();
    assert!(
        recovered.try_exclusive().is_err(),
        "durable detach is mandatory"
    );
    drop(lease);
    recovered.detach().unwrap();
    assert_eq!(recovered.drain().unwrap(), DrainProgress::Exclusive);
    assert_eq!(
        db(root.path())
            .query_row("SELECT count(*) FROM restore_attempts", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert_eq!(
        db(root.path())
            .query_row("SELECT count(*) FROM maintenance_sessions", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert_eq!(
        read_fence(&db(root.path()), &request.operation_id)
            .unwrap()
            .0
            .epoch,
        2
    );
    drop(recovered);
    runtime.shutdown().unwrap();
}

const SWITCH_CRASH_POINTS: &[&str] = &[
    "before_switching_commit",
    "switching_committed",
    "switching_checkpointed",
    "switching_main_fsynced",
    "switching_directory_fsynced",
    "switch_candidate_fsynced",
    "before_live_rename",
    "live_replace_fenced",
    "live_renamed",
    "before_switched_live_fsync",
    "switched_live_fsynced",
    "before_switched_parent_fsync",
    "switched_parent_fsynced",
    "switched_journal_created",
    "switched_journal_written",
    "switched_journal_file_fsynced",
    "before_switched_journal_publish",
    "switched_journal_published",
    "switched_journal_final_fsynced",
    "switched_journal_directory_fsynced",
    "before_switched_receipt_commit",
    "switched_receipt_committed",
    "switched_receipt_checkpointed",
    "switched_receipt_main_fsynced",
    "switched_receipt_directory_fsynced",
];

fn switch_process(root: &Path, mode: &str) -> std::process::Command {
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            "data::protection::restore_coordination::tests::isolated_participant_process",
            "--ignored",
            "--nocapture",
        ])
        .env("JISI_COORDINATOR_FIXTURE_ROOT", root)
        .env("JISI_COORDINATOR_FIXTURE_MODE", mode)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    command
}

fn wait_switch_file(path: &Path) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !path.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "peer barrier not reached: {}",
            path.display()
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn record_switch_attempt(root: &Path, point: &str) {
    if point == "before_live_rename" {
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(root.join("switch-attempts"))
            .unwrap();
        writeln!(file, "{}", std::process::id()).unwrap();
        file.sync_all().unwrap();
    }
}

#[test]
fn switch_2b3a_real_crash_barriers_dual_contenders_and_new_mcp_never_open() {
    for barrier in SWITCH_CRASH_POINTS {
        let (root, runtime, request, mut coordinator) = journal_fixture();
        coordinator.prepare_switch_ready().unwrap();
        let ready = journal::read(root.path(), &request.operation_id).unwrap();
        let safety_path = root
            .path()
            .join("protection/backups")
            .join(&ready.safety_backup_id)
            .join("business.sqlite3");
        let safety = fs::read(&safety_path).unwrap();
        drop(coordinator);
        expire(root.path(), &request.operation_id);
        let crashed = switch_process(root.path(), "switch_crash")
            .env("JISI_SWITCH_CRASH_POINT", barrier)
            .output()
            .unwrap();
        assert_eq!(
            crashed.status.code(),
            Some(86),
            "{barrier}: {} {}",
            String::from_utf8_lossy(&crashed.stdout),
            String::from_utf8_lossy(&crashed.stderr)
        );
        let a = switch_process(root.path(), "switch_contender")
            .spawn()
            .unwrap();
        let b = switch_process(root.path(), "switch_contender")
            .spawn()
            .unwrap();
        for pid in [a.id(), b.id()] {
            wait_switch_file(&root.path().join(format!("switch-ready-{pid}")));
        }
        fs::write(root.path().join("switch-go"), b"go").unwrap();
        for pid in [a.id(), b.id()] {
            wait_switch_file(&root.path().join(format!("switch-result-ready-{pid}")));
        }
        // Winner still owns EX; the losing process cannot steal it
        // even if a scheduler pause consumes the winner's lease.
        let results = [a.id(), b.id()].map(|pid| {
            fs::read_to_string(root.path().join(format!("switch-result-{pid}"))).unwrap()
        });
        assert_eq!(
            results.iter().filter(|s| s.starts_with("winner:")).count(),
            1,
            "{barrier}: {results:?}"
        );
        assert_eq!(results.iter().filter(|s| s.as_str() == "loser").count(), 1);
        let old_expected = matches!(
            *barrier,
            "switching_committed"
                | "switching_checkpointed"
                | "switching_main_fsynced"
                | "switching_directory_fsynced"
                | "before_live_rename"
                | "switch_candidate_fsynced"
                | "live_replace_fenced"
        );
        assert!(
            results.iter().any(|value| value
                == if old_expected {
                    "winner:OldUnswitched"
                } else {
                    "winner:Switched"
                }),
            "{barrier}: {results:?}"
        );
        let observed =
            candidate::open_immutable(&root.path().join("data/workbench.sqlite3")).unwrap();
        assert_eq!(
            snapshot_facts(&observed).unwrap().generation,
            if old_expected {
                ready.old_generation.clone()
            } else {
                ready.candidate_generation.clone()
            }
        );
        drop(observed);
        let probe = switch_process(root.path(), "journal_probe_startup")
            .output()
            .unwrap();
        assert!(
            probe.status.success(),
            "{barrier}: {}",
            String::from_utf8_lossy(&probe.stderr)
        );
        let current = read_fence(&db(root.path()), &request.operation_id).unwrap();
        assert_eq!(current.0.epoch, 3);
        assert_eq!(current.1, "switching");
        let attempts = fs::read_to_string(root.path().join("switch-attempts")).unwrap_or_default();
        assert!(
            attempts.lines().count() <= 1,
            "{barrier}: duplicate rename attempt"
        );
        assert_eq!(fs::read(&safety_path).unwrap(), safety);
        assert_eq!(
            db(root.path())
                .query_row(
                    "SELECT outcome FROM protection_operations WHERE operation_id=?1",
                    [&request.operation_id],
                    |r| r.get::<_, String>(0)
                )
                .unwrap(),
            "prepared"
        );
        fs::write(root.path().join("switch-release"), b"release").unwrap();
        for child in [a, b] {
            let output = child.wait_with_output().unwrap();
            assert!(
                output.status.success(),
                "{barrier}: {} {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        assert_journal_startup_blocked(root.path());
        runtime.shutdown().unwrap();
    }
}

#[test]
fn switch_2b3a_wrong_lock_primitive_and_shared_upgrade_do_not_authorize_switch() {
    use std::os::fd::AsRawFd;
    let (root, runtime, request, mut coordinator) = journal_fixture();
    coordinator.prepare_switch_ready().unwrap();
    coordinator.exclusive.take();
    let path = root.path().join("data/.business-write-gate");
    let wrong = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    let mut lock: libc::flock = unsafe { std::mem::zeroed() };
    lock.l_type = libc::F_WRLCK as i16;
    lock.l_whence = libc::SEEK_SET as i16;
    assert_eq!(
        unsafe { libc::fcntl(wrong.as_raw_fd(), libc::F_SETLK, &lock) },
        0,
        "isolated negative-control record lock"
    );
    assert!(
        coordinator.switch_once().is_err(),
        "a record lock cannot supply the missing independent EX"
    );
    // POSIX record locks are process-owned: closing another FD for
    // this inode releases them while the original FD remains open.
    drop(File::open(&path).unwrap());
    let proof = acquire_exclusive_gate(root.path()).unwrap();
    drop(proof);
    drop(wrong);
    let shared = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    assert_eq!(
        unsafe { libc::flock(shared.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) },
        0
    );
    expire(root.path(), &request.operation_id);
    assert!(RestoreCoordinator::take_over(root.path(), &request.operation_id).is_err());
    assert!(coordinator.switch_once().is_err());
    assert_eq!(
        unsafe { libc::flock(shared.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
        0,
        "negative control: kernel permits prohibited in-place upgrade"
    );
    assert!(RestoreCoordinator::take_over(root.path(), &request.operation_id).is_err());
    assert_eq!(
        read_fence(&db(root.path()), &request.operation_id)
            .unwrap()
            .0
            .epoch,
        1
    );
    assert_eq!(
        journal::read(root.path(), &request.operation_id)
            .unwrap()
            .state,
        journal::State::SwitchReady
    );
    drop(shared);
    drop(coordinator);
    runtime.shutdown().unwrap();
}

fn child(root: &Path, mode: &str) -> Phase1Peer {
    child_with_readiness(
        root,
        mode,
        Duration::from_secs(5),
        || root.join("participant-ready").exists(),
        |_| {},
    )
}

fn child_with_readiness(
    root: &Path,
    mode: &str,
    timeout: Duration,
    ready: impl Fn() -> bool,
    spawned: impl FnOnce(u32),
) -> Phase1Peer {
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            "data::protection::restore_coordination::tests::isolated_participant_process",
            "--ignored",
            "--nocapture",
        ])
        .env("JISI_COORDINATOR_FIXTURE_ROOT", root)
        .env("JISI_COORDINATOR_FIXTURE_MODE", mode)
        .stdout(std::process::Stdio::null());
    if root.join("phase1-diagnostic.enabled").is_file() {
        for (suffix, is_stdout) in [("stdout", true), ("stderr", false)] {
            let file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(root.join(format!("phase1-child-{mode}.{suffix}")))
                .unwrap();
            if is_stdout {
                command.stdout(file);
            } else {
                command.stderr(file);
            }
        }
    }
    let process = Phase1Peer(command.spawn().unwrap());
    spawned(process.id());
    let deadline = std::time::Instant::now() + timeout;
    while !ready() {
        assert!(
            std::time::Instant::now() < deadline,
            "isolated peer did not become ready"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    process
}

// Never run by the ordinary suite; launched only by isolated tests
// with a precreated, canonical TestStoreRoot inside OS temp.
#[test]
#[ignore]
fn isolated_participant_process() {
    let root = PathBuf::from(
        std::env::var_os("JISI_COORDINATOR_FIXTURE_ROOT").expect("parent fixture required"),
    );
    let canonical = root.canonicalize().unwrap();
    assert!(canonical.starts_with(std::env::temp_dir().canonicalize().unwrap()));
    assert!(root
        .file_name()
        .unwrap()
        .to_string_lossy()
        .starts_with("jisi-d1-"));
    assert!(!fs::symlink_metadata(&root)
        .unwrap()
        .file_type()
        .is_symlink());
    assert!(root.join("protection/protection.sqlite3").is_file());
    let mode = std::env::var("JISI_COORDINATOR_FIXTURE_MODE").unwrap();
    assert!(matches!(
        mode.as_str(),
        "normal"
            | "hold"
            | "candidate_barrier_exit"
            | "journal_barrier_exit"
            | "candidate_asset_barrier_exit"
            | "probe_blocked"
            | "runtime_gui"
            | "runtime_mcp"
            | "candidate_crash_wal"
            | "candidate_crash_fsynced"
            | "candidate_crash_asset_created"
            | "candidate_crash_asset_copied"
            | "journal_crash_reserved"
            | "journal_crash_created"
            | "journal_crash_written"
            | "journal_crash_published"
            | "journal_crash_receipt"
            | "journal_probe_startup"
            | "switch_crash"
            | "switch_contender"
            | "completion_crash"
            | "completion_contender"
            | "rollback_crash"
            | "rollback_contender"
            | "epoch_3c3_contender"
            | "br21_prefix_owner"
            | "br21_prefix_contender"
            | "br21_mcp_admitted"
            | "br14a_abort_exit"
            | "br14a_abort_peer"
            | "br14a_blocked_startup"
            | "br14_live_exit"
            | "br14_more_owner"
    ));
    if mode == "br14_live_exit" {
        let operation = std::env::var("JISI_BR14_OPERATION").unwrap();
        let barrier = std::env::var("JISI_BR14_POINT").unwrap();
        let mut owner = RestoreCoordinator::take_over(&root, &operation).unwrap();
        assert_eq!(owner.drain().unwrap(), DrainProgress::Exclusive);
        owner
            .prepare_safety_with_probe(&mut |point| {
                if point == barrier {
                    write_synced(&root.join("live-exit.reached"), point.as_bytes()).unwrap();
                    std::process::exit(86);
                }
                Ok(())
            })
            .unwrap();
        panic!("live barrier was not reached");
    }
    if mode == "br14_more_owner" {
        let request: CreateManualBackupV1Request =
            serde_json::from_slice(&fs::read(root.join("more-manual-request.json")).unwrap())
                .unwrap();
        let path = root.clone();
        let runtime = BusinessRuntime::start(root.clone(), "mcp", move || {
            StoreBootstrap::open_d2_at_root(&path)
        })
        .unwrap();
        let lease = runtime.service().unwrap();
        assert_eq!(lease.test_inflight(), 1);
        write_synced(&root.join("more-lease-before.json"), b"1").unwrap();
        let result = lease
            .create_manual_backup_v1_for_actor(&request, "br14_synthetic_actor")
            .unwrap();
        write_synced(
            &root.join("more-manual-result.json"),
            &serde_json::to_vec(&result).unwrap(),
        )
        .unwrap();
        drop(lease);
        assert_eq!(runtime.test_resource_state().4, 0);
        write_synced(&root.join("more-lease-after.json"), b"0").unwrap();
        wait_switch_file(&root.join("more-finish"));
        runtime.shutdown().unwrap();
        return;
    }
    if mode == "br14a_blocked_startup" {
        let kind = std::env::var("JISI_BR14A_KIND").unwrap();
        let kind = if kind == "gui" { "gui" } else { "mcp" };
        let opened = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let observer = opened.clone();
        let path = root.clone();
        let result = BusinessRuntime::start_lazy(root.clone(), kind, move || {
            observer.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            StoreBootstrap::open_d2_at_root(&path)
        });
        let denied = matches!(&result, Err(error) if error.code == ErrorCode::RestoreBusy);
        if let Ok(runtime) = result {
            // Force the lazy opener if admission unexpectedly passed.
            let _ = runtime.service();
            runtime.shutdown().unwrap();
        }
        assert_eq!(
            opened.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "business opener must remain zero before publication directory sync"
        );
        assert!(
            denied,
            "startup admitted a still-publishing released marker"
        );
        // Inspect own descriptors, not EX which could collide with a peer.
        br14a_assert_no_business_fds(&root);
        return;
    }
    if mode == "br14a_abort_exit" {
        let request: RestoreBackupV1Request =
            serde_json::from_str(&std::env::var("JISI_BR14A_REQUEST").unwrap()).unwrap();
        let point = std::env::var("JISI_BR14A_POINT").unwrap();
        let path = root.clone();
        let runtime = BusinessRuntime::start(root.clone(), "gui", move || {
            StoreBootstrap::open_d2_at_root(&path)
        })
        .unwrap();
        let mut owner = runtime
            .service()
            .unwrap()
            .detach_restore(&request, "local_ui")
            .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while db(&root).query_row("SELECT count(*) FROM business_participants WHERE process_kind='gui' AND state='active'", [], |r| r.get::<_, i64>(0)).unwrap() != 0 {
                    assert!(std::time::Instant::now() < deadline);
                    std::thread::yield_now();
                }
        old_requested(&root, &request.operation_id);
        owner.test_elapsed_adoption_wait();
        owner
            .abort_timed_out_with_probe(&mut |stage| {
                if stage == point {
                    fs::write(root.join("br14a-exit-stage"), stage.as_bytes()).unwrap();
                    eprintln!(
                        "BR14A_EXIT stage={stage} pid={} root={}",
                        std::process::id(),
                        root.display()
                    );
                    // Real OS exit: no Rust Drop. Not SIGKILL or power loss.
                    std::process::exit(86);
                }
                Ok(())
            })
            .unwrap();
        panic!("abort exit point not reached: {point}");
    }
    if mode == "br14a_abort_peer" {
        let operation = std::env::var("JISI_BR14A_OPERATION").unwrap();
        let kind = std::env::var("JISI_BR14A_KIND").unwrap();
        let pid = std::process::id() as i64;
        let identity = BusinessParticipantV1 {
            instance_id: format!("br14a-{kind}-{pid}"),
            process_kind: kind.clone(),
            process_id: pid,
            process_start_nonce: process_start_nonce(pid as i32).unwrap(),
        };
        // Read-only admission/registration before any business opener.
        let admitted =
            active_maintenance_operation(&root).is_ok_and(|operation| operation.is_none());
        if !admitted {
            assert!(register_business_participant(&root, &identity).is_err());
        }
        fs::write(
            root.join(format!("br14a-{kind}-before")),
            if admitted { "released_view" } else { "closed" },
        )
        .unwrap();
        fs::write(root.join(format!("br14a-{kind}-ready")), b"ready").unwrap();
        br14a_assert_no_business_fds(&root);
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !root.join("br14a-publish-go").exists() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        loop {
            let result = finish_abort_release_with_probe(&root, &operation, &mut |stage| {
                if stage == "abort_marker_renamed" {
                    let mut record = OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(root.join("br14a-logical-publication"))
                        .expect("a second logical release publication is forbidden");
                    record.write_all(kind.as_bytes()).map_err(storage)?;
                }
                if stage == "abort_released_directory_resynced"
                    || stage == "abort_release_directory_fsynced"
                {
                    fs::write(
                        root.join(format!("br14a-{kind}-durable")),
                        operation.as_bytes(),
                    )
                    .map_err(storage)?;
                }
                Ok(())
            });
            if matches!(result, Ok(true)) {
                break;
            }
            br14a_assert_no_business_fds(&root);
            assert!(
                std::time::Instant::now() < deadline,
                "original publication did not converge: {result:?}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        let process_kind = if kind == "gui" { "gui" } else { "mcp" };
        loop {
            let path = root.clone();
            let witness = root.join(format!("br14a-{kind}-durable"));
            let original = operation.clone();
            match BusinessRuntime::start_lazy(root.clone(), process_kind, move || {
                assert_eq!(
                    fs::read_to_string(&witness).unwrap(),
                    original,
                    "business opener requires original-ID durability completion"
                );
                StoreBootstrap::open_d2_at_root(&path)
            }) {
                Ok(runtime) => {
                    let ready = runtime
                        .service()
                        .is_ok_and(|lease| lease.store_generation().is_ok());
                    loop {
                        match runtime.shutdown() {
                            Ok(()) => break,
                            Err(error) => assert_eq!(error.code, ErrorCode::RestoreBusy),
                        }
                        assert!(std::time::Instant::now() < deadline);
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    if ready {
                        break;
                    }
                }
                Err(error) => {
                    assert_eq!(error.code, ErrorCode::RestoreBusy);
                    br14a_assert_no_business_fds(&root);
                }
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
        return;
    }
    if mode == "br21_mcp_admitted" {
        let path = root.clone();
        let runtime = BusinessRuntime::start_lazy(root.clone(), "mcp", move || {
            StoreBootstrap::open_d2_at_root(&path)
        })
        .unwrap();
        assert!(runtime.service().unwrap().store_generation().is_ok());
        runtime.shutdown().unwrap();
        return;
    }
    if mode == "br21_prefix_owner" {
        let point = std::env::var("JISI_BR21_POINT").unwrap();
        assert!(matches!(
            point.as_str(),
            "requested" | "detached" | "ack_before_sh" | "sh_closed" | "exclusive"
        ));
        let request: RestoreBackupV1Request =
            serde_json::from_str(&std::env::var("JISI_BR21_REQUEST").unwrap()).unwrap();
        let path = root.clone();
        let runtime = BusinessRuntime::start(root.clone(), "gui", move || {
            StoreBootstrap::open_d2_at_root(&path)
        })
        .unwrap();
        runtime.test_close_commit_fault("unused"); // deterministic owner, no background close
        let lease = runtime.service().unwrap();
        assert_eq!(lease.test_inflight(), 1);
        if point == "requested" {
            let owner = RestoreCoordinator::prepare(&lease, &request, "local_ui").unwrap();
            assert_eq!(lease.test_inflight(), 1);
            assert!(owner.exclusive.is_none());
            let leader_count: i64 = db(&root)
                .query_row(
                    "SELECT count(*) FROM business_participants WHERE instance_id=?1",
                    [&owner.fence.leader],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(leader_count, 0);
            fs::write(root.join("prefix-facts.json"),serde_json::to_vec(&json!({"inflightBefore":1,"inflightAfter":lease.test_inflight(),"leaderParticipantCount":leader_count,"barrier":point})).unwrap()).unwrap();
            std::process::exit(86);
        }
        let mut owner = lease.detach_restore(&request, "local_ui").unwrap();
        assert_eq!(
            runtime.test_resource_state().4,
            0,
            "detach subtracts original RPC exactly once"
        );
        let leader_is_participant: bool = db(&root)
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM business_participants WHERE instance_id=?1)",
                [&owner.fence.leader],
                |r| r.get(0),
            )
            .unwrap();
        assert!(!leader_is_participant);
        fs::write(root.join("prefix-facts.json"),serde_json::to_vec(&json!({"inflightBefore":1,"inflightAfter":runtime.test_resource_state().4,"leaderParticipantCount":0,"barrier":point})).unwrap()).unwrap();
        if point == "detached" {
            std::process::exit(86);
        }
        if point == "ack_before_sh" {
            runtime.test_fail_unlock_once();
            assert!(runtime.shutdown().is_err());
            assert!(runtime.test_resource_state().1);
            let closed:bool=db(&root).query_row("SELECT count(*)=0 FROM maintenance_participant_acks WHERE operation_id=?1 AND state<>'closed'",[&request.operation_id],|r|r.get(0)).unwrap();
            assert!(closed);
            assert!(acquire_exclusive_gate(&root).is_err());
            std::process::exit(86);
        }
        runtime.shutdown().unwrap();
        assert!(!runtime.test_resource_state().1);
        if point == "sh_closed" {
            std::process::exit(86);
        }
        assert_eq!(owner.drain().unwrap(), DrainProgress::Exclusive);
        assert!(acquire_exclusive_gate(&root).is_err());
        std::process::exit(86);
    }
    if mode == "br21_prefix_contender" {
        let pid = std::process::id();
        fs::write(root.join(format!("prefix-ready-{pid}")), b"ready").unwrap();
        wait_switch_file(&root.join("prefix-go"));
        let operation: String = db(&root)
            .query_row("SELECT operation_id FROM restore_attempts", [], |r| {
                r.get(0)
            })
            .unwrap();
        match RestoreCoordinator::take_over(&root, &operation) {
            Ok(mut owner) => {
                if read_fence(&db(&root), &operation).unwrap().1 == "requested" {
                    owner.detach().unwrap();
                }
                assert_eq!(owner.drain().unwrap(), DrainProgress::Exclusive);
                fs::write(root.join(format!("prefix-result-{pid}")), b"winner").unwrap();
                wait_switch_file(&root.join("prefix-release"));
            }
            Err(_) => {
                fs::write(root.join(format!("prefix-result-{pid}")), b"loser").unwrap();
            }
        }
        return;
    }
    if mode == "epoch_3c3_contender" {
        let pid = std::process::id();
        let round = std::env::var("JISI_3C3_ROUND").unwrap();
        assert!(matches!(round.as_str(), "unexpired" | "held" | "race"));
        fs::write(root.join(format!("{round}-ready-{pid}")), b"ready").unwrap();
        wait_switch_file(&root.join(format!("{round}-go")));
        let operation: String = db(&root)
            .query_row("SELECT operation_id FROM restore_attempts", [], |r| {
                r.get(0)
            })
            .unwrap();
        let owner = RestoreCoordinator::take_over(&root, &operation);
        fs::write(
            root.join(format!("{round}-result-{pid}")),
            if owner.is_ok() {
                b"winner".as_slice()
            } else {
                b"loser".as_slice()
            },
        )
        .unwrap();
        // The winner remains alive with its exact fence/EX until BOTH
        // processes have attempted election; no second lease cycle.
        wait_switch_file(&root.join(format!("{round}-release")));
        drop(owner);
        return;
    }
    if mode == "rollback_crash" {
        let point = std::env::var("JISI_ROLLBACK_POINT").unwrap();
        assert!(ROLLBACK_CRASH_POINTS.contains(&point.as_str()));
        let operation: String = db(&root)
            .query_row("SELECT operation_id FROM restore_attempts", [], |r| {
                r.get(0)
            })
            .unwrap();
        let mut coordinator = RestoreCoordinator::take_over(&root, &operation).unwrap();
        let mut journals = 0;
        let mut terminal = false;
        coordinator
            .rollback_restore_with_probe(&mut |barrier| {
                if barrier == "before_switched_journal_open" {
                    journals += 1;
                }
                if barrier == "terminal_session_committed" {
                    terminal = true;
                }
                if barrier == "before_live_rename" {
                    let mut f = OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(root.join("rollback-attempts"))
                        .unwrap();
                    writeln!(f, "{}", std::process::id()).unwrap();
                    f.sync_all().unwrap();
                }
                let phase = if barrier.contains("journal") {
                    if journals == 1 {
                        "intent"
                    } else {
                        "rolled_back"
                    }
                } else if terminal {
                    "released"
                } else {
                    "pending"
                };
                if point == barrier || point == format!("{phase}:{barrier}") {
                    std::process::exit(86);
                }
                Ok(())
            })
            .unwrap();
        panic!("rollback crash barrier not reached");
    }
    if mode == "rollback_contender" {
        let pid = std::process::id();
        fs::write(root.join(format!("rollback-ready-{pid}")), b"ready").unwrap();
        wait_switch_file(&root.join("rollback-go"));
        let (operation,outcome):(String,String)=db(&root).query_row("SELECT operation_id,outcome FROM protection_operations WHERE capability='RestoreBackupV1'",[],|r|Ok((r.get(0)?,r.get(1)?))).unwrap();
        let acquired = if outcome == "prepared" {
            RestoreCoordinator::take_over(&root, &operation)
        } else {
            RestoreCoordinator::take_over_terminal(&root, &operation)
        };
        match acquired {
            Ok(mut coordinator) => {
                fs::write(root.join(format!("rollback-result-{pid}")), b"winner").unwrap();
                fs::write(root.join(format!("rollback-result-ready-{pid}")), b"ready").unwrap();
                wait_switch_file(&root.join("rollback-release"));
                let result = coordinator.rollback_restore_with_probe(&mut |p| {
                    if p == "before_live_rename" {
                        let mut f = OpenOptions::new()
                            .create(true)
                            .append(true)
                            .open(root.join("rollback-attempts"))
                            .unwrap();
                        writeln!(f, "{pid}").unwrap();
                        f.sync_all().unwrap();
                    }
                    Ok(())
                });
                if result.is_err() {
                    assert_eq!(
                        read_fence(&db(&root), &operation).unwrap().1,
                        "recovery_required"
                    );
                }
            }
            Err(_) => {
                fs::write(root.join(format!("rollback-result-{pid}")), b"loser").unwrap();
                fs::write(root.join(format!("rollback-result-ready-{pid}")), b"ready").unwrap();
            }
        }
        return;
    }
    if mode == "completion_crash" {
        let point = std::env::var("JISI_COMPLETION_POINT").unwrap();
        assert!(
            COMPLETION_CRASH_POINTS.contains(&point.as_str())
                || BR21_TAIL_POINTS.contains(&point.as_str())
        );
        let operation: String = db(&root)
            .query_row("SELECT operation_id FROM restore_attempts", [], |r| {
                r.get(0)
            })
            .unwrap();
        let mut coordinator = RestoreCoordinator::take_over(&root, &operation).unwrap();
        let mut terminal_session = false;
        coordinator
            .finish_restore_with_probe(&mut |barrier| {
                if barrier == "terminal_session_committed" {
                    terminal_session = true;
                }
                let phase = if terminal_session {
                    "released"
                } else {
                    "pending"
                };
                if barrier == point || format!("{phase}:{barrier}") == point {
                    std::process::exit(86);
                }
                Ok(())
            })
            .unwrap();
        panic!("completion crash barrier not reached");
    }
    if mode == "completion_contender" {
        let pid = std::process::id();
        fs::write(root.join(format!("completion-ready-{pid}")), b"ready").unwrap();
        wait_switch_file(&root.join("completion-go"));
        let connection = db(&root);
        let (operation,outcome):(String,String)=connection.query_row("SELECT operation_id,outcome FROM protection_operations WHERE capability='RestoreBackupV1'",[],|r|Ok((r.get(0)?,r.get(1)?))).unwrap();
        drop(connection);
        let acquired = if outcome == "prepared" {
            RestoreCoordinator::take_over(&root, &operation)
        } else {
            RestoreCoordinator::take_over_terminal(&root, &operation)
        };
        match acquired {
            Ok(mut coordinator) => {
                // Hold EX before publication so the second contender
                // cannot merely replay an already-released receipt.
                fs::write(root.join(format!("completion-result-{pid}")), b"winner").unwrap();
                fs::write(
                    root.join(format!("completion-result-ready-{pid}")),
                    b"ready",
                )
                .unwrap();
                wait_switch_file(&root.join("completion-release"));
                coordinator.finish_restore().unwrap();
            }
            Err(_) => {
                fs::write(root.join(format!("completion-result-{pid}")), b"loser").unwrap();
                fs::write(
                    root.join(format!("completion-result-ready-{pid}")),
                    b"ready",
                )
                .unwrap();
            }
        }
        return;
    }
    if mode == "switch_crash" {
        let point = std::env::var("JISI_SWITCH_CRASH_POINT").unwrap();
        assert!(SWITCH_CRASH_POINTS.contains(&point.as_str()));
        let operation: String = db(&root)
            .query_row("SELECT operation_id FROM restore_attempts", [], |r| {
                r.get(0)
            })
            .unwrap();
        let mut coordinator = RestoreCoordinator::take_over(&root, &operation).unwrap();
        coordinator
            .switch_once_with_probe(&mut |barrier| {
                record_switch_attempt(&root, barrier);
                if barrier == point {
                    std::process::exit(86);
                }
                Ok(())
            })
            .unwrap();
        panic!("switch crash point not reached");
    }
    if mode == "switch_contender" {
        let pid = std::process::id();
        fs::write(root.join(format!("switch-ready-{pid}")), b"ready").unwrap();
        wait_switch_file(&root.join("switch-go"));
        let operation: String = db(&root)
            .query_row("SELECT operation_id FROM restore_attempts", [], |r| {
                r.get(0)
            })
            .unwrap();
        match RestoreCoordinator::take_over(&root, &operation) {
            Ok(mut coordinator) => {
                let outcome = coordinator
                    .switch_once_with_probe(&mut |point| {
                        record_switch_attempt(&root, point);
                        Ok(())
                    })
                    .unwrap();
                fs::write(
                    root.join(format!("switch-result-{pid}")),
                    format!("winner:{outcome:?}"),
                )
                .unwrap();
                fs::write(root.join(format!("switch-result-ready-{pid}")), b"ready").unwrap();
                wait_switch_file(&root.join("switch-release"));
            }
            Err(_) => {
                fs::write(root.join(format!("switch-result-{pid}")), b"loser").unwrap();
                fs::write(root.join(format!("switch-result-ready-{pid}")), b"ready").unwrap();
            }
        }
        return;
    }
    if mode == "journal_probe_startup" {
        assert_journal_startup_blocked(&root);
        return;
    }
    if mode == "candidate_asset_barrier_exit" {
        let operation: String = db(&root)
            .query_row("SELECT operation_id FROM restore_attempts", [], |r| {
                r.get(0)
            })
            .unwrap();
        let selected = std::env::var("JISI_CANDIDATE_EXIT_POINT").unwrap();
        let ordinal: usize = std::env::var("JISI_CANDIDATE_ASSET_ORDINAL")
            .unwrap()
            .parse()
            .unwrap();
        let mut seen = 0;
        let mut coordinator = RestoreCoordinator::take_over(&root, &operation).unwrap();
        coordinator
            .prepare_candidate_with_probe(&mut |point| {
                if point == "candidate_asset_created" {
                    seen += 1;
                }
                if point == selected && seen == ordinal {
                    std::process::exit(86);
                }
                Ok(())
            })
            .unwrap();
        panic!("asset ordinal exit not reached");
    }
    if mode == "candidate_barrier_exit" || mode == "journal_barrier_exit" {
        let operation: String = db(&root)
            .query_row("SELECT operation_id FROM restore_attempts", [], |r| {
                r.get(0)
            })
            .unwrap();
        let selected = std::env::var("JISI_CANDIDATE_EXIT_POINT").unwrap();
        let mut coordinator = RestoreCoordinator::take_over(&root, &operation).unwrap();
        let mut pulse = |point: &'static str| {
            if point == selected {
                std::process::exit(86);
            }
            Ok(())
        };
        if mode == "candidate_barrier_exit" {
            coordinator
                .prepare_candidate_with_probe(&mut pulse)
                .unwrap();
        } else {
            coordinator
                .prepare_switch_ready_with_probe(&mut pulse)
                .unwrap();
        }
        panic!("selected real OS barrier not reached: {selected}");
    }
    if mode.starts_with("journal_crash_") {
        let operation: String = db(&root)
            .query_row("SELECT operation_id FROM restore_attempts", [], |r| {
                r.get(0)
            })
            .unwrap();
        let mut coordinator = RestoreCoordinator::take_over(&root, &operation).unwrap();
        let barrier = match mode.as_str() {
            "journal_crash_reserved" => "journal_reservation_directory_fsynced",
            "journal_crash_created" => "journal_temporary_created",
            "journal_crash_written" => "journal_written",
            "journal_crash_published" => "journal_published",
            _ => "journal_receipt_committed",
        };
        coordinator
            .prepare_switch_ready_with_probe(&mut |point| {
                if point == barrier {
                    std::process::exit(86);
                }
                Ok(())
            })
            .unwrap();
        panic!("journal crash barrier not reached");
    }
    if matches!(
        mode.as_str(),
        "candidate_crash_wal"
            | "candidate_crash_fsynced"
            | "candidate_crash_asset_created"
            | "candidate_crash_asset_copied"
    ) {
        let operation: String = db(&root)
            .query_row("SELECT operation_id FROM restore_attempts", [], |r| {
                r.get(0)
            })
            .unwrap();
        let mut coordinator = RestoreCoordinator::take_over(&root, &operation).unwrap();
        coordinator
            .prepare_candidate_with_probe(&mut |point| {
                if (mode == "candidate_crash_wal" && point == "candidate_generation_committed")
                    || (mode == "candidate_crash_fsynced" && point == "candidate_parent_fsynced")
                    || (mode == "candidate_crash_asset_created"
                        && point == "candidate_asset_created")
                    || (mode == "candidate_crash_asset_copied" && point == "candidate_asset_copied")
                {
                    // OS process exit deliberately skips Rust Drop, like a
                    // crash. Only this isolated ignored test can reach it.
                    std::process::exit(86);
                }
                Ok(())
            })
            .unwrap();
        panic!("candidate crash point not reached");
    }
    if matches!(mode.as_str(), "runtime_gui" | "runtime_mcp") {
        fs::write(root.join(format!("{mode}-ready")), b"ready").unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while !root.join("restart-release").exists() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        loop {
            let path = root.clone();
            let result = if mode == "runtime_gui" {
                BusinessRuntime::start(root.clone(), "gui", move || {
                    StoreBootstrap::open_d2_at_root(&path)
                })
            } else {
                BusinessRuntime::start_lazy(root.clone(), "mcp", move || {
                    StoreBootstrap::open_d2_at_root(&path)
                })
            };
            match result {
                Ok(runtime) => {
                    let ready = runtime.service().is_ok();
                    runtime.shutdown().unwrap();
                    if ready {
                        break;
                    }
                }
                Err(error) => assert_eq!(error.code, ErrorCode::RestoreBusy),
            }
            assert!(
                std::time::Instant::now() < deadline,
                "normal startup never recovered terminal publication"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        return;
    }
    if mode == "probe_blocked" {
        let blocked = BusinessRuntime::start_lazy(root.clone(), "mcp", || {
            panic!("business must not open before durable terminal publication")
        });
        assert!(matches!(blocked, Err(error) if error.code == ErrorCode::RestoreBusy));
        return;
    }
    let path = root.clone();
    let runtime = BusinessRuntime::start(path.clone(), "mcp", move || {
        StoreBootstrap::open_d2_at_root(&path)
    })
    .unwrap();
    let lease = if mode == "hold" {
        Some(runtime.service().unwrap())
    } else {
        None
    };
    fs::write(root.join("participant-ready"), b"synthetic-only").unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !root.join("participant-release").exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "parent fixture did not finish"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    drop(lease);
    runtime.shutdown().unwrap();
}

#[test]
fn two_real_processes_ack_before_exclusive_and_crash_requires_dead_probe() {
    for mode in ["normal", "hold"] {
        let (root, runtime, request) = fixture();
        let evidence = Phase1Evidence::new(root, mode);
        let root = evidence.root.as_ref().unwrap();
        let mut peer = child(root.path(), mode);
        phase1_diagnostic_record(
            json!({"stage":"child_ready","mode":mode,"child_pid":peer.id(),"operation":request.operation_id}),
        );
        let mut coordinator = runtime
            .service()
            .unwrap()
            .detach_restore(&request, "local_ui")
            .unwrap();
        assert_eq!(
            db(root.path())
                .query_row(
                    "SELECT count(*) FROM maintenance_participant_acks WHERE operation_id=?1",
                    [&request.operation_id],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
            2
        );
        if mode == "hold" {
            assert_eq!(
                coordinator.try_exclusive().unwrap(),
                DrainProgress::WaitingForParticipants
            );
            assert_eq!(db(root.path()).query_row("SELECT count(*) FROM maintenance_participant_acks WHERE state='crashed_closed'",[],|r|r.get::<_,i64>(0)).unwrap(),0);
            peer.kill().unwrap();
            let status = peer.wait().unwrap(); // only the spawned synthetic fixture
            phase1_diagnostic_record(
                json!({"stage":"child_killed","mode":mode,"status":status.to_string()}),
            );
        }
        let result = coordinator.drain();
        phase1_diagnostic_record(
            json!({"stage":"drain_return","mode":mode,"result":format!("{result:?}"),"operation":request.operation_id,"epoch":coordinator.fence.epoch}),
        );
        assert_eq!(result.unwrap(), DrainProgress::Exclusive);
        let expected = if mode == "hold" { 1 } else { 0 };
        assert_eq!(db(root.path()).query_row("SELECT count(*) FROM maintenance_participant_acks WHERE state='crashed_closed'",[],|r|r.get::<_,i64>(0)).unwrap(),expected);
        if mode == "normal" {
            fs::write(root.path().join("participant-release"), b"done").unwrap();
            let status = peer.wait().unwrap();
            phase1_diagnostic_record(
                json!({"stage":"child_exit","mode":mode,"status":status.to_string()}),
            );
            assert!(status.success());
        }
        drop(coordinator);
        assert!(active_maintenance_operation(root.path()).unwrap().is_some());
        runtime.shutdown().unwrap();
    }
}

struct Phase1Evidence {
    root: Option<TestStoreRoot>,
}

#[test]
fn phase1_3c0_ready_timeout_reaps_child_before_failure_returns() {
    let (root, runtime, _) = fixture();
    let evidence = Phase1Evidence::new(root, "ready_timeout");
    let root = evidence.root.as_ref().unwrap();
    let pid = std::cell::Cell::new(0_i32);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        child_with_readiness(
            root.path(),
            "normal",
            Duration::ZERO,
            || false,
            |child| pid.set(child as i32),
        )
    }));
    assert!(result.is_err());
    assert!(pid.get() > 0);
    let mut status = 0;
    let waited = unsafe { libc::waitpid(pid.get(), &mut status, libc::WNOHANG) };
    let already_reaped =
        waited == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ECHILD);
    if !already_reaped {
        // Clean up only this probe's exact child even on the RED path.
        unsafe {
            libc::kill(pid.get(), libc::SIGKILL);
            libc::waitpid(pid.get(), &mut status, 0);
        }
    }
    assert!(
        already_reaped,
        "ready timeout escaped before child kill/wait evidence"
    );
    assert!(root.path().join("phase1-child-normal.stdout").is_file());
    assert!(root.path().join("phase1-child-normal.stderr").is_file());
    runtime.shutdown().unwrap();
}

struct Phase1Peer(std::process::Child);

impl std::ops::Deref for Phase1Peer {
    type Target = std::process::Child;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
impl std::ops::DerefMut for Phase1Peer {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}
impl Drop for Phase1Peer {
    fn drop(&mut self) {
        if std::thread::panicking() {
            // Only the child created by this exact synthetic test.
            let _ = self.0.kill();
            let status = self.0.wait();
            phase1_diagnostic_record(
                json!({"stage":"failed_parent_child_join","status":format!("{status:?}")}),
            );
        }
    }
}

impl Phase1Evidence {
    fn new(root: TestStoreRoot, mode: &str) -> Self {
        fs::write(root.path().join("phase1-diagnostic.enabled"), mode).unwrap();
        PHASE1_DIAGNOSTIC.with(|slot| {
            *slot.borrow_mut() = Some((
                root.path().to_path_buf(),
                std::time::Instant::now(),
                std::collections::VecDeque::new(),
            ))
        });
        phase1_diagnostic_record(json!({"stage":"begin","mode":mode}));
        Self { root: Some(root) }
    }
}

impl Drop for Phase1Evidence {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let root = self.root.as_ref().unwrap().path();
            let mut snapshot = Vec::new();
            if let Ok(connection) = Connection::open_with_flags(
                root.join("protection/protection.sqlite3"),
                OpenFlags::SQLITE_OPEN_READ_ONLY,
            ) {
                let _ = connection.busy_timeout(Duration::ZERO);
                for query in [
                            "SELECT operation_id,state,leader_epoch,leader_process_id,leader_lease_until_continuous_ns FROM maintenance_sessions",
                            "SELECT operation_id,instance_id,state,inflight_count,close_ack_at FROM maintenance_participant_acks",
                            "SELECT instance_id,process_kind,process_id,state,closed_at FROM business_participants",
                        ] {
                            if let Ok(mut statement) = connection.prepare(query) {
                                let count = statement.column_count();
                                if let Ok(rows) = statement.query_map([], |row| (0..count).map(|i| row.get_ref(i).map(|v|format!("{v:?}"))).collect::<rusqlite::Result<Vec<_>>>()) {
                                    snapshot.extend(rows.filter_map(Result::ok));
                                }
                            }
                        }
            }
            phase1_diagnostic_record(
                json!({"stage":"first_failure","continuous_ns":clock().ok().map(|v|v.ns),"authority":snapshot}),
            );
            eprintln!("PHASE1_FIRST_FAILURE_RETAINED={}", root.display());
            // Preserve the first failed synthetic root before TempDir
            // cleanup, including SQLite sidecars and child stdout/stderr.
            std::mem::forget(self.root.take());
        }
        PHASE1_DIAGNOSTIC.with(|slot| *slot.borrow_mut() = None);
    }
}

#[test]
fn phase1_3c0_real_checkpoint_wait_expires_lease_without_timeout_increase() {
    let (root, runtime, request) = fixture();
    let evidence = Phase1Evidence::new(root, "checkpoint_reader");
    let root = evidence.root.as_ref().unwrap();
    let mut coordinator = runtime
        .service()
        .unwrap()
        .detach_restore(&request, "local_ui")
        .unwrap();
    runtime.test_wait_for_phase("Drained");
    let reader = db(root.path());
    reader
        .execute_batch("BEGIN; SELECT * FROM maintenance_sessions;")
        .unwrap();
    let started = std::time::Instant::now();
    let result = coordinator.renew();
    let elapsed = started.elapsed();
    let expired = read_fence(&db(root.path()), &request.operation_id)
        .unwrap()
        .0
        .deadline
        <= clock().unwrap().ns;
    phase1_diagnostic_record(
        json!({"stage":"renew_return","elapsed_ms":elapsed.as_millis(),"expired":expired,"error":result.as_ref().err().map(|e|e.code.as_str())}),
    );
    reader.execute_batch("ROLLBACK").unwrap();
    assert!(result.is_err());
    assert!(expired && elapsed >= Duration::from_secs(3));
    assert!(coordinator.check().is_err());
    assert!(active_maintenance_operation(root.path()).unwrap().is_some());
    PHASE1_DIAGNOSTIC.with(|slot| {
        eprintln!(
            "PHASE1_CHECKPOINT_MECHANISM={}",
            serde_json::to_string(&slot.borrow().as_ref().unwrap().2).unwrap()
        )
    });
    runtime.shutdown().unwrap();
}

#[test]
fn pending_marker_precedes_terminal_commit_and_survives_transaction_failure() {
    let (root, runtime, request) = fixture();
    let pid = std::process::id() as i64;
    db(root.path()).execute("INSERT INTO business_participants VALUES('synthetic-unresponsive','mcp',?1,?2,'active','fixture',NULL)",params![pid,process_start_nonce(pid as i32).unwrap()]).unwrap();
    let mut coordinator = runtime
        .service()
        .unwrap()
        .detach_restore(&request, "local_ui")
        .unwrap();
    let marker_root = root.path().join("protection");
    let failure: Result<(), WorkbenchError> = coordinator.transaction(|tx, fence| {
        prepare_release_marker(&marker_root, tx, fence)?;
        assert_eq!(read_fence(tx, &fence.operation)?.1, "coordinator_detached");
        Err(storage("synthetic failure before terminal commit"))
    });
    assert!(failure.is_err());
    assert_eq!(
        read_fence(&db(root.path()), &request.operation_id)
            .unwrap()
            .1,
        "coordinator_detached"
    );
    assert_eq!(
        read_marker(
            &marker_path(&marker_root, &request.operation_id),
            &request.operation_id
        )
        .unwrap()
        .state,
        ReleaseState::Pending
    );
    assert_eq!(
        active_maintenance_operation(root.path()).unwrap(),
        Some(request.operation_id.clone())
    );
    let marker_before = fs::read(marker_path(&marker_root, &request.operation_id)).unwrap();
    let blocked = BusinessRuntime::start_lazy(root.path().to_path_buf(), "mcp", || {
        panic!("startup must not repair a nonterminal pending operation")
    });
    assert!(matches!(blocked, Err(error) if error.code == ErrorCode::RestoreBusy));
    assert_eq!(
        fs::read(marker_path(&marker_root, &request.operation_id)).unwrap(),
        marker_before
    );
    assert_eq!(
        read_fence(&db(root.path()), &request.operation_id)
            .unwrap()
            .1,
        "coordinator_detached"
    );
    old_requested(root.path(), &request.operation_id);
    // The test injects only the in-memory adoption clock; terminal
    // publication remains the real coordinator path.
    coordinator.test_elapsed_adoption_wait();
    assert!(coordinator.abort_timed_out().unwrap());
    assert_eq!(
        read_marker(
            &marker_path(&marker_root, &request.operation_id),
            &request.operation_id
        )
        .unwrap()
        .state,
        ReleaseState::Released
    );
    runtime.shutdown().unwrap();
}

#[test]
fn br14a_audit_qualification_bad_evidence_never_publishes_or_opens() {
    for (state, case) in [
        ("released", "missing"),
        ("released", "duplicate"),
        ("released", "actor"),
        ("released", "generation"),
        ("released", "impact_nonzero"),
        ("released", "impact_extra"),
        ("pending", "missing"),
        ("pending", "target"),
    ] {
        let (root, runtime, request) = fixture();
        let root = std::mem::ManuallyDrop::new(root);
        runtime.shutdown().unwrap();
        let control = crate::control::ControlStore::open_test_root(root.path()).unwrap();
        drop(control);
        eprintln!(
            "BR14A_AUDIT_RETAIN state={state} case={case} root={}",
            root.path().display()
        );
        let pid = std::process::id() as i64;
        db(root.path()).execute("INSERT INTO business_participants VALUES('br14a-audit-unresponsive','mcp',?1,?2,'active','fixture',NULL)",params![pid,process_start_nonce(pid as i32).unwrap()]).unwrap();
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "data::protection::restore_coordination::tests::isolated_participant_process",
                "--ignored",
                "--nocapture",
            ])
            .env("JISI_COORDINATOR_FIXTURE_ROOT", root.path())
            .env("JISI_COORDINATOR_FIXTURE_MODE", "br14a_abort_exit")
            .env(
                "JISI_BR14A_REQUEST",
                serde_json::to_string(&request).unwrap(),
            )
            .env(
                "JISI_BR14A_POINT",
                if state == "pending" {
                    "abort_terminal_checkpointed"
                } else {
                    "abort_release_directory_fsynced"
                },
            )
            .output()
            .unwrap();
        assert_eq!(
            child.status.code(),
            Some(86),
            "{}",
            String::from_utf8_lossy(&child.stderr)
        );
        let c = db(root.path());
        match case {
            "missing" => {
                c.execute(
                    "UPDATE protection_audit SET operation_id=?1 WHERE operation_id=?2",
                    params![Uuid::new_v4().to_string(), request.operation_id],
                )
                .unwrap();
            }
            "duplicate" => {
                c.execute("INSERT INTO protection_audit(sequence,actor_id,capability,target_id,operation_id,old_generation,new_generation,outcome,error_code,impact_canonical,created_at) SELECT (SELECT max(sequence)+1 FROM protection_audit),actor_id,capability,target_id,operation_id,old_generation,new_generation,outcome,error_code,impact_canonical,created_at FROM protection_audit WHERE operation_id=?1",[&request.operation_id]).unwrap();
            }
            "actor" => {
                c.execute("UPDATE protection_audit SET actor_id='other-fixture-actor' WHERE operation_id=?1",[&request.operation_id]).unwrap();
            }
            "target" => {
                c.execute(
                    "UPDATE protection_audit SET target_id=?1 WHERE operation_id=?2",
                    params![Uuid::new_v4().to_string(), request.operation_id],
                )
                .unwrap();
            }
            "generation" => {
                c.execute(
                    "UPDATE protection_audit SET old_generation=?1 WHERE operation_id=?2",
                    params![Uuid::new_v4().to_string(), request.operation_id],
                )
                .unwrap();
            }
            "impact_nonzero" => {
                c.execute("UPDATE protection_audit SET impact_canonical='{\"replaceCount\":1}' WHERE operation_id=?1",[&request.operation_id]).unwrap();
            }
            "impact_extra" => {
                c.execute("UPDATE protection_audit SET impact_canonical='{\"extra\":0,\"replaceCount\":0}' WHERE operation_id=?1",[&request.operation_id]).unwrap();
            }
            _ => unreachable!(),
        }
        let snapshot = || {
            [
                "protection_operations",
                "restore_attempts",
                "maintenance_sessions",
                "protection_audit",
            ]
            .into_iter()
            .map(|table| {
                let mut statement = c
                    .prepare(&format!("SELECT * FROM {table} ORDER BY rowid"))
                    .unwrap();
                let width = statement.column_count();
                let mut rows = statement.query([]).unwrap();
                let mut result = Vec::new();
                while let Some(row) = rows.next().unwrap() {
                    result.push(
                        (0..width)
                            .map(|i| format!("{:?}", row.get_ref(i).unwrap()))
                            .collect::<Vec<_>>(),
                    );
                }
                result
            })
            .collect::<Vec<_>>()
        };
        let before = snapshot();
        let marker = marker_path(&root.path().join("protection"), &request.operation_id);
        let marker_before = fs::read(&marker).unwrap();
        let live_before = fs::read(root.path().join("data/workbench.sqlite3")).unwrap();
        let control_before = fs::read(root.path().join("control/control.sqlite3")).unwrap();
        assert!(
            !terminal_matches(&c, &read_marker(&marker, &request.operation_id).unwrap()).unwrap(),
            "bad audit qualified: {state}/{case}"
        );
        assert!(!matches!(
            finish_abort_release(root.path(), &request.operation_id),
            Ok(true)
        ));
        assert!(
            active_maintenance_operation(root.path()).is_err()
                || active_maintenance_operation(root.path()).unwrap().is_some()
        );
        if state == "released" {
            assert!(!abort_release_is_published(root.path(), &c, &request.operation_id).unwrap());
        }
        for kind in ["gui", "mcp"] {
            let probe = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "data::protection::restore_coordination::tests::isolated_participant_process",
                    "--ignored",
                    "--nocapture",
                ])
                .env("JISI_COORDINATOR_FIXTURE_ROOT", root.path())
                .env("JISI_COORDINATOR_FIXTURE_MODE", "br14a_blocked_startup")
                .env("JISI_BR14A_KIND", kind)
                .output()
                .unwrap();
            assert!(
                probe.status.success(),
                "{state}/{case}: {}",
                String::from_utf8_lossy(&probe.stderr)
            );
        }
        assert_eq!(
            snapshot(),
            before,
            "bad evidence must not be repaired or rewritten"
        );
        assert_eq!(fs::read(&marker).unwrap(), marker_before);
        assert!(!root
            .path()
            .join("protection")
            .join(format!("{RELEASE_PREFIX}{}.next", request.operation_id))
            .exists());
        assert_eq!(
            fs::read(root.path().join("data/workbench.sqlite3")).unwrap(),
            live_before
        );
        assert_eq!(
            fs::read(root.path().join("control/control.sqlite3")).unwrap(),
            control_before
        );
        eprintln!("BR14A_AUDIT_ORACLE state={state} case={case} opener=0 business_fd=0 rename=0 new_operation=0 evidence_unchanged=true");
    }
}

#[test]
fn br14a_long_lived_runtime_reopen_repeats_original_released_durability() {
    let (root, runtime, request) = fixture();
    let root = std::mem::ManuallyDrop::new(root);
    eprintln!("BR14A_LONG_LIVED_RETAIN root={}", root.path().display());
    let pid = std::process::id() as i64;
    db(root.path()).execute("INSERT INTO business_participants VALUES('br14a-reopen-unresponsive','mcp',?1,?2,'active','fixture',NULL)", params![pid,process_start_nonce(pid as i32).unwrap()]).unwrap();
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "data::protection::restore_coordination::tests::isolated_participant_process",
            "--ignored",
            "--nocapture",
        ])
        .env("JISI_COORDINATOR_FIXTURE_ROOT", root.path())
        .env("JISI_COORDINATOR_FIXTURE_MODE", "br14a_abort_exit")
        .env(
            "JISI_BR14A_REQUEST",
            serde_json::to_string(&request).unwrap(),
        )
        .env("JISI_BR14A_POINT", "abort_marker_renamed")
        .output()
        .unwrap();
    assert_eq!(
        child.status.code(),
        Some(86),
        "{}",
        String::from_utf8_lossy(&child.stderr)
    );
    let marker = marker_path(&root.path().join("protection"), &request.operation_id);
    assert_eq!(
        read_marker(&marker, &request.operation_id).unwrap().state,
        ReleaseState::Released
    );
    let acquisitions = runtime.test_acquisition_counts();
    runtime.test_fail_released_durability_once();
    assert_eq!(
        runtime.service().err().unwrap().code,
        ErrorCode::RestoreBusy
    );
    assert_eq!(
        runtime.test_acquisition_counts(),
        acquisitions,
        "unknown durability must precede all new resources"
    );
    assert_eq!(
        runtime.service().unwrap().store_generation().unwrap(),
        request.store_generation
    );
    let counts:(i64,i64) = db(root.path()).query_row("SELECT (SELECT count(*) FROM protection_operations WHERE capability='RestoreBackupV1'),(SELECT count(*) FROM protection_audit WHERE operation_id=?1)", [&request.operation_id], |r|Ok((r.get(0)?,r.get(1)?))).unwrap();
    assert_eq!(counts, (1, 1));
    let marker_before = fs::read(&marker).unwrap();
    let mut service = runtime.service().unwrap();
    service
        .create_idea(
            &crate::data::domain::OperationContext {
                operation_id: Uuid::new_v4().to_string(),
                store_generation: request.store_generation.clone(),
            },
            &Uuid::new_v4().to_string(),
            &crate::data::ideas::IdeaPayload {
                title: "normal later write after drain abort".into(),
                notes: String::new(),
                tags: vec![],
            },
        )
        .unwrap();
    drop(service);
    assert!(
        finish_abort_release(root.path(), &request.operation_id).unwrap(),
        "historical receipt must not reverse-check later live contents"
    );
    assert!(
        abort_release_is_published(root.path(), &db(root.path()), &request.operation_id).unwrap()
    );
    assert_eq!(fs::read(&marker).unwrap(), marker_before);
    runtime.shutdown().unwrap();
}

#[test]
fn br14a_renamed_release_still_publishing_must_not_admit_business() {
    let (root, runtime, request) = fixture();
    let root = std::mem::ManuallyDrop::new(root);
    eprintln!("BR14A_RENAME_WINDOW_RETAIN root={}", root.path().display());
    let pid = std::process::id() as i64;
    db(root.path()).execute("INSERT INTO business_participants VALUES('br14a-window-unresponsive','mcp',?1,?2,'active','fixture',NULL)", params![pid,process_start_nonce(pid as i32).unwrap()]).unwrap();
    let mut owner = runtime
        .service()
        .unwrap()
        .detach_restore(&request, "local_ui")
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while db(root.path()).query_row("SELECT count(*) FROM business_participants WHERE process_kind='gui' AND state='active'", [], |r|r.get::<_,i64>(0)).unwrap() != 0 {
                assert!(std::time::Instant::now() < deadline);
                std::thread::yield_now();
            }
    old_requested(root.path(), &request.operation_id);
    owner.test_elapsed_adoption_wait();
    let mut observed = false;
    assert!(owner.abort_timed_out_with_probe(&mut |stage| {
                if stage == "abort_marker_renamed" {
                    observed = true;
                    let mut peers = Vec::new();
                    for kind in ["gui", "mcp"] {
                        peers.push(std::process::Command::new(std::env::current_exe().unwrap())
                            .args(["--exact", "data::protection::restore_coordination::tests::isolated_participant_process", "--ignored", "--nocapture"])
                            .env("JISI_COORDINATOR_FIXTURE_ROOT", root.path())
                            .env("JISI_COORDINATOR_FIXTURE_MODE", "br14a_blocked_startup")
                            .env("JISI_BR14A_KIND", kind).spawn().unwrap());
                    }
                    for mut peer in peers { assert!(peer.wait().unwrap().success(), "pre-fsync independent startup opened business"); }
                    assert!(active_maintenance_operation(root.path())?.is_some(), "renamed released is not yet directory-fsynced; business admission must remain closed");
                }
                Ok(())
            }).unwrap());
    assert!(observed);
    runtime.shutdown().unwrap();
}

#[test]
fn br14a_eight_real_exit_barriers_original_publication_and_two_os_peers() {
    for point in [
        "abort_pending_created",
        "abort_pending_file_fsynced",
        "abort_pending_directory_fsynced",
        "abort_terminal_committed",
        "abort_terminal_checkpointed",
        "abort_next_file_fsynced",
        "abort_marker_renamed",
        "abort_release_directory_fsynced",
    ] {
        let (root, runtime, request) = fixture();
        // Preserve every synthetic scene, including a first assertion failure.
        let root = std::mem::ManuallyDrop::new(root);
        let control = crate::control::ControlStore::open_test_root(root.path()).unwrap();
        drop(control);
        let control_before = fs::read(root.path().join("control/control.sqlite3")).unwrap();
        eprintln!("BR14A_RETAIN point={point} root={}", root.path().display());
        runtime.shutdown().unwrap();
        let pid = std::process::id() as i64;
        db(root.path()).execute("INSERT INTO business_participants VALUES('br14a-live-unresponsive','mcp',?1,?2,'active','fixture',NULL)", params![pid,process_start_nonce(pid as i32).unwrap()]).unwrap();
        let before = fs::read(root.path().join("data/workbench.sqlite3")).unwrap();
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "data::protection::restore_coordination::tests::isolated_participant_process",
                "--ignored",
                "--nocapture",
            ])
            .env("JISI_COORDINATOR_FIXTURE_ROOT", root.path())
            .env("JISI_COORDINATOR_FIXTURE_MODE", "br14a_abort_exit")
            .env(
                "JISI_BR14A_REQUEST",
                serde_json::to_string(&request).unwrap(),
            )
            .env("JISI_BR14A_POINT", point)
            .output()
            .unwrap();
        eprintln!("{}", String::from_utf8_lossy(&child.stderr));
        assert_eq!(
            child.status.code(),
            Some(86),
            "{point}: {}",
            String::from_utf8_lossy(&child.stdout)
        );
        assert_eq!(
            fs::read_to_string(root.path().join("br14a-exit-stage")).unwrap(),
            point
        );
        let marker = marker_path(&root.path().join("protection"), &request.operation_id);
        if point == "abort_pending_created" {
            assert_eq!(fs::metadata(&marker).unwrap().len(), 0);
            for kind in ["gui", "mcp"] {
                let probe = std::process::Command::new(std::env::current_exe().unwrap())
                            .args(["--exact", "data::protection::restore_coordination::tests::isolated_participant_process", "--ignored", "--nocapture"])
                            .env("JISI_COORDINATOR_FIXTURE_ROOT", root.path())
                            .env("JISI_COORDINATOR_FIXTURE_MODE", "br14a_blocked_startup")
                            .env("JISI_BR14A_KIND", kind).output().unwrap();
                assert!(
                    probe.status.success(),
                    "{}",
                    String::from_utf8_lossy(&probe.stderr)
                );
            }
            assert!(finish_abort_release(root.path(), &request.operation_id).is_err());
            assert_eq!(
                db(root.path())
                    .query_row(
                        "SELECT outcome FROM protection_operations WHERE operation_id=?1",
                        [&request.operation_id],
                        |r| r.get::<_, String>(0)
                    )
                    .unwrap(),
                "prepared"
            );
            assert_eq!(
                fs::read(root.path().join("data/workbench.sqlite3")).unwrap(),
                before
            );
            assert_eq!(
                fs::read(root.path().join("control/control.sqlite3")).unwrap(),
                control_before
            );
            let counts:(i64,i64) = db(root.path()).query_row("SELECT (SELECT count(*) FROM protection_operations WHERE capability='RestoreBackupV1'),(SELECT count(*) FROM protection_audit WHERE operation_id=?1)", [&request.operation_id], |r|Ok((r.get(0)?,r.get(1)?))).unwrap();
            assert_eq!(counts, (1, 0));
            eprintln!("BR14A_ORACLE point={point} exit=86 partial=true terminal=0 audit=0 original_operations=1 replace=0 control_unchanged=true");
            continue;
        }
        let terminal_before: String = db(root.path())
            .query_row(
                "SELECT outcome FROM protection_operations WHERE operation_id=?1",
                [&request.operation_id],
                |r| r.get(0),
            )
            .unwrap();
        if terminal_before == "prepared" {
            let mut blocked = Vec::new();
            for kind in ["gui", "mcp"] {
                blocked.push(std::process::Command::new(std::env::current_exe().unwrap())
                            .args(["--exact", "data::protection::restore_coordination::tests::isolated_participant_process", "--ignored", "--nocapture"])
                            .env("JISI_COORDINATOR_FIXTURE_ROOT", root.path())
                            .env("JISI_COORDINATOR_FIXTURE_MODE", "br14a_blocked_startup")
                            .env("JISI_BR14A_KIND", kind).spawn().unwrap());
            }
            for mut peer in blocked {
                assert!(peer.wait().unwrap().success());
            }
            // Original operation only; dead owner permits CAS, elapsed adoption
            // is the existing test clock seam, not a new durable state.
            let mut owner =
                RestoreCoordinator::take_over(root.path(), &request.operation_id).unwrap();
            owner.test_elapsed_adoption_wait();
            assert!(owner.abort_timed_out().unwrap());
        }
        let released_before =
            read_marker(&marker, &request.operation_id).unwrap().state == ReleaseState::Released;
        let history = db(root.path()).query_row("SELECT outcome||'/'||error_code||'/'||finished_at FROM protection_operations WHERE operation_id=?1", [&request.operation_id], |r|r.get::<_,String>(0)).unwrap();
        let immutable_snapshot = |connection: &Connection| {
            [
                "protection_operations",
                "restore_attempts",
                "maintenance_sessions",
                "protection_audit",
            ]
            .into_iter()
            .map(|table| {
                let mut statement = connection
                    .prepare(&format!("SELECT * FROM {table} WHERE operation_id=?1"))
                    .unwrap();
                let width = statement.column_count();
                let mut rows = statement.query([&request.operation_id]).unwrap();
                let mut snapshot = Vec::new();
                while let Some(row) = rows.next().unwrap() {
                    snapshot.push(
                        (0..width)
                            .map(|index| format!("{:?}", row.get_ref(index).unwrap()))
                            .collect::<Vec<_>>(),
                    );
                }
                snapshot
            })
            .collect::<Vec<_>>()
        };
        let immutable_before = immutable_snapshot(&db(root.path()));
        let mut peers = Vec::new();
        for kind in ["gui", "mcp"] {
            peers.push(std::process::Command::new(std::env::current_exe().unwrap())
                        .args(["--exact", "data::protection::restore_coordination::tests::isolated_participant_process", "--ignored", "--nocapture"])
                        .env("JISI_COORDINATOR_FIXTURE_ROOT", root.path())
                        .env("JISI_COORDINATOR_FIXTURE_MODE", "br14a_abort_peer")
                        .env("JISI_BR14A_OPERATION", &request.operation_id)
                        .env("JISI_BR14A_KIND", kind).spawn().unwrap());
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        for kind in ["gui", "mcp"] {
            while !root.path().join(format!("br14a-{kind}-ready")).exists() {
                assert!(std::time::Instant::now() < deadline);
                std::thread::yield_now();
            }
            assert_eq!(
                fs::read_to_string(root.path().join(format!("br14a-{kind}-before"))).unwrap(),
                if released_before {
                    "released_view"
                } else {
                    "closed"
                }
            );
        }
        fs::write(root.path().join("br14a-publish-go"), b"go").unwrap();
        for mut peer in peers {
            assert!(peer.wait().unwrap().success());
        }
        assert_eq!(
            read_marker(&marker, &request.operation_id).unwrap().state,
            ReleaseState::Released
        );
        assert_eq!(
            root.path().join("br14a-logical-publication").exists(),
            !released_before
        );
        let c = db(root.path());
        assert_eq!(
            immutable_snapshot(&c),
            immutable_before,
            "pure publication must not rewrite receipt/attempt/session/audit"
        );
        assert_eq!(c.query_row("SELECT outcome||'/'||error_code||'/'||finished_at FROM protection_operations WHERE operation_id=?1", [&request.operation_id], |r|r.get::<_,String>(0)).unwrap(), history);
        let counts:(i64,i64,i64,i64) = c.query_row("SELECT (SELECT count(*) FROM protection_operations WHERE capability='RestoreBackupV1'),(SELECT count(*) FROM protection_audit WHERE operation_id=?1),(SELECT count(*) FROM restore_attempts WHERE operation_id=?1 AND state='rolled_back'),(SELECT count(*) FROM maintenance_sessions WHERE operation_id=?1 AND state='rolled_back')", [&request.operation_id], |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).unwrap();
        assert_eq!(counts, (1, 1, 1, 1));
        assert_eq!(
            fs::read(root.path().join("data/workbench.sqlite3")).unwrap(),
            before
        );
        assert_eq!(
            fs::read(root.path().join("control/control.sqlite3")).unwrap(),
            control_before
        );
        eprintln!("BR14A_ORACLE point={point} exit=86 terminal_before={terminal_before} released_before={released_before} original_operations=1 audit=1 replace=0");
    }
}

#[test]
fn terminal_checkpoint_busy_keeps_reopen_and_cross_process_admission_closed() {
    assert_terminal_publication_recovery(false);
}

#[test]
fn terminal_checkpoint_busy_recovers_original_publication_after_restart() {
    assert_terminal_publication_recovery(true);
}

fn assert_terminal_publication_recovery(restart: bool) {
    let (root, runtime, request) = fixture();
    let pid = std::process::id() as i64;
    db(root.path()).execute("INSERT INTO business_participants VALUES('synthetic-unresponsive','mcp',?1,?2,'active','fixture',NULL)",params![pid,process_start_nonce(pid as i32).unwrap()]).unwrap();
    let mut coordinator = runtime
        .service()
        .unwrap()
        .detach_restore(&request, "local_ui")
        .unwrap();
    // Wait only for the real runtime participant, not the synthetic
    // unresponsive row. This releases its own old SH before the probe.
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while db(root.path()).query_row("SELECT count(*) FROM business_participants WHERE process_kind='gui' AND state='active'",[],|r|r.get::<_,i64>(0)).unwrap()!=0 {
                assert!(std::time::Instant::now()<deadline); std::thread::yield_now();
            }
    old_requested(root.path(), &request.operation_id);
    let reader = db(root.path());
    coordinator.test_elapsed_adoption_wait();
    reader
        .execute_batch("BEGIN; SELECT * FROM protection_metadata;")
        .unwrap();
    let worker = std::thread::spawn(move || {
        let result = coordinator.drain();
        (coordinator, result)
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while read_fence(&db(root.path()), &request.operation_id)
        .unwrap()
        .1
        != "rolled_back"
    {
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    let guarded = active_maintenance_operation(root.path()).unwrap().is_some();
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "data::protection::restore_coordination::tests::isolated_participant_process",
            "--ignored",
            "--nocapture",
        ])
        .env("JISI_COORDINATOR_FIXTURE_ROOT", root.path())
        .env("JISI_COORDINATOR_FIXTURE_MODE", "probe_blocked")
        .output()
        .unwrap();
    // Keep the real reader until SQLite's checkpoint reports BUSY.
    let (mut coordinator, result) = worker.join().unwrap();
    reader.execute_batch("ROLLBACK").unwrap();
    assert!(
        result.is_err(),
        "a blocked checkpoint is not a durable terminal"
    );
    assert!(
        guarded,
        "visible rolled_back must not open admission before checkpoint"
    );
    assert!(
        child.status.success(),
        "{}",
        String::from_utf8_lossy(&child.stderr)
    );
    assert_eq!(
        runtime.service().err().unwrap().code,
        ErrorCode::RestoreBusy
    );
    let marker = marker_path(&root.path().join("protection"), &request.operation_id);
    assert_eq!(
        read_marker(&marker, &request.operation_id).unwrap().state,
        ReleaseState::Pending
    );
    let before: i64 = db(root.path())
        .query_row("SELECT count(*) FROM protection_operations", [], |r| {
            r.get(0)
        })
        .unwrap();
    if restart {
        drop(coordinator);
        let mut peers = Vec::new();
        for mode in ["runtime_gui", "runtime_mcp"] {
            peers.push(std::process::Command::new(std::env::current_exe().unwrap())
                        .args(["--exact", "data::protection::restore_coordination::tests::isolated_participant_process", "--ignored", "--nocapture"])
                        .env("JISI_COORDINATOR_FIXTURE_ROOT", root.path())
                        .env("JISI_COORDINATOR_FIXTURE_MODE", mode)
                        .stdout(std::process::Stdio::null())
                        .spawn().unwrap());
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !root.path().join("runtime_gui-ready").exists()
            || !root.path().join("runtime_mcp-ready").exists()
        {
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        fs::write(root.path().join("restart-release"), b"go").unwrap();
        for mut peer in peers {
            assert!(peer.wait().unwrap().success());
        }
    } else {
        assert_eq!(
            coordinator.drain().unwrap(),
            DrainProgress::Aborted,
            "same terminal operation resumes publication after the reader releases"
        );
        drop(coordinator);
    }
    assert_eq!(
        read_marker(&marker, &request.operation_id).unwrap().state,
        ReleaseState::Released
    );
    assert!(active_maintenance_operation(root.path()).unwrap().is_none());
    assert_eq!(
        db(root.path())
            .query_row("SELECT count(*) FROM protection_operations", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        before
    );
    assert_eq!(
        runtime.service().unwrap().store_generation().unwrap(),
        request.store_generation
    );
    runtime.shutdown().unwrap();
}

#[test]
fn fifo_release_marker_without_writer_fails_closed_without_blocking_startup() {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::FileTypeExt;
    let root = TestStoreRoot::new();
    let service = StoreBootstrap::open_d2_at_root(root.path()).unwrap();
    service.protection_overview_v1().unwrap();
    drop(service);
    let operation = Uuid::new_v4().to_string();
    let path = marker_path(&root.path().join("protection"), &operation);
    let name = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    let mut peer = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "data::protection::restore_coordination::tests::isolated_participant_process",
            "--ignored",
        ])
        .env("JISI_COORDINATOR_FIXTURE_ROOT", root.path())
        .env("JISI_COORDINATOR_FIXTURE_MODE", "probe_blocked")
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        if let Some(status) = peer.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        if std::time::Instant::now() >= deadline {
            peer.kill().unwrap(); // only this isolated test child
            peer.wait().unwrap();
            panic!("FIFO with no writer blocked startup instead of failing closed");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(fs::symlink_metadata(path).unwrap().file_type().is_fifo());
    assert_eq!(
        db(root.path())
            .query_row("SELECT count(*) FROM business_participants", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[test]
fn release_marker_uncertainty_blocks_new_registration_and_legacy_terminal_stays_compatible() {
    for case in [
        "partial",
        "unknown_state",
        "unbound_released",
        "publication_incomplete",
    ] {
        let root = std::mem::ManuallyDrop::new(TestStoreRoot::new());
        eprintln!(
            "legacy admission retained root: {} case={case}",
            root.path().display()
        );
        let service = StoreBootstrap::open_d2_at_root(root.path()).unwrap();
        service.protection_overview_v1().unwrap();
        drop(service);
        let operation = Uuid::new_v4().to_string();
        let path = marker_path(&root.path().join("protection"), &operation);
        let mut marker = ReleaseMarker {
            version: 1,
            operation_id: operation.clone(),
            payload_digest: "a".repeat(64),
            state: ReleaseState::Released,
        };
        match case {
                    "partial"=>fs::write(&path,b"{").unwrap(),
                    "unknown_state"=>fs::write(&path,format!("{{\"version\":1,\"operationId\":\"{operation}\",\"payloadDigest\":\"{}\",\"state\":\"unrecognized\"}}","a".repeat(64))).unwrap(),
                    "unbound_released"=>fs::write(&path,serde_json::to_vec(&marker).unwrap()).unwrap(),
                    _=> {marker.state=ReleaseState::Pending; fs::write(root.path().join("protection").join(format!("{RELEASE_PREFIX}{operation}.next")),serde_json::to_vec(&marker).unwrap()).unwrap();},
                }
        assert_eq!(
            active_maintenance_operation(root.path()).unwrap_err().code,
            ErrorCode::RestoreBusy,
            "{case}"
        );
        let result = BusinessRuntime::start_lazy(root.path().to_path_buf(), "mcp", || {
            panic!("uncertain marker must prevent business open")
        });
        assert!(
            matches!(result,Err(error) if error.code==ErrorCode::RestoreBusy),
            "{case}"
        );
        assert_eq!(
            db(root.path())
                .query_row("SELECT count(*) FROM business_participants", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }
    let (root, runtime, request) = fixture();
    let mut old = runtime
        .service()
        .unwrap()
        .detach_restore(&request, "local_ui")
        .unwrap();
    old.drain().unwrap();
    // Historical terminals have no release marker. They remain valid
    // inputs; the new protocol only owns files it explicitly creates.
    db(root.path())
        .execute(
            "UPDATE maintenance_sessions SET state='rolled_back' WHERE operation_id=?1",
            [&request.operation_id],
        )
        .unwrap();
    drop(old);
    assert!(active_maintenance_operation(root.path()).unwrap().is_none());
    drop(runtime.service().unwrap());
    runtime.shutdown().unwrap();
}
