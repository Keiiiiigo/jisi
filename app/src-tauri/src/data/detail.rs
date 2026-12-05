use crate::data::domain::{CommandCommit, D2Service, OperationContext};
use crate::data::error::{ErrorCode, WorkbenchError};
use crate::data::store::utc_timestamp;
use rusqlite::{params, OptionalExtension, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use uuid::Uuid;

const DETAIL_CAPABILITY: &str = "SaveTaskDetailV1";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DetailLink {
    pub id: String,
    pub label: Option<String>,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskDetailPayload {
    pub notes: String,
    pub links: Vec<DetailLink>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DurableDraftV1 {
    pub draft_id: String,
    pub task_id: String,
    pub base_version: i64,
    pub payload: TaskDetailPayload,
    pub pending_operation_id: Option<String>,
    pub pending_payload: Option<TaskDetailPayload>,
    pub state: String,
    pub version: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskDetailV1 {
    pub task_id: String,
    pub version: i64,
    pub notes: String,
    pub links: Vec<DetailLink>,
    pub draft: Option<DurableDraftV1>,
    pub read_boundary: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperationStatus {
    Prepared,
    Committed,
    ExplicitFailed,
    ResultUnknown,
    NotFound,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OperationResultV1 {
    pub operation_id: String,
    pub status: OperationStatus,
    pub detail_version: Option<i64>,
    pub commit_seq: Option<i64>,
    pub error_code: Option<String>,
    pub reconcile_after: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DetailSaveInjection {
    None,
    AfterDetail,
    AfterLinksCleared,
    AfterLink(usize),
    BeforeReceipt,
    AfterCommitBeforeAck,
}

#[derive(Debug)]
struct ReceiptRow {
    capability: String,
    target_type: Option<String>,
    target_id: Option<String>,
    precondition: String,
    payload_digest: String,
    outcome: String,
    result_canonical: Option<String>,
    error_code: Option<String>,
    commit_seq: Option<i64>,
}

impl D2Service {
    pub fn save_durable_draft(
        &mut self,
        context: &OperationContext,
        draft_id: &str,
        task_id: &str,
        expected_draft_version: Option<i64>,
        base_version: i64,
        payload: &TaskDetailPayload,
    ) -> Result<CommandCommit, WorkbenchError> {
        validate_uuid(draft_id)?;
        validate_uuid(task_id)?;
        if base_version < 0 {
            return Err(error(
                ErrorCode::ValidationFailed,
                "base version cannot be negative",
            ));
        }
        let normalized = normalize_payload(payload)?;
        let canonical = canonical_payload(&normalized)?;
        let digest = payload_digest(&canonical);
        let draft_id = draft_id.to_owned();
        let task_id = task_id.to_owned();
        self.execute(
            context,
            format!("save_durable_draft:{draft_id}:{task_id}:{expected_draft_version:?}:{base_version}:{digest}"),
            move |tx, now| {
                ensure_task_exists(tx, &task_id)?;
                let existing: Option<(String, i64, String, Option<String>, Option<String>, i64)> = tx
                    .query_row(
                        "SELECT aggregate_id,base_version,payload_digest,pending_operation_id,pending_payload_digest,version FROM durable_drafts WHERE draft_id=?1",
                        [&draft_id],
                        |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?,row.get(5)?)),
                    )
                    .optional()
                    .map_err(storage)?;
                match existing {
                    None => {
                        if expected_draft_version.is_some() {
                            return Err(error(ErrorCode::NotFound, "draft not found"));
                        }
                        let current = current_detail_version(tx, &task_id)?;
                        if current != base_version {
                            return Err(error(ErrorCode::VersionConflict, format!("detail version is {current}")));
                        }
                        tx.execute(
                            "INSERT INTO durable_drafts (draft_id,aggregate_type,aggregate_id,base_version,payload_canonical,payload_digest,state,version,created_at,updated_at) VALUES (?1,'task_detail',?2,?3,?4,?5,'editing',1,?6,?6)",
                            params![draft_id,task_id,base_version,canonical,digest,now],
                        ).map_err(storage)?;
                    }
                    Some((aggregate_id,stored_base,_stored_digest,pending_operation,pending_digest,version)) => {
                        if aggregate_id != task_id {
                            return Err(error(ErrorCode::OperationConflict, "draft belongs to another task"));
                        }
                        if expected_draft_version != Some(version) {
                            return Err(error(ErrorCode::VersionConflict, format!("draft version is {version}")));
                        }
                        if stored_base != base_version {
                            return Err(error(ErrorCode::VersionConflict, format!("draft base version is {stored_base}")));
                        }
                        let state = if pending_operation.is_some() {
                            if pending_digest.as_deref() == Some(&digest) { "pending" } else { "reconcile_required" }
                        } else { "editing" };
                        tx.execute(
                            "UPDATE durable_drafts SET payload_canonical=?1,payload_digest=?2,state=?3,version=version+1,updated_at=?4 WHERE draft_id=?5",
                            params![canonical,digest,state,now,draft_id],
                        ).map_err(storage)?;
                    }
                }
                Ok(())
            },
        )
    }

    pub fn discard_durable_draft(
        &mut self,
        context: &OperationContext,
        draft_id: &str,
        expected_draft_version: i64,
    ) -> Result<CommandCommit, WorkbenchError> {
        validate_uuid(draft_id)?;
        let draft_id = draft_id.to_owned();
        self.execute(
            context,
            format!("discard_durable_draft:{draft_id}:{expected_draft_version}"),
            move |tx, _now| {
                let version: Option<i64> = tx
                    .query_row(
                        "SELECT version FROM durable_drafts WHERE draft_id=?1",
                        [&draft_id],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(storage)?;
                let Some(version) = version else {
                    return Err(error(ErrorCode::NotFound, "draft not found"));
                };
                if version != expected_draft_version {
                    return Err(error(
                        ErrorCode::VersionConflict,
                        format!("draft version is {version}"),
                    ));
                }
                if tx
                    .execute("DELETE FROM durable_drafts WHERE draft_id=?1", [&draft_id])
                    .map_err(storage)?
                    != 1
                {
                    return Err(error(
                        ErrorCode::InvariantViolation,
                        "draft discard changed unexpected row count",
                    ));
                }
                Ok(())
            },
        )
    }

    pub fn rebase_durable_draft(
        &mut self,
        context: &OperationContext,
        draft_id: &str,
        expected_draft_version: i64,
        new_base_version: i64,
    ) -> Result<CommandCommit, WorkbenchError> {
        validate_uuid(draft_id)?;
        if new_base_version < 0 {
            return Err(error(
                ErrorCode::ValidationFailed,
                "new base version cannot be negative",
            ));
        }
        let draft_id = draft_id.to_owned();
        self.execute(
            context,
            format!("rebase_durable_draft:{draft_id}:{expected_draft_version}:{new_base_version}"),
            move |tx, now| {
                let draft: Option<(String, i64, Option<String>)> = tx
                    .query_row(
                        "SELECT aggregate_id,version,pending_operation_id FROM durable_drafts WHERE draft_id=?1",
                        [&draft_id],
                        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                    )
                    .optional()
                    .map_err(storage)?;
                let Some((task_id, version, pending_operation)) = draft else {
                    return Err(error(ErrorCode::NotFound, "draft not found"));
                };
                if version != expected_draft_version {
                    return Err(error(
                        ErrorCode::VersionConflict,
                        format!("draft version is {version}"),
                    ));
                }
                if pending_operation.is_some() {
                    return Err(error(
                        ErrorCode::OperationConflict,
                        "reconcile the pending operation before rebasing",
                    ));
                }
                let current = current_detail_version(tx, &task_id)?;
                if current != new_base_version {
                    return Err(error(
                        ErrorCode::VersionConflict,
                        format!("detail version is {current}"),
                    ));
                }
                tx.execute(
                    "UPDATE durable_drafts SET base_version=?1,state='editing',version=version+1,updated_at=?2 WHERE draft_id=?3",
                    params![new_base_version, now, draft_id],
                )
                .map_err(storage)?;
                Ok(())
            },
        )
    }

    pub fn prepare_detail_save(
        &mut self,
        context: &OperationContext,
        draft_id: &str,
        expected_draft_version: i64,
        task_id: &str,
        base_version: i64,
        payload: &TaskDetailPayload,
    ) -> Result<OperationResultV1, WorkbenchError> {
        validate_uuid(&context.operation_id)?;
        validate_uuid(draft_id)?;
        validate_uuid(task_id)?;
        self.ensure_generation(context)?;
        let payload = normalize_payload(payload)?;
        let canonical = canonical_payload(&payload)?;
        let digest = payload_digest(&canonical);
        let precondition = detail_precondition(&context.store_generation, draft_id, base_version);
        if let Some(receipt) = read_receipt(&self.store.connection, &context.operation_id)? {
            ensure_receipt_binding(&receipt, task_id, &precondition, &digest)?;
            return operation_result(&context.operation_id, &receipt);
        }
        let now = utc_timestamp()?;
        let transaction = self
            .store
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage)?;
        ensure_task_exists(&transaction, task_id)?;
        let draft: Option<(String,i64,String,i64,Option<String>)> = transaction.query_row(
            "SELECT aggregate_id,base_version,payload_digest,version,pending_operation_id FROM durable_drafts WHERE draft_id=?1",
            [draft_id],
            |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?)),
        ).optional().map_err(storage)?;
        let Some((aggregate_id, stored_base, stored_digest, draft_version, pending_operation)) =
            draft
        else {
            return Err(error(ErrorCode::NotFound, "draft not found"));
        };
        if aggregate_id != task_id || stored_base != base_version || stored_digest != digest {
            return Err(error(
                ErrorCode::OperationConflict,
                "save binding differs from durable draft",
            ));
        }
        if draft_version != expected_draft_version {
            return Err(error(
                ErrorCode::VersionConflict,
                format!("draft version is {draft_version}"),
            ));
        }
        if pending_operation.is_some() {
            return Err(error(
                ErrorCode::OperationConflict,
                "draft already has an operation awaiting reconciliation",
            ));
        }
        transaction.execute(
            "INSERT INTO command_receipts (operation_id,actor_id,capability,target_type,target_id,precondition_canonical,payload_digest,outcome,prepared_at) VALUES (?1,'local-ui',?2,'task_detail',?3,?4,?5,'prepared',?6)",
            params![context.operation_id,DETAIL_CAPABILITY,task_id,precondition,digest,now],
        ).map_err(storage)?;
        transaction.execute(
            "UPDATE durable_drafts SET pending_operation_id=?1,pending_payload_canonical=?2,pending_payload_digest=?3,state='pending',version=version+1,updated_at=?4 WHERE draft_id=?5",
            params![context.operation_id,canonical,digest,now,draft_id],
        ).map_err(storage)?;
        bump_commit_seq(&transaction, &now)?;
        transaction.commit().map_err(storage)?;
        Ok(OperationResultV1 {
            operation_id: context.operation_id.clone(),
            status: OperationStatus::Prepared,
            detail_version: None,
            commit_seq: None,
            error_code: None,
            reconcile_after: None,
        })
    }

    pub fn commit_detail_save(
        &mut self,
        context: &OperationContext,
        draft_id: &str,
        task_id: &str,
        base_version: i64,
        payload: &TaskDetailPayload,
    ) -> Result<OperationResultV1, WorkbenchError> {
        self.commit_detail_save_internal(
            context,
            draft_id,
            task_id,
            base_version,
            payload,
            DetailSaveInjection::None,
        )
    }

    fn commit_detail_save_internal(
        &mut self,
        context: &OperationContext,
        draft_id: &str,
        task_id: &str,
        base_version: i64,
        payload: &TaskDetailPayload,
        injection: DetailSaveInjection,
    ) -> Result<OperationResultV1, WorkbenchError> {
        validate_uuid(&context.operation_id)?;
        validate_uuid(draft_id)?;
        validate_uuid(task_id)?;
        self.ensure_generation(context)?;
        let payload = normalize_payload(payload)?;
        let canonical = canonical_payload(&payload)?;
        let digest = payload_digest(&canonical);
        let precondition = detail_precondition(&context.store_generation, draft_id, base_version);
        let receipt = read_receipt(&self.store.connection, &context.operation_id)?
            .ok_or_else(|| error(ErrorCode::NotFound, "prepared operation not found"))?;
        ensure_receipt_binding(&receipt, task_id, &precondition, &digest)?;
        if receipt.outcome != "prepared" {
            return operation_result(&context.operation_id, &receipt);
        }
        let now = utc_timestamp()?;
        let transaction = self
            .store
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage)?;
        let current = current_detail_version(&transaction, task_id)?;
        if current != base_version {
            transaction.execute(
                "UPDATE command_receipts SET outcome='explicit_failed',error_code='version_conflict',finished_at=?1 WHERE operation_id=?2 AND outcome='prepared'",
                params![now,context.operation_id],
            ).map_err(storage)?;
            transaction.execute(
                "UPDATE durable_drafts SET pending_operation_id=NULL,pending_payload_canonical=NULL,pending_payload_digest=NULL,state='editing',version=version+1,updated_at=?1 WHERE draft_id=?2 AND pending_operation_id=?3",
                params![now,draft_id,context.operation_id],
            ).map_err(storage)?;
            bump_commit_seq(&transaction, &now)?;
            transaction.commit().map_err(storage)?;
            return Ok(OperationResultV1 {
                operation_id: context.operation_id.clone(),
                status: OperationStatus::ExplicitFailed,
                detail_version: None,
                commit_seq: None,
                error_code: Some("version_conflict".to_owned()),
                reconcile_after: None,
            });
        }
        let pending: Option<(String,String,String)> = transaction.query_row(
            "SELECT pending_operation_id,pending_payload_canonical,pending_payload_digest FROM durable_drafts WHERE draft_id=?1",
            [draft_id],
            |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?)),
        ).optional().map_err(storage)?;
        let Some((pending_operation, pending_canonical, pending_digest)) = pending else {
            return Err(error(
                ErrorCode::InvariantViolation,
                "prepared operation lost its draft snapshot",
            ));
        };
        if pending_operation != context.operation_id
            || pending_canonical != canonical
            || pending_digest != digest
        {
            return Err(error(
                ErrorCode::OperationConflict,
                "pending draft snapshot differs from operation",
            ));
        }
        let next_version = base_version + 1;
        if base_version == 0 {
            transaction.execute(
                "INSERT INTO task_details (task_id,notes,version,created_at,updated_at) VALUES (?1,?2,1,?3,?3)",
                params![task_id,payload.notes,now],
            ).map_err(storage)?;
        } else if transaction.execute(
            "UPDATE task_details SET notes=?1,version=?2,updated_at=?3 WHERE task_id=?4 AND version=?5",
            params![payload.notes,next_version,now,task_id,base_version],
        ).map_err(storage)? != 1 {
            return Err(error(ErrorCode::VersionConflict, "detail CAS changed before write"));
        }
        inject(injection, DetailSaveInjection::AfterDetail)?;
        transaction
            .execute("DELETE FROM task_detail_links WHERE task_id=?1", [task_id])
            .map_err(storage)?;
        inject(injection, DetailSaveInjection::AfterLinksCleared)?;
        for (index, link) in payload.links.iter().enumerate() {
            transaction.execute(
                "INSERT INTO task_detail_links (id,task_id,label,url,sort_order,created_at,updated_at) VALUES (?1,?2,?3,?4,?5,?6,?6)",
                params![link.id,task_id,link.label,link.url,index as i64,now],
            ).map_err(storage)?;
            inject(injection, DetailSaveInjection::AfterLink(index))?;
        }
        let current_draft_digest: String = transaction
            .query_row(
                "SELECT payload_digest FROM durable_drafts WHERE draft_id=?1",
                [draft_id],
                |row| row.get(0),
            )
            .map_err(storage)?;
        if current_draft_digest == digest {
            transaction
                .execute("DELETE FROM durable_drafts WHERE draft_id=?1", [draft_id])
                .map_err(storage)?;
        } else {
            transaction.execute(
                "UPDATE durable_drafts SET base_version=?1,pending_operation_id=NULL,pending_payload_canonical=NULL,pending_payload_digest=NULL,state='editing',version=version+1,updated_at=?2 WHERE draft_id=?3",
                params![next_version,now,draft_id],
            ).map_err(storage)?;
        }
        bump_commit_seq(&transaction, &now)?;
        let commit_seq: i64 = transaction
            .query_row(
                "SELECT commit_seq FROM store_metadata WHERE id=1",
                [],
                |row| row.get(0),
            )
            .map_err(storage)?;
        inject(injection, DetailSaveInjection::BeforeReceipt)?;
        let result_canonical = format!("{{\"detail_version\":{next_version}}}");
        transaction.execute(
            "UPDATE command_receipts SET outcome='committed',result_canonical=?1,commit_seq=?2,finished_at=?3 WHERE operation_id=?4 AND outcome='prepared'",
            params![result_canonical,commit_seq,now,context.operation_id],
        ).map_err(storage)?;
        transaction.commit().map_err(storage)?;
        if injection == DetailSaveInjection::AfterCommitBeforeAck {
            return Ok(OperationResultV1 {
                operation_id: context.operation_id.clone(),
                status: OperationStatus::ResultUnknown,
                detail_version: None,
                commit_seq: None,
                error_code: None,
                reconcile_after: Some("GetOperationResultV1".to_owned()),
            });
        }
        Ok(OperationResultV1 {
            operation_id: context.operation_id.clone(),
            status: OperationStatus::Committed,
            detail_version: Some(next_version),
            commit_seq: Some(commit_seq),
            error_code: None,
            reconcile_after: None,
        })
    }

    pub fn get_operation_result(
        &self,
        operation_id: &str,
        task_id: &str,
        draft_id: &str,
        base_version: i64,
        payload: &TaskDetailPayload,
    ) -> Result<OperationResultV1, WorkbenchError> {
        validate_uuid(operation_id)?;
        validate_uuid(task_id)?;
        validate_uuid(draft_id)?;
        let normalized = normalize_payload(payload)?;
        let canonical = canonical_payload(&normalized)?;
        let digest = payload_digest(&canonical);
        let generation = self.store_generation()?;
        let precondition = detail_precondition(&generation, draft_id, base_version);
        let Some(receipt) = read_receipt(&self.store.connection, operation_id)? else {
            return Ok(OperationResultV1 {
                operation_id: operation_id.to_owned(),
                status: OperationStatus::NotFound,
                detail_version: None,
                commit_seq: None,
                error_code: None,
                reconcile_after: None,
            });
        };
        ensure_receipt_binding(&receipt, task_id, &precondition, &digest)?;
        operation_result(operation_id, &receipt)
    }

    pub fn get_task_detail(
        &self,
        task_id: &str,
        draft_id: Option<&str>,
    ) -> Result<TaskDetailV1, WorkbenchError> {
        validate_uuid(task_id)?;
        ensure_task_exists_connection(&self.store.connection, task_id)?;
        let detail: Option<(String, i64)> = self
            .store
            .connection
            .query_row(
                "SELECT notes,version FROM task_details WHERE task_id=?1",
                [task_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(storage)?;
        let (notes, version) = detail.unwrap_or_else(|| (String::new(), 0));
        let mut statement = self
            .store
            .connection
            .prepare(
                "SELECT id,label,url FROM task_detail_links WHERE task_id=?1 ORDER BY sort_order",
            )
            .map_err(storage)?;
        let links = statement
            .query_map([task_id], |row| {
                Ok(DetailLink {
                    id: row.get(0)?,
                    label: row.get(1)?,
                    url: row.get(2)?,
                })
            })
            .map_err(storage)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(storage)?;
        let draft = match draft_id {
            Some(draft_id) => read_draft(&self.store.connection, draft_id)?
                .map(|draft| {
                    if draft.task_id != task_id {
                        Err(error(
                            ErrorCode::OperationConflict,
                            "draft belongs to another task",
                        ))
                    } else {
                        Ok(draft)
                    }
                })
                .transpose()?,
            None => None,
        };
        let read_boundary = self
            .store
            .connection
            .query_row(
                "SELECT commit_seq FROM store_metadata WHERE id=1",
                [],
                |row| row.get(0),
            )
            .map_err(storage)?;
        Ok(TaskDetailV1 {
            task_id: task_id.to_owned(),
            version,
            notes,
            links,
            draft,
            read_boundary,
        })
    }

    pub fn get_task_detail_for_edit(&self, task_id: &str) -> Result<TaskDetailV1, WorkbenchError> {
        validate_uuid(task_id)?;
        let draft_id: Option<String> = self
            .store
            .connection
            .query_row(
                "SELECT draft_id FROM durable_drafts WHERE aggregate_type='task_detail' AND aggregate_id=?1 ORDER BY updated_at DESC,draft_id LIMIT 1",
                [task_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(storage)?;
        self.get_task_detail(task_id, draft_id.as_deref())
    }

    fn ensure_generation(&self, context: &OperationContext) -> Result<(), WorkbenchError> {
        let actual = self.store_generation()?;
        if actual != context.store_generation {
            return Err(error(
                ErrorCode::StoreGenerationMismatch,
                "store generation does not match",
            ));
        }
        Ok(())
    }

    #[cfg(test)]
    fn commit_detail_save_with_injection(
        &mut self,
        context: &OperationContext,
        draft_id: &str,
        task_id: &str,
        base_version: i64,
        payload: &TaskDetailPayload,
        injection: DetailSaveInjection,
    ) -> Result<OperationResultV1, WorkbenchError> {
        self.commit_detail_save_internal(
            context,
            draft_id,
            task_id,
            base_version,
            payload,
            injection,
        )
    }
}

fn normalize_payload(payload: &TaskDetailPayload) -> Result<TaskDetailPayload, WorkbenchError> {
    let notes = payload.notes.replace("\r\n", "\n").replace('\r', "\n");
    let mut ids = HashSet::new();
    let mut links = Vec::with_capacity(payload.links.len());
    for link in &payload.links {
        validate_uuid(&link.id)?;
        if !ids.insert(link.id.as_str()) {
            return Err(error(
                ErrorCode::ValidationFailed,
                "detail link IDs must be unique",
            ));
        }
        let url = link.url.trim().to_owned();
        if !valid_url(&url) {
            return Err(error(
                ErrorCode::ValidationFailed,
                "detail links require an absolute http/https URL",
            ));
        }
        let label = link.label.as_ref().and_then(|label| {
            let label = label.trim().to_owned();
            (!label.is_empty()).then_some(label)
        });
        links.push(DetailLink {
            id: link.id.clone(),
            label,
            url,
        });
    }
    Ok(TaskDetailPayload { notes, links })
}

fn valid_url(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    (lower.starts_with("https://") || lower.starts_with("http://"))
        && value
            .split_once("://")
            .is_some_and(|(_, rest)| !rest.is_empty() && !rest.chars().any(char::is_whitespace))
}

fn canonical_payload(payload: &TaskDetailPayload) -> Result<String, WorkbenchError> {
    serde_json::to_string(payload).map_err(storage)
}

fn payload_digest(canonical: &str) -> String {
    format!("{:x}", Sha256::digest(canonical.as_bytes()))
}

fn detail_precondition(generation: &str, draft_id: &str, base_version: i64) -> String {
    format!("store_generation={generation};draft_id={draft_id};base_version={base_version}")
}

fn validate_uuid(value: &str) -> Result<(), WorkbenchError> {
    let uuid = Uuid::parse_str(value)
        .map_err(|_| error(ErrorCode::ValidationFailed, "ID must be a canonical UUID"))?;
    if uuid.is_nil() || uuid.hyphenated().to_string() != value.to_ascii_lowercase() {
        return Err(error(
            ErrorCode::ValidationFailed,
            "ID must be a non-nil canonical UUID",
        ));
    }
    Ok(())
}

fn ensure_task_exists(tx: &Transaction<'_>, task_id: &str) -> Result<(), WorkbenchError> {
    let exists: i64 = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM tasks WHERE id=?1)",
            [task_id],
            |row| row.get(0),
        )
        .map_err(storage)?;
    if exists != 1 {
        return Err(error(ErrorCode::NotFound, "task not found"));
    }
    Ok(())
}

fn ensure_task_exists_connection(
    connection: &rusqlite::Connection,
    task_id: &str,
) -> Result<(), WorkbenchError> {
    let exists: i64 = connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM tasks WHERE id=?1)",
            [task_id],
            |row| row.get(0),
        )
        .map_err(storage)?;
    if exists != 1 {
        return Err(error(ErrorCode::NotFound, "task not found"));
    }
    Ok(())
}

