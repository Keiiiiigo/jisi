//! No-switch failure evidence and pure publication. No live rename or cleanup.
use super::*;
use std::os::unix::fs::MetadataExt;

const PREFIX: &str = ".maintenance-release-";
const LIMIT: u64 = 262144;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Marker {
    version: u32,
    pub operation_id: String,
    payload_digest: String,
    request_binding: Value,
    pub error_code: String,
    state: String,
    actor: String,
    stage: String,
    pub result: RestoreBackupV1Result,
    old_facts: Value,
    live_identity: Value,
    derived: Value,
}

fn unknown() -> WorkbenchError {
    err(
        ErrorCode::ResultUnknown,
        "pre-switch evidence requires arbitration",
    )
}
fn path(root: &Path, op: &str) -> PathBuf {
    root.join("protection").join(format!("{PREFIX}{op}.json"))
}
fn file(path: &Path) -> Result<File, WorkbenchError> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| unknown())?;
    let metadata = file.metadata().map_err(|_| unknown())?;
    if !metadata.is_file() || metadata.nlink() != 1 || metadata.uid() != unsafe { libc::geteuid() }
    {
        return Err(unknown());
    }
    Ok(file)
}
pub(super) fn is_v2(path: &Path) -> Result<bool, WorkbenchError> {
    let file = file(path)?;
    if file.metadata().map_err(storage)?.len() > LIMIT {
        return Err(unknown());
    }
    let value: Value = serde_json::from_reader(file.take(LIMIT + 1)).map_err(|_| unknown())?;
    Ok(value["version"] == 2)
}
pub(super) fn read(root: &Path, op: &str) -> Result<Marker, WorkbenchError> {
    validate_uuid(op).map_err(|_| unknown())?;
    let file = file(&path(root, op))?;
    if file.metadata().map_err(storage)?.len() > LIMIT {
        return Err(unknown());
    }
    let marker: Marker = serde_json::from_reader(file.take(LIMIT + 1)).map_err(|_| unknown())?;
    if marker.version != 2
        || marker.operation_id != op
        || !matches!(marker.state.as_str(), "pending" | "released")
        || !matches!(
            marker.stage.as_str(),
            "writes_drained" | "safety_verified" | "candidate_verified"
        )
        || !matches!(
            marker.error_code.as_str(),
            "safety_backup_required" | "candidate_stage_failed" | "storage_unavailable"
        )
        || marker.result.operation_id != op
        || marker.result.outcome != "explicit_failed"
        || marker.result.state != "rolled_back"
        || marker.result.new_store_generation.is_some()
        || marker.result.replayed
        || marker.actor.is_empty()
        || marker.old_facts["generation"] != marker.result.old_store_generation
    {
        return Err(unknown());
    }
    validate_digest(&marker.payload_digest).map_err(|_| unknown())?;
    Ok(marker)
}

