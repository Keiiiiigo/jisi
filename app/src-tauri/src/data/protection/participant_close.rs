//! Original-generation close intent. No terminal outcome or historical ACK is
//! rewritten. The caller owns the lifecycle transition and the original SH.
use super::*;

#[derive(Clone, PartialEq, Eq)]
struct Ack {
    operation: String,
    pid: i64,
    start: String,
    state: String,
    inflight: i64,
    at: Option<String>,
}

// Deliberately no Debug: the binding contains private registry identities.
pub(crate) struct CloseIntent {
    generation: u64,
    instance: String,
    kind: String,
    pid: i64,
    start: String,
    registered: String,
    original: Option<String>,
    target: Option<Ack>,
    history: Vec<Ack>,
    history_bindings: Vec<Vec<Vec<rusqlite::types::Value>>>,
    close_at: String,
}

fn invalid() -> WorkbenchError {
    err(
        ErrorCode::InvariantViolation,
        "participant close intent evidence is inconsistent",
    )
}

type Registry = (String, i64, String, String, String, Option<String>);
fn registry(c: &Connection, p: &BusinessParticipantV1) -> Result<Registry, WorkbenchError> {
    c.query_row("SELECT process_kind,process_id,process_start_nonce,state,registered_at,closed_at FROM business_participants WHERE instance_id=?1",[&p.instance_id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?))).map_err(|_|invalid())
}

fn acks(c: &Connection, instance: &str) -> Result<Vec<Ack>, WorkbenchError> {
    let mut stmt=c.prepare("SELECT operation_id,process_id,process_start_nonce,state,inflight_count,close_ack_at FROM maintenance_participant_acks WHERE instance_id=?1 ORDER BY operation_id").map_err(storage)?;
    let rows = stmt
        .query_map([instance], |r| {
            Ok(Ack {
                operation: r.get(0)?,
                pid: r.get(1)?,
                start: r.get(2)?,
                state: r.get(3)?,
                inflight: r.get(4)?,
                at: r.get(5)?,
            })
        })
        .map_err(storage)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(storage)
}

pub(super) fn released_abort(
    root: &Path,
    c: &Connection,
    operation: &str,
) -> Result<bool, WorkbenchError> {
    let exact: bool=c.query_row(r#"SELECT EXISTS(SELECT 1 FROM maintenance_sessions s JOIN restore_attempts a USING(operation_id) JOIN protection_operations p USING(operation_id) WHERE s.operation_id=?1 AND s.state='rolled_back' AND a.state='rolled_back' AND a.safety_backup_id IS NULL AND a.candidate_generation IS NULL AND a.journal_basename IS NULL AND p.capability='RestoreBackupV1' AND p.target_type='backup' AND p.target_id=a.backup_id AND p.outcome='explicit_failed' AND p.error_code='write_drain_failed' AND p.finished_at IS NOT NULL AND NOT EXISTS(SELECT 1 FROM backup_artifacts b WHERE b.purpose_operation_id=s.operation_id) AND (SELECT count(*) FROM protection_audit u WHERE u.operation_id=s.operation_id)=1 AND EXISTS(SELECT 1 FROM protection_audit u WHERE u.operation_id=s.operation_id AND u.actor_id=p.actor_id AND u.capability=p.capability AND u.target_id=p.target_id AND u.old_generation=a.expected_generation AND u.new_generation IS NULL AND u.outcome=p.outcome AND u.error_code=p.error_code AND u.impact_canonical='{"replaceCount":0}'))"#,[operation],|r|r.get(0)).map_err(storage)?;
    if !exact {
        return Ok(false);
    }
    for suffix in ["candidate", "journal", "rollback"] {
        match fs::symlink_metadata(
            root.join("data")
                .join(format!(".restore-{operation}.{suffix}")),
        ) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            _ => return Err(invalid()),
        }
    }
    restore_coordination::abort_release_is_published(root, c, operation)
}

fn matches_identity(row: &Registry, p: &BusinessParticipantV1) -> bool {
    row.0 == p.process_kind && row.1 == p.process_id && row.2 == p.process_start_nonce
}

