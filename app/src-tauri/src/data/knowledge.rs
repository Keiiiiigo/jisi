use crate::data::detail::OperationStatus;
use crate::data::domain::{CommandCommit, D2Service, OperationContext};
use crate::data::error::{ErrorCode, WorkbenchError};
use crate::data::idea_attachments::{
    parse_image_asset_url, verify_image_asset, IMAGE_ASSET_SCHEME,
};
use crate::data::store::utc_timestamp;
use rusqlite::{params, OptionalExtension, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use uuid::Uuid;

const KNOWLEDGE_CAPABILITY: &str = "SaveKnowledgeCardV1";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeLink {
    pub id: String,
    pub label: Option<String>,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KnowledgeRelationType {
    Task,
    Project,
}

impl KnowledgeRelationType {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Task => "task",
            Self::Project => "project",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeRelation {
    pub id: String,
    pub target_type: KnowledgeRelationType,
    pub target_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgePayload {
    pub title: String,
    pub body: String,
    pub links: Vec<KnowledgeLink>,
    pub tags: Vec<String>,
    pub relations: Vec<KnowledgeRelation>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeDraftV1 {
    pub draft_id: String,
    pub card_id: String,
    pub base_version: i64,
    pub payload: KnowledgePayload,
    pub pending_operation_id: Option<String>,
    pub pending_payload: Option<KnowledgePayload>,
    pub state: String,
    pub version: i64,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeCardSummary {
    pub id: String,
    pub title: String,
    pub body_preview: String,
    pub tags: Vec<String>,
    pub archived: bool,
    pub version: i64,
    pub has_draft: bool,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeDraftSummary {
    pub card_id: String,
    pub draft_id: String,
    pub title: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeListV1 {
    pub cards: Vec<KnowledgeCardSummary>,
    pub unsaved_drafts: Vec<KnowledgeDraftSummary>,
    pub search_mode: String,
    pub read_boundary: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeCardV1 {
    pub card_id: String,
    pub version: i64,
    pub title: String,
    pub body: String,
    pub links: Vec<KnowledgeLink>,
    pub tags: Vec<String>,
    pub relations: Vec<KnowledgeRelation>,
    pub archived: bool,
    pub draft: Option<KnowledgeDraftV1>,
    pub read_boundary: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeOperationResultV1 {
    pub operation_id: String,
    pub status: OperationStatus,
    pub knowledge_version: Option<i64>,
    pub commit_seq: Option<i64>,
    pub error_code: Option<String>,
    pub reconcile_after: Option<String>,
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
    pub fn list_knowledge_cards(
        &self,
        query: Option<&str>,
        archived: bool,
    ) -> Result<KnowledgeListV1, WorkbenchError> {
        let normalized_query = query.unwrap_or_default().trim().to_lowercase();
        let escaped_query = normalized_query
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_");
        let pattern = format!("%{escaped_query}%");
        let mut statement = self.store.connection.prepare(
            "SELECT c.id,c.title,c.body,c.archived_at,c.version,c.updated_at, \
                    EXISTS(SELECT 1 FROM knowledge_drafts d WHERE d.card_id=c.id) \
             FROM knowledge_cards c \
             WHERE c.trashed_at IS NULL AND ((?1=1 AND c.archived_at IS NOT NULL) OR (?1=0 AND c.archived_at IS NULL)) \
               AND (?2='' OR lower(c.title) LIKE ?3 ESCAPE '\\' OR lower(c.body) LIKE ?3 ESCAPE '\\' \
                    OR EXISTS(SELECT 1 FROM knowledge_card_links l WHERE l.card_id=c.id AND (lower(l.url) LIKE ?3 ESCAPE '\\' OR lower(coalesce(l.label,'')) LIKE ?3 ESCAPE '\\')) \
                    OR EXISTS(SELECT 1 FROM knowledge_card_tags t WHERE t.card_id=c.id AND lower(t.tag) LIKE ?3 ESCAPE '\\')) \
             ORDER BY c.updated_at DESC,c.id",
        ).map_err(storage)?;
        let rows = statement
            .query_map(
                params![i64::from(archived), normalized_query, pattern],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, i64>(4)?,
                        row.get::<_, String>(5)?,
                        row.get::<_, i64>(6)? != 0,
                    ))
                },
            )
            .map_err(storage)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(storage)?;
        let mut cards = Vec::with_capacity(rows.len());
        for (id, title, body, archived_at, version, updated_at, has_draft) in rows {
            cards.push(KnowledgeCardSummary {
                tags: read_tags(&self.store.connection, &id)?,
                id,
                title,
                body_preview: body.chars().take(120).collect(),
                archived: archived_at.is_some(),
                version,
                has_draft,
                updated_at,
            });
        }
        let mut drafts_statement = self.store.connection.prepare(
            "SELECT d.card_id,d.draft_id,d.payload_canonical,d.updated_at FROM knowledge_drafts d \
             WHERE NOT EXISTS(SELECT 1 FROM knowledge_cards c WHERE c.id=d.card_id) ORDER BY d.updated_at DESC",
        ).map_err(storage)?;
        let unsaved_drafts = drafts_statement
            .query_map([], |row| {
                let canonical: String = row.get(2)?;
                let payload: KnowledgePayload =
                    serde_json::from_str(&canonical).map_err(|error| {
                        rusqlite::Error::FromSqlConversionFailure(
                            canonical.len(),
                            rusqlite::types::Type::Text,
                            Box::new(error),
                        )
                    })?;
                Ok(KnowledgeDraftSummary {
                    card_id: row.get(0)?,
                    draft_id: row.get(1)?,
                    title: if payload.title.trim().is_empty() {
                        "未命名草稿".to_owned()
                    } else {
                        payload.title
                    },
                    updated_at: row.get(3)?,
                })
            })
            .map_err(storage)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(storage)?;
        let read_boundary = self
            .store
            .connection
            .query_row(
                "SELECT commit_seq FROM store_metadata WHERE id=1",
                [],
                |row| row.get(0),
            )
            .map_err(storage)?;
        Ok(KnowledgeListV1 {
            cards,
            unsaved_drafts,
            search_mode: "authoritative_source_fallback".to_owned(),
            read_boundary,
        })
    }

    pub fn get_knowledge_card_for_edit(
        &self,
        card_id: &str,
    ) -> Result<KnowledgeCardV1, WorkbenchError> {
        validate_uuid(card_id)?;
        let card: Option<(String, String, Option<String>, i64)> = self
            .store
            .connection
            .query_row(
                "SELECT title,body,archived_at,version FROM knowledge_cards WHERE id=?1 AND trashed_at IS NULL",
                [card_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()
            .map_err(storage)?;
        let draft = read_draft_for_card(&self.store.connection, card_id)?;
        if card.is_none() && draft.is_none() {
            return Err(error(ErrorCode::NotFound, "knowledge card not found"));
        }
        let (title, body, archived_at, version) =
            card.unwrap_or_else(|| (String::new(), String::new(), None, 0));
        let read_boundary = self
            .store
            .connection
            .query_row(
                "SELECT commit_seq FROM store_metadata WHERE id=1",
                [],
                |row| row.get(0),
            )
            .map_err(storage)?;
        Ok(KnowledgeCardV1 {
            card_id: card_id.to_owned(),
            version,
            title,
            body,
            links: if version == 0 {
                vec![]
            } else {
                read_links(&self.store.connection, card_id)?
            },
            tags: if version == 0 {
                vec![]
            } else {
                read_tags(&self.store.connection, card_id)?
            },
            relations: if version == 0 {
                vec![]
            } else {
                read_relations(&self.store.connection, card_id)?
            },
            archived: archived_at.is_some(),
            draft,
            read_boundary,
        })
    }

    pub fn save_knowledge_draft(
        &mut self,
        context: &OperationContext,
        draft_id: &str,
        card_id: &str,
        expected_draft_version: Option<i64>,
        base_version: i64,
        payload: &KnowledgePayload,
    ) -> Result<CommandCommit, WorkbenchError> {
        validate_uuid(draft_id)?;
        validate_uuid(card_id)?;
        let normalized = normalize_payload(payload, false)?;
        let canonical = canonical_payload(&normalized)?;
        let digest = payload_digest(&canonical);
        let draft_id = draft_id.to_owned();
        let card_id = card_id.to_owned();
        self.execute(
            context,
            format!("save_knowledge_draft:{draft_id}:{card_id}:{expected_draft_version:?}:{base_version}:{digest}"),
            move |tx, now| {
                ensure_card_version(tx, &card_id, base_version)?;
                let existing: Option<(String, i64, Option<String>, i64)> = tx.query_row(
                    "SELECT card_id,base_version,pending_operation_id,version FROM knowledge_drafts WHERE draft_id=?1",
                    [&draft_id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                ).optional().map_err(storage)?;
                match existing {
                    None => {
                        if expected_draft_version.is_some() {
                            return Err(error(ErrorCode::NotFound, "knowledge draft not found"));
                        }
                        tx.execute(
                            "INSERT INTO knowledge_drafts (draft_id,card_id,base_version,payload_canonical,payload_digest,state,version,created_at,updated_at) VALUES (?1,?2,?3,?4,?5,'editing',1,?6,?6)",
                            params![draft_id,card_id,base_version,canonical,digest,now],
                        ).map_err(storage)?;
                    }
                    Some((stored_card, stored_base, pending, version)) => {
                        if stored_card != card_id || stored_base != base_version {
                            return Err(error(ErrorCode::OperationConflict, "knowledge draft binding differs"));
                        }
                        if expected_draft_version != Some(version) {
                            return Err(error(ErrorCode::VersionConflict, format!("knowledge draft version is {version}")));
                        }
                        let state = if pending.is_some() { "reconcile_required" } else { "editing" };
                        tx.execute(
                            "UPDATE knowledge_drafts SET payload_canonical=?1,payload_digest=?2,state=?3,version=version+1,updated_at=?4 WHERE draft_id=?5",
                            params![canonical,digest,state,now,draft_id],
                        ).map_err(storage)?;
                    }
                }
                Ok(())
            },
        )
    }

    pub fn discard_knowledge_draft(
        &mut self,
        context: &OperationContext,
        draft_id: &str,
        expected_draft_version: i64,
    ) -> Result<CommandCommit, WorkbenchError> {
        validate_uuid(draft_id)?;
        let draft_id = draft_id.to_owned();
        self.execute(context, format!("discard_knowledge_draft:{draft_id}:{expected_draft_version}"), move |tx, _| {
            let pending: Option<Option<String>> = tx.query_row(
                "SELECT pending_operation_id FROM knowledge_drafts WHERE draft_id=?1 AND version=?2",
                params![draft_id,expected_draft_version],
                |row| row.get(0),
            ).optional().map_err(storage)?;
            match pending {
                None => return Err(error(ErrorCode::VersionConflict, "knowledge draft version changed or is missing")),
                Some(Some(_)) => return Err(error(ErrorCode::OperationConflict, "reconcile pending save before discarding")),
                Some(None) => {}
            }
            tx.execute("DELETE FROM knowledge_drafts WHERE draft_id=?1", [&draft_id]).map_err(storage)?;
            Ok(())
        })
    }

    pub fn rebase_knowledge_draft(
        &mut self,
        context: &OperationContext,
        draft_id: &str,
        expected_draft_version: i64,
        new_base_version: i64,
    ) -> Result<CommandCommit, WorkbenchError> {
        validate_uuid(draft_id)?;
        let draft_id = draft_id.to_owned();
        self.execute(context, format!("rebase_knowledge_draft:{draft_id}:{expected_draft_version}:{new_base_version}"), move |tx, now| {
            let row: Option<(String,Option<String>)> = tx.query_row(
                "SELECT card_id,pending_operation_id FROM knowledge_drafts WHERE draft_id=?1 AND version=?2",
                params![draft_id,expected_draft_version],
                |row| Ok((row.get(0)?,row.get(1)?)),
            ).optional().map_err(storage)?;
            let Some((card_id,pending)) = row else { return Err(error(ErrorCode::VersionConflict,"knowledge draft version changed or is missing")); };
            if pending.is_some() { return Err(error(ErrorCode::OperationConflict,"reconcile pending save before rebasing")); }
            ensure_card_version(tx,&card_id,new_base_version)?;
            tx.execute("UPDATE knowledge_drafts SET base_version=?1,version=version+1,updated_at=?2 WHERE draft_id=?3",params![new_base_version,now,draft_id]).map_err(storage)?;
            Ok(())
        })
    }

    pub fn set_knowledge_archived(
        &mut self,
        context: &OperationContext,
        card_id: &str,
        expected_version: i64,
        archived: bool,
    ) -> Result<CommandCommit, WorkbenchError> {
        validate_uuid(card_id)?;
        let card_id = card_id.to_owned();
        self.execute(context, format!("set_knowledge_archived:{card_id}:{expected_version}:{archived}"), move |tx, now| {
            let changed = if archived {
                tx.execute("UPDATE knowledge_cards SET archived_at=?1,version=version+1,updated_at=?1 WHERE id=?2 AND version=?3 AND archived_at IS NULL AND trashed_at IS NULL",params![now,card_id,expected_version])
            } else {
                tx.execute("UPDATE knowledge_cards SET archived_at=NULL,version=version+1,updated_at=?1 WHERE id=?2 AND version=?3 AND archived_at IS NOT NULL AND trashed_at IS NULL",params![now,card_id,expected_version])
            }.map_err(storage)?;
            if changed != 1 { return Err(error(ErrorCode::VersionConflict,"knowledge card lifecycle version changed")); }
            Ok(())
        })
    }

    pub fn prepare_knowledge_save(
        &mut self,
        context: &OperationContext,
        draft_id: &str,
        expected_draft_version: i64,
        card_id: &str,
        base_version: i64,
        payload: &KnowledgePayload,
    ) -> Result<KnowledgeOperationResultV1, WorkbenchError> {
        validate_uuid(&context.operation_id)?;
        validate_uuid(draft_id)?;
        validate_uuid(card_id)?;
        ensure_generation(self, context)?;
        let normalized = normalize_payload(payload, true)?;
        validate_relations(&self.store.connection, &normalized.relations)?;
        validate_image_assets(&self.store.root, &normalized.links)?;
        let canonical = canonical_payload(&normalized)?;
        let digest = payload_digest(&canonical);
        let precondition =
            knowledge_precondition(&context.store_generation, draft_id, base_version);
        if let Some(receipt) = read_receipt(&self.store.connection, &context.operation_id)? {
            ensure_receipt_binding(&receipt, card_id, &precondition, &digest)?;
            return operation_result(&context.operation_id, &receipt);
        }
        let now = utc_timestamp()?;
        let tx = self
            .store
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage)?;
        ensure_card_version(&tx, card_id, base_version)?;
        let draft: Option<(String,i64,String,i64,Option<String>)> = tx.query_row(
            "SELECT card_id,base_version,payload_digest,version,pending_operation_id FROM knowledge_drafts WHERE draft_id=?1",
            [draft_id],
            |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?)),
        ).optional().map_err(storage)?;
        let Some((stored_card, stored_base, stored_digest, draft_version, pending)) = draft else {
            return Err(error(ErrorCode::NotFound, "knowledge draft not found"));
        };
        if stored_card != card_id || stored_base != base_version || stored_digest != digest {
            return Err(error(
                ErrorCode::OperationConflict,
                "save binding differs from knowledge draft",
            ));
        }
        if draft_version != expected_draft_version {
            return Err(error(
                ErrorCode::VersionConflict,
                format!("knowledge draft version is {draft_version}"),
            ));
        }
        if pending.is_some() {
            return Err(error(
                ErrorCode::OperationConflict,
                "knowledge draft already has a pending operation",
            ));
        }
        tx.execute(
            "INSERT INTO command_receipts (operation_id,actor_id,capability,target_type,target_id,precondition_canonical,payload_digest,outcome,prepared_at) VALUES (?1,'local-ui',?2,'knowledge_card',?3,?4,?5,'prepared',?6)",
            params![context.operation_id,KNOWLEDGE_CAPABILITY,card_id,precondition,digest,now],
        ).map_err(storage)?;
        tx.execute(
            "UPDATE knowledge_drafts SET pending_operation_id=?1,pending_payload_canonical=?2,pending_payload_digest=?3,state='pending',version=version+1,updated_at=?4 WHERE draft_id=?5",
            params![context.operation_id,canonical,digest,now,draft_id],
        ).map_err(storage)?;
        bump_commit_seq(&tx, &now)?;
        tx.commit().map_err(storage)?;
        Ok(pending_result(&context.operation_id))
    }

    pub fn commit_knowledge_save(
        &mut self,
        context: &OperationContext,
        draft_id: &str,
        card_id: &str,
        base_version: i64,
        payload: &KnowledgePayload,
    ) -> Result<KnowledgeOperationResultV1, WorkbenchError> {
        validate_uuid(&context.operation_id)?;
        ensure_generation(self, context)?;
        let payload = normalize_payload(payload, true)?;
        validate_relations(&self.store.connection, &payload.relations)?;
        validate_image_assets(&self.store.root, &payload.links)?;
        let canonical = canonical_payload(&payload)?;
        let digest = payload_digest(&canonical);
        let precondition =
            knowledge_precondition(&context.store_generation, draft_id, base_version);
        let receipt =
            read_receipt(&self.store.connection, &context.operation_id)?.ok_or_else(|| {
                error(
                    ErrorCode::NotFound,
                    "prepared knowledge operation not found",
                )
            })?;
        ensure_receipt_binding(&receipt, card_id, &precondition, &digest)?;
        if receipt.outcome != "prepared" {
            return operation_result(&context.operation_id, &receipt);
        }
        let now = utc_timestamp()?;
        let tx = self
            .store
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage)?;
        if current_card_version(&tx, card_id)? != base_version {
            tx.execute("UPDATE command_receipts SET outcome='explicit_failed',error_code='version_conflict',finished_at=?1 WHERE operation_id=?2 AND outcome='prepared'",params![now,context.operation_id]).map_err(storage)?;
            tx.execute("UPDATE knowledge_drafts SET pending_operation_id=NULL,pending_payload_canonical=NULL,pending_payload_digest=NULL,state='editing',version=version+1,updated_at=?1 WHERE draft_id=?2 AND pending_operation_id=?3",params![now,draft_id,context.operation_id]).map_err(storage)?;
            bump_commit_seq(&tx, &now)?;
            tx.commit().map_err(storage)?;
            return Ok(KnowledgeOperationResultV1 {
                operation_id: context.operation_id.clone(),
                status: OperationStatus::ExplicitFailed,
                knowledge_version: None,
                commit_seq: None,
                error_code: Some("version_conflict".to_owned()),
                reconcile_after: None,
            });
        }
        let pending: Option<(String,String,String)> = tx.query_row(
            "SELECT pending_operation_id,pending_payload_canonical,pending_payload_digest FROM knowledge_drafts WHERE draft_id=?1",
            [draft_id],
            |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?)),
        ).optional().map_err(storage)?;
        let Some((pending_id, pending_canonical, pending_digest)) = pending else {
            return Err(error(
                ErrorCode::InvariantViolation,
                "prepared knowledge operation lost its draft snapshot",
            ));
        };
        if pending_id != context.operation_id
            || pending_canonical != canonical
            || pending_digest != digest
        {
            return Err(error(
                ErrorCode::OperationConflict,
                "pending knowledge snapshot differs from operation",
            ));
        }
        let next_version = base_version + 1;
        if base_version == 0 {
            tx.execute("INSERT INTO knowledge_cards (id,title,body,version,created_at,updated_at) VALUES (?1,?2,?3,1,?4,?4)",params![card_id,payload.title,payload.body,now]).map_err(storage)?;
        } else if tx.execute("UPDATE knowledge_cards SET title=?1,body=?2,version=?3,updated_at=?4 WHERE id=?5 AND version=?6",params![payload.title,payload.body,next_version,now,card_id,base_version]).map_err(storage)? != 1 {
            return Err(error(ErrorCode::VersionConflict,"knowledge card CAS changed before write"));
        }
        replace_children(&tx, card_id, &payload, &now)?;
        let current_digest: String = tx
            .query_row(
                "SELECT payload_digest FROM knowledge_drafts WHERE draft_id=?1",
                [draft_id],
                |row| row.get(0),
            )
            .map_err(storage)?;
        if current_digest == digest {
            tx.execute("DELETE FROM knowledge_drafts WHERE draft_id=?1", [draft_id])
                .map_err(storage)?;
        } else {
            tx.execute("UPDATE knowledge_drafts SET base_version=?1,pending_operation_id=NULL,pending_payload_canonical=NULL,pending_payload_digest=NULL,state='editing',version=version+1,updated_at=?2 WHERE draft_id=?3",params![next_version,now,draft_id]).map_err(storage)?;
        }
        bump_commit_seq(&tx, &now)?;
        let commit_seq: i64 = tx
            .query_row(
                "SELECT commit_seq FROM store_metadata WHERE id=1",
                [],
                |row| row.get(0),
            )
            .map_err(storage)?;
        let result_canonical = format!("{{\"knowledge_version\":{next_version}}}");
        tx.execute("UPDATE command_receipts SET outcome='committed',result_canonical=?1,commit_seq=?2,finished_at=?3 WHERE operation_id=?4 AND outcome='prepared'",params![result_canonical,commit_seq,now,context.operation_id]).map_err(storage)?;
        tx.commit().map_err(storage)?;
        Ok(KnowledgeOperationResultV1 {
            operation_id: context.operation_id.clone(),
            status: OperationStatus::Committed,
            knowledge_version: Some(next_version),
            commit_seq: Some(commit_seq),
            error_code: None,
            reconcile_after: None,
        })
    }

    pub fn get_knowledge_operation_result(
        &self,
        operation_id: &str,
        card_id: &str,
        draft_id: &str,
        base_version: i64,
        payload: &KnowledgePayload,
    ) -> Result<KnowledgeOperationResultV1, WorkbenchError> {
        validate_uuid(operation_id)?;
        let payload = normalize_payload(payload, true)?;
        let canonical = canonical_payload(&payload)?;
        let digest = payload_digest(&canonical);
        let generation = self.store_generation()?;
        let precondition = knowledge_precondition(&generation, draft_id, base_version);
        let Some(receipt) = read_receipt(&self.store.connection, operation_id)? else {
            return Ok(KnowledgeOperationResultV1 {
                operation_id: operation_id.to_owned(),
                status: OperationStatus::NotFound,
                knowledge_version: None,
                commit_seq: None,
                error_code: None,
                reconcile_after: None,
            });
        };
        ensure_receipt_binding(&receipt, card_id, &precondition, &digest)?;
        operation_result(operation_id, &receipt)
    }
}

fn normalize_payload(
    payload: &KnowledgePayload,
    require_substance: bool,
) -> Result<KnowledgePayload, WorkbenchError> {
    let title = payload.title.trim().to_owned();
    let body = payload.body.replace("\r\n", "\n").replace('\r', "\n");
    let mut link_ids = HashSet::new();
    let mut links = Vec::new();
    let mut image_count = 0;
    for link in &payload.links {
        validate_uuid(&link.id)?;
        if !link_ids.insert(link.id.clone()) {
            return Err(error(
                ErrorCode::ValidationFailed,
                "knowledge link IDs must be unique",
            ));
        }
        let url = link.url.trim().to_owned();
        if url.starts_with(IMAGE_ASSET_SCHEME) {
            if parse_image_asset_url(&url).is_none() {
                return Err(error(
                    ErrorCode::ValidationFailed,
                    "knowledge image reference is invalid",
                ));
            }
            image_count += 1;
        } else if !valid_url(&url) {
            return Err(error(
                ErrorCode::ValidationFailed,
                "knowledge links require an absolute http/https URL",
            ));
        }
        let label = link
            .label
            .as_ref()
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        links.push(KnowledgeLink {
            id: link.id.clone(),
            label,
            url,
        });
    }
    if image_count > MAX_CARD_IMAGES {
        return Err(error(
            ErrorCode::ValidationFailed,
            "a knowledge card can hold at most 30 images",
        ));
    }
    let mut seen_tags = HashSet::new();
    let mut tags = Vec::new();
    for tag in &payload.tags {
        let tag = tag.trim().to_owned();
        if tag.is_empty() {
            continue;
        }
        let normalized = tag.to_lowercase();
        if !seen_tags.insert(normalized) {
            return Err(error(
                ErrorCode::ValidationFailed,
                "knowledge tags must be unique",
            ));
        }
        tags.push(tag);
    }
    let mut relation_ids = HashSet::new();
    let mut targets = HashSet::new();
    for relation in &payload.relations {
        validate_uuid(&relation.id)?;
        validate_uuid(&relation.target_id)?;
        if !relation_ids.insert(relation.id.clone())
            || !targets.insert((relation.target_type.as_str(), relation.target_id.clone()))
        {
            return Err(error(
                ErrorCode::ValidationFailed,
                "knowledge relations must be unique",
            ));
        }
    }
    if require_substance && (title.is_empty() || (body.trim().is_empty() && links.is_empty())) {
        return Err(error(
            ErrorCode::ValidationFailed,
            "knowledge card requires a title and substantive body or link",
        ));
    }
    Ok(KnowledgePayload {
        title,
        body,
        links,
        tags,
        relations: payload.relations.clone(),
    })
}

pub(crate) const MAX_CARD_IMAGES: usize = 30;

fn validate_image_assets(
    root: &std::path::Path,
    links: &[KnowledgeLink],
) -> Result<(), WorkbenchError> {
    for link in links {
        if let Some(asset) = parse_image_asset_url(&link.url) {
            verify_image_asset(root, &asset)?;
        }
    }
    Ok(())
}

fn validate_relations(
    connection: &rusqlite::Connection,
    relations: &[KnowledgeRelation],
) -> Result<(), WorkbenchError> {
    for relation in relations {
        let table = match relation.target_type {
            KnowledgeRelationType::Task => "tasks",
            KnowledgeRelationType::Project => "projects",
        };
        let sql = format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE id=?1)");
        let exists: i64 = connection
            .query_row(&sql, [&relation.target_id], |row| row.get(0))
            .map_err(storage)?;
        if exists != 1 {
            return Err(error(
                ErrorCode::NotFound,
                "knowledge relation target not found",
            ));
        }
    }
    Ok(())
}

fn replace_children(
    tx: &Transaction<'_>,
    card_id: &str,
    payload: &KnowledgePayload,
    now: &str,
) -> Result<(), WorkbenchError> {
    tx.execute(
        "DELETE FROM knowledge_card_links WHERE card_id=?1",
        [card_id],
    )
    .map_err(storage)?;
    tx.execute(
        "DELETE FROM knowledge_card_tags WHERE card_id=?1",
        [card_id],
    )
    .map_err(storage)?;
    tx.execute(
        "DELETE FROM knowledge_card_relations WHERE card_id=?1",
        [card_id],
    )
    .map_err(storage)?;
    for (index, link) in payload.links.iter().enumerate() {
        tx.execute("INSERT INTO knowledge_card_links (id,card_id,label,url,sort_order,created_at,updated_at) VALUES (?1,?2,?3,?4,?5,?6,?6)",params![link.id,card_id,link.label,link.url,index as i64,now]).map_err(storage)?;
    }
    for (index, tag) in payload.tags.iter().enumerate() {
        tx.execute("INSERT INTO knowledge_card_tags (card_id,tag,normalized_tag,sort_order,created_at,updated_at) VALUES (?1,?2,?3,?4,?5,?5)",params![card_id,tag,tag.to_lowercase(),index as i64,now]).map_err(storage)?;
    }
    for (index, relation) in payload.relations.iter().enumerate() {
        tx.execute("INSERT INTO knowledge_card_relations (id,card_id,target_type,target_id,sort_order,created_at,updated_at) VALUES (?1,?2,?3,?4,?5,?6,?6)",params![relation.id,card_id,relation.target_type.as_str(),relation.target_id,index as i64,now]).map_err(storage)?;
    }
    Ok(())
}

fn read_links(
    connection: &rusqlite::Connection,
    card_id: &str,
) -> Result<Vec<KnowledgeLink>, WorkbenchError> {
    let mut statement = connection
        .prepare(
            "SELECT id,label,url FROM knowledge_card_links WHERE card_id=?1 ORDER BY sort_order",
        )
        .map_err(storage)?;
    let rows = statement
        .query_map([card_id], |row| {
            Ok(KnowledgeLink {
                id: row.get(0)?,
                label: row.get(1)?,
                url: row.get(2)?,
            })
        })
        .map_err(storage)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(storage)?;
    Ok(rows)
}

fn read_tags(
    connection: &rusqlite::Connection,
    card_id: &str,
) -> Result<Vec<String>, WorkbenchError> {
    let mut statement = connection
        .prepare("SELECT tag FROM knowledge_card_tags WHERE card_id=?1 ORDER BY sort_order")
        .map_err(storage)?;
    let rows = statement
        .query_map([card_id], |row| row.get(0))
        .map_err(storage)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(storage)?;
    Ok(rows)
}

fn read_relations(
    connection: &rusqlite::Connection,
    card_id: &str,
) -> Result<Vec<KnowledgeRelation>, WorkbenchError> {
    let mut statement = connection.prepare("SELECT id,target_type,target_id FROM knowledge_card_relations WHERE card_id=?1 ORDER BY sort_order").map_err(storage)?;
    let rows = statement
        .query_map([card_id], |row| {
            let target_type: String = row.get(1)?;
            Ok(KnowledgeRelation {
                id: row.get(0)?,
                target_type: if target_type == "task" {
                    KnowledgeRelationType::Task
                } else {
                    KnowledgeRelationType::Project
                },
                target_id: row.get(2)?,
            })
        })
        .map_err(storage)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(storage)?;
    Ok(rows)
}

fn read_draft_for_card(
    connection: &rusqlite::Connection,
    card_id: &str,
) -> Result<Option<KnowledgeDraftV1>, WorkbenchError> {
    let row: Option<(String,i64,String,Option<String>,Option<String>,String,i64,String)> = connection.query_row(
        "SELECT draft_id,base_version,payload_canonical,pending_operation_id,pending_payload_canonical,state,version,updated_at FROM knowledge_drafts WHERE card_id=?1",
        [card_id],
        |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?,row.get(5)?,row.get(6)?,row.get(7)?)),
    ).optional().map_err(storage)?;
    row.map(
        |(
            draft_id,
            base_version,
            canonical,
            pending_operation_id,
            pending_canonical,
            state,
            version,
            updated_at,
        )| {
            Ok(KnowledgeDraftV1 {
                draft_id,
                card_id: card_id.to_owned(),
                base_version,
                payload: serde_json::from_str(&canonical).map_err(storage)?,
                pending_operation_id,
                pending_payload: pending_canonical
                    .map(|value| serde_json::from_str(&value).map_err(storage))
                    .transpose()?,
                state,
                version,
                updated_at,
            })
        },
    )
    .transpose()
}

fn current_card_version(tx: &Transaction<'_>, card_id: &str) -> Result<i64, WorkbenchError> {
    Ok(tx
        .query_row(
            "SELECT version FROM knowledge_cards WHERE id=?1",
            [card_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(storage)?
        .unwrap_or(0))
}

fn ensure_card_version(
    tx: &Transaction<'_>,
    card_id: &str,
    expected: i64,
) -> Result<(), WorkbenchError> {
    if current_card_version(tx, card_id)? != expected {
        return Err(error(
            ErrorCode::VersionConflict,
            "knowledge card version changed",
        ));
    }
    Ok(())
}

fn ensure_generation(
    service: &D2Service,
    context: &OperationContext,
) -> Result<(), WorkbenchError> {
    if service.store_generation()? != context.store_generation {
        return Err(error(
            ErrorCode::StoreGenerationMismatch,
            "store generation does not match",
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
    card_id: &str,
    precondition: &str,
    digest: &str,
) -> Result<(), WorkbenchError> {
    if receipt.capability != KNOWLEDGE_CAPABILITY
        || receipt.target_type.as_deref() != Some("knowledge_card")
        || receipt.target_id.as_deref() != Some(card_id)
        || receipt.precondition != precondition
        || receipt.payload_digest != digest
    {
        return Err(error(
            ErrorCode::OperationConflict,
            "knowledge operation identity is already bound differently",
        ));
    }
    Ok(())
}

fn operation_result(
    operation_id: &str,
    receipt: &ReceiptRow,
) -> Result<KnowledgeOperationResultV1, WorkbenchError> {
    let status = match receipt.outcome.as_str() {
        "prepared" => OperationStatus::Prepared,
        "committed" => OperationStatus::Committed,
        "explicit_failed" => OperationStatus::ExplicitFailed,
        _ => {
            return Err(error(
                ErrorCode::InvariantViolation,
                "unknown knowledge receipt outcome",
            ))
        }
    };
    let knowledge_version = receipt
        .result_canonical
        .as_ref()
        .and_then(|value| serde_json::from_str::<serde_json::Value>(value).ok())
        .and_then(|value| {
            value
                .get("knowledge_version")
                .and_then(serde_json::Value::as_i64)
        });
    Ok(KnowledgeOperationResultV1 {
        operation_id: operation_id.to_owned(),
        status,
        knowledge_version,
        commit_seq: receipt.commit_seq,
        error_code: receipt.error_code.clone(),
        reconcile_after: (receipt.outcome == "prepared")
            .then(|| "GetKnowledgeOperationResultV1".to_owned()),
    })
}

fn pending_result(operation_id: &str) -> KnowledgeOperationResultV1 {
    KnowledgeOperationResultV1 {
        operation_id: operation_id.to_owned(),
        status: OperationStatus::Prepared,
        knowledge_version: None,
        commit_seq: None,
        error_code: None,
        reconcile_after: None,
    }
}

fn bump_commit_seq(tx: &Transaction<'_>, now: &str) -> Result<(), WorkbenchError> {
    tx.execute(
        "UPDATE store_metadata SET commit_seq=commit_seq+1,updated_at=?1 WHERE id=1",
        [now],
    )
    .map_err(storage)?;
    Ok(())
}

fn valid_url(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    (lower.starts_with("https://") || lower.starts_with("http://"))
        && value
            .split_once("://")
            .is_some_and(|(_, rest)| !rest.is_empty() && !rest.chars().any(char::is_whitespace))
}

fn canonical_payload(payload: &KnowledgePayload) -> Result<String, WorkbenchError> {
    serde_json::to_string(payload).map_err(storage)
}
fn payload_digest(canonical: &str) -> String {
    format!("{:x}", Sha256::digest(canonical.as_bytes()))
}
fn knowledge_precondition(generation: &str, draft_id: &str, base_version: i64) -> String {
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
fn storage(error: impl std::fmt::Display) -> WorkbenchError {
    WorkbenchError::new(ErrorCode::StorageUnavailable, error.to_string())
}
fn error(code: ErrorCode, detail: impl Into<String>) -> WorkbenchError {
    WorkbenchError::new(code, detail)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::store::{StoreBootstrap, TestStoreRoot};

    fn id() -> String {
        Uuid::new_v4().hyphenated().to_string()
    }
    fn context(service: &D2Service) -> OperationContext {
        OperationContext {
            operation_id: id(),
            store_generation: service.store_generation().unwrap(),
        }
    }
    fn payload(title: &str, body: &str) -> KnowledgePayload {
        KnowledgePayload {
            title: title.to_owned(),
            body: body.to_owned(),
            links: vec![],
            tags: vec!["本地".to_owned()],
            relations: vec![],
        }
    }

    fn save(
        service: &mut D2Service,
        card_id: &str,
        draft_id: &str,
        base: i64,
        draft_version: i64,
        payload: &KnowledgePayload,
    ) -> KnowledgeOperationResultV1 {
        let save_context = context(service);
        service
            .prepare_knowledge_save(
                &save_context,
                draft_id,
                draft_version,
                card_id,
                base,
                payload,
            )
            .unwrap();
        service
            .commit_knowledge_save(&save_context, draft_id, card_id, base, payload)
            .unwrap()
    }

    #[test]
    fn card_requires_substance_and_aggregate_survives_reopen_archive_and_restore() {
        let root = TestStoreRoot::new();
        let mut service = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        let card_id = id();
        let draft_id = id();
        let invalid = payload("只有标题", "");
        service
            .save_knowledge_draft(&context(&service), &draft_id, &card_id, None, 0, &invalid)
            .unwrap();
        let error = service
            .prepare_knowledge_save(&context(&service), &draft_id, 1, &card_id, 0, &invalid)
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::ValidationFailed);
        let valid = KnowledgePayload {
            title: "Rust SQLite".to_owned(),
            body: "本地主副本".to_owned(),
            links: vec![KnowledgeLink {
                id: id(),
                label: Some("文档".to_owned()),
                url: "https://example.com/rust".to_owned(),
            }],
            tags: vec!["Rust".to_owned(), "SQLite".to_owned()],
            relations: vec![],
        };
        service
            .save_knowledge_draft(&context(&service), &draft_id, &card_id, Some(1), 0, &valid)
            .unwrap();
        assert_eq!(
            save(&mut service, &card_id, &draft_id, 0, 2, &valid).status,
            OperationStatus::Committed
        );
        drop(service);
        let mut reopened = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        let card = reopened.get_knowledge_card_for_edit(&card_id).unwrap();
        assert_eq!(card.version, 1);
        assert_eq!(card.links.len(), 1);
        assert_eq!(card.tags.len(), 2);
        reopened
            .set_knowledge_archived(&context(&reopened), &card_id, 1, true)
            .unwrap();
        assert!(reopened
            .list_knowledge_cards(None, true)
            .unwrap()
            .cards
            .iter()
            .any(|item| item.id == card_id));
        reopened
            .set_knowledge_archived(&context(&reopened), &card_id, 2, false)
            .unwrap();
        assert!(reopened
            .list_knowledge_cards(Some("sqlite"), false)
            .unwrap()
            .cards
            .iter()
            .any(|item| item.id == card_id));
    }

    #[test]
    fn durable_new_draft_and_cas_conflict_preserve_user_content() {
        let root = TestStoreRoot::new();
        let mut service = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        let card_id = id();
        let draft_id = id();
        let first = payload("第一版", "正文一");
        service
            .save_knowledge_draft(&context(&service), &draft_id, &card_id, None, 0, &first)
            .unwrap();
        drop(service);
        let mut reopened = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        assert_eq!(
            reopened
                .list_knowledge_cards(None, false)
                .unwrap()
                .unsaved_drafts
                .len(),
            1
        );
        assert_eq!(
            save(&mut reopened, &card_id, &draft_id, 0, 1, &first).knowledge_version,
            Some(1)
        );
        let draft_a = id();
        let draft_b = id();
        let second = payload("第二版", "窗口 A");
        let stale = payload("旧窗口", "窗口 B");
        reopened
            .save_knowledge_draft(&context(&reopened), &draft_a, &card_id, None, 1, &second)
            .unwrap();
        reopened
            .save_knowledge_draft(&context(&reopened), &draft_b, &card_id, None, 1, &stale)
            .unwrap_err();
        assert_eq!(
            save(&mut reopened, &card_id, &draft_a, 1, 1, &second).knowledge_version,
            Some(2)
        );
        let stale_id = id();
        reopened
            .save_knowledge_draft(&context(&reopened), &stale_id, &card_id, None, 2, &stale)
            .unwrap();
        let newer_id = id();
        let newer = payload("第三版", "窗口 A 新提交");
        reopened
            .save_knowledge_draft(&context(&reopened), &newer_id, &card_id, None, 2, &newer)
            .unwrap_err();
        let stale_save_context = context(&reopened);
        reopened
            .prepare_knowledge_save(&stale_save_context, &stale_id, 1, &card_id, 2, &stale)
            .unwrap();
        reopened
            .store
            .connection
            .execute(
                "UPDATE knowledge_cards SET version=3 WHERE id=?1",
                [&card_id],
            )
            .unwrap();
        let result = reopened
            .commit_knowledge_save(&stale_save_context, &stale_id, &card_id, 2, &stale)
            .unwrap();
        assert_eq!(result.status, OperationStatus::ExplicitFailed);
        assert_eq!(
            reopened
                .get_knowledge_card_for_edit(&card_id)
                .unwrap()
                .draft
                .unwrap()
                .payload
                .body,
            "窗口 B"
        );
    }

    fn upload_png(service: &D2Service, seed: &[u8]) -> String {
        use crate::data::idea_attachments::{synthetic_png_bytes, UploadIdeaImageV1Request};
        use base64::Engine;
        let bytes = synthetic_png_bytes(2, 3, seed);
        let uploaded = service
            .upload_idea_image_v1(&UploadIdeaImageV1Request {
                schema_version: 1,
                mime_type: "image/png".to_owned(),
                data_base64: base64::engine::general_purpose::STANDARD.encode(&bytes),
                width: 2,
                height: 3,
            })
            .unwrap();
        format!("asset:{}#{}", uploaded.object_key, uploaded.byte_length)
    }

    fn image_link(url: &str) -> KnowledgeLink {
        KnowledgeLink {
            id: id(),
            label: Some("截图.png".to_owned()),
            url: url.to_owned(),
        }
    }

    #[test]
    fn card_with_only_a_title_and_an_image_saves_and_the_image_reads_back() {
        let root = TestStoreRoot::new();
        let mut service = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        let url = upload_png(&service, b"card-image");
        let (card_id, draft_id) = (id(), id());
        let with_image = KnowledgePayload {
            links: vec![image_link(&url)],
            ..payload("只有标题和图片", "")
        };
        service
            .save_knowledge_draft(
                &context(&service),
                &draft_id,
                &card_id,
                None,
                0,
                &with_image,
            )
            .unwrap();
        let result = save(&mut service, &card_id, &draft_id, 0, 1, &with_image);
        assert_eq!(result.status, OperationStatus::Committed);
        let card = service.get_knowledge_card_for_edit(&card_id).unwrap();
        assert_eq!(card.links.len(), 1);
        assert_eq!(card.links[0].url, url);
        let object_key = url.trim_start_matches("asset:").split('#').next().unwrap();
        let read = service.read_image_asset_v1(object_key).unwrap();
        assert_eq!(read.mime_type, "image/png");
        assert_eq!(
            format!("asset:{}#{}", read.object_key, read.byte_length),
            url
        );
    }

    #[test]
    fn image_reference_to_a_missing_file_is_rejected_at_save_but_allowed_in_drafts() {
        let root = TestStoreRoot::new();
        let mut service = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        let missing = format!("asset:{}.png#120", "a".repeat(64));
        let (card_id, draft_id) = (id(), id());
        let with_missing = KnowledgePayload {
            links: vec![image_link(&missing)],
            ..payload("引用了不存在的图片", "正文")
        };
        service
            .save_knowledge_draft(
                &context(&service),
                &draft_id,
                &card_id,
                None,
                0,
                &with_missing,
            )
            .unwrap();
        let error = service
            .prepare_knowledge_save(&context(&service), &draft_id, 1, &card_id, 0, &with_missing)
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::ValidationFailed);
    }

    #[test]
    fn malformed_image_references_and_more_than_thirty_images_are_rejected() {
        for bad in [
            "asset:../../etc/passwd#10".to_owned(),
            format!("asset:{}.gif#10", "a".repeat(64)),
            format!("asset:{}.png#0", "a".repeat(64)),
            format!("asset:{}.png#{}", "a".repeat(64), 15 * 1024 * 1024 + 1),
            format!("asset:{}.png", "a".repeat(64)),
            format!("asset:{}.png#10", "A".repeat(64)),
        ] {
            let candidate = KnowledgePayload {
                links: vec![image_link(&bad)],
                ..payload("坏引用", "正文")
            };
            let error = normalize_payload(&candidate, true).unwrap_err();
            assert_eq!(error.code, ErrorCode::ValidationFailed, "{bad}");
        }
        let many: Vec<_> = (0..=MAX_CARD_IMAGES)
            .map(|index| image_link(&format!("asset:{:064x}.png#10", index + 1)))
            .collect();
        let error = normalize_payload(
            &KnowledgePayload {
                links: many,
                ..payload("太多图片", "正文")
            },
            true,
        )
        .unwrap_err();
        assert_eq!(error.code, ErrorCode::ValidationFailed);
        assert!(normalize_payload(
            &KnowledgePayload {
                links: vec![image_link("ftp://example.com/x")],
                ..payload("普通链接仍只接受 http", "正文")
            },
            true
        )
        .is_err());
    }

    #[test]
    fn image_asset_read_rejects_unsafe_keys_and_reports_missing_files() {
        let root = TestStoreRoot::new();
        let service = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        for key in [
            "../secret.png",
            "x.png",
            "",
            &format!("{}.exe", "a".repeat(64)),
        ] {
            assert_eq!(
                service.read_image_asset_v1(key).unwrap_err().code,
                ErrorCode::ValidationFailed,
                "{key}"
            );
        }
        assert_eq!(
            service
                .read_image_asset_v1(&format!("{}.png", "b".repeat(64)))
                .unwrap_err()
                .code,
            ErrorCode::NotFound
        );
    }
}