fn absent(path: &Path) -> Result<(), WorkbenchError> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        _ => Err(unknown()),
    }
}
fn no_journal(root: &Path, op: &str) -> Result<(), WorkbenchError> {
    for entry in fs::read_dir(root.join("data")).map_err(storage)? {
        let entry = entry.map_err(storage)?;
        let name = entry.file_name();
        let name = name.to_str().ok_or_else(unknown)?;
        if name.starts_with(&format!(".restore-{op}"))
            && (name.contains("journal") || name.contains("rollback"))
        {
            return Err(unknown());
        }
        if let Some(other) = name.strip_prefix(".restore-release-") {
            let other = other.strip_suffix(".json").ok_or_else(unknown)?;
            let store = ProtectionStore::open_existing_read_only(root)?.ok_or_else(unknown)?;
            if other == op || !release::released(root, &store.connection, other)? {
                return Err(unknown());
            }
        }
    }
    for entry in fs::read_dir(root.join("protection")).map_err(storage)? {
        let name = entry.map_err(storage)?.file_name();
        let name = name.to_str().ok_or_else(unknown)?;
        if let Some(other) = name.strip_prefix(".restore-release-") {
            let other = other.strip_suffix(".json").ok_or_else(unknown)?;
            let store = ProtectionStore::open_existing_read_only(root)?.ok_or_else(unknown)?;
            if other == op || !release::released(root, &store.connection, other)? {
                return Err(unknown());
            }
        }
        if let Some(other) = name.strip_prefix(PREFIX) {
            if name != format!("{PREFIX}{op}.json") && name != format!("{PREFIX}{op}.next") {
                let other = other.strip_suffix(".json").ok_or_else(unknown)?;
                let store = ProtectionStore::open_existing_read_only(root)?.ok_or_else(unknown)?;
                if !restore_coordination::abort_release_is_published(
                    root,
                    &store.connection,
                    other,
                )? {
                    return Err(unknown());
                }
            }
        }
    }
    Ok(())
}
fn identity(path: &Path) -> Result<Value, WorkbenchError> {
    let metadata = fs::symlink_metadata(path).map_err(|_| unknown())?;
    if metadata.file_type().is_symlink() || metadata.uid() != unsafe { libc::geteuid() } {
        return Err(unknown());
    }
    if metadata.is_dir() {
        let mut entries = BTreeMap::new();
        for entry in fs::read_dir(path).map_err(storage)? {
            let entry = entry.map_err(storage)?;
            entries.insert(
                entry.file_name().into_string().map_err(|_| unknown())?,
                identity(&entry.path())?,
            );
        }
        Ok(json!({"dev":metadata.dev(),"ino":metadata.ino(),"entries":entries}))
    } else {
        if !metadata.is_file() || metadata.nlink() != 1 {
            return Err(unknown());
        }
        let mut pinned = file(path)?;
        let pin = pinned.metadata().map_err(storage)?;
        if (pin.dev(), pin.ino()) != (metadata.dev(), metadata.ino()) {
            return Err(unknown());
        }
        let mut hasher = Sha256::new();
        let mut buffer = [0u8; 65536];
        loop {
            let count = pinned.read(&mut buffer).map_err(storage)?;
            if count == 0 {
                break;
            }
            hasher.update(&buffer[..count]);
        }
        let digest = format!("{:x}", hasher.finalize());
        let after = fs::symlink_metadata(path).map_err(storage)?;
        if (metadata.dev(), metadata.ino(), metadata.len())
            != (after.dev(), after.ino(), after.len())
        {
            return Err(unknown());
        }
        Ok(
            json!({"dev":metadata.dev(),"ino":metadata.ino(),"bytes":metadata.len(),"digest":digest}),
        )
    }
}
fn optional_identity(path: &Path) -> Result<Value, WorkbenchError> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Value::Null),
        Ok(_) => identity(path),
        Err(_) => Err(unknown()),
    }
}
fn old_facts(root: &Path) -> Result<(Value, Value), WorkbenchError> {
    let live = root.join("data/workbench.sqlite3");
    let identities = maintenance::identities(&live)?;
    maintenance::verify_closed(&live, &identities)?;
    let metadata = fs::symlink_metadata(&live).map_err(storage)?;
    if !metadata.is_file()
        || metadata.file_type().is_symlink()
        || metadata.nlink() != 1
        || metadata.uid() != unsafe { libc::geteuid() }
    {
        return Err(unknown());
    }
    let connection = candidate::open_immutable(&live)?;
    let version = super::super::store::verify_restore_candidate_schema(&connection)?;
    let integrity: String = connection
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .map_err(storage)?;
    let foreign: i64 = connection
        .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| {
            r.get(0)
        })
        .map_err(storage)?;
    if integrity != "ok" || foreign != 0 {
        return Err(unknown());
    }
    let facts = snapshot_facts(&connection)?;
    let assets = attachment_manifest_rows(&connection)?;
    for asset in &assets {
        verify_private_asset(
            &root.join("data/assets/ideas").join(&asset.object_key),
            asset,
        )?;
    }
    connection.close().map_err(|_| unknown())?;
    maintenance::verify_closed(&live, &identities)?;
    let after = fs::symlink_metadata(&live).map_err(storage)?;
    if (metadata.dev(), metadata.ino()) != (after.dev(), after.ino()) {
        return Err(unknown());
    }
    Ok((
        json!({"generation":facts.generation,"commitSeq":facts.commit_seq,"digest":facts.digest,"counts":facts.counts,"userVersion":version,"assets":assets}),
        json!({"dev":metadata.dev(),"ino":metadata.ino()}),
    ))
}
fn derived(root: &Path, db: &Connection, op: &str) -> Result<Value, WorkbenchError> {
    let (safety,generation):(Option<String>,Option<String>)=db.query_row("SELECT safety_backup_id,candidate_generation FROM restore_attempts WHERE operation_id=?1",[op],|r|Ok((r.get(0)?,r.get(1)?))).map_err(storage)?;
    let safety = if let Some(id) = safety {
        validate_uuid(&id).map_err(|_| unknown())?;
        let catalog:Value=db.query_row("SELECT kind,validation_status,storage_state,artifact_digest,purpose_operation_id,relative_dir FROM backup_artifacts WHERE backup_id=?1",[&id],|r|Ok(json!({"id":id,"kind":r.get::<_,String>(0)?,"validation":r.get::<_,String>(1)?,"storage":r.get::<_,String>(2)?,"digest":r.get::<_,Option<String>>(3)?,"operation":r.get::<_,Option<String>>(4)?,"relative":r.get::<_,String>(5)?}))).map_err(storage)?;
        if catalog["kind"] != "safety" || catalog["operation"] != op || catalog["relative"] != id {
            return Err(unknown());
        }
        let published = root.join("protection/backups").join(&id);
        let staging = root.join("protection/.staging").join(format!("{op}-{id}"));
        for directory in [&published, &staging] {
            let database = directory.join("business.sqlite3");
            if fs::symlink_metadata(&database).is_ok() {
                maintenance::verify_closed(&database, &maintenance::identities(&database)?)?;
            }
        }
        json!({"catalog":catalog,"published":optional_identity(&published)?,"staging":optional_identity(&staging)?})
    } else {
        Value::Null
    };
    let candidate_path = root.join("data").join(format!(".restore-{op}.candidate"));
    let candidate = optional_identity(&candidate_path)?;
    if !candidate.is_null() {
        if generation.is_none() {
            return Err(unknown());
        }
        maintenance::verify_closed(&candidate_path, &maintenance::identities(&candidate_path)?)?;
    }
    Ok(json!({"safety":safety,"candidateGeneration":generation,"candidate":candidate}))
}