/// Read-only, exact reconciliation. false means conclusively NOT committed;
/// an unknown/mixed result is an error and never permits choosing a successor.
pub(super) fn history_binding(
    c: &Connection,
    operation: &str,
) -> Result<Vec<Vec<rusqlite::types::Value>>, WorkbenchError> {
    let mut result = Vec::new();
    for table in [
        "protection_operations",
        "restore_attempts",
        "maintenance_sessions",
        "protection_audit",
    ] {
        let mut stmt = c
            .prepare(&format!("SELECT * FROM {table} WHERE operation_id=?1"))
            .map_err(storage)?;
        let columns = stmt.column_count();
        let rows = stmt
            .query_map([operation], |r| {
                (0..columns)
                    .map(|i| r.get(i))
                    .collect::<Result<Vec<rusqlite::types::Value>, _>>()
            })
            .map_err(storage)?;
        result.extend(rows.collect::<Result<Vec<_>, _>>().map_err(storage)?);
    }
    Ok(result)
}

fn reconcile(
    root: &Path,
    c: &Connection,
    p: &BusinessParticipantV1,
    i: &CloseIntent,
) -> Result<bool, WorkbenchError> {
    let row = registry(c, p)?;
    if !matches_identity(&row, p) || row.4 != i.registered {
        return Err(invalid());
    }
    let rows = acks(c, &i.instance)?;
    for (old, binding) in i.history.iter().zip(&i.history_bindings) {
        if !rows.iter().any(|a| a == old)
            || !released_abort(root, c, &old.operation)?
            || history_binding(c, &old.operation)? != *binding
        {
            return Err(invalid());
        }
    }
    let target = i
        .target
        .as_ref()
        .map(|old| {
            rows.iter()
                .find(|a| a.operation == old.operation)
                .ok_or_else(invalid)
        })
        .transpose()?;
    let closed = row.3 == "closed" && row.5.as_deref() == Some(&i.close_at);
    let active = row.3 == "active" && row.5.is_none();
    match (&i.target, target) {
        (None, None) if closed => Ok(true),
        (None, None) if active => Ok(false),
        (Some(old), Some(now))
            if closed
                && now.pid == old.pid
                && now.start == old.start
                && now.state == "closed"
                && now.inflight == 0
                && now.at.as_deref() == Some(&i.close_at) =>
        {
            if participant_close_proof(root, c, p, &old.operation)?
                != ParticipantCloseProgress::Closed
            {
                return Err(invalid());
            }
            Ok(true)
        }
        (Some(old), Some(now)) if active && now == old => Ok(false),
        _ => Err(invalid()),
    }
}

