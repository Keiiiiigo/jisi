use super::domain::D2Service;
use super::error::{ErrorCode, WorkbenchError};
use super::store::{APPLICATION_ID, SCHEMA_VERSION};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use rusqlite::{
    backup::Backup, params, Connection, OpenFlags, OptionalExtension, TransactionBehavior,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;
use time::{macros::format_description, OffsetDateTime};
use uuid::{Uuid, Version};

const PROTECTION_APPLICATION_ID: i64 = 0x5355_5052;
const PROTECTION_SCHEMA_VERSION: i64 = 1;
const MIGRATION_NAME: &str = "0001_protection_backup_restore";
const MIGRATION_CHECKSUM: &str = "757341a2c59878d60945091902e9887cc7b31017be54f8ecdff506afe96e35af";
const PRODUCT_ID: &str = "com.jisi.workbench";
const MANIFEST_VERSION: i64 = 2;
const ARTIFACT_FORMAT_VERSION: i64 = 2;

mod backup_files;
mod candidate;
mod journal;
mod maintenance;
mod participant_close;
mod pre_switch;
pub(crate) use participant_close::CloseIntent;

pub(crate) enum RestoreBinding {
    New,
    Prepared,
    Terminal,
}

/// Read-only request identity precedes the business gate and current generation.
pub(crate) fn restore_binding(
    root: &Path,
    request: &RestoreBackupV1Request,
    actor: &str,
) -> Result<RestoreBinding, WorkbenchError> {
    validate_schema(request.schema_version)?;
    validate_uuid(&request.operation_id)?;
    validate_uuid(&request.backup_id)?;
    validate_uuid(&request.store_generation)?;
    validate_digest(&request.artifact_digest)?;
    validate_digest(&request.preview_token)?;
    if actor.is_empty() {
        return Err(err(
            ErrorCode::ValidationFailed,
            "restore actor is required",
        ));
    }
    let Some(store) = ProtectionStore::open_existing_read_only(root)? else {
        return Ok(RestoreBinding::New);
    };
    let row: Option<(String,String,String,String,String,String,String)> = store.connection.query_row("SELECT actor_id,capability,target_type,target_id,precondition_canonical,payload_digest,outcome FROM protection_operations WHERE operation_id=?1",[&request.operation_id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?))).optional().map_err(storage)?;
    let Some((a, c, t, id, p, d, outcome)) = row else {
        return Ok(RestoreBinding::New);
    };
    let digest = canonical_digest(&serde_json::to_value(request).map_err(serialization)?)?;
    if a != actor
        || c != "RestoreBackupV1"
        || t != "backup"
        || id != request.backup_id
        || p != format!(
            "store_generation={};artifact={}",
            request.store_generation, request.artifact_digest
        )
        || d != digest
    {
        return Err(err(
            ErrorCode::OperationConflict,
            "restore operation binding differs",
        ));
    }
    match outcome.as_str() {
        "prepared" => Ok(RestoreBinding::Prepared),
        "committed" | "explicit_failed" => Ok(RestoreBinding::Terminal),
        _ => Err(err(
            ErrorCode::ResultUnknown,
            "restore outcome requires arbitration",
        )),
    }
}

pub(crate) fn restore_terminal_receipt(
    root: &Path,
    operation: &str,
    replayed: bool,
) -> Result<RestoreBackupV1Result, WorkbenchError> {
    let store = ProtectionStore::open_existing_read_only(root)?
        .ok_or_else(|| err(ErrorCode::ResultUnknown, "restore receipt unavailable"))?;
    let (outcome,result,error): (String,Option<String>,Option<String>)=store.connection.query_row("SELECT outcome,result_canonical,error_code FROM protection_operations WHERE operation_id=?1",[operation],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).map_err(storage)?;
    if outcome == "prepared" {
        return Err(err(ErrorCode::ResultUnknown, "restore is nonterminal"));
    }
    let published = (|| {
        if root
            .join("protection")
            .join(format!(".maintenance-release-{operation}.json"))
            .exists()
        {
            restore_coordination::abort_release_is_published(root, &store.connection, operation)
        } else {
            release::released(root, &store.connection, operation)
        }
    })()
    .map_err(|_| {
        err(
            ErrorCode::ResultUnknown,
            "restore release evidence requires arbitration",
        )
    })?;
    if !published {
        return Err(err(
            ErrorCode::ResultUnknown,
            "terminal release is not durable",
        ));
    }
    if outcome == "explicit_failed" {
        return Err(err(
            ErrorCode::from_str(error.as_deref().unwrap_or("storage_unavailable"))
                .unwrap_or(ErrorCode::StorageUnavailable),
            "restore explicitly failed",
        ));
    }
    if outcome != "committed" {
        return Err(err(ErrorCode::ResultUnknown, "restore is nonterminal"));
    }
    let mut result: RestoreBackupV1Result = serde_json::from_str(
        result
            .as_deref()
            .ok_or_else(|| err(ErrorCode::ResultUnknown, "restore result absent"))?,
    )
    .map_err(serialization)?;
    result.replayed = replayed;
    Ok(result)
}
mod release;
mod rollback;
mod switch;

#[cfg(feature = "mcp-test-support")]
pub use restore_coordination::test_support as restore_test_support;

/// Staged restore coordinator, not reachable from RestoreBackupV1 while
/// BR-R0 is active. It can prepare/drain/fence, verify safety and prepare an
/// isolated candidate, journal, one switch, safety rollback and terminal
/// publication. Public restore dispatch remains disabled by BR-R0.
pub(crate) mod restore_coordination {
    use super::*;
    use crate::data::runtime::{acquire_exclusive_gate, process_start_nonce, LocalReleaseGuard};
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::MetadataExt;

    const LEASE_NS: i64 = 3_000_000_000;
    const RELEASE_PREFIX: &str = ".maintenance-release-";

    #[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
    #[serde(rename_all = "snake_case")]
    enum ReleaseState {
        Pending,
        Released,
    }

