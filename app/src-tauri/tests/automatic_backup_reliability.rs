#![cfg(feature = "mcp-test-support")]

use rusqlite::{params, Connection};
use std::process::{Command, Output, Stdio};
use jisi_lib::data::store::StoreBootstrap;
use tempfile::TempDir;
use uuid::Uuid;

fn run_once(root: &std::path::Path, date: &str, week: &str, offset: i32) -> Output {
    let output = Command::new(env!("CARGO_BIN_EXE_jisi"))
        .arg("--automatic-backup-test-root")
        .arg(root)
        .arg(date)
        .arg(week)
        .arg(offset.to_string())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("JISI_AUTOMATIC_BACKUP_TEST_OUTCOME="));
    output
}

#[test]
fn reserved_slot_survives_subprocess_restart_with_one_stable_identity() {
    let root = TempDir::new().unwrap();
    StoreBootstrap::open_for_mcp_test(root.path()).unwrap();
    let protection_root = root.path().join("protection");
    // Initialize the independent protection domain without claiming the tested day.
    run_once(root.path(), "2026-09-04", "2026-W36", 480);
    let connection = Connection::open(protection_root.join("protection.sqlite3")).unwrap();
    let operation_id = Uuid::new_v4().to_string();
    let backup_id = Uuid::new_v4().to_string();
    connection
        .execute(
            "INSERT INTO automatic_backup_slots(local_date,operation_id,backup_id,state,created_at,updated_at) VALUES(?1,?2,?3,'reserved',?4,?4)",
            params!["2026-09-05", operation_id, backup_id, "2026-09-05T00:00:00.000000Z"],
        )
        .unwrap();
    drop(connection);

    assert!(
        String::from_utf8_lossy(&run_once(root.path(), "2026-09-05", "2026-W36", 480).stdout)
            .contains("=published")
    );
    assert!(
        String::from_utf8_lossy(&run_once(root.path(), "2026-09-05", "2026-W36", 480).stdout)
            .contains("=noop")
    );

    let connection = Connection::open(protection_root.join("protection.sqlite3")).unwrap();
    let actual: (String, String, String) = connection
        .query_row(
            "SELECT operation_id,backup_id,state FROM automatic_backup_slots WHERE local_date='2026-09-05'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(actual.0, operation_id);
    assert_eq!(actual.1, backup_id);
    assert_eq!(actual.2, "published");
    let counts: (i64, i64) = connection
        .query_row(
            "SELECT (SELECT count(*) FROM protection_operations WHERE operation_id=?1),(SELECT count(*) FROM backup_artifacts WHERE backup_id=?2)",
            params![operation_id, backup_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(counts, (1, 1));
}

#[test]
fn concurrent_same_day_subprocesses_converge_to_one_slot_and_publication() {
    for round in 0..8 {
        let root = TempDir::new().unwrap();
        StoreBootstrap::open_for_mcp_test(root.path()).unwrap();
        let barrier = root.path().join("cold-init-barrier");
        std::fs::create_dir(&barrier).unwrap();
        let spawn = || {
            Command::new(env!("CARGO_BIN_EXE_jisi"))
                .arg("--automatic-backup-test-root")
                .arg(root.path())
                .arg("2026-09-05")
                .arg("2026-W36")
                .arg("480")
                .env("JISI_AUTO_BACKUP_TEST_INIT_BARRIER", &barrier)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap()
        };
        let first = spawn();
        let second = spawn();
        let first = first.wait_with_output().unwrap();
        let second = second.wait_with_output().unwrap();
        for output in [&first, &second] {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(
                (output.status.success() && stdout.contains("JISI_AUTOMATIC_BACKUP_TEST_OUTCOME="))
                    || (output.status.code() == Some(2)
                        && (stderr.contains("JISI_AUTOMATIC_BACKUP_TEST_ERROR=result_unknown")
                            || stderr.contains("JISI_AUTOMATIC_BACKUP_TEST_ERROR=storage_unavailable"))),
                "round {round}: unexpected contender result: status={:?} stdout={stdout} stderr={stderr}",
                output.status.code()
            );
        }
        assert!(
            first.status.success() || second.status.success(),
            "round {round}"
        );
        run_once(root.path(), "2026-09-05", "2026-W36", 480);

        let protection_root = root.path().join("protection");
        let connection = Connection::open(protection_root.join("protection.sqlite3")).unwrap();
        let counts: (i64, i64, i64, i64, String) = connection
            .query_row(
                "SELECT (SELECT count(*) FROM automatic_backup_slots),(SELECT count(*) FROM protection_operations WHERE actor_id='automatic_scheduler'),(SELECT count(*) FROM backup_artifacts WHERE kind='automatic'),(SELECT count(*) FROM protection_audit WHERE capability='CreateBackupV1'),state FROM automatic_backup_slots WHERE local_date='2026-09-05'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .unwrap();
        assert_eq!(counts, (1, 1, 1, 1, "published".into()), "round {round}");
        assert_eq!(
            std::fs::read_dir(&protection_root)
                .unwrap()
                .filter_map(Result::ok)
                .filter(|entry| entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".protection-init-"))
                .count(),
            0,
            "round {round}"
        );
    }
}