pub(super) fn close(
    root: &Path,
    p: &BusinessParticipantV1,
    original: Option<&str>,
    generation: u64,
    slot: &mut Option<CloseIntent>,
    probe: &mut impl FnMut(&str) -> Result<(), WorkbenchError>,
) -> Result<(), WorkbenchError> {
    // A retry can observe a successor session in shutdown. It is not a new
    // close request: reconcile the original generation's frozen binding first.
    // Only a proved-uncommitted intent may select the current target below.
    let bound_original = slot
        .as_ref()
        .map(|i| i.original.clone())
        .unwrap_or_else(|| original.map(str::to_owned));
    let original = bound_original.as_deref();
    if let Some(i) = slot.as_ref() {
        if i.generation != generation
            || i.instance != p.instance_id
            || i.kind != p.process_kind
            || i.pid != p.process_id
            || i.start != p.process_start_nonce
        {
            return Err(invalid());
        }
        let mut store = ProtectionStore::open_existing_read_only(root)?.ok_or_else(invalid)?;
        let tx = store.connection.transaction().map_err(storage)?;
        if reconcile(root, &tx, p, i)? {
            return Ok(());
        }
        // Only a definitive uncommitted proof permits revalidation/reselection.
    }
    let mut store = ProtectionStore::open(root)?;
    let tx = store
        .connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(storage)?;
    if let Some(i) = slot.as_ref() {
        if reconcile(root, &tx, p, i)? {
            return Ok(());
        }
    }
    let row = registry(&tx, p)?;
    if !matches_identity(&row, p) {
        return Err(invalid());
    }
    if row.3 == "closed" {
        // Legacy exact ACK+registry unknown-commit path; never accept an
        // arbitrary closed registry as idempotency for a fresh generation.
        if let Some(op) = original {
            if participant_close_proof(root, &tx, p, op)? == ParticipantCloseProgress::Closed {
                return Ok(());
            }
        }
        return Err(invalid());
    }
    if row.3 != "active" || row.5.is_some() {
        return Err(invalid());
    }
    let currents = {
        let mut stmt=tx.prepare("SELECT operation_id,state FROM maintenance_sessions WHERE state NOT IN('committed','rolled_back') ORDER BY operation_id").map_err(storage)?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(storage)?;
        rows.collect::<Result<Vec<_>, _>>().map_err(storage)?
    };
    if currents.len() > 1
        || currents
            .first()
            .is_some_and(|(_, s)| !matches!(s.as_str(), "requested" | "coordinator_detached"))
    {
        return Err(invalid());
    }
    let current = currents.first().map(|(op, _)| op.as_str());
    let rows = acks(&tx, &p.instance_id)?;
    let mut target = None;
    let mut history = Vec::new();
    for ack in rows {
        if ack.state == "draining" {
            if ack.pid != p.process_id || ack.start != p.process_start_nonce || ack.at.is_some() {
                return Err(invalid());
            }
            if current == Some(ack.operation.as_str()) {
                target = Some(ack);
            } else {
                if !released_abort(root, &tx, &ack.operation)? {
                    return Err(invalid());
                }
                history.push(ack);
            }
        } else if ack.at.is_none() || ack.inflight != 0 {
            return Err(invalid());
        }
    }
    if current.is_some() && target.is_none() {
        return Err(invalid());
    }
    if let Some(original) = original {
        if current != Some(original) && !history.iter().any(|a| a.operation == original) {
            return Err(invalid());
        }
    }
    let close_at = slot
        .as_ref()
        .filter(|i| i.target == target && i.history == history && i.registered == row.4)
        .map(|i| i.close_at.clone())
        .unwrap_or(timestamp()?);
    let history_bindings = history
        .iter()
        .map(|a| history_binding(&tx, &a.operation))
        .collect::<Result<Vec<_>, _>>()?;
    *slot = Some(CloseIntent {
        generation,
        instance: p.instance_id.clone(),
        kind: p.process_kind.clone(),
        pid: p.process_id,
        start: p.process_start_nonce.clone(),
        registered: row.4,
        original: original.map(str::to_owned),
        target,
        history,
        history_bindings,
        close_at,
    });
    let i = slot.as_ref().ok_or_else(invalid)?;
    probe("intent_frozen")?;
    if let Some(a) = &i.target {
        let changed=tx.execute("UPDATE maintenance_participant_acks SET state='closed',inflight_count=0,close_ack_at=?1 WHERE operation_id=?2 AND instance_id=?3 AND process_id=?4 AND process_start_nonce=?5 AND state='draining' AND inflight_count=?6 AND close_ack_at IS NULL AND EXISTS(SELECT 1 FROM maintenance_sessions s WHERE s.operation_id=?2 AND s.state IN('requested','coordinator_detached'))",params![i.close_at,a.operation,i.instance,i.pid,i.start,a.inflight]).map_err(storage)?;
        if changed != 1 {
            return Err(invalid());
        }
    }
    let changed=tx.execute("UPDATE business_participants SET state='closed',closed_at=?1 WHERE instance_id=?2 AND process_kind=?3 AND process_id=?4 AND process_start_nonce=?5 AND registered_at=?6 AND state='active' AND closed_at IS NULL",params![i.close_at,i.instance,i.kind,i.pid,i.start,i.registered]).map_err(storage)?;
    if changed != 1 {
        return Err(invalid());
    }
    probe("before_commit")?;
    tx.commit().map_err(storage)?;
    probe("after_commit")
}