    #[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct ReleaseMarker {
        version: u32,
        operation_id: String,
        payload_digest: String,
        state: ReleaseState,
    }

    fn marker_path(root: &Path, operation: &str) -> PathBuf {
        root.join(format!("{RELEASE_PREFIX}{operation}.json"))
    }

    fn read_marker(path: &Path, operation: &str) -> Result<ReleaseMarker, WorkbenchError> {
        validate_uuid(operation).map_err(|_| busy())?;
        let file = OpenOptions::new()
            .read(true)
            // A corrupt FIFO must not block before fstat can reject it.
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(path)
            .map_err(|_| busy())?;
        read_marker_file(&file, operation)
    }

    fn read_marker_file(file: &File, operation: &str) -> Result<ReleaseMarker, WorkbenchError> {
        let metadata = file.metadata().map_err(|_| busy())?;
        if !metadata.is_file()
            || metadata.nlink() != 1
            || metadata.uid() != unsafe { libc::geteuid() }
            || metadata.len() > 4096
        {
            return Err(busy());
        }
        let mut bytes = Vec::new();
        file.take(4097)
            .read_to_end(&mut bytes)
            .map_err(|_| busy())?;
        let marker: ReleaseMarker = serde_json::from_slice(&bytes).map_err(|_| busy())?;
        if marker.version != 1
            || marker.operation_id != operation
            || validate_uuid(operation).is_err()
            || validate_digest(&marker.payload_digest).is_err()
        {
            return Err(busy());
        }
        Ok(marker)
    }

    fn terminal_matches(
        connection: &Connection,
        marker: &ReleaseMarker,
    ) -> Result<bool, WorkbenchError> {
        // One SELECT is one read snapshot. Count ALL original audit rows: a
        // valid matching row plus a conflicting duplicate is not complete
        // terminal evidence. No current live facts or timestamps participate.
        connection
            .query_row(
                "SELECT EXISTS(
                SELECT 1 FROM maintenance_sessions s
                JOIN protection_operations p USING(operation_id)
                JOIN restore_attempts a USING(operation_id)
                WHERE s.operation_id=?1 AND s.state='rolled_back'
                  AND p.capability='RestoreBackupV1' AND p.outcome='explicit_failed'
                  AND p.error_code='write_drain_failed' AND p.payload_digest=?2
                  AND a.state='rolled_back' AND a.safety_backup_id IS NULL
                  AND a.candidate_generation IS NULL AND a.journal_basename IS NULL
                  AND (SELECT count(*) FROM protection_audit WHERE operation_id=p.operation_id)=1
                  AND EXISTS(SELECT 1 FROM protection_audit u
                    WHERE u.operation_id=p.operation_id AND u.actor_id=p.actor_id
                      AND u.target_id=p.target_id AND u.old_generation=a.expected_generation
                      AND u.capability='RestoreBackupV1' AND u.outcome='explicit_failed'
                      AND u.error_code='write_drain_failed' AND u.new_generation IS NULL
                      AND u.impact_canonical=?3)
            )",
                params![
                    marker.operation_id,
                    marker.payload_digest,
                    "{\"replaceCount\":0}"
                ],
                |row| row.get(0),
            )
            .map_err(storage)
    }

    /// The new Released inode is locked before rename until its directory
    /// barrier completes. Read-only admission must test THAT inode, not the
    /// replaced Pending inode. No repair, wait, or second durable truth here.
    fn released_marker_guard(
        path: &Path,
        operation: &str,
    ) -> Result<(File, ReleaseMarker), WorkbenchError> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(path)
            .map_err(|_| busy())?;
        let fd = file.metadata().map_err(|_| busy())?;
        if !fd.is_file() || fd.nlink() != 1 || fd.uid() != unsafe { libc::geteuid() } {
            return Err(busy());
        }
        file.try_lock_shared().map_err(|_| busy())?;
        let current = fs::symlink_metadata(path).map_err(|_| busy())?;
        if !current.is_file() || current.dev() != fd.dev() || current.ino() != fd.ino() {
            return Err(busy());
        }
        let marker = read_marker_file(&file, operation)?;
        let current = fs::symlink_metadata(path).map_err(|_| busy())?;
        if !current.is_file()
            || current.dev() != fd.dev()
            || current.ino() != fd.ino()
            || marker.state != ReleaseState::Released
        {
            return Err(busy());
        }
        Ok((file, marker))
    }

    pub(super) fn abort_release_is_published(
        root: &Path,
        connection: &Connection,
        operation: &str,
    ) -> Result<bool, WorkbenchError> {
        match fs::symlink_metadata(
            root.join("protection")
                .join(format!("{RELEASE_PREFIX}{operation}.next")),
        ) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            _ => return Ok(false),
        }
        let path = marker_path(&root.join("protection"), operation);
        if pre_switch::is_v2(&path).map_err(|_| busy())? {
            return pre_switch::released(root, connection, operation).map_err(|_| busy());
        }
        let (guard, marker) = released_marker_guard(&path, operation)?;
        let _publication = guard;
        Ok(marker.state == ReleaseState::Released && terminal_matches(connection, &marker)?)
    }

    /// Called AFTER the DB admission check. Reversing that order can miss a
    /// marker created between its scan and a just-committed terminal row.
    /// Historical terminals without a marker retain their existing behavior.
    pub(super) fn pending_release_operation(
        app_root: &Path,
        connection: Option<&Connection>,
    ) -> Result<Option<String>, WorkbenchError> {
        let root = app_root.join("protection");
        if !root.try_exists().map_err(|_| busy())? {
            return Ok(None);
        }
        let metadata = fs::symlink_metadata(&root).map_err(|_| busy())?;
        if !metadata.is_dir() || metadata.file_type().is_symlink() {
            return Err(busy());
        }
        let mut names = fs::read_dir(&root)
            .map_err(|_| busy())?
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| busy())?;
        names.sort();
        for name in names {
            if name
                .as_encoded_bytes()
                .starts_with(RELEASE_PREFIX.as_bytes())
                && name.to_str().is_none()
            {
                return Err(busy());
            }
            let Some(name) = name.to_str() else {
                continue;
            };
            let Some(suffix) = name.strip_prefix(RELEASE_PREFIX) else {
                continue;
            };
            let Some(operation) = suffix.strip_suffix(".json") else {
                return Err(busy());
            };
            if pre_switch::is_v2(&root.join(name)).map_err(|_| busy())? {
                if pre_switch::pending(app_root, connection, operation).map_err(|_| busy())? {
                    return Ok(Some(operation.to_owned()));
                }
                continue;
            }
            let marker = read_marker(&root.join(name), operation)?;
            if marker.state == ReleaseState::Pending {
                return Ok(Some(marker.operation_id));
            }
            let (_publication, marker) = match released_marker_guard(&root.join(name), operation) {
                Ok(guard) => guard,
                Err(_) => return Ok(Some(operation.to_owned())),
            };
            if !connection
                .map(|connection| terminal_matches(connection, &marker))
                .transpose()?
                .unwrap_or(false)
            {
                return Err(busy());
            }
        }
        Ok(None)
    }

    fn prepare_release_marker(
        root: &Path,
        connection: &Connection,
        fence: &Fence,
    ) -> Result<(), WorkbenchError> {
        prepare_release_marker_with_probe(root, connection, fence, &mut |_| Ok(()))
    }

    fn prepare_release_marker_with_probe(
        root: &Path,
        connection: &Connection,
        fence: &Fence,
        probe: &mut impl FnMut(&'static str) -> Result<(), WorkbenchError>,
    ) -> Result<(), WorkbenchError> {
        let digest:String=connection.query_row("SELECT payload_digest FROM protection_operations WHERE operation_id=?1 AND outcome='prepared'",[&fence.operation],|r|r.get(0)).map_err(storage)?;
        let marker = ReleaseMarker {
            version: 1,
            operation_id: fence.operation.clone(),
            payload_digest: digest,
            state: ReleaseState::Pending,
        };
        let path = marker_path(root, &fence.operation);
        if path.try_exists().map_err(storage)? {
            if read_marker(&path, &fence.operation)? != marker {
                return Err(busy());
            }
            OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
                .open(&path)
                .and_then(|file| file.sync_all())
                .map_err(storage)?;
        } else {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
                .open(&path)
                .map_err(storage)?;
            probe("abort_pending_created")?;
            file.write_all(&serde_json::to_vec(&marker).map_err(serialization)?)
                .map_err(storage)?;
            file.sync_all().map_err(storage)?;
        }
        probe("abort_pending_file_fsynced")?;
        // This durable blocker MUST exist before the terminal transaction may
        // commit; partial files and failed fsync remain fail-closed evidence.
        sync_dir(root)?;
        probe("abort_pending_directory_fsynced")
    }

    /// Retry publication of this exact already-terminal no-switch abort. No
    /// outcome, receipt, epoch or business data is rewritten. This also works
    /// after the original leader/lease was lost; only a fully verified durable
    /// terminal permits publication. No new restore is accepted here.
    fn finish_abort_release(app_root: &Path, operation: &str) -> Result<bool, WorkbenchError> {
        finish_abort_release_with_probe(app_root, operation, &mut |_| Ok(()))
    }

    fn finish_abort_release_with_probe(
        app_root: &Path,
        operation: &str,
        probe: &mut impl FnMut(&'static str) -> Result<(), WorkbenchError>,
    ) -> Result<bool, WorkbenchError> {
        validate_uuid(operation)?;
        let root = app_root.join("protection");
        let path = marker_path(&root, operation);
        if !path.try_exists().map_err(storage)? {
            return Ok(false);
        }
        if pre_switch::is_v2(&path).map_err(|_| busy())? {
            return pre_switch::publish(app_root, operation, false, &mut |_| Ok(()));
        }
        // Serialize publishers on the existing marker, without creating a
        // second durable identity. A loser retries startup; it never waits on
        // a stuck owner. After rename, an old-inode contender must re-read the
        // path and observe Released before doing any further publication.
        let publisher = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(&path)
            .map_err(|_| busy())?;
        let metadata = publisher.metadata().map_err(|_| busy())?;
        if !metadata.is_file()
            || metadata.nlink() != 1
            || metadata.uid() != unsafe { libc::geteuid() }
        {
            return Err(busy());
        }
        let initial = read_marker_file(&publisher, operation)?;
        if initial.state == ReleaseState::Released {
            // Immutable resync does not publish/rename. SH permits historical
            // readers and must not manufacture a new maintenance transition.
            publisher.try_lock_shared().map_err(|_| busy())?;
        } else {
            publisher.try_lock().map_err(|_| busy())?;
        }
        let current = fs::symlink_metadata(&path).map_err(|_| busy())?;
        if !current.is_file() || current.dev() != metadata.dev() || current.ino() != metadata.ino()
        {
            return Err(busy());
        }
        let mut borrowed = &publisher;
        std::io::Seek::rewind(&mut borrowed).map_err(storage)?;
        let mut marker = read_marker_file(&publisher, operation)?;
        if marker != initial {
            return Err(busy());
        }
        let store = ProtectionStore::open(app_root)?;
        if !terminal_matches(&store.connection, &marker)? {
            return if marker.state == ReleaseState::Pending {
                Ok(false)
            } else {
                Err(busy())
            };
        }
        if marker.state == ReleaseState::Released {
            // A process exit after rename is not proof of the directory
            // barrier. Original-ID startup/replay repeats only file/root
            // durability, never historical checkpoint or current-live facts.
            publisher.sync_all().map_err(storage)?;
            probe("abort_released_file_resynced")?;
            sync_dir(&root)?;
            probe("abort_released_directory_resynced")?;
            return Ok(true);
        }
        checkpoint(&store.connection, &store.root)?;
        probe("abort_publication_checkpointed")?;
        // Check again after checkpoint; a marker is never a substitute for
        // the immutable operation/session/attempt binding.
        if !terminal_matches(&store.connection, &marker)? {
            return Err(busy());
        }
        marker.state = ReleaseState::Released;
        let next = root.join(format!("{RELEASE_PREFIX}{operation}.next"));
        let publication = match OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&next)
        {
            Ok(mut file) => {
                file.write_all(&serde_json::to_vec(&marker).map_err(serialization)?)
                    .map_err(storage)?;
                file.sync_all().map_err(storage)?;
                file
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                // A fully written previous publication candidate may be
                // resumed. Partial/foreign/symlink candidates stay blocked.
                if read_marker(&next, operation)? != marker {
                    return Err(busy());
                }
                let file = OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
                    .open(&next)
                    .map_err(storage)?;
                file.sync_all().map_err(storage)?;
                file
            }
            Err(error) => return Err(storage(error)),
        };
        let metadata = publication.metadata().map_err(|_| busy())?;
        let current = fs::symlink_metadata(&next).map_err(|_| busy())?;
        if !metadata.is_file()
            || metadata.nlink() != 1
            || metadata.uid() != unsafe { libc::geteuid() }
            || !current.is_file()
            || current.dev() != metadata.dev()
            || current.ino() != metadata.ino()
        {
            return Err(busy());
        }
        publication.try_lock().map_err(|_| busy())?;
        let mut borrowed = &publication;
        std::io::Seek::rewind(&mut borrowed).map_err(storage)?;
        if read_marker_file(&publication, operation)? != marker {
            return Err(busy());
        }
        probe("abort_next_file_fsynced")?;
        fs::rename(&next, &path).map_err(storage)?;
        probe("abort_marker_renamed")?;
        sync_dir(&root)?;
        probe("abort_release_directory_fsynced")?;
        drop(publication);
        Ok(true)
    }

    /// Explicit runtime-startup repair only, never called by read-only
    /// admission/status queries. Nonterminal, malformed or unbound evidence
    /// remains blocked by normal admission; no new operation is accepted.
    pub(crate) fn resume_terminal_publication_on_startup(
        app_root: &Path,
    ) -> Result<(), WorkbenchError> {
        resume_terminal_publication_on_startup_with_probe(app_root, &mut |_| Ok(()))
    }

    pub(crate) fn resume_terminal_publication_on_startup_with_probe(
        app_root: &Path,
        probe: &mut impl FnMut(&'static str) -> Result<(), WorkbenchError>,
    ) -> Result<(), WorkbenchError> {
        let Some(store) = ProtectionStore::open_existing_read_only(app_root)? else {
            pending_release_operation(app_root, None)?;
            return Ok(());
        };
        let active: bool = store.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM maintenance_sessions WHERE state NOT IN('committed','rolled_back'))",
            [], |row| row.get(0)).map_err(storage)?;
        if active {
            return Ok(());
        }
        let Some(operation) = pending_release_operation(app_root, Some(&store.connection))? else {
            // A Released rename may have survived exit in this OS cache
            // without completing root fsync. Explicit startup completes that
            // original marker's barriers; read-only admission never does.
            let mut released = Vec::new();
            for entry in fs::read_dir(&store.root).map_err(|_| busy())? {
                let entry = entry.map_err(|_| busy())?;
                let name = entry.file_name();
                let Some(operation) = name
                    .to_str()
                    .and_then(|n| n.strip_prefix(RELEASE_PREFIX))
                    .and_then(|n| n.strip_suffix(".json"))
                else {
                    continue;
                };
                if !pre_switch::is_v2(&entry.path()).map_err(|_| busy())? {
                    let marker = read_marker(&entry.path(), operation)?;
                    if marker.state == ReleaseState::Released
                        && terminal_matches(&store.connection, &marker)?
                    {
                        released.push(operation.to_owned());
                    }
                }
            }
            drop(store);
            for operation in released {
                if !finish_abort_release_with_probe(app_root, &operation, probe)
                    .map_err(|_| busy())?
                {
                    return Err(busy());
                }
            }
            return Ok(());
        };
        let path = marker_path(&store.root, &operation);
        if !pre_switch::is_v2(&path).map_err(|_| busy())? {
            let marker = read_marker(&path, &operation)?;
            if !terminal_matches(&store.connection, &marker)? {
                return Ok(());
            }
        }
        drop(store);
        // Failure is a maintenance condition, not permission to open business.
        // The marker remains Pending on checkpoint/publish failure.
        if !finish_abort_release_with_probe(app_root, &operation, probe).map_err(|_| busy())? {
            return Err(busy());
        }
        Ok(())
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct Fence {
        operation: String,
        epoch: i64,
        leader: String,
        pid: i64,
        start: String,
        token: String,
        boot: String,
        deadline: i64,
    }

    struct Clock {
        boot: String,
        ns: i64,
    }

    struct AdoptionWait {
        operation: String,
        epoch: i64,
        token: String,
        boot: String,
        started_ns: i64,
    }

    impl AdoptionWait {
        fn new(fence: &Fence) -> Result<Self, WorkbenchError> {
            let now = clock()?;
            if now.boot != fence.boot || now.ns < 0 {
                return Err(busy());
            }
            Ok(Self {
                operation: fence.operation.clone(),
                epoch: fence.epoch,
                token: fence.token.clone(),
                boot: now.boot,
                started_ns: now.ns,
            })
        }
        fn ready(&self, fence: &Fence, now: &Clock) -> Result<bool, WorkbenchError> {
            if self.operation != fence.operation
                || self.epoch != fence.epoch
                || self.token != fence.token
                || self.boot != fence.boot
                || now.boot != self.boot
            {
                return Err(busy());
            }
            let elapsed = now
                .ns
                .checked_sub(self.started_ns)
                .filter(|n| *n >= 0)
                .ok_or_else(busy)?;
            Ok(elapsed >= 10_000_000_000)
        }
    }

    #[derive(Debug, PartialEq, Eq)]
    pub(crate) enum DrainProgress {
        WaitingForParticipants,
        WaitingForExclusive,
        Exclusive,
        Aborted,
    }

    #[derive(Debug, PartialEq, Eq)]
    pub(crate) enum SwitchProgress {
        OldUnswitched,
        Switched,
        RecoveryRequired,
        RollbackEligible,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum ExclusiveRelease {
        Held,
        UnlockUnknown,
        UnlockedPendingClose,
        Closed,
    }

    pub(crate) struct RestoreCoordinator {
        root: PathBuf,
        adoption_wait: AdoptionWait,
        fence: Fence,
        exclusive: Option<File>,
        exclusive_release: ExclusiveRelease,
        released_binding: Option<release::Marker>,
        pre_switch_binding: Option<pre_switch::Marker>,
        local_release_guard: Option<LocalReleaseGuard>,
        maintenance: Option<Connection>,
        candidate: Option<Connection>,
    }

    impl RestoreCoordinator {
        #[cfg(any(test, feature = "mcp-test-support"))]
        pub(crate) fn run_driver_with_probe(
            &mut self,
            probe: &mut impl FnMut(&'static str) -> Result<(), WorkbenchError>,
        ) -> Result<(), WorkbenchError> {
            // Finite durable dispatch, not a second persisted state machine.
            for _ in 0..12 {
                if self.pre_switch_binding.is_none() {
                    let path = self.root.join("protection").join(format!(
                        ".maintenance-release-{}.json",
                        self.fence.operation
                    ));
                    if path.exists() && pre_switch::is_v2(&path)? {
                        self.pre_switch_binding =
                            Some(pre_switch::read(&self.root, &self.fence.operation)?);
                    }
                }
                if let Some(marker) = self.pre_switch_binding.clone() {
                    self.fail_pre_switch_with_probe(
                        ErrorCode::from_str(&marker.error_code).ok_or_else(busy)?,
                        probe,
                    )?;
                    return Ok(());
                }
                let store =
                    ProtectionStore::open_existing_read_only(&self.root)?.ok_or_else(busy)?;
                let (stage,session,outcome):(String,String,String)=store.connection.query_row("SELECT r.state,m.state,p.outcome FROM restore_attempts r JOIN maintenance_sessions m USING(operation_id) JOIN protection_operations p USING(operation_id) WHERE operation_id=?1",[&self.fence.operation],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).map_err(storage)?;
                drop(store);
                if outcome != "prepared" {
                    if let Some(marker) = self.pre_switch_binding.clone() {
                        self.fail_pre_switch_with_probe(
                            ErrorCode::from_str(&marker.error_code).ok_or_else(busy)?,
                            probe,
                        )?;
                    } else if !Self::resume_abort_publication(&self.root, &self.fence.operation)? {
                        self.finish_restore_with_probe(probe)?;
                    }
                    return Ok(());
                }
                match stage.as_str() {
                    "prepared" => {
                        if session == "requested" {
                            self.detach()?;
                        }
                        if self.drain()? == DrainProgress::Aborted {
                            return Ok(());
                        }
                    }
                    "writes_drained" => {
                        if let Err(error) = self.prepare_safety_with_probe(probe) {
                            self.fail_pre_switch_with_probe(
                                ErrorCode::SafetyBackupRequired,
                                probe,
                            )?;
                            return Err(error);
                        }
                    }
                    "safety_verified" => {
                        if let Err(error) = self.prepare_candidate_with_probe(probe) {
                            self.fail_pre_switch_with_probe(
                                ErrorCode::CandidateStageFailed,
                                probe,
                            )?;
                            return Err(error);
                        }
                    }
                    "candidate_verified" => {
                        self.prepare_switch_ready_with_probe(probe)?;
                    }
                    "switch_ready" => {
                        let progress = self.switch_once_with_probe(probe)?;
                        match progress {
                            SwitchProgress::RollbackEligible => {
                                self.rollback_restore()?;
                                return Ok(());
                            }
                            SwitchProgress::RecoveryRequired => {
                                return Err(err(
                                    ErrorCode::ResultUnknown,
                                    "switch requires arbitration",
                                ))
                            }
                            SwitchProgress::OldUnswitched => {
                                return Err(err(
                                    ErrorCode::ResultUnknown,
                                    "rename permission already consumed",
                                ))
                            }
                            SwitchProgress::Switched => {}
                        }
                    }
                    "switched" | "reopen_verified" => {
                        if self.finish_restore_with_probe(probe).is_err() {
                            // The existing arbiter alone decides rollback qualification.
                            if self.reconcile_switch()? == SwitchProgress::RollbackEligible {
                                self.rollback_restore()?;
                            } else {
                                return Err(err(
                                    ErrorCode::ResultUnknown,
                                    "finish requires arbitration",
                                ));
                            }
                        }
                        return Ok(());
                    }
                    "rollback_required" => {
                        self.rollback_restore()?;
                        return Ok(());
                    }
                    _ => {
                        return Err(err(
                            ErrorCode::ResultUnknown,
                            "durable restore state requires arbitration",
                        ))
                    }
                }
            }
            Err(err(
                ErrorCode::ResultUnknown,
                "restore dispatch did not converge",
            ))
        }

        /// Private isolated stage only. Public BR-R0 is unchanged.
        #[cfg(any(test, feature = "mcp-test-support"))]
        pub(crate) fn fail_pre_switch(
            &mut self,
            error: ErrorCode,
        ) -> Result<RestoreBackupV1Result, WorkbenchError> {
            self.fail_pre_switch_with_probe(error, &mut |_| Ok(()))
        }
        #[cfg(any(test, feature = "mcp-test-support"))]
        pub(super) fn fail_pre_switch_with_probe(
            &mut self,
            error: ErrorCode,
            probe: &mut impl FnMut(&'static str) -> Result<(), WorkbenchError>,
        ) -> Result<RestoreBackupV1Result, WorkbenchError> {
            if let Some(marker) = self.pre_switch_binding.clone() {
                if self.exclusive_release != ExclusiveRelease::Held {
                    self.finish_local_release(probe)?;
                    return Ok(marker.result);
                }
                if self.exclusive.is_none() {
                    return Err(err(
                        ErrorCode::ResultUnknown,
                        "pre-switch original EX is not held",
                    ));
                }
                if pre_switch::publish(&self.root, &self.fence.operation, true, probe)? {
                    self.release_exclusive(probe)?;
                    return Ok(marker.result);
                }
            }
            if self.exclusive_release != ExclusiveRelease::Held
                || self.exclusive.is_none()
                || self.candidate.is_some()
            {
                return Err(err(
                    ErrorCode::ResultUnknown,
                    "pre-switch resources cannot safely close",
                ));
            }
            self.renew()?;
            if self.maintenance.is_some() {
                let live = self.root.join("data/workbench.sqlite3");
                self.close_maintenance(&live, probe)?;
            }
            let marker = pre_switch::prepare(&self.root, &self.fence.operation, error)?;
            let root = self.root.clone();
            let fence = self.fence.clone();
            pre_switch::persist_pending(&root, &marker, &mut || renew_safety_fence(&root, &fence))?;
            self.pre_switch_binding = Some(marker.clone());
            probe("pre_switch_pending_durable")?;
            // Reprove the full resource binding after durable pending, before commit.
            if pre_switch::prepare(&root, &self.fence.operation, error)? != marker {
                return Err(err(ErrorCode::ResultUnknown, "pre-switch binding changed"));
            }
            let mut store = ProtectionStore::open(&root)?;
            let tx = store
                .connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(storage)?;
            assert_fence(&tx, &self.fence, &clock()?)?;
            pre_switch::terminalize(&tx, &marker)?;
            probe("pre_switch_before_terminal_commit")?;
            assert_owner(&tx, &self.fence, &clock()?)?;
            tx.commit().map_err(storage)?;
            probe("pre_switch_terminal_committed")?;
            if !pre_switch::publish(&root, &self.fence.operation, true, probe)? {
                return Err(busy());
            }
            self.release_exclusive(probe)?;
            Ok(marker.result)
        }
        #[cfg(test)]
        pub(crate) fn test_elapsed_adoption_wait(&mut self) {
            self.adoption_wait.started_ns =
                clock().unwrap().ns.checked_sub(10_000_000_000).unwrap();
        }
        /// Same-operation safety rollback. A durable rollback_required journal
        /// consumes the rename permission; restart never attempts it again.
        pub(crate) fn rollback_restore(&mut self) -> Result<String, WorkbenchError> {
            self.rollback_restore_with_probe(&mut |_| Ok(()))
        }

        fn rollback_restore_with_probe(
            &mut self,
            probe: &mut impl FnMut(&'static str) -> Result<(), WorkbenchError>,
        ) -> Result<String, WorkbenchError> {
            let root = self.root.clone();
            let fence = self.fence.clone();
            let store = ProtectionStore::open_existing_read_only(&root)?.ok_or_else(busy)?;
            let outcome: String = store
                .connection
                .query_row(
                    "SELECT outcome FROM protection_operations WHERE operation_id=?1",
                    [&fence.operation],
                    |r| r.get(0),
                )
                .map_err(storage)?;
            if outcome != "prepared" {
                drop(store);
                return self.finish_restore_with_probe(probe);
            }
            self.check()?;
            if self.exclusive.is_none()
                || self.maintenance.is_some()
                || self.candidate.is_some()
                || read_fence(&store.connection, &fence.operation)?.1 != "switching"
            {
                return Err(busy());
            }
            drop(store);
            let (j, safety, safety_path) = match rollback_authorities(&root, &fence) {
                Ok(value) => value,
                Err(error) => {
                    self.require_recovery(probe)?;
                    return Err(error);
                }
            };
            if j.state == journal::State::Switched {
                // Rollback is not an alternative success action: a complete
                // valid new live must be committed by the normal finish path.
                if classify_switch(&root, &fence).is_ok_and(|(_, _, new)| new) {
                    return Err(busy());
                }
                self.ensure_switched_for_rollback(probe)?;
                let neutral = neutral_for_rollback(&root, &j)?;
                let target = root.join("data").join(&j.rollback_basename);
                rollback::prepare(
                    &safety_path,
                    &target,
                    &mut |path| {
                        renew_switch_fence(&root, &fence)?;
                        let result = verify_old_database(path, &safety);
                        assert_safety_fence(&root, &fence)?;
                        result
                    },
                    &mut |point| {
                        probe(point)?;
                        renew_switch_fence(&root, &fence)
                    },
                )?;
                release::publish(&root, &neutral, &mut |point| {
                    probe(point)?;
                    renew_switch_fence(&root, &fence)
                })?;
                journal::mark_rollback_required(&root, &j, &mut |point| {
                    probe(point)?;
                    renew_switch_fence(&root, &fence)
                })?;
                self.switch_transaction("rollback",probe,|tx,fence| exactly_one(tx.execute("UPDATE restore_attempts SET state='rollback_required',updated_at=?1 WHERE operation_id=?2 AND state IN('switched','reopen_verified')",params![timestamp()?,fence.operation]).map_err(storage)?))?;
                let mut pinned = switch::Pinned::open_rollback(&root, &j)?;
                // Only this live call chain obtained permission by publishing
                // switched -> rollback_required. No replay reaches this call.
                pinned.replace_once(&mut |point| {
                    probe(point)?;
                    renew_switch_fence(&root, &fence)
                })?;
                pinned.sync_live(&mut |point| {
                    probe(point)?;
                    renew_switch_fence(&root, &fence)
                })?;
            } else if !matches!(
                j.state,
                journal::State::RollbackRequired | journal::State::RolledBack
            ) {
                self.require_recovery(probe)?;
                return Err(busy());
            }
            let proof = (|| {
                let (current, safety, _) = rollback_authorities(&root, &fence)?;
                let pinned = switch::Pinned::open_rollback(&root, &current)?;
                if !pinned.candidate_missing() {
                    return Err(busy());
                }
                renew_switch_fence(&root, &fence)?;
                let result =
                    verify_old_database(&root.join("data").join(&current.live_basename), &safety);
                probe("rollback_old_verified")?;
                assert_safety_fence(&root, &fence)?;
                result?;
                pinned.sync_live(&mut |point| {
                    probe(point)?;
                    renew_switch_fence(&root, &fence)
                })?;
                if current.state == journal::State::RollbackRequired {
                    journal::mark_rolled_back(&root, &current, &mut |point| {
                        probe(point)?;
                        renew_switch_fence(&root, &fence)
                    })?;
                }
                Ok(())
            })();
            if let Err(error) = proof {
                self.require_recovery(probe)?;
                return Err(error);
            }
            // A crash after the journal but before the attempt is completed
            // may only advance the original attempt; never repeat the rename.
            self.switch_transaction("rollback",probe,|tx,fence|exactly_one(tx.execute("UPDATE restore_attempts SET state='rollback_required',updated_at=?1 WHERE operation_id=?2 AND state IN('switched','reopen_verified','rollback_required')",params![timestamp()?,fence.operation]).map_err(storage)?))?;
            self.finish_restore_with_probe(probe)
        }

        fn ensure_switched_for_rollback(
            &self,
            probe: &mut impl FnMut(&'static str) -> Result<(), WorkbenchError>,
        ) -> Result<(), WorkbenchError> {
            let store = ProtectionStore::open_existing_read_only(&self.root)?.ok_or_else(busy)?;
            let state: String = store
                .connection
                .query_row(
                    "SELECT state FROM restore_attempts WHERE operation_id=?1",
                    [&self.fence.operation],
                    |r| r.get(0),
                )
                .map_err(storage)?;
            if state == "switch_ready" {
                self.switch_transaction("switched",probe,|tx,fence|exactly_one(tx.execute("UPDATE restore_attempts SET state='switched',updated_at=?1 WHERE operation_id=?2 AND state='switch_ready'",params![timestamp()?,fence.operation]).map_err(storage)?))?;
            } else if !matches!(state.as_str(), "switched" | "reopen_verified") {
                return Err(busy());
            }
            Ok(())
        }

        fn require_recovery(
            &self,
            probe: &mut impl FnMut(&'static str) -> Result<(), WorkbenchError>,
        ) -> Result<(), WorkbenchError> {
            self.switch_transaction("recovery",probe,|tx,fence|{
                exactly_one(tx.execute("UPDATE restore_attempts SET state='recovery_required',updated_at=?1 WHERE operation_id=?2 AND state IN('switch_ready','switched','reopen_verified','rollback_required')",params![timestamp()?,fence.operation]).map_err(storage)?)?;
                exactly_one(tx.execute("UPDATE maintenance_sessions SET state='recovery_required',updated_at=?1 WHERE operation_id=?2 AND state='switching'",params![timestamp()?,fence.operation]).map_err(storage)?)
            })
        }

        /// Nonpublic stage 3b1. No rollback primitive or new restore dispatch.
        pub(crate) fn finish_restore(&mut self) -> Result<String, WorkbenchError> {
            self.finish_restore_with_probe(&mut |_| Ok(()))
        }

        fn finish_restore_with_probe(
            &mut self,
            probe: &mut impl FnMut(&'static str) -> Result<(), WorkbenchError>,
        ) -> Result<String, WorkbenchError> {
            if self.exclusive_release != ExclusiveRelease::Held {
                return self.finish_local_release(probe);
            }
            let root = self.root.clone();
            let fence = self.fence.clone();
            let store = ProtectionStore::open_existing_read_only(&root)?.ok_or_else(busy)?;
            if release::released(&root, &store.connection, &fence.operation)? {
                let marker = release::read(&root, &fence.operation)?;
                if self.exclusive.is_some() {
                    // A same-process retry after rename but failed directory
                    // fsync still owns EX: finish durability before unlock.
                    verify_completion_live(&root, &marker, &mut |point| {
                        probe(point)?;
                        renew_completion_fence(&root, &fence)
                    })?;
                    release::publish(&root, &marker, &mut |point| {
                        probe(point)?;
                        renew_completion_fence(&root, &fence)
                    })?;
                }
                self.released_binding = Some(marker);
                return self.release_exclusive(probe);
            }
            if self.exclusive.is_none() || self.maintenance.is_some() || self.candidate.is_some() {
                return Err(busy());
            }
            assert_owner(&store.connection, &fence, &clock()?)?;
            let outcome: String = store
                .connection
                .query_row(
                    "SELECT outcome FROM protection_operations WHERE operation_id=?1",
                    [&fence.operation],
                    |r| r.get(0),
                )
                .map_err(storage)?;
            if outcome != "prepared" {
                return self.publish_terminal_with_probe(probe);
            }
            if read_fence(&store.connection, &fence.operation)?.1 != "switching" {
                return Err(busy());
            }
            let marker_path = root
                .join("protection")
                .join(format!(".restore-release-{}.json", fence.operation));
            let marker_exists = match fs::symlink_metadata(&marker_path) {
                Ok(_) => true,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
                Err(error) => return Err(storage(error)),
            };
            let marker = if marker_exists {
                let marker = release::read(&root, &fence.operation)?;
                if marker.state != release::State::Pending || marker.version != 2 {
                    return Err(busy());
                }
                marker
            } else {
                let (journal, _, _) = match classify_switch(&root, &fence) {
                    Ok(value) => value,
                    Err(error) => {
                        assert_safety_fence(&root, &fence)?;
                        if rollback_authorities(&root, &fence)
                            .is_ok_and(|(j, _, _)| j.state == journal::State::Switched)
                        {
                            self.ensure_switched_for_rollback(probe)?;
                        } else {
                            self.require_recovery(probe)?;
                        }
                        return Err(error);
                    }
                };
                release::Marker::neutral(journal,store.connection.query_row("SELECT payload_digest FROM protection_operations WHERE operation_id=?1",[&fence.operation],|r|r.get(0)).map_err(storage)?)?
            };
            drop(store);
            // Pending must be durable before changing journal or any terminal.
            release::publish(&root, &marker, &mut |point| {
                probe(point)?;
                renew_completion_fence(&root, &fence)
            })?;
            let current_journal = journal::read(&root, &fence.operation)?;
            if marker.journal.state == journal::State::SwitchReady
                && current_journal.state == journal::State::SwitchReady
            {
                let ready = marker.journal.clone();
                journal::mark_old_terminal(&root, &ready, &mut |point| {
                    probe(point)?;
                    renew_completion_fence(&root, &fence)
                })?;
            }
            let final_journal = journal::read(&root, &fence.operation)?;
            let success = final_journal.state == journal::State::Switched;
            let marker = marker.select_terminal(final_journal, success)?;
            let verified = verify_completion_live(&root, &marker, &mut |point| {
                probe(point)?;
                renew_completion_fence(&root, &fence)
            });
            if let Err(error) = verified {
                self.classify_finish_failure(probe)?;
                return Err(error);
            }
            if marker.outcome == "committed" {
                self.completion_transaction("reopen",probe,|tx,fence| {
                    exactly_one(tx.execute("UPDATE restore_attempts SET state='reopen_verified',updated_at=?1 WHERE operation_id=?2 AND state IN('switched','reopen_verified')",params![timestamp()?,fence.operation]).map_err(storage)?)
                })?;
            }
            let verified = verify_completion_live(&root, &marker, &mut |point| {
                probe(point)?;
                renew_completion_fence(&root, &fence)
            });
            if let Err(error) = verified {
                self.classify_finish_failure(probe)?;
                return Err(error);
            }
            self.completion_transaction("terminal",probe,|tx,fence| {
                let state=if marker.outcome=="committed" {"committed"}else{"rolled_back"};
                exactly_one(tx.execute("UPDATE restore_attempts SET state=?1,updated_at=?2 WHERE operation_id=?3 AND state=?4",params![state,timestamp()?,fence.operation,if marker.outcome=="committed" {"reopen_verified"}else if marker.initial_journal.as_ref().is_some_and(|j|j.state==journal::State::SwitchReady){"switch_ready"}else{"rollback_required"}]).map_err(storage)?)?;
                let result=RestoreBackupV1Result {operation_id:fence.operation.clone(),outcome:marker.outcome.clone(),backup_id:marker.journal.backup_id.clone(),safety_backup_id:Some(marker.journal.safety_backup_id.clone()),old_store_generation:marker.journal.old_generation.clone(),new_store_generation:if marker.outcome=="committed"{Some(marker.generation.clone())}else{None},state:state.into(),replayed:false};
                exactly_one(tx.execute("UPDATE protection_operations SET outcome=?1,result_canonical=?2,error_code=?3,finished_at=?4 WHERE operation_id=?5 AND outcome='prepared' AND payload_digest=?6",params![marker.outcome,serde_json::to_string(&result).map_err(serialization)?,marker.error_code,timestamp()?,fence.operation,marker.payload_digest]).map_err(storage)?)?;
                let actor:String=tx.query_row("SELECT actor_id FROM protection_operations WHERE operation_id=?1",[&fence.operation],|r|r.get(0)).map_err(storage)?;
                insert_audit(tx,&actor,"RestoreBackupV1",&marker.journal.backup_id,&fence.operation,Some(&marker.journal.old_generation),result.new_store_generation.as_deref(),&marker.outcome,marker.error_code.as_deref(),&json!({"releaseProtocol":marker.version}),&timestamp()?)
            })?;
            self.publish_terminal_with_probe(probe)
        }

        fn publish_terminal_with_probe(
            &mut self,
            probe: &mut impl FnMut(&'static str) -> Result<(), WorkbenchError>,
        ) -> Result<String, WorkbenchError> {
            if self.exclusive.is_none() {
                return Err(busy());
            }
            let root = self.root.clone();
            let fence = self.fence.clone();
            let pending = release::read(&root, &fence.operation)?;
            if pending.state != release::State::Pending || pending.version != 2 {
                return Err(busy());
            }
            let store = ProtectionStore::open_existing_read_only(&root)?.ok_or_else(busy)?;
            assert_owner(&store.connection, &fence, &clock()?)?;
            let marker = select_committed_release(&root, &store.connection, &pending)?;
            if !release::terminal_matches(&store.connection, &marker, false)? {
                return Err(busy());
            }
            drop(store);
            verify_completion_live(&root, &marker, &mut |point| {
                probe(point)?;
                renew_completion_fence(&root, &fence)
            })?;
            // Re-checkpoint the original outcome, never rewrite it on replay.
            let store = ProtectionStore::open(&root)?;
            completion_checkpoint(&store, &fence, &mut |index| {
                probe(
                    [
                        "terminal_recheck_committed",
                        "terminal_recheck_checkpointed",
                        "terminal_recheck_main_fsynced",
                        "terminal_recheck_directory_fsynced",
                    ][index],
                )
            })?;
            let state = read_fence(&store.connection, &fence.operation)?.1;
            drop(store);
            if state == "switching" {
                self.completion_transaction("session",probe,|tx,fence| exactly_one(tx.execute("UPDATE maintenance_sessions SET state=?1,updated_at=?2 WHERE operation_id=?3 AND state='switching'",params![if marker.outcome=="committed"{"committed"}else{"rolled_back"},timestamp()?,fence.operation]).map_err(storage)?))?;
            } else {
                let store = ProtectionStore::open(&root)?;
                completion_checkpoint(&store, &fence, &mut |index| {
                    probe(
                        [
                            "session_recheck_committed",
                            "session_recheck_checkpointed",
                            "session_recheck_main_fsynced",
                            "session_recheck_directory_fsynced",
                        ][index],
                    )
                })?;
            }
            let store = ProtectionStore::open_existing_read_only(&root)?.ok_or_else(busy)?;
            if !release::terminal_matches(&store.connection, &marker, true)? {
                return Err(busy());
            }
            drop(store);
            verify_completion_live(&root, &marker, &mut |point| {
                probe(point)?;
                renew_completion_fence(&root, &fence)
            })?;
            release::publish(&root, &marker, &mut |point| {
                probe(point)?;
                renew_completion_fence(&root, &fence)
            })?;
            self.released_binding = Some(marker);
            self.release_exclusive(probe)
        }

        fn release_exclusive(
            &mut self,
            probe: &mut impl FnMut(&'static str) -> Result<(), WorkbenchError>,
        ) -> Result<String, WorkbenchError> {
            debug_assert_eq!(self.exclusive_release, ExclusiveRelease::Held);
            probe("before_completion_unlock")?;
            if self.pre_switch_binding.is_none() {
                assert_completion_owner(&self.root, &self.fence)?;
            }
            self.local_release_guard = Some(LocalReleaseGuard::install(
                &self.root,
                &self.fence.operation,
            )?);
            // From the first syscall attempt on, a retained descriptor is NOT
            // proof of EX ownership. Never run live/fence/publication again.
            self.exclusive_release = ExclusiveRelease::UnlockUnknown;
            self.finish_local_release(probe)
        }

        fn finish_local_release(
            &mut self,
            probe: &mut impl FnMut(&'static str) -> Result<(), WorkbenchError>,
        ) -> Result<String, WorkbenchError> {
            let outcome = if let Some(marker) = self.pre_switch_binding.as_ref() {
                if !pre_switch::binding_matches(&self.root, marker)? {
                    return Err(busy());
                }
                marker.result.outcome.clone()
            } else {
                let marker = self.released_binding.as_ref().ok_or_else(busy)?;
                let store =
                    ProtectionStore::open_existing_read_only(&self.root)?.ok_or_else(busy)?;
                let actual = release::read(&self.root, &self.fence.operation)?;
                let same_binding = if self.exclusive_release == ExclusiveRelease::Closed {
                    marker.closed_replay_matches(&actual)?
                } else {
                    actual == *marker
                };
                if !same_binding
                    || !release::released(&self.root, &store.connection, &self.fence.operation)?
                {
                    return Err(busy());
                }
                let outcome = marker.outcome.clone();
                drop(store);
                outcome
            };
            if self.exclusive_release == ExclusiveRelease::UnlockUnknown {
                let file = self.exclusive.as_ref().ok_or_else(busy)?;
                probe("completion_unlock_call")?;
                // SAFETY: the descriptor is still owned by this coordinator;
                // retry is only LOCK_UN on this FD, never a lock reacquisition.
                if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) } != 0 {
                    return Err(storage(std::io::Error::last_os_error()));
                }
                probe("completion_unlock_returned")?;
                self.exclusive_release = ExclusiveRelease::UnlockedPendingClose;
            }
            if self.exclusive_release == ExclusiveRelease::UnlockedPendingClose {
                probe("after_completion_unlock")?;
                drop(self.exclusive.take());
                self.exclusive_release = ExclusiveRelease::Closed;
                probe("after_completion_close")?;
            }
            if self.exclusive_release == ExclusiveRelease::Closed {
                if let Some(guard) = self.local_release_guard.as_ref() {
                    guard.clear()?;
                }
                self.local_release_guard.take();
            }
            Ok(outcome)
        }

        fn classify_finish_failure(
            &self,
            probe: &mut impl FnMut(&'static str) -> Result<(), WorkbenchError>,
        ) -> Result<(), WorkbenchError> {
            if rollback_authorities(&self.root, &self.fence)
                .is_ok_and(|(j, _, _)| j.state == journal::State::Switched)
            {
                self.ensure_switched_for_rollback(probe)
            } else {
                self.require_recovery(probe)
            }
        }

        fn completion_transaction(
            &self,
            stage: &str,
            probe: &mut impl FnMut(&'static str) -> Result<(), WorkbenchError>,
            action: impl FnOnce(&rusqlite::Transaction<'_>, &Fence) -> Result<(), WorkbenchError>,
        ) -> Result<(), WorkbenchError> {
            if self.exclusive.is_none() {
                return Err(busy());
            }
            renew_completion_fence(&self.root, &self.fence)?;
            let mut store = ProtectionStore::open(&self.root)?;
            store
                .connection
                .busy_timeout(Duration::from_millis(100))
                .map_err(storage)?;
            let tx = store
                .connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(storage)?;
            assert_owner(&tx, &self.fence, &clock()?)?;
            action(&tx, &self.fence)?;
            probe(match stage {
                "reopen" => "before_reopen_commit",
                "terminal" => "before_terminal_commit",
                _ => "before_terminal_session_commit",
            })?;
            assert_owner(&tx, &self.fence, &clock()?)?;
            tx.commit().map_err(storage)?;
            let points = match stage {
                "reopen" => [
                    "reopen_committed",
                    "reopen_checkpointed",
                    "reopen_main_fsynced",
                    "reopen_directory_fsynced",
                ],
                "terminal" => [
                    "terminal_committed",
                    "terminal_checkpointed",
                    "terminal_main_fsynced",
                    "terminal_directory_fsynced",
                ],
                _ => [
                    "terminal_session_committed",
                    "terminal_session_checkpointed",
                    "terminal_session_main_fsynced",
                    "terminal_session_directory_fsynced",
                ],
            };
            completion_checkpoint(&store, &self.fence, &mut |index| probe(points[index]))
        }

        pub(crate) fn take_over_terminal(
            root: &Path,
            operation: &str,
        ) -> Result<Self, WorkbenchError> {
            validate_uuid(operation)?;
            let exclusive = acquire_exclusive_gate(root)?;
            let pending = release::read(root, operation)?;
            if pending.state != release::State::Pending || pending.version != 2 {
                return Err(busy());
            }
            // A syntactically valid orphan marker is not authority to create
            // a protection database or configure a writer connection.
            let store = ProtectionStore::open_existing_read_only(root)?.ok_or_else(busy)?;
            let marker = select_committed_release(root, &store.connection, &pending)?;
            if !release::terminal_matches(&store.connection, &marker, false)? {
                return Err(busy());
            }
            verify_completion_live(root, &marker, &mut |_| Ok(()))?;
            let (old, state) = read_fence(&store.connection, operation)?;
            let now = clock()?;
            if old.boot == now.boot && old.deadline > now.ns && !proven_dead(old.pid, &old.start) {
                return Err(busy());
            }
            drop(store);
            let mut store = ProtectionStore::open(root)?;
            let fence = fresh_fence(
                operation.into(),
                old.epoch.checked_add(1).ok_or_else(busy)?,
                &now,
            )?;
            let tx = store
                .connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(storage)?;
            if read_fence(&tx, operation)? != (old.clone(), state.clone())
                || release::read(root, operation)? != pending
                || !release::terminal_matches(&tx, &marker, false)?
            {
                return Err(busy());
            }
            exactly_one(tx.execute("UPDATE maintenance_sessions SET leader_epoch=?1,leader_id=?2,leader_process_id=?3,leader_process_start_nonce=?4,leader_lease_token=?5,leader_boot_id=?6,leader_lease_until_continuous_ns=?7,updated_at=?8 WHERE operation_id=?9 AND state=?10 AND leader_epoch=?11 AND leader_lease_token=?12",params![fence.epoch,fence.leader,fence.pid,fence.start,fence.token,fence.boot,fence.deadline,timestamp()?,operation,state,old.epoch,old.token]).map_err(storage)?)?;
            assert_owner(&tx, &fence, &clock()?)?;
            tx.commit().map_err(storage)?;
            completion_checkpoint(&store, &fence, &mut |_| Ok(()))?;
            Ok(Self {
                root: root.into(),
                adoption_wait: AdoptionWait::new(&fence)?,
                fence,
                exclusive: Some(exclusive),
                exclusive_release: ExclusiveRelease::Held,
                released_binding: None,
                pre_switch_binding: None,
                local_release_guard: None,
                maintenance: None,
                candidate: None,
            })
        }

        /// Internal isolated stage only. Entering durable switching consumes
        /// the right to attempt rename, even if this process dies before it.
        pub(crate) fn switch_once(&mut self) -> Result<SwitchProgress, WorkbenchError> {
            self.switch_once_with_probe(&mut |_| Ok(()))
        }

        fn switch_once_with_probe(
            &mut self,
            probe: &mut impl FnMut(&'static str) -> Result<(), WorkbenchError>,
        ) -> Result<SwitchProgress, WorkbenchError> {
            self.check()?;
            if self.exclusive.is_none() || self.maintenance.is_some() || self.candidate.is_some() {
                return Err(busy());
            }
            let state = read_fence(
                &ProtectionStore::open_existing_read_only(&self.root)?
                    .ok_or_else(busy)?
                    .connection,
                &self.fence.operation,
            )?
            .1;
            if state != "exclusive" {
                return self.reconcile_switch_with_probe(probe);
            }
            let root = self.root.clone();
            let fence = self.fence.clone();
            let ready = journal::read(&root, &fence.operation)?;
            if ready.state != journal::State::SwitchReady {
                return Err(busy());
            }
            let mut pinned = switch::Pinned::open(&root, &ready)?;
            // Reuse complete source/safety/candidate/asset/FD proof and the
            // durable ready journal. Pin identities across those read opens.
            self.prepare_switch_ready_with_probe(probe)?;
            pinned.check()?;
            self.switch_transaction("switching", probe, |tx, fence| {
                exactly_one(tx.execute("UPDATE maintenance_sessions SET state='switching',updated_at=?1 WHERE operation_id=?2 AND state='exclusive'", params![timestamp()?,fence.operation]).map_err(storage)?)
            })?;
            let mut pulse = |point| {
                probe(point)?;
                renew_switch_fence(&root, &fence)
            };
            pinned.replace_once(&mut pulse)?;
            pinned.sync_live(&mut pulse)?;
            self.reconcile_switch_with_probe(probe)
        }

        /// Restart entry is explicit, same operation, EX-first take_over.
        /// Normal startup only observes the journal and stays closed.
        pub(crate) fn reconcile_switch(&mut self) -> Result<SwitchProgress, WorkbenchError> {
            self.reconcile_switch_with_probe(&mut |_| Ok(()))
        }

        fn reconcile_switch_with_probe(
            &mut self,
            probe: &mut impl FnMut(&'static str) -> Result<(), WorkbenchError>,
        ) -> Result<SwitchProgress, WorkbenchError> {
            self.check()?;
            if self.exclusive.is_none() || self.maintenance.is_some() || self.candidate.is_some() {
                return Err(busy());
            }
            let root = self.root.clone();
            let fence = self.fence.clone();
            let session = read_fence(
                &ProtectionStore::open_existing_read_only(&root)?
                    .ok_or_else(busy)?
                    .connection,
                &fence.operation,
            )?
            .1;
            if session == "recovery_required" {
                return Ok(SwitchProgress::RecoveryRequired);
            }
            if session != "switching" {
                return Err(busy());
            }
            renew_switch_fence(&root, &fence)?;
            let evidence = classify_switch(&root, &fence);
            // Failed or slow reads never license the next write on old lease.
            probe("switch_evidence_read")?;
            assert_safety_fence(&root, &fence)?;
            let (mut ready, pinned, is_new) = match evidence {
                Ok(value) => value,
                Err(_) => {
                    if rollback_authorities(&root, &fence)
                        .is_ok_and(|(j, _, _)| j.state == journal::State::Switched)
                    {
                        self.ensure_switched_for_rollback(probe)?;
                        return Ok(SwitchProgress::RollbackEligible);
                    }
                    self.require_recovery(probe)?;
                    return Ok(SwitchProgress::RecoveryRequired);
                }
            };
            if !is_new {
                return Ok(SwitchProgress::OldUnswitched);
            }
            let mut pulse = |point| {
                probe(point)?;
                renew_switch_fence(&root, &fence)
            };
            pinned.sync_live(&mut pulse)?;
            ready.state = journal::State::SwitchReady;
            journal::mark_switched(&root, &ready, &mut pulse)?;
            let attempt_state: String = ProtectionStore::open_existing_read_only(&root)?
                .ok_or_else(busy)?
                .connection
                .query_row(
                    "SELECT state FROM restore_attempts WHERE operation_id=?1",
                    [&fence.operation],
                    |r| r.get(0),
                )
                .map_err(storage)?;
            if attempt_state != "reopen_verified" {
                self.switch_transaction("switched", probe, |tx,fence| {
                exactly_one(tx.execute("UPDATE restore_attempts SET state='switched',updated_at=?1 WHERE operation_id=?2 AND state IN('switch_ready','switched')",params![timestamp()?,fence.operation]).map_err(storage)?)
            })?;
            }
            Ok(SwitchProgress::Switched)
        }

        fn switch_transaction(
            &self,
            stage: &'static str,
            probe: &mut impl FnMut(&'static str) -> Result<(), WorkbenchError>,
            action: impl FnOnce(&rusqlite::Transaction<'_>, &Fence) -> Result<(), WorkbenchError>,
        ) -> Result<(), WorkbenchError> {
            if self.exclusive.is_none() {
                return Err(busy());
            }
            renew_switch_fence(&self.root, &self.fence)?;
            let mut store = ProtectionStore::open(&self.root)?;
            store
                .connection
                .busy_timeout(Duration::from_millis(100))
                .map_err(storage)?;
            let tx = store
                .connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(storage)?;
            assert_fence(&tx, &self.fence, &clock()?)?;
            action(&tx, &self.fence)?;
            probe(match stage {
                "switching" => "before_switching_commit",
                "switched" => "before_switched_receipt_commit",
                "rollback" => "before_rollback_receipt_commit",
                _ => "before_recovery_commit",
            })?;
            assert_fence(&tx, &self.fence, &clock()?)?;
            tx.commit().map_err(storage)?;
            let points = match stage {
                "switching" => [
                    "switching_committed",
                    "switching_checkpointed",
                    "switching_main_fsynced",
                    "switching_directory_fsynced",
                ],
                "switched" => [
                    "switched_receipt_committed",
                    "switched_receipt_checkpointed",
                    "switched_receipt_main_fsynced",
                    "switched_receipt_directory_fsynced",
                ],
                "rollback" => [
                    "rollback_receipt_committed",
                    "rollback_receipt_checkpointed",
                    "rollback_receipt_main_fsynced",
                    "rollback_receipt_directory_fsynced",
                ],
                _ => [
                    "recovery_committed",
                    "recovery_checkpointed",
                    "recovery_main_fsynced",
                    "recovery_directory_fsynced",
                ],
            };
            fenced_switch_checkpoint(&store, &self.fence, &mut |index| probe(points[index]))
        }

        /// Phase 2B2 never opens ordinary business or performs the live switch.
        pub(crate) fn prepare_switch_ready(&mut self) -> Result<(), WorkbenchError> {
            self.prepare_switch_ready_with_probe(&mut |_| Ok(()))
        }

        fn prepare_switch_ready_with_probe(
            &mut self,
            probe: &mut impl FnMut(&'static str) -> Result<(), WorkbenchError>,
        ) -> Result<(), WorkbenchError> {
            self.check()?;
            if self.exclusive.is_none() || self.maintenance.is_some() || self.candidate.is_some() {
                return Err(busy());
            }
            let root = self.root.clone();
            let operation = self.fence.operation.clone();
            let store = ProtectionStore::open(&root)?;
            let (state,backup_id,artifact,safety_id,old_generation,old_digest,new_generation,reserved):(String,String,String,String,String,String,String,Option<String>)=store.connection.query_row(
                "SELECT state,backup_id,artifact_digest,safety_backup_id,expected_generation,pre_restore_business_digest,candidate_generation,journal_basename FROM restore_attempts WHERE operation_id=?1",
                [&operation],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?,r.get(7)?))).map_err(storage)?;
            let name = journal::basename(&operation);
            if !matches!(state.as_str(), "candidate_verified" | "switch_ready")
                || reserved.as_ref().is_some_and(|old| old != &name)
            {
                return Err(busy());
            }
            macro_rules! step {
                ($point:literal,$work:expr) => {
                    safety_io(&root, &self.fence, probe, $point, || $work)
                };
            }
            let source_summary = query_summary(&store.connection, &backup_id)?.ok_or_else(busy)?;
            let safety_summary = query_summary(&store.connection, &safety_id)?.ok_or_else(busy)?;
            if source_summary.validation_status != "verified"
                || source_summary.storage_state != "available"
                || source_summary.artifact_digest.as_deref() != Some(&artifact)
                || safety_summary.validation_status != "verified"
                || safety_summary.storage_state != "available"
            {
                return Err(busy());
            }
            let source = step!(
                "journal_source_manifest",
                read_and_validate_manifest(&store, &source_summary)
            )?;
            let safety = step!(
                "journal_safety_manifest",
                read_and_validate_manifest(&store, &safety_summary)
            )?;
            if safety.purpose_operation_id.as_deref() != Some(&operation)
                || safety.source_store_generation != old_generation
                || safety.business_digest != old_digest
            {
                return Err(busy());
            }
            let source_path = store
                .root
                .join("backups")
                .join(&backup_id)
                .join("business.sqlite3");
            step!(
                "journal_source_database",
                verify_business_database(&source_path, &source, None, None)
            )?;
            step!(
                "journal_safety_database",
                verify_business_database(
                    &store
                        .root
                        .join("backups")
                        .join(&safety_id)
                        .join("business.sqlite3"),
                    &safety,
                    None,
                    None
                )
            )?;
            let source_connection = step!(
                "journal_source_open",
                candidate::open_immutable(&source_path)
            )?;
            let conserved = step!(
                "journal_source_conserved",
                candidate::conserved_digest(&source_connection, source.user_version)
            )?;
            drop(source_connection);
            let candidate_name = format!(".restore-{operation}.candidate");
            let candidate_path = root.join("data").join(&candidate_name);
            let live = root.join("data/workbench.sqlite3");
            for path in [&candidate_path, &live] {
                step!(
                    "journal_no_live_or_candidate_fd",
                    maintenance::verify_closed(path, &maintenance::identities(path)?)
                )?;
            }
            let facts = step!(
                "journal_candidate_verified",
                verify_candidate_main(&candidate_path, &source, &new_generation, &conserved)
            )?;
            let live_connection = step!("journal_live_open", candidate::open_immutable(&live))?;
            step!(
                "journal_live_schema",
                super::super::store::verify_restore_candidate_schema(&live_connection)
            )?;
            let live_facts = step!("journal_live_facts", snapshot_facts(&live_connection))?;
            let integrity: String = live_connection
                .query_row("PRAGMA integrity_check", [], |r| r.get(0))
                .map_err(storage)?;
            if integrity != "ok"
                || live_facts.generation != old_generation
                || live_facts.digest != old_digest
                || live_facts.commit_seq != safety.source_commit_seq
                || live_facts.counts != safety.counts
            {
                return Err(busy());
            }
            drop(live_connection);
            step!(
                "journal_candidate_images",
                verify_installed_assets(&root, &source)
            )?;
            step!(
                "journal_old_images",
                verify_installed_assets(&root, &safety)
            )?;
            for path in [&candidate_path, &live] {
                step!(
                    "journal_final_fd_proof",
                    maintenance::verify_closed(path, &maintenance::identities(path)?)
                )?;
            }
            let expected = journal::Journal {
                version: 1,
                operation_id: operation.clone(),
                backup_id,
                safety_backup_id: safety_id,
                old_generation,
                candidate_generation: new_generation,
                old_digest,
                candidate_digest: facts.digest,
                live_basename: "workbench.sqlite3".into(),
                candidate_basename: candidate_name,
                rollback_basename: format!(".restore-{operation}.rollback"),
                state: journal::State::SwitchReady,
            };
            self.journal_transaction(probe,true,|tx,fence| {
                exactly_one(tx.execute("UPDATE restore_attempts SET journal_basename=?1,updated_at=?2 WHERE operation_id=?3 AND state IN('candidate_verified','switch_ready') AND (journal_basename IS NULL OR journal_basename=?1)",params![name,timestamp()?,fence.operation]).map_err(storage)?)
            })?;
            journal::publish(&root, &expected, &mut |point| {
                probe(point)?;
                renew_safety_fence(&root, &self.fence)
            })?;
            self.journal_transaction(probe,false,|tx,fence| {
                exactly_one(tx.execute("UPDATE restore_attempts SET state='switch_ready',updated_at=?1 WHERE operation_id=?2 AND state IN('candidate_verified','switch_ready') AND journal_basename=?3",params![timestamp()?,fence.operation,name]).map_err(storage)?)
            })
        }

        /// Unlike terminal publication this never opens admission. File syncs
        /// are separate fenced actions; an expired checkpoint cannot fall
        /// through into unfenced main/directory fsync or report durable ready.
        fn journal_transaction(
            &mut self,
            probe: &mut impl FnMut(&'static str) -> Result<(), WorkbenchError>,
            reservation: bool,
            action: impl FnOnce(&rusqlite::Transaction<'_>, &Fence) -> Result<(), WorkbenchError>,
        ) -> Result<(), WorkbenchError> {
            if self.exclusive.is_none() {
                return Err(busy());
            }
            renew_safety_fence(&self.root, &self.fence)?;
            let mut store = ProtectionStore::open(&self.root)?;
            store
                .connection
                .busy_timeout(Duration::from_millis(100))
                .map_err(storage)?;
            let tx = store
                .connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(storage)?;
            assert_fence(&tx, &self.fence, &clock()?)?;
            action(&tx, &self.fence)?;
            probe(if reservation {
                "before_journal_reservation_commit"
            } else {
                "before_journal_receipt_commit"
            })?;
            assert_fence(&tx, &self.fence, &clock()?)?;
            tx.commit().map_err(storage)?;
            let points = if reservation {
                [
                    "journal_reservation_committed",
                    "journal_reservation_checkpointed",
                    "journal_reservation_main_fsynced",
                    "journal_reservation_directory_fsynced",
                ]
            } else {
                [
                    "journal_receipt_committed",
                    "journal_receipt_checkpointed",
                    "journal_receipt_main_fsynced",
                    "journal_receipt_directory_fsynced",
                ]
            };
            probe(points[0])?;
            assert_safety_fence(&self.root, &self.fence)?;
            let (busy, log, done): (i64, i64, i64) = store
                .connection
                .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })
                .map_err(storage)?;
            if busy != 0 || (log >= 0 && done < log) {
                return Err(storage(
                    "journal protection checkpoint did not durably finish",
                ));
            }
            probe(points[1])?;
            assert_safety_fence(&self.root, &self.fence)?;
            sync_protection_main(&store.connection)?;
            probe(points[2])?;
            assert_safety_fence(&self.root, &self.fence)?;
            sync_dir(&store.root)?;
            probe(points[3])?;
            assert_safety_fence(&self.root, &self.fence)
        }

        /// Phase 2B1: no journal or live replacement. A failed partial candidate
        /// is retained for future arbitration, never overwritten on retry.
        pub(crate) fn prepare_candidate(&mut self) -> Result<SnapshotFacts, WorkbenchError> {
            self.prepare_candidate_with_probe(&mut |_| Ok(()))
        }

        pub(super) fn prepare_candidate_with_probe(
            &mut self,
            probe: &mut impl FnMut(&'static str) -> Result<(), WorkbenchError>,
        ) -> Result<SnapshotFacts, WorkbenchError> {
            self.check()?;
            if self.exclusive.is_none() || self.maintenance.is_some() || self.candidate.is_some() {
                return Err(busy());
            }
            let root = self.root.clone();
            let operation = self.fence.operation.clone();
            let store = ProtectionStore::open(&root)?;
            let (state, backup_id, artifact, safety_id, prior_generation): (String,String,String,Option<String>,Option<String>) = store.connection.query_row(
                "SELECT state,backup_id,artifact_digest,safety_backup_id,candidate_generation FROM restore_attempts WHERE operation_id=?1",
                [&operation], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).map_err(storage)?;
            if !matches!(state.as_str(), "safety_verified" | "candidate_verified") {
                return Err(busy());
            }
            let safety =
                query_summary(&store.connection, &safety_id.ok_or_else(busy)?)?.ok_or_else(busy)?;
            if safety.validation_status != "verified" || safety.storage_state != "available" {
                return Err(busy());
            }
            let summary = query_summary(&store.connection, &backup_id)?.ok_or_else(busy)?;
            if summary.validation_status != "verified"
                || summary.storage_state != "available"
                || summary.artifact_digest.as_deref() != Some(&artifact)
            {
                return Err(busy());
            }
            macro_rules! step {
                ($label:literal, $work:expr) => {
                    safety_io(&root, &self.fence, probe, $label, || $work)
                };
            }
            let safety_manifest = step!(
                "candidate_safety_manifest",
                read_and_validate_manifest(&store, &safety)
            )?;
            if safety_manifest.purpose_operation_id.as_deref() != Some(&operation) {
                return Err(busy());
            }
            let (old_generation, old_digest): (String,String) = store.connection.query_row(
                "SELECT expected_generation,pre_restore_business_digest FROM restore_attempts WHERE operation_id=?1",
                [&operation],|r|Ok((r.get(0)?,r.get(1)?))).map_err(storage)?;
            if safety_manifest.source_store_generation != old_generation
                || safety_manifest.business_digest != old_digest
            {
                return Err(busy());
            }
            step!(
                "candidate_safety_verified",
                verify_business_database(
                    &store
                        .root
                        .join("backups")
                        .join(&safety.backup_id)
                        .join("business.sqlite3"),
                    &safety_manifest,
                    None,
                    None
                )
            )?;
            let manifest = step!(
                "candidate_manifest_verified",
                read_and_validate_manifest(&store, &summary)
            )?;
            if !matches!(manifest.user_version, 7 | 8)
                || (manifest.user_version == 7 && !manifest.assets.is_empty())
            {
                return Err(err(
                    ErrorCode::RestoreVersionUnsupported,
                    "restore supports only v7 and v8",
                ));
            }
            let backup_dir = store.root.join("backups").join(&backup_id);
            let source_path = backup_dir.join("business.sqlite3");
            step!(
                "candidate_source_verified",
                verify_business_database(&source_path, &manifest, None, None)
            )?;
            let source = step!(
                "candidate_source_immutable",
                candidate::open_immutable(&source_path)
            )?;
            step!(
                "candidate_source_schema",
                super::super::store::verify_restore_candidate_schema(&source)
            )?;
            if snapshot_facts(&source)?.digest != manifest.business_digest {
                return Err(busy());
            }
            let conserved = step!(
                "candidate_source_conserved",
                candidate::conserved_digest(&source, manifest.user_version)
            )?;
            drop(source);
            // Reservation is durable before any candidate file action and is
            // never replaced by a newly generated UUID on a retry.
            let had_reservation = prior_generation.is_some();
            let generation = match prior_generation {
                Some(value) => value,
                None => {
                    let value = Uuid::new_v4().to_string();
                    self.transaction(|tx, fence| {
                        exactly_one(tx.execute("UPDATE restore_attempts SET candidate_generation=?1,updated_at=?2 WHERE operation_id=?3 AND state='safety_verified' AND candidate_generation IS NULL",params![value,timestamp()?,fence.operation]).map_err(storage)?)
                    })?;
                    value
                }
            };
            validate_uuid(&generation)?;
            if generation == manifest.source_store_generation || generation == old_generation {
                return Err(busy());
            }
            let path = root
                .join("data")
                .join(format!(".restore-{operation}.candidate"));
            let existing_candidate = match fs::symlink_metadata(&path) {
                Ok(_) => true,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
                Err(error) => return Err(storage(error)),
            };
            if existing_candidate && !had_reservation {
                return Err(err(
                    ErrorCode::ResultUnknown,
                    "candidate predates its durable reservation",
                ));
            }
            if state != "candidate_verified" && !existing_candidate {
                for suffix in ["-wal", "-shm", "-journal"] {
                    match fs::symlink_metadata(format!("{}{suffix}", path.display())) {
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                        _ => {
                            return Err(err(
                                ErrorCode::ResultUnknown,
                                "candidate sidecar already exists; no overwrite",
                            ))
                        }
                    }
                }
                // create_new rejects all pre-existing files, including dangling
                // links; partial candidates are recovery evidence, not scratch.
                candidate::copy_new(&source_path, &path, &mut |point| {
                    probe(point)?;
                    renew_safety_fence(&root, &self.fence)
                })?;
                if step!("candidate_copy_verified", file_sha256(&path))? != manifest.database.sha256
                {
                    return Err(err(
                        ErrorCode::BackupValidationFailed,
                        "candidate copy differs from verified source",
                    ));
                }
                renew_safety_fence(&root, &self.fence)?;
                self.candidate = Some(maintenance::open(&path)?);
                probe("candidate_open")?;
                assert_safety_fence(&root, &self.fence)?;
                let connection = self.candidate.as_ref().ok_or_else(busy)?;
                step!(
                    "candidate_wal",
                    connection
                        .pragma_update(None, "journal_mode", "WAL")
                        .map_err(storage)
                )?;
                step!(
                    "candidate_begin",
                    connection.execute_batch("BEGIN IMMEDIATE").map_err(storage)
                )?;
                if manifest.user_version == 7 {
                    super::super::store::migrate_restore_candidate_v7(connection, &mut |point| {
                        probe(point)?;
                        renew_safety_fence(&root, &self.fence)
                    })?;
                }
                step!("candidate_generation_written", connection.execute(
                    "UPDATE store_metadata SET store_generation=?1 WHERE id=1 AND store_generation=?2 AND commit_seq=?3",
                    params![generation,manifest.source_store_generation,manifest.source_commit_seq]).map_err(storage).and_then(exactly_one))?;
                if candidate::conserved_digest(connection, manifest.user_version)? != conserved {
                    return Err(busy());
                }
                verify_attachment_rows_match_manifest(connection, &manifest)?;
                step!(
                    "candidate_generation_committed",
                    connection.execute_batch("COMMIT").map_err(storage)
                )?;
                let identities = maintenance::identities(&path)?;
                renew_safety_fence(&root, &self.fence)?;
                maintenance::converge_with_probe(connection, &mut |point| {
                    probe(point)?;
                    assert_safety_fence(&root, &self.fence)
                })?;
                probe("candidate_converged")?;
                assert_safety_fence(&root, &self.fence)?;
                renew_safety_fence(&root, &self.fence)?;
                match self.candidate.take().ok_or_else(busy)?.close() {
                    Ok(()) => {}
                    Err((connection, error)) => {
                        self.candidate = Some(connection);
                        return Err(storage(error));
                    }
                }
                probe("candidate_closed")?;
                assert_safety_fence(&root, &self.fence)?;
                renew_safety_fence(&root, &self.fence)?;
                maintenance::verify_closed_with_probe(&path, &identities, &mut |point| {
                    probe(point)?;
                    assert_safety_fence(&root, &self.fence)
                })?;
                probe("candidate_closed_verified")?;
                assert_safety_fence(&root, &self.fence)?;
                step!(
                    "candidate_main_fsynced",
                    File::open(&path)
                        .and_then(|f| f.sync_all())
                        .map_err(storage)
                )?;
                step!(
                    "candidate_parent_fsynced",
                    sync_dir(path.parent().ok_or_else(busy)?)
                )?;
            }
            let identities = maintenance::identities(&path)?;
            step!(
                "candidate_no_sidecars",
                maintenance::verify_closed(&path, &identities)
            )?;
            if existing_candidate {
                step!(
                    "candidate_resume_verified",
                    verify_candidate_main(&path, &manifest, &generation, &conserved)
                )?;
            }
            // A previous owner may have closed a complete candidate but lost
            // the fsync/asset receipt. Reuse only via read-only full proof; never
            // reopen it for migration or generation writes. Partial files fail.
            step!(
                "candidate_retry_main_fsynced",
                File::open(&path)
                    .and_then(|f| f.sync_all())
                    .map_err(storage)
            )?;
            step!(
                "candidate_retry_parent_fsynced",
                sync_dir(path.parent().ok_or_else(busy)?)
            )?;
            let reopened = step!(
                "candidate_readonly_reopened",
                candidate::open_immutable(&path)
            )?;
            if step!(
                "candidate_schema_verified",
                super::super::store::verify_restore_candidate_schema(&reopened)
            )? != SCHEMA_VERSION
            {
                return Err(busy());
            }
            let integrity: String = reopened
                .query_row("PRAGMA integrity_check", [], |r| r.get(0))
                .map_err(storage)?;
            let facts = step!("candidate_facts", snapshot_facts(&reopened))?;
            if integrity != "ok"
                || facts.generation != generation
                || facts.commit_seq != manifest.source_commit_seq
                || candidate::conserved_digest(&reopened, manifest.user_version)? != conserved
            {
                return Err(err(
                    ErrorCode::RestoreVerificationFailed,
                    "candidate conservation or main-file verification failed",
                ));
            }
            verify_attachment_rows_match_manifest(&reopened, &manifest)?;
            reopened.close().map_err(|(_, error)| storage(error))?;
            step!(
                "candidate_reopen_closed",
                maintenance::verify_closed(&path, &identities)
            )?;
            probe("candidate_full_readonly_verified")?;
            assert_safety_fence(&root, &self.fence)?;
            install_backup_assets_with_progress(
                &backup_dir,
                &root,
                &manifest,
                &operation,
                &mut |point| {
                    probe(point)?;
                    renew_safety_fence(&root, &self.fence)
                },
            )?;
            step!(
                "candidate_assets_verified",
                verify_installed_assets(&root, &manifest)
            )?;
            probe("before_candidate_receipt")?;
            self.transaction(|tx,fence| {
                exactly_one(tx.execute("UPDATE restore_attempts SET state='candidate_verified',updated_at=?1 WHERE operation_id=?2 AND state IN('safety_verified','candidate_verified') AND candidate_generation=?3 AND journal_basename IS NULL",params![timestamp()?,fence.operation,generation]).map_err(storage)?)
            })?;
            Ok(facts)
        }

        /// Phase 2A only: prepare durable safety under EX. Never opens a
        /// D2Service, creates a candidate/journal, or replaces live. Failures
        /// retain the prepared operation and its artifacts for recovery.
        pub(crate) fn prepare_safety(&mut self) -> Result<String, WorkbenchError> {
            self.prepare_safety_with_probe(&mut |_| Ok(()))
        }

        pub(super) fn prepare_safety_with_probe(
            &mut self,
            probe: &mut impl FnMut(&'static str) -> Result<(), WorkbenchError>,
        ) -> Result<String, WorkbenchError> {
            self.prepare_safety_at(probe, None)
        }

        fn prepare_safety_at(
            &mut self,
            probe: &mut impl FnMut(&'static str) -> Result<(), WorkbenchError>,
            frozen_clock: Option<(&str, &LocalClock)>,
        ) -> Result<String, WorkbenchError> {
            self.check()?;
            if self.exclusive.is_none() || self.maintenance.is_some() {
                return Err(busy());
            }
            let root = self.root.clone();
            let operation = self.fence.operation.clone();
            let (now, local) = match frozen_clock {
                Some((now, local)) => (now.to_owned(), local.clone()),
                None => (timestamp()?, local_clock()?),
            };
            let proposed = Uuid::new_v4().to_string();
            let (backup_id, sequence, expected_generation, expected_digest, state) = self.transaction(|tx, fence| {
                let (state, safety, generation, digest): (String, Option<String>, String, String) = tx.query_row(
                    "SELECT state,safety_backup_id,expected_generation,pre_restore_business_digest FROM restore_attempts WHERE operation_id=?1",
                    [&fence.operation], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).map_err(storage)?;
                let session: String = tx.query_row("SELECT state FROM maintenance_sessions WHERE operation_id=?1", [&fence.operation], |r|r.get(0)).map_err(storage)?;
                if session != "exclusive" || !matches!(state.as_str(), "writes_drained" | "safety_verified") { return Err(busy()); }
                if let Some(id) = safety {
                    let seq = tx.query_row("SELECT catalog_seq FROM backup_artifacts WHERE backup_id=?1 AND kind='safety' AND purpose_operation_id=?2",params![id,fence.operation],|r|r.get::<_,i64>(0)).map_err(storage)?;
                    return Ok((id,seq,generation,digest,state));
                }
                let seq: i64=tx.query_row("SELECT COALESCE(MAX(catalog_seq),0)+1 FROM backup_artifacts",[],|r|r.get(0)).map_err(storage)?;
                tx.execute("INSERT INTO backup_artifacts(backup_id,catalog_seq,kind,validation_status,storage_state,relative_dir,created_at,local_date,local_iso_week,local_utc_offset_minutes,app_version,purpose_operation_id) VALUES(?1,?2,'safety','unverified','staging',?1,?3,?4,?5,?6,?7,?8)",params![proposed,seq,now,local.date,local.iso_week,local.offset_minutes,env!("CARGO_PKG_VERSION"),fence.operation]).map_err(storage)?;
                exactly_one(tx.execute("UPDATE restore_attempts SET safety_backup_id=?1,updated_at=?2 WHERE operation_id=?3 AND state='writes_drained' AND safety_backup_id IS NULL",params![proposed,now,fence.operation]).map_err(storage)?)?;
                Ok((proposed.clone(),seq,generation,digest,state))
            })?;
            let store = ProtectionStore::open(&root)?;
            let _artifact_owner = backup_files::owner(&store.root)?;
            // The reservation, not the wall clock of a retry, owns every
            // manifest metadata field (including a retry on another local day).
            let (now,date,week,offset,app_version):(String,String,String,i32,String)=store.connection.query_row(
                "SELECT created_at,local_date,local_iso_week,local_utc_offset_minutes,app_version FROM backup_artifacts WHERE backup_id=?1 AND kind='safety' AND purpose_operation_id=?2",
                params![backup_id,operation],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).map_err(storage)?;
            let local = LocalClock {
                date,
                iso_week: week,
                offset_minutes: offset,
            };
            macro_rules! safety_step {
                ($label:literal, $work:expr) => {
                    safety_io(&root, &self.fence, probe, $label, || $work)
                };
            }
            let final_dir = store.root.join("backups").join(&backup_id);
            if state == "safety_verified" {
                let summary = query_summary(&store.connection, &backup_id)?.ok_or_else(busy)?;
                let manifest = read_and_validate_manifest(&store, &summary)?;
                if manifest.purpose_operation_id.as_deref() != Some(&operation)
                    || manifest.source_store_generation != expected_generation
                    || manifest.business_digest != expected_digest
                    || manifest.created_at != now
                    || manifest.local_date != local.date
                    || manifest.local_iso_week != local.iso_week
                    || manifest.local_utc_offset_minutes != local.offset_minutes
                    || manifest.app_version != app_version
                {
                    return Err(busy());
                }
                safety_step!(
                    "safety_replay_verify",
                    verify_business_database(
                        &final_dir.join("business.sqlite3"),
                        &manifest,
                        None,
                        None,
                    )
                )?;
                return Ok(backup_id);
            }
            let staging = store
                .root
                .join(".staging")
                .join(format!("{operation}-{backup_id}"));
            let (s, f) = (
                backup_files::exists(&staging)?,
                backup_files::exists(&final_dir)?,
            );
            if s && f {
                return Err(err(
                    ErrorCode::ResultUnknown,
                    "safety has multiple retained roots",
                ));
            }
            if s || f {
                let summary = query_summary(&store.connection, &backup_id)?.ok_or_else(busy)?;
                if summary.storage_state != "staging" {
                    return Err(busy());
                }
                let directory = if s { &staging } else { &final_dir };
                let manifest = safety_step!(
                    "safety_resume_manifest",
                    candidate_manifest(
                        &store,
                        &summary,
                        directory,
                        &expected_generation,
                        Some(&operation)
                    )
                )?;
                if manifest.business_digest != expected_digest {
                    return Err(err(
                        ErrorCode::ResultUnknown,
                        "safety retained candidate is not the frozen old facts",
                    ));
                }
                safety_step!(
                    "safety_resume_verify",
                    verify_business_database(
                        &directory.join("business.sqlite3"),
                        &manifest,
                        None,
                        None
                    )
                )?;
                safety_step!(
                    "safety_resume_assets",
                    verify_backup_assets(directory, &manifest)
                )?;
                if s {
                    safety_step!(
                        "safety_resume_publish",
                        maintenance::publish_new_directory(&staging, &final_dir)
                    )?;
                }
                safety_step!(
                    "safety_resume_source_fsync",
                    sync_dir(&store.root.join(".staging"))
                )?;
                safety_step!(
                    "safety_resume_target_fsync",
                    sync_dir(&store.root.join("backups"))
                )?;
                self.transaction(|tx,fence| {
                    exactly_one(tx.execute("UPDATE backup_artifacts SET validation_status='verified',storage_state='available',manifest_digest=?1,artifact_digest=?1,database_digest=?2,database_bytes=?3,source_application_id=?4,source_user_version=?5,source_store_generation=?6,source_commit_seq=?7,verified_at=?8,published_at=?8 WHERE backup_id=?9 AND kind='safety' AND purpose_operation_id=?10 AND storage_state='staging'",params![manifest.artifact_digest,manifest.database.sha256,manifest.database.bytes as i64,manifest.application_id,manifest.user_version,manifest.source_store_generation,manifest.source_commit_seq,timestamp()?,backup_id,fence.operation]).map_err(storage)?)?;
                    exactly_one(tx.execute("UPDATE restore_attempts SET state='safety_verified',updated_at=?1 WHERE operation_id=?2 AND state='writes_drained' AND safety_backup_id=?3",params![timestamp()?,fence.operation,backup_id]).map_err(storage)?)?;
                    tx.execute("UPDATE protection_metadata SET catalog_version=catalog_version+1,updated_at=?1 WHERE id=1",[timestamp()?]).map_err(storage)?;
                    Ok(())
                })?;
                return Ok(backup_id);
            }
            let live = root.join("data/workbench.sqlite3");
            self.renew()?;
            assert_safety_fence(&root, &self.fence)?;
            self.maintenance = Some(maintenance::open(&live)?);
            let build = (|| {
                probe("maintenance_open")?;
                assert_safety_fence(&root, &self.fence)?;
                let source = self.maintenance.as_ref().ok_or_else(busy)?;
                live_converge(&root, &self.fence, source, probe, "maintenance_checkpoint")?;
                let before = safety_step!("safety_source_facts", snapshot_facts(source))?;
                if before.generation != expected_generation || before.digest != expected_digest {
                    return Err(busy());
                }
                safety_step!(
                    "safety_staging_create",
                    fs::create_dir(&staging).map_err(storage)
                )?;
                safety_step!("safety_staging", sync_dir(&store.root.join(".staging")))?;
                let candidate = staging.join("business.sqlite3");
                let mut destination = safety_step!(
                    "safety_destination_open",
                    Connection::open_with_flags(
                        maintenance::sqlite_path(&candidate)?,
                        OpenFlags::SQLITE_OPEN_READ_WRITE
                            | OpenFlags::SQLITE_OPEN_CREATE
                            | OpenFlags::SQLITE_OPEN_NO_MUTEX
                            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
                    )
                    .map_err(storage)
                )?;
                let backup = Backup::new(source, &mut destination).map_err(storage)?;
                loop {
                    match safety_step!("safety_backup_step", backup.step(64).map_err(storage))? {
                        rusqlite::backup::StepResult::Done => break,
                        rusqlite::backup::StepResult::More => {}
                        _ => return Err(storage("safety Online Backup busy or locked")),
                    }
                }
                drop(backup);
                safety_step!(
                    "safety_destination_checkpoint",
                    destination
                        .pragma_update(None, "journal_mode", "DELETE")
                        .map_err(storage)
                )?;
                safety_step!(
                    "safety_copy",
                    destination.close().map_err(|(_, error)| storage(error))
                )?;
                safety_step!(
                    "safety_database_fsync",
                    File::open(&candidate)
                        .and_then(|file| file.sync_all())
                        .map_err(storage)
                )?;
                let snapshot = open_read_only(&candidate)?;
                let facts = safety_step!("safety_snapshot_facts", snapshot_facts(&snapshot))?;
                let assets = copy_idea_assets_into_backup_with_progress(
                    &root,
                    &snapshot,
                    &staging,
                    &mut |point| {
                        probe(point)?;
                        // A post-I/O pulse checks the old deadline before renewing;
                        // it cannot resurrect a lease lost during the last action.
                        renew_safety_fence(&root, &self.fence)
                    },
                )?;
                snapshot.close().map_err(|(_, error)| storage(error))?;
                probe("safety_assets")?;
                renew_safety_fence(&root, &self.fence)?;
                let mut manifest = BackupManifestV1 {
                    manifest_version: MANIFEST_VERSION,
                    artifact_format_version: ARTIFACT_FORMAT_VERSION,
                    backup_id: backup_id.clone(),
                    kind: BackupKindV1::Safety,
                    catalog_sequence: sequence,
                    created_at: now.clone(),
                    local_date: local.date.clone(),
                    local_iso_week: local.iso_week.clone(),
                    local_utc_offset_minutes: local.offset_minutes,
                    product_id: PRODUCT_ID.into(),
                    app_version,
                    application_id: APPLICATION_ID,
                    user_version: SCHEMA_VERSION,
                    source_store_generation: facts.generation,
                    source_commit_seq: facts.commit_seq,
                    database: BackupDatabaseV1 {
                        name: "business.sqlite3".into(),
                        bytes: fs::metadata(&candidate).map_err(storage)?.len(),
                        sha256: safety_step!("safety_database_digest", file_sha256(&candidate))?,
                    },
                    assets,
                    legacy_empty_assets_omitted: false,
                    business_digest: facts.digest,
                    counts: facts.counts,
                    exclusions: EXCLUSIONS.iter().map(|s| (*s).to_owned()).collect(),
                    purpose_operation_id: Some(operation.clone()),
                    artifact_digest: String::new(),
                };
                manifest.artifact_digest = manifest_digest(&manifest)?;
                let manifest_bytes = serde_json::to_vec(&manifest).map_err(serialization)?;
                let mut manifest_file = safety_step!(
                    "safety_manifest_create",
                    OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(staging.join("manifest.json"))
                        .map_err(storage)
                )?;
                safety_step!(
                    "safety_manifest_write",
                    manifest_file.write_all(&manifest_bytes).map_err(storage)
                )?;
                safety_step!(
                    "safety_manifest_file_fsync",
                    manifest_file.sync_all().map_err(storage)
                )?;
                drop(manifest_file);
                safety_step!("safety_manifest_fsync", sync_dir(&staging))?;
                safety_step!(
                    "safety_staging_assets_verify",
                    verify_backup_assets(&staging, &manifest)
                )?;
                safety_step!(
                    "safety_staging_database_verify",
                    verify_business_database(&candidate, &manifest, Some(source), None)
                )?;
                if manifest.source_store_generation != expected_generation
                    || manifest.business_digest != expected_digest
                {
                    return Err(busy());
                }
                probe("safety_verified")?;
                renew_safety_fence(&root, &self.fence)?;
                Ok(manifest)
            })();
            // Only close while fenced; an expired owner or failed close keeps
            // the connection and EX together. No verified state is published.
            let closed = self.close_maintenance(&live, probe);
            closed?;
            let manifest = build?;
            probe("before_safety_publish")?;
            self.renew()?;
            // Only a new directory owned by this reserved identity is moved;
            // never live, never an unknown destination.
            if final_dir.try_exists().map_err(storage)? {
                return Err(busy());
            }
            safety_step!(
                "safety_publish_rename",
                maintenance::publish_new_directory(&staging, &final_dir)
            )?;
            safety_step!(
                "safety_publish_source_fsync",
                sync_dir(&store.root.join(".staging"))
            )?;
            safety_step!("safety_published", sync_dir(&store.root.join("backups")))?;
            safety_step!(
                "safety_published_assets_verify",
                verify_backup_assets(&final_dir, &manifest)
            )?;
            safety_step!(
                "safety_published_database_verify",
                verify_business_database(
                    &final_dir.join("business.sqlite3"),
                    &manifest,
                    None,
                    None
                )
            )?;
            let mut published_summary =
                query_summary(&store.connection, &backup_id)?.ok_or_else(busy)?;
            published_summary.storage_state = "available".into();
            published_summary.artifact_digest = Some(manifest.artifact_digest.clone());
            safety_step!(
                "safety_published_manifest_verify",
                read_and_validate_manifest(&store, &published_summary)
            )?;
            probe("before_safety_receipt")?;
            self.transaction(|tx,fence| {
                exactly_one(tx.execute("UPDATE backup_artifacts SET validation_status='verified',storage_state='available',manifest_digest=?1,artifact_digest=?1,database_digest=?2,database_bytes=?3,source_application_id=?4,source_user_version=?5,source_store_generation=?6,source_commit_seq=?7,verified_at=?8,published_at=?8 WHERE backup_id=?9 AND kind='safety' AND purpose_operation_id=?10 AND storage_state='staging'",params![manifest.artifact_digest,manifest.database.sha256,manifest.database.bytes as i64,manifest.application_id,manifest.user_version,manifest.source_store_generation,manifest.source_commit_seq,timestamp()?,backup_id,fence.operation]).map_err(storage)?)?;
                exactly_one(tx.execute("UPDATE restore_attempts SET state='safety_verified',updated_at=?1 WHERE operation_id=?2 AND state='writes_drained' AND safety_backup_id=?3",params![timestamp()?,fence.operation,backup_id]).map_err(storage)?)?;
                tx.execute("UPDATE protection_metadata SET catalog_version=catalog_version+1,updated_at=?1 WHERE id=1",[timestamp()?]).map_err(storage)?;
                Ok(())
            })?;
            Ok(backup_id)
        }

        fn close_maintenance(
            &mut self,
            live: &Path,
            probe: &mut impl FnMut(&'static str) -> Result<(), WorkbenchError>,
        ) -> Result<(), WorkbenchError> {
            // Closing SQLite may itself checkpoint. No cleanup exception lets
            // an expired owner perform either explicit or implicit live I/O.
            if self.exclusive.is_none() {
                return Err(busy());
            }
            if assert_safety_fence(&self.root, &self.fence).is_err() {
                return Err(err(
                    ErrorCode::ResultUnknown,
                    "maintenance close requires arbitration; connection and EX retained",
                ));
            }
            let identities = maintenance::identities(live)?;
            let connection = self.maintenance.as_ref().ok_or_else(busy)?;
            probe("before_maintenance_converge")?;
            live_converge(
                &self.root,
                &self.fence,
                connection,
                probe,
                "maintenance_converged",
            )?;
            probe("before_maintenance_close")?;
            renew_safety_fence(&self.root, &self.fence)?;
            match self.maintenance.take().ok_or_else(busy)?.close() {
                Ok(()) => {}
                Err((connection, error)) => {
                    self.maintenance = Some(connection);
                    return Err(storage(error));
                }
            }
            probe("maintenance_closed")?;
            assert_safety_fence(&self.root, &self.fence)?;
            live_verify_closed(&self.root, &self.fence, live, &identities, probe)?;
            probe("before_maintenance_main_fsync")?;
            safety_io(
                &self.root,
                &self.fence,
                probe,
                "maintenance_main_fsynced",
                || {
                    File::open(live)
                        .and_then(|file| file.sync_all())
                        .map_err(storage)
                },
            )?;
            probe("before_maintenance_directory_fsync")?;
            safety_io(
                &self.root,
                &self.fence,
                probe,
                "maintenance_directory_fsynced",
                || sync_dir(live.parent().ok_or_else(busy)?),
            )
        }

        pub(crate) fn prepare(
            service: &D2Service,
            request: &RestoreBackupV1Request,
            actor: &str,
        ) -> Result<Self, WorkbenchError> {
            validate_schema(request.schema_version)?;
            validate_uuid(&request.operation_id)?;
            validate_uuid(&request.store_generation)?;
            validate_digest(&request.preview_token)?;
            if actor.is_empty() {
                return Err(err(
                    ErrorCode::ValidationFailed,
                    "restore actor is required",
                ));
            }
            let root = service.store.root.clone();
            let mut store = ProtectionStore::open(&root)?;
            let digest = canonical_digest(&serde_json::to_value(request).map_err(serialization)?)?;
            let precondition = format!(
                "store_generation={};artifact={}",
                request.store_generation, request.artifact_digest
            );
            // Replay/conflict precedes preview/generation checks forever. The
            // staged constructor never restarts an already-bound operation.
            if replay_operation::<RestoreBackupV1Result>(
                &store.connection,
                &request.operation_id,
                actor,
                "RestoreBackupV1",
                "backup",
                &request.backup_id,
                &precondition,
                &digest,
            )?
            .is_some()
            {
                return Err(err(
                    ErrorCode::OperationConflict,
                    "restore is already terminal; replay its receipt",
                ));
            }
            let preview = service.preview_restore_backup_v1(&PreviewRestoreBackupV1Request {
                schema_version: request.schema_version,
                backup_id: request.backup_id.clone(),
                artifact_digest: request.artifact_digest.clone(),
                store_generation: request.store_generation.clone(),
            })?;
            if preview.preview_token != request.preview_token {
                return Err(err(
                    ErrorCode::RestorePreviewStale,
                    "restore preview changed",
                ));
            }
            let sampled_clock = clock()?;
            let fence = fresh_fence(request.operation_id.clone(), 1, &sampled_clock)?;
            let now = timestamp()?;
            backup_test_point(
                &root,
                &request.operation_id,
                "restore_before_prepare_transaction",
            )?;
            let tx = store
                .connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(storage)?;
            let artifact = query_summary(&tx, &request.backup_id)?.ok_or_else(|| {
                err(
                    ErrorCode::BackupMissing,
                    "restore source disappeared before prepare",
                )
            })?;
            if artifact.artifact_digest.as_deref() != Some(&request.artifact_digest) {
                return Err(err(
                    ErrorCode::ArtifactIdentityConflict,
                    "restore source identity changed before prepare",
                ));
            }
            if artifact.validation_status != "verified" {
                return Err(err(
                    ErrorCode::BackupNotVerified,
                    "restore source is no longer verified",
                ));
            }
            if artifact.storage_state != "available" {
                return Err(err(
                    ErrorCode::BackupUnavailable,
                    "restore source is frozen for maintenance",
                ));
            }
            let active: i64 = tx.query_row("SELECT count(*) FROM maintenance_sessions WHERE state NOT IN('committed','rolled_back')", [], |r|r.get(0)).map_err(storage)?;
            if active != 0 || pending_release_operation(&root, Some(&tx))?.is_some() {
                return Err(busy());
            }
            insert_prepared_operation(
                &tx,
                &request.operation_id,
                actor,
                "RestoreBackupV1",
                "backup",
                &request.backup_id,
                &precondition,
                &digest,
                &now,
            )?;
            tx.execute("INSERT INTO restore_attempts(operation_id,backup_id,artifact_digest,expected_generation,pre_restore_business_digest,state,created_at,updated_at) VALUES(?1,?2,?3,?4,?5,'prepared',?6,?6)", params![request.operation_id,request.backup_id,request.artifact_digest,request.store_generation,preview.current_business_digest,now]).map_err(storage)?;
            tx.execute("INSERT INTO maintenance_sessions(operation_id,state,leader_epoch,leader_id,leader_process_id,leader_process_start_nonce,leader_lease_token,leader_boot_id,leader_lease_until_continuous_ns,requested_at,updated_at) VALUES(?1,'requested',?2,?3,?4,?5,?6,?7,?8,?9,?9)", params![fence.operation,fence.epoch,fence.leader,fence.pid,fence.start,fence.token,fence.boot,fence.deadline,now]).map_err(storage)?;
            tx.execute("INSERT INTO maintenance_participant_acks(operation_id,instance_id,process_id,process_start_nonce,state,inflight_count) SELECT ?1,instance_id,process_id,process_start_nonce,'draining',0 FROM business_participants WHERE state='active'", [&fence.operation]).map_err(storage)?;
            assert_fence(&tx, &fence, &clock()?)?;
            tx.commit().map_err(storage)?;
            checkpoint(&store.connection, &store.root)?;
            Ok(Self {
                root,
                adoption_wait: AdoptionWait::new(&fence)?,
                fence,
                exclusive: None,
                exclusive_release: ExclusiveRelease::Held,
                released_binding: None,
                pre_switch_binding: None,
                local_release_guard: None,
                maintenance: None,
                candidate: None,
            })
        }

        pub(crate) fn detach(&mut self) -> Result<(), WorkbenchError> {
            self.transaction(|tx, fence| {
                exactly_one(tx.execute("UPDATE maintenance_sessions SET state='coordinator_detached',handoff_ack_at=?1,updated_at=?1 WHERE operation_id=?2 AND state='requested' AND handoff_ack_at IS NULL", params![timestamp()?,fence.operation]).map_err(storage)?)
            })
        }

        /// The owner must call at least once per second while working. An
        /// expired lease cannot be renewed, including by the same process.
        pub(crate) fn renew(&mut self) -> Result<(), WorkbenchError> {
            let now = clock()?;
            let deadline = now.ns.checked_add(LEASE_NS).ok_or_else(busy)?;
            self.transaction(|tx, fence| {
                exactly_one(tx.execute("UPDATE maintenance_sessions SET leader_lease_until_continuous_ns=?1,updated_at=?2 WHERE operation_id=?3", params![deadline,timestamp()?,fence.operation]).map_err(storage)?)
            })?;
            self.fence.deadline = deadline;
            Ok(())
        }

        /// One bounded step; it never blocks waiting for an OS flock and never
        /// upgrades a shared FD. No participant may be called dead before EX.
        pub(crate) fn try_exclusive(&mut self) -> Result<DrainProgress, WorkbenchError> {
            self.check()?;
            let store = ProtectionStore::open(&self.root)?;
            let state: (String, Option<String>) = store
                .connection
                .query_row(
                    "SELECT state,handoff_ack_at FROM maintenance_sessions WHERE operation_id=?1",
                    [&self.fence.operation],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .map_err(storage)?;
            if state.0 == "exclusive" && self.exclusive.is_some() {
                return Ok(DrainProgress::Exclusive);
            }
            if state.0 != "coordinator_detached" || state.1.is_none() {
                return Err(busy());
            }
            let pending = pending_participants(&store.connection, &self.fence.operation)?;
            if pending
                .iter()
                .any(|(_, pid, start)| !proven_dead(*pid, start))
            {
                return Ok(DrainProgress::WaitingForParticipants);
            }
            if self.exclusive.is_none() {
                match acquire_exclusive_gate(&self.root) {
                    Ok(file) => self.exclusive = Some(file),
                    Err(error) if error.code == ErrorCode::RestoreBusy => {
                        return Ok(DrainProgress::WaitingForExclusive)
                    }
                    Err(error) => return Err(error),
                }
            }
            self.transaction(|tx, fence| {
                // Re-read after acquiring EX; never trust a stale ACK snapshot.
                for (instance, pid, start) in pending_participants(tx, &fence.operation)? {
                    if !proven_dead(pid, &start) { return Err(busy()); }
                    exactly_one(tx.execute("UPDATE maintenance_participant_acks SET state='crashed_closed',inflight_count=0,close_ack_at=?1 WHERE operation_id=?2 AND instance_id=?3 AND process_id=?4 AND process_start_nonce=?5 AND state='draining'", params![timestamp()?,fence.operation,instance,pid,start]).map_err(storage)?)?;
                    exactly_one(tx.execute("UPDATE business_participants SET state='closed',closed_at=?1 WHERE instance_id=?2 AND process_id=?3 AND process_start_nonce=?4 AND state='active'",params![timestamp()?,instance,pid,start]).map_err(storage)?)?;
                }
                let incomplete: i64 = tx.query_row("SELECT count(*) FROM maintenance_participant_acks WHERE operation_id=?1 AND (state NOT IN('closed','crashed_closed') OR inflight_count<>0)", [&fence.operation], |r|r.get(0)).map_err(storage)?;
                if incomplete != 0 { return Err(busy()); }
                exactly_one(tx.execute("UPDATE maintenance_sessions SET state='exclusive',updated_at=?1 WHERE operation_id=?2 AND state='coordinator_detached'", params![timestamp()?,fence.operation]).map_err(storage)?)?;
                exactly_one(tx.execute("UPDATE restore_attempts SET state='writes_drained',updated_at=?1 WHERE operation_id=?2 AND state='prepared'", params![timestamp()?,fence.operation]).map_err(storage)?)
            })?;
            Ok(DrainProgress::Exclusive)
        }

        /// Poll/renew without accumulating work. A response waiting here owns
        /// no BusinessLease, so it cannot wait for its own participant inflight.
        pub(crate) fn drain(&mut self) -> Result<DrainProgress, WorkbenchError> {
            // Terminal publication no longer has a live leader lease. Retry
            // it before the nonterminal fencing checks, using the exact op.
            if Self::resume_abort_publication(&self.root, &self.fence.operation)? {
                self.exclusive.take();
                return Ok(DrainProgress::Aborted);
            }
            let mut renewed = std::time::Instant::now();
            loop {
                if renewed.elapsed() >= Duration::from_millis(500) {
                    self.renew()?;
                    renewed = std::time::Instant::now();
                }
                let progress = self.try_exclusive()?;
                if progress == DrainProgress::Exclusive {
                    return Ok(progress);
                }
                if progress == DrainProgress::WaitingForParticipants && self.abort_timed_out()? {
                    return Ok(DrainProgress::Aborted);
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }

        /// Restart recovery for the same no-switch terminal abort only. Call
        /// before take_over: terminal sessions deliberately cannot be elected
        /// again. Returns false for absent/nonterminal evidence; never accepts
        /// a new restore or changes its receipt, epoch, or business database.
        /// BR-R0 remains closed at the public RestoreBackupV1 boundary.
        pub(crate) fn resume_abort_publication(
            app_root: &Path,
            operation: &str,
        ) -> Result<bool, WorkbenchError> {
            finish_abort_release(app_root, operation)
        }

        fn abort_timed_out(&mut self) -> Result<bool, WorkbenchError> {
            self.abort_timed_out_with_probe(&mut |_| Ok(()))
        }

        fn abort_timed_out_with_probe(
            &mut self,
            probe: &mut impl FnMut(&'static str) -> Result<(), WorkbenchError>,
        ) -> Result<bool, WorkbenchError> {
            if finish_abort_release_with_probe(&self.root, &self.fence.operation, probe)? {
                return Ok(true);
            }
            if !self.adoption_wait.ready(&self.fence, &clock()?)? {
                return Ok(false);
            }
            let store = ProtectionStore::open(&self.root)?;
            let overdue: bool = store.connection.query_row("SELECT (julianday(?1)-julianday(requested_at))*86400>=10 FROM maintenance_sessions WHERE operation_id=?2", params![timestamp()?,self.fence.operation], |r|r.get(0)).map_err(storage)?;
            if !overdue {
                return Ok(false);
            }
            let pending = pending_participants(&store.connection, &self.fence.operation)?;
            if !pending
                .iter()
                .any(|(_, pid, start)| !proven_dead(*pid, start))
            {
                return Ok(false);
            }
            // Stage one has no file-writing primitive. Still check durable
            // evidence so future stages cannot accidentally reuse this abort.
            for suffix in ["candidate", "journal", "rollback"] {
                if self
                    .root
                    .join("data")
                    .join(format!(".restore-{}.{}", self.fence.operation, suffix))
                    .try_exists()
                    .map_err(storage)?
                {
                    return Err(busy());
                }
            }
            let protection_root = self.root.join("protection");
            self.transaction_with_probe(probe, |tx,fence,probe| {
                if !pending_participants(tx,&fence.operation)?.iter().any(|(_,pid,start)| !proven_dead(*pid,start)) { return Err(busy()); }
                let clean: bool = tx.query_row("SELECT state='prepared' AND safety_backup_id IS NULL AND candidate_generation IS NULL AND journal_basename IS NULL AND NOT EXISTS(SELECT 1 FROM backup_artifacts WHERE purpose_operation_id=?1) FROM restore_attempts WHERE operation_id=?1", [&fence.operation], |r|r.get(0)).map_err(storage)?;
                if !clean { return Err(busy()); }
                prepare_release_marker_with_probe(&protection_root,tx,fence,probe)?;
                exactly_one(tx.execute("UPDATE restore_attempts SET state='rolled_back',updated_at=?1 WHERE operation_id=?2 AND state='prepared'", params![timestamp()?,fence.operation]).map_err(storage)?)?;
                exactly_one(tx.execute("UPDATE maintenance_sessions SET state='rolled_back',updated_at=?1 WHERE operation_id=?2 AND state='coordinator_detached'", params![timestamp()?,fence.operation]).map_err(storage)?)?;
                exactly_one(tx.execute("UPDATE protection_operations SET outcome='explicit_failed',error_code='write_drain_failed',finished_at=?1 WHERE operation_id=?2 AND outcome='prepared'", params![timestamp()?,fence.operation]).map_err(storage)?)?;
                let (actor,target,generation): (String,String,String) = tx.query_row("SELECT p.actor_id,p.target_id,r.expected_generation FROM protection_operations p JOIN restore_attempts r USING(operation_id) WHERE operation_id=?1", [&fence.operation], |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).map_err(storage)?;
                insert_audit(tx,&actor,"RestoreBackupV1",&target,&fence.operation,Some(&generation),None,"explicit_failed",Some("write_drain_failed"),&json!({"replaceCount":0}),&timestamp()?)
            })?;
            if !finish_abort_release_with_probe(&self.root, &self.fence.operation, probe)? {
                return Err(busy());
            }
            self.exclusive.take();
            Ok(true)
        }

        /// Recover ONLY an existing nonterminal operation. EX-first for states
        /// which may have touched live; requested/detached use CAS-first.
        pub(crate) fn take_over(root: &Path, operation: &str) -> Result<Self, WorkbenchError> {
            validate_uuid(operation)?;
            let mut store = ProtectionStore::open(root)?;
            let prepared: bool = store
                .connection
                .query_row(
                    "SELECT outcome='prepared' FROM protection_operations WHERE operation_id=?1",
                    [operation],
                    |r| r.get(0),
                )
                .map_err(storage)?;
            if !prepared {
                return Err(busy());
            }
            let (old, state) = read_fence(&store.connection, operation)?;
            if !matches!(
                state.as_str(),
                "requested"
                    | "coordinator_detached"
                    | "exclusive"
                    | "switching"
                    | "recovery_required"
            ) {
                return Err(busy());
            }
            let now = clock()?;
            if old.boot == now.boot && old.deadline > now.ns && !proven_dead(old.pid, &old.start) {
                return Err(busy());
            }
            let exclusive = if matches!(
                state.as_str(),
                "exclusive" | "switching" | "recovery_required"
            ) {
                Some(acquire_exclusive_gate(root)?)
            } else {
                None
            };
            let fence = fresh_fence(
                operation.to_owned(),
                old.epoch.checked_add(1).ok_or_else(busy)?,
                &now,
            )?;
            let tx = store
                .connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(storage)?;
            let current = read_fence(&tx, operation)?;
            if current.0 != old || current.1 != state {
                return Err(busy());
            }
            let now = clock()?;
            let dead = proven_dead(old.pid, &old.start);
            exactly_one(tx.execute("UPDATE maintenance_sessions SET leader_epoch=?1,leader_id=?2,leader_process_id=?3,leader_process_start_nonce=?4,leader_lease_token=?5,leader_boot_id=?6,leader_lease_until_continuous_ns=?7,updated_at=?8 WHERE operation_id=?9 AND leader_epoch=?10 AND leader_lease_token=?11 AND (?12 OR leader_boot_id<>?6 OR leader_lease_until_continuous_ns<=?13)",params![fence.epoch,fence.leader,fence.pid,fence.start,fence.token,fence.boot,fence.deadline,timestamp()?,operation,old.epoch,old.token,dead,now.ns]).map_err(storage)?)?;
            assert_fence(&tx, &fence, &clock()?)?;
            tx.commit().map_err(storage)?;
            checkpoint(&store.connection, &store.root)?;
            Ok(Self {
                root: root.to_path_buf(),
                adoption_wait: AdoptionWait::new(&fence)?,
                fence,
                exclusive,
                exclusive_release: ExclusiveRelease::Held,
                released_binding: None,
                pre_switch_binding: None,
                local_release_guard: None,
                maintenance: None,
                candidate: None,
            })
        }

        fn check(&mut self) -> Result<(), WorkbenchError> {
            if self.exclusive_release != ExclusiveRelease::Held {
                return Err(busy());
            }
            let result = (|| {
                let store = ProtectionStore::open(&self.root)?;
                assert_fence(&store.connection, &self.fence, &clock()?)
            })();
            if result.is_err() && self.maintenance.is_none() && self.candidate.is_none() {
                self.exclusive.take();
            }
            result
        }

        // BEGIN IMMEDIATE holds the protection writer lock across the complete
        // fence predicate and every attempt/session/operation/audit mutation.
        // The final predicate allows our terminal transition but still checks
        // exact owner/epoch/token/boot and an unexpired lease before commit.
        fn transaction<T>(
            &mut self,
            action: impl FnOnce(&rusqlite::Transaction<'_>, &Fence) -> Result<T, WorkbenchError>,
        ) -> Result<T, WorkbenchError> {
            self.transaction_with_probe(&mut |_| Ok(()), |tx, fence, _| action(tx, fence))
        }

        fn transaction_with_probe<T, P: FnMut(&'static str) -> Result<(), WorkbenchError>>(
            &mut self,
            probe: &mut P,
            action: impl FnOnce(&rusqlite::Transaction<'_>, &Fence, &mut P) -> Result<T, WorkbenchError>,
        ) -> Result<T, WorkbenchError> {
            if self.exclusive_release != ExclusiveRelease::Held {
                return Err(busy());
            }
            let result = (|| {
                let mut store = ProtectionStore::open(&self.root)?;
                let tx = store
                    .connection
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(storage)?;
                assert_fence(&tx, &self.fence, &clock()?)?;
                let previous_deadline = read_fence(&tx, &self.fence.operation)?.0.deadline;
                let result = action(&tx, &self.fence, probe)?;
                let end = clock()?;
                if end.ns >= previous_deadline {
                    return Err(busy());
                }
                assert_owner(&tx, &self.fence, &end)?;
                tx.commit().map_err(storage)?;
                probe("abort_terminal_committed")?;
                checkpoint(&store.connection, &store.root)?;
                probe("abort_terminal_checkpointed")?;
                Ok(result)
            })();
            if result.is_err() && self.maintenance.is_none() && self.candidate.is_none() {
                self.exclusive.take();
            }
            result
        }
    }

    impl Drop for RestoreCoordinator {
        fn drop(&mut self) {
            let retain = self.candidate.is_some() || self.maintenance.is_some();
            if let Some(connection) = self.candidate.take() {
                std::mem::forget(connection);
                if let Some(gate) = self.exclusive.take() {
                    std::mem::forget(gate);
                }
            }
            if let Some(connection) = self.maintenance.take() {
                // Only the explicit fenced close path may close maintenance.
                // Drop must not implicitly checkpoint, even if a lease was
                // valid earlier. Retain resources for process-exit arbitration.
                std::mem::forget(connection);
                if let Some(gate) = self.exclusive.take() {
                    std::mem::forget(gate);
                }
            }
            // Normal terminal teardown must close the original FD BEFORE
            // clearing this exact local owner. Exceptional leaked connections
            // keep their gate and local exclusion until process exit.
            if !retain {
                drop(self.exclusive.take());
                if let Some(guard) = self.local_release_guard.take() {
                    let _ = guard.clear();
                }
            }
        }
    }

    fn assert_completion_owner(root: &Path, fence: &Fence) -> Result<(), WorkbenchError> {
        let store = ProtectionStore::open_existing_read_only(root)?.ok_or_else(busy)?;
        assert_owner(&store.connection, fence, &clock()?)
    }

    fn no_journal_temporary(root: &Path, operation: &str) -> Result<(), WorkbenchError> {
        match fs::symlink_metadata(
            root.join("data")
                .join(format!("{}.next", journal::basename(operation))),
        ) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            _ => Err(busy()),
        }
    }

    /// Independent authorities only. Never asks damaged new live for its
    /// digest to decide whether the already-durable switch may be rolled back.
    fn rollback_authorities(
        root: &Path,
        fence: &Fence,
    ) -> Result<(journal::Journal, BackupManifestV1, PathBuf), WorkbenchError> {
        macro_rules! read {
            ($work:expr) => {{
                renew_switch_fence(root, fence)?;
                let result = $work;
                assert_safety_fence(root, fence)?;
                result?
            }};
        }
        let store = ProtectionStore::open_existing_read_only(root)?.ok_or_else(busy)?;
        if read_fence(&store.connection, &fence.operation)?.1 != "switching" {
            return Err(busy());
        }
        let j = read!(journal::read(root, &fence.operation));
        read!(no_journal_temporary(root, &fence.operation));
        if !matches!(
            j.state,
            journal::State::Switched
                | journal::State::RollbackRequired
                | journal::State::RolledBack
        ) {
            return Err(busy());
        }
        let (state,artifact):(String,String)=store.connection.query_row("SELECT a.state,a.artifact_digest FROM restore_attempts a JOIN protection_operations p USING(operation_id) WHERE a.operation_id=?1 AND a.backup_id=?2 AND a.safety_backup_id=?3 AND a.expected_generation=?4 AND a.candidate_generation=?5 AND a.pre_restore_business_digest=?6 AND a.journal_basename=?7 AND p.capability='RestoreBackupV1' AND p.target_id=a.backup_id AND p.outcome='prepared'",params![fence.operation,j.backup_id,j.safety_backup_id,j.old_generation,j.candidate_generation,j.old_digest,journal::basename(&fence.operation)],|r|Ok((r.get(0)?,r.get(1)?))).map_err(storage)?;
        if !matches!(
            state.as_str(),
            "switch_ready" | "switched" | "reopen_verified" | "rollback_required"
        ) || (j.state == journal::State::Switched && state == "rollback_required")
        {
            return Err(busy());
        }
        let source_summary = query_summary(&store.connection, &j.backup_id)?.ok_or_else(busy)?;
        let safety_summary =
            query_summary(&store.connection, &j.safety_backup_id)?.ok_or_else(busy)?;
        if source_summary.validation_status != "verified"
            || source_summary.storage_state != "available"
            || source_summary.artifact_digest.as_deref() != Some(&artifact)
            || safety_summary.validation_status != "verified"
            || safety_summary.storage_state != "available"
        {
            return Err(busy());
        }
        let source = read!(read_and_validate_manifest(&store, &source_summary));
        let safety = read!(read_and_validate_manifest(&store, &safety_summary));
        if safety.purpose_operation_id.as_deref() != Some(&fence.operation)
            || safety.source_store_generation != j.old_generation
            || safety.business_digest != j.old_digest
        {
            return Err(busy());
        }
        let safety_path = store
            .root
            .join("backups")
            .join(&j.safety_backup_id)
            .join("business.sqlite3");
        read!(verify_business_database(
            &store
                .root
                .join("backups")
                .join(&j.backup_id)
                .join("business.sqlite3"),
            &source,
            None,
            None
        ));
        read!(verify_business_database(&safety_path, &safety, None, None));
        // Source artifact assets were verified with its manifest. Installed
        // source-only objects may be exactly why the new live needs rollback;
        // only the old snapshot's objects are required for this old outcome.
        read!(verify_installed_assets(root, &safety));
        let pinned = read!(switch::Pinned::open(root, &j));
        if !pinned.candidate_missing() {
            return Err(busy());
        }
        read!(fs::symlink_metadata(root.join("data").join(&j.live_basename)).map_err(storage));
        read!(pinned.check());
        Ok((j, safety, safety_path))
    }

    fn neutral_for_rollback(
        root: &Path,
        j: &journal::Journal,
    ) -> Result<release::Marker, WorkbenchError> {
        if j.state != journal::State::Switched {
            return Err(busy());
        }
        let store = ProtectionStore::open_existing_read_only(root)?.ok_or_else(busy)?;
        let payload=store.connection.query_row("SELECT payload_digest FROM protection_operations WHERE operation_id=?1 AND outcome='prepared'",[&j.operation_id],|r|r.get(0)).map_err(storage)?;
        let expected = release::Marker::neutral(j.clone(), payload)?;
        match fs::symlink_metadata(
            root.join("protection")
                .join(format!(".restore-release-{}.json", j.operation_id)),
        ) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Ok(_) => {
                if release::read(root, &j.operation_id)? != expected {
                    return Err(busy());
                }
            }
            Err(e) => return Err(storage(e)),
        }
        Ok(expected)
    }

    fn verify_old_database(path: &Path, safety: &BackupManifestV1) -> Result<(), WorkbenchError> {
        maintenance::verify_closed(path, &maintenance::identities(path)?)?;
        let connection = candidate::open_immutable(path)?;
        if super::super::store::verify_restore_candidate_schema(&connection)? != SCHEMA_VERSION {
            return Err(busy());
        }
        let integrity: String = connection
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))
            .map_err(storage)?;
        let facts = snapshot_facts(&connection)?;
        verify_attachment_rows_match_manifest(&connection, safety)?;
        if integrity != "ok"
            || facts.generation != safety.source_store_generation
            || facts.commit_seq != safety.source_commit_seq
            || facts.counts != safety.counts
            || facts.digest != safety.business_digest
        {
            return Err(busy());
        }
        drop(connection);
        maintenance::verify_closed(path, &maintenance::identities(path)?)
    }

    fn select_committed_release(
        root: &Path,
        connection: &Connection,
        pending: &release::Marker,
    ) -> Result<release::Marker, WorkbenchError> {
        let outcome: String = connection
            .query_row(
                "SELECT outcome FROM protection_operations WHERE operation_id=?1",
                [&pending.operation_id],
                |r| r.get(0),
            )
            .map_err(storage)?;
        if !matches!(outcome.as_str(), "committed" | "explicit_failed") {
            return Err(busy());
        }
        pending.select_terminal(
            journal::read(root, &pending.operation_id)?,
            outcome == "committed",
        )
    }

    fn completion_checkpoint(
        store: &ProtectionStore,
        fence: &Fence,
        probe: &mut impl FnMut(usize) -> Result<(), WorkbenchError>,
    ) -> Result<(), WorkbenchError> {
        store
            .connection
            .busy_timeout(Duration::from_millis(100))
            .map_err(storage)?;
        probe(0)?;
        assert_owner(&store.connection, fence, &clock()?)?;
        let (busy, log, done): (i64, i64, i64) = store
            .connection
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .map_err(storage)?;
        if busy != 0 || (log >= 0 && done < log) {
            return Err(storage("completion checkpoint incomplete"));
        }
        probe(1)?;
        assert_owner(&store.connection, fence, &clock()?)?;
        sync_protection_main(&store.connection)?;
        probe(2)?;
        assert_owner(&store.connection, fence, &clock()?)?;
        sync_dir(&store.root)?;
        probe(3)?;
        assert_owner(&store.connection, fence, &clock()?)
    }

    fn renew_completion_fence(root: &Path, fence: &Fence) -> Result<(), WorkbenchError> {
        let mut store = ProtectionStore::open(root)?;
        store
            .connection
            .busy_timeout(Duration::from_millis(100))
            .map_err(storage)?;
        let tx = store
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage)?;
        let now = clock()?;
        assert_owner(&tx, fence, &now)?;
        let previous = read_fence(&tx, &fence.operation)?.0.deadline;
        exactly_one(tx.execute("UPDATE maintenance_sessions SET leader_lease_until_continuous_ns=?1,updated_at=?2 WHERE operation_id=?3 AND state IN('switching','committed','rolled_back')",params![now.ns.checked_add(LEASE_NS).ok_or_else(busy)?,timestamp()?,fence.operation]).map_err(storage)?)?;
        if clock()?.ns >= previous {
            return Err(busy());
        }
        tx.commit().map_err(storage)?;
        completion_checkpoint(&store, fence, &mut |_| Ok(()))
    }

    fn verify_completion_live(
        root: &Path,
        marker: &release::Marker,
        pulse: &mut impl FnMut(&'static str) -> Result<(), WorkbenchError>,
    ) -> Result<(), WorkbenchError> {
        macro_rules! verify {
            ($point:literal,$work:expr) => {{
                pulse(concat!("before_", $point))?;
                let result = $work;
                pulse($point)?;
                result?
            }};
        }
        let store = ProtectionStore::open_existing_read_only(root)?.ok_or_else(busy)?;
        let j = &marker.journal;
        let artifact:String=store.connection.query_row("SELECT a.artifact_digest FROM restore_attempts a JOIN protection_operations p USING(operation_id) WHERE a.operation_id=?1 AND a.backup_id=?2 AND a.safety_backup_id=?3 AND a.expected_generation=?4 AND a.candidate_generation=?5 AND a.pre_restore_business_digest=?6 AND a.journal_basename=?7 AND p.payload_digest=?8 AND p.capability='RestoreBackupV1' AND p.target_id=a.backup_id",params![marker.operation_id,j.backup_id,j.safety_backup_id,j.old_generation,j.candidate_generation,j.old_digest,journal::basename(&marker.operation_id),marker.payload_digest],|r|r.get(0)).map_err(storage)?;
        if verify!(
            "completion_journal",
            journal::read(root, &marker.operation_id)
        ) != *j
        {
            return Err(busy());
        }
        // A foreign/partial journal next is never a valid terminal proof.
        match fs::symlink_metadata(
            root.join("data")
                .join(format!("{}.next", journal::basename(&marker.operation_id))),
        ) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            _ => return Err(busy()),
        }
        let source_summary = query_summary(&store.connection, &j.backup_id)?.ok_or_else(busy)?;
        let safety_summary =
            query_summary(&store.connection, &j.safety_backup_id)?.ok_or_else(busy)?;
        if source_summary.validation_status != "verified"
            || source_summary.storage_state != "available"
            || source_summary.artifact_digest.as_deref() != Some(&artifact)
            || safety_summary.validation_status != "verified"
            || safety_summary.storage_state != "available"
        {
            return Err(busy());
        }
        let source = verify!(
            "completion_source_manifest",
            read_and_validate_manifest(&store, &source_summary)
        );
        let safety = verify!(
            "completion_safety_manifest",
            read_and_validate_manifest(&store, &safety_summary)
        );
        if safety.purpose_operation_id.as_deref() != Some(&marker.operation_id)
            || safety.source_store_generation != j.old_generation
            || safety.business_digest != j.old_digest
        {
            return Err(busy());
        }
        let source_path = store
            .root
            .join("backups")
            .join(&j.backup_id)
            .join("business.sqlite3");
        verify!(
            "completion_source",
            verify_business_database(&source_path, &source, None, None)
        );
        verify!(
            "completion_safety",
            verify_business_database(
                &store
                    .root
                    .join("backups")
                    .join(&j.safety_backup_id)
                    .join("business.sqlite3"),
                &safety,
                None,
                None
            )
        );
        if marker.outcome == "committed" {
            verify!(
                "completion_source_images",
                verify_installed_assets(root, &source)
            );
        }
        verify!(
            "completion_safety_images",
            verify_installed_assets(root, &safety)
        );
        let pinned = verify!("completion_pinned", switch::Pinned::open(root, j));
        if marker.outcome == "committed" && !pinned.candidate_missing() {
            return Err(busy());
        }
        let live = root.join("data").join(&j.live_basename);
        verify!(
            "completion_closed",
            maintenance::verify_closed(&live, &maintenance::identities(&live)?)
        );
        verify!(
            "completion_live",
            (|| {
                let connection = candidate::open_immutable(&live)?;
                if super::super::store::verify_restore_candidate_schema(&connection)?
                    != SCHEMA_VERSION
                {
                    return Err(busy());
                }
                let integrity: String = connection
                    .query_row("PRAGMA integrity_check", [], |r| r.get(0))
                    .map_err(storage)?;
                let facts = snapshot_facts(&connection)?;
                let expected = if marker.outcome == "committed" {
                    &source
                } else {
                    &safety
                };
                verify_attachment_rows_match_manifest(&connection, expected)?;
                if integrity != "ok"
                    || facts.generation != marker.generation
                    || facts.digest != marker.digest
                    || facts.commit_seq != expected.source_commit_seq
                {
                    return Err(busy());
                }
                if marker.outcome == "explicit_failed" && facts.counts != safety.counts {
                    return Err(busy());
                }
                if marker.outcome == "committed" {
                    let original = candidate::open_immutable(&source_path)?;
                    if candidate::conserved_digest(&connection, source.user_version)?
                        != candidate::conserved_digest(&original, source.user_version)?
                    {
                        return Err(busy());
                    }
                }
                Ok(())
            })()
        );
        verify!(
            "completion_final_closed",
            maintenance::verify_closed(&live, &maintenance::identities(&live)?)
        );
        pinned.check()
    }

    fn fenced_switch_checkpoint(
        store: &ProtectionStore,
        fence: &Fence,
        probe: &mut impl FnMut(usize) -> Result<(), WorkbenchError>,
    ) -> Result<(), WorkbenchError> {
        probe(0)?;
        assert_fence(&store.connection, fence, &clock()?)?;
        let (busy, log, done): (i64, i64, i64) = store
            .connection
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .map_err(storage)?;
        if busy != 0 || (log >= 0 && done < log) {
            return Err(storage("switch protection checkpoint incomplete"));
        }
        probe(1)?;
        assert_fence(&store.connection, fence, &clock()?)?;
        sync_protection_main(&store.connection)?;
        probe(2)?;
        assert_fence(&store.connection, fence, &clock()?)?;
        sync_dir(&store.root)?;
        probe(3)?;
        assert_fence(&store.connection, fence, &clock()?)
    }

    fn renew_switch_fence(root: &Path, fence: &Fence) -> Result<(), WorkbenchError> {
        let mut store = ProtectionStore::open(root)?;
        store
            .connection
            .busy_timeout(Duration::from_millis(100))
            .map_err(storage)?;
        let tx = store
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage)?;
        let now = clock()?;
        assert_fence(&tx, fence, &now)?;
        let previous = read_fence(&tx, &fence.operation)?.0.deadline;
        exactly_one(tx.execute("UPDATE maintenance_sessions SET leader_lease_until_continuous_ns=?1,updated_at=?2 WHERE operation_id=?3 AND state IN('exclusive','switching','recovery_required')",params![now.ns.checked_add(LEASE_NS).ok_or_else(busy)?,timestamp()?,fence.operation]).map_err(storage)?)?;
        if clock()?.ns >= previous {
            return Err(busy());
        }
        tx.commit().map_err(storage)?;
        fenced_switch_checkpoint(&store, fence, &mut |_| Ok(()))
    }

    /// All three authorities must agree. Reads use immutable connections and
    /// cannot replay WAL, migrate, recreate a missing candidate or repair live.
    fn classify_switch(
        root: &Path,
        fence: &Fence,
    ) -> Result<(journal::Journal, switch::Pinned, bool), WorkbenchError> {
        macro_rules! read {
            ($work:expr) => {{
                renew_switch_fence(root, fence)?;
                let result = $work;
                assert_safety_fence(root, fence)?;
                result?
            }};
        }
        let store = ProtectionStore::open_existing_read_only(root)?.ok_or_else(busy)?;
        let journal = read!(journal::read(root, &fence.operation));
        if !matches!(
            journal.state,
            journal::State::SwitchReady | journal::State::Switched
        ) {
            return Err(busy());
        }
        let (state,artifact):(String,String) = store.connection.query_row("SELECT a.state,a.artifact_digest FROM restore_attempts a JOIN protection_operations p USING(operation_id) WHERE a.operation_id=?1 AND a.backup_id=?2 AND a.safety_backup_id=?3 AND a.expected_generation=?4 AND a.candidate_generation=?5 AND a.pre_restore_business_digest=?6 AND a.journal_basename=?7 AND p.capability='RestoreBackupV1' AND p.outcome='prepared'",params![fence.operation,journal.backup_id,journal.safety_backup_id,journal.old_generation,journal.candidate_generation,journal.old_digest,journal::basename(&fence.operation)],|r|Ok((r.get(0)?,r.get(1)?))).map_err(storage)?;
        if !matches!(
            state.as_str(),
            "switch_ready" | "switched" | "reopen_verified"
        ) || (state != "switch_ready" && journal.state != journal::State::Switched)
        {
            return Err(busy());
        }
        let source_summary =
            query_summary(&store.connection, &journal.backup_id)?.ok_or_else(busy)?;
        let safety_summary =
            query_summary(&store.connection, &journal.safety_backup_id)?.ok_or_else(busy)?;
        if source_summary.validation_status != "verified"
            || source_summary.storage_state != "available"
            || source_summary.artifact_digest.as_deref() != Some(&artifact)
            || safety_summary.validation_status != "verified"
            || safety_summary.storage_state != "available"
        {
            return Err(busy());
        }
        let source = read!(read_and_validate_manifest(&store, &source_summary));
        let safety = read!(read_and_validate_manifest(&store, &safety_summary));
        if safety.purpose_operation_id.as_deref() != Some(&fence.operation)
            || safety.source_store_generation != journal.old_generation
            || safety.business_digest != journal.old_digest
        {
            return Err(busy());
        }
        let source_path = store
            .root
            .join("backups")
            .join(&journal.backup_id)
            .join("business.sqlite3");
        read!(verify_business_database(&source_path, &source, None, None));
        read!(verify_business_database(
            &store
                .root
                .join("backups")
                .join(&journal.safety_backup_id)
                .join("business.sqlite3"),
            &safety,
            None,
            None
        ));
        read!(verify_installed_assets(root, &safety));
        let conserved = read!((|| {
            let connection = candidate::open_immutable(&source_path)?;
            candidate::conserved_digest(&connection, source.user_version)
        })());
        let pinned = read!(switch::Pinned::open(root, &journal));
        let live = root.join("data").join(&journal.live_basename);
        let candidate_path = root.join("data").join(&journal.candidate_basename);
        read!(maintenance::verify_closed(
            &live,
            &maintenance::identities(&live)?
        ));
        let generation = read!((|| {
            let connection = candidate::open_immutable(&live)?;
            snapshot_facts(&connection).map(|facts| facts.generation)
        })());
        let is_new = if generation == journal.old_generation {
            if journal.state != journal::State::SwitchReady || state != "switch_ready" {
                return Err(busy());
            }
            // Online Backup need not have the live file's page layout or
            // header counters. Compare the full logical old snapshot, never
            // require live bytes to equal the separate safety artifact.
            read!((|| {
                let connection = candidate::open_immutable(&live)?;
                super::super::store::verify_restore_candidate_schema(&connection)?;
                let integrity: String = connection
                    .query_row("PRAGMA integrity_check", [], |r| r.get(0))
                    .map_err(storage)?;
                let foreign: i64 = connection
                    .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| {
                        r.get(0)
                    })
                    .map_err(storage)?;
                let facts = snapshot_facts(&connection)?;
                verify_attachment_rows_match_manifest(&connection, &safety)?;
                if integrity != "ok"
                    || foreign != 0
                    || facts.generation != safety.source_store_generation
                    || facts.digest != safety.business_digest
                    || facts.commit_seq != safety.source_commit_seq
                    || facts.counts != safety.counts
                {
                    return Err(busy());
                }
                Ok(())
            })());
            if !pinned.candidate_missing() {
                read!(maintenance::verify_closed(
                    &candidate_path,
                    &maintenance::identities(&candidate_path)?
                ));
                let facts = read!(verify_candidate_main(
                    &candidate_path,
                    &source,
                    &journal.candidate_generation,
                    &conserved
                ));
                if facts.digest != journal.candidate_digest {
                    return Err(busy());
                }
            }
            false
        } else if generation == journal.candidate_generation {
            read!(verify_installed_assets(root, &source));
            if !pinned.candidate_missing() {
                return Err(busy());
            }
            let facts = read!(verify_candidate_main(
                &live,
                &source,
                &journal.candidate_generation,
                &conserved
            ));
            if facts.digest != journal.candidate_digest {
                return Err(busy());
            }
            true
        } else {
            return Err(busy());
        };
        read!(maintenance::verify_closed(
            &live,
            &maintenance::identities(&live)?
        ));
        pinned.check()?;
        Ok((journal, pinned, is_new))
    }

    fn renew_safety_fence(root: &Path, fence: &Fence) -> Result<(), WorkbenchError> {
        let mut store = ProtectionStore::open(root)?;
        let tx = store
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage)?;
        let now = clock()?;
        assert_fence(&tx, fence, &now)?;
        let previous = read_fence(&tx, &fence.operation)?.0.deadline;
        let deadline = now.ns.checked_add(LEASE_NS).ok_or_else(busy)?;
        exactly_one(tx.execute("UPDATE maintenance_sessions SET leader_lease_until_continuous_ns=?1,updated_at=?2 WHERE operation_id=?3 AND state='exclusive'",params![deadline,timestamp()?,fence.operation]).map_err(storage)?)?;
        if clock()?.ns >= previous {
            return Err(busy());
        }
        tx.commit().map_err(storage)?;
        checkpoint(&store.connection, &store.root)?;
        // Renew's own durable checkpoint may be slow too. It must not hand
        // the following I/O a lease that expired while checkpointing.
        assert_fence(&store.connection, fence, &clock()?)
    }

    fn assert_safety_fence(root: &Path, fence: &Fence) -> Result<(), WorkbenchError> {
        let store = ProtectionStore::open_existing_read_only(root)?.ok_or_else(busy)?;
        assert_fence(&store.connection, fence, &clock()?)
    }

    fn safety_io<T>(
        root: &Path,
        fence: &Fence,
        probe: &mut impl FnMut(&'static str) -> Result<(), WorkbenchError>,
        point: &'static str,
        work: impl FnOnce() -> Result<T, WorkbenchError>,
    ) -> Result<T, WorkbenchError> {
        renew_safety_fence(root, fence)?;
        let result = work()?;
        probe(point)?;
        assert_safety_fence(root, fence)?;
        Ok(result)
    }

    fn live_converge(
        root: &Path,
        fence: &Fence,
        connection: &Connection,
        probe: &mut impl FnMut(&'static str) -> Result<(), WorkbenchError>,
        outer: &'static str,
    ) -> Result<(), WorkbenchError> {
        renew_safety_fence(root, fence)?;
        maintenance::converge_with_probe(connection, &mut |point| {
            assert_safety_fence(root, fence)?;
            probe(match point {
                "candidate_persist_wal_disabled" => "live_persist_wal_disabled",
                "candidate_truncated" => "live_truncated",
                _ => unreachable!("fixed private maintenance probe"),
            })?;
            assert_safety_fence(root, fence)
        })?;
        probe(outer)?;
        assert_safety_fence(root, fence)
    }

    fn live_verify_closed(
        root: &Path,
        fence: &Fence,
        path: &Path,
        identities: &[(u64, u64)],
        probe: &mut impl FnMut(&'static str) -> Result<(), WorkbenchError>,
    ) -> Result<(), WorkbenchError> {
        renew_safety_fence(root, fence)?;
        maintenance::verify_closed_with_probe(path, identities, &mut |point| {
            assert_safety_fence(root, fence)?;
            probe(match point {
                "candidate_sidecars_absent" => "live_sidecars_absent",
                "candidate_local_fds_clear" => "live_local_fds_clear",
                _ => unreachable!("fixed private maintenance probe"),
            })?;
            assert_safety_fence(root, fence)
        })?;
        probe("maintenance_closed_verified")?;
        assert_safety_fence(root, fence)
    }

    fn verify_candidate_main(
        path: &Path,
        manifest: &BackupManifestV1,
        generation: &str,
        conserved: &str,
    ) -> Result<SnapshotFacts, WorkbenchError> {
        let connection = candidate::open_immutable(path)?;
        if super::super::store::verify_restore_candidate_schema(&connection)? != SCHEMA_VERSION {
            return Err(busy());
        }
        let integrity: String = connection
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))
            .map_err(storage)?;
        let facts = snapshot_facts(&connection)?;
        if integrity != "ok"
            || facts.generation != generation
            || facts.commit_seq != manifest.source_commit_seq
            || candidate::conserved_digest(&connection, manifest.user_version)? != conserved
        {
            return Err(err(
                ErrorCode::RestoreVerificationFailed,
                "retained candidate is incomplete or differs from binding",
            ));
        }
        verify_attachment_rows_match_manifest(&connection, manifest)?;
        connection.close().map_err(|(_, error)| storage(error))?;
        Ok(facts)
    }

    fn pending_participants(
        connection: &Connection,
        operation: &str,
    ) -> Result<Vec<(String, i64, String)>, WorkbenchError> {
        let mut statement=connection.prepare("SELECT instance_id,process_id,process_start_nonce FROM maintenance_participant_acks WHERE operation_id=?1 AND state='draining'").map_err(storage)?;
        let rows = statement
            .query_map([operation], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .map_err(storage)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(storage)?;
        Ok(rows)
    }

    fn read_fence(
        connection: &Connection,
        operation: &str,
    ) -> Result<(Fence, String), WorkbenchError> {
        connection.query_row("SELECT leader_epoch,leader_id,leader_process_id,leader_process_start_nonce,leader_lease_token,leader_boot_id,leader_lease_until_continuous_ns,state FROM maintenance_sessions WHERE operation_id=?1",[operation],|r|Ok((Fence {operation:operation.to_owned(),epoch:r.get(0)?,leader:r.get(1)?,pid:r.get(2)?,start:r.get(3)?,token:r.get(4)?,boot:r.get(5)?,deadline:r.get(6)?},r.get(7)?))).map_err(storage)
    }

    fn assert_owner(
        connection: &Connection,
        fence: &Fence,
        now: &Clock,
    ) -> Result<(), WorkbenchError> {
        let valid:bool=connection.query_row("SELECT EXISTS(SELECT 1 FROM maintenance_sessions WHERE operation_id=?1 AND leader_epoch=?2 AND leader_lease_token=?3 AND leader_id=?4 AND leader_process_id=?5 AND leader_process_start_nonce=?6 AND leader_boot_id=?7 AND leader_boot_id=?8 AND leader_lease_until_continuous_ns>?9)",params![fence.operation,fence.epoch,fence.token,fence.leader,fence.pid,fence.start,fence.boot,now.boot,now.ns],|r|r.get(0)).map_err(storage)?;
        if valid {
            Ok(())
        } else {
            Err(busy())
        }
    }
    fn assert_fence(
        connection: &Connection,
        fence: &Fence,
        now: &Clock,
    ) -> Result<(), WorkbenchError> {
        assert_owner(connection, fence, now)?;
        let state: String = connection
            .query_row(
                "SELECT state FROM maintenance_sessions WHERE operation_id=?1",
                [&fence.operation],
                |r| r.get(0),
            )
            .map_err(storage)?;
        if matches!(state.as_str(), "committed" | "rolled_back") {
            Err(busy())
        } else {
            Ok(())
        }
    }
    fn exactly_one(count: usize) -> Result<(), WorkbenchError> {
        if count == 1 {
            Ok(())
        } else {
            Err(busy())
        }
    }
    fn busy() -> WorkbenchError {
        err(
            ErrorCode::RestoreBusy,
            "restore coordinator is not the current fenced owner",
        )
    }
    fn fresh_fence(operation: String, epoch: i64, now: &Clock) -> Result<Fence, WorkbenchError> {
        let pid = std::process::id() as i64;
        Ok(Fence {
            operation,
            epoch,
            leader: Uuid::new_v4().to_string(),
            pid,
            start: process_start_nonce(pid as i32)?,
            token: Uuid::new_v4().to_string(),
            boot: now.boot.clone(),
            deadline: now.ns.checked_add(LEASE_NS).ok_or_else(busy)?,
        })
    }

    #[cfg(target_os = "macos")]
    #[allow(deprecated)] // Use the already-authorized locked libc ABI; no new Mach dependency.
    fn clock() -> Result<Clock, WorkbenchError> {
        extern "C" {
            fn mach_continuous_time() -> u64;
        }
        let mut boot = [0u8; 128];
        let mut length = boot.len();
        let mut timebase = std::mem::MaybeUninit::<libc::mach_timebase_info>::zeroed();
        // SAFETY: fixed sysctl name and writable bounded buffers; the Mach API
        // writes a complete timebase on KERN_SUCCESS.
        let (ticks, scale) = unsafe {
            if libc::sysctlbyname(
                c"kern.bootsessionuuid".as_ptr(),
                boot.as_mut_ptr().cast(),
                &mut length,
                std::ptr::null_mut(),
                0,
            ) != 0
                || libc::mach_timebase_info(timebase.as_mut_ptr()) != 0
            {
                return Err(storage(std::io::Error::last_os_error()));
            }
            (mach_continuous_time(), timebase.assume_init())
        };
        if length == 0 || length > boot.len() || scale.denom == 0 {
            return Err(storage("invalid monotonic clock identity"));
        }
        let boot = std::ffi::CStr::from_bytes_with_nul(&boot[..length])
            .map_err(storage)?
            .to_str()
            .map_err(storage)?
            .to_owned();
        let ns = i64::try_from((ticks as u128) * (scale.numer as u128) / (scale.denom as u128))
            .map_err(storage)?;
        Ok(Clock { boot, ns })
    }
    #[cfg(not(target_os = "macos"))]
    fn clock() -> Result<Clock, WorkbenchError> {
        Err(storage("restore requires macOS boot/continuous clock"))
    }

    #[cfg(target_os = "macos")]
    fn proven_dead(pid: i64, start: &str) -> bool {
        if canonical_start(start).is_none() {
            return false;
        }
        let Ok(pid) = i32::try_from(pid) else {
            return false;
        };
        if pid <= 0 {
            return false;
        }
        let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::zeroed();
        let expected = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
        let read = unsafe {
            *libc::__error() = 0;
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTBSDINFO,
                0,
                info.as_mut_ptr().cast(),
                expected,
            )
        };
        let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(-1);
        let observed = if read == expected {
            let info = unsafe { info.assume_init() };
            Some((info.pbi_start_tvsec, info.pbi_start_tvusec))
        } else {
            None
        };
        death_evidence(pid as i64, start, read, expected, errno, observed)
    }
    #[cfg(not(target_os = "macos"))]
    fn proven_dead(_pid: i64, _start: &str) -> bool {
        false
    }

    fn canonical_start(start: &str) -> Option<(u64, u64)> {
        let (sec, micro) = start.split_once(',')?;
        let tuple = (sec.parse::<u64>().ok()?, micro.parse::<u64>().ok()?);
        (tuple.1 < 1_000_000 && format!("{},{}", tuple.0, tuple.1) == start).then_some(tuple)
    }

    fn death_evidence(
        pid: i64,
        start: &str,
        read: i32,
        expected: i32,
        errno: i32,
        observed: Option<(u64, u64)>,
    ) -> bool {
        let Some(recorded) = canonical_start(start) else {
            return false;
        };
        if pid <= 0 || i32::try_from(pid).is_err() {
            return false;
        }
        if read == 0 {
            return matches!(errno, 0 | libc::ESRCH);
        }
        read == expected
            && observed.is_some_and(|actual| actual.1 < 1_000_000 && actual != recorded)
    }

    /// A library-only integration harness. No transport registers this facade.
    #[cfg(feature = "mcp-test-support")]
    pub mod test_support {
        use super::*;
        use crate::data::runtime::BusinessRuntime;
        use std::sync::Arc;

        pub struct RestoreScenario(RestoreCoordinator);

        impl RestoreScenario {
            pub fn begin(
                runtime: &Arc<BusinessRuntime>,
                request: &RestoreBackupV1Request,
            ) -> Result<Self, WorkbenchError> {
                // Only harness-created canonical temporary roots opt in. This
                // is not a second path resolver or a production command.
                let root = runtime.root();
                let temp = std::env::temp_dir().canonicalize().map_err(storage)?;
                if root.canonicalize().map_err(storage)? != root
                    || !root.starts_with(temp)
                    || fs::read(root.join(".restore-3c1-fixture")).map_err(storage)?
                        != b"isolated-synthetic-3c1"
                {
                    return Err(busy());
                }
                Ok(Self(
                    runtime.service()?.detach_restore(request, "local_ui")?,
                ))
            }

            pub fn prepare_and_switch(&mut self) -> Result<(), WorkbenchError> {
                if self.0.drain()? != DrainProgress::Exclusive {
                    return Err(busy());
                }
                self.0.prepare_safety()?;
                self.0.prepare_candidate()?;
                self.0.prepare_switch_ready()?;
                if self.0.switch_once()? != SwitchProgress::Switched {
                    return Err(busy());
                }
                Ok(())
            }

            pub fn finish(&mut self) -> Result<String, WorkbenchError> {
                self.0.finish_restore()
            }

            pub fn stop_finish_at(&mut self, point: &str) -> Result<String, WorkbenchError> {
                self.0.finish_restore_with_probe(&mut |observed| {
                    if observed == point {
                        Err(storage("synthetic completion barrier"))
                    } else {
                        Ok(())
                    }
                })
            }

            pub fn rollback_to_held_release(&mut self) -> Result<String, WorkbenchError> {
                if self.0.reconcile_switch()? != SwitchProgress::RollbackEligible {
                    return Err(busy());
                }
                self.0.rollback_restore_with_probe(&mut |point| {
                    if point == "before_completion_unlock" {
                        Err(storage("synthetic held rollback release"))
                    } else {
                        Ok(())
                    }
                })
            }
        }
    }

    #[cfg(test)]
    mod tests;
}

const PROTECTION_SCHEMA_SQL: &str = r#"
CREATE TABLE protection_schema_migrations(version INTEGER PRIMARY KEY,name TEXT NOT NULL UNIQUE,checksum TEXT NOT NULL,applied_at TEXT NOT NULL) STRICT;
CREATE TABLE protection_metadata(id INTEGER PRIMARY KEY CHECK(id=1),catalog_version INTEGER NOT NULL CHECK(catalog_version>=1),created_at TEXT NOT NULL,updated_at TEXT NOT NULL) STRICT;
CREATE TABLE backup_policy(id INTEGER PRIMARY KEY CHECK(id=1),enabled INTEGER NOT NULL CHECK(enabled IN(0,1)),recent_count INTEGER NOT NULL CHECK(recent_count=7),weekly_count INTEGER NOT NULL CHECK(weekly_count=4),version INTEGER NOT NULL CHECK(version>=1),created_at TEXT NOT NULL,updated_at TEXT NOT NULL) STRICT;
CREATE TABLE protection_operations(operation_id TEXT PRIMARY KEY,actor_id TEXT NOT NULL,capability TEXT NOT NULL,target_type TEXT NOT NULL,target_id TEXT NOT NULL,precondition_canonical TEXT NOT NULL,payload_digest TEXT NOT NULL,outcome TEXT NOT NULL CHECK(outcome IN('prepared','committed','explicit_failed')),result_canonical TEXT,error_code TEXT,prepared_at TEXT NOT NULL,finished_at TEXT) STRICT;
CREATE TABLE automatic_backup_slots(local_date TEXT PRIMARY KEY,operation_id TEXT NOT NULL UNIQUE,backup_id TEXT NOT NULL UNIQUE,state TEXT NOT NULL CHECK(state IN('reserved','published','terminal_failed')),created_at TEXT NOT NULL,updated_at TEXT NOT NULL) STRICT;
CREATE TABLE backup_artifacts(backup_id TEXT PRIMARY KEY,catalog_seq INTEGER NOT NULL UNIQUE CHECK(catalog_seq>=1),kind TEXT NOT NULL CHECK(kind IN('automatic','manual','safety')),validation_status TEXT NOT NULL CHECK(validation_status IN('unverified','verified','invalid')),storage_state TEXT NOT NULL CHECK(storage_state IN('staging','quarantine_prepared','quarantined','available','prune_prepared','pruned','delete_prepared','deleted','missing')),delete_source_state TEXT CHECK(delete_source_state IS NULL OR delete_source_state IN('available','quarantined')),relative_dir TEXT NOT NULL,manifest_digest TEXT,artifact_digest TEXT,database_digest TEXT,database_bytes INTEGER CHECK(database_bytes IS NULL OR database_bytes>=0),source_application_id INTEGER,source_user_version INTEGER,source_store_generation TEXT,source_commit_seq INTEGER,created_at TEXT NOT NULL,local_date TEXT NOT NULL,local_iso_week TEXT NOT NULL,local_utc_offset_minutes INTEGER NOT NULL,app_version TEXT NOT NULL,purpose_operation_id TEXT,diagnostic_code TEXT,verified_at TEXT,published_at TEXT,FOREIGN KEY(purpose_operation_id) REFERENCES protection_operations(operation_id),CHECK((kind='safety' AND purpose_operation_id IS NOT NULL) OR (kind<>'safety' AND purpose_operation_id IS NULL))) STRICT;
CREATE TABLE business_participants(instance_id TEXT PRIMARY KEY,process_kind TEXT NOT NULL CHECK(process_kind IN('gui','mcp')),process_id INTEGER NOT NULL,process_start_nonce TEXT NOT NULL,state TEXT NOT NULL CHECK(state IN('active','closed')),registered_at TEXT NOT NULL,closed_at TEXT) STRICT;
CREATE TABLE maintenance_sessions(operation_id TEXT PRIMARY KEY,state TEXT NOT NULL CHECK(state IN('requested','coordinator_detached','exclusive','switching','committed','rolled_back','recovery_required')),leader_epoch INTEGER NOT NULL CHECK(leader_epoch>=1),leader_id TEXT NOT NULL,leader_process_id INTEGER NOT NULL,leader_process_start_nonce TEXT NOT NULL,leader_lease_token TEXT NOT NULL,leader_boot_id TEXT NOT NULL,leader_lease_until_continuous_ns INTEGER NOT NULL,handoff_ack_at TEXT,requested_at TEXT NOT NULL,updated_at TEXT NOT NULL) STRICT;
CREATE TABLE maintenance_participant_acks(operation_id TEXT NOT NULL,instance_id TEXT NOT NULL,process_id INTEGER NOT NULL,process_start_nonce TEXT NOT NULL,state TEXT NOT NULL CHECK(state IN('draining','closed','crashed_closed')),inflight_count INTEGER NOT NULL CHECK(inflight_count>=0),close_ack_at TEXT,PRIMARY KEY(operation_id,instance_id),FOREIGN KEY(operation_id) REFERENCES maintenance_sessions(operation_id)) STRICT;
CREATE TABLE restore_attempts(operation_id TEXT PRIMARY KEY,backup_id TEXT NOT NULL,artifact_digest TEXT NOT NULL,expected_generation TEXT NOT NULL,pre_restore_business_digest TEXT NOT NULL,safety_backup_id TEXT,candidate_generation TEXT,state TEXT NOT NULL CHECK(state IN('prepared','writes_drained','safety_verified','candidate_verified','switch_ready','switched','reopen_verified','rollback_required','rolled_back','committed','recovery_required')),journal_basename TEXT,created_at TEXT NOT NULL,updated_at TEXT NOT NULL,FOREIGN KEY(operation_id) REFERENCES protection_operations(operation_id),FOREIGN KEY(backup_id) REFERENCES backup_artifacts(backup_id)) STRICT;
CREATE TABLE protection_audit(id INTEGER PRIMARY KEY,sequence INTEGER NOT NULL UNIQUE,actor_id TEXT NOT NULL,capability TEXT NOT NULL,target_id TEXT NOT NULL,operation_id TEXT NOT NULL,old_generation TEXT,new_generation TEXT,outcome TEXT NOT NULL,error_code TEXT,impact_canonical TEXT NOT NULL,created_at TEXT NOT NULL) STRICT;
CREATE INDEX backup_artifacts_list_v1 ON backup_artifacts(catalog_seq DESC,backup_id ASC);
CREATE INDEX backup_artifacts_retention_v1 ON backup_artifacts(kind,validation_status,storage_state,catalog_seq DESC,backup_id ASC);
CREATE INDEX protection_operations_target_v1 ON protection_operations(target_type,target_id,prepared_at DESC);
"#;

const BACKUP_TABLES: &[(&str, &str)] = &[
    ("areas", "areas"),
    ("capture_commits", "captureCommits"),
    ("capture_drafts", "captureDrafts"),
    ("capture_settings", "captureSettings"),
    ("collection_revisions", "collectionRevisions"),
    ("command_receipts", "commandReceipts"),
    ("data_issues", "dataIssues"),
    ("durable_drafts", "durableDrafts"),
    ("idea_attachments", "ideaAttachments"),
    ("idea_conversions", "ideaConversions"),
    ("idea_tags", "ideaTags"),
    ("ideas", "ideas"),
    ("knowledge_card_links", "knowledgeCardLinks"),
    ("knowledge_card_relations", "knowledgeCardRelations"),
    ("knowledge_card_tags", "knowledgeCardTags"),
    ("knowledge_cards", "knowledgeCards"),
    ("knowledge_drafts", "knowledgeDrafts"),
    ("projects", "projects"),
    ("schema_migrations", "schemaMigrations"),
    ("store_metadata", "storeMetadata"),
    ("task_detail_links", "taskDetailLinks"),
    ("task_details", "taskDetails"),
    ("task_types", "taskTypes"),
    ("tasks", "tasks"),
];

const EXCLUSIONS: &[&str] = &[
    "control_security_domain",
    "exports",
    "other_backups",
    "protection_catalog",
    "rebuildable_search_indexes_and_caches",
];

#[cfg(test)]
struct AutomaticFailureSettlementBarrier {
    operation_id: String,
    observed: std::sync::Barrier,
    resume: std::sync::Barrier,
}

#[cfg(test)]
static AUTOMATIC_FAILURE_SETTLEMENT_BARRIER: std::sync::OnceLock<
    std::sync::Mutex<Option<std::sync::Arc<AutomaticFailureSettlementBarrier>>>,
> = std::sync::OnceLock::new();

#[cfg(test)]
static AUTOMATIC_SUCCESS_SETTLEMENT_BARRIER: std::sync::OnceLock<
    std::sync::Mutex<Option<std::sync::Arc<AutomaticFailureSettlementBarrier>>>,
> = std::sync::OnceLock::new();

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BackupKindV1 {
    Automatic,
    Manual,
    Safety,
}

impl BackupKindV1 {
    fn as_str(self) -> &'static str {
        match self {
            Self::Automatic => "automatic",
            Self::Manual => "manual",
            Self::Safety => "safety",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct BackupSummaryV1 {
    pub backup_id: String,
    pub catalog_sequence: i64,
    pub kind: BackupKindV1,
    pub validation_status: String,
    pub storage_state: String,
    pub created_at: String,
    pub local_date: String,
    pub local_iso_week: String,
    pub app_version: String,
    pub user_version: Option<i64>,
    pub source_store_generation: Option<String>,
    pub source_commit_seq: Option<i64>,
    pub database_bytes: Option<u64>,
    pub artifact_digest: Option<String>,
    pub diagnostic_code: Option<String>,
    pub protected: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct BackupPolicyV1 {
    pub enabled: bool,
    pub recent_count: i64,
    pub weekly_count: i64,
    pub version: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ListBackupsV1Request {
    pub schema_version: i64,
    pub filter: String,
    pub cursor: Option<String>,
    pub limit: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ListBackupsV1Result {
    pub catalog_version: i64,
    pub items: Vec<BackupSummaryV1>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GetBackupV1Request {
    pub schema_version: i64,
    pub backup_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GetBackupV1Result {
    pub summary: BackupSummaryV1,
    pub business_digest: Option<String>,
    pub counts: Option<BTreeMap<String, i64>>,
    pub exclusions: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateManualBackupV1Request {
    pub schema_version: i64,
    pub operation_id: String,
    pub store_generation: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CreateManualBackupV1Result {
    pub operation_id: String,
    pub outcome: String,
    pub backup: BackupSummaryV1,
    pub replayed: bool,
    pub retention_cleanup_pending: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VerifyBackupV1Request {
    pub schema_version: i64,
    pub operation_id: String,
    pub backup_id: String,
    pub artifact_digest: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdateBackupPolicyV1Request {
    pub schema_version: i64,
    pub operation_id: String,
    pub enabled: bool,
    pub policy_version: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UpdateBackupPolicyV1Result {
    pub operation_id: String,
    pub outcome: String,
    pub enabled: bool,
    pub policy_version: i64,
    pub replayed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PreviewRestoreBackupV1Request {
    pub schema_version: i64,
    pub backup_id: String,
    pub artifact_digest: String,
    pub store_generation: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CountDeltaV1 {
    pub before: i64,
    pub after: i64,
    pub delta: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PreviewRestoreBackupV1Result {
    pub preview_token: String,
    pub backup: BackupSummaryV1,
    pub current_store_generation: String,
    pub current_business_digest: String,
    pub current_counts: BTreeMap<String, i64>,
    pub candidate_store_generation: String,
    pub candidate_commit_seq: i64,
    pub candidate_business_digest: String,
    pub candidate_counts: BTreeMap<String, i64>,
    pub impact: BTreeMap<String, CountDeltaV1>,
    pub safety_backup_required: bool,
    pub compatibility: String,
    pub control_domain_preserved: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RestoreBackupV1Request {
    pub schema_version: i64,
    pub operation_id: String,
    pub backup_id: String,
    pub artifact_digest: String,
    pub store_generation: String,
    pub preview_token: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RestoreBackupV1Result {
    pub operation_id: String,
    pub outcome: String,
    pub backup_id: String,
    pub safety_backup_id: Option<String>,
    pub old_store_generation: String,
    pub new_store_generation: Option<String>,
    pub state: String,
    pub replayed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DeleteBackupV1Request {
    pub schema_version: i64,
    pub operation_id: String,
    pub backup_id: String,
    pub artifact_digest: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DeleteBackupV1Result {
    pub operation_id: String,
    pub outcome: String,
    pub backup_id: String,
    pub storage_state: String,
    pub replayed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GetProtectionOperationV1Request {
    pub schema_version: i64,
    pub operation_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ProtectionOperationV1 {
    pub operation_id: String,
    pub capability: String,
    pub target_type: String,
    pub target_id: String,
    pub outcome: String,
    pub result: Option<Value>,
    pub error_code: Option<String>,
    pub prepared_at: String,
    pub finished_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProtectionOverviewV1 {
    pub protection_schema_version: i64,
    pub managed_root_label: String,
    pub policy: BackupPolicyV1,
    pub latest_success_at: Option<String>,
    pub backups: ListBackupsV1Result,
}

// Shared by business-bound and maintenance read-only entrances.
// One short read snapshot owns version, cursor validation, page and next cursor.
fn list_backups_snapshot(
    connection: &Connection,
    root: &Path,
    request: &ListBackupsV1Request,
) -> Result<ListBackupsV1Result, WorkbenchError> {
    let transaction =
        rusqlite::Transaction::new_unchecked(connection, rusqlite::TransactionBehavior::Deferred)
            .map_err(storage)?;
    let catalog_version = transaction
        .query_row(
            "SELECT catalog_version FROM protection_metadata WHERE id=1",
            [],
            |row| row.get::<_, i64>(0),
        )
        .map_err(storage)?;
    let cursor = request.cursor.as_deref().map(decode_cursor).transpose()?;
    if let Some(cursor) = &cursor {
        if cursor.catalog_version != catalog_version || cursor.filter != request.filter {
            return Err(err(ErrorCode::ResyncRequired, "backup catalog changed"));
        }
    }
    backup_test_point(root, "catalog-list", "list_catalog_read")?;
    let predicate = match request.filter.as_str() {
        "available" => "validation_status='verified' AND storage_state='available'",
        "invalid" => "validation_status='invalid'",
        _ => "1=1",
    };
    let boundary = cursor
        .as_ref()
        .map(|value| (value.last_sequence, value.last_backup_id.clone()))
        .unwrap_or((i64::MAX, String::new()));
    let sql = format!("SELECT backup_id,catalog_seq,kind,validation_status,storage_state,created_at,local_date,local_iso_week,app_version,source_user_version,source_store_generation,source_commit_seq,database_bytes,artifact_digest,diagnostic_code,purpose_operation_id FROM backup_artifacts WHERE {predicate} AND (catalog_seq<?1 OR (catalog_seq=?1 AND backup_id>?2)) ORDER BY catalog_seq DESC,backup_id ASC LIMIT ?3");
    let mut statement = transaction.prepare(&sql).map_err(storage)?;
    let mut items = statement
        .query_map(
            params![boundary.0, boundary.1, request.limit as i64 + 1],
            summary_from_row,
        )
        .map_err(storage)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(storage)?;
    let more = items.len() > request.limit;
    if more {
        items.truncate(request.limit);
    }
    let next_cursor = if more {
        let last = items.last().expect("non-empty paginated backups");
        Some(encode_cursor(&BackupCursorV1 {
            catalog_version,
            filter: request.filter.clone(),
            last_sequence: last.catalog_sequence,
            last_backup_id: last.backup_id.clone(),
        })?)
    } else {
        None
    };
    drop(statement);
    transaction.commit().map_err(storage)?;
    Ok(ListBackupsV1Result {
        catalog_version,
        items,
        next_cursor,
    })
}
#[derive(Clone)]
pub struct ProtectionReaderV1 {
    root: PathBuf,
}

impl ProtectionReaderV1 {
    pub(crate) fn new(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn get_operation_for_actor(
        &self,
        request: &GetProtectionOperationV1Request,
        actor: &str,
    ) -> Result<Option<ProtectionOperationV1>, WorkbenchError> {
        validate_schema(request.schema_version)?;
        validate_uuid(&request.operation_id)?;
        let Some(store) = ProtectionStore::open_existing_read_only(&self.root)? else {
            return Ok(None);
        };
        let row = store.connection.query_row(
            "SELECT operation_id,capability,target_type,target_id,outcome,result_canonical,error_code,prepared_at,finished_at FROM protection_operations WHERE operation_id=?1 AND actor_id=?2",
            params![request.operation_id, actor],
            |r| Ok((r.get::<_, String>(0)?,r.get::<_, String>(1)?,r.get::<_, String>(2)?,r.get::<_, String>(3)?,r.get::<_, String>(4)?,r.get::<_, Option<String>>(5)?,r.get::<_, Option<String>>(6)?,r.get::<_, String>(7)?,r.get::<_, Option<String>>(8)?)),
        ).optional().map_err(storage)?;
        row.map(
            |(
                operation_id,
                capability,
                target_type,
                target_id,
                outcome,
                result,
                error_code,
                prepared_at,
                finished_at,
            )| {
                Ok(ProtectionOperationV1 {
                    operation_id,
                    capability,
                    target_type,
                    target_id,
                    outcome,
                    result: result
                        .map(|value| serde_json::from_str(&value).map_err(serialization))
                        .transpose()?,
                    error_code,
                    prepared_at,
                    finished_at,
                })
            },
        )
        .transpose()
    }

    pub fn list_backups(
        &self,
        request: &ListBackupsV1Request,
    ) -> Result<ListBackupsV1Result, WorkbenchError> {
        validate_schema(request.schema_version)?;
        if !matches!(request.filter.as_str(), "all" | "available" | "invalid")
            || !(1..=200).contains(&request.limit)
        {
            return Err(err(
                ErrorCode::ValidationFailed,
                "backup filter or limit is invalid",
            ));
        }
        let store = self.open_store()?;
        list_backups_snapshot(&store.connection, &self.root, request)
    }

    pub fn get_backup(
        &self,
        request: &GetBackupV1Request,
    ) -> Result<GetBackupV1Result, WorkbenchError> {
        validate_schema(request.schema_version)?;
        validate_uuid(&request.backup_id)?;
        let store = self.open_store()?;
        let summary = query_summary(&store.connection, &request.backup_id)?
            .ok_or_else(|| err(ErrorCode::BackupMissing, "backup not found"))?;
        let manifest = if summary.artifact_digest.is_some()
            && matches!(summary.storage_state.as_str(), "available" | "quarantined")
        {
            read_and_validate_manifest(&store, &summary).ok()
        } else {
            None
        };
        Ok(GetBackupV1Result {
            summary,
            business_digest: manifest.as_ref().map(|value| value.business_digest.clone()),
            counts: manifest.as_ref().map(|value| value.counts.clone()),
            exclusions: EXCLUSIONS.iter().map(|value| (*value).to_owned()).collect(),
        })
    }

    pub fn overview(&self) -> Result<ProtectionOverviewV1, WorkbenchError> {
        let store = self.open_store()?;
        let policy = read_policy(&store.connection)?;
        let latest_success_at = store.connection.query_row(
            "SELECT published_at FROM backup_artifacts WHERE validation_status='verified' AND storage_state='available' ORDER BY catalog_seq DESC LIMIT 1",
            [], |row| row.get(0),
        ).optional().map_err(storage)?.flatten();
        drop(store);
        let backups = self.list_backups(&ListBackupsV1Request {
            schema_version: 1,
            filter: "all".into(),
            cursor: None,
            limit: 100,
        })?;
        Ok(ProtectionOverviewV1 {
            protection_schema_version: PROTECTION_SCHEMA_VERSION,
            managed_root_label: "应用数据 / protection / backups".into(),
            policy,
            latest_success_at,
            backups,
        })
    }

    fn open_store(&self) -> Result<ProtectionStore, WorkbenchError> {
        ProtectionStore::open_existing_read_only(&self.root)?.ok_or_else(|| {
            err(
                ErrorCode::StorageUnavailable,
                "protection reader requires an initialized protection domain",
            )
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BackupManifestV1 {
    manifest_version: i64,
    artifact_format_version: i64,
    backup_id: String,
    kind: BackupKindV1,
    catalog_sequence: i64,
    created_at: String,
    local_date: String,
    local_iso_week: String,
    local_utc_offset_minutes: i32,
    product_id: String,
    app_version: String,
    application_id: i64,
    user_version: i64,
    source_store_generation: String,
    source_commit_seq: i64,
    database: BackupDatabaseV1,
    #[serde(default)]
    assets: Vec<BackupAssetV2>,
    #[serde(skip)]
    legacy_empty_assets_omitted: bool,
    business_digest: String,
    counts: BTreeMap<String, i64>,
    exclusions: Vec<String>,
    purpose_operation_id: Option<String>,
    artifact_digest: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BackupDatabaseV1 {
    name: String,
    bytes: u64,
    sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BackupAssetV2 {
    object_key: String,
    bytes: u64,
    sha256: String,
}

#[derive(Debug)]
struct ProtectionStore {
    connection: Connection,
    root: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BusinessParticipantV1 {
    pub instance_id: String,
    pub process_kind: String,
    pub process_id: i64,
    pub process_start_nonce: String,
}

pub(crate) fn active_maintenance_operation(
    app_root: &Path,
) -> Result<Option<String>, WorkbenchError> {
    let existing = ProtectionStore::open_existing_read_only(app_root)?;
    if let Some(store) = existing.as_ref() {
        let active=store.connection.query_row("SELECT operation_id FROM maintenance_sessions WHERE state NOT IN('committed','rolled_back') ORDER BY requested_at,operation_id LIMIT 1",[],|row|row.get(0)).optional().map_err(storage)?;
        if active.is_some() {
            return Ok(active);
        }
    }
    if let Some(operation) = journal::pending(app_root, existing.as_ref().map(|s| &s.connection))
        .map_err(|_| {
            err(
                ErrorCode::RestoreBusy,
                "journal evidence requires original operation arbitration",
            )
        })?
    {
        return Ok(Some(operation));
    }
    let Some(store) = existing else {
        return restore_coordination::pending_release_operation(app_root, None);
    };
    restore_coordination::pending_release_operation(app_root, Some(&store.connection))
}

pub(crate) fn register_business_participant(
    app_root: &Path,
    participant: &BusinessParticipantV1,
) -> Result<(), WorkbenchError> {
    // A terminal publisher may hold SQLite's checkpoint writer lock while a
    // reader prevents completion. Reject via the read-only admission view
    // before opening/configuring a writable protection connection. Recheck
    // under BEGIN IMMEDIATE below remains the registration linearization gate.
    if active_maintenance_operation(app_root)?.is_some() {
        return Err(err(
            ErrorCode::RestoreBusy,
            "business admission is waiting for durable maintenance publication",
        ));
    }
    let mut store = ProtectionStore::open(app_root)?;
    let now = timestamp()?;
    let tx = store
        .connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(storage)?;
    let active: Option<String> = tx
        .query_row(
            "SELECT operation_id FROM maintenance_sessions WHERE state NOT IN('committed','rolled_back') ORDER BY requested_at,operation_id LIMIT 1",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(storage)?;
    if active.is_some()
        || restore_coordination::pending_release_operation(app_root, Some(&tx))?.is_some()
        || journal::pending(app_root, Some(&tx))
            .map_err(|_| {
                err(
                    ErrorCode::RestoreBusy,
                    "journal evidence requires original operation arbitration",
                )
            })?
            .is_some()
    {
        return Err(err(
            ErrorCode::RestoreBusy,
            "business admission is closed by an active maintenance session",
        ));
    }
    let current: Option<(String, i64, String, String)> = tx
        .query_row(
            "SELECT process_kind,process_id,process_start_nonce,state FROM business_participants WHERE instance_id=?1",
            [&participant.instance_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()
        .map_err(storage)?;
    let changed = match current {
        None => tx
            .execute(
                "INSERT INTO business_participants(instance_id,process_kind,process_id,process_start_nonce,state,registered_at,closed_at) VALUES(?1,?2,?3,?4,'active',?5,NULL)",
                params![participant.instance_id,participant.process_kind,participant.process_id,participant.process_start_nonce,now],
            )
            .map_err(storage)?,
        Some((kind, pid, nonce, state))
            if kind == participant.process_kind
                && pid == participant.process_id
                && nonce == participant.process_start_nonce
                && state == "closed" => tx
            .execute(
                "UPDATE business_participants SET state='active',registered_at=?1,closed_at=NULL WHERE instance_id=?2 AND process_kind=?3 AND process_id=?4 AND process_start_nonce=?5 AND state='closed'",
                params![now,participant.instance_id,participant.process_kind,participant.process_id,participant.process_start_nonce],
            )
            .map_err(storage)?,
        _ => 0,
    };
    if changed != 1 {
        return Err(err(
            ErrorCode::RestoreBusy,
            "participant identity is already active or does not match this runtime",
        ));
    }
    tx.commit().map_err(storage)
}

/// Pure startup/readmission barrier; never repairs journals or opens live.
pub(crate) fn check_restore_journal_admission(app_root: &Path) -> Result<(), WorkbenchError> {
    let store = ProtectionStore::open_existing_read_only(app_root)?;
    match journal::pending(app_root, store.as_ref().map(|s| &s.connection)) {
        Ok(None) => Ok(()),
        _ => Err(err(
            ErrorCode::RestoreBusy,
            "journal evidence requires original operation arbitration",
        )),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ParticipantCloseProgress {
    Active,
    Closed,
}

/// One authoritative read snapshot, never a repair or a generic closed-row
/// idempotency shortcut. The caller still owns the original generation's SH.
pub(crate) fn participant_close_progress(
    app_root: &Path,
    participant: &BusinessParticipantV1,
    operation: &str,
) -> Result<ParticipantCloseProgress, WorkbenchError> {
    let mut store = ProtectionStore::open_existing_read_only(app_root)?
        .ok_or_else(|| err(ErrorCode::InvariantViolation, "close evidence is absent"))?;
    let tx = store.connection.transaction().map_err(storage)?;
    participant_close_proof(app_root, &tx, participant, operation)
}

fn participant_close_proof(
    app_root: &Path,
    connection: &Connection,
    participant: &BusinessParticipantV1,
    operation: &str,
) -> Result<ParticipantCloseProgress, WorkbenchError> {
    let invalid = || {
        err(
            ErrorCode::InvariantViolation,
            "original participant close evidence is inconsistent",
        )
    };
    let (registry,closed_at,ack,inflight,ack_at,session):(String,Option<String>,String,i64,Option<String>,String)=connection.query_row(
        "SELECT p.state,p.closed_at,a.state,a.inflight_count,a.close_ack_at,s.state FROM business_participants p JOIN maintenance_participant_acks a ON a.instance_id=p.instance_id JOIN maintenance_sessions s ON s.operation_id=a.operation_id WHERE p.instance_id=?1 AND p.process_kind=?2 AND p.process_id=?3 AND p.process_start_nonce=?4 AND a.operation_id=?5 AND a.process_id=p.process_id AND a.process_start_nonce=p.process_start_nonce",
        params![participant.instance_id,participant.process_kind,participant.process_id,participant.process_start_nonce,operation],
        |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?))).map_err(|_|invalid())?;
    let closed = registry == "closed"
        && closed_at.is_some()
        && ack == "closed"
        && inflight == 0
        && ack_at.is_some();
    if matches!(session.as_str(), "committed" | "rolled_back") {
        if !closed {
            if registry == "active"
                && closed_at.is_none()
                && ack == "draining"
                && ack_at.is_none()
                && participant_close::released_abort(app_root, connection, operation)?
            {
                return Ok(ParticipantCloseProgress::Active);
            }
            return Err(invalid());
        }
        let journal: Option<String> = connection
            .query_row(
                "SELECT journal_basename FROM restore_attempts WHERE operation_id=?1",
                [operation],
                |r| r.get(0),
            )
            .map_err(|_| invalid())?;
        let published = if journal.is_some() {
            match fs::symlink_metadata(
                app_root
                    .join("data")
                    .join(format!("{}.next", journal::basename(operation))),
            ) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                _ => {
                    return Err(err(
                        ErrorCode::RestoreBusy,
                        "original journal temporary is unresolved",
                    ))
                }
            }
            release::released(app_root, connection, operation)?
        } else {
            restore_coordination::abort_release_is_published(app_root, connection, operation)?
        };
        if !published {
            return Err(err(
                ErrorCode::RestoreBusy,
                "original terminal publication is pending",
            ));
        }
    } else if !matches!(
        session.as_str(),
        "requested" | "coordinator_detached" | "exclusive" | "switching"
    ) {
        return Err(err(
            ErrorCode::RestoreBusy,
            "original session requires arbitration",
        ));
    }
    if closed {
        return Ok(ParticipantCloseProgress::Closed);
    }
    if registry == "active" && closed_at.is_none() && ack == "draining" && ack_at.is_none() {
        return Ok(ParticipantCloseProgress::Active);
    }
    Err(invalid())
}

pub(crate) fn close_business_participant_intent(
    app_root: &Path,
    participant: &BusinessParticipantV1,
    operation_id: Option<&str>,
    generation: u64,
    intent: &mut Option<CloseIntent>,
) -> Result<(), WorkbenchError> {
    participant_close::close(
        app_root,
        participant,
        operation_id,
        generation,
        intent,
        &mut |_| Ok(()),
    )
}

#[cfg(test)]
pub(crate) fn close_business_participant_intent_with_probe(
    root: &Path,
    p: &BusinessParticipantV1,
    operation: Option<&str>,
    generation: u64,
    intent: &mut Option<CloseIntent>,
    probe: &mut impl FnMut(&str) -> Result<(), WorkbenchError>,
) -> Result<(), WorkbenchError> {
    participant_close::close(root, p, operation, generation, intent, probe)
}

pub(crate) fn close_business_participant(
    app_root: &Path,
    participant: &BusinessParticipantV1,
    operation_id: Option<&str>,
) -> Result<(), WorkbenchError> {
    if let Some(operation) = operation_id {
        if participant_close_progress(app_root, participant, operation)?
            == ParticipantCloseProgress::Closed
        {
            return Ok(());
        }
    }
    let mut store = ProtectionStore::open(app_root)?;
    let now = timestamp()?;
    let tx = store
        .connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(storage)?;
    let effective_operation_id = match operation_id {
        Some(operation_id) => Some(operation_id.to_owned()),
        None => tx
            .query_row(
                "SELECT operation_id FROM maintenance_sessions WHERE state NOT IN('committed','rolled_back') ORDER BY requested_at,operation_id LIMIT 1",
                [],
                |row| row.get(0),
            )
            .optional()
            .map_err(storage)?,
    };
    if let Some(operation_id) = effective_operation_id.as_deref() {
        if participant_close_proof(app_root, &tx, participant, operation_id)?
            == ParticipantCloseProgress::Closed
        {
            return Ok(());
        }
        let ack_changed = tx.execute(
            "UPDATE maintenance_participant_acks SET state='closed',inflight_count=0,close_ack_at=?1 WHERE operation_id=?2 AND instance_id=?3 AND process_id=?4 AND process_start_nonce=?5 AND state='draining'",
            params![now,operation_id,participant.instance_id,participant.process_id,participant.process_start_nonce],
        )
        .map_err(storage)?;
        if ack_changed != 1 {
            return Err(err(
                ErrorCode::InvariantViolation,
                "current maintenance acknowledgement could not be closed exactly once",
            ));
        }
    }
    let changed = tx
        .execute(
            "UPDATE business_participants SET state='closed',closed_at=?1 WHERE instance_id=?2 AND process_kind=?3 AND process_id=?4 AND process_start_nonce=?5 AND state='active'",
            params![now,participant.instance_id,participant.process_kind,participant.process_id,participant.process_start_nonce],
        )
        .map_err(storage)?;
    if changed != 1 {
        return Err(err(
            ErrorCode::InvariantViolation,
            "current committed participation could not be closed exactly once",
        ));
    }
    tx.commit().map_err(storage)
}

#[derive(Debug)]
pub(crate) struct SnapshotFacts {
    generation: String,
    commit_seq: i64,
    digest: String,
    counts: BTreeMap<String, i64>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BackupCursorV1 {
    catalog_version: i64,
    filter: String,
    last_sequence: i64,
    last_backup_id: String,
}

impl ProtectionStore {
    fn open(app_root: &Path) -> Result<Self, WorkbenchError> {
        let root = app_root.join("protection");
        ensure_directory(&root)?;
        for name in [
            "backups",
            ".staging",
            ".quarantine",
            ".pruning",
            ".deleting",
        ] {
            ensure_directory(&root.join(name))?;
        }
        let path = root.join("protection.sqlite3");
        if !path.exists() {
            initialize_protection_database(&root, &path)?;
        }
        // Cold independent processes can both leave the initializer and race on
        // `PRAGMA journal_mode=WAL`. That pragma needs a database-wide lock and
        // is not made deterministic by the later SQLite busy timeout alone.
        // Serialize only this open/configure/verify prefix with a stable
        // protection-domain lock; normal transactions remain concurrent.
        let open_lock = open_stable_lock_file(&root.join(".protection-open.lock"))?;
        open_lock.lock().map_err(storage)?;
        let connection = Connection::open_with_flags(
            &path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(storage)?;
        connection
            .busy_timeout(Duration::from_secs(10))
            .map_err(storage)?;
        // Reject an existing foreign/incompatible database before journal mode
        // can persistently rewrite its header. Keep the post-config proof too.
        verify_protection_database(&connection)?;
        protection_startup_sqlite(
            app_root,
            "open_wal",
            connection.pragma_update(None, "journal_mode", "WAL"),
        )?;
        connection
            .pragma_update(None, "synchronous", "FULL")
            .map_err(storage)?;
        connection
            .pragma_update(None, "foreign_keys", "ON")
            .map_err(storage)?;
        verify_protection_database(&connection)?;
        drop(open_lock);
        Ok(Self { connection, root })
    }

    #[cfg(test)]
    fn catalog_version(&self) -> Result<i64, WorkbenchError> {
        self.connection
            .query_row(
                "SELECT catalog_version FROM protection_metadata WHERE id=1",
                [],
                |r| r.get(0),
            )
            .map_err(storage)
    }

    fn open_existing_read_only(app_root: &Path) -> Result<Option<Self>, WorkbenchError> {
        let root = app_root.join("protection");
        if !root.exists() {
            return Ok(None);
        }
        let root_metadata = fs::symlink_metadata(&root).map_err(storage)?;
        if !root_metadata.is_dir() || root_metadata.file_type().is_symlink() {
            return Err(err(
                ErrorCode::UnsafeStoreRoot,
                "protection path is not a stable directory",
            ));
        }
        let path = root.join("protection.sqlite3");
        if !path.exists() {
            return Ok(None);
        }
        let database_metadata = fs::symlink_metadata(&path).map_err(storage)?;
        if !database_metadata.is_file() || database_metadata.file_type().is_symlink() {
            return Err(err(
                ErrorCode::UnsafeStoreRoot,
                "protection database is not a stable regular file",
            ));
        }
        let connection = Connection::open_with_flags(
            &path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(storage)?;
        connection
            .busy_timeout(Duration::from_secs(10))
            .map_err(storage)?;
        verify_protection_database(&connection)?;
        Ok(Some(Self { connection, root }))
    }
}

impl D2Service {
    pub fn get_protection_operation_v1(
        &self,
        request: &GetProtectionOperationV1Request,
    ) -> Result<Option<ProtectionOperationV1>, WorkbenchError> {
        self.get_protection_operation_v1_for_actor(request, "local_ui")
    }

    pub fn get_protection_operation_v1_for_actor(
        &self,
        request: &GetProtectionOperationV1Request,
        actor: &str,
    ) -> Result<Option<ProtectionOperationV1>, WorkbenchError> {
        validate_schema(request.schema_version)?;
        validate_uuid(&request.operation_id)?;
        let Some(store) = ProtectionStore::open_existing_read_only(&self.store.root)? else {
            return Ok(None);
        };
        let row = store.connection.query_row(
            "SELECT operation_id,capability,target_type,target_id,outcome,result_canonical,error_code,prepared_at,finished_at FROM protection_operations WHERE operation_id=?1 AND actor_id=?2",
            params![request.operation_id, actor],
            |r| Ok((r.get::<_, String>(0)?,r.get::<_, String>(1)?,r.get::<_, String>(2)?,r.get::<_, String>(3)?,r.get::<_, String>(4)?,r.get::<_, Option<String>>(5)?,r.get::<_, Option<String>>(6)?,r.get::<_, String>(7)?,r.get::<_, Option<String>>(8)?)),
        ).optional().map_err(storage)?;
        row.map(
            |(
                operation_id,
                capability,
                target_type,
                target_id,
                outcome,
                result,
                error_code,
                prepared_at,
                finished_at,
            )| {
                let result = result
                    .map(|value| serde_json::from_str(&value).map_err(serialization))
                    .transpose()?;
                Ok(ProtectionOperationV1 {
                    operation_id,
                    capability,
                    target_type,
                    target_id,
                    outcome,
                    result,
                    error_code,
                    prepared_at,
                    finished_at,
                })
            },
        )
        .transpose()
    }

    pub fn protection_overview_v1(&self) -> Result<ProtectionOverviewV1, WorkbenchError> {
        let store = ProtectionStore::open(&self.store.root)?;
        let policy = read_policy(&store.connection)?;
        let latest_success_at = store.connection.query_row(
            "SELECT published_at FROM backup_artifacts WHERE validation_status='verified' AND storage_state='available' ORDER BY catalog_seq DESC LIMIT 1",
            [], |r| r.get(0),
        ).optional().map_err(storage)?.flatten();
        drop(store);
        let backups = self.list_backups_v1(&ListBackupsV1Request {
            schema_version: 1,
            filter: "all".into(),
            cursor: None,
            limit: 100,
        })?;
        Ok(ProtectionOverviewV1 {
            protection_schema_version: PROTECTION_SCHEMA_VERSION,
            managed_root_label: "应用数据 / protection / backups".into(),
            policy,
            latest_success_at,
            backups,
        })
    }

    pub fn list_backups_v1(
        &self,
        request: &ListBackupsV1Request,
    ) -> Result<ListBackupsV1Result, WorkbenchError> {
        validate_schema(request.schema_version)?;
        if !matches!(request.filter.as_str(), "all" | "available" | "invalid")
            || !(1..=200).contains(&request.limit)
        {
            return Err(err(
                ErrorCode::ValidationFailed,
                "backup filter or limit is invalid",
            ));
        }
        let store = ProtectionStore::open(&self.store.root)?;
        list_backups_snapshot(&store.connection, &self.store.root, request)
    }

    pub fn get_backup_v1(
        &self,
        request: &GetBackupV1Request,
    ) -> Result<GetBackupV1Result, WorkbenchError> {
        validate_schema(request.schema_version)?;
        validate_uuid(&request.backup_id)?;
        let store = ProtectionStore::open(&self.store.root)?;
        let summary = query_summary(&store.connection, &request.backup_id)?
            .ok_or_else(|| err(ErrorCode::BackupMissing, "backup not found"))?;
        let manifest = if summary.artifact_digest.is_some()
            && matches!(summary.storage_state.as_str(), "available" | "quarantined")
        {
            read_and_validate_manifest(&store, &summary).ok()
        } else {
            None
        };
        Ok(GetBackupV1Result {
            summary,
            business_digest: manifest.as_ref().map(|m| m.business_digest.clone()),
            counts: manifest.as_ref().map(|m| m.counts.clone()),
            exclusions: EXCLUSIONS.iter().map(|s| (*s).to_owned()).collect(),
        })
    }

    pub fn create_manual_backup_v1(
        &self,
        request: &CreateManualBackupV1Request,
    ) -> Result<CreateManualBackupV1Result, WorkbenchError> {
        self.create_manual_backup_v1_for_actor(request, "local_ui")
    }

    pub fn create_manual_backup_v1_for_actor(
        &self,
        request: &CreateManualBackupV1Request,
        actor_id: &str,
    ) -> Result<CreateManualBackupV1Result, WorkbenchError> {
        validate_schema(request.schema_version)?;
        validate_uuid(&request.operation_id)?;
        // Historical identity is checked before the current generation. This
        // readonly lookup cannot create a protection store for a rejected new request.
        if let Some(store) = ProtectionStore::open_existing_read_only(&self.store.root)? {
            let backup_id = store
                .connection
                .query_row(
                    "SELECT target_id FROM protection_operations WHERE operation_id=?1",
                    [&request.operation_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()
                .map_err(storage)?;
            if let Some(backup_id) = backup_id {
                let digest = hex(format!(
                    "{}:{backup_id}:{:?}",
                    request.store_generation,
                    BackupKindV1::Manual
                )
                .as_bytes());
                match replay_operation::<CreateManualBackupV1Result>(
                    &store.connection,
                    &request.operation_id,
                    actor_id,
                    "CreateBackupV1",
                    "backup",
                    &backup_id,
                    &format!("store_generation={}", request.store_generation),
                    &digest,
                ) {
                    Ok(Some(result)) => {
                        checkpoint_backup_terminal(&self.store.root)?;
                        return Ok(CreateManualBackupV1Result {
                            replayed: true,
                            ..result
                        });
                    }
                    Err(error) if error.code == ErrorCode::ResultUnknown => {
                        return self.create_backup_bound(
                            BackupKindV1::Manual,
                            &request.operation_id,
                            &backup_id,
                            None,
                            &request.store_generation,
                            actor_id,
                            None,
                        )
                    }
                    Err(error) => {
                        if error.code!=ErrorCode::OperationConflict && store.connection.query_row("SELECT outcome FROM protection_operations WHERE operation_id=?1",[&request.operation_id],|r|r.get::<_,String>(0)).map_err(storage)?=="explicit_failed" {checkpoint_backup_terminal(&self.store.root)?;}
                        return Err(error);
                    }
                    Ok(None) => {}
                }
            }
        }
        if self.store_generation()? != request.store_generation {
            return Err(err(
                ErrorCode::StoreGenerationMismatch,
                "store generation changed",
            ));
        }
        let backup_id = Uuid::new_v4().hyphenated().to_string();
        self.create_backup_bound(
            BackupKindV1::Manual,
            &request.operation_id,
            &backup_id,
            None,
            &request.store_generation,
            actor_id,
            None,
        )
    }

    pub fn verify_backup_v1(
        &self,
        request: &VerifyBackupV1Request,
    ) -> Result<CreateManualBackupV1Result, WorkbenchError> {
        self.verify_backup_v1_for_actor(request, "local_ui")
    }

    pub fn verify_backup_v1_for_actor(
        &self,
        request: &VerifyBackupV1Request,
        actor_id: &str,
    ) -> Result<CreateManualBackupV1Result, WorkbenchError> {
        validate_schema(request.schema_version)?;
        validate_uuid(&request.operation_id)?;
        validate_uuid(&request.backup_id)?;
        validate_digest(&request.artifact_digest)?;
        let mut store = ProtectionStore::open(&self.store.root)?;
        let digest = canonical_digest(&serde_json::to_value(request).map_err(serialization)?)?;
        let precondition = format!("artifact={}", request.artifact_digest);
        if let Some(result) = replay_operation::<CreateManualBackupV1Result>(
            &store.connection,
            &request.operation_id,
            actor_id,
            "VerifyBackupV1",
            "backup",
            &request.backup_id,
            &precondition,
            &digest,
        )? {
            return Ok(CreateManualBackupV1Result {
                replayed: true,
                ..result
            });
        }
        let summary = query_summary(&store.connection, &request.backup_id)?
            .ok_or_else(|| err(ErrorCode::BackupMissing, "backup not found"))?;
        if summary.artifact_digest.as_deref() != Some(&request.artifact_digest) {
            return Err(err(
                ErrorCode::ArtifactIdentityConflict,
                "backup digest changed",
            ));
        }
        let manifest = read_and_validate_manifest(&store, &summary)?;
        verify_business_database(
            &store
                .root
                .join("backups")
                .join(&summary.backup_id)
                .join("business.sqlite3"),
            &manifest,
            Some(&self.store.connection),
            Some((&self.store.root, "verify_backup")),
        )?;
        let result = CreateManualBackupV1Result {
            operation_id: request.operation_id.clone(),
            outcome: "committed".into(),
            backup: summary,
            replayed: false,
            retention_cleanup_pending: vec![],
        };
        let now = timestamp()?;
        let tx = store
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage)?;
        insert_committed_operation(
            &tx,
            &request.operation_id,
            actor_id,
            "VerifyBackupV1",
            "backup",
            &request.backup_id,
            &precondition,
            &digest,
            &result,
            &now,
        )?;
        insert_audit(
            &tx,
            actor_id,
            "VerifyBackupV1",
            &request.backup_id,
            &request.operation_id,
            None,
            None,
            "committed",
            None,
            &json!({"artifactDigest":request.artifact_digest}),
            &now,
        )?;
        tx.commit().map_err(storage)?;
        checkpoint(&store.connection, &store.root)?;
        Ok(result)
    }

    pub fn update_backup_policy_v1(
        &self,
        request: &UpdateBackupPolicyV1Request,
    ) -> Result<UpdateBackupPolicyV1Result, WorkbenchError> {
        self.update_backup_policy_v1_for_actor(request, "local_ui")
    }

    pub fn update_backup_policy_v1_for_actor(
        &self,
        request: &UpdateBackupPolicyV1Request,
        actor_id: &str,
    ) -> Result<UpdateBackupPolicyV1Result, WorkbenchError> {
        validate_schema(request.schema_version)?;
        validate_uuid(&request.operation_id)?;
        let mut store = ProtectionStore::open(&self.store.root)?;
        let digest = hex(format!("{}:{}", request.policy_version, request.enabled).as_bytes());
        if let Some(result) = replay_operation::<UpdateBackupPolicyV1Result>(
            &store.connection,
            &request.operation_id,
            actor_id,
            "UpdateBackupPolicyV1",
            "backup_policy",
            "singleton",
            &format!("version={}", request.policy_version),
            &digest,
        )? {
            return Ok(UpdateBackupPolicyV1Result {
                replayed: true,
                ..result
            });
        }
        let now = timestamp()?;
        let tx = store
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage)?;
        let changed = tx.execute("UPDATE backup_policy SET enabled=?1,version=version+1,updated_at=?2 WHERE id=1 AND version=?3", params![request.enabled as i64, now, request.policy_version]).map_err(storage)?;
        if changed != 1 {
            return Err(err(
                ErrorCode::VersionConflict,
                "backup policy version changed",
            ));
        }
        let result = UpdateBackupPolicyV1Result {
            operation_id: request.operation_id.clone(),
            outcome: "committed".into(),
            enabled: request.enabled,
            policy_version: request.policy_version + 1,
            replayed: false,
        };
        insert_committed_operation(
            &tx,
            &request.operation_id,
            actor_id,
            "UpdateBackupPolicyV1",
            "backup_policy",
            "singleton",
            &format!("version={}", request.policy_version),
            &digest,
            &result,
            &now,
        )?;
        insert_audit(
            &tx,
            actor_id,
            "UpdateBackupPolicyV1",
            "singleton",
            &request.operation_id,
            None,
            None,
            "committed",
            None,
            &json!({"enabled":request.enabled,"policyVersion":result.policy_version}),
            &now,
        )?;
        tx.execute("UPDATE protection_metadata SET catalog_version=catalog_version+1,updated_at=?1 WHERE id=1", [&now]).map_err(storage)?;
        tx.commit().map_err(storage)?;
        checkpoint(&store.connection, &store.root)?;
        Ok(result)
    }

    pub fn preview_restore_backup_v1(
        &self,
        request: &PreviewRestoreBackupV1Request,
    ) -> Result<PreviewRestoreBackupV1Result, WorkbenchError> {
        validate_schema(request.schema_version)?;
        validate_uuid(&request.backup_id)?;
        validate_digest(&request.artifact_digest)?;
        let current = snapshot_facts(&self.store.connection)?;
        if current.generation != request.store_generation {
            return Err(err(
                ErrorCode::StoreGenerationMismatch,
                "store generation changed",
            ));
        }
        let store = ProtectionStore::open(&self.store.root)?;
        let summary = require_available(&store, &request.backup_id, &request.artifact_digest)?;
        let manifest = read_and_validate_manifest(&store, &summary)?;
        if !matches!(manifest.user_version, 7 | SCHEMA_VERSION) {
            return Err(err(
                ErrorCode::RestoreVersionUnsupported,
                "only schema v7 or v8 backups can be restored",
            ));
        }
        verify_business_database(
            &store
                .root
                .join("backups")
                .join(&summary.backup_id)
                .join("business.sqlite3"),
            &manifest,
            Some(&self.store.connection),
            Some((&self.store.root, "preview_backup")),
        )?;
        let impact = count_impact(&current.counts, &manifest.counts);
        let compatibility = if manifest.user_version == SCHEMA_VERSION {
            "compatible"
        } else {
            "compatible_after_migration"
        };
        let facts = json!({"backupId":summary.backup_id,"artifactDigest":request.artifact_digest,"currentGeneration":current.generation,"currentDigest":current.digest,"currentCounts":current.counts,"candidateGeneration":manifest.source_store_generation,"candidateCommitSeq":manifest.source_commit_seq,"candidateDigest":manifest.business_digest,"candidateCounts":manifest.counts,"compatibility":compatibility});
        let preview_token = canonical_digest(&facts)?;
        Ok(PreviewRestoreBackupV1Result {
            preview_token,
            backup: summary,
            current_store_generation: current.generation,
            current_business_digest: current.digest,
            current_counts: current.counts,
            candidate_store_generation: manifest.source_store_generation,
            candidate_commit_seq: manifest.source_commit_seq,
            candidate_business_digest: manifest.business_digest,
            candidate_counts: manifest.counts,
            impact,
            safety_backup_required: true,
            compatibility: compatibility.into(),
            control_domain_preserved: true,
        })
    }

    pub fn restore_backup_v1(
        &mut self,
        request: &RestoreBackupV1Request,
    ) -> Result<RestoreBackupV1Result, WorkbenchError> {
        self.restore_backup_v1_for_actor(request, "local_ui")
    }

    pub fn restore_backup_v1_for_actor(
        &mut self,
        request: &RestoreBackupV1Request,
        actor: &str,
    ) -> Result<RestoreBackupV1Result, WorkbenchError> {
        validate_schema(request.schema_version)?;
        validate_uuid(&request.operation_id)?;
        validate_uuid(&request.backup_id)?;
        validate_uuid(&request.store_generation)?;
        validate_digest(&request.artifact_digest)?;
        validate_digest(&request.preview_token)?;
        if actor.is_empty() {
            return Err(err(
                ErrorCode::ValidationFailed,
                "restore actor is required",
            ));
        }
        let Some(protection) = ProtectionStore::open_existing_read_only(&self.store.root)? else {
            return Err(err(
                ErrorCode::RestoreBusy,
                "new restores are paused while the safe restore coordinator is upgraded",
            ));
        };
        let digest = canonical_digest(&serde_json::to_value(request).map_err(serialization)?)?;
        if let Some(result) = replay_operation::<RestoreBackupV1Result>(
            &protection.connection,
            &request.operation_id,
            actor,
            "RestoreBackupV1",
            "backup",
            &request.backup_id,
            &format!(
                "store_generation={};artifact={}",
                request.store_generation, request.artifact_digest
            ),
            &digest,
        )? {
            return Ok(RestoreBackupV1Result {
                replayed: true,
                ..result
            });
        }
        Err(err(
            ErrorCode::RestoreBusy,
            "new restores are paused while the safe restore coordinator is upgraded",
        ))
    }

    pub fn delete_backup_v1(
        &self,
        request: &DeleteBackupV1Request,
    ) -> Result<DeleteBackupV1Result, WorkbenchError> {
        self.delete_backup_v1_for_actor(request, "local_ui")
    }

    pub fn delete_backup_v1_for_actor(
        &self,
        request: &DeleteBackupV1Request,
        actor_id: &str,
    ) -> Result<DeleteBackupV1Result, WorkbenchError> {
        validate_schema(request.schema_version)?;
        validate_uuid(&request.operation_id)?;
        validate_uuid(&request.backup_id)?;
        validate_digest(&request.artifact_digest)?;
        let mut store = ProtectionStore::open(&self.store.root)?;
        let digest = canonical_digest(&serde_json::to_value(request).map_err(serialization)?)?;
        let (terminal, resuming) = match replay_operation::<DeleteBackupV1Result>(
            &store.connection,
            &request.operation_id,
            actor_id,
            "DeleteBackupV1",
            "backup",
            &request.backup_id,
            &format!("artifact={}", request.artifact_digest),
            &digest,
        ) {
            Ok(Some(result)) => (Some(result), false),
            Ok(None) => (None, false),
            Err(error) if error.code == ErrorCode::ResultUnknown => (None, true),
            Err(error) => {
                if error.code != ErrorCode::OperationConflict
                    && store
                        .connection
                        .query_row(
                            "SELECT outcome FROM protection_operations WHERE operation_id=?1",
                            [&request.operation_id],
                            |r| r.get::<_, String>(0),
                        )
                        .optional()
                        .map_err(storage)?
                        .as_deref()
                        == Some("explicit_failed")
                {
                    checkpoint_backup_store_terminal(&store)?;
                }
                return Err(error);
            }
        };
        if let Some(result) = terminal {
            let summary =
                query_summary(&store.connection, &request.backup_id)?.ok_or_else(|| {
                    err(
                        ErrorCode::ResultUnknown,
                        "deleted backup receipt lost its catalog identity",
                    )
                })?;
            if summary.storage_state != "deleted"
                || summary.artifact_digest.as_deref() != Some(&request.artifact_digest)
            {
                return Err(err(
                    ErrorCode::ResultUnknown,
                    "deleted backup receipt conflicts with catalog",
                ));
            }
            for path in [
                store.root.join("backups").join(&request.backup_id),
                store.root.join(".quarantine").join(&request.backup_id),
                store
                    .root
                    .join(".deleting")
                    .join(format!("{}-{}", request.operation_id, request.backup_id)),
            ] {
                match fs::symlink_metadata(path) {
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    _ => {
                        return Err(err(
                            ErrorCode::ResultUnknown,
                            "deleted backup filesystem identity is uncertain",
                        ))
                    }
                }
            }
            checkpoint_backup_store_terminal(&store)?;
            return Ok(DeleteBackupV1Result {
                replayed: true,
                ..result
            });
        }
        let summary = query_summary(&store.connection, &request.backup_id)?
            .ok_or_else(|| err(ErrorCode::BackupMissing, "backup not found"))?;
        if summary.artifact_digest.as_deref() != Some(&request.artifact_digest) {
            return Err(err(
                ErrorCode::ArtifactIdentityConflict,
                "backup digest changed",
            ));
        }
        if summary.protected || backup_has_active_restore(&store.connection, &request.backup_id)? {
            return Err(err(
                ErrorCode::BackupProtected,
                "backup is required by an active restore",
            ));
        }
        if !resuming && !matches!(summary.storage_state.as_str(), "available" | "quarantined") {
            return Err(err(
                ErrorCode::BackupDeleteBusy,
                "backup is not deletable in its current state",
            ));
        }
        let _owner = backup_files::owner(&store.root)?;
        match replay_operation::<DeleteBackupV1Result>(
            &store.connection,
            &request.operation_id,
            actor_id,
            "DeleteBackupV1",
            "backup",
            &request.backup_id,
            &format!("artifact={}", request.artifact_digest),
            &digest,
        ) {
            Ok(Some(_)) => {
                drop(_owner);
                return self.delete_backup_v1_for_actor(request, actor_id);
            }
            Ok(None) if !resuming => {}
            Err(error) if error.code == ErrorCode::ResultUnknown && resuming => {}
            Err(error) => return Err(error),
            _ => {
                return Err(err(
                    ErrorCode::ResultUnknown,
                    "delete binding changed before ownership",
                ))
            }
        }
        let now = timestamp()?;
        if !resuming {
            let tx = store
                .connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(storage)?;
            if backup_has_active_restore(&tx, &request.backup_id)? {
                return Err(err(
                    ErrorCode::BackupProtected,
                    "backup became restore-protected before delete prepare",
                ));
            }
            let current = query_summary(&tx, &request.backup_id)?.ok_or_else(|| {
                err(
                    ErrorCode::BackupMissing,
                    "backup disappeared before delete prepare",
                )
            })?;
            if current.storage_state != summary.storage_state
                || current.artifact_digest != summary.artifact_digest
            {
                return Err(err(
                    ErrorCode::BackupDeleteBusy,
                    "backup state changed before delete prepare",
                ));
            }
            insert_prepared_operation(
                &tx,
                &request.operation_id,
                actor_id,
                "DeleteBackupV1",
                "backup",
                &request.backup_id,
                &format!("artifact={}", request.artifact_digest),
                &digest,
                &now,
            )?;
            tx.execute("UPDATE backup_artifacts SET storage_state='delete_prepared',delete_source_state=?1 WHERE backup_id=?2", params![summary.storage_state,request.backup_id]).map_err(storage)?;
            tx.commit().map_err(storage)?;
            backup_test_point(
                &self.store.root,
                &request.operation_id,
                "delete_prepared_committed",
            )?;
            checkpoint(&store.connection, &store.root)?;
        }
        backup_test_point(
            &self.store.root,
            &request.operation_id,
            "delete_prepared_checkpoint",
        )?;
        let source_state:String=store.connection.query_row("SELECT delete_source_state FROM backup_artifacts WHERE backup_id=?1 AND storage_state='delete_prepared'",[&request.backup_id],|r|r.get(0)).map_err(storage)?;
        let source_root = if source_state == "available" {
            "backups"
        } else if source_state == "quarantined" {
            ".quarantine"
        } else {
            return Err(err(ErrorCode::ResultUnknown, "delete source state differs"));
        };
        let source = store.root.join(source_root).join(&request.backup_id);
        let deleting = store
            .root
            .join(".deleting")
            .join(format!("{}-{}", request.operation_id, request.backup_id));
        let other = store
            .root
            .join(if source_root == "backups" {
                ".quarantine"
            } else {
                "backups"
            })
            .join(&request.backup_id);
        let (s, d) = (
            backup_files::exists(&source)?,
            backup_files::exists(&deleting)?,
        );
        if (s && d) || backup_files::exists(&other)? {
            return Err(err(
                ErrorCode::ResultUnknown,
                "delete exists in conflicting roots",
            ));
        }
        if s {
            deletion_manifest(&store, &summary, &source, true)?;
            fs::rename(&source, &deleting).map_err(|e| {
                err(
                    ErrorCode::ResultUnknown,
                    format!("backup delete rename is uncertain: {e}"),
                )
            })?;
            backup_test_point(&self.store.root, &request.operation_id, "delete_renamed")?;
        }
        sync_dir(&store.root.join(source_root))?;
        backup_test_point(
            &self.store.root,
            &request.operation_id,
            "delete_source_root_fsynced",
        )?;
        sync_dir(&store.root.join(".deleting"))?;
        backup_test_point(
            &self.store.root,
            &request.operation_id,
            "delete_target_root_fsynced",
        )?;
        if s || d {
            let manifest = deletion_manifest(&store, &summary, &deleting, false)?;
            backup_files::remove_bound_with_probe(&deleting, manifest.as_ref(), &mut |point| {
                backup_test_point(&self.store.root, &request.operation_id, point)
            })?;
        }
        sync_dir(&store.root.join(".deleting"))?;
        let result = DeleteBackupV1Result {
            operation_id: request.operation_id.clone(),
            outcome: "committed".into(),
            backup_id: request.backup_id.clone(),
            storage_state: "deleted".into(),
            replayed: resuming,
        };
        let now = timestamp()?;
        let tx = store
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage)?;
        tx.execute(
            "UPDATE backup_artifacts SET storage_state='deleted' WHERE backup_id=?1",
            [&request.backup_id],
        )
        .map_err(storage)?;
        if settle_prepared_operation(&tx, &request.operation_id, &result, &now)? == 0 {
            tx.rollback().map_err(storage)?;
            return Err(err(ErrorCode::ResultUnknown, "delete settlement changed"));
        }
        tx.execute("UPDATE protection_metadata SET catalog_version=catalog_version+1,updated_at=?1 WHERE id=1", [&now]).map_err(storage)?;
        insert_audit(
            &tx,
            actor_id,
            "DeleteBackupV1",
            &request.backup_id,
            &request.operation_id,
            None,
            None,
            "committed",
            None,
            &json!({"storageState":"deleted"}),
            &now,
        )?;
        tx.commit().map_err(storage)?;
        backup_test_point(
            &self.store.root,
            &request.operation_id,
            "delete_terminal_committed",
        )?;
        checkpoint(&store.connection, &store.root)?;
        Ok(result)
    }

    pub fn run_automatic_backup_if_due_v1(
        &self,
    ) -> Result<Option<CreateManualBackupV1Result>, WorkbenchError> {
        let local = local_clock()?;
        self.run_automatic_backup_if_due_at_v1(&local)
    }

    fn run_automatic_backup_if_due_at_v1(
        &self,
        local: &LocalClock,
    ) -> Result<Option<CreateManualBackupV1Result>, WorkbenchError> {
        let mut store = ProtectionStore::open(&self.store.root)?;
        let tx = store
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage)?;
        if !read_policy(&tx)?.enabled {
            tx.commit().map_err(storage)?;
            return Ok(None);
        }
        let proposed_operation_id = Uuid::new_v4().hyphenated().to_string();
        let proposed_backup_id = Uuid::new_v4().hyphenated().to_string();
        let now = timestamp()?;
        tx.execute("INSERT OR IGNORE INTO automatic_backup_slots(local_date,operation_id,backup_id,state,created_at,updated_at) VALUES(?1,?2,?3,'reserved',?4,?4)", params![local.date,proposed_operation_id,proposed_backup_id,now]).map_err(storage)?;
        let (operation_id, backup_id, slot_state): (String, String, String) = tx
            .query_row(
                "SELECT operation_id,backup_id,state FROM automatic_backup_slots WHERE local_date=?1",
                [&local.date],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .map_err(storage)?;
        tx.commit().map_err(storage)?;
        checkpoint(&store.connection, &store.root)?;
        drop(store);
        if slot_state != "reserved" {
            if slot_state == "published" {
                let store = ProtectionStore::open(&self.store.root)?;
                if !prepared_prune_ids(&store.connection)?.is_empty() {
                    if let Some(mut result) =
                        replay_automatic_terminal(&store.connection, &operation_id, &backup_id)?
                    {
                        result.retention_cleanup_pending = retention_warning(&store, &backup_id);
                        return Ok(Some(result));
                    }
                }
            }
            return Ok(None);
        }
        let original_generation: Option<String> = ProtectionStore::open(&self.store.root)?
            .connection
            .query_row(
                "SELECT precondition_canonical FROM protection_operations WHERE operation_id=?1",
                [&operation_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(storage)?;
        let generation = match original_generation {
            Some(value) => value
                .strip_prefix("store_generation=")
                .ok_or_else(|| {
                    err(
                        ErrorCode::OperationConflict,
                        "automatic original generation binding differs",
                    )
                })?
                .to_owned(),
            None => self.store_generation()?,
        };
        match self.create_backup_bound(
            BackupKindV1::Automatic,
            &operation_id,
            &backup_id,
            None,
            &generation,
            "automatic_scheduler",
            Some(local),
        ) {
            Ok(mut result) => {
                let store = ProtectionStore::open(&self.store.root)?;
                store.connection.execute("UPDATE automatic_backup_slots SET state='published',updated_at=?1 WHERE local_date=?2", params![timestamp()?,local.date]).map_err(storage)?;
                result.retention_cleanup_pending = retention_warning(&store, &backup_id);
                Ok(Some(result))
            }
            Err(error) => {
                if let Some(mut result) = self.settle_automatic_backup_error(
                    &local.date,
                    &operation_id,
                    &backup_id,
                    &error,
                )? {
                    let store = ProtectionStore::open(&self.store.root)?;
                    store.connection.execute("UPDATE automatic_backup_slots SET state='published',updated_at=?1 WHERE local_date=?2 AND operation_id=?3 AND backup_id=?4 AND state='reserved'", params![timestamp()?,local.date,operation_id,backup_id]).map_err(storage)?;
                    result.retention_cleanup_pending = retention_warning(&store, &backup_id);
                    return Ok(Some(result));
                }
                Err(error)
            }
        }
    }

    #[cfg(feature = "mcp-test-support")]
    pub fn run_automatic_backup_for_test_clock(
        &self,
        date: String,
        iso_week: String,
        offset_minutes: i32,
    ) -> Result<Option<CreateManualBackupV1Result>, WorkbenchError> {
        self.run_automatic_backup_if_due_at_v1(&LocalClock {
            date,
            iso_week,
            offset_minutes,
        })
    }

    fn create_backup_bound(
        &self,
        kind: BackupKindV1,
        operation_id: &str,
        backup_id: &str,
        purpose_operation_id: Option<&str>,
        expected_generation: &str,
        actor: &str,
        frozen_clock: Option<&LocalClock>,
    ) -> Result<CreateManualBackupV1Result, WorkbenchError> {
        validate_uuid(operation_id)?;
        validate_uuid(backup_id)?;
        let mut store = ProtectionStore::open(&self.store.root)?;
        let precondition = format!("store_generation={expected_generation}");
        let payload_digest =
            hex(format!("{}:{backup_id}:{:?}", expected_generation, kind).as_bytes());
        let needs_resume = match replay_operation::<CreateManualBackupV1Result>(
            &store.connection,
            operation_id,
            actor,
            "CreateBackupV1",
            "backup",
            backup_id,
            &precondition,
            &payload_digest,
        ) {
            Ok(Some(result)) => {
                checkpoint_backup_store_terminal(&store)?;
                return Ok(CreateManualBackupV1Result {
                    replayed: true,
                    ..result
                });
            }
            Ok(None) => false,
            Err(error) if error.code == ErrorCode::ResultUnknown => true,
            Err(error) => {
                if error.code != ErrorCode::OperationConflict
                    && store
                        .connection
                        .query_row(
                            "SELECT outcome FROM protection_operations WHERE operation_id=?1",
                            [operation_id],
                            |r| r.get::<_, String>(0),
                        )
                        .map_err(storage)?
                        == "explicit_failed"
                {
                    checkpoint_backup_store_terminal(&store)?;
                }
                return Err(error);
            }
        };
        if !needs_resume && self.store_generation()? != expected_generation {
            return Err(err(
                ErrorCode::StoreGenerationMismatch,
                "store generation changed",
            ));
        }
        let _owner = backup_files::owner(&store.root)?;
        match replay_operation::<CreateManualBackupV1Result>(
            &store.connection,
            operation_id,
            actor,
            "CreateBackupV1",
            "backup",
            backup_id,
            &precondition,
            &payload_digest,
        ) {
            Ok(Some(result)) => {
                checkpoint_backup_store_terminal(&store)?;
                return Ok(CreateManualBackupV1Result {
                    replayed: true,
                    ..result
                });
            }
            Ok(None) => {}
            Err(error) if error.code == ErrorCode::ResultUnknown => {
                return self.reconcile_prepared_backup(
                    &mut store,
                    operation_id,
                    backup_id,
                    expected_generation,
                    actor,
                    kind,
                )
            }
            Err(error) => {
                if error.code != ErrorCode::OperationConflict
                    && store
                        .connection
                        .query_row(
                            "SELECT outcome FROM protection_operations WHERE operation_id=?1",
                            [operation_id],
                            |r| r.get::<_, String>(0),
                        )
                        .optional()
                        .map_err(storage)?
                        .as_deref()
                        == Some("explicit_failed")
                {
                    checkpoint_backup_store_terminal(&store)?;
                }
                return Err(error);
            }
        }
        let local = frozen_clock.cloned().map(Ok).unwrap_or_else(local_clock)?;
        let now = timestamp()?;
        let tx = store
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage)?;
        let sequence: i64 = tx
            .query_row(
                "SELECT COALESCE(MAX(catalog_seq),0)+1 FROM backup_artifacts",
                [],
                |r| r.get(0),
            )
            .map_err(storage)?;
        insert_prepared_operation(
            &tx,
            operation_id,
            actor,
            "CreateBackupV1",
            "backup",
            backup_id,
            &precondition,
            &payload_digest,
            &now,
        )?;
        tx.execute("INSERT INTO backup_artifacts(backup_id,catalog_seq,kind,validation_status,storage_state,relative_dir,created_at,local_date,local_iso_week,local_utc_offset_minutes,app_version,purpose_operation_id) VALUES(?1,?2,?3,'unverified','staging',?1,?4,?5,?6,?7,?8,?9)", params![backup_id,sequence,kind.as_str(),now,local.date,local.iso_week,local.offset_minutes,env!("CARGO_PKG_VERSION"),purpose_operation_id]).map_err(storage)?;
        tx.commit().map_err(storage)?;
        checkpoint(&store.connection, &store.root)?;

        let staging = store
            .root
            .join(".staging")
            .join(format!("{operation_id}-{backup_id}"));
        if staging.exists() {
            return Err(err(
                ErrorCode::ResultUnknown,
                "backup staging identity already exists",
            ));
        }
        fs::create_dir(&staging).map_err(storage)?;
        backup_test_point(&self.store.root, operation_id, "backup_prepared")?;
        let candidate = staging.join("business.sqlite3");
        let build_result: Result<BackupManifestV1, WorkbenchError> = (|| {
            backup_files::directory(&staging)?;
            let mut destination = Connection::open_with_flags(
                maintenance::sqlite_path(&candidate)?,
                OpenFlags::SQLITE_OPEN_READ_WRITE
                    | OpenFlags::SQLITE_OPEN_CREATE
                    | OpenFlags::SQLITE_OPEN_NO_MUTEX
                    | OpenFlags::SQLITE_OPEN_NOFOLLOW,
            )
            .map_err(storage)?;
            // The explicit step budget owns retries; SQLite must not add its
            // default per-call busy wait and overrun the remaining budget.
            destination.busy_timeout(Duration::ZERO).map_err(storage)?;
            let backup = Backup::new(&self.store.connection, &mut destination).map_err(storage)?;
            #[cfg(test)]
            super::s1_io_probe::wait(
                &self.store.root,
                if kind == BackupKindV1::Automatic {
                    "automatic_backup"
                } else {
                    "manual_backup"
                },
                3,
            );
            #[cfg(test)]
            let mut first_more = true;
            online_backup_to_completion_with_probe(&backup, &mut |point| {
                #[cfg(test)]
                {
                    if !first_more {
                        return Ok(());
                    }
                    first_more = false;
                }
                backup_test_point(&self.store.root, operation_id, point)
            })?;
            drop(backup);
            destination
                .pragma_update(None, "journal_mode", "DELETE")
                .map_err(storage)?;
            destination.close().map_err(|(_, error)| storage(error))?;
            backup_test_point(&self.store.root, operation_id, "backup_copy_closed")?;
            File::open(&candidate)
                .and_then(|f| f.sync_all())
                .map_err(storage)?;
            backup_test_point(&self.store.root, operation_id, "backup_database_fsynced")?;
            let facts = snapshot_facts(&open_read_only(&candidate)?)?;
            let database_bytes = fs::metadata(&candidate).map_err(storage)?.len();
            let database_digest = file_sha256(&candidate)?;
            let assets = copy_idea_assets_into_backup(
                &self.store.root,
                &open_read_only(&candidate)?,
                &staging,
            )?;
            let mut manifest = BackupManifestV1 {
                manifest_version: MANIFEST_VERSION,
                artifact_format_version: ARTIFACT_FORMAT_VERSION,
                backup_id: backup_id.to_owned(),
                kind,
                catalog_sequence: sequence,
                created_at: now.clone(),
                local_date: local.date.clone(),
                local_iso_week: local.iso_week.clone(),
                local_utc_offset_minutes: local.offset_minutes,
                product_id: PRODUCT_ID.into(),
                app_version: env!("CARGO_PKG_VERSION").into(),
                application_id: APPLICATION_ID,
                user_version: SCHEMA_VERSION,
                source_store_generation: facts.generation,
                source_commit_seq: facts.commit_seq,
                database: BackupDatabaseV1 {
                    name: "business.sqlite3".into(),
                    bytes: database_bytes,
                    sha256: database_digest,
                },
                assets,
                legacy_empty_assets_omitted: false,
                business_digest: facts.digest,
                counts: facts.counts,
                exclusions: EXCLUSIONS.iter().map(|s| (*s).to_owned()).collect(),
                purpose_operation_id: purpose_operation_id.map(str::to_owned),
                artifact_digest: String::new(),
            };
            manifest.artifact_digest = manifest_digest(&manifest)?;
            write_synced(
                &staging.join("manifest.json.tmp"),
                &serde_json::to_vec(&manifest).map_err(serialization)?,
            )?;
            backup_test_point(
                &self.store.root,
                operation_id,
                "backup_manifest_file_fsynced",
            )?;
            fs::rename(
                staging.join("manifest.json.tmp"),
                staging.join("manifest.json"),
            )
            .map_err(storage)?;
            backup_test_point(&self.store.root, operation_id, "backup_manifest_renamed")?;
            sync_dir(&staging)?;
            backup_test_point(&self.store.root, operation_id, "backup_manifest_fsynced")?;
            backup_test_point(&self.store.root, operation_id, "backup_before_verify")?;
            verify_business_database(&candidate, &manifest, Some(&self.store.connection), None)?;
            persist_verified_staging(&store, backup_id, &manifest)?;
            backup_test_point(&self.store.root, operation_id, "backup_verified_staging")?;
            let final_dir = store.root.join("backups").join(backup_id);
            if backup_files::exists(&final_dir)? {
                return Err(err(
                    ErrorCode::ResultUnknown,
                    "publish destination already exists",
                ));
            }
            fs::rename(&staging, &final_dir).map_err(|e| {
                err(
                    ErrorCode::ResultUnknown,
                    format!("backup publish rename is uncertain: {e}"),
                )
            })?;
            backup_test_point(&self.store.root, operation_id, "backup_publish_renamed")?;
            sync_dir(&store.root.join(".staging"))?;
            sync_dir(&store.root.join("backups"))?;
            backup_test_point(&self.store.root, operation_id, "backup_published_fsynced")?;
            Ok(manifest)
        })();
        let manifest = match build_result {
            Ok(value) => value,
            Err(error) => {
                if error.code == ErrorCode::ResultUnknown {
                    return Err(error);
                }
                mark_backup_failed(
                    &mut store,
                    operation_id,
                    backup_id,
                    &staging,
                    error.code.as_str(),
                )
                .map_err(|error| err(ErrorCode::ResultUnknown, error.detail))?;
                return Err(error);
            }
        };
        let now_finished = timestamp()?;
        let summary = BackupSummaryV1 {
            backup_id: backup_id.into(),
            catalog_sequence: sequence,
            kind,
            validation_status: "verified".into(),
            storage_state: "available".into(),
            created_at: now,
            local_date: local.date,
            local_iso_week: local.iso_week,
            app_version: env!("CARGO_PKG_VERSION").into(),
            user_version: Some(manifest.user_version),
            source_store_generation: Some(manifest.source_store_generation.clone()),
            source_commit_seq: Some(manifest.source_commit_seq),
            database_bytes: Some(manifest.database.bytes),
            artifact_digest: Some(manifest.artifact_digest.clone()),
            diagnostic_code: None,
            protected: kind == BackupKindV1::Safety,
        };
        let result = CreateManualBackupV1Result {
            operation_id: operation_id.into(),
            outcome: "committed".into(),
            backup: summary,
            replayed: false,
            retention_cleanup_pending: vec![],
        };
        let tx = store
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage)?;
        tx.execute("UPDATE backup_artifacts SET validation_status='verified',storage_state='available',manifest_digest=?1,artifact_digest=?1,database_digest=?2,database_bytes=?3,source_application_id=?4,source_user_version=?5,source_store_generation=?6,source_commit_seq=?7,verified_at=?8,published_at=?8 WHERE backup_id=?9", params![manifest.artifact_digest,manifest.database.sha256,manifest.database.bytes as i64,manifest.application_id,manifest.user_version,manifest.source_store_generation,manifest.source_commit_seq,now_finished,backup_id]).map_err(storage)?;
        if settle_prepared_operation(&tx, operation_id, &result, &now_finished)? == 0 {
            tx.rollback().map_err(storage)?;
            return replay_operation::<CreateManualBackupV1Result>(
                &store.connection,
                operation_id,
                actor,
                "CreateBackupV1",
                "backup",
                backup_id,
                &precondition,
                &payload_digest,
            )?
            .map(|value| CreateManualBackupV1Result {
                replayed: true,
                ..value
            })
            .ok_or_else(|| {
                err(
                    ErrorCode::ResultUnknown,
                    "backup settlement changed concurrently",
                )
            });
        }
        tx.execute("UPDATE protection_metadata SET catalog_version=catalog_version+1,updated_at=?1 WHERE id=1", [&now_finished]).map_err(storage)?;
        insert_audit(
            &tx,
            actor,
            "CreateBackupV1",
            backup_id,
            operation_id,
            Some(expected_generation),
            Some(expected_generation),
            "committed",
            None,
            &json!({"kind":kind,"artifactDigest":manifest.artifact_digest}),
            &now_finished,
        )?;
        tx.commit().map_err(storage)?;
        backup_test_point(
            &self.store.root,
            operation_id,
            "backup_receipt_committed_before_checkpoint",
        )?;
        checkpoint(&store.connection, &store.root)?;
        backup_test_point(&self.store.root, operation_id, "backup_receipt_committed")?;
        Ok(result)
    }

    fn reconcile_prepared_backup(
        &self,
        store: &mut ProtectionStore,
        operation_id: &str,
        backup_id: &str,
        expected_generation: &str,
        actor: &str,
        expected_kind: BackupKindV1,
    ) -> Result<CreateManualBackupV1Result, WorkbenchError> {
        let final_dir = store.root.join("backups").join(backup_id);
        let summary = query_summary(&store.connection, backup_id)?.ok_or_else(|| {
            err(
                ErrorCode::ResultUnknown,
                "automatic backup remains prepared without an artifact receipt",
            )
        })?;
        if summary.kind != expected_kind {
            return Err(err(
                ErrorCode::ResultUnknown,
                "candidate kind differs from original binding",
            ));
        }
        let staging = store
            .root
            .join(".staging")
            .join(format!("{operation_id}-{backup_id}"));
        let quarantine = store.root.join(".quarantine").join(backup_id);
        let (s, f, q) = (
            backup_files::exists(&staging)?,
            backup_files::exists(&final_dir)?,
            backup_files::exists(&quarantine)?,
        );
        if [s, f, q].into_iter().filter(|v| *v).count() > 1 {
            return Err(err(
                ErrorCode::ResultUnknown,
                "backup exists in multiple managed roots",
            ));
        }
        if summary.validation_status == "invalid" && summary.storage_state == "quarantine_prepared"
        {
            mark_backup_failed(
                store,
                operation_id,
                backup_id,
                &staging,
                summary
                    .diagnostic_code
                    .as_deref()
                    .unwrap_or("storage_unavailable"),
            )
            .map_err(|e| err(ErrorCode::ResultUnknown, e.detail))?;
            let terminal = query_summary(&store.connection, backup_id)?.ok_or_else(|| {
                err(
                    ErrorCode::ResultUnknown,
                    "failed backup catalog disappeared",
                )
            })?;
            return Err(err(
                ErrorCode::from_str(
                    terminal
                        .diagnostic_code
                        .as_deref()
                        .unwrap_or("storage_unavailable"),
                )
                .unwrap_or(ErrorCode::StorageUnavailable),
                "backup previously failed",
            ));
        }
        if summary.storage_state != "staging" || q {
            return Err(err(
                ErrorCode::ResultUnknown,
                "prepared backup durable/file state differs",
            ));
        }
        if f && summary.validation_status != "verified" {
            return Err(err(
                ErrorCode::ResultUnknown,
                "unverified final is outside the legal publication states",
            ));
        }
        if f && (summary.artifact_digest.is_none()
            || !backup_files::exists(&final_dir.join("manifest.json"))?)
        {
            return Err(err(
                ErrorCode::ResultUnknown,
                "verified final lost its durable manifest identity",
            ));
        }
        if !s && !f {
            mark_backup_failed(
                store,
                operation_id,
                backup_id,
                &staging,
                "candidate_stage_failed",
            )
            .map_err(|e| err(ErrorCode::ResultUnknown, e.detail))?;
            return Err(err(
                ErrorCode::CandidateStageFailed,
                "prepared candidate is missing",
            ));
        }
        let directory = if s { &staging } else { &final_dir };
        backup_files::candidate(directory)?;
        let verified = (|| {
            let manifest =
                candidate_manifest(store, &summary, directory, expected_generation, None)?;
            verify_business_database(
                &directory.join("business.sqlite3"),
                &manifest,
                Some(&self.store.connection),
                None,
            )?;
            Ok::<_, WorkbenchError>(manifest)
        })();
        let manifest = match verified {
            Ok(value) => value,
            Err(error)
                if matches!(
                    error.code,
                    ErrorCode::ResultUnknown | ErrorCode::ArtifactIdentityConflict
                ) =>
            {
                return Err(err(ErrorCode::ResultUnknown, error.detail))
            }
            Err(error) => {
                let code = if error.code == ErrorCode::StorageUnavailable {
                    "storage_unavailable"
                } else {
                    "backup_validation_failed"
                };
                mark_backup_failed(store, operation_id, backup_id, directory, code)
                    .map_err(|e| err(ErrorCode::ResultUnknown, e.detail))?;
                return Err(err(
                    ErrorCode::from_str(code).unwrap(),
                    "candidate verification failed",
                ));
            }
        };
        if s {
            persist_verified_staging(store, backup_id, &manifest)?;
            fs::rename(&staging, &final_dir).map_err(|e| {
                err(
                    ErrorCode::ResultUnknown,
                    format!("resume publish rename uncertain: {e}"),
                )
            })?;
            sync_dir(&store.root.join(".staging"))?;
            sync_dir(&store.root.join("backups"))?;
        }
        let result = CreateManualBackupV1Result {
            operation_id: operation_id.into(),
            outcome: "committed".into(),
            backup: BackupSummaryV1 {
                validation_status: "verified".into(),
                storage_state: "available".into(),
                user_version: Some(manifest.user_version),
                source_store_generation: Some(manifest.source_store_generation.clone()),
                source_commit_seq: Some(manifest.source_commit_seq),
                database_bytes: Some(manifest.database.bytes),
                artifact_digest: Some(manifest.artifact_digest.clone()),
                diagnostic_code: None,
                ..summary
            },
            replayed: true,
            retention_cleanup_pending: vec![],
        };
        #[cfg(test)]
        if let Some(barrier) = AUTOMATIC_SUCCESS_SETTLEMENT_BARRIER
            .get_or_init(|| std::sync::Mutex::new(None))
            .lock()
            .ok()
            .and_then(|value| value.clone())
            .filter(|barrier| barrier.operation_id == operation_id)
        {
            barrier.observed.wait();
            barrier.resume.wait();
        }
        let now = timestamp()?;
        let tx = store
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage)?;
        tx.execute("UPDATE backup_artifacts SET validation_status='verified',storage_state='available',manifest_digest=?1,artifact_digest=?1,database_digest=?2,database_bytes=?3,source_application_id=?4,source_user_version=?5,source_store_generation=?6,source_commit_seq=?7,verified_at=COALESCE(verified_at,?8),published_at=COALESCE(published_at,?8) WHERE backup_id=?9", params![manifest.artifact_digest,manifest.database.sha256,manifest.database.bytes as i64,manifest.application_id,manifest.user_version,manifest.source_store_generation,manifest.source_commit_seq,now,backup_id]).map_err(storage)?;
        if settle_prepared_operation(&tx, operation_id, &result, &now)? == 0 {
            tx.rollback().map_err(storage)?;
            let precondition = format!("store_generation={expected_generation}");
            let payload_digest =
                hex(format!("{}:{backup_id}:{:?}", expected_generation, manifest.kind).as_bytes());
            return replay_operation::<CreateManualBackupV1Result>(
                &store.connection,
                operation_id,
                actor,
                "CreateBackupV1",
                "backup",
                backup_id,
                &precondition,
                &payload_digest,
            )?
            .map(|value| CreateManualBackupV1Result {
                replayed: true,
                ..value
            })
            .ok_or_else(|| {
                err(
                    ErrorCode::ResultUnknown,
                    "backup settlement changed concurrently",
                )
            });
        }
        tx.execute("UPDATE protection_metadata SET catalog_version=catalog_version+1,updated_at=?1 WHERE id=1", [&now]).map_err(storage)?;
        insert_audit(
            &tx,
            actor,
            "CreateBackupV1",
            backup_id,
            operation_id,
            Some(expected_generation),
            Some(expected_generation),
            "committed",
            None,
            &json!({"kind":manifest.kind,"artifactDigest":manifest.artifact_digest,"reconciled":true}),
            &now,
        )?;
        tx.commit().map_err(storage)?;
        checkpoint(&store.connection, &store.root)?;
        Ok(result)
    }

    fn settle_automatic_backup_error(
        &self,
        local_date: &str,
        operation_id: &str,
        backup_id: &str,
        error: &WorkbenchError,
    ) -> Result<Option<CreateManualBackupV1Result>, WorkbenchError> {
        if error.code == ErrorCode::ResultUnknown {
            return Ok(None);
        }
        let mut store = ProtectionStore::open(&self.store.root)?;
        let outcome: Option<String> = store
            .connection
            .query_row(
                "SELECT outcome FROM protection_operations WHERE operation_id=?1",
                [operation_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(storage)?;
        let operation_is_terminal = outcome.as_deref() == Some("explicit_failed");
        if !operation_is_terminal {
            return Ok(None);
        }
        let now = timestamp()?;
        let tx = store
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage)?;
        if tx.execute("UPDATE automatic_backup_slots SET state='terminal_failed',updated_at=?1 WHERE local_date=?2 AND operation_id=?3 AND backup_id=?4 AND state='reserved'", params![now,local_date,operation_id,backup_id]).map_err(storage)? == 0 {
            tx.rollback().map_err(storage)?;
            return replay_automatic_terminal(&store.connection, operation_id, backup_id);
        }
        tx.commit().map_err(storage)?;
        checkpoint(&store.connection, &store.root)?;
        Ok(None)
    }
}

fn replay_automatic_terminal(
    connection: &Connection,
    operation_id: &str,
    backup_id: &str,
) -> Result<Option<CreateManualBackupV1Result>, WorkbenchError> {
    let row: Option<(String, String, String, String, Option<String>, Option<String>)> = connection.query_row("SELECT actor_id,capability,target_id,outcome,result_canonical,error_code FROM protection_operations WHERE operation_id=?1", [operation_id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?))).optional().map_err(storage)?;
    let Some((actor, capability, target, outcome, result, error_code)) = row else {
        return Err(err(
            ErrorCode::ResultUnknown,
            "automatic operation disappeared during settlement",
        ));
    };
    if actor != "automatic_scheduler" || capability != "CreateBackupV1" || target != backup_id {
        return Err(err(
            ErrorCode::OperationConflict,
            "automatic operation binding changed",
        ));
    }
    match outcome.as_str() {
        "committed" => Ok(Some(CreateManualBackupV1Result {
            replayed: true,
            ..serde_json::from_str(result.as_deref().ok_or_else(|| {
                err(
                    ErrorCode::InvariantViolation,
                    "committed automatic operation has no result",
                )
            })?)
            .map_err(serialization)?
        })),
        "explicit_failed" => Err(err(
            ErrorCode::from_str(error_code.as_deref().unwrap_or("storage_unavailable"))
                .unwrap_or(ErrorCode::StorageUnavailable),
            "automatic operation previously failed",
        )),
        _ => Err(err(
            ErrorCode::ResultUnknown,
            "automatic operation remains prepared",
        )),
    }
}

fn initialize_protection_database(root: &Path, path: &Path) -> Result<(), WorkbenchError> {
    initialize_protection_database_with_probe(root, path, &mut |_, _| Ok(()))
}

fn initialize_protection_database_with_probe(
    root: &Path,
    path: &Path,
    probe: &mut impl FnMut(&'static str, usize) -> Result<(), WorkbenchError>,
) -> Result<(), WorkbenchError> {
    use rusqlite::fallible_iterator::FallibleIterator;
    #[cfg(feature = "mcp-test-support")]
    wait_at_cold_initialization_test_barrier()?;
    let lock_path = root.join(".protection-init.lock");
    let lock_file = open_stable_lock_file(&lock_path)?;
    lock_file.lock().map_err(storage)?;
    if path.exists() {
        return Ok(());
    }
    let candidate = root.join(".protection-init-candidate.sqlite3");
    if candidate.exists() {
        let metadata = fs::symlink_metadata(&candidate).map_err(storage)?;
        if !metadata.is_file() || metadata.file_type().is_symlink() {
            return Err(err(
                ErrorCode::UnsafeStoreRoot,
                "protection initialization candidate is not a stable file",
            ));
        }
        return Err(err(
            ErrorCode::StorageUnavailable,
            "a preserved protection initialization candidate requires diagnosis",
        ));
    }
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&candidate)
        .and_then(|file| file.sync_all())
        .map_err(storage)?;
    let mut connection = Connection::open_with_flags(
        &candidate,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(storage)?;
    connection
        .pragma_update(None, "application_id", PROTECTION_APPLICATION_ID)
        .map_err(storage)?;
    connection
        .pragma_update(None, "foreign_keys", "ON")
        .map_err(storage)?;
    let now = timestamp()?;
    let tx = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(storage)?;
    let mut batch = rusqlite::Batch::new(&tx, PROTECTION_SCHEMA_SQL);
    let mut ordinal = 0;
    while let Some(mut statement) = batch.next().map_err(storage)? {
        ordinal += 1;
        probe("init_ddl_before", ordinal)?;
        statement.execute([]).map_err(storage)?;
        drop(statement);
        probe("init_ddl_after", ordinal)?;
    }
    drop(batch);
    let actual = hex(PROTECTION_SCHEMA_SQL.as_bytes());
    if actual != MIGRATION_CHECKSUM {
        return Err(err(
            ErrorCode::MigrationChecksumMismatch,
            "protection migration source checksum changed",
        ));
    }
    probe("init_migration_row_before", 0)?;
    tx.execute("INSERT INTO protection_schema_migrations(version,name,checksum,applied_at) VALUES(1,?1,?2,?3)", params![MIGRATION_NAME,actual,now]).map_err(storage)?;
    probe("init_migration_row_after", 0)?;
    probe("init_metadata_seed_before", 0)?;
    tx.execute("INSERT INTO protection_metadata(id,catalog_version,created_at,updated_at) VALUES(1,1,?1,?1)", [&now]).map_err(storage)?;
    probe("init_metadata_seed_after", 0)?;
    probe("init_policy_seed_before", 0)?;
    tx.execute("INSERT INTO backup_policy(id,enabled,recent_count,weekly_count,version,created_at,updated_at) VALUES(1,1,7,4,1,?1,?1)", [&now]).map_err(storage)?;
    probe("init_policy_seed_after", 0)?;
    probe("init_user_version_before", 0)?;
    tx.pragma_update(None, "user_version", PROTECTION_SCHEMA_VERSION)
        .map_err(storage)?;
    probe("init_user_version_after", 0)?;
    probe("init_commit_before", 0)?;
    tx.commit().map_err(storage)?;
    probe("init_commit_after", 0)?;
    connection
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
        .map_err(storage)?;
    drop(connection);
    verify_protection_database(&open_read_only(&candidate)?)?;
    File::open(&candidate)
        .and_then(|f| f.sync_all())
        .map_err(storage)?;
    if path.exists() {
        return Err(err(
            ErrorCode::OperationConflict,
            "protection database appeared inside the initialization lock",
        ));
    }
    // Every product initializer holds the same stable advisory lock from the
    // second existence check through this rename, so rename consumes the sole
    // candidate without replacing another product initializer's database.
    fs::rename(&candidate, path).map_err(storage)?;
    sync_dir(root)?;
    Ok(())
}

fn open_stable_lock_file(path: &Path) -> Result<File, WorkbenchError> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW);
    let file = options.open(path).map_err(storage)?;
    let metadata = file.metadata().map_err(storage)?;
    let path_metadata = fs::symlink_metadata(path).map_err(storage)?;
    if !metadata.is_file() || !path_metadata.is_file() || path_metadata.file_type().is_symlink() {
        return Err(err(
            ErrorCode::UnsafeStoreRoot,
            "protection initialization lock is not a stable file",
        ));
    }
    Ok(file)
}

#[cfg(feature = "mcp-test-support")]
fn wait_at_cold_initialization_test_barrier() -> Result<(), WorkbenchError> {
    let Ok(root) = std::env::var("JISI_AUTO_BACKUP_TEST_INIT_BARRIER") else {
        return Ok(());
    };
    let root = PathBuf::from(root);
    ensure_directory(&root)?;
    let ready = root.join(format!("ready-{}", std::process::id()));
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&ready)
        .and_then(|file| file.sync_all())
        .map_err(storage)?;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let ready_count = fs::read_dir(&root)
            .map_err(storage)?
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().starts_with("ready-"))
            .count();
        if ready_count >= 2 {
            return Ok(());
        }
        if std::time::Instant::now() >= deadline {
            return Err(err(
                ErrorCode::WorkerUnavailable,
                "cold initialization test barrier timed out",
            ));
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn protection_startup_sqlite<T>(
    root: &Path,
    stage: &str,
    result: rusqlite::Result<T>,
) -> Result<T, WorkbenchError> {
    #[cfg(feature = "mcp-test-support")]
    if let Err(rusqlite::Error::SqliteFailure(code, _)) = &result {
        let isolated = root
            .canonicalize()
            .ok()
            .zip(std::env::temp_dir().canonicalize().ok())
            .is_some_and(|(r, t)| r.starts_with(t));
        if isolated {
            let marker = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(root.join(".restore-3c1-fixture"));
            if let Ok(mut file) = marker {
                if file.metadata().is_ok_and(|m| m.is_file() && m.len() == 22) {
                    let mut bytes = Vec::new();
                    if file.read_to_end(&mut bytes).is_ok() && bytes == b"isolated-synthetic-3c1" {
                        eprintln!(
                            "JISI_SYNTHETIC_SQLITE stage={stage} primary={:?} extended={}",
                            code.code, code.extended_code
                        );
                    }
                }
            }
        }
    }
    #[cfg(not(feature = "mcp-test-support"))]
    let _ = (root, stage);
    result.map_err(storage)
}

fn verify_protection_database(connection: &Connection) -> Result<(), WorkbenchError> {
    let root = connection
        .path()
        .and_then(|p| Path::new(p).parent())
        .and_then(Path::parent)
        .unwrap_or_else(|| Path::new(""));
    let application_id: i64 = protection_startup_sqlite(
        root,
        "verify_application_id",
        connection.query_row("PRAGMA application_id", [], |r| r.get(0)),
    )?;
    let user_version: i64 = protection_startup_sqlite(
        root,
        "verify_user_version",
        connection.query_row("PRAGMA user_version", [], |r| r.get(0)),
    )?;
    if application_id != PROTECTION_APPLICATION_ID {
        return Err(err(
            ErrorCode::ForeignApplicationId,
            "protection database belongs to another application",
        ));
    }
    if user_version != PROTECTION_SCHEMA_VERSION {
        return Err(err(
            ErrorCode::IncompatibleSchemaVersion,
            "protection schema version is unsupported",
        ));
    }
    let checksum: String = protection_startup_sqlite(
        root,
        "verify_migration",
        connection.query_row(
            "SELECT checksum FROM protection_schema_migrations WHERE version=1 AND name=?1",
            [MIGRATION_NAME],
            |r| r.get(0),
        ),
    )?;
    let actual = hex(PROTECTION_SCHEMA_SQL.as_bytes());
    if checksum != actual || checksum != MIGRATION_CHECKSUM {
        return Err(err(
            ErrorCode::MigrationChecksumMismatch,
            "protection migration checksum differs",
        ));
    }
    let quick: String = protection_startup_sqlite(
        root,
        "verify_quick_check",
        connection.query_row("PRAGMA quick_check", [], |r| r.get(0)),
    )?;
    if quick != "ok" {
        return Err(err(
            ErrorCode::CorruptStore,
            "protection quick_check failed",
        ));
    }
    Ok(())
}

fn ensure_directory(path: &Path) -> Result<(), WorkbenchError> {
    if !path.exists() {
        match fs::create_dir(path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir_all(path).map_err(storage)?;
            }
            Err(error) => return Err(storage(error)),
        }
    }
    let metadata = fs::symlink_metadata(path).map_err(storage)?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(err(
            ErrorCode::UnsafeStoreRoot,
            "protection path is not a stable directory",
        ));
    }
    Ok(())
}

fn read_policy(connection: &Connection) -> Result<BackupPolicyV1, WorkbenchError> {
    connection
        .query_row(
            "SELECT enabled,recent_count,weekly_count,version FROM backup_policy WHERE id=1",
            [],
            |r| {
                Ok(BackupPolicyV1 {
                    enabled: r.get::<_, i64>(0)? != 0,
                    recent_count: r.get(1)?,
                    weekly_count: r.get(2)?,
                    version: r.get(3)?,
                })
            },
        )
        .map_err(storage)
}

fn summary_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<BackupSummaryV1> {
    let kind: String = row.get(2)?;
    Ok(BackupSummaryV1 {
        backup_id: row.get(0)?,
        catalog_sequence: row.get(1)?,
        kind: match kind.as_str() {
            "automatic" => BackupKindV1::Automatic,
            "safety" => BackupKindV1::Safety,
            _ => BackupKindV1::Manual,
        },
        validation_status: row.get(3)?,
        storage_state: row.get(4)?,
        created_at: row.get(5)?,
        local_date: row.get(6)?,
        local_iso_week: row.get(7)?,
        app_version: row.get(8)?,
        user_version: row.get(9)?,
        source_store_generation: row.get(10)?,
        source_commit_seq: row.get(11)?,
        database_bytes: row.get::<_, Option<i64>>(12)?.map(|v| v as u64),
        artifact_digest: row.get(13)?,
        diagnostic_code: row.get(14)?,
        protected: row.get::<_, Option<String>>(15)?.is_some(),
    })
}

fn query_summary(
    connection: &Connection,
    backup_id: &str,
) -> Result<Option<BackupSummaryV1>, WorkbenchError> {
    connection.query_row("SELECT backup_id,catalog_seq,kind,validation_status,storage_state,created_at,local_date,local_iso_week,app_version,source_user_version,source_store_generation,source_commit_seq,database_bytes,artifact_digest,diagnostic_code,purpose_operation_id FROM backup_artifacts WHERE backup_id=?1", [backup_id], summary_from_row).optional().map_err(storage)
}

fn require_available(
    store: &ProtectionStore,
    backup_id: &str,
    digest: &str,
) -> Result<BackupSummaryV1, WorkbenchError> {
    let summary = query_summary(&store.connection, backup_id)?
        .ok_or_else(|| err(ErrorCode::BackupMissing, "backup not found"))?;
    if summary.artifact_digest.as_deref() != Some(digest) {
        return Err(err(
            ErrorCode::ArtifactIdentityConflict,
            "backup digest changed",
        ));
    }
    if summary.validation_status != "verified" {
        return Err(err(ErrorCode::BackupNotVerified, "backup is not verified"));
    }
    if summary.storage_state != "available" {
        return Err(err(ErrorCode::BackupUnavailable, "backup is not available"));
    }
    Ok(summary)
}

fn snapshot_facts(connection: &Connection) -> Result<SnapshotFacts, WorkbenchError> {
    let user_version: i64 = connection
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .map_err(storage)?;
    let (generation, commit_seq): (String, i64) = connection
        .query_row(
            "SELECT store_generation,commit_seq FROM store_metadata WHERE id=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(storage)?;
    let mut counts = BTreeMap::new();
    let mut hasher = Sha256::new();
    for (table, key) in BACKUP_TABLES {
        let exists: i64 = connection
            .query_row(
                "SELECT count(*) FROM sqlite_schema WHERE type='table' AND name=?1",
                [*table],
                |row| row.get(0),
            )
            .map_err(storage)?;
        if exists == 0 {
            if user_version == SCHEMA_VERSION {
                return Err(err(
                    ErrorCode::BackupValidationFailed,
                    format!("required v8 backup table is missing: {table}"),
                ));
            }
            continue;
        }
        let count: i64 = connection
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
            .map_err(storage)?;
        counts.insert((*key).to_owned(), count);
        hash_table(connection, table, &mut hasher)?;
    }
    Ok(SnapshotFacts {
        generation,
        commit_seq,
        digest: format!("{:x}", hasher.finalize()),
        counts,
    })
}

fn hash_table(
    connection: &Connection,
    table: &str,
    hasher: &mut Sha256,
) -> Result<(), WorkbenchError> {
    hasher.update(b"table\0");
    hasher.update(table.as_bytes());
    hasher.update(b"\0");
    let escaped = table.replace('"', "\"\"");
    let mut pragma = connection
        .prepare(&format!("PRAGMA table_info(\"{escaped}\")"))
        .map_err(storage)?;
    let columns = pragma
        .query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(5)?,
            ))
        })
        .map_err(storage)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(storage)?;
    if columns.is_empty() {
        return Err(err(
            ErrorCode::InvariantViolation,
            "backup table has no columns",
        ));
    }
    let mut primary = columns
        .iter()
        .filter(|(_, _, pk)| *pk > 0)
        .collect::<Vec<_>>();
    primary.sort_by_key(|(_, _, pk)| *pk);
    let order = if primary.is_empty() {
        "rowid".to_owned()
    } else {
        primary
            .iter()
            .map(|(_, name, _)| format!("\"{}\"", name.replace('"', "\"\"")))
            .collect::<Vec<_>>()
            .join(",")
    };
    for (_, name, _) in &columns {
        hasher.update(b"column\0");
        hasher.update(name.as_bytes());
        hasher.update(b"\0");
    }
    let mut statement = connection
        .prepare(&format!("SELECT * FROM \"{escaped}\" ORDER BY {order}"))
        .map_err(storage)?;
    let mut rows = statement.query([]).map_err(storage)?;
    while let Some(row) = rows.next().map_err(storage)? {
        hasher.update(b"row\0");
        for index in 0..columns.len() {
            use rusqlite::types::ValueRef;
            match row.get_ref(index).map_err(storage)? {
                ValueRef::Null => hasher.update(b"null\0"),
                ValueRef::Integer(v) => {
                    hasher.update(b"integer\0");
                    hasher.update(v.to_string().as_bytes());
                    hasher.update(b"\0");
                }
                ValueRef::Real(v) => {
                    hasher.update(b"real\0");
                    hasher.update(v.to_bits().to_be_bytes());
                }
                ValueRef::Text(v) => {
                    hasher.update(b"text\0");
                    hasher.update((v.len() as u64).to_be_bytes());
                    hasher.update(v);
                }
                ValueRef::Blob(v) => {
                    hasher.update(b"blob\0");
                    hasher.update((v.len() as u64).to_be_bytes());
                    hasher.update(v);
                }
            }
        }
    }
    Ok(())
}

fn read_and_validate_manifest(
    store: &ProtectionStore,
    summary: &BackupSummaryV1,
) -> Result<BackupManifestV1, WorkbenchError> {
    let base = match summary.storage_state.as_str() {
        "available" => store.root.join("backups"),
        "quarantined" => store.root.join(".quarantine"),
        _ => {
            return Err(err(
                ErrorCode::BackupUnavailable,
                "backup files are unavailable",
            ))
        }
    };
    let dir = base.join(&summary.backup_id);
    let metadata = fs::symlink_metadata(&dir).map_err(storage)?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(err(
            ErrorCode::BackupValidationFailed,
            "backup directory identity is unsafe",
        ));
    }
    let entries = fs::read_dir(&dir)
        .map_err(storage)?
        .map(|e| e.map(|v| v.file_name().to_string_lossy().into_owned()))
        .collect::<Result<BTreeSet<_>, _>>()
        .map_err(storage)?;
    let mut expected_entries = BTreeSet::from(["business.sqlite3".into(), "manifest.json".into()]);
    if entries.contains("assets") {
        expected_entries.insert("assets".into());
    }
    if entries != expected_entries {
        return Err(err(
            ErrorCode::BackupValidationFailed,
            "backup file set is invalid",
        ));
    }
    backup_files::candidate(&dir)?;
    let manifest = backup_files::read_manifest(&dir.join("manifest.json"))?;
    if manifest.backup_id != summary.backup_id
        || manifest.artifact_digest.as_str() != summary.artifact_digest.as_deref().unwrap_or("")
        || !matches!(
            (manifest.manifest_version, manifest.artifact_format_version),
            (1, 1) | (2, 2)
        )
        || manifest.product_id != PRODUCT_ID
    {
        return Err(err(
            ErrorCode::ArtifactIdentityConflict,
            "backup manifest identity differs",
        ));
    }
    if manifest_digest(&manifest)? != manifest.artifact_digest {
        return Err(err(
            ErrorCode::BackupValidationFailed,
            "backup manifest digest mismatch",
        ));
    }
    if manifest.assets.is_empty() != !entries.contains("assets") {
        return Err(err(
            ErrorCode::BackupValidationFailed,
            "backup asset directory differs from manifest",
        ));
    }
    verify_backup_assets(&dir, &manifest)?;
    Ok(manifest)
}

fn attachment_manifest_rows(connection: &Connection) -> Result<Vec<BackupAssetV2>, WorkbenchError> {
    let exists: i64 = connection
        .query_row(
            "SELECT count(*) FROM sqlite_schema WHERE type='table' AND name='idea_attachments'",
            [],
            |row| row.get(0),
        )
        .map_err(storage)?;
    if exists == 0 {
        return Ok(Vec::new());
    }
    let mut statement = connection
        .prepare("SELECT object_key,byte_length,asset_digest FROM idea_attachments GROUP BY object_key,byte_length,asset_digest ORDER BY object_key")
        .map_err(storage)?;
    let rows = statement
        .query_map([], |row| {
            Ok(BackupAssetV2 {
                object_key: row.get(0)?,
                bytes: row.get::<_, i64>(1)? as u64,
                sha256: row.get(2)?,
            })
        })
        .map_err(storage)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(storage)?;
    let mut assets: BTreeMap<String, BackupAssetV2> = rows
        .into_iter()
        .map(|asset| (asset.object_key.clone(), asset))
        .collect();
    for asset in knowledge_image_assets(connection)? {
        assets
            .entry(asset.object_key.clone())
            .or_insert(BackupAssetV2 {
                object_key: asset.object_key,
                bytes: asset.bytes,
                sha256: asset.digest,
            });
    }
    Ok(assets.into_values().collect())
}

/// Images on knowledge cards are `asset:` links (saved cards and unsaved drafts);
/// their files share the idea image store, so backups must carry them too.
fn knowledge_image_assets(
    connection: &Connection,
) -> Result<Vec<crate::data::idea_attachments::ImageAssetRef>, WorkbenchError> {
    use crate::data::idea_attachments::parse_image_asset_url;
    let mut urls: Vec<String> = Vec::new();
    let mut links = connection
        .prepare("SELECT url FROM knowledge_card_links WHERE url LIKE 'asset:%'")
        .map_err(storage)?;
    for url in links
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(storage)?
    {
        urls.push(url.map_err(storage)?);
    }
    let mut drafts = connection
        .prepare("SELECT payload_canonical,pending_payload_canonical FROM knowledge_drafts")
        .map_err(storage)?;
    let payloads = drafts
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
        })
        .map_err(storage)?;
    for payload in payloads {
        let (current, pending) = payload.map_err(storage)?;
        for text in std::iter::once(current).chain(pending) {
            let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
                continue;
            };
            if let Some(items) = value.get("links").and_then(serde_json::Value::as_array) {
                urls.extend(
                    items
                        .iter()
                        .filter_map(|link| link.get("url").and_then(serde_json::Value::as_str))
                        .map(str::to_owned),
                );
            }
        }
    }
    Ok(urls
        .iter()
        .filter_map(|url| parse_image_asset_url(url))
        .collect())
}

fn validate_asset_descriptor(asset: &BackupAssetV2) -> Result<(), WorkbenchError> {
    let (digest, extension) = asset.object_key.split_once('.').ok_or_else(|| {
        err(
            ErrorCode::BackupValidationFailed,
            "backup asset object key is malformed",
        )
    })?;
    if digest != asset.sha256
        || digest.len() != 64
        || !digest
            .bytes()
            .all(|value| value.is_ascii_digit() || (b'a'..=b'f').contains(&value))
        || !matches!(extension, "png" | "jpg" | "webp")
        || asset.bytes == 0
        || asset.bytes > 15 * 1024 * 1024
    {
        return Err(err(
            ErrorCode::BackupValidationFailed,
            "backup asset descriptor is invalid",
        ));
    }
    Ok(())
}

fn verify_private_asset(path: &Path, asset: &BackupAssetV2) -> Result<(), WorkbenchError> {
    validate_asset_descriptor(asset)?;
    let metadata = fs::symlink_metadata(path).map_err(storage)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if !metadata.is_file() || metadata.file_type().is_symlink() || metadata.nlink() != 1 {
            return Err(err(
                ErrorCode::BackupValidationFailed,
                "backup asset is not a private regular file",
            ));
        }
    }
    if metadata.len() != asset.bytes || file_sha256(path)? != asset.sha256 {
        return Err(err(
            ErrorCode::BackupValidationFailed,
            "backup asset bytes differ from manifest",
        ));
    }
    Ok(())
}

fn copy_idea_assets_into_backup(
    app_root: &Path,
    candidate: &Connection,
    staging: &Path,
) -> Result<Vec<BackupAssetV2>, WorkbenchError> {
    copy_idea_assets_into_backup_with_progress(app_root, candidate, staging, &mut |_| Ok(()))
}

fn copy_idea_assets_into_backup_with_progress(
    app_root: &Path,
    candidate: &Connection,
    staging: &Path,
    progress: &mut impl FnMut(&'static str) -> Result<(), WorkbenchError>,
) -> Result<Vec<BackupAssetV2>, WorkbenchError> {
    let assets = attachment_manifest_rows(candidate)?;
    if assets.is_empty() {
        return Ok(assets);
    }
    let source = app_root.join("data/assets/ideas");
    let target = staging.join("assets/ideas");
    progress("before_asset_directories")?;
    fs::create_dir_all(&target).map_err(storage)?;
    progress("asset_directories")?;
    for asset in &assets {
        let source_path = source.join(&asset.object_key);
        progress("before_asset_source_verify")?;
        verify_private_asset(&source_path, asset)?;
        progress("asset_source_verify")?;
        let target_path = target.join(&asset.object_key);
        let mut input = File::open(&source_path).map_err(storage)?;
        progress("before_asset_create")?;
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target_path)
            .map_err(storage)?;
        progress("asset_created")?;
        progress("before_asset_copy")?;
        std::io::copy(&mut input, &mut output).map_err(storage)?;
        progress("asset_copied")?;
        progress("before_asset_fsync")?;
        output.sync_all().map_err(storage)?;
        progress("asset_fsynced")?;
        progress("before_asset_target_verify")?;
        verify_private_asset(&target_path, asset)?;
        progress("asset_target_verified")?;
    }
    progress("before_asset_directory_fsync")?;
    sync_dir(&target)?;
    progress("asset_directory_fsynced")?;
    progress("before_asset_parent_fsync")?;
    sync_dir(target.parent().unwrap())?;
    progress("asset_parent_fsynced")?;
    Ok(assets)
}

fn verify_backup_assets(
    backup_directory: &Path,
    manifest: &BackupManifestV1,
) -> Result<(), WorkbenchError> {
    if manifest.assets.is_empty() {
        return Ok(());
    }
    let assets_root = backup_directory.join("assets");
    let ideas_root = assets_root.join("ideas");
    for directory in [&assets_root, &ideas_root] {
        let metadata = fs::symlink_metadata(directory).map_err(storage)?;
        if !metadata.is_dir() || metadata.file_type().is_symlink() {
            return Err(err(
                ErrorCode::BackupValidationFailed,
                "backup asset directory identity is unsafe",
            ));
        }
    }
    let root_entries = fs::read_dir(&assets_root)
        .map_err(storage)?
        .map(|entry| entry.map(|value| value.file_name().to_string_lossy().into_owned()))
        .collect::<Result<BTreeSet<_>, _>>()
        .map_err(storage)?;
    if root_entries != BTreeSet::from(["ideas".to_owned()]) {
        return Err(err(
            ErrorCode::BackupValidationFailed,
            "backup asset root contains unexpected entries",
        ));
    }
    let expected = manifest
        .assets
        .iter()
        .map(|asset| asset.object_key.clone())
        .collect::<BTreeSet<_>>();
    if expected.len() != manifest.assets.len() {
        return Err(err(
            ErrorCode::BackupValidationFailed,
            "backup manifest contains duplicate assets",
        ));
    }
    let actual = fs::read_dir(&ideas_root)
        .map_err(storage)?
        .map(|entry| entry.map(|value| value.file_name().to_string_lossy().into_owned()))
        .collect::<Result<BTreeSet<_>, _>>()
        .map_err(storage)?;
    if actual != expected {
        return Err(err(
            ErrorCode::BackupValidationFailed,
            "backup asset file set differs from manifest",
        ));
    }
    for asset in &manifest.assets {
        verify_private_asset(&ideas_root.join(&asset.object_key), asset)?;
    }
    Ok(())
}

fn verify_attachment_rows_match_manifest(
    connection: &Connection,
    manifest: &BackupManifestV1,
) -> Result<(), WorkbenchError> {
    if attachment_manifest_rows(connection)? != manifest.assets {
        return Err(err(
            ErrorCode::BackupValidationFailed,
            "backup database attachment rows differ from manifest",
        ));
    }
    Ok(())
}

#[allow(dead_code)] // retained for the later explicitly authorized full restore coordinator
fn install_backup_assets(
    backup_directory: &Path,
    app_root: &Path,
    manifest: &BackupManifestV1,
) -> Result<(), WorkbenchError> {
    let operation = manifest
        .purpose_operation_id
        .as_deref()
        .ok_or_else(|| storage("restore operation required"))?;
    install_backup_assets_with_progress(
        backup_directory,
        app_root,
        manifest,
        operation,
        &mut |_| Ok(()),
    )
}

fn verify_installed_assets(
    app_root: &Path,
    manifest: &BackupManifestV1,
) -> Result<(), WorkbenchError> {
    for asset in &manifest.assets {
        verify_private_asset(
            &app_root.join("data/assets/ideas").join(&asset.object_key),
            asset,
        )?;
    }
    Ok(())
}

fn install_backup_assets_with_progress(
    backup_directory: &Path,
    app_root: &Path,
    manifest: &BackupManifestV1,
    operation: &str,
    pulse: &mut impl FnMut(&'static str) -> Result<(), WorkbenchError>,
) -> Result<(), WorkbenchError> {
    validate_uuid(operation)?;
    pulse("before_candidate_asset_source_verify")?;
    verify_backup_assets(backup_directory, manifest)?;
    pulse("candidate_asset_source_verified")?;
    if manifest.assets.is_empty() {
        return Ok(());
    }
    let source = backup_directory.join("assets/ideas");
    let data = app_root.join("data");
    let assets_root = data.join("assets");
    let target = assets_root.join("ideas");
    for directory in [&data, &assets_root, &target] {
        pulse("before_candidate_asset_directory")?;
        match fs::symlink_metadata(directory) {
            Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {}
            Ok(_) => {
                return Err(err(
                    ErrorCode::BackupValidationFailed,
                    "live asset directory identity is unsafe",
                ))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir(directory).map_err(storage)?;
                pulse("candidate_asset_directory_created")?;
            }
            Err(error) => return Err(storage(error)),
        }
        // Retry also fsyncs existing directories: the preceding process may
        // have stopped after mkdir but before making its parent durable.
        pulse("before_candidate_asset_parent_fsync")?;
        sync_dir(
            directory
                .parent()
                .ok_or_else(|| storage("asset parent missing"))?,
        )?;
        pulse("candidate_asset_parent_fsynced")?;
    }
    for asset in &manifest.assets {
        let target_path = target.join(&asset.object_key);
        pulse("before_candidate_asset_target")?;
        match fs::symlink_metadata(&target_path) {
            Ok(_) => {
                verify_private_asset(&target_path, asset)?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                candidate::install_asset(
                    &source.join(&asset.object_key),
                    &target_path,
                    operation,
                    asset,
                    pulse,
                )?;
            }
            Err(error) => return Err(storage(error)),
        }
        pulse("before_candidate_asset_fsync")?;
        OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&target_path)
            .and_then(|file| file.sync_all())
            .map_err(storage)?;
        pulse("candidate_asset_fsynced")?;
        sync_dir(&target)?;
        pulse("candidate_asset_directory_fsynced")?;
        verify_private_asset(&target_path, asset)?;
        pulse("candidate_asset_verified")?;
    }
    Ok(())
}

fn verify_business_database(
    path: &Path,
    manifest: &BackupManifestV1,
    live: Option<&Connection>,
    _probe: Option<(&Path, &'static str)>,
) -> Result<(), WorkbenchError> {
    let meta = fs::symlink_metadata(path).map_err(storage)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if !meta.is_file() || meta.file_type().is_symlink() || meta.nlink() != 1 {
            return Err(err(
                ErrorCode::BackupValidationFailed,
                "backup database identity is unsafe",
            ));
        }
    }
    if meta.len() != manifest.database.bytes || file_sha256(path)? != manifest.database.sha256 {
        return Err(err(
            ErrorCode::BackupValidationFailed,
            "backup database bytes differ",
        ));
    }
    let connection = open_read_only(path)?;
    #[cfg(test)]
    if let Some((root, kind)) = _probe {
        super::s1_io_probe::wait(root, kind, 3);
    }
    let application_id: i64 = connection
        .query_row("PRAGMA application_id", [], |r| r.get(0))
        .map_err(storage)?;
    let user_version: i64 = connection
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .map_err(storage)?;
    if application_id != manifest.application_id
        || application_id != APPLICATION_ID
        || user_version != manifest.user_version
    {
        return Err(err(
            ErrorCode::BackupValidationFailed,
            "backup database schema identity differs",
        ));
    }
    let integrity: String = connection
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .map_err(storage)?;
    if integrity != "ok" {
        return Err(err(
            ErrorCode::BackupValidationFailed,
            "backup integrity_check failed",
        ));
    }
    let foreign: i64 = connection
        .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| {
            r.get(0)
        })
        .map_err(storage)?;
    if foreign != 0 {
        return Err(err(
            ErrorCode::BackupValidationFailed,
            "backup foreign_key_check failed",
        ));
    }
    if let Some(live) = live {
        compare_migrations(live, &connection, user_version < SCHEMA_VERSION)?;
    }
    verify_attachment_rows_match_manifest(&connection, manifest)?;
    let facts = snapshot_facts(&connection)?;
    if facts.generation != manifest.source_store_generation
        || facts.commit_seq != manifest.source_commit_seq
        || facts.digest != manifest.business_digest
        || facts.counts != manifest.counts
    {
        return Err(err(
            ErrorCode::BackupValidationFailed,
            "backup business snapshot differs from manifest",
        ));
    }
    Ok(())
}

fn compare_migrations(
    live: &Connection,
    candidate: &Connection,
    allow_legacy_prefix: bool,
) -> Result<(), WorkbenchError> {
    let read = |c: &Connection| -> Result<Vec<(i64, String, String)>, WorkbenchError> {
        let mut s = c
            .prepare("SELECT version,name,checksum FROM schema_migrations ORDER BY version")
            .map_err(storage)?;
        let rows = s
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .map_err(storage)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(storage)?;
        Ok(rows)
    };
    let live_rows = read(live)?;
    let candidate_rows = read(candidate)?;
    let matches = if allow_legacy_prefix {
        live_rows.starts_with(&candidate_rows)
    } else {
        live_rows == candidate_rows
    };
    if !matches {
        return Err(err(
            ErrorCode::MigrationChecksumMismatch,
            "backup migration checksums differ",
        ));
    }
    Ok(())
}

fn manifest_digest(manifest: &BackupManifestV1) -> Result<String, WorkbenchError> {
    let mut value = serde_json::to_value(manifest).map_err(serialization)?;
    if manifest.legacy_empty_assets_omitted {
        if !manifest.assets.is_empty()
            || !matches!(
                (manifest.manifest_version, manifest.artifact_format_version),
                (1, 1) | (2, 2)
            )
        {
            return Err(err(
                ErrorCode::BackupValidationFailed,
                "invalid legacy empty assets representation",
            ));
        }
        value.as_object_mut().unwrap().remove("assets");
    }
    value
        .as_object_mut()
        .ok_or_else(|| err(ErrorCode::InvariantViolation, "manifest is not an object"))?
        .remove("artifactDigest");
    canonical_digest(&value)
}
fn canonical_digest(value: &Value) -> Result<String, WorkbenchError> {
    Ok(hex(serde_json::to_string(&canonicalize(value))
        .map_err(serialization)?
        .as_bytes()))
}
fn canonicalize(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut keys = map.keys().collect::<Vec<_>>();
            keys.sort();
            let mut out = Map::new();
            for key in keys {
                out.insert(key.clone(), canonicalize(&map[key]));
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(canonicalize).collect()),
        _ => value.clone(),
    }
}
fn count_impact(
    before: &BTreeMap<String, i64>,
    after: &BTreeMap<String, i64>,
) -> BTreeMap<String, CountDeltaV1> {
    before
        .keys()
        .chain(after.keys())
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(|key| {
            let b = *before.get(&key).unwrap_or(&0);
            let a = *after.get(&key).unwrap_or(&0);
            (
                key,
                CountDeltaV1 {
                    before: b,
                    after: a,
                    delta: a - b,
                },
            )
        })
        .collect()
}

fn insert_prepared_operation(
    tx: &rusqlite::Transaction<'_>,
    operation_id: &str,
    actor: &str,
    capability: &str,
    target_type: &str,
    target_id: &str,
    precondition: &str,
    payload_digest: &str,
    now: &str,
) -> Result<(), WorkbenchError> {
    tx.execute("INSERT INTO protection_operations(operation_id,actor_id,capability,target_type,target_id,precondition_canonical,payload_digest,outcome,prepared_at) VALUES(?1,?2,?3,?4,?5,?6,?7,'prepared',?8)",params![operation_id,actor,capability,target_type,target_id,precondition,payload_digest,now]).map_err(storage)?;
    Ok(())
}
fn insert_committed_operation<T: Serialize>(
    tx: &rusqlite::Transaction<'_>,
    operation_id: &str,
    actor: &str,
    capability: &str,
    target_type: &str,
    target_id: &str,
    precondition: &str,
    payload_digest: &str,
    result: &T,
    now: &str,
) -> Result<(), WorkbenchError> {
    let encoded = serde_json::to_string(result).map_err(serialization)?;
    tx.execute("INSERT INTO protection_operations(operation_id,actor_id,capability,target_type,target_id,precondition_canonical,payload_digest,outcome,result_canonical,prepared_at,finished_at) VALUES(?1,?2,?3,?4,?5,?6,?7,'committed',?8,?9,?9)",params![operation_id,actor,capability,target_type,target_id,precondition,payload_digest,encoded,now]).map_err(storage)?;
    Ok(())
}
fn settle_prepared_operation<T: Serialize>(
    tx: &rusqlite::Transaction<'_>,
    operation_id: &str,
    result: &T,
    now: &str,
) -> Result<usize, WorkbenchError> {
    tx.execute("UPDATE protection_operations SET outcome='committed',result_canonical=?1,error_code=NULL,finished_at=?2 WHERE operation_id=?3 AND outcome='prepared'",params![serde_json::to_string(result).map_err(serialization)?,now,operation_id]).map_err(storage)
}
fn replay_operation<T: for<'de> Deserialize<'de>>(
    connection: &Connection,
    operation_id: &str,
    actor: &str,
    capability: &str,
    target_type: &str,
    target_id: &str,
    precondition: &str,
    payload_digest: &str,
) -> Result<Option<T>, WorkbenchError> {
    let row:Option<(String,String,String,String,String,String,String,Option<String>,Option<String>)>=connection.query_row("SELECT actor_id,capability,target_type,target_id,precondition_canonical,payload_digest,outcome,result_canonical,error_code FROM protection_operations WHERE operation_id=?1",[operation_id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?,r.get(7)?,r.get(8)?))).optional().map_err(storage)?;
    let Some((a, c, tt, ti, p, d, o, result, error)) = row else {
        return Ok(None);
    };
    if a != actor
        || c != capability
        || tt != target_type
        || ti != target_id
        || p != precondition
        || d != payload_digest
    {
        return Err(err(
            ErrorCode::OperationConflict,
            "protection operation binding differs",
        ));
    }
    match o.as_str() {
        "committed" => Ok(Some(
            serde_json::from_str(result.as_deref().ok_or_else(|| {
                err(
                    ErrorCode::InvariantViolation,
                    "committed protection operation has no result",
                )
            })?)
            .map_err(serialization)?,
        )),
        "explicit_failed" => Err(err(
            ErrorCode::from_str(error.as_deref().unwrap_or("storage_unavailable"))
                .unwrap_or(ErrorCode::StorageUnavailable),
            "protection operation previously failed",
        )),
        _ => Err(err(
            ErrorCode::ResultUnknown,
            "protection operation is still prepared",
        )),
    }
}
fn insert_audit(
    tx: &rusqlite::Transaction<'_>,
    actor: &str,
    capability: &str,
    target_id: &str,
    operation_id: &str,
    old_generation: Option<&str>,
    new_generation: Option<&str>,
    outcome: &str,
    error_code: Option<&str>,
    impact: &Value,
    now: &str,
) -> Result<(), WorkbenchError> {
    let sequence: i64 = tx
        .query_row(
            "SELECT COALESCE(MAX(sequence),0)+1 FROM protection_audit",
            [],
            |r| r.get(0),
        )
        .map_err(storage)?;
    tx.execute("INSERT INTO protection_audit(sequence,actor_id,capability,target_id,operation_id,old_generation,new_generation,outcome,error_code,impact_canonical,created_at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",params![sequence,actor,capability,target_id,operation_id,old_generation,new_generation,outcome,error_code,serde_json::to_string(&canonicalize(impact)).map_err(serialization)?,now]).map_err(storage)?;
    Ok(())
}

fn checkpoint_backup_store_terminal(store: &ProtectionStore) -> Result<(), WorkbenchError> {
    checkpoint(&store.connection, &store.root).map_err(|error| {
        err(
            ErrorCode::ResultUnknown,
            format!("backup terminal checkpoint pending: {}", error.detail),
        )
    })
}

fn checkpoint_backup_terminal(root: &Path) -> Result<(), WorkbenchError> {
    let store =
        ProtectionStore::open(root).map_err(|error| err(ErrorCode::ResultUnknown, error.detail))?;
    checkpoint_backup_store_terminal(&store)
}

fn online_backup_to_completion(backup: &Backup<'_, '_>) -> Result<(), WorkbenchError> {
    online_backup_to_completion_with_probe(backup, &mut |_| Ok(()))
}

fn online_backup_to_completion_with_probe(
    backup: &Backup<'_, '_>,
    probe: &mut impl FnMut(&'static str) -> Result<(), WorkbenchError>,
) -> Result<(), WorkbenchError> {
    let budget = Duration::from_secs(10);
    let mut contended = Duration::ZERO;
    loop {
        let started = std::time::Instant::now();
        match backup.step(64).map_err(storage)? {
            rusqlite::backup::StepResult::Done => return Ok(()),
            // Copying pages is progress, not lock contention. Large snapshots
            // have no arbitrary overall ten-second deadline.
            rusqlite::backup::StepResult::More => {
                probe("backup_more_inflight")?;
            }
            rusqlite::backup::StepResult::Busy | rusqlite::backup::StepResult::Locked => {
                contended = contended.saturating_add(started.elapsed());
                if contended >= budget {
                    return Err(storage("Online Backup contention budget exhausted"));
                }
                let waiting = std::time::Instant::now();
                std::thread::sleep((budget - contended).min(Duration::from_millis(1)));
                contended = contended.saturating_add(waiting.elapsed());
                if contended >= budget {
                    return Err(storage("Online Backup contention budget exhausted"));
                }
            }
            _ => return Err(storage("Online Backup returned an unsupported step result")),
        }
    }
}

fn bound_candidate_manifest(
    store: &ProtectionStore,
    summary: &BackupSummaryV1,
    directory: &Path,
    expected_generation: &str,
    purpose: Option<&str>,
) -> Result<Option<BackupManifestV1>, WorkbenchError> {
    backup_files::candidate(directory)?;
    if !backup_files::exists(&directory.join("manifest.json"))? {
        return Ok(None);
    }
    let manifest = backup_files::read_manifest(&directory.join("manifest.json"))?;
    let offset: i32 = store
        .connection
        .query_row(
            "SELECT local_utc_offset_minutes FROM backup_artifacts WHERE backup_id=?1",
            [&summary.backup_id],
            |r| r.get(0),
        )
        .map_err(storage)?;
    if manifest.backup_id != summary.backup_id
        || manifest.kind != summary.kind
        || manifest.catalog_sequence != summary.catalog_sequence
        || manifest.created_at != summary.created_at
        || manifest.local_date != summary.local_date
        || manifest.local_iso_week != summary.local_iso_week
        || manifest.local_utc_offset_minutes != offset
        || manifest.app_version != summary.app_version
        || manifest.product_id != PRODUCT_ID
        || manifest.source_store_generation != expected_generation
        || manifest.purpose_operation_id.as_deref() != purpose
        || !matches!(
            (manifest.manifest_version, manifest.artifact_format_version),
            (1, 1) | (2, 2)
        )
        || manifest_digest(&manifest)? != manifest.artifact_digest
        || summary
            .artifact_digest
            .as_deref()
            .is_some_and(|digest| digest != manifest.artifact_digest)
    {
        return Err(err(
            ErrorCode::ResultUnknown,
            "candidate manifest differs from durable binding",
        ));
    }
    Ok(Some(manifest))
}

fn candidate_manifest(
    store: &ProtectionStore,
    summary: &BackupSummaryV1,
    directory: &Path,
    expected_generation: &str,
    purpose: Option<&str>,
) -> Result<BackupManifestV1, WorkbenchError> {
    if let Some(manifest) =
        bound_candidate_manifest(store, summary, directory, expected_generation, purpose)?
    {
        return Ok(manifest);
    }
    let candidate = directory.join("business.sqlite3");
    backup_files::private_file(&candidate)?;
    let snapshot = open_read_only(&candidate)?;
    let facts = snapshot_facts(&snapshot)?;
    if facts.generation != expected_generation {
        return Err(err(
            ErrorCode::ResultUnknown,
            "candidate generation is not its original binding",
        ));
    }
    let assets = attachment_manifest_rows(&snapshot)?;
    snapshot.close().map_err(|(_, e)| storage(e))?;
    let offset = store
        .connection
        .query_row(
            "SELECT local_utc_offset_minutes FROM backup_artifacts WHERE backup_id=?1",
            [&summary.backup_id],
            |r| r.get(0),
        )
        .map_err(storage)?;
    let mut manifest = BackupManifestV1 {
        manifest_version: MANIFEST_VERSION,
        artifact_format_version: ARTIFACT_FORMAT_VERSION,
        backup_id: summary.backup_id.clone(),
        kind: summary.kind,
        catalog_sequence: summary.catalog_sequence,
        created_at: summary.created_at.clone(),
        local_date: summary.local_date.clone(),
        local_iso_week: summary.local_iso_week.clone(),
        local_utc_offset_minutes: offset,
        product_id: PRODUCT_ID.into(),
        app_version: summary.app_version.clone(),
        application_id: APPLICATION_ID,
        user_version: SCHEMA_VERSION,
        source_store_generation: facts.generation,
        source_commit_seq: facts.commit_seq,
        database: BackupDatabaseV1 {
            name: "business.sqlite3".into(),
            bytes: fs::metadata(&candidate).map_err(storage)?.len(),
            sha256: file_sha256(&candidate)?,
        },
        assets,
        legacy_empty_assets_omitted: false,
        business_digest: facts.digest,
        counts: facts.counts,
        exclusions: EXCLUSIONS.iter().map(|s| (*s).to_owned()).collect(),
        purpose_operation_id: purpose.map(str::to_owned),
        artifact_digest: String::new(),
    };
    manifest.artifact_digest = manifest_digest(&manifest)?;
    if summary
        .artifact_digest
        .as_deref()
        .is_some_and(|digest| digest != manifest.artifact_digest)
    {
        return Err(err(
            ErrorCode::ResultUnknown,
            "reconstructed candidate digest differs from catalog",
        ));
    }
    verify_backup_assets(directory, &manifest)?;
    backup_files::finish_manifest(
        directory,
        &serde_json::to_vec(&manifest).map_err(serialization)?,
    )?;
    Ok(manifest)
}

fn persist_verified_staging(
    store: &ProtectionStore,
    backup_id: &str,
    manifest: &BackupManifestV1,
) -> Result<(), WorkbenchError> {
    store.connection.execute("UPDATE backup_artifacts SET validation_status='verified',manifest_digest=?1,artifact_digest=?1,database_digest=?2,database_bytes=?3,source_application_id=?4,source_user_version=?5,source_store_generation=?6,source_commit_seq=?7,verified_at=COALESCE(verified_at,?8) WHERE backup_id=?9 AND storage_state='staging'",params![manifest.artifact_digest,manifest.database.sha256,manifest.database.bytes as i64,manifest.application_id,manifest.user_version,manifest.source_store_generation,manifest.source_commit_seq,timestamp()?,backup_id]).map_err(storage)?;
    checkpoint(&store.connection, &store.root)
}

#[cfg(test)]
fn backup_test_point(
    root: &Path,
    operation: &str,
    point: &'static str,
) -> Result<(), WorkbenchError> {
    let Ok(expected_root) = std::env::var("JISI_BACKUP_UNIT_ROOT") else {
        return Ok(());
    };
    if fs::canonicalize(root).ok() != fs::canonicalize(expected_root).ok()
        || std::env::var("JISI_BACKUP_UNIT_OPERATION").ok().as_deref() != Some(operation)
    {
        return Ok(());
    }
    if std::env::var("JISI_BACKUP_UNIT_EXIT_POINT").ok().as_deref() == Some(point) {
        write_synced(&root.join(format!("{point}.reached")), point.as_bytes())?;
        std::process::exit(71);
    }
    if std::env::var("JISI_BACKUP_UNIT_PAUSE_POINT")
        .ok()
        .as_deref()
        == Some(point)
    {
        write_synced(&root.join(format!("{point}.reached")), point.as_bytes())?;
        let started = std::time::Instant::now();
        while !root
            .join(format!("{point}.resume"))
            .try_exists()
            .map_err(storage)?
        {
            if started.elapsed() > Duration::from_secs(20) {
                return Err(storage("isolated backup barrier timed out"));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        if std::env::var("JISI_BACKUP_UNIT_EXIT_AFTER_PAUSE")
            .ok()
            .as_deref()
            == Some(point)
        {
            std::process::exit(71);
        }
    }
    if std::env::var("JISI_BACKUP_UNIT_ERROR_POINT")
        .ok()
        .as_deref()
        == Some(point)
    {
        return Err(err(
            ErrorCode::BackupValidationFailed,
            "isolated backup validation error injection",
        ));
    }
    Ok(())
}
#[cfg(not(test))]
fn backup_test_point(_: &Path, _: &str, _: &'static str) -> Result<(), WorkbenchError> {
    Ok(())
}

fn mark_backup_failed(
    store: &mut ProtectionStore,
    operation_id: &str,
    backup_id: &str,
    staging: &Path,
    code: &str,
) -> Result<(), WorkbenchError> {
    let summary = query_summary(&store.connection, backup_id)?
        .ok_or_else(|| err(ErrorCode::ResultUnknown, "failed candidate catalog missing"))?;
    let (actor,capability,target,precondition,outcome):(String,String,String,String,String)=store.connection.query_row("SELECT actor_id,capability,target_id,precondition_canonical,outcome FROM protection_operations WHERE operation_id=?1",[operation_id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).map_err(storage)?;
    if capability != "CreateBackupV1"
        || target != backup_id
        || !precondition.starts_with("store_generation=")
    {
        return Err(err(
            ErrorCode::ResultUnknown,
            "failed candidate operation differs",
        ));
    }
    if outcome == "explicit_failed" {
        return Ok(());
    }
    if outcome != "prepared" {
        return Err(err(
            ErrorCode::ResultUnknown,
            "failed candidate operation is not prepared",
        ));
    }
    let generation = precondition.strip_prefix("store_generation=").unwrap();
    let now = timestamp()?;
    let staging_path = store
        .root
        .join(".staging")
        .join(format!("{operation_id}-{backup_id}"));
    let final_path = store.root.join("backups").join(backup_id);
    let quarantine = store.root.join(".quarantine").join(backup_id);
    if staging != staging_path && staging != final_path {
        return Err(err(
            ErrorCode::ResultUnknown,
            "failure source basename differs",
        ));
    }
    let existing = [&staging_path, &final_path, &quarantine]
        .into_iter()
        .filter_map(|path| match backup_files::exists(path) {
            Ok(true) => Some(Ok(path)),
            Ok(false) => None,
            Err(e) => Some(Err(e)),
        })
        .collect::<Result<Vec<_>, _>>()?;
    if existing.len() > 1 {
        return Err(err(
            ErrorCode::ResultUnknown,
            "failed candidate has multiple roots",
        ));
    }
    for path in &existing {
        bound_candidate_manifest(store, &summary, path, generation, None)?;
    }
    let diagnostic = if existing.is_empty() && summary.storage_state == "quarantine_prepared" {
        "storage_unavailable"
    } else {
        code
    };
    #[cfg(test)]
    if summary.kind == BackupKindV1::Automatic {
        if let Some(barrier) = AUTOMATIC_FAILURE_SETTLEMENT_BARRIER
            .get_or_init(|| std::sync::Mutex::new(None))
            .lock()
            .ok()
            .and_then(|value| value.clone())
            .filter(|barrier| barrier.operation_id == operation_id)
        {
            barrier.observed.wait();
            barrier.resume.wait();
        }
    }
    let tx = store
        .connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(storage)?;
    let current: String = tx
        .query_row(
            "SELECT outcome FROM protection_operations WHERE operation_id=?1",
            [operation_id],
            |r| r.get(0),
        )
        .map_err(storage)?;
    if current != "prepared" {
        tx.rollback().map_err(storage)?;
        return Ok(());
    }
    tx.execute("UPDATE backup_artifacts SET validation_status='invalid',storage_state='quarantine_prepared',diagnostic_code=?1 WHERE backup_id=?2",params![diagnostic,backup_id]).map_err(storage)?;
    tx.commit().map_err(storage)?;
    backup_test_point(
        store.root.parent().unwrap(),
        operation_id,
        "quarantine_prepared_committed",
    )?;
    checkpoint(&store.connection, &store.root)?;
    backup_test_point(
        store.root.parent().unwrap(),
        operation_id,
        "quarantine_prepared_checkpoint",
    )?;
    if let Some(path) = existing
        .first()
        .filter(|path| **path != quarantine.as_path())
    {
        fs::rename(path, &quarantine).map_err(|e| {
            err(
                ErrorCode::ResultUnknown,
                format!("quarantine rename uncertain: {e}"),
            )
        })?;
        backup_test_point(
            store.root.parent().unwrap(),
            operation_id,
            "quarantine_renamed",
        )?;
    }
    sync_dir(&store.root.join(".staging"))?;
    backup_test_point(
        store.root.parent().unwrap(),
        operation_id,
        "quarantine_staging_fsynced",
    )?;
    sync_dir(&store.root.join("backups"))?;
    backup_test_point(
        store.root.parent().unwrap(),
        operation_id,
        "quarantine_backups_fsynced",
    )?;
    sync_dir(&store.root.join(".quarantine"))?;
    backup_test_point(
        store.root.parent().unwrap(),
        operation_id,
        "quarantine_roots_fsynced",
    )?;
    let tx = store
        .connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(storage)?;
    tx.execute("UPDATE backup_artifacts SET validation_status='invalid',storage_state='quarantined',diagnostic_code=?1 WHERE backup_id=?2",params![diagnostic,backup_id]).map_err(storage)?;
    if tx.execute("UPDATE protection_operations SET outcome='explicit_failed',error_code=?1,finished_at=?2 WHERE operation_id=?3 AND outcome='prepared'",params![diagnostic,now,operation_id]).map_err(storage)? == 0 { tx.rollback().map_err(storage)?; return Ok(()); }
    insert_audit(
        &tx,
        &actor,
        "CreateBackupV1",
        backup_id,
        operation_id,
        Some(generation),
        Some(generation),
        "explicit_failed",
        Some(diagnostic),
        &json!({"kind":summary.kind,"evidenceMissing":existing.is_empty()}),
        &now,
    )?;
    tx.execute(
        "UPDATE protection_metadata SET catalog_version=catalog_version+1,updated_at=?1 WHERE id=1",
        [&now],
    )
    .map_err(storage)?;
    tx.commit().map_err(storage)?;
    backup_test_point(
        store.root.parent().unwrap(),
        operation_id,
        "quarantine_terminal_committed",
    )?;
    checkpoint(&store.connection, &store.root)?;
    backup_test_point(
        store.root.parent().unwrap(),
        operation_id,
        "quarantine_terminal",
    )
}
#[allow(dead_code)] // retained for the later explicitly authorized full restore coordinator
fn settle_restore_failure(
    root: &Path,
    request: &RestoreBackupV1Request,
    code: &str,
) -> Result<(), WorkbenchError> {
    let mut store = ProtectionStore::open(root)?;
    let now = timestamp()?;
    let tx = store
        .connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(storage)?;
    tx.execute(
        "UPDATE restore_attempts SET state='rolled_back',updated_at=?1 WHERE operation_id=?2",
        params![now, request.operation_id],
    )
    .map_err(storage)?;
    tx.execute("UPDATE protection_operations SET outcome='explicit_failed',error_code=?1,finished_at=?2 WHERE operation_id=?3",params![code,now,request.operation_id]).map_err(storage)?;
    tx.commit().map_err(storage)?;
    checkpoint(&store.connection, &store.root)
}

fn prune_automatic(store: &ProtectionStore) -> Result<Vec<String>, WorkbenchError> {
    let _owner = backup_files::owner(&store.root)?;
    let old = prepared_prune_ids(&store.connection)?;
    let mut pending = Vec::new();
    for id in old {
        if prune_one(store, &id).is_err() {
            pending.push(id);
        }
    }
    if !pending.is_empty() {
        return Ok(pending);
    }
    let tx =
        rusqlite::Transaction::new_unchecked(&store.connection, TransactionBehavior::Immediate)
            .map_err(storage)?;
    let mut statement=tx.prepare("SELECT a.backup_id,a.catalog_seq,a.local_iso_week FROM backup_artifacts a WHERE a.kind='automatic' AND a.validation_status='verified' AND a.storage_state='available' ORDER BY a.catalog_seq DESC,a.backup_id ASC").map_err(storage)?;
    let rows = statement
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
            ))
        })
        .map_err(storage)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(storage)?;
    drop(statement);
    let mut keep = BTreeSet::new();
    for (id, _, _) in rows.iter().take(7) {
        keep.insert(id.clone());
    }
    let current = local_clock()?.iso_week;
    let preceding = previous_iso_weeks(&current, 4)?;
    for week in preceding {
        if let Some((id, _, _)) = rows
            .iter()
            .find(|(id, _, w)| w == &week && !keep.contains(id))
        {
            keep.insert(id.clone());
        }
    }
    let candidates = rows
        .into_iter()
        .rev()
        .filter(|(id, _, _)| !keep.contains(id))
        .map(|(id, _, _)| id)
        .collect::<Vec<_>>();
    let candidates = candidates
        .into_iter()
        .map(|id| Ok((backup_has_active_restore(&tx, &id)?, id)))
        .collect::<Result<Vec<_>, WorkbenchError>>()?
        .into_iter()
        .filter_map(|(protected, id)| (!protected).then_some(id))
        .collect::<Vec<_>>();
    for id in &candidates {
        tx.execute("UPDATE backup_artifacts SET storage_state='prune_prepared' WHERE backup_id=?1 AND storage_state='available'",[id]).map_err(storage)?;
    }
    if !candidates.is_empty() {
        tx.execute("UPDATE protection_metadata SET catalog_version=catalog_version+1,updated_at=?1 WHERE id=1",[timestamp()?]).map_err(storage)?;
    }
    tx.commit().map_err(storage)?;
    for id in &candidates {
        backup_test_point(store.root.parent().unwrap(), id, "prune_prepared_committed")?;
    }
    checkpoint(&store.connection, &store.root)?;
    for id in candidates {
        if prune_one(store, &id).is_err() {
            pending.push(id);
        }
    }
    Ok(pending)
}

fn prepared_prune_ids(connection: &Connection) -> Result<Vec<String>, WorkbenchError> {
    let mut statement=connection.prepare("SELECT backup_id FROM backup_artifacts WHERE storage_state='prune_prepared' ORDER BY catalog_seq ASC,backup_id ASC").map_err(storage)?;
    let rows = statement
        .query_map([], |r| r.get(0))
        .map_err(storage)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(storage)?;
    Ok(rows)
}

fn retention_warning(store: &ProtectionStore, created_id: &str) -> Vec<String> {
    match prune_automatic(store) {
        Ok(pending) => pending,
        Err(_error) => match prepared_prune_ids(&store.connection) {
            Ok(ids) if !ids.is_empty() => ids,
            // Association with this saved backup, not a new durable prune plan
            // or a count of objects promised to be deleted.
            _ => vec![created_id.to_owned()],
        },
    }
}

fn backup_has_active_restore(connection: &Connection, id: &str) -> Result<bool, WorkbenchError> {
    connection.query_row("SELECT EXISTS(SELECT 1 FROM restore_attempts r JOIN protection_operations o ON o.operation_id=r.operation_id WHERE o.outcome='prepared' AND (r.backup_id=?1 OR r.safety_backup_id=?1))",[id],|r|r.get(0)).map_err(storage)
}

fn deletion_manifest(
    store: &ProtectionStore,
    summary: &BackupSummaryV1,
    directory: &Path,
    full: bool,
) -> Result<Option<BackupManifestV1>, WorkbenchError> {
    let generation = summary.source_store_generation.as_deref().ok_or_else(|| {
        err(
            ErrorCode::ResultUnknown,
            "deletion catalog lacks original generation",
        )
    })?;
    let purpose: Option<String> = store
        .connection
        .query_row(
            "SELECT purpose_operation_id FROM backup_artifacts WHERE backup_id=?1",
            [&summary.backup_id],
            |r| r.get(0),
        )
        .map_err(storage)?;
    let manifest =
        bound_candidate_manifest(store, summary, directory, generation, purpose.as_deref())?;
    if full {
        let manifest = manifest
            .as_ref()
            .ok_or_else(|| err(ErrorCode::ResultUnknown, "source artifact manifest missing"))?;
        verify_backup_assets(directory, manifest)
            .map_err(|e| err(ErrorCode::ResultUnknown, e.detail))?;
        verify_business_database(&directory.join("business.sqlite3"), manifest, None, None)
            .map_err(|e| err(ErrorCode::ResultUnknown, e.detail))?;
    }
    Ok(manifest)
}

fn prune_one(store: &ProtectionStore, id: &str) -> Result<(), WorkbenchError> {
    let summary = query_summary(&store.connection, id)?
        .ok_or_else(|| err(ErrorCode::ResultUnknown, "prune catalog missing"))?;
    if summary.kind != BackupKindV1::Automatic
        || summary.validation_status != "verified"
        || summary.storage_state != "prune_prepared"
        || backup_has_active_restore(&store.connection, id)?
    {
        return Err(err(
            ErrorCode::ResultUnknown,
            "prune binding or reference changed",
        ));
    }
    let source = store.root.join("backups").join(id);
    let pruning = store.root.join(".pruning").join(id);
    let (s, p) = (
        backup_files::exists(&source)?,
        backup_files::exists(&pruning)?,
    );
    if s && p {
        return Err(err(ErrorCode::ResultUnknown, "prune has multiple roots"));
    }
    backup_test_point(
        store.root.parent().unwrap(),
        id,
        "prune_prepared_checkpoint",
    )?;
    if s {
        deletion_manifest(store, &summary, &source, true)?;
        fs::rename(&source, &pruning).map_err(|e| {
            err(
                ErrorCode::ResultUnknown,
                format!("prune rename uncertain: {e}"),
            )
        })?;
        backup_test_point(store.root.parent().unwrap(), id, "prune_renamed")?;
    }
    sync_dir(&store.root.join("backups"))?;
    backup_test_point(
        store.root.parent().unwrap(),
        id,
        "prune_source_root_fsynced",
    )?;
    sync_dir(&store.root.join(".pruning"))?;
    backup_test_point(
        store.root.parent().unwrap(),
        id,
        "prune_target_root_fsynced",
    )?;
    if s || p {
        let manifest = deletion_manifest(store, &summary, &pruning, false)?;
        backup_files::remove_bound_with_probe(&pruning, manifest.as_ref(), &mut |point| {
            backup_test_point(store.root.parent().unwrap(), id, point)
        })?;
    }
    sync_dir(&store.root.join(".pruning"))?;
    let tx =
        rusqlite::Transaction::new_unchecked(&store.connection, TransactionBehavior::Immediate)
            .map_err(storage)?;
    if tx.execute("UPDATE backup_artifacts SET storage_state='pruned' WHERE backup_id=?1 AND storage_state='prune_prepared'",[id]).map_err(storage)?!=1 {return Err(err(ErrorCode::ResultUnknown,"prune terminal state changed"));}
    tx.execute(
        "UPDATE protection_metadata SET catalog_version=catalog_version+1,updated_at=?1 WHERE id=1",
        [timestamp()?],
    )
    .map_err(storage)?;
    tx.commit().map_err(storage)?;
    backup_test_point(store.root.parent().unwrap(), id, "prune_terminal_committed")?;
    checkpoint(&store.connection, &store.root)?;
    backup_test_point(store.root.parent().unwrap(), id, "prune_terminal")
}

fn previous_iso_weeks(current: &str, count: usize) -> Result<Vec<String>, WorkbenchError> {
    let (year, week) = current
        .split_once("-W")
        .ok_or_else(|| err(ErrorCode::InvariantViolation, "ISO week is invalid"))?;
    let mut y: i32 = year.parse().map_err(serialization)?;
    let mut w: i32 = week.parse().map_err(serialization)?;
    let mut out = vec![];
    for _ in 0..count {
        w -= 1;
        if w < 1 {
            y -= 1;
            w = weeks_in_year(y) as i32;
        }
        out.push(format!("{y:04}-W{w:02}"));
    }
    Ok(out)
}
fn weeks_in_year(year: i32) -> u8 {
    use time::{Date, Month, Weekday};
    let jan1 = Date::from_calendar_date(year, Month::January, 1)
        .expect("valid date")
        .weekday();
    if jan1 == Weekday::Thursday
        || (jan1 == Weekday::Wednesday
            && Date::from_calendar_date(year, Month::February, 29).is_ok())
    {
        53
    } else {
        52
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LocalClock {
    date: String,
    iso_week: String,
    offset_minutes: i32,
}
fn local_clock() -> Result<LocalClock, WorkbenchError> {
    #[cfg(unix)]
    unsafe {
        let mut now: libc::time_t = 0;
        libc::time(&mut now);
        let mut local: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&now, &mut local).is_null() {
            return Err(err(
                ErrorCode::StorageUnavailable,
                "local clock unavailable",
            ));
        }
        use time::{Date, Month};
        let year = local.tm_year + 1900;
        let month = Month::try_from((local.tm_mon + 1) as u8).map_err(serialization)?;
        let date =
            Date::from_calendar_date(year, month, local.tm_mday as u8).map_err(serialization)?;
        let (iso_year, iso_week, _) = date.to_iso_week_date();
        return Ok(LocalClock {
            date: format!("{year:04}-{:02}-{:02}", local.tm_mon + 1, local.tm_mday),
            iso_week: format!("{iso_year:04}-W{iso_week:02}"),
            offset_minutes: (local.tm_gmtoff / 60) as i32,
        });
    }
    #[allow(unreachable_code)]
    Err(err(
        ErrorCode::StorageUnavailable,
        "local clock unavailable",
    ))
}

fn timestamp() -> Result<String, WorkbenchError> {
    OffsetDateTime::now_utc()
        .format(format_description!(
            "[year]-[month]-[day]T[hour]:[minute]:[second].[subsecond digits:6]Z"
        ))
        .map_err(serialization)
}
fn open_read_only(path: &Path) -> Result<Connection, WorkbenchError> {
    Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(storage)
}
fn file_sha256(path: &Path) -> Result<String, WorkbenchError> {
    let mut file = File::open(path).map_err(storage)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 128 * 1024];
    loop {
        let n = file.read(&mut buffer).map_err(storage)?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}
fn write_synced(path: &Path, bytes: &[u8]) -> Result<(), WorkbenchError> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(storage)?;
    file.write_all(bytes).map_err(storage)?;
    file.flush().map_err(storage)?;
    file.sync_all().map_err(storage)
}
fn sync_dir(path: &Path) -> Result<(), WorkbenchError> {
    File::open(path).and_then(|f| f.sync_all()).map_err(storage)
}
fn sync_protection_main(connection: &Connection) -> Result<(), WorkbenchError> {
    // SAFETY: the live, borrowed Connection owns this sqlite3 handle and its
    // VFS file. Existing callers use it serially (Connection is not Sync).
    // Hold SQLite's recursive db mutex for the complete pointer/method call;
    // NOMUTEX connections expose a null mutex, whose enter/leave are no-ops.
    // No pointer escapes, no thread transfer, no close, and no raw-FD fallback.
    unsafe {
        let handle = connection.handle();
        if handle.is_null() {
            return Err(storage("protection SQLite handle unavailable"));
        }
        let mutex = rusqlite::ffi::sqlite3_db_mutex(handle);
        rusqlite::ffi::sqlite3_mutex_enter(mutex);
        let result = (|| {
            let mut file: *mut rusqlite::ffi::sqlite3_file = std::ptr::null_mut();
            let rc = rusqlite::ffi::sqlite3_file_control(
                handle,
                b"main\0".as_ptr().cast(),
                rusqlite::ffi::SQLITE_FCNTL_FILE_POINTER,
                (&mut file as *mut *mut rusqlite::ffi::sqlite3_file).cast(),
            );
            if rc != rusqlite::ffi::SQLITE_OK {
                return Err(storage(format!(
                    "protection main file control failed: SQLite rc={rc}"
                )));
            }
            if file.is_null() {
                return Err(storage("protection main VFS file unavailable"));
            }
            let methods = (*file).pMethods;
            if methods.is_null() || (*methods).iVersion < 1 {
                return Err(storage("protection main VFS methods unavailable"));
            }
            let sync = (*methods)
                .xSync
                .ok_or_else(|| storage("protection main VFS sync unavailable"))?;
            let rc = sync(file, rusqlite::ffi::SQLITE_SYNC_FULL);
            if rc != rusqlite::ffi::SQLITE_OK {
                return Err(storage(format!(
                    "protection main VFS sync failed: SQLite rc={rc}"
                )));
            }
            Ok(())
        })();
        rusqlite::ffi::sqlite3_mutex_leave(mutex);
        result
    }
}

fn checkpoint(connection: &Connection, root: &Path) -> Result<(), WorkbenchError> {
    #[cfg(test)]
    let started = std::time::Instant::now();
    #[cfg(test)]
    phase1_diagnostic_record(json!({"stage":"checkpoint_begin"}));
    let result: rusqlite::Result<(i64, i64, i64)> =
        connection.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        });
    #[cfg(test)]
    phase1_diagnostic_record(match &result {
        Ok((busy, log, done)) => {
            json!({"stage":"checkpoint_return","elapsed_ms":started.elapsed().as_millis(),"busy":busy,"log":log,"done":done})
        }
        Err(rusqlite::Error::SqliteFailure(e, _)) => {
            json!({"stage":"checkpoint_error","elapsed_ms":started.elapsed().as_millis(),"sqlite_primary":e.extended_code & 255,"sqlite_extended":e.extended_code})
        }
        Err(_) => {
            json!({"stage":"checkpoint_error","elapsed_ms":started.elapsed().as_millis(),"sqlite_error_kind":"non_sqlite_failure"})
        }
    });
    let (busy, log, checkpointed) = result.map_err(storage)?;
    if busy != 0 || (log >= 0 && checkpointed < log) {
        return Err(storage("protection checkpoint did not durably finish"));
    }
    sync_protection_main(connection)?;
    sync_dir(root)
}

#[cfg(test)]
thread_local! {
    static PHASE1_DIAGNOSTIC: std::cell::RefCell<Option<(PathBuf,std::time::Instant,std::collections::VecDeque<Value>)>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn phase1_diagnostic_record(mut event: Value) {
    PHASE1_DIAGNOSTIC.with(|slot| {
        if let Some((root, started, events)) = slot.borrow_mut().as_mut() {
            event["elapsed_ns"] = started.elapsed().as_nanos().to_string().into();
            event["pid"] = std::process::id().into();
            if events.len() == 128 {
                events.pop_front();
            }
            events.push_back(event);
            if let Ok(bytes) = serde_json::to_vec_pretty(events) {
                let _ = fs::write(
                    root.join(format!("phase1-{}-events.json", std::process::id())),
                    bytes,
                );
            }
        }
    });
}
fn validate_schema(value: i64) -> Result<(), WorkbenchError> {
    if value != 1 {
        Err(err(
            ErrorCode::ProtocolUpgradeRequired,
            "protection schemaVersion must be 1",
        ))
    } else {
        Ok(())
    }
}
fn validate_uuid(value: &str) -> Result<(), WorkbenchError> {
    let parsed = Uuid::parse_str(value).map_err(|_| {
        err(
            ErrorCode::ValidationFailed,
            "identifier must be canonical UUID v4",
        )
    })?;
    if parsed.get_version() != Some(Version::Random) || parsed.hyphenated().to_string() != value {
        return Err(err(
            ErrorCode::ValidationFailed,
            "identifier must be canonical UUID v4",
        ));
    }
    Ok(())
}
fn validate_digest(value: &str) -> Result<(), WorkbenchError> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        Err(err(
            ErrorCode::ValidationFailed,
            "digest must be lowercase SHA-256",
        ))
    } else {
        Ok(())
    }
}
fn encode_cursor(cursor: &BackupCursorV1) -> Result<String, WorkbenchError> {
    Ok(URL_SAFE_NO_PAD.encode(serde_json::to_vec(cursor).map_err(serialization)?))
}
fn decode_cursor(value: &str) -> Result<BackupCursorV1, WorkbenchError> {
    serde_json::from_slice(
        &URL_SAFE_NO_PAD
            .decode(value)
            .map_err(|_| err(ErrorCode::ValidationFailed, "backup cursor is invalid"))?,
    )
    .map_err(serialization)
}
fn hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn err(code: ErrorCode, detail: impl Into<String>) -> WorkbenchError {
    WorkbenchError::new(code, detail)
}
fn storage(error: impl std::fmt::Display) -> WorkbenchError {
    err(ErrorCode::StorageUnavailable, error.to_string())
}
fn serialization(error: impl std::fmt::Display) -> WorkbenchError {
    err(ErrorCode::ValidationFailed, error.to_string())
}

#[cfg(test)]
mod tests;