fn current_detail_version(tx: &Transaction<'_>, task_id: &str) -> Result<i64, WorkbenchError> {
    tx.query_row(
        "SELECT version FROM task_details WHERE task_id=?1",
        [task_id],
        |row| row.get(0),
    )
    .optional()
    .map(|value| value.unwrap_or(0))
    .map_err(storage)
}

fn bump_commit_seq(tx: &Transaction<'_>, now: &str) -> Result<(), WorkbenchError> {
    if tx
        .execute(
            "UPDATE store_metadata SET commit_seq=commit_seq+1,updated_at=?1 WHERE id=1",
            [now],
        )
        .map_err(storage)?
        != 1
    {
        return Err(error(
            ErrorCode::InvariantViolation,
            "store metadata row missing",
        ));
    }
    Ok(())
}

fn read_receipt(
    connection: &rusqlite::Connection,
    operation_id: &str,
) -> Result<Option<ReceiptRow>, WorkbenchError> {
    connection.query_row(
        "SELECT capability,target_type,target_id,precondition_canonical,payload_digest,outcome,result_canonical,error_code,commit_seq FROM command_receipts WHERE operation_id=?1",
        [operation_id],
        |row| Ok(ReceiptRow { capability: row.get(0)?, target_type: row.get(1)?, target_id: row.get(2)?, precondition: row.get(3)?, payload_digest: row.get(4)?, outcome: row.get(5)?, result_canonical: row.get(6)?, error_code: row.get(7)?, commit_seq: row.get(8)? }),
    ).optional().map_err(storage)
}

