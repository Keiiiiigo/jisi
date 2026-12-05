use crate::data::domain::{CommandCommit, D2Service, OperationContext};
use crate::data::error::{ErrorCode, WorkbenchError};
use crate::data::idea_attachments::{
    bind_idea_image, replace_idea_image, IdeaImageV1, UploadedIdeaImageV1,
};
use rusqlite::{params, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use unicode_normalization::UnicodeNormalization;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CaptureType {
    Task,
    Idea,
}
impl CaptureType {
    fn code(&self) -> &'static str {
        match self {
            Self::Task => "task",
            Self::Idea => "idea",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureDraftV1 {
    pub capture_id: String,
    pub capture_type: Option<CaptureType>,
    pub text: String,
    pub save_state: String,
    pub pending_operation_id: Option<String>,
    pub version: i64,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CapturePendingV1 {
    pub store_generation: String,
    pub capture_id: String,
    pub operation_id: String,
    pub capture_type: CaptureType,
    pub text: String,
    pub payload_hash: String,
    pub current_draft_version: i64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureCommitV1 {
    pub capture_id: String,
    pub operation_id: String,
    pub target_type: CaptureType,
    pub target_id: String,
    pub commit_seq: i64,
    pub replayed: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IdeaPayload {
    pub title: String,
    pub notes: String,
    pub tags: Vec<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IdeaConversionV1 {
    pub id: String,
    pub target_type: String,
    pub target_id: String,
    pub source_title_snapshot: String,
    pub source_notes_snapshot: String,
    pub target_snapshot: TargetSnapshotV1,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TargetSnapshotV1 {
    pub title: Option<String>,
    pub lifecycle: Option<String>,
    pub availability: String,
    pub open_hint: Option<OpenHintV1>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenHintV1 {
    pub route: String,
    pub target_id: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IdeaV1 {
    pub id: String,
    pub title: String,
    pub notes: String,
    pub tags: Vec<String>,
    pub status: String,
    pub pre_archive_status: Option<String>,
    pub version: i64,
    pub created_at: String,
    pub updated_at: String,
    pub trashed_at: Option<String>,
    pub image: Option<IdeaImageV1>,
    pub conversion: Option<IdeaConversionV1>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IdeaListV1 {
    pub store_generation: String,
    pub ideas: Vec<IdeaV1>,
    pub read_boundary: i64,
    pub collection_version: i64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShortcutPolicyV1 {
    pub enabled: bool,
    pub accelerator: Option<String>,
    pub version: i64,
    pub runtime_state: String,
    pub runtime_error: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConversionTargetType {
    Task,
    Project,
    Knowledge,
}
impl ConversionTargetType {
    fn code(&self) -> &'static str {
        match self {
            Self::Task => "task",
            Self::Project => "project",
            Self::Knowledge => "knowledge",
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversionResultV1 {
    pub conversion_id: String,
    pub idea_id: String,
    pub target_type: ConversionTargetType,
    pub target_id: String,
    pub commit_seq: i64,
    pub replayed: bool,
}

fn err(code: ErrorCode, detail: impl Into<String>) -> WorkbenchError {
    WorkbenchError::new(code, detail)
}
fn storage(e: rusqlite::Error) -> WorkbenchError {
    err(ErrorCode::StorageUnavailable, e.to_string())
}
fn constraint(e: rusqlite::Error) -> WorkbenchError {
    match e {
        rusqlite::Error::SqliteFailure(ref x, _) if x.extended_code == 2067 => {
            err(ErrorCode::ValidationFailed, "unique value already exists")
        }
        _ => storage(e),
    }
}
fn uuid(value: &str) -> Result<(), WorkbenchError> {
    Uuid::parse_str(value)
        .ok()
        .filter(|x| x.get_version_num() == 4 && x.hyphenated().to_string() == value)
        .map(|_| ())
        .ok_or_else(|| {
            err(
                ErrorCode::ValidationFailed,
                "ID must be a lowercase hyphenated UUID v4",
            )
        })
}
fn required(value: &str, field: &str) -> Result<String, WorkbenchError> {
    let v = value.trim();
    if v.is_empty() {
        Err(err(
            ErrorCode::ValidationFailed,
            format!("{field} cannot be blank"),
        ))
    } else {
        Ok(v.to_owned())
    }
}
fn normalize(value: &str) -> String {
    value.nfkc().collect::<String>().to_lowercase()
}
fn capture_hash(kind: Option<&CaptureType>, text: &str) -> String {
    let canonical = format!(
        "{{\"type\":{},\"text\":{}}}",
        kind.map(|x| format!("\"{}\"", x.code()))
            .unwrap_or_else(|| "null".into()),
        serde_json::to_string(text).unwrap()
    );
    format!("{:x}", Sha256::digest(canonical.as_bytes()))
}

impl D2Service {
    pub fn get_capture_draft(&self) -> Result<Option<CaptureDraftV1>, WorkbenchError> {
        self.store.connection.query_row("SELECT capture_id,capture_type,text,save_state,pending_operation_id,version FROM capture_drafts WHERE slot='default'",[],|r|{let t:Option<String>=r.get(1)?;Ok(CaptureDraftV1{capture_id:r.get(0)?,capture_type:t.map(|x|if x=="task"{CaptureType::Task}else{CaptureType::Idea}),text:r.get(2)?,save_state:r.get(3)?,pending_operation_id:r.get(4)?,version:r.get(5)?})}).optional().map_err(storage)
    }
    pub fn get_capture_pending(
        &self,
        store_generation: &str,
        capture_id: &str,
        operation_id: &str,
    ) -> Result<Option<CapturePendingV1>, WorkbenchError> {
        uuid(capture_id)?;
        uuid(operation_id)?;
        let current_generation = self.store_generation()?;
        if current_generation != store_generation {
            return Err(err(
                ErrorCode::StoreGenerationMismatch,
                "store generation does not match",
            ));
        }
        self.store.connection.query_row(
            "SELECT pending_type,pending_text,pending_hash,version FROM capture_drafts WHERE slot='default' AND capture_id=?1 AND pending_operation_id=?2 AND save_state IN ('pending','reconcile_required')",
            params![capture_id, operation_id],
            |row| {
                let capture_type = match row.get::<_, String>(0)?.as_str() {
                    "task" => CaptureType::Task,
                    _ => CaptureType::Idea,
                };
                Ok(CapturePendingV1 {
                    store_generation: current_generation.clone(),
                    capture_id: capture_id.to_owned(),
                    operation_id: operation_id.to_owned(),
                    capture_type,
                    text: row.get(1)?,
                    payload_hash: row.get(2)?,
                    current_draft_version: row.get(3)?,
                })
            },
        ).optional().map_err(storage)
    }
    pub fn save_capture_draft(
        &mut self,
        ctx: &OperationContext,
        capture_id: &str,
        expected: Option<i64>,
        kind: Option<CaptureType>,
        text: &str,
    ) -> Result<CommandCommit, WorkbenchError> {
        uuid(capture_id)?;
        let id = capture_id.to_owned();
        let value = text.to_owned();
        let code = kind.as_ref().map(|x| x.code().to_owned());
        let hash = capture_hash(kind.as_ref(), text);
        self.execute(ctx,format!("capture_draft:{id}:{expected:?}:{code:?}:{hash}"),move|tx,now|{match expected{None=>{tx.execute("INSERT INTO capture_drafts(capture_id,slot,capture_type,text,payload_hash,save_state,version,created_at,updated_at) VALUES(?1,'default',?2,?3,?4,'editing',1,?5,?5)",params![id,code,value,hash,now]).map_err(constraint)?;},Some(v)=>{let changed=tx.execute("UPDATE capture_drafts SET capture_type=?1,text=?2,payload_hash=?3,version=version+1,updated_at=?4 WHERE capture_id=?5 AND version=?6",params![code,value,hash,now,id,v]).map_err(constraint)?;if changed!=1{return Err(err(ErrorCode::VersionConflict,"capture draft version conflict"));}}}Ok(())})
    }
    pub fn discard_capture_draft(
        &mut self,
        ctx: &OperationContext,
        capture_id: &str,
        version: i64,
    ) -> Result<CommandCommit, WorkbenchError> {
        uuid(capture_id)?;
        let id = capture_id.to_owned();
        self.execute(ctx,format!("discard_capture:{id}:{version}"),move|tx,_|{let n=tx.execute("DELETE FROM capture_drafts WHERE capture_id=?1 AND version=?2 AND save_state='editing'",params![id,version]).map_err(storage)?;if n!=1{return Err(err(ErrorCode::VersionConflict,"capture draft is stale or pending reconciliation"));}Ok(())})
    }
    pub fn commit_capture_reliable(
        &mut self,
        ctx: &OperationContext,
        capture_id: &str,
        version: i64,
        kind: CaptureType,
        text: &str,
        target_id: &str,
        next_capture_id: &str,
    ) -> Result<CaptureCommitV1, WorkbenchError> {
        self.commit_capture_with_image_reliable(
            ctx,
            capture_id,
            version,
            kind,
            text,
            target_id,
            next_capture_id,
            None,
            None,
        )
    }

    pub fn commit_capture_with_image_reliable(
        &mut self,
        ctx: &OperationContext,
        capture_id: &str,
        version: i64,
        kind: CaptureType,
        text: &str,
        target_id: &str,
        next_capture_id: &str,
        image: Option<&UploadedIdeaImageV1>,
        attachment_id: Option<&str>,
    ) -> Result<CaptureCommitV1, WorkbenchError> {
        uuid(capture_id)?;
        uuid(target_id)?;
        uuid(next_capture_id)?;
        if capture_id == next_capture_id {
            return Err(err(
                ErrorCode::CaptureIdentityConflict,
                "next capture ID must be new",
            ));
        }
        match (kind.clone(), image, attachment_id) {
            (CaptureType::Idea, Some(value), Some(id)) => {
                uuid(id)?;
                self.validate_uploaded_idea_image(value)?;
            }
            (_, None, None) => {}
            _ => {
                return Err(err(
                    ErrorCode::ValidationFailed,
                    "an image and attachment ID are only valid together for idea capture",
                ))
            }
        }
        let draft_hash = capture_hash(Some(&kind), text);
        let hash = image.map_or_else(
            || draft_hash.clone(),
            |value| {
                format!(
                    "{:x}",
                    Sha256::digest(format!("{draft_hash}:image:{}", value.asset_digest).as_bytes())
                )
            },
        );
        let existing:Option<(String,String,String,Option<String>,Option<String>)>=self.store.connection.query_row("SELECT operation_id,payload_hash,target_type,task_id,idea_id FROM capture_commits WHERE capture_id=?1",[capture_id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).optional().map_err(storage)?;
        if let Some((op, h, t, task, idea)) = existing {
            if op != ctx.operation_id || h != hash || t != kind.code() {
                return Err(err(
                    ErrorCode::CaptureIdentityConflict,
                    "capture ID is already bound to another payload",
                ));
            }
            let receipt = self.business_receipt(&ctx.operation_id)?.ok_or_else(|| {
                err(
                    ErrorCode::InvariantViolation,
                    "capture commit lacks receipt",
                )
            })?;
            return Ok(CaptureCommitV1 {
                capture_id: capture_id.into(),
                operation_id: op,
                target_type: kind,
                target_id: task.or(idea).unwrap(),
                commit_seq: receipt.commit_seq.unwrap(),
                replayed: true,
            });
        }
        let id = capture_id.to_owned();
        let target = target_id.to_owned();
        let body = text.to_owned();
        let code = kind.code().to_owned();
        let hash2 = hash.clone();
        let draft_hash2 = draft_hash.clone();
        let op = ctx.operation_id.clone();
        let is_task = kind == CaptureType::Task;
        let next = next_capture_id.to_owned();
        let image_value = image.cloned();
        let attachment = attachment_id.map(str::to_owned);
        let image_binding = image_value
            .as_ref()
            .map(|value| {
                format!(
                    "{}:{}:{}:{}:{}",
                    value.asset_digest,
                    value.mime_type,
                    value.byte_length,
                    value.width,
                    value.height
                )
            })
            .unwrap_or_default();
        let digest = if image_value.is_none() {
            // Preserve the v6/v7 operation binding exactly so a prepared capture can
            // still resume after an application upgrade.
            format!("commit_capture:{id}:{version}:{code}:{hash2}:{target}:{next}")
        } else {
            format!("commit_capture:{id}:{version}:{code}:{hash2}:{target}:{next}:{image_binding}:{attachment:?}")
        };
        let resumed = self.business_receipt(&ctx.operation_id)?.is_some();
        if !resumed {
            if self.store_generation()? != ctx.store_generation {
                return Err(err(
                    ErrorCode::StoreGenerationMismatch,
                    "store generation does not match",
                ));
            }
            let payload_digest = format!("{:x}", Sha256::digest(digest.as_bytes()));
            let prepare = self
                .store
                .connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(storage)?;
            let changed=prepare.execute(
                "UPDATE capture_drafts SET save_state='pending',pending_operation_id=?1,pending_type=?2,pending_text=?3,pending_hash=?4,updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE capture_id=?5 AND version=?6 AND capture_type=?2 AND text=?3 AND payload_hash=?4 AND pending_operation_id IS NULL",
                params![ctx.operation_id,code,body,draft_hash2,id,version],
            ).map_err(storage)?;
            if changed != 1 {
                return Err(err(
                    ErrorCode::VersionConflict,
                    "capture draft no longer matches frozen payload",
                ));
            }
            prepare.execute(
                "INSERT INTO command_receipts(operation_id,actor_id,capability,target_type,target_id,precondition_canonical,payload_digest,outcome,prepared_at) VALUES(?1,'local-ui','D2CommandV1',?2,?3,?4,?5,'prepared',strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
                params![ctx.operation_id,code,target,format!("store_generation={}",ctx.store_generation),payload_digest],
            ).map_err(storage)?;
            prepare.commit().map_err(storage)?;
        }
        let commit_result=self.execute_resumable(ctx,digest,move|tx,now|{
            let frozen:Option<(String,String,String)>=tx.query_row("SELECT pending_type,pending_text,pending_hash FROM capture_drafts WHERE capture_id=?1 AND pending_operation_id=?2",params![id,op],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional().map_err(storage)?;
            if frozen!=Some((code.clone(),body.clone(),draft_hash2.clone())){return Err(err(ErrorCode::OperationConflict,"capture prepared binding no longer matches"));}
            if is_task{tx.execute("INSERT INTO tasks(id,title,status,priority,is_current,version,created_at,updated_at) VALUES(?1,?2,'todo','normal',0,1,?3,?3)",params![target,required(&body,"capture text")?,now]).map_err(constraint)?;}else{tx.execute("INSERT INTO ideas(id,title,notes,status,version,created_at,updated_at) VALUES(?1,?2,'','inbox',1,?3,?3)",params![target,required(&body,"capture text")?,now]).map_err(constraint)?;if let (Some(value),Some(attachment_id))=(image_value.as_ref(),attachment.as_deref()){bind_idea_image(tx,&target,attachment_id,value,now)?;}tx.execute("UPDATE collection_revisions SET version=version+1,updated_at=?1 WHERE collection_key='ideas'",[now]).map_err(storage)?;}
            tx.execute("INSERT INTO capture_commits(capture_id,operation_id,payload_hash,target_type,task_id,idea_id,committed_at) VALUES(?1,?2,?3,?4,?5,?6,?7)",params![id,op,hash2,code,if is_task{Some(target.clone())}else{None},if is_task{None}else{Some(target.clone())},now]).map_err(constraint)?;
            let current:Option<(Option<String>,String,String,i64)>=tx.query_row("SELECT capture_type,text,payload_hash,version FROM capture_drafts WHERE capture_id=?1",[&id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional().map_err(storage)?;
            if current==Some((Some(code.clone()),body.clone(),draft_hash2.clone(),version)) {
                tx.execute("DELETE FROM capture_drafts WHERE capture_id=?1 AND pending_operation_id=?2",params![id,op]).map_err(storage)?;
            } else {
                tx.execute("UPDATE capture_drafts SET capture_id=?1,save_state='editing',pending_operation_id=NULL,pending_type=NULL,pending_text=NULL,pending_hash=NULL,version=1,updated_at=?2 WHERE capture_id=?3 AND pending_operation_id=?4",params![next,now,id,op]).map_err(constraint)?;
            }
            Ok(())
        });
        let mut commit = match commit_result {
            Ok(value) => value,
            Err(error) => {
                self.store.connection.execute("UPDATE capture_drafts SET save_state='editing',pending_operation_id=NULL,pending_type=NULL,pending_text=NULL,pending_hash=NULL,updated_at=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE capture_id=?1 AND pending_operation_id=?2",params![capture_id,ctx.operation_id]).map_err(storage)?;
                return Err(error);
            }
        };
        commit.replayed = resumed;
        Ok(CaptureCommitV1 {
            capture_id: capture_id.into(),
            operation_id: ctx.operation_id.clone(),
            target_type: kind,
            target_id: target_id.into(),
            commit_seq: commit.commit_seq,
            replayed: commit.replayed,
        })
    }

    #[cfg(test)]
    pub fn commit_capture(
        &mut self,
        ctx: &OperationContext,
        capture_id: &str,
        version: i64,
        kind: CaptureType,
        text: &str,
        target_id: &str,
    ) -> Result<CaptureCommitV1, WorkbenchError> {
        self.commit_capture_reliable(
            ctx,
            capture_id,
            version,
            kind,
            text,
            target_id,
            &Uuid::new_v4().hyphenated().to_string(),
        )
    }

    pub fn list_ideas(
        &self,
        status: Option<&str>,
        query: Option<&str>,
        include_archived: bool,
    ) -> Result<IdeaListV1, WorkbenchError> {
        self.list_ideas_by_trash(status, query, include_archived, false)
    }
    pub fn list_trashed_ideas(&self, query: Option<&str>) -> Result<IdeaListV1, WorkbenchError> {
        self.list_ideas_by_trash(None, query, true, true)
    }
    fn list_ideas_by_trash(
        &self,
        status: Option<&str>,
        query: Option<&str>,
        include_archived: bool,
        trashed: bool,
    ) -> Result<IdeaListV1, WorkbenchError> {
        self.read_snapshot(|service| {
            service.list_ideas_in_snapshot(status, query, include_archived, trashed)
        })
    }

    fn list_ideas_in_snapshot(
        &self,
        status: Option<&str>,
        query: Option<&str>,
        include_archived: bool,
        trashed: bool,
    ) -> Result<IdeaListV1, WorkbenchError> {
        let sql = if trashed {
            "SELECT id,title,notes,status,pre_archive_status,version,created_at,updated_at,trashed_at FROM ideas WHERE trashed_at IS NOT NULL ORDER BY trashed_at DESC,id"
        } else {
            "SELECT id,title,notes,status,pre_archive_status,version,created_at,updated_at,trashed_at FROM ideas WHERE trashed_at IS NULL ORDER BY CASE status WHEN 'inbox' THEN 0 WHEN 'processed' THEN 1 ELSE 2 END,updated_at DESC,id"
        };
        let mut stmt = self.store.connection.prepare(sql).map_err(storage)?;
        let all = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, String>(7)?,
                    r.get::<_, Option<String>>(8)?,
                ))
            })
            .map_err(storage)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(storage)?;
        let q = query.map(normalize);
        let mut ideas = Vec::new();
        for (id, title, notes, state, pre, version, created, updated, trashed_at) in all {
            if status.is_some_and(|x| x != state) || (!include_archived && state == "archived") {
                continue;
            }
            let tags = self.idea_tags(&id)?;
            if let Some(ref needle) = q {
                if !normalize(&title).contains(needle)
                    && !normalize(&notes).contains(needle)
                    && !tags.iter().any(|x| normalize(x).contains(needle))
                {
                    continue;
                }
            }
            ideas.push(IdeaV1 {
                id: id.clone(),
                title,
                notes,
                tags,
                status: state,
                pre_archive_status: pre,
                version,
                created_at: created,
                updated_at: updated,
                trashed_at,
                image: self.idea_image(&id)?,
                conversion: self.idea_conversion(&id)?,
            });
        }
        let(read_boundary,collection_version)=self.store.connection.query_row("SELECT (SELECT commit_seq FROM store_metadata WHERE id=1),(SELECT version FROM collection_revisions WHERE collection_key='ideas')",[],|r|Ok((r.get(0)?,r.get(1)?))).map_err(storage)?;
        Ok(IdeaListV1 {
            store_generation: self.store_generation()?,
            ideas,
            read_boundary,
            collection_version,
        })
    }
    pub fn get_idea(&self, id: &str) -> Result<IdeaV1, WorkbenchError> {
        uuid(id)?;
        self.list_ideas(None, None, true)?
            .ideas
            .into_iter()
            .find(|x| x.id == id)
            .ok_or_else(|| err(ErrorCode::NotFound, "idea not found"))
    }
    fn idea_tags(&self, id: &str) -> Result<Vec<String>, WorkbenchError> {
        let mut s = self
            .store
            .connection
            .prepare("SELECT tag FROM idea_tags WHERE idea_id=?1 ORDER BY sort_order")
            .map_err(storage)?;
        let values = s
            .query_map([id], |r| r.get(0))
            .map_err(storage)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(storage)?;
        Ok(values)
    }
    fn idea_conversion(&self, id: &str) -> Result<Option<IdeaConversionV1>, WorkbenchError> {
        let raw:Option<(String,String,String,String,String)>=self.store.connection.query_row("SELECT id,target_type,coalesce(task_id,project_id,knowledge_card_id),source_title_snapshot,source_notes_snapshot FROM idea_conversions WHERE idea_id=?1",[id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).optional().map_err(storage)?;
        raw.map(
            |(
                conversion_id,
                target_type,
                target_id,
                source_title_snapshot,
                source_notes_snapshot,
            )| {
                let target_snapshot = match target_type.as_str() {
                    "task" => self
                        .store
                        .connection
                        .query_row(
                            "SELECT title,status,trashed_at FROM tasks WHERE id=?1",
                            [&target_id],
                            |r| {
                                Ok((
                                    r.get::<_, String>(0)?,
                                    r.get::<_, String>(1)?,
                                    r.get::<_, Option<String>>(2)?,
                                ))
                            },
                        )
                        .optional()
                        .map_err(storage)?
                        .map(|(title, status, trashed)| TargetSnapshotV1 {
                            title: Some(title),
                            lifecycle: Some(status.clone()),
                            availability: if trashed.is_some() {
                                "trashed".into()
                            } else if status == "archived" {
                                "archived".into()
                            } else {
                                "active".into()
                            },
                            open_hint: if trashed.is_none() && status != "archived" {
                                Some(OpenHintV1 {
                                    route: "tasks.detail".into(),
                                    target_id: target_id.clone(),
                                })
                            } else {
                                None
                            },
                        }),
                    "project" => self
                        .store
                        .connection
                        .query_row(
                            "SELECT name,archived_at,retired_at,trashed_at FROM projects WHERE id=?1",
                            [&target_id],
                            |r| {
                                Ok((
                                    r.get::<_, String>(0)?,
                                    r.get::<_, Option<String>>(1)?,
                                    r.get::<_, Option<String>>(2)?,
                                    r.get::<_, Option<String>>(3)?,
                                ))
                            },
                        )
                        .optional()
                        .map_err(storage)?
                        .map(|(title, archived, retired, trashed)| TargetSnapshotV1 {
                            title: Some(title),
                            lifecycle: Some(if trashed.is_some() { "trashed".into() } else if retired.is_some() {
                                "retired".into()
                            } else if archived.is_some() {
                                "archived".into()
                            } else {
                                "active".into()
                            }),
                            availability: if trashed.is_some() { "trashed".into() } else if retired.is_some() {
                                "retired".into()
                            } else if archived.is_some() {
                                "archived".into()
                            } else {
                                "active".into()
                            },
                            open_hint: if trashed.is_none() && retired.is_none() { Some(OpenHintV1 { route: "projects.management".into(), target_id: target_id.clone() }) } else { None },
                        }),
                    "knowledge" => self
                        .store
                        .connection
                        .query_row(
                            "SELECT title,archived_at,trashed_at FROM knowledge_cards WHERE id=?1",
                            [&target_id],
                            |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, Option<String>>(2)?)),
                        )
                        .optional()
                        .map_err(storage)?
                        .map(|(title, archived, trashed)| TargetSnapshotV1 {
                            title: Some(title),
                            lifecycle: Some(if trashed.is_some() { "trashed".into() } else if archived.is_some() {
                                "archived".into()
                            } else {
                                "active".into()
                            }),
                            availability: if trashed.is_some() { "trashed".into() } else if archived.is_some() {
                                "archived".into()
                            } else {
                                "active".into()
                            },
                            open_hint: if trashed.is_none() { Some(OpenHintV1 { route: "knowledge.editor".into(), target_id: target_id.clone() }) } else { None },
                        }),
                    _ => None,
                }
                .unwrap_or(TargetSnapshotV1 {
                    title: None,
                    lifecycle: None,
                    availability: "missing".into(),
                    open_hint: None,
                });
                Ok(IdeaConversionV1 {
                    id: conversion_id,
                    target_type,
                    target_id,
                    source_title_snapshot,
                    source_notes_snapshot,
                    target_snapshot,
                })
            },
        )
        .transpose()
    }
    pub fn create_idea(
        &mut self,
        ctx: &OperationContext,
        id: &str,
        payload: &IdeaPayload,
    ) -> Result<CommandCommit, WorkbenchError> {
        uuid(id)?;
        let id = id.to_owned();
        let p = clean_payload(payload)?;
        self.execute(ctx,format!("create_idea:{id}:{p:?}"),move|tx,now|{tx.execute("INSERT INTO ideas(id,title,notes,status,version,created_at,updated_at) VALUES(?1,?2,?3,'inbox',1,?4,?4)",params![id,p.title,p.notes,now]).map_err(constraint)?;replace_tags(tx,&id,&p.tags,now)?;tx.execute("UPDATE collection_revisions SET version=version+1,updated_at=?1 WHERE collection_key='ideas'",[now]).map_err(storage)?;Ok(())})
    }
    pub fn create_idea_with_image_v1(
        &mut self,
        ctx: &OperationContext,
        id: &str,
        attachment_id: &str,
        payload: &IdeaPayload,
        image: &UploadedIdeaImageV1,
    ) -> Result<CommandCommit, WorkbenchError> {
        uuid(id)?;
        uuid(attachment_id)?;
        self.validate_uploaded_idea_image(image)?;
        let id = id.to_owned();
        let attachment_id = attachment_id.to_owned();
        let p = clean_payload(payload)?;
        let image = image.clone();
        self.execute(ctx,format!("create_idea_with_image:{id}:{attachment_id}:{p:?}:{image:?}"),move|tx,now|{tx.execute("INSERT INTO ideas(id,title,notes,status,version,created_at,updated_at) VALUES(?1,?2,?3,'inbox',1,?4,?4)",params![id,p.title,p.notes,now]).map_err(constraint)?;replace_tags(tx,&id,&p.tags,now)?;bind_idea_image(tx,&id,&attachment_id,&image,now)?;tx.execute("UPDATE collection_revisions SET version=version+1,updated_at=?1 WHERE collection_key='ideas'",[now]).map_err(storage)?;Ok(())})
    }
    pub fn update_idea(
        &mut self,
        ctx: &OperationContext,
        id: &str,
        version: i64,
        payload: &IdeaPayload,
    ) -> Result<CommandCommit, WorkbenchError> {
        uuid(id)?;
        let id = id.to_owned();
        let p = clean_payload(payload)?;
        self.execute(ctx,format!("update_idea:{id}:{version}:{p:?}"),move|tx,now|{if tx.execute("UPDATE ideas SET title=?1,notes=?2,version=version+1,updated_at=?3 WHERE id=?4 AND version=?5 AND trashed_at IS NULL",params![p.title,p.notes,now,id,version]).map_err(storage)?!=1{return Err(err(ErrorCode::VersionConflict,"idea version conflict"));}replace_tags(tx,&id,&p.tags,now)?;tx.execute("UPDATE collection_revisions SET version=version+1,updated_at=?1 WHERE collection_key='ideas'",[now]).map_err(storage)?;Ok(())})
    }
    pub fn set_idea_image_v1(
        &mut self,
        ctx: &OperationContext,
        id: &str,
        version: i64,
        attachment_id: Option<&str>,
        image: Option<&UploadedIdeaImageV1>,
    ) -> Result<CommandCommit, WorkbenchError> {
        uuid(id)?;
        match (attachment_id, image) {
            (Some(attachment_id), Some(image)) => {
                uuid(attachment_id)?;
                self.validate_uploaded_idea_image(image)?;
            }
            (None, None) => {}
            _ => {
                return Err(err(
                    ErrorCode::ValidationFailed,
                    "attachmentId and image must both be present or both be absent",
                ))
            }
        }
        let id = id.to_owned();
        let attachment_id = attachment_id.map(str::to_owned);
        let image = image.cloned();
        self.execute(ctx,format!("set_idea_image:{id}:{version}:{attachment_id:?}:{image:?}"),move|tx,now|{if tx.execute("UPDATE ideas SET version=version+1,updated_at=?1 WHERE id=?2 AND version=?3 AND trashed_at IS NULL",params![now,id,version]).map_err(storage)?!=1{return Err(err(ErrorCode::VersionConflict,"idea version conflict"));}match (attachment_id.as_deref(),image.as_ref()){(Some(attachment_id),Some(image))=>replace_idea_image(tx,&id,attachment_id,image,now)?,(None,None)=>{tx.execute("DELETE FROM idea_attachments WHERE idea_id=?1",[&id]).map_err(storage)?;},_=>unreachable!()}tx.execute("UPDATE collection_revisions SET version=version+1,updated_at=?1 WHERE collection_key='ideas'",[now]).map_err(storage)?;Ok(())})
    }
    pub fn set_idea_status(
        &mut self,
        ctx: &OperationContext,
        id: &str,
        version: i64,
        status: &str,
    ) -> Result<CommandCommit, WorkbenchError> {
        if !matches!(status, "inbox" | "processed" | "archived") {
            return Err(err(ErrorCode::ValidationFailed, "invalid idea status"));
        }
        uuid(id)?;
        let id = id.to_owned();
        let target = status.to_owned();
        self.execute(ctx,format!("idea_status:{id}:{version}:{target}"),move|tx,now|{let current:String=tx.query_row("SELECT status FROM ideas WHERE id=?1 AND version=?2 AND trashed_at IS NULL",params![id,version],|r|r.get(0)).optional().map_err(storage)?.ok_or_else(||err(ErrorCode::VersionConflict,"idea version conflict"))?;let(processed,archived,pre)=match target.as_str(){"inbox"=>(None,None,None),"processed"=>(Some(now),None,None),"archived"=>(if current=="processed"{Some(now)}else{None},Some(now),Some(if current=="processed"{"processed"}else{"inbox"})),_=>unreachable!()};tx.execute("UPDATE ideas SET status=?1,processed_at=?2,archived_at=?3,pre_archive_status=?4,version=version+1,updated_at=?5 WHERE id=?6",params![target,processed,archived,pre,now,id]).map_err(storage)?;tx.execute("UPDATE collection_revisions SET version=version+1,updated_at=?1 WHERE collection_key='ideas'",[now]).map_err(storage)?;Ok(())})
    }
    pub fn restore_idea(
        &mut self,
        ctx: &OperationContext,
        id: &str,
        version: i64,
    ) -> Result<CommandCommit, WorkbenchError> {
        let idea = self.get_idea(id)?;
        if idea.status != "archived" {
            return Err(err(ErrorCode::TargetInactive, "idea is not archived"));
        }
        let target = idea.pre_archive_status.unwrap_or_else(|| "inbox".into());
        self.set_idea_status(ctx, id, version, &target)
    }
    pub fn move_idea_to_trash(
        &mut self,
        ctx: &OperationContext,
        id: &str,
        version: i64,
    ) -> Result<CommandCommit, WorkbenchError> {
        uuid(id)?;
        let id = id.to_owned();
        self.execute(ctx,format!("trash_idea:{id}:{version}"),move|tx,now|{let changed=tx.execute("UPDATE ideas SET trashed_at=?1,version=version+1,updated_at=?1 WHERE id=?2 AND version=?3 AND trashed_at IS NULL",params![now,id,version]).map_err(storage)?;if changed!=1{return Err(err(ErrorCode::VersionConflict,"idea version conflict or already in trash"));}tx.execute("UPDATE collection_revisions SET version=version+1,updated_at=?1 WHERE collection_key='ideas'",[now]).map_err(storage)?;Ok(())})
    }
    pub fn restore_idea_from_trash(
        &mut self,
        ctx: &OperationContext,
        id: &str,
        version: i64,
    ) -> Result<CommandCommit, WorkbenchError> {
        uuid(id)?;
        let id = id.to_owned();
        self.execute(ctx,format!("restore_trashed_idea:{id}:{version}"),move|tx,now|{let changed=tx.execute("UPDATE ideas SET trashed_at=NULL,version=version+1,updated_at=?1 WHERE id=?2 AND version=?3 AND trashed_at IS NOT NULL",params![now,id,version]).map_err(storage)?;if changed!=1{return Err(err(ErrorCode::VersionConflict,"idea version conflict or not in trash"));}tx.execute("UPDATE collection_revisions SET version=version+1,updated_at=?1 WHERE collection_key='ideas'",[now]).map_err(storage)?;Ok(())})
    }
    pub fn convert_idea(
        &mut self,
        ctx: &OperationContext,
        idea_id: &str,
        idea_version: i64,
        conversion_id: &str,
        target_type: ConversionTargetType,
        target_id: &str,
        title: &str,
        body: &str,
        tags: &[String],
    ) -> Result<ConversionResultV1, WorkbenchError> {
        uuid(idea_id)?;
        uuid(conversion_id)?;
        uuid(target_id)?;
        let title = required(title, "target title")?;
        let existing = self.store.connection.query_row(
            "SELECT id,operation_id,target_type,coalesce(task_id,project_id,knowledge_card_id) FROM idea_conversions WHERE idea_id=?1",
            [idea_id],
            |row| Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?,row.get::<_,String>(2)?,row.get::<_,String>(3)?)),
        ).optional().map_err(storage)?;
        if let Some((existing_id, operation_id, existing_type, existing_target)) = existing {
            if existing_id == conversion_id
                && operation_id == ctx.operation_id
                && existing_type == target_type.code()
                && existing_target == target_id
            {
                let receipt = self.business_receipt(&ctx.operation_id)?.ok_or_else(|| {
                    err(ErrorCode::InvariantViolation, "conversion lacks receipt")
                })?;
                if receipt.outcome != "committed" {
                    return Err(err(
                        ErrorCode::OperationConflict,
                        "conversion receipt is not committed",
                    ));
                }
                return Ok(ConversionResultV1 {
                    conversion_id: conversion_id.into(),
                    idea_id: idea_id.into(),
                    target_type,
                    target_id: target_id.into(),
                    commit_seq: receipt.commit_seq.ok_or_else(|| {
                        err(
                            ErrorCode::InvariantViolation,
                            "conversion receipt lacks commit sequence",
                        )
                    })?,
                    replayed: true,
                });
            }
            return Err(err(
                ErrorCode::IdeaAlreadyConverted,
                format!("idea already converted to {existing_type} {existing_target}"),
            ));
        }
        let iid = idea_id.to_owned();
        let cid = conversion_id.to_owned();
        let tid = target_id.to_owned();
        let kind = target_type.code().to_owned();
        let body = body.trim().to_owned();
        let clean_tags = clean_payload(&IdeaPayload {
            title: title.clone(),
            notes: String::new(),
            tags: tags.to_vec(),
        })?
        .tags;
        let op = ctx.operation_id.clone();
        let project_name = normalize(&title);
        let task = matches!(target_type, ConversionTargetType::Task);
        let project = matches!(target_type, ConversionTargetType::Project);
        let commit=self.execute_resumable(ctx,format!("convert_idea:{iid}:{idea_version}:{cid}:{kind}:{tid}:{title}:{body}:{clean_tags:?}"),move|tx,now|{let(source_title,source_notes,status):(String,String,String)=tx.query_row("SELECT title,notes,status FROM ideas WHERE id=?1 AND version=?2 AND trashed_at IS NULL",params![iid,idea_version],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional().map_err(storage)?.ok_or_else(||err(ErrorCode::VersionConflict,"idea version conflict"))?;if status=="archived"{return Err(err(ErrorCode::TargetInactive,"archived idea cannot be converted"));}if tx.query_row("SELECT count(*) FROM idea_conversions WHERE idea_id=?1",[&iid],|r|r.get::<_,i64>(0)).map_err(storage)?!=0{return Err(err(ErrorCode::IdeaAlreadyConverted,"idea already converted"));}if task{tx.execute("INSERT INTO tasks(id,title,status,priority,is_current,version,created_at,updated_at) VALUES(?1,?2,'todo','normal',0,1,?3,?3)",params![tid,title,now]).map_err(constraint)?;}else if project{let order:i64=tx.query_row("SELECT count(*) FROM projects WHERE retired_at IS NULL AND archived_at IS NULL",[],|r|r.get(0)).map_err(storage)?;tx.execute("INSERT INTO projects(id,name,normalized_name,sort_order,version,created_at,updated_at) VALUES(?1,?2,?3,?4,1,?5,?5)",params![tid,title,project_name,order,now]).map_err(constraint)?;tx.execute("UPDATE collection_revisions SET version=version+1,updated_at=?1 WHERE collection_key='projects'",[now]).map_err(storage)?;}else{if body.is_empty(){return Err(err(ErrorCode::ValidationFailed,"knowledge conversion requires body"));}tx.execute("INSERT INTO knowledge_cards(id,title,body,version,created_at,updated_at) VALUES(?1,?2,?3,1,?4,?4)",params![tid,title,body,now]).map_err(constraint)?;for(i,tag)in clean_tags.iter().enumerate(){tx.execute("INSERT INTO knowledge_card_tags(card_id,tag,normalized_tag,sort_order,created_at,updated_at) VALUES(?1,?2,?3,?4,?5,?5)",params![tid,tag,normalize(tag),i as i64,now]).map_err(constraint)?;}}tx.execute("INSERT INTO idea_conversions(id,idea_id,operation_id,target_type,task_id,project_id,knowledge_card_id,source_title_snapshot,source_notes_snapshot,created_at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",params![cid,iid,op,kind,if task{Some(tid.clone())}else{None},if project{Some(tid.clone())}else{None},if !task&&!project{Some(tid.clone())}else{None},source_title,source_notes,now]).map_err(constraint)?;tx.execute("UPDATE ideas SET status='processed',processed_at=?1,archived_at=NULL,pre_archive_status=NULL,version=version+1,updated_at=?1 WHERE id=?2",params![now,iid]).map_err(storage)?;tx.execute("UPDATE collection_revisions SET version=version+1,updated_at=?1 WHERE collection_key='ideas'",[now]).map_err(storage)?;Ok(())})?;
        Ok(ConversionResultV1 {
            conversion_id: conversion_id.into(),
            idea_id: idea_id.into(),
            target_type,
            target_id: target_id.into(),
            commit_seq: commit.commit_seq,
            replayed: commit.replayed,
        })
    }
    pub fn shortcut_policy(&self) -> Result<ShortcutPolicyV1, WorkbenchError> {
        self.store.connection.query_row("SELECT shortcut_enabled,shortcut_accelerator,version FROM capture_settings WHERE id=1",[],|r|{let enabled=r.get::<_,i64>(0)?==1;Ok(ShortcutPolicyV1{enabled,accelerator:r.get(1)?,version:r.get(2)?,runtime_state:if enabled{"owner_unavailable".into()}else{"disabled".into()},runtime_error:None})}).map_err(storage)
    }
    pub fn update_shortcut_policy(
        &mut self,
        ctx: &OperationContext,
        version: i64,
        enabled: bool,
        accelerator: Option<&str>,
    ) -> Result<CommandCommit, WorkbenchError> {
        let canonical = accelerator.map(validate_accelerator).transpose()?;
        if enabled && canonical.is_none() {
            return Err(err(
                ErrorCode::ValidationFailed,
                "enabled shortcut requires an accelerator",
            ));
        }
        self.execute_resumable(ctx,format!("shortcut:{version}:{enabled}:{canonical:?}"),move|tx,now|{if tx.execute("UPDATE capture_settings SET shortcut_enabled=?1,shortcut_accelerator=?2,version=version+1,updated_at=?3 WHERE id=1 AND version=?4",params![enabled as i64,canonical,now,version]).map_err(storage)?!=1{return Err(err(ErrorCode::VersionConflict,"shortcut policy version conflict"));}Ok(())})
    }
}

fn clean_payload(p: &IdeaPayload) -> Result<IdeaPayload, WorkbenchError> {
    let mut seen = std::collections::HashSet::new();
    let mut tags = Vec::new();
    for raw in &p.tags {
        let tag = required(raw, "tag")?;
        if !seen.insert(normalize(&tag)) {
            return Err(err(ErrorCode::ValidationFailed, "duplicate normalized tag"));
        }
        tags.push(tag);
    }
    Ok(IdeaPayload {
        title: required(&p.title, "idea title")?,
        notes: p.notes.trim().to_owned(),
        tags,
    })
}
fn replace_tags(
    tx: &rusqlite::Transaction<'_>,
    id: &str,
    tags: &[String],
    now: &str,
) -> Result<(), WorkbenchError> {
    tx.execute("DELETE FROM idea_tags WHERE idea_id=?1", [id])
        .map_err(storage)?;
    for (i, tag) in tags.iter().enumerate() {
        tx.execute("INSERT INTO idea_tags(idea_id,tag,normalized_tag,sort_order,created_at,updated_at) VALUES(?1,?2,?3,?4,?5,?5)",params![id,tag,normalize(tag),i as i64,now]).map_err(constraint)?;
    }
    Ok(())
}
pub fn validate_accelerator(value: &str) -> Result<String, WorkbenchError> {
    let parts: Vec<_> = value.split('+').map(str::trim).collect();
    if parts.len() < 2 {
        return Err(err(
            ErrorCode::ValidationFailed,
            "shortcut needs a modifier and one key code",
        ));
    }
    let order = ["Control", "Option", "Shift", "Command"];
    let mut mods = Vec::new();
    let mut key = None;
    for part in parts {
        if order.contains(&part) {
            if mods.contains(&part) {
                return Err(err(
                    ErrorCode::ValidationFailed,
                    "duplicate shortcut modifier",
                ));
            }
            mods.push(part);
        } else if key.replace(part).is_some() || !part.chars().all(|c| c.is_ascii_alphanumeric()) {
            return Err(err(
                ErrorCode::ValidationFailed,
                "shortcut must contain one KeyboardEvent.code",
            ));
        }
    }
    let key = key.filter(|x| !x.is_empty()).ok_or_else(|| {
        err(
            ErrorCode::ValidationFailed,
            "shortcut needs a non-modifier key",
        )
    })?;
    mods.sort_by_key(|x| order.iter().position(|y| y == x).unwrap());
    if mods.is_empty() {
        return Err(err(
            ErrorCode::ValidationFailed,
            "shortcut needs a modifier",
        ));
    }
    Ok(format!("{}+{}", mods.join("+"), key))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::store::{StoreBootstrap, TestStoreRoot};
    fn context(service: &D2Service) -> OperationContext {
        OperationContext {
            operation_id: Uuid::new_v4().hyphenated().to_string(),
            store_generation: service.store_generation().unwrap(),
        }
    }
    fn prepared_receipt(service: &D2Service, ctx: &OperationContext, digest: &str) {
        let hash = format!("{:x}", Sha256::digest(digest.as_bytes()));
        service.store.connection.execute("INSERT INTO command_receipts(operation_id,actor_id,capability,precondition_canonical,payload_digest,outcome,prepared_at) VALUES(?1,'local-ui','D2CommandV1',?2,?3,'prepared','2026-08-31T00:00:00Z')",params![ctx.operation_id,format!("store_generation={}",ctx.store_generation),hash]).unwrap();
    }
    fn seed_idea(service: &mut D2Service, title: &str) -> (String, i64) {
        let id = Uuid::new_v4().to_string();
        service
            .create_idea(
                &context(service),
                &id,
                &IdeaPayload {
                    title: title.into(),
                    notes: "body".into(),
                    tags: vec!["tag".into()],
                },
            )
            .unwrap();
        (id, 1)
    }

    #[test]
    fn restore_idea_original_status_replay_has_same_binding_and_one_write() {
        let root = TestStoreRoot::new();
        let mut service = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        let (id, _) = seed_idea(&mut service, "synthetic restore parity");
        service
            .set_idea_status(&context(&service), &id, 1, "processed")
            .unwrap();
        service
            .set_idea_status(&context(&service), &id, 2, "archived")
            .unwrap();
        let operation = context(&service);
        let first = service.restore_idea(&operation, &id, 3).unwrap();
        assert!(!first.replayed);
        let before = serde_json::to_string(&service.get_idea(&id).unwrap()).unwrap();
        let receipt_before =
            serde_json::to_string(&service.business_receipt(&operation.operation_id).unwrap())
                .unwrap();
        let collection_before: i64 = service
            .store
            .connection
            .query_row(
                "SELECT version FROM collection_revisions WHERE collection_key='ideas'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let expected_hash = format!(
            "{:x}",
            Sha256::digest(format!("idea_status:{id}:3:processed").as_bytes())
        );
        let actual_hash: String = service
            .store
            .connection
            .query_row(
                "SELECT payload_digest FROM command_receipts WHERE operation_id=?1",
                [&operation.operation_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(actual_hash, expected_hash);
        let replay = service
            .set_idea_status(&operation, &id, 3, "processed")
            .unwrap();
        assert!(replay.replayed);
        assert_eq!(first.operation_id, replay.operation_id);
        assert_eq!(first.commit_seq, replay.commit_seq);
        assert_eq!(
            service
                .set_idea_status(&operation, &id, 3, "inbox")
                .unwrap_err()
                .code,
            ErrorCode::OperationConflict
        );
        assert_eq!(
            serde_json::to_string(&service.get_idea(&id).unwrap()).unwrap(),
            before
        );
        assert_eq!(
            serde_json::to_string(&service.business_receipt(&operation.operation_id).unwrap())
                .unwrap(),
            receipt_before
        );
        let collection_after: i64 = service
            .store
            .connection
            .query_row(
                "SELECT version FROM collection_revisions WHERE collection_key='ideas'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(collection_before, collection_after);
        assert_eq!(service.get_idea(&id).unwrap().version, 4);
        assert_eq!(service.get_idea(&id).unwrap().status, "processed");
    }
    fn conversion(
        service: &mut D2Service,
        idea_id: &str,
        idea_version: i64,
        target_type: ConversionTargetType,
    ) -> (OperationContext, String, String) {
        let ctx = context(service);
        let conversion_id = Uuid::new_v4().to_string();
        let target_id = Uuid::new_v4().to_string();
        service
            .convert_idea(
                &ctx,
                idea_id,
                idea_version,
                &conversion_id,
                target_type,
                &target_id,
                "target",
                "body",
                &["tag".into()],
            )
            .unwrap();
        (ctx, conversion_id, target_id)
    }

    #[test]
    fn c02_original_capture_identity_replay_creates_one_target() {
        let root = TestStoreRoot::new();
        let mut s = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        let id = Uuid::new_v4().to_string();
        s.save_capture_draft(&context(&s), &id, None, Some(CaptureType::Task), "one")
            .unwrap();
        let op = context(&s);
        let target = Uuid::new_v4().to_string();
        let next = Uuid::new_v4().to_string();
        assert!(
            !s.commit_capture_reliable(&op, &id, 1, CaptureType::Task, "one", &target, &next)
                .unwrap()
                .replayed
        );
        assert!(
            s.commit_capture_reliable(&op, &id, 1, CaptureType::Task, "one", &target, &next)
                .unwrap()
                .replayed
        );
        assert_eq!(
            s.store
                .connection
                .query_row("SELECT count(*) FROM tasks WHERE id=?1", [target], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            1
        )
    }
    #[test]
    fn c03_prepare_failure_leaves_target_zero_and_text_recoverable() {
        let root = TestStoreRoot::new();
        let mut s = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        let id = Uuid::new_v4().to_string();
        s.save_capture_draft(&context(&s), &id, None, Some(CaptureType::Task), "keep")
            .unwrap();
        assert!(s
            .commit_capture_reliable(
                &context(&s),
                &id,
                9,
                CaptureType::Task,
                "keep",
                &Uuid::new_v4().to_string(),
                &Uuid::new_v4().to_string()
            )
            .is_err());
        assert_eq!(
            s.store
                .connection
                .query_row("SELECT count(*) FROM tasks", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            0
        );
        assert_eq!(s.get_capture_draft().unwrap().unwrap().text, "keep")
    }
    #[test]
    fn c04_lost_ack_replay_has_one_receipt_commit_and_target() {
        let root = TestStoreRoot::new();
        let mut s = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        let id = Uuid::new_v4().to_string();
        s.save_capture_draft(&context(&s), &id, None, Some(CaptureType::Idea), "ack")
            .unwrap();
        let op = context(&s);
        let target = Uuid::new_v4().to_string();
        let next = Uuid::new_v4().to_string();
        s.commit_capture_reliable(&op, &id, 1, CaptureType::Idea, "ack", &target, &next)
            .unwrap();
        s.commit_capture_reliable(&op, &id, 1, CaptureType::Idea, "ack", &target, &next)
            .unwrap();
        assert_eq!(s.store.connection.query_row("SELECT count(*) FROM command_receipts WHERE operation_id=?1 AND outcome='committed'",[op.operation_id],|r|r.get::<_,i64>(0)).unwrap(),1);
        assert_eq!(
            s.store
                .connection
                .query_row(
                    "SELECT count(*) FROM capture_commits WHERE capture_id=?1",
                    [id],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
            1
        )
    }
    #[test]
    fn c05_pending_later_input_rotates_to_frozen_next_identity() {
        let root = TestStoreRoot::new();
        let mut s = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        let id = Uuid::new_v4().to_string();
        let target = Uuid::new_v4().to_string();
        let next = Uuid::new_v4().to_string();
        s.save_capture_draft(&context(&s), &id, None, Some(CaptureType::Task), "frozen")
            .unwrap();
        let op = context(&s);
        let hash = capture_hash(Some(&CaptureType::Task), "frozen");
        let digest = format!("commit_capture:{id}:1:task:{hash}:{target}:{next}");
        s.store.connection.execute("UPDATE capture_drafts SET save_state='pending',pending_operation_id=?1,pending_type='task',pending_text='frozen',pending_hash=?2 WHERE capture_id=?3",params![op.operation_id,hash,id]).unwrap();
        prepared_receipt(&s, &op, &digest);
        s.save_capture_draft(&context(&s), &id, Some(1), Some(CaptureType::Idea), "later")
            .unwrap();
        let pending = s
            .get_capture_pending(&op.store_generation, &id, &op.operation_id)
            .unwrap()
            .expect("pending S0");
        assert_eq!(pending.capture_type, CaptureType::Task);
        assert_eq!(pending.text, "frozen");
        assert_eq!(pending.payload_hash, hash);
        assert_eq!(pending.current_draft_version, 2);
        s.commit_capture_reliable(&op, &id, 1, CaptureType::Task, "frozen", &target, &next)
            .unwrap();
        let draft = s.get_capture_draft().unwrap().unwrap();
        assert_eq!(
            (draft.capture_id, draft.text, draft.capture_type),
            (next, "later".into(), Some(CaptureType::Idea))
        )
    }
    #[test]
    fn c06_same_operation_changed_binding_is_conflict_and_zero_new_target() {
        let root = TestStoreRoot::new();
        let mut s = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        let id = Uuid::new_v4().to_string();
        s.save_capture_draft(&context(&s), &id, None, Some(CaptureType::Task), "x")
            .unwrap();
        let op = context(&s);
        s.commit_capture_reliable(
            &op,
            &id,
            1,
            CaptureType::Task,
            "x",
            &Uuid::new_v4().to_string(),
            &Uuid::new_v4().to_string(),
        )
        .unwrap();
        let before = s
            .store
            .connection
            .query_row("SELECT count(*) FROM tasks", [], |r| r.get::<_, i64>(0))
            .unwrap();
        assert_eq!(
            s.commit_capture_reliable(
                &op,
                &id,
                1,
                CaptureType::Idea,
                "changed",
                &Uuid::new_v4().to_string(),
                &Uuid::new_v4().to_string()
            )
            .unwrap_err()
            .code,
            ErrorCode::CaptureIdentityConflict
        );
        assert_eq!(
            s.store
                .connection
                .query_row("SELECT count(*) FROM tasks", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            before
        )
    }
    #[test]
    fn c08_prepared_receipt_resumes_to_terminal_after_reopen() {
        let root = TestStoreRoot::new();
        let id = Uuid::new_v4().to_string();
        let target = Uuid::new_v4().to_string();
        let next = Uuid::new_v4().to_string();
        let (mut s, op, digest) = {
            let mut s = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
            s.save_capture_draft(&context(&s), &id, None, Some(CaptureType::Task), "resume")
                .unwrap();
            let op = context(&s);
            let hash = capture_hash(Some(&CaptureType::Task), "resume");
            s.store.connection.execute("UPDATE capture_drafts SET save_state='pending',pending_operation_id=?1,pending_type='task',pending_text='resume',pending_hash=?2 WHERE capture_id=?3",params![op.operation_id,hash,id]).unwrap();
            let digest = format!("commit_capture:{id}:1:task:{hash}:{target}:{next}");
            prepared_receipt(&s, &op, &digest);
            (s, op, digest)
        };
        drop(s);
        s = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        assert!(
            s.commit_capture_reliable(&op, &id, 1, CaptureType::Task, "resume", &target, &next)
                .unwrap()
                .replayed
        );
        assert_eq!(
            s.business_receipt(&op.operation_id)
                .unwrap()
                .unwrap()
                .outcome,
            "committed"
        );
        assert!(!digest.is_empty())
    }
    #[test]
    fn c10_rotated_new_capture_commits_as_second_unique_target() {
        let root = TestStoreRoot::new();
        let mut s = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        let first = Uuid::new_v4().to_string();
        s.save_capture_draft(&context(&s), &first, None, Some(CaptureType::Task), "first")
            .unwrap();
        let first_target = Uuid::new_v4().to_string();
        let next = Uuid::new_v4().to_string();
        s.commit_capture_reliable(
            &context(&s),
            &first,
            1,
            CaptureType::Task,
            "first",
            &first_target,
            &next,
        )
        .unwrap();
        s.save_capture_draft(&context(&s), &next, None, Some(CaptureType::Task), "second")
            .unwrap();
        s.commit_capture_reliable(
            &context(&s),
            &next,
            1,
            CaptureType::Task,
            "second",
            &Uuid::new_v4().to_string(),
            &Uuid::new_v4().to_string(),
        )
        .unwrap();
        assert_eq!(
            s.store
                .connection
                .query_row("SELECT count(*) FROM tasks", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            2
        )
    }
    #[test]
    fn c11_reopen_converges_old_committed_and_no_duplicate_draft() {
        let root = TestStoreRoot::new();
        let id = Uuid::new_v4().to_string();
        {
            let mut s = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
            s.save_capture_draft(&context(&s), &id, None, Some(CaptureType::Idea), "one")
                .unwrap();
            s.commit_capture_reliable(
                &context(&s),
                &id,
                1,
                CaptureType::Idea,
                "one",
                &Uuid::new_v4().to_string(),
                &Uuid::new_v4().to_string(),
            )
            .unwrap();
        }
        let s = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        assert!(s.get_capture_draft().unwrap().is_none());
        assert_eq!(
            s.store
                .connection
                .query_row(
                    "SELECT count(*) FROM capture_commits WHERE capture_id=?1",
                    [id],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
            1
        )
    }
    #[test]
    fn shortcut_business_rejects_invalid_candidate_without_receipt() {
        let root = TestStoreRoot::new();
        let mut s = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        let op = context(&s);
        assert!(s
            .update_shortcut_policy(&op, 1, true, Some("KeyI"))
            .is_err());
        assert_eq!(s.shortcut_policy().unwrap().version, 1);
        assert!(s.business_receipt(&op.operation_id).unwrap().is_none())
    }
    #[test]
    fn shortcut_business_cas_preserves_last_committed_policy() {
        let root = TestStoreRoot::new();
        let mut s = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        s.update_shortcut_policy(&context(&s), 1, true, Some("Command+KeyI"))
            .unwrap();
        assert!(s
            .update_shortcut_policy(&context(&s), 1, true, Some("Command+KeyJ"))
            .is_err());
        let p = s.shortcut_policy().unwrap();
        assert_eq!(
            (p.enabled, p.accelerator, p.version),
            (true, Some("Command+KeyI".into()), 2)
        )
    }
    #[test]
    fn s03_db_cas_failure_is_explicit_and_policy_unchanged() {
        let root = TestStoreRoot::new();
        let mut s = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        let op = context(&s);
        assert_eq!(
            s.update_shortcut_policy(&op, 9, true, Some("Command+KeyI"))
                .unwrap_err()
                .code,
            ErrorCode::VersionConflict
        );
        assert_eq!(
            s.business_receipt(&op.operation_id)
                .unwrap()
                .unwrap()
                .outcome,
            "explicit_failed"
        );
        assert_eq!(s.shortcut_policy().unwrap().version, 1)
    }
    #[test]
    fn shortcut_business_commit_survives_store_reopen() {
        let root = TestStoreRoot::new();
        {
            let mut s = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
            s.update_shortcut_policy(&context(&s), 1, true, Some("Command+Shift+KeyI"))
                .unwrap();
        }
        let s = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        let p = s.shortcut_policy().unwrap();
        assert!(p.enabled);
        assert_eq!(p.accelerator.as_deref(), Some("Shift+Command+KeyI"))
    }
    #[test]
    fn s05_committed_disable_survives_reopen() {
        let root = TestStoreRoot::new();
        {
            let mut s = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
            s.update_shortcut_policy(&context(&s), 1, true, Some("Command+KeyI"))
                .unwrap();
            s.update_shortcut_policy(&context(&s), 2, false, Some("Command+KeyI"))
                .unwrap();
        }
        let p = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap())
            .shortcut_policy()
            .unwrap();
        assert!(!p.enabled);
        assert_eq!(p.version, 3)
    }
    #[test]
    fn s06_unsupported_desired_shortcut_never_changes_authoritative_policy() {
        let root = TestStoreRoot::new();
        let mut s = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        assert!(s
            .update_shortcut_policy(&context(&s), 1, true, Some("Command+bad-key!"))
            .is_err());
        assert!(!s.shortcut_policy().unwrap().enabled)
    }
    #[test]
    fn shortcut_business_prepared_operation_resumes_same_binding() {
        let root = TestStoreRoot::new();
        let mut s = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        let op = context(&s);
        let digest = "shortcut:1:true:Some(\"Command+KeyI\")";
        prepared_receipt(&s, &op, digest);
        let result = s
            .update_shortcut_policy(&op, 1, true, Some("Command+KeyI"))
            .unwrap();
        assert!(result.replayed);
        assert_eq!(
            s.business_receipt(&op.operation_id)
                .unwrap()
                .unwrap()
                .outcome,
            "committed"
        );
        assert!(s.shortcut_policy().unwrap().enabled)
    }
    #[test]
    fn idea_seed_has_no_implicit_conversion_or_conversion_receipt() {
        let root = TestStoreRoot::new();
        let mut s = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        let (id, _) = seed_idea(&mut s, "cancel");
        assert_eq!(
            s.store
                .connection
                .query_row(
                    "SELECT count(*) FROM idea_conversions WHERE idea_id=?1",
                    [id],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
            0
        );
        assert_eq!(
            s.store
                .connection
                .query_row(
                    "SELECT count(*) FROM command_receipts WHERE capability='D2CommandV1'",
                    [],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
            1
        )
    }
    #[test]
    fn i02_three_conversion_types_create_exact_authoritative_type() {
        for target_type in [
            ConversionTargetType::Task,
            ConversionTargetType::Project,
            ConversionTargetType::Knowledge,
        ] {
            let root = TestStoreRoot::new();
            let mut s = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
            let (id, v) = seed_idea(&mut s, "source");
            let (_, _, target) = conversion(&mut s, &id, v, target_type.clone());
            let got = s.idea_conversion(&id).unwrap().unwrap();
            assert_eq!(got.target_id, target);
            assert_eq!(got.target_type, target_type.code())
        }
    }
    #[test]
    fn i03_conversion_lost_ack_replay_is_single_target() {
        let root = TestStoreRoot::new();
        let mut s = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        let (id, v) = seed_idea(&mut s, "source");
        let op = context(&s);
        let cid = Uuid::new_v4().to_string();
        let target = Uuid::new_v4().to_string();
        s.convert_idea(
            &op,
            &id,
            v,
            &cid,
            ConversionTargetType::Task,
            &target,
            "target",
            "",
            &[],
        )
        .unwrap();
        assert!(
            s.convert_idea(
                &op,
                &id,
                v,
                &cid,
                ConversionTargetType::Task,
                &target,
                "target",
                "",
                &[]
            )
            .unwrap()
            .replayed
        );
        assert_eq!(
            s.store
                .connection
                .query_row("SELECT count(*) FROM tasks WHERE id=?1", [target], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            1
        )
    }
    #[test]
    fn i04_original_conversion_identity_replays_after_reopen() {
        let root = TestStoreRoot::new();
        let (id, op, cid, target) = {
            let mut s = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
            let (id, v) = seed_idea(&mut s, "source");
            let op = context(&s);
            let cid = Uuid::new_v4().to_string();
            let target = Uuid::new_v4().to_string();
            s.convert_idea(
                &op,
                &id,
                v,
                &cid,
                ConversionTargetType::Task,
                &target,
                "target",
                "",
                &[],
            )
            .unwrap();
            (id, op, cid, target)
        };
        let mut s = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        assert!(
            s.convert_idea(
                &op,
                &id,
                1,
                &cid,
                ConversionTargetType::Task,
                &target,
                "target",
                "",
                &[]
            )
            .unwrap()
            .replayed
        )
    }
    #[test]
    fn i05_competing_conversion_cannot_rebind_existing_target() {
        let root = TestStoreRoot::new();
        let mut s = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        let (id, v) = seed_idea(&mut s, "source");
        let (_, _, target) = conversion(&mut s, &id, v, ConversionTargetType::Task);
        assert_eq!(
            s.convert_idea(
                &context(&s),
                &id,
                v,
                &Uuid::new_v4().to_string(),
                ConversionTargetType::Project,
                &Uuid::new_v4().to_string(),
                "other",
                "",
                &[]
            )
            .unwrap_err()
            .code,
            ErrorCode::IdeaAlreadyConverted
        );
        assert_eq!(s.idea_conversion(&id).unwrap().unwrap().target_id, target)
    }
    #[test]
    fn i06_explicit_conversion_failure_preserves_source() {
        let root = TestStoreRoot::new();
        let mut s = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        let (id, _) = seed_idea(&mut s, "source");
        let op = context(&s);
        assert!(s
            .convert_idea(
                &op,
                &id,
                9,
                &Uuid::new_v4().to_string(),
                ConversionTargetType::Task,
                &Uuid::new_v4().to_string(),
                "target",
                "",
                &[]
            )
            .is_err());
        assert_eq!(s.get_idea(&id).unwrap().status, "inbox");
        assert_eq!(
            s.business_receipt(&op.operation_id)
                .unwrap()
                .unwrap()
                .outcome,
            "explicit_failed"
        )
    }
    #[test]
    fn i07_prepared_conversion_resumes_to_one_terminal_target() {
        let root = TestStoreRoot::new();
        let mut s = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        let (id, v) = seed_idea(&mut s, "source");
        let op = context(&s);
        let cid = Uuid::new_v4().to_string();
        let target = Uuid::new_v4().to_string();
        let digest = format!("convert_idea:{id}:{v}:{cid}:task:{target}:target::[]");
        prepared_receipt(&s, &op, &digest);
        let result = s
            .convert_idea(
                &op,
                &id,
                v,
                &cid,
                ConversionTargetType::Task,
                &target,
                "target",
                "",
                &[],
            )
            .unwrap();
        assert!(result.replayed);
        assert_eq!(
            s.store
                .connection
                .query_row("SELECT count(*) FROM tasks WHERE id=?1", [target], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            1
        );
        assert_eq!(
            s.business_receipt(&op.operation_id)
                .unwrap()
                .unwrap()
                .outcome,
            "committed"
        )
    }
    #[test]
    fn daily_target_routes_read_tombstones_and_keep_original_conversion() {
        let root = TestStoreRoot::new();
        let mut s = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        for (kind, table, route) in [
            (
                ConversionTargetType::Project,
                "projects",
                "projects.management",
            ),
            (
                ConversionTargetType::Knowledge,
                "knowledge_cards",
                "knowledge.editor",
            ),
        ] {
            let (id, v) = seed_idea(&mut s, "original source");
            let (op, conversion_id, target) = conversion(&mut s, &id, v, kind);
            for archived in [false, true] {
                if archived {
                    let sql = if table == "projects" {
                        "UPDATE projects SET archived_at='2026-08-31T00:00:00Z',last_active_sort_order=sort_order,sort_order=NULL WHERE id=?1"
                    } else {
                        "UPDATE knowledge_cards SET archived_at='2026-08-31T00:00:00Z' WHERE id=?1"
                    };
                    s.store.connection.execute(sql, [&target]).unwrap();
                }
                let c = s.idea_conversion(&id).unwrap().unwrap();
                assert_eq!(c.id, conversion_id);
                assert_eq!(c.target_id, target);
                assert_eq!(
                    c.target_snapshot.availability,
                    if archived { "archived" } else { "active" }
                );
                let hint = c
                    .target_snapshot
                    .open_hint
                    .expect("available target has a true navigation route");
                assert_eq!(hint.route, route);
                assert_eq!(hint.target_id, target);
            }
            let sql = if table == "projects" {
                "UPDATE projects SET trashed_at='2026-08-31T00:00:00Z',pre_trash_archived_at=archived_at WHERE id=?1"
            } else {
                "UPDATE knowledge_cards SET trashed_at='2026-08-31T00:00:00Z' WHERE id=?1"
            };
            s.store.connection.execute(sql, [&target]).unwrap();
            let c = s.idea_conversion(&id).unwrap().unwrap();
            assert_eq!(c.target_snapshot.availability, "trashed");
            assert!(c.target_snapshot.open_hint.is_none());
            assert_eq!(c.source_title_snapshot, "original source");
            assert_eq!(
                s.business_receipt(&op.operation_id)
                    .unwrap()
                    .unwrap()
                    .outcome,
                "committed"
            );
        }
    }
    #[test]
    fn t01_task_completed_is_active_with_lifecycle_and_true_route() {
        let root = TestStoreRoot::new();
        let mut s = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        let (id, v) = seed_idea(&mut s, "source");
        let (_, _, target) = conversion(&mut s, &id, v, ConversionTargetType::Task);
        s.store
            .connection
            .execute("UPDATE tasks SET status='completed',completed_at='2026-08-31T00:00:00Z' WHERE id=?1", [target])
            .unwrap();
        let snapshot = s.idea_conversion(&id).unwrap().unwrap().target_snapshot;
        assert_eq!(
            (snapshot.availability, snapshot.lifecycle),
            ("active".into(), Some("completed".into()))
        );
        assert!(snapshot.open_hint.is_some())
    }
    #[test]
    fn t02_missing_target_keeps_source_identity_and_disables_open() {
        let root = TestStoreRoot::new();
        let mut s = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        let (id, v) = seed_idea(&mut s, "source");
        let (_, _, target) = conversion(&mut s, &id, v, ConversionTargetType::Task);
        s.store
            .connection
            .execute("PRAGMA foreign_keys=OFF", [])
            .unwrap();
        s.store
            .connection
            .execute("DELETE FROM tasks WHERE id=?1", [target])
            .unwrap();
        let c = s.idea_conversion(&id).unwrap().unwrap();
        assert_eq!(c.target_snapshot.availability, "missing");
        assert!(c.target_snapshot.open_hint.is_none());
        assert_eq!(c.source_title_snapshot, "source")
    }
    #[test]
    fn t03_retired_project_is_not_archived_or_missing_and_has_no_fake_route() {
        let root = TestStoreRoot::new();
        let mut s = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        let (id, v) = seed_idea(&mut s, "source");
        let (_, _, target) = conversion(&mut s, &id, v, ConversionTargetType::Project);
        s.store
            .connection
            .execute(
                "UPDATE projects SET retired_at='2026-08-31T00:00:00Z',sort_order=NULL WHERE id=?1",
                [target],
            )
            .unwrap();
        let snapshot = s.idea_conversion(&id).unwrap().unwrap().target_snapshot;
        assert_eq!(snapshot.availability, "retired");
        assert!(snapshot.open_hint.is_none())
    }
    #[test]
    fn t04_trashed_target_has_null_route_and_stable_identity() {
        let root = TestStoreRoot::new();
        let mut s = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        let (id, v) = seed_idea(&mut s, "source");
        let (_, _, target) = conversion(&mut s, &id, v, ConversionTargetType::Task);
        s.store
            .connection
            .execute(
                "UPDATE tasks SET trashed_at='2026-08-31T00:00:00Z' WHERE id=?1",
                [&target],
            )
            .unwrap();
        let c = s.idea_conversion(&id).unwrap().unwrap();
        assert_eq!(c.target_id, target);
        assert_eq!(c.target_snapshot.availability, "trashed");
        assert!(c.target_snapshot.open_hint.is_none())
    }
    #[test]
    fn e02_receipt_and_conversion_rows_store_digest_and_snapshots_not_current_body() {
        let root = TestStoreRoot::new();
        let mut s = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        let (id, v) = seed_idea(&mut s, "private source");
        let (op, _, _) = conversion(&mut s, &id, v, ConversionTargetType::Task);
        let row:String=s.store.connection.query_row("SELECT coalesce(result_canonical,'')||coalesce(error_code,'') FROM command_receipts WHERE operation_id=?1",[op.operation_id],|r|r.get(0)).unwrap();
        assert!(!row.contains("private source"));
        assert!(!row.contains("body"))
    }
    #[test]
    fn e03_isolated_reopen_keeps_current_schema_and_generation() {
        let root = TestStoreRoot::new();
        let generation = {
            let s = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
            s.store_generation().unwrap()
        };
        let s = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        assert_eq!(crate::data::store::SCHEMA_VERSION, 8);
        assert_eq!(
            s.store
                .connection
                .query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            crate::data::store::SCHEMA_VERSION
        );
        assert_eq!(s.store_generation().unwrap(), generation)
    }
    #[test]
    fn capture_is_durable_insert_once_and_identity_conflicts() {
        let root = TestStoreRoot::new();
        let mut service = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        let capture = Uuid::new_v4().hyphenated().to_string();
        let ctx = context(&service);
        service
            .save_capture_draft(&ctx, &capture, None, Some(CaptureType::Task), "唯一任务")
            .unwrap();
        drop(service);
        let mut service = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        assert_eq!(
            service.get_capture_draft().unwrap().unwrap().text,
            "唯一任务"
        );
        let op = context(&service);
        let target = Uuid::new_v4().hyphenated().to_string();
        let one = service
            .commit_capture(&op, &capture, 1, CaptureType::Task, "唯一任务", &target)
            .unwrap();
        assert!(!one.replayed);
        let two = service
            .commit_capture(&op, &capture, 1, CaptureType::Task, "唯一任务", &target)
            .unwrap();
        assert!(two.replayed);
        let bad = context(&service);
        assert_eq!(
            service
                .commit_capture(
                    &bad,
                    &capture,
                    1,
                    CaptureType::Idea,
                    "不同",
                    &Uuid::new_v4().hyphenated().to_string()
                )
                .unwrap_err()
                .code,
            ErrorCode::CaptureIdentityConflict
        );
        assert_eq!(
            service
                .store
                .connection
                .query_row("SELECT count(*) FROM tasks WHERE id=?1", [target], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            1
        );
    }
    #[test]
    fn twenty_failure_and_lost_ack_cases_never_drop_or_duplicate_capture() {
        let root = TestStoreRoot::new();
        let mut service = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        let capture = Uuid::new_v4().hyphenated().to_string();
        let create = context(&service);
        service
            .save_capture_draft(
                &create,
                &capture,
                None,
                Some(CaptureType::Task),
                "frozen payload",
            )
            .unwrap();
        let mut failures = 0;
        for version in [0, 2, -1, 99] {
            let result = service.commit_capture(
                &context(&service),
                &capture,
                version,
                CaptureType::Task,
                "frozen payload",
                &Uuid::new_v4().hyphenated().to_string(),
            );
            assert!(result.is_err());
            failures += 1;
        }
        let result = service.commit_capture(
            &context(&service),
            &capture,
            1,
            CaptureType::Idea,
            "frozen payload",
            &Uuid::new_v4().hyphenated().to_string(),
        );
        assert!(result.is_err());
        failures += 1;
        for text in ["", "changed", " frozen payload ", "Frozen payload"] {
            let result = service.commit_capture(
                &context(&service),
                &capture,
                1,
                CaptureType::Task,
                text,
                &Uuid::new_v4().hyphenated().to_string(),
            );
            assert!(result.is_err());
            failures += 1;
        }
        for target in [
            "not-a-uuid".to_owned(),
            Uuid::nil().hyphenated().to_string(),
            "00000000-0000-1000-8000-000000000000".to_owned(),
        ] {
            let result = service.commit_capture(
                &context(&service),
                &capture,
                1,
                CaptureType::Task,
                "frozen payload",
                &target,
            );
            assert!(result.is_err());
            failures += 1;
        }
        let mut bad_generation = context(&service);
        bad_generation.store_generation = Uuid::new_v4().hyphenated().to_string();
        assert!(service
            .commit_capture(
                &bad_generation,
                &capture,
                1,
                CaptureType::Task,
                "frozen payload",
                &Uuid::new_v4().hyphenated().to_string()
            )
            .is_err());
        failures += 1;
        let bad_operation = OperationContext {
            operation_id: "bad".into(),
            store_generation: service.store_generation().unwrap(),
        };
        assert!(service
            .commit_capture(
                &bad_operation,
                &capture,
                1,
                CaptureType::Task,
                "frozen payload",
                &Uuid::new_v4().hyphenated().to_string()
            )
            .is_err());
        failures += 1;
        assert_eq!(failures, 14);
        assert_eq!(
            service.get_capture_draft().unwrap().unwrap().text,
            "frozen payload"
        );
        assert_eq!(
            service
                .store
                .connection
                .query_row("SELECT count(*) FROM tasks", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            0
        );
        let operation = context(&service);
        let target = Uuid::new_v4().hyphenated().to_string();
        let committed = service
            .commit_capture(
                &operation,
                &capture,
                1,
                CaptureType::Task,
                "frozen payload",
                &target,
            )
            .unwrap();
        assert!(!committed.replayed);
        for _ in 0..6 {
            assert!(
                service
                    .commit_capture(
                        &operation,
                        &capture,
                        1,
                        CaptureType::Task,
                        "frozen payload",
                        &target
                    )
                    .unwrap()
                    .replayed
            );
        }
        assert_eq!(failures + 6, 20);
        assert_eq!(
            service
                .store
                .connection
                .query_row("SELECT count(*) FROM tasks WHERE id=?1", [&target], |r| r
                    .get::<_, i64>(
                    0
                ))
                .unwrap(),
            1
        );
        assert_eq!(
            service
                .store
                .connection
                .query_row("SELECT title FROM tasks WHERE id=?1", [&target], |r| r
                    .get::<_, String>(
                    0
                ))
                .unwrap(),
            "frozen payload"
        );
    }
    #[test]
    fn ideas_lifecycle_search_and_three_atomic_conversions() {
        for target_type in [
            ConversionTargetType::Task,
            ConversionTargetType::Project,
            ConversionTargetType::Knowledge,
        ] {
            let root = TestStoreRoot::new();
            let mut service = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
            let id = Uuid::new_v4().hyphenated().to_string();
            service
                .create_idea(
                    &context(&service),
                    &id,
                    &IdeaPayload {
                        title: "转换来源".into(),
                        notes: "可检索备注".into(),
                        tags: vec!["灵感".into()],
                    },
                )
                .unwrap();
            assert_eq!(
                service
                    .list_ideas(None, Some("灵感"), false)
                    .unwrap()
                    .ideas
                    .len(),
                1
            );
            let target = Uuid::new_v4().hyphenated().to_string();
            service
                .convert_idea(
                    &context(&service),
                    &id,
                    1,
                    &Uuid::new_v4().hyphenated().to_string(),
                    target_type,
                    &target,
                    "目标",
                    "知识正文",
                    &["标签".into()],
                )
                .unwrap();
            let idea = service.get_idea(&id).unwrap();
            assert_eq!(idea.status, "processed");
            assert_eq!(idea.conversion.unwrap().target_id, target);
        }
    }
    #[test]
    fn idea_trash_and_restore_preserve_identity_content_tags_and_conversion() {
        let root = TestStoreRoot::new();
        let mut service = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        let id = Uuid::new_v4().hyphenated().to_string();
        service
            .create_idea(
                &context(&service),
                &id,
                &IdeaPayload {
                    title: "可恢复想法".into(),
                    notes: "正文不得物理删除".into(),
                    tags: vec!["回收站".into(), "验收".into()],
                },
            )
            .unwrap();
        let target = Uuid::new_v4().hyphenated().to_string();
        service
            .convert_idea(
                &context(&service),
                &id,
                1,
                &Uuid::new_v4().hyphenated().to_string(),
                ConversionTargetType::Task,
                &target,
                "转换目标",
                "",
                &[],
            )
            .unwrap();
        let trash = context(&service);
        let committed = service.move_idea_to_trash(&trash, &id, 2).unwrap();
        assert!(!committed.replayed);
        assert!(service.move_idea_to_trash(&trash, &id, 2).unwrap().replayed);
        assert!(service
            .list_ideas(None, None, true)
            .unwrap()
            .ideas
            .is_empty());
        let trashed = service.list_trashed_ideas(Some("回收站")).unwrap();
        assert_eq!(trashed.ideas.len(), 1);
        let trashed_idea = &trashed.ideas[0];
        assert_eq!(trashed_idea.id, id);
        assert_eq!(trashed_idea.version, 3);
        assert_eq!(trashed_idea.status, "processed");
        assert_eq!(trashed_idea.notes, "正文不得物理删除");
        assert_eq!(trashed_idea.tags, vec!["回收站", "验收"]);
        assert_eq!(trashed_idea.conversion.as_ref().unwrap().target_id, target);
        assert!(trashed_idea.trashed_at.is_some());
        assert!(service
            .set_idea_status(&context(&service), &id, 2, "inbox")
            .is_err());

        service
            .restore_idea_from_trash(&context(&service), &id, 3)
            .unwrap();
        assert!(service.list_trashed_ideas(None).unwrap().ideas.is_empty());
        let restored = service.get_idea(&id).unwrap();
        assert_eq!(restored.id, id);
        assert_eq!(restored.version, 4);
        assert_eq!(restored.status, "processed");
        assert_eq!(restored.tags, vec!["回收站", "验收"]);
        assert_eq!(restored.conversion.unwrap().target_id, target);
        assert!(restored.trashed_at.is_none());
        assert!(service
            .restore_idea_from_trash(&context(&service), &id, 4)
            .is_err());
        assert_eq!(
            service
                .store
                .connection
                .query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            crate::data::store::SCHEMA_VERSION
        );
    }
    #[test]
    fn accelerator_is_canonical_and_rejects_ambiguous_input() {
        assert_eq!(
            validate_accelerator("Command+Shift+KeyI").unwrap(),
            "Shift+Command+KeyI"
        );
        for bad in [
            "KeyI",
            "Command",
            "Command+Command+KeyI",
            "Command+KeyI+KeyK",
            "Command+⌘",
        ] {
            assert!(validate_accelerator(bad).is_err(), "{bad}");
        }
    }
}