fn request_binding(db: &Connection, op: &str) -> Result<Value, WorkbenchError> {
    db.query_row("SELECT p.actor_id,p.capability,p.target_type,p.target_id,p.precondition_canonical,p.payload_digest,a.backup_id,a.artifact_digest,a.expected_generation,a.pre_restore_business_digest FROM protection_operations p JOIN restore_attempts a USING(operation_id) WHERE operation_id=?1",[op],|r|Ok(json!({"actor":r.get::<_,String>(0)?,"capability":r.get::<_,String>(1)?,"targetType":r.get::<_,String>(2)?,"target":r.get::<_,String>(3)?,"precondition":r.get::<_,String>(4)?,"requestDigest":r.get::<_,String>(5)?,"backupId":r.get::<_,String>(6)?,"artifactDigest":r.get::<_,String>(7)?,"generation":r.get::<_,String>(8)?,"oldDigest":r.get::<_,String>(9)?}))).map_err(|_|unknown())
}

pub(super) fn prepare(root: &Path, op: &str, error: ErrorCode) -> Result<Marker, WorkbenchError> {
    let error = error.as_str();
    if !matches!(
        error,
        "safety_backup_required" | "candidate_stage_failed" | "storage_unavailable"
    ) {
        return Err(unknown());
    }
    no_journal(root, op)?;
    let store = ProtectionStore::open_existing_read_only(root)?.ok_or_else(unknown)?;
    let (actor,target,payload,expected,digest,stage,safety):(String,String,String,String,String,String,Option<String>)=store.connection.query_row("SELECT p.actor_id,p.target_id,p.payload_digest,a.expected_generation,a.pre_restore_business_digest,a.state,a.safety_backup_id FROM protection_operations p JOIN restore_attempts a USING(operation_id) JOIN maintenance_sessions s USING(operation_id) WHERE p.operation_id=?1 AND p.capability='RestoreBackupV1' AND p.outcome='prepared' AND s.state='exclusive' AND a.journal_basename IS NULL",[op],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?))).map_err(|_|unknown())?;
    if !matches!(
        stage.as_str(),
        "writes_drained" | "safety_verified" | "candidate_verified"
    ) {
        return Err(unknown());
    }
    let (facts, live_identity) = old_facts(root)?;
    if facts["generation"] != expected || facts["digest"] != digest {
        return Err(unknown());
    }
    let derived = derived(root, &store.connection, op)?;
    let request_binding = request_binding(&store.connection, op)?;
    if request_binding["capability"] != "RestoreBackupV1"
        || request_binding["targetType"] != "backup"
        || request_binding["target"] != request_binding["backupId"]
    {
        return Err(unknown());
    }
    Ok(Marker {
        version: 2,
        operation_id: op.into(),
        payload_digest: payload,
        request_binding,
        error_code: error.into(),
        state: "pending".into(),
        actor,
        stage,
        result: RestoreBackupV1Result {
            operation_id: op.into(),
            outcome: "explicit_failed".into(),
            backup_id: target,
            safety_backup_id: safety,
            old_store_generation: expected,
            new_store_generation: None,
            state: "rolled_back".into(),
            replayed: false,
        },
        old_facts: facts,
        live_identity,
        derived,
    })
}
pub(super) fn persist_pending(
    root: &Path,
    marker: &Marker,
    fence: &mut impl FnMut() -> Result<(), WorkbenchError>,
) -> Result<(), WorkbenchError> {
    if serde_json::to_vec(marker).map_err(serialization)?.len() > LIMIT as usize {
        return Err(unknown());
    }
    let path = path(root, &marker.operation_id);
    match fs::symlink_metadata(&path) {
        Ok(_) => {
            if read(root, &marker.operation_id)? != *marker {
                return Err(unknown());
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            fence()?;
            let mut output = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
                .open(&path)
                .map_err(storage)?;
            output
                .write_all(&serde_json::to_vec(marker).map_err(serialization)?)
                .map_err(storage)?;
            fence()?;
            output.sync_all().map_err(storage)?;
            fence()?;
        }
        Err(_) => return Err(unknown()),
    }
    fence()?;
    file(&path)?.sync_all().map_err(storage)?;
    fence()?;
    sync_dir(&root.join("protection"))?;
    fence()
}
pub(super) fn terminalize(
    tx: &rusqlite::Transaction<'_>,
    marker: &Marker,
) -> Result<(), WorkbenchError> {
    let now = timestamp()?;
    let op = &marker.operation_id;
    let changed=tx.execute("UPDATE restore_attempts SET state='rolled_back',updated_at=?1 WHERE operation_id=?2 AND state=?3 AND journal_basename IS NULL",params![now,op,marker.stage]).map_err(storage)?;
    if changed != 1 {
        return Err(unknown());
    }
    if tx.execute("UPDATE maintenance_sessions SET state='rolled_back',updated_at=?1 WHERE operation_id=?2 AND state='exclusive'",params![now,op]).map_err(storage)?!=1 {return Err(unknown());}
    if tx.execute("UPDATE protection_operations SET outcome='explicit_failed',error_code=?1,result_canonical=?2,finished_at=?3 WHERE operation_id=?4 AND outcome='prepared' AND payload_digest=?5",params![marker.error_code,serde_json::to_string(&marker.result).map_err(serialization)?,now,op,marker.payload_digest]).map_err(storage)?!=1 {return Err(unknown());}
    insert_audit(
        tx,
        &marker.actor,
        "RestoreBackupV1",
        &marker.result.backup_id,
        op,
        Some(&marker.result.old_store_generation),
        None,
        "explicit_failed",
        Some(&marker.error_code),
        &impact(marker)?,
        &now,
    )
}
fn impact(marker: &Marker) -> Result<Value, WorkbenchError> {
    let mut pending = marker.clone();
    pending.state = "pending".into();
    Ok(
        json!({"phase":"pre_switch","replace":0,"bindingDigest":canonical_digest(&serde_json::to_value(pending).map_err(serialization)?)?}),
    )
}
fn terminal_matches(db: &Connection, marker: &Marker) -> Result<bool, WorkbenchError> {
    if request_binding(db, &marker.operation_id)? != marker.request_binding {
        return Ok(false);
    }
    let matches:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM protection_operations p JOIN restore_attempts a USING(operation_id) JOIN maintenance_sessions s USING(operation_id) WHERE p.operation_id=?1 AND p.actor_id=?2 AND p.capability='RestoreBackupV1' AND p.target_type='backup' AND p.target_id=?3 AND p.payload_digest=?4 AND p.outcome='explicit_failed' AND p.error_code=?5 AND p.result_canonical=?6 AND a.state='rolled_back' AND s.state='rolled_back' AND a.expected_generation=?7 AND a.pre_restore_business_digest=?8 AND a.safety_backup_id IS ?9 AND a.candidate_generation IS ?10 AND a.journal_basename IS NULL AND (SELECT count(*) FROM protection_audit WHERE operation_id=p.operation_id)=1 AND EXISTS(SELECT 1 FROM protection_audit WHERE operation_id=p.operation_id AND actor_id=p.actor_id AND capability=p.capability AND target_id=p.target_id AND outcome=p.outcome AND error_code=p.error_code AND old_generation=a.expected_generation AND new_generation IS NULL AND impact_canonical=?11))",params![marker.operation_id,marker.actor,marker.result.backup_id,marker.payload_digest,marker.error_code,serde_json::to_string(&marker.result).map_err(serialization)?,marker.result.old_store_generation,marker.old_facts["digest"].as_str().ok_or_else(unknown)?,marker.result.safety_backup_id,marker.derived["candidateGeneration"].as_str(),serde_json::to_string(&impact(marker)?).map_err(serialization)?],|r|r.get(0)).map_err(storage)?;
    Ok(matches)
}
pub(super) fn released(root: &Path, db: &Connection, op: &str) -> Result<bool, WorkbenchError> {
    absent(&root.join("protection").join(format!("{PREFIX}{op}.next")))?;
    let marker = read(root, op)?;
    Ok(marker.state == "released" && terminal_matches(db, &marker)?)
}
pub(super) fn binding_matches(root: &Path, expected: &Marker) -> Result<bool, WorkbenchError> {
    let mut actual = read(root, &expected.operation_id)?;
    if actual.state != "released" {
        return Ok(false);
    }
    actual.state = expected.state.clone();
    let store = ProtectionStore::open_existing_read_only(root)?.ok_or_else(unknown)?;
    Ok(actual == *expected && released(root, &store.connection, &expected.operation_id)?)
}
pub(super) fn pending(
    root: &Path,
    db: Option<&Connection>,
    op: &str,
) -> Result<bool, WorkbenchError> {
    let marker = read(root, op)?;
    if marker.state == "pending" {
        return Ok(true);
    }
    if !db
        .map(|db| released(root, db, op))
        .transpose()?
        .unwrap_or(false)
    {
        return Err(unknown());
    }
    Ok(false)
}
pub(super) fn publish(
    root: &Path,
    op: &str,
    held_ex: bool,
    probe: &mut impl FnMut(&'static str) -> Result<(), WorkbenchError>,
) -> Result<bool, WorkbenchError> {
    let initial = read(root, op)?;
    let store = ProtectionStore::open_existing_read_only(root)?.ok_or_else(unknown)?;
    if initial.state == "released" {
        let valid = released(root, &store.connection, op)?;
        if valid && held_ex {
            file(&path(root, op))?.sync_all().map_err(storage)?;
            sync_dir(&root.join("protection"))?;
        }
        return Ok(valid);
    }
    if !terminal_matches(&store.connection, &initial)? {
        return Ok(false);
    }
    drop(store);
    let _exclusive = if held_ex {
        None
    } else {
        Some(super::super::runtime::acquire_exclusive_gate(root)?)
    };
    let publisher = file(&path(root, op))?;
    publisher.try_lock().map_err(|_| unknown())?;
    let mut marker = read(root, op)?;
    let store = ProtectionStore::open_existing_read_only(root)?.ok_or_else(unknown)?;
    if !terminal_matches(&store.connection, &marker)? {
        return Err(unknown());
    }
    if marker.state == "released" {
        return released(root, &store.connection, op);
    }
    no_journal(root, op)?;
    let (facts, identity) = old_facts(root)?;
    if facts != marker.old_facts
        || identity != marker.live_identity
        || derived(root, &store.connection, op)? != marker.derived
    {
        return Err(unknown());
    }
    drop(store);
    let store = ProtectionStore::open(root)?;
    probe("pre_switch_before_terminal_checkpoint")?;
    checkpoint(&store.connection, &store.root)?;
    probe("pre_switch_terminal_checkpointed")?;
    if !terminal_matches(&store.connection, &marker)? {
        return Err(unknown());
    }
    let (facts, identity) = old_facts(root)?;
    if facts != marker.old_facts
        || identity != marker.live_identity
        || derived(root, &store.connection, op)? != marker.derived
    {
        return Err(unknown());
    }
    marker.state = "released".into();
    let next = root.join("protection").join(format!("{PREFIX}{op}.next"));
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&next)
    {
        Ok(mut output) => {
            output
                .write_all(&serde_json::to_vec(&marker).map_err(serialization)?)
                .map_err(storage)?;
            output.sync_all().map_err(storage)?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            let actual: Marker =
                serde_json::from_reader(file(&next)?.take(LIMIT + 1)).map_err(|_| unknown())?;
            if actual != marker {
                return Err(unknown());
            }
            file(&next)?.sync_all().map_err(storage)?;
        }
        Err(e) => return Err(storage(e)),
    }
    probe("pre_switch_released_next_fsynced")?;
    fs::rename(&next, path(root, op)).map_err(storage)?;
    probe("pre_switch_released_renamed")?;
    sync_dir(&root.join("protection"))?;
    probe("pre_switch_released_directory_fsynced")?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::{
        domain::OperationContext,
        idea_attachments::{synthetic_png_bytes, UploadIdeaImageV1Request},
        ideas::IdeaPayload,
        runtime::BusinessRuntime,
        store::StoreBootstrap,
    };
    use base64::Engine;
    use restore_coordination::{DrainProgress, RestoreCoordinator};
    use std::sync::Arc;

    fn fixture() -> (
        PathBuf,
        Arc<BusinessRuntime>,
        RestoreBackupV1Request,
        String,
    ) {
        let root = tempfile::tempdir().unwrap().keep().canonicalize().unwrap();
        eprintln!("pre-switch retained root: {}", root.display());
        let opener = root.clone();
        let runtime = BusinessRuntime::start(root.clone(), "gui", move || {
            StoreBootstrap::open_d2_at_root(&opener)
        })
        .unwrap();
        let mut lease = runtime.service().unwrap();
        let generation = lease.store_generation().unwrap();
        let uploaded =
            lease
                .upload_idea_image_v1(&UploadIdeaImageV1Request {
                    schema_version: 1,
                    mime_type: "image/png".into(),
                    data_base64: base64::engine::general_purpose::STANDARD
                        .encode(synthetic_png_bytes(120, 80, b"pre-switch synthetic asset")),
                    width: 120,
                    height: 80,
                })
                .unwrap();
        lease
            .create_idea_with_image_v1(
                &OperationContext {
                    operation_id: Uuid::new_v4().to_string(),
                    store_generation: generation.clone(),
                },
                &Uuid::new_v4().to_string(),
                &Uuid::new_v4().to_string(),
                &IdeaPayload {
                    title: "synthetic terminal asset".into(),
                    notes: String::new(),
                    tags: vec![],
                },
                &uploaded,
            )
            .unwrap();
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
        let assets = attachment_manifest_rows(&lease.store.connection).unwrap();
        let key = assets[0].object_key.clone();
        drop(lease);
        (
            root,
            runtime,
            RestoreBackupV1Request {
                schema_version: 1,
                operation_id: Uuid::new_v4().to_string(),
                backup_id: backup.backup_id,
                artifact_digest: backup.artifact_digest.unwrap(),
                store_generation: generation,
                preview_token: preview.preview_token,
            },
            key,
        )
    }
    fn detached(
        runtime: &Arc<BusinessRuntime>,
        request: &RestoreBackupV1Request,
    ) -> RestoreCoordinator {
        let mut coordinator = runtime
            .service()
            .unwrap()
            .detach_restore(request, "local_ui")
            .unwrap();
        assert_eq!(coordinator.drain().unwrap(), DrainProgress::Exclusive);
        coordinator
    }
    fn terminal_snapshot(root: &Path, op: &str) -> Vec<String> {
        let db = Connection::open(root.join("protection/protection.sqlite3")).unwrap();
        [
            "protection_operations",
            "protection_audit",
            "maintenance_sessions",
            "restore_attempts",
        ]
        .into_iter()
        .flat_map(|table| {
            let mut statement = db
                .prepare(&format!(
                    "SELECT * FROM {table} WHERE operation_id=?1 ORDER BY rowid"
                ))
                .unwrap();
            let columns = statement.column_count();
            statement
                .query_map([op], |r| {
                    Ok((0..columns)
                        .map(|i| format!("{:?}", r.get_ref(i).unwrap()))
                        .collect::<Vec<_>>()
                        .join("|"))
                })
                .unwrap()
                .collect::<rusqlite::Result<Vec<String>>>()
                .unwrap()
        })
        .collect()
    }
    #[test]
    fn pre_switch_after_real_historical_journal_release() {
        let (root, runtime, first, _) = fixture();
        let mut restored = detached(&runtime, &first);
        restored.prepare_safety().unwrap();
        restored.prepare_candidate().unwrap();
        restored.prepare_switch_ready().unwrap();
        restored.switch_once().unwrap();
        restored.finish_restore().unwrap();
        drop(restored);
        let path = root
            .join("protection")
            .join(format!(".restore-release-{}.json", first.operation_id));
        let historical = fs::read(&path).unwrap();
        let first_terminal = terminal_snapshot(&root, &first.operation_id);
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
                    title: "after historical release".into(),
                    notes: String::new(),
                    tags: vec![],
                },
            )
            .unwrap();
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
        drop(service);
        let second = RestoreBackupV1Request {
            schema_version: 1,
            operation_id: Uuid::new_v4().to_string(),
            backup_id: backup.backup_id,
            artifact_digest: backup.artifact_digest.unwrap(),
            store_generation: generation,
            preview_token: preview.preview_token,
        };
        let mut coordinator = detached(&runtime, &second);
        coordinator.prepare_safety().unwrap();
        let old = old_facts(&root).unwrap();
        coordinator
            .fail_pre_switch(ErrorCode::CandidateStageFailed)
            .unwrap();
        assert_terminal(&root, &second, ErrorCode::CandidateStageFailed);
        assert_eq!(old_facts(&root).unwrap(), old);
        assert_eq!(fs::read(&path).unwrap(), historical);
        assert!(terminal_snapshot(&root, &first.operation_id) == first_terminal);
        assert!(no_journal(&root, &first.operation_id).is_err());
        let mut marker: Value = serde_json::from_slice(&historical).unwrap();
        for state in ["pending", "unknown"] {
            marker["state"] = json!(state);
            fs::write(&path, serde_json::to_vec(&marker).unwrap()).unwrap();
            assert!(no_journal(&root, &second.operation_id).is_err());
        }
        fs::write(&path, b"{").unwrap();
        assert!(no_journal(&root, &second.operation_id).is_err());
        fs::write(&path, &historical).unwrap();
        assert!(no_journal(&root, &second.operation_id).is_ok());
        runtime.shutdown().unwrap();
    }
    fn assert_terminal(root: &Path, request: &RestoreBackupV1Request, error: ErrorCode) {
        let store = ProtectionStore::open_existing_read_only(root)
            .unwrap()
            .unwrap();
        assert!(released(root, &store.connection, &request.operation_id).unwrap());
        let marker = read(root, &request.operation_id).unwrap();
        assert_eq!(marker.result.old_store_generation, request.store_generation);
        assert_eq!(marker.error_code, error.as_str());
        assert!(marker.result.new_store_generation.is_none());
        assert!(active_maintenance_operation(root).unwrap().is_none());
        let count: i64 = store
            .connection
            .query_row(
                "SELECT count(*) FROM protection_audit WHERE operation_id=?1",
                [&request.operation_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 1);
    }
    #[test]
    fn pre_switch_actual_stage_errors_keep_old_assets_and_derived_evidence_without_replace() {
        for stage in [
            "drained",
            "safety_partial",
            "safety_published_error",
            "candidate_closed_error",
            "candidate_verified",
        ] {
            let (root, runtime, request, key) = fixture();
            let asset = root.join("data/assets/ideas").join(key);
            let asset_before = fs::read(&asset).unwrap();
            let mut coordinator = detached(&runtime, &request);
            let (old, old_identity) = old_facts(&root).unwrap();
            let error = if stage.starts_with("candidate") {
                ErrorCode::CandidateStageFailed
            } else {
                ErrorCode::SafetyBackupRequired
            };
            match stage {
                "safety_partial" | "safety_published_error" => {
                    let stop = if stage == "safety_partial" {
                        "safety_staging"
                    } else {
                        "before_safety_receipt"
                    };
                    assert!(coordinator
                        .prepare_safety_with_probe(&mut |point| if point == stop {
                            Err(storage("actual safety stage failure"))
                        } else {
                            Ok(())
                        })
                        .is_err());
                }
                "candidate_closed_error" => {
                    coordinator.prepare_safety().unwrap();
                    assert!(coordinator
                        .prepare_candidate_with_probe(&mut |point| if point
                            == "candidate_closed_verified"
                        {
                            Err(storage("actual candidate stage failure"))
                        } else {
                            Ok(())
                        })
                        .is_err());
                }
                "candidate_verified" => {
                    coordinator.prepare_safety().unwrap();
                    coordinator.prepare_candidate().unwrap();
                }
                _ => {}
            }
            let result = coordinator.fail_pre_switch(error).unwrap();
            assert_eq!(result.outcome, "explicit_failed");
            assert_terminal(&root, &request, error);
            // No live replacement occurred, and image bytes remain identical.
            assert_eq!(old_facts(&root).unwrap(), (old, old_identity));
            assert_eq!(fs::read(&asset).unwrap(), asset_before);
            let marker = read(&root, &request.operation_id).unwrap();
            if stage == "safety_published_error" {
                assert_eq!(
                    marker.derived["safety"]["catalog"]["validation"],
                    "unverified"
                );
                assert!(!marker.derived["safety"]["published"].is_null());
            }
            if stage == "safety_partial" {
                assert_eq!(
                    marker.derived["safety"]["catalog"]["validation"],
                    "unverified"
                );
                assert!(!marker.derived["safety"]["staging"].is_null());
            }
            if stage.starts_with("candidate") {
                assert!(!marker.derived["candidate"].is_null());
            }
            runtime.shutdown().unwrap();
        }
    }
    #[test]
    fn pre_switch_pending_terminal_checkpoint_and_released_faults_resume_same_operation() {
        for point in [
            "pre_switch_pending_durable",
            "pre_switch_terminal_committed",
            "pre_switch_terminal_checkpointed",
            "pre_switch_released_next_fsynced",
            "pre_switch_released_renamed",
        ] {
            let (root, runtime, request, _) = fixture();
            let mut coordinator = detached(&runtime, &request);
            coordinator.prepare_safety().unwrap();
            assert!(coordinator
                .fail_pre_switch_with_probe(
                    ErrorCode::CandidateStageFailed,
                    &mut |actual| if actual == point {
                        Err(storage("pre-switch publication barrier"))
                    } else {
                        Ok(())
                    }
                )
                .is_err());
            if point == "pre_switch_pending_durable" {
                assert!(active_maintenance_operation(&root).unwrap().is_some());
                assert!(!publish(&root, &request.operation_id, true, &mut |_| Ok(())).unwrap());
                coordinator
                    .fail_pre_switch(ErrorCode::CandidateStageFailed)
                    .unwrap();
            } else if point == "pre_switch_released_renamed" {
                coordinator
                    .fail_pre_switch(ErrorCode::CandidateStageFailed)
                    .unwrap();
            } else {
                Connection::open(root.join("protection/protection.sqlite3")).unwrap().execute("UPDATE maintenance_sessions SET leader_lease_until_continuous_ns=0 WHERE operation_id=?1",[&request.operation_id]).unwrap();
                let before = terminal_snapshot(&root, &request.operation_id);
                drop(coordinator);
                // Actual fresh OS publisher path, with no authority from old lease.
                let output = std::process::Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "data::protection::pre_switch::tests::pre_switch_publisher_process",
                        "--ignored",
                        "--nocapture",
                    ])
                    .env("JISI_PRE_SWITCH_ROOT", &root)
                    .env("JISI_PRE_SWITCH_OPERATION", &request.operation_id)
                    .output()
                    .unwrap();
                fs::write(root.join("publisher.stdout.log"), &output.stdout).unwrap();
                fs::write(root.join("publisher.stderr.log"), &output.stderr).unwrap();
                assert!(
                    output.status.success(),
                    "isolated publisher failed; retained root {}",
                    root.display()
                );
                assert!(
                    terminal_snapshot(&root, &request.operation_id) == before,
                    "pure publisher must not change immutable terminal truth"
                );
            }
            assert_terminal(&root, &request, ErrorCode::CandidateStageFailed);
            runtime.shutdown().unwrap();
        }
    }
    #[test]
    #[ignore = "isolated OS publisher harness"]
    fn pre_switch_publisher_process() {
        let root = PathBuf::from(std::env::var_os("JISI_PRE_SWITCH_ROOT").unwrap());
        let op = std::env::var("JISI_PRE_SWITCH_OPERATION").unwrap();
        if let Some(ready) = std::env::var_os("JISI_PRE_SWITCH_READY") {
            fs::write(root.join(ready), b"ready").unwrap();
            let deadline = std::time::Instant::now() + Duration::from_secs(15);
            while !root.join("publisher-go").exists() {
                assert!(
                    std::time::Instant::now() < deadline,
                    "isolated publisher handoff timed out"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
        } else {
            restore_coordination::resume_terminal_publication_on_startup(&root).unwrap();
            assert!(active_maintenance_operation(&root).unwrap().is_none());
            return;
        }
        let result = publish(&root, &op, false, &mut |point| {
            if point == "pre_switch_released_renamed" {
                fs::write(
                    root.join(format!("published-{}", std::process::id())),
                    b"logical publish",
                )
                .unwrap();
            }
            Ok(())
        });
        if std::env::var_os("JISI_PRE_SWITCH_READY").is_some() {
            assert!(
                result.is_ok()
                    || matches!(
                        result.as_ref().unwrap_err().code,
                        ErrorCode::RestoreBusy | ErrorCode::ResultUnknown
                    )
            );
        } else {
            assert!(result.unwrap());
        }
    }
    #[test]
    fn pre_switch_dual_os_publishers_publish_once_and_historical_release_survives_business() {
        let (root, runtime, request, _) = fixture();
        let mut coordinator = detached(&runtime, &request);
        coordinator.prepare_safety().unwrap();
        assert!(coordinator
            .fail_pre_switch_with_probe(ErrorCode::CandidateStageFailed, &mut |point| if point
                == "pre_switch_terminal_committed"
            {
                Err(storage("crash after terminal"))
            } else {
                Ok(())
            })
            .is_err());
        drop(coordinator);
        let before = terminal_snapshot(&root, &request.operation_id);
        let mut peers = Vec::new();
        for label in ["one", "two"] {
            peers.push(
                std::process::Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "data::protection::pre_switch::tests::pre_switch_publisher_process",
                        "--ignored",
                        "--nocapture",
                    ])
                    .env("JISI_PRE_SWITCH_ROOT", &root)
                    .env("JISI_PRE_SWITCH_OPERATION", &request.operation_id)
                    .env("JISI_PRE_SWITCH_READY", format!("ready-{label}"))
                    .stdout(std::process::Stdio::from(
                        File::create(root.join(format!("{label}.stdout.log"))).unwrap(),
                    ))
                    .stderr(std::process::Stdio::from(
                        File::create(root.join(format!("{label}.stderr.log"))).unwrap(),
                    ))
                    .spawn()
                    .unwrap(),
            );
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !root.join("ready-one").exists() || !root.join("ready-two").exists() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        fs::write(root.join("publisher-go"), b"go").unwrap();
        for peer in &mut peers {
            assert!(peer.wait().unwrap().success());
        }
        assert_eq!(
            fs::read_dir(&root)
                .unwrap()
                .filter(|entry| entry
                    .as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with("published-"))
                .count(),
            1
        );
        assert!(terminal_snapshot(&root, &request.operation_id) == before);
        assert_terminal(&root, &request, ErrorCode::CandidateStageFailed);
        // The long-lived runtime re-admits real business; history does not reverify its old digest.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut lease = loop {
            if let Ok(lease) = runtime.service() {
                break lease;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        };
        lease
            .create_idea(
                &OperationContext {
                    operation_id: Uuid::new_v4().to_string(),
                    store_generation: request.store_generation.clone(),
                },
                &Uuid::new_v4().to_string(),
                &IdeaPayload {
                    title: "after released synthetic business".into(),
                    notes: String::new(),
                    tags: vec![],
                },
            )
            .unwrap();
        drop(lease);
        assert!(publish(&root, &request.operation_id, false, &mut |_| Ok(())).unwrap());
        assert!(terminal_snapshot(&root, &request.operation_id) == before);
        runtime.shutdown().unwrap();
    }
    #[test]
    fn pre_switch_actual_checkpoint_busy_retains_ex_and_retries_only_publication() {
        let (root, runtime, request, _) = fixture();
        let mut coordinator = detached(&runtime, &request);
        coordinator.prepare_safety().unwrap();
        let reader = Connection::open(root.join("protection/protection.sqlite3")).unwrap();
        // Pin an actual old snapshot only AFTER initial owner renewal. Otherwise
        // the existing renewal checkpoint fails before a terminal is attempted.
        assert!(coordinator
            .fail_pre_switch_with_probe(ErrorCode::CandidateStageFailed, &mut |point| {
                if point == "pre_switch_pending_durable" {
                    reader
                        .execute_batch("BEGIN; SELECT * FROM protection_metadata;")
                        .unwrap();
                }
                Ok(())
            })
            .is_err());
        assert_eq!(read(&root, &request.operation_id).unwrap().state, "pending");
        let before = terminal_snapshot(&root, &request.operation_id);
        assert!(super::super::super::runtime::acquire_exclusive_gate(&root).is_err());
        assert!(runtime.service().is_err());
        reader.execute_batch("ROLLBACK").unwrap();
        coordinator
            .fail_pre_switch(ErrorCode::CandidateStageFailed)
            .unwrap();
        assert!(terminal_snapshot(&root, &request.operation_id) == before);
        assert_terminal(&root, &request, ErrorCode::CandidateStageFailed);
        runtime.shutdown().unwrap();
    }

    #[test]
    fn pre_switch_bad_assets_or_derived_identity_keep_pending_and_legacy_version_closed() {
        for case in ["asset", "derived", "legacy", "tampered_binding"] {
            let (root, runtime, request, key) = fixture();
            let mut coordinator = detached(&runtime, &request);
            coordinator.prepare_safety().unwrap();
            assert!(coordinator
                .fail_pre_switch_with_probe(ErrorCode::CandidateStageFailed, &mut |point| if point
                    == "pre_switch_terminal_committed"
                {
                    Err(storage("terminal barrier"))
                } else {
                    Ok(())
                })
                .is_err());
            if case == "asset" {
                fs::write(
                    root.join("data/assets/ideas").join(key),
                    b"synthetic corrupt",
                )
                .unwrap();
            }
            if case == "derived" {
                let marker = read(&root, &request.operation_id).unwrap();
                let id = marker.result.safety_backup_id.unwrap();
                fs::write(
                    root.join("protection/backups")
                        .join(id)
                        .join("synthetic-foreign"),
                    b"unknown object",
                )
                .unwrap();
            }
            if case == "tampered_binding" {
                let mut value =
                    serde_json::to_value(read(&root, &request.operation_id).unwrap()).unwrap();
                value["oldFacts"]["counts"]["tasks"] = json!(123);
                value["state"] = json!("released");
                fs::write(
                    path(&root, &request.operation_id),
                    serde_json::to_vec(&value).unwrap(),
                )
                .unwrap();
                assert!(!publish(&root, &request.operation_id, true, &mut |_| Ok(())).unwrap());
            } else if case == "legacy" {
                let mut value =
                    serde_json::to_value(read(&root, &request.operation_id).unwrap()).unwrap();
                value["version"] = json!(1);
                fs::write(
                    path(&root, &request.operation_id),
                    serde_json::to_vec(&value).unwrap(),
                )
                .unwrap();
                assert!(
                    RestoreCoordinator::resume_abort_publication(&root, &request.operation_id)
                        .is_err()
                );
            } else {
                assert!(publish(&root, &request.operation_id, true, &mut |_| Ok(())).is_err());
            }
            assert!(
                active_maintenance_operation(&root).is_err()
                    || active_maintenance_operation(&root).unwrap().is_some()
            );
            assert!(runtime.service().is_err());
            drop(coordinator);
            runtime.shutdown().unwrap();
        }
    }
}