fn ensure_receipt_binding(
    receipt: &ReceiptRow,
    task_id: &str,
    precondition: &str,
    digest: &str,
) -> Result<(), WorkbenchError> {
    if receipt.capability != DETAIL_CAPABILITY
        || receipt.target_type.as_deref() != Some("task_detail")
        || receipt.target_id.as_deref() != Some(task_id)
        || receipt.precondition != precondition
        || receipt.payload_digest != digest
    {
        return Err(error(
            ErrorCode::OperationConflict,
            "operation is bound to another object, base version, or payload",
        ));
    }
    Ok(())
}

fn operation_result(
    operation_id: &str,
    receipt: &ReceiptRow,
) -> Result<OperationResultV1, WorkbenchError> {
    match receipt.outcome.as_str() {
        "prepared" => Ok(OperationResultV1 {
            operation_id: operation_id.to_owned(),
            status: OperationStatus::Prepared,
            detail_version: None,
            commit_seq: None,
            error_code: None,
            reconcile_after: None,
        }),
        "committed" => {
            let result = receipt.result_canonical.as_ref().ok_or_else(|| {
                error(
                    ErrorCode::InvariantViolation,
                    "committed receipt lacks result",
                )
            })?;
            let value: serde_json::Value = serde_json::from_str(result).map_err(storage)?;
            let version = value
                .get("detail_version")
                .and_then(|value| value.as_i64())
                .ok_or_else(|| {
                    error(
                        ErrorCode::InvariantViolation,
                        "committed receipt has invalid result",
                    )
                })?;
            Ok(OperationResultV1 {
                operation_id: operation_id.to_owned(),
                status: OperationStatus::Committed,
                detail_version: Some(version),
                commit_seq: receipt.commit_seq,
                error_code: None,
                reconcile_after: None,
            })
        }
        "explicit_failed" => Ok(OperationResultV1 {
            operation_id: operation_id.to_owned(),
            status: OperationStatus::ExplicitFailed,
            detail_version: None,
            commit_seq: None,
            error_code: receipt.error_code.clone(),
            reconcile_after: None,
        }),
        _ => Err(error(
            ErrorCode::InvariantViolation,
            "receipt has unknown outcome",
        )),
    }
}

fn read_draft(
    connection: &rusqlite::Connection,
    draft_id: &str,
) -> Result<Option<DurableDraftV1>, WorkbenchError> {
    validate_uuid(draft_id)?;
    connection.query_row(
        "SELECT aggregate_id,base_version,payload_canonical,pending_operation_id,pending_payload_canonical,state,version FROM durable_drafts WHERE draft_id=?1",
        [draft_id],
        |row| {
            let payload: String = row.get(2)?;
            let pending_payload: Option<String> = row.get(4)?;
            Ok((row.get::<_,String>(0)?,row.get::<_,i64>(1)?,payload,row.get::<_,Option<String>>(3)?,pending_payload,row.get::<_,String>(5)?,row.get::<_,i64>(6)?))
        },
    ).optional().map_err(storage)?.map(|(task_id,base_version,payload,pending_operation_id,pending_payload,state,version)| {
        Ok(DurableDraftV1 {
            draft_id: draft_id.to_owned(), task_id, base_version,
            payload: serde_json::from_str(&payload).map_err(storage)?,
            pending_operation_id,
            pending_payload: pending_payload.map(|payload| serde_json::from_str(&payload).map_err(storage)).transpose()?,
            state, version,
        })
    }).transpose()
}

fn inject(
    configured: DetailSaveInjection,
    current: DetailSaveInjection,
) -> Result<(), WorkbenchError> {
    if configured == current {
        return Err(error(
            ErrorCode::StorageUnavailable,
            format!("injected detail save barrier: {current:?}"),
        ));
    }
    Ok(())
}

fn error(code: ErrorCode, detail: impl Into<String>) -> WorkbenchError {
    WorkbenchError::new(code, detail)
}

fn storage(detail: impl std::fmt::Display) -> WorkbenchError {
    WorkbenchError::new(ErrorCode::StorageUnavailable, detail.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::domain::{Priority, TaskDraft, TaskStatus};
    use crate::data::store::{StoreBootstrap, TestStoreRoot};

    fn id(value: u128) -> String {
        Uuid::from_u128(0x50000000000040008000000000000000 + value)
            .hyphenated()
            .to_string()
    }

    fn context(service: &D2Service, value: u128) -> OperationContext {
        OperationContext {
            operation_id: Uuid::from_u128(0xa0000000000040008000000000000000 + value)
                .hyphenated()
                .to_string(),
            store_generation: service.store_generation().unwrap(),
        }
    }

    fn fixture(value: u128) -> (TestStoreRoot, D2Service, String) {
        let root = TestStoreRoot::new();
        let store = StoreBootstrap::open_for_test(&root).unwrap();
        let mut service = D2Service::from_store(store);
        let task_id = id(value);
        let task = TaskDraft {
            id: task_id.clone(),
            title: "详情测试任务".to_owned(),
            status: TaskStatus::Todo,
            priority: Priority::Normal,
            time_plan: crate::data::domain::TimePlan::default(),
            next_action: None,
            project_id: None,
            area_id: None,
            task_type_id: None,
        };
        service
            .create_task(&context(&service, value), &task)
            .unwrap();
        (root, service, task_id)
    }

    fn payload(value: u128, notes: &str) -> TaskDetailPayload {
        TaskDetailPayload {
            notes: notes.to_owned(),
            links: vec![
                DetailLink {
                    id: id(1000 + value),
                    label: Some("  资料 A  ".to_owned()),
                    url: "https://example.com/a".to_owned(),
                },
                DetailLink {
                    id: id(2000 + value),
                    label: None,
                    url: "https://example.com/b".to_owned(),
                },
            ],
        }
    }

    fn save_first_detail(
        service: &mut D2Service,
        task_id: &str,
        seed: u128,
        content: &TaskDetailPayload,
    ) -> (String, OperationContext) {
        let draft_id = id(3000 + seed);
        service
            .save_durable_draft(
                &context(service, 4000 + seed),
                &draft_id,
                task_id,
                None,
                0,
                content,
            )
            .unwrap();
        let save = context(service, 5000 + seed);
        assert_eq!(
            service
                .prepare_detail_save(&save, &draft_id, 1, task_id, 0, content)
                .unwrap()
                .status,
            OperationStatus::Prepared
        );
        assert_eq!(
            service
                .commit_detail_save(&save, &draft_id, task_id, 0, content)
                .unwrap()
                .status,
            OperationStatus::Committed
        );
        (draft_id, save)
    }

    #[test]
    fn draft_survives_restart_completion_and_archive_until_explicit_discard() {
        let (root, mut service, task_id) = fixture(1);
        let draft_id = id(10);
        let content = payload(1, "尚未显式保存");
        service
            .save_durable_draft(
                &context(&service, 10),
                &draft_id,
                &task_id,
                None,
                0,
                &content,
            )
            .unwrap();
        drop(service);

        let mut reopened = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        let restored = reopened.get_task_detail(&task_id, Some(&draft_id)).unwrap();
        assert_eq!(restored.version, 0);
        assert_eq!(
            restored.draft.as_ref().unwrap().payload.notes,
            "尚未显式保存"
        );
        reopened
            .complete_task(&context(&reopened, 11), &task_id, 1)
            .unwrap();
        assert!(reopened
            .get_task_detail(&task_id, Some(&draft_id))
            .unwrap()
            .draft
            .is_some());
        reopened
            .archive_task(&context(&reopened, 12), &task_id, 2)
            .unwrap();
        assert!(reopened
            .get_task_detail(&task_id, Some(&draft_id))
            .unwrap()
            .draft
            .is_some());
        reopened
            .discard_durable_draft(&context(&reopened, 13), &draft_id, 1)
            .unwrap();
        assert!(reopened
            .get_task_detail(&task_id, Some(&draft_id))
            .unwrap()
            .draft
            .is_none());
    }

    #[test]
    fn explicit_save_is_atomic_ordered_idempotent_and_persistent() {
        let (root, mut service, task_id) = fixture(20);
        let content = payload(20, "第一版\r\n长期备注");
        let (draft_id, operation) = save_first_detail(&mut service, &task_id, 20, &content);
        let detail = service.get_task_detail(&task_id, Some(&draft_id)).unwrap();
        assert_eq!(detail.version, 1);
        assert_eq!(detail.notes, "第一版\n长期备注");
        assert_eq!(detail.links[0].label.as_deref(), Some("资料 A"));
        assert!(detail.draft.is_none());
        let replay = service
            .commit_detail_save(&operation, &draft_id, &task_id, 0, &content)
            .unwrap();
        assert_eq!(replay.status, OperationStatus::Committed);
        assert_eq!(replay.detail_version, Some(1));
        assert_eq!(service.get_task_detail(&task_id, None).unwrap().version, 1);

        let changed = payload(20, "不同内容");
        let before: i64 = service
            .store
            .connection
            .query_row("SELECT commit_seq FROM store_metadata", [], |row| {
                row.get(0)
            })
            .unwrap();
        let conflict = service
            .commit_detail_save(&operation, &draft_id, &task_id, 0, &changed)
            .unwrap_err();
        assert_eq!(conflict.code, ErrorCode::OperationConflict);
        let other_object = service
            .commit_detail_save(&operation, &draft_id, &id(99999), 0, &content)
            .unwrap_err();
        assert_eq!(other_object.code, ErrorCode::OperationConflict);
        assert_eq!(
            service
                .store
                .connection
                .query_row("SELECT commit_seq FROM store_metadata", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            before
        );
        drop(service);

        let reopened = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        let reconciled = reopened
            .get_operation_result(&operation.operation_id, &task_id, &draft_id, 0, &content)
            .unwrap();
        assert_eq!(reconciled.status, OperationStatus::Committed);
        assert_eq!(reconciled.detail_version, Some(1));
    }

    #[test]
    fn prepared_receipt_survives_restart_and_same_identity_can_finish() {
        let (root, mut service, task_id) = fixture(40);
        let content = payload(40, "prepare 后重启");
        let draft_id = id(3040);
        service
            .save_durable_draft(
                &context(&service, 4040),
                &draft_id,
                &task_id,
                None,
                0,
                &content,
            )
            .unwrap();
        let operation = context(&service, 5040);
        service
            .prepare_detail_save(&operation, &draft_id, 1, &task_id, 0, &content)
            .unwrap();
        drop(service);

        let mut reopened = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        assert_eq!(
            reopened
                .get_operation_result(&operation.operation_id, &task_id, &draft_id, 0, &content,)
                .unwrap()
                .status,
            OperationStatus::Prepared
        );
        assert_eq!(
            reopened
                .commit_detail_save(&operation, &draft_id, &task_id, 0, &content)
                .unwrap()
                .status,
            OperationStatus::Committed
        );
        assert_eq!(reopened.get_task_detail(&task_id, None).unwrap().version, 1);
    }

    #[test]
    fn every_aggregate_failure_rolls_back_notes_links_draft_and_receipt_terminal() {
        for (case, injection) in [
            (1_u128, DetailSaveInjection::AfterDetail),
            (2, DetailSaveInjection::AfterLinksCleared),
            (3, DetailSaveInjection::AfterLink(0)),
            (4, DetailSaveInjection::BeforeReceipt),
        ] {
            let (_root, mut service, task_id) = fixture(100 + case);
            let initial = payload(100 + case, "旧成功内容");
            save_first_detail(&mut service, &task_id, 100 + case, &initial);
            let next = payload(200 + case, "新内容不得部分提交");
            let draft_id = id(6000 + case);
            service
                .save_durable_draft(
                    &context(&service, 6100 + case),
                    &draft_id,
                    &task_id,
                    None,
                    1,
                    &next,
                )
                .unwrap();
            let operation = context(&service, 6200 + case);
            service
                .prepare_detail_save(&operation, &draft_id, 1, &task_id, 1, &next)
                .unwrap();
            let failure = service
                .commit_detail_save_with_injection(
                    &operation, &draft_id, &task_id, 1, &next, injection,
                )
                .unwrap_err();
            assert_eq!(failure.code, ErrorCode::StorageUnavailable, "case {case}");
            let after = service.get_task_detail(&task_id, Some(&draft_id)).unwrap();
            assert_eq!(after.version, 1);
            assert_eq!(after.notes, "旧成功内容");
            assert_eq!(after.links, normalize_payload(&initial).unwrap().links);
            assert_eq!(after.draft.unwrap().state, "pending");
            assert_eq!(
                service
                    .get_operation_result(&operation.operation_id, &task_id, &draft_id, 1, &next)
                    .unwrap()
                    .status,
                OperationStatus::Prepared
            );
            assert_eq!(
                service
                    .commit_detail_save(&operation, &draft_id, &task_id, 1, &next)
                    .unwrap()
                    .status,
                OperationStatus::Committed
            );
            assert_eq!(
                service.get_task_detail(&task_id, None).unwrap().notes,
                "新内容不得部分提交"
            );
        }
    }

    #[test]
    fn concurrent_drafts_preserve_latest_success_and_losing_content() {
        let (root, mut service, task_id) = fixture(300);
        let initial = payload(300, "基础版");
        save_first_detail(&mut service, &task_id, 300, &initial);
        let left = payload(301, "窗口 A 成功内容");
        let right = payload(302, "窗口 B 冲突草稿");
        let left_draft = id(7001);
        let right_draft = id(7002);
        service
            .save_durable_draft(
                &context(&service, 7101),
                &left_draft,
                &task_id,
                None,
                1,
                &left,
            )
            .unwrap();
        service
            .save_durable_draft(
                &context(&service, 7102),
                &right_draft,
                &task_id,
                None,
                1,
                &right,
            )
            .unwrap();
        let left_operation = context(&service, 7201);
        let right_operation = context(&service, 7202);
        service
            .prepare_detail_save(&left_operation, &left_draft, 1, &task_id, 1, &left)
            .unwrap();
        service
            .prepare_detail_save(&right_operation, &right_draft, 1, &task_id, 1, &right)
            .unwrap();
        assert_eq!(
            service
                .commit_detail_save(&left_operation, &left_draft, &task_id, 1, &left)
                .unwrap()
                .status,
            OperationStatus::Committed
        );
        let failed = service
            .commit_detail_save(&right_operation, &right_draft, &task_id, 1, &right)
            .unwrap();
        assert_eq!(failed.status, OperationStatus::ExplicitFailed);
        assert_eq!(failed.error_code.as_deref(), Some("version_conflict"));
        let view = service
            .get_task_detail(&task_id, Some(&right_draft))
            .unwrap();
        assert_eq!(view.version, 2);
        assert_eq!(view.notes, "窗口 A 成功内容");
        assert_eq!(view.draft.unwrap().payload.notes, "窗口 B 冲突草稿");
        drop(service);
        let reopened = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        assert_eq!(
            reopened
                .get_operation_result(
                    &right_operation.operation_id,
                    &task_id,
                    &right_draft,
                    1,
                    &right
                )
                .unwrap()
                .status,
            OperationStatus::ExplicitFailed
        );
        let restored = reopened
            .get_task_detail(&task_id, Some(&right_draft))
            .unwrap();
        assert_eq!(restored.notes, "窗口 A 成功内容");
        assert_eq!(restored.draft.unwrap().payload.notes, "窗口 B 冲突草稿");
    }

    #[test]
    fn lost_ack_is_unknown_until_restart_reconciliation_finds_committed_receipt() {
        let (root, mut service, task_id) = fixture(400);
        let content = payload(400, "已提交但回包丢失");
        let draft_id = id(8001);
        service
            .save_durable_draft(
                &context(&service, 8101),
                &draft_id,
                &task_id,
                None,
                0,
                &content,
            )
            .unwrap();
        let operation = context(&service, 8201);
        service
            .prepare_detail_save(&operation, &draft_id, 1, &task_id, 0, &content)
            .unwrap();
        let observed = service
            .commit_detail_save_with_injection(
                &operation,
                &draft_id,
                &task_id,
                0,
                &content,
                DetailSaveInjection::AfterCommitBeforeAck,
            )
            .unwrap();
        assert_eq!(observed.status, OperationStatus::ResultUnknown);
        assert_eq!(
            observed.reconcile_after.as_deref(),
            Some("GetOperationResultV1")
        );
        drop(service);
        let reopened = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        let result = reopened
            .get_operation_result(&operation.operation_id, &task_id, &draft_id, 0, &content)
            .unwrap();
        assert_eq!(result.status, OperationStatus::Committed);
        assert_eq!(result.detail_version, Some(1));
        assert_eq!(
            reopened
                .get_task_detail(&task_id, Some(&draft_id))
                .unwrap()
                .notes,
            "已提交但回包丢失"
        );
    }

    #[test]
    fn explicit_rebase_preserves_conflicting_draft_and_allows_a_new_save() {
        let (_root, mut service, task_id) = fixture(450);
        let initial = payload(450, "基础成功版");
        save_first_detail(&mut service, &task_id, 450, &initial);
        let winner = payload(451, "窗口 A");
        let loser = payload(452, "窗口 B 需要 rebase");
        let winner_draft = id(8451);
        let loser_draft = id(8452);
        for (value, draft_id, content) in [
            (8501_u128, &winner_draft, &winner),
            (8502_u128, &loser_draft, &loser),
        ] {
            service
                .save_durable_draft(
                    &context(&service, value),
                    draft_id,
                    &task_id,
                    None,
                    1,
                    content,
                )
                .unwrap();
        }
        let winner_operation = context(&service, 8601);
        let loser_operation = context(&service, 8602);
        service
            .prepare_detail_save(&winner_operation, &winner_draft, 1, &task_id, 1, &winner)
            .unwrap();
        service
            .prepare_detail_save(&loser_operation, &loser_draft, 1, &task_id, 1, &loser)
            .unwrap();
        service
            .commit_detail_save(&winner_operation, &winner_draft, &task_id, 1, &winner)
            .unwrap();
        assert_eq!(
            service
                .commit_detail_save(&loser_operation, &loser_draft, &task_id, 1, &loser)
                .unwrap()
                .status,
            OperationStatus::ExplicitFailed
        );
        service
            .rebase_durable_draft(&context(&service, 8701), &loser_draft, 3, 2)
            .unwrap();
        let retry = context(&service, 8702);
        service
            .prepare_detail_save(&retry, &loser_draft, 4, &task_id, 2, &loser)
            .unwrap();
        assert_eq!(
            service
                .commit_detail_save(&retry, &loser_draft, &task_id, 2, &loser)
                .unwrap()
                .status,
            OperationStatus::Committed
        );
        let final_detail = service.get_task_detail(&task_id, None).unwrap();
        assert_eq!(final_detail.version, 3);
        assert_eq!(final_detail.notes, "窗口 B 需要 rebase");
    }

    #[test]
    fn editing_after_prepare_keeps_unknown_snapshot_separate_and_rebases_new_draft() {
        let (_root, mut service, task_id) = fixture(500);
        let submitted = payload(500, "已派发快照");
        let later = payload(501, "派发后继续输入");
        let draft_id = id(9001);
        service
            .save_durable_draft(
                &context(&service, 9101),
                &draft_id,
                &task_id,
                None,
                0,
                &submitted,
            )
            .unwrap();
        let operation = context(&service, 9201);
        service
            .prepare_detail_save(&operation, &draft_id, 1, &task_id, 0, &submitted)
            .unwrap();
        service
            .save_durable_draft(
                &context(&service, 9102),
                &draft_id,
                &task_id,
                Some(2),
                0,
                &later,
            )
            .unwrap();
        let before = service
            .get_task_detail(&task_id, Some(&draft_id))
            .unwrap()
            .draft
            .unwrap();
        assert_eq!(before.state, "reconcile_required");
        assert_eq!(before.payload.notes, "派发后继续输入");
        assert_eq!(before.pending_payload.unwrap().notes, "已派发快照");
        service
            .commit_detail_save(&operation, &draft_id, &task_id, 0, &submitted)
            .unwrap();
        let after = service.get_task_detail(&task_id, Some(&draft_id)).unwrap();
        assert_eq!(after.notes, "已派发快照");
        let draft = after.draft.unwrap();
        assert_eq!(draft.base_version, 1);
        assert_eq!(draft.state, "editing");
        assert_eq!(draft.payload.notes, "派发后继续输入");
        assert!(draft.pending_operation_id.is_none());
    }
}
