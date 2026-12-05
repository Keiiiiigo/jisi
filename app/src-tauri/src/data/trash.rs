use crate::data::detail::OperationStatus;
use crate::data::domain::D2Service;
use crate::data::error::{ErrorCode, WorkbenchError};
use crate::data::store::utc_timestamp;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use rmcp::schemars;
use rusqlite::{params, OptionalExtension, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use uuid::Uuid;

const CAPABILITY: &str = "TrashCommandV1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TrashFilter {
    All,
    Task,
    Project,
    Idea,
    KnowledgeCard,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ListTrashV1Request {
    pub schema_version: i64,
    pub filter: TrashFilter,
    pub cursor: Option<String>,
    pub limit: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProjectLifecycle {
    Active,
    Archived,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TrashConversionTargetV1 {
    pub target_type: String,
    pub target_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "rootKind", rename_all = "snake_case")]
pub enum TrashItemV1 {
    Task {
        id: String,
        title: String,
        version: i64,
        #[serde(rename = "trashedAt")]
        trashed_at: String,
        status: String,
        #[serde(rename = "isCurrent")]
        is_current: bool,
    },
    Project {
        id: String,
        title: String,
        version: i64,
        #[serde(rename = "trashedAt")]
        trashed_at: String,
        #[serde(rename = "originalLifecycle")]
        original_lifecycle: ProjectLifecycle,
        #[serde(rename = "preTrashSortOrder")]
        pre_trash_sort_order: Option<i64>,
        #[serde(rename = "taskMigrationReversible")]
        task_migration_reversible: bool,
    },
    Idea {
        id: String,
        title: String,
        version: i64,
        #[serde(rename = "trashedAt")]
        trashed_at: String,
        status: String,
        #[serde(rename = "conversionTarget")]
        conversion_target: Option<TrashConversionTargetV1>,
    },
    KnowledgeCard {
        id: String,
        title: String,
        version: i64,
        #[serde(rename = "trashedAt")]
        trashed_at: String,
        #[serde(rename = "archivedAt")]
        archived_at: Option<String>,
    },
}
impl TrashItemV1 {
    fn key(&self) -> (&str, u8, &str) {
        match self {
            Self::Task { id, trashed_at, .. } => (trashed_at, 0, id),
            Self::Project { id, trashed_at, .. } => (trashed_at, 1, id),
            Self::Idea { id, trashed_at, .. } => (trashed_at, 2, id),
            Self::KnowledgeCard { id, trashed_at, .. } => (trashed_at, 3, id),
        }
    }
    fn kind(&self) -> &'static str {
        match self {
            Self::Task { .. } => "task",
            Self::Project { .. } => "project",
            Self::Idea { .. } => "idea",
            Self::KnowledgeCard { .. } => "knowledge_card",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ListTrashV1Response {
    pub items: Vec<TrashItemV1>,
    pub read_boundary: i64,
    pub trash_revision: i64,
    pub next_cursor: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProjectTaskCountsV1 {
    pub todo: i64,
    pub in_progress: i64,
    pub completed: i64,
    pub archived: i64,
    pub needs_repair: i64,
    pub trashed_total: i64,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProjectTrashImpactV1 {
    pub task_project_assignment_changes: i64,
    pub task_migration_reversible: bool,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PreviewProjectTrashV1Request {
    pub schema_version: i64,
    pub project_id: String,
    pub target_project_id: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PreviewProjectTrashV1Response {
    pub preview_token: String,
    pub read_boundary: i64,
    pub project_id: String,
    pub project_version: i64,
    pub original_lifecycle: ProjectLifecycle,
    pub pre_trash_sort_order: Option<i64>,
    pub projects_revision: i64,
    pub target_project_id: Option<String>,
    pub target_project_version: Option<i64>,
    pub task_set_count: i64,
    pub task_set_digest: String,
    pub task_counts: ProjectTaskCountsV1,
    pub impact: ProjectTrashImpactV1,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TrashWriteContextV1 {
    pub operation_id: String,
    pub store_generation: String,
    pub actor: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(
    tag = "rootKind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum MoveToTrashV1Request {
    Task {
        id: String,
        object_version: i64,
    },
    Project {
        id: String,
        object_version: i64,
        projects_revision: i64,
        read_boundary: i64,
        target_project_id: Option<String>,
        target_project_version: Option<i64>,
        task_set_count: i64,
        task_set_digest: String,
        preview_token: String,
    },
    Idea {
        id: String,
        object_version: i64,
    },
    KnowledgeCard {
        id: String,
        object_version: i64,
    },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(
    tag = "rootKind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum RestoreFromTrashV1Request {
    Task {
        id: String,
        object_version: i64,
    },
    Project {
        id: String,
        object_version: i64,
        projects_revision: i64,
    },
    Idea {
        id: String,
        object_version: i64,
    },
    KnowledgeCard {
        id: String,
        object_version: i64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AffectedProjectV1 {
    pub id: String,
    pub sort_order: Option<i64>,
    pub version: i64,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProjectsSnapshotV1 {
    pub collection_version: i64,
    pub read_boundary: i64,
    pub affected_projects: Vec<AffectedProjectV1>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MigratedTaskSetV1 {
    pub count: i64,
    pub before_digest: String,
    pub after_digest: String,
    pub target_project_id: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrashCommandResultV1 {
    pub operation_id: String,
    pub outcome: OperationStatus,
    pub commit_seq: Option<i64>,
    pub replayed: bool,
    pub root_kind: String,
    pub root_id: String,
    pub object_version: Option<i64>,
    pub trash_revision: Option<i64>,
    pub root_snapshot: Option<Value>,
    pub projects_snapshot: Option<ProjectsSnapshotV1>,
    pub projects_revision: Option<i64>,
    pub ideas_revision: Option<i64>,
    pub current_cleared: Option<bool>,
    pub migrated_task_set: Option<MigratedTaskSetV1>,
    pub error_code: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Cursor {
    schema_version: i64,
    filter: TrashFilter,
    read_boundary: i64,
    last_trashed_at: String,
    last_root_kind: String,
    last_id: String,
    checksum: String,
}

impl D2Service {
    pub fn list_trash_v1(
        &self,
        r: &ListTrashV1Request,
    ) -> Result<ListTrashV1Response, WorkbenchError> {
        if r.schema_version != 1 || r.limit == 0 || r.limit > 100 {
            return Err(err(
                ErrorCode::ValidationFailed,
                "invalid trash list envelope",
            ));
        }
        let boundary: i64 = self
            .store
            .connection
            .query_row(
                "SELECT commit_seq FROM store_metadata WHERE id=1",
                [],
                |x| x.get(0),
            )
            .map_err(db)?;
        let cursor = r.cursor.as_deref().map(decode_cursor).transpose()?;
        if let Some(c) = &cursor {
            if c.schema_version != 1 || c.filter != r.filter {
                return Err(err(
                    ErrorCode::ValidationFailed,
                    "cursor does not match filter",
                ));
            }
            if c.read_boundary != boundary {
                return Err(err(
                    ErrorCode::ResyncRequired,
                    "trash read boundary changed",
                ));
            }
        }
        let mut items = Vec::new();
        if matches!(r.filter, TrashFilter::All | TrashFilter::Task) {
            let mut s=self.store.connection.prepare("SELECT id,title,version,trashed_at,status,is_current FROM tasks WHERE trashed_at IS NOT NULL").map_err(db)?;
            let rows = s
                .query_map([], |x| {
                    Ok(TrashItemV1::Task {
                        id: x.get(0)?,
                        title: x.get(1)?,
                        version: x.get(2)?,
                        trashed_at: x.get(3)?,
                        status: x.get(4)?,
                        is_current: x.get::<_, i64>(5)? != 0,
                    })
                })
                .map_err(db)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(db)?;
            items.extend(rows)
        }
        if matches!(r.filter, TrashFilter::All | TrashFilter::Project) {
            let mut s=self.store.connection.prepare("SELECT id,name,version,trashed_at,pre_trash_archived_at,pre_trash_sort_order FROM projects WHERE trashed_at IS NOT NULL").map_err(db)?;
            let rows = s
                .query_map([], |x| {
                    let a: Option<String> = x.get(4)?;
                    Ok(TrashItemV1::Project {
                        id: x.get(0)?,
                        title: x.get(1)?,
                        version: x.get(2)?,
                        trashed_at: x.get(3)?,
                        original_lifecycle: if a.is_some() {
                            ProjectLifecycle::Archived
                        } else {
                            ProjectLifecycle::Active
                        },
                        pre_trash_sort_order: x.get(5)?,
                        task_migration_reversible: false,
                    })
                })
                .map_err(db)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(db)?;
            items.extend(rows)
        }
        if matches!(r.filter, TrashFilter::All | TrashFilter::Idea) {
            let mut s=self.store.connection.prepare("SELECT i.id,i.title,i.version,i.trashed_at,i.status,c.target_type,coalesce(c.task_id,c.project_id,c.knowledge_card_id) FROM ideas i LEFT JOIN idea_conversions c ON c.idea_id=i.id WHERE i.trashed_at IS NOT NULL").map_err(db)?;
            let rows = s
                .query_map([], |x| {
                    let t: Option<String> = x.get(5)?;
                    let id: Option<String> = x.get(6)?;
                    Ok(TrashItemV1::Idea {
                        id: x.get(0)?,
                        title: x.get(1)?,
                        version: x.get(2)?,
                        trashed_at: x.get(3)?,
                        status: x.get(4)?,
                        conversion_target: t.zip(id).map(|(target_type, target_id)| {
                            TrashConversionTargetV1 {
                                target_type,
                                target_id,
                            }
                        }),
                    })
                })
                .map_err(db)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(db)?;
            items.extend(rows)
        }
        if matches!(r.filter, TrashFilter::All | TrashFilter::KnowledgeCard) {
            let mut s=self.store.connection.prepare("SELECT id,title,version,trashed_at,archived_at FROM knowledge_cards WHERE trashed_at IS NOT NULL").map_err(db)?;
            let rows = s
                .query_map([], |x| {
                    Ok(TrashItemV1::KnowledgeCard {
                        id: x.get(0)?,
                        title: x.get(1)?,
                        version: x.get(2)?,
                        trashed_at: x.get(3)?,
                        archived_at: x.get(4)?,
                    })
                })
                .map_err(db)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(db)?;
            items.extend(rows)
        }
        items.sort_by(|a, b| cmp_key(a.key(), b.key()));
        if let Some(c) = &cursor {
            let rank = rank(&c.last_root_kind)?;
            items.retain(|i| {
                cmp_key(i.key(), (&c.last_trashed_at, rank, &c.last_id)) == Ordering::Greater
            })
        }
        let more = items.len() > r.limit;
        items.truncate(r.limit);
        let next_cursor = if more {
            items
                .last()
                .map(|x| encode_cursor(r.filter, boundary, x))
                .transpose()?
        } else {
            None
        };
        Ok(ListTrashV1Response {
            items,
            read_boundary: boundary,
            trash_revision: boundary,
            next_cursor,
        })
    }
    pub fn preview_project_trash_v1(
        &self,
        r: &PreviewProjectTrashV1Request,
    ) -> Result<PreviewProjectTrashV1Response, WorkbenchError> {
        if r.schema_version != 1 {
            return Err(err(ErrorCode::ValidationFailed, "invalid preview schema"));
        }
        uuid(&r.project_id)?;
        if let Some(t) = r.target_project_id.as_deref() {
            uuid(t)?;
            if t == r.project_id {
                return Err(err(
                    ErrorCode::ValidationFailed,
                    "source and target must differ",
                ));
            }
        }
        preview(
            &self.store.connection,
            &r.project_id,
            r.target_project_id.as_deref(),
        )
    }
    pub fn move_to_trash_v1(
        &mut self,
        c: &TrashWriteContextV1,
        r: &MoveToTrashV1Request,
    ) -> Result<TrashCommandResultV1, WorkbenchError> {
        validate_context(self, c)?;
        validate_move(r)?;
        let (kind, id) = move_identity(r);
        let digest = request_digest(c, r)?;
        self.run(c, kind, id, &digest, |tx, now| move_root(tx, r, now))
    }
    pub fn restore_from_trash_v1(
        &mut self,
        c: &TrashWriteContextV1,
        r: &RestoreFromTrashV1Request,
    ) -> Result<TrashCommandResultV1, WorkbenchError> {
        validate_context(self, c)?;
        validate_restore(r)?;
        let (kind, id) = restore_identity(r);
        let digest = request_digest(c, r)?;
        self.run(c, kind, id, &digest, |tx, now| restore_root(tx, r, now))
    }
    fn run(
        &mut self,
        c: &TrashWriteContextV1,
        kind: &str,
        id: &str,
        digest: &str,
        work: impl FnOnce(&Transaction<'_>, &str) -> Result<TrashCommandResultV1, WorkbenchError>,
    ) -> Result<TrashCommandResultV1, WorkbenchError> {
        let old:Option<(String,String,String,Option<String>,Option<String>)>=self.store.connection.query_row("SELECT capability,payload_digest,outcome,result_canonical,error_code FROM command_receipts WHERE operation_id=?1",[&c.operation_id],|x|Ok((x.get(0)?,x.get(1)?,x.get(2)?,x.get(3)?,x.get(4)?))).optional().map_err(db)?;
        let resume_prepared = if let Some((cap, d, outcome, result, code)) = old {
            if cap != CAPABILITY || d != digest {
                return Err(err(
                    ErrorCode::OperationConflict,
                    "operation binding differs",
                ));
            }
            match outcome.as_str() {
                "committed" => {
                    let mut v: TrashCommandResultV1 =
                        serde_json::from_str(result.as_deref().unwrap_or("")).map_err(db)?;
                    v.replayed = true;
                    return Ok(v);
                }
                "explicit_failed" => {
                    return Ok(failed(
                        &c.operation_id,
                        kind,
                        id,
                        code.as_deref().unwrap_or("invariant_violation"),
                        true,
                    ));
                }
                "prepared" => true,
                _ => return Ok(unknown(&c.operation_id, kind, id, true)),
            }
        } else {
            false
        };
        if !resume_prepared {
            let prepared = utc_timestamp()?;
            self.store.connection.execute("INSERT INTO command_receipts(operation_id,actor_id,capability,target_type,target_id,precondition_canonical,payload_digest,outcome,prepared_at) VALUES(?1,?2,?3,?4,?5,?6,?7,'prepared',?8)",params![c.operation_id,c.actor,CAPABILITY,kind,id,format!("store_generation={}",c.store_generation),digest,prepared]).map_err(db)?;
        }
        let now = utc_timestamp()?;
        let tx = self
            .store
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db)?;
        let mut value = match work(&tx, &now) {
            Ok(v) => v,
            Err(e) => {
                drop(tx);
                self.store.connection.execute("UPDATE command_receipts SET outcome='explicit_failed',error_code=?1,finished_at=?2 WHERE operation_id=?3 AND outcome='prepared'",params![e.code.as_str(),now,c.operation_id]).map_err(db)?;
                return Ok(failed(&c.operation_id, kind, id, e.code.as_str(), false));
            }
        };
        tx.execute(
            "UPDATE store_metadata SET commit_seq=commit_seq+1,updated_at=?1 WHERE id=1",
            [&now],
        )
        .map_err(db)?;
        let seq: i64 = tx
            .query_row(
                "SELECT commit_seq FROM store_metadata WHERE id=1",
                [],
                |x| x.get(0),
            )
            .map_err(db)?;
        value.operation_id = c.operation_id.clone();
        value.outcome = OperationStatus::Committed;
        value.commit_seq = Some(seq);
        value.trash_revision = Some(seq);
        if let Some(s) = value.projects_snapshot.as_mut() {
            s.read_boundary = seq
        }
        let encoded = serde_json::to_string(&value).map_err(db)?;
        tx.execute("UPDATE command_receipts SET outcome='committed',result_canonical=?1,commit_seq=?2,finished_at=?3 WHERE operation_id=?4 AND outcome='prepared'",params![encoded,seq,now,c.operation_id]).map_err(db)?;
        tx.commit().map_err(db)?;
        Ok(value)
    }
}

fn move_root(
    tx: &Transaction<'_>,
    r: &MoveToTrashV1Request,
    now: &str,
) -> Result<TrashCommandResultV1, WorkbenchError> {
    match r {
        MoveToTrashV1Request::Task { id, object_version } => {
            let current:Option<i64>=tx.query_row("SELECT is_current FROM tasks WHERE id=?1 AND version=?2 AND trashed_at IS NULL",params![id,object_version],|x|x.get(0)).optional().map_err(db)?;
            let current =
                current.ok_or_else(|| state_error(tx, "tasks", id, *object_version, true))?;
            one(tx.execute("UPDATE tasks SET trashed_at=?1,is_current=0,version=version+1,updated_at=?1 WHERE id=?2",params![now,id]).map_err(db)?)?;
            Ok(base("task", id, *object_version + 1, Some(current != 0)))
        }
        MoveToTrashV1Request::Idea { id, object_version } => {
            ensure(tx, "ideas", id, *object_version, true)?;
            one(tx
                .execute(
                    "UPDATE ideas SET trashed_at=?1,version=version+1,updated_at=?1 WHERE id=?2",
                    params![now, id],
                )
                .map_err(db)?)?;
            bump(tx, "ideas", now)?;
            let mut v = base("idea", id, *object_version + 1, None);
            v.ideas_revision = Some(revision(tx, "ideas")?);
            Ok(v)
        }
        MoveToTrashV1Request::KnowledgeCard { id, object_version } => {
            ensure(tx, "knowledge_cards", id, *object_version, true)?;
            one(tx.execute("UPDATE knowledge_cards SET trashed_at=?1,version=version+1,updated_at=?1 WHERE id=?2",params![now,id]).map_err(db)?)?;
            Ok(base("knowledge_card", id, *object_version + 1, None))
        }
        MoveToTrashV1Request::Project {
            id,
            object_version,
            projects_revision,
            read_boundary,
            target_project_id,
            target_project_version,
            task_set_count,
            task_set_digest,
            preview_token,
        } => {
            if target_project_id.as_deref() == Some(id) {
                return Err(err(
                    ErrorCode::ValidationFailed,
                    "source and target must differ",
                ));
            }
            if revision(tx, "projects")? != *projects_revision {
                return Err(err(
                    ErrorCode::CollectionConflict,
                    "projects revision changed",
                ));
            }
            let boundary: i64 = tx
                .query_row("SELECT commit_seq FROM store_metadata", [], |x| x.get(0))
                .map_err(db)?;
            if boundary != *read_boundary {
                return Err(err(ErrorCode::TaskSetConflict, "preview boundary changed"));
            }
            let p = preview(tx, id, target_project_id.as_deref())?;
            if p.project_version != *object_version {
                return Err(err(ErrorCode::VersionConflict, "project version changed"));
            }
            if p.target_project_version != *target_project_version {
                return Err(err(ErrorCode::VersionConflict, "target version changed"));
            }
            if p.task_set_count != *task_set_count
                || p.task_set_digest != *task_set_digest
                || p.preview_token != *preview_token
            {
                return Err(err(ErrorCode::TaskSetConflict, "project task set changed"));
            }
            let before_rows = task_rows(tx, id)?;
            tx.execute("UPDATE tasks SET project_id=?1,version=version+1,updated_at=?2 WHERE project_id=?3",params![target_project_id,now,id]).map_err(db)?;
            let after = task_digest(
                &before_rows
                    .iter()
                    .map(|(id, v, _)| (id.clone(), v + 1, target_project_id.clone()))
                    .collect::<Vec<_>>(),
            )?;
            let mut affected = Vec::new();
            match p.original_lifecycle {
                ProjectLifecycle::Active => {
                    let pos = p.pre_trash_sort_order.ok_or_else(|| {
                        err(ErrorCode::InvariantViolation, "missing project ordinal")
                    })?;
                    one(tx.execute("UPDATE projects SET trashed_at=?1,archived_at=?1,pre_trash_archived_at=NULL,pre_trash_sort_order=?2,last_active_sort_order=?2,sort_order=NULL,version=version+1,updated_at=?1 WHERE id=?3",params![now,pos,id]).map_err(db)?)?;
                    affected.push(project_row(tx, id)?);
                    for shifted in project_ids(tx, "sort_order>?1 ORDER BY sort_order,id", pos)? {
                        tx.execute("UPDATE projects SET sort_order=sort_order-1,version=version+1,updated_at=?1 WHERE id=?2",params![now,shifted]).map_err(db)?;
                        affected.push(project_row(tx, &shifted)?)
                    }
                }
                ProjectLifecycle::Archived => {
                    one(tx.execute("UPDATE projects SET trashed_at=?1,pre_trash_archived_at=archived_at,pre_trash_sort_order=NULL,version=version+1,updated_at=?1 WHERE id=?2",params![now,id]).map_err(db)?)?;
                    affected.push(project_row(tx, id)?)
                }
            }
            bump(tx, "projects", now)?;
            affected.sort_by(|a, b| a.id.cmp(&b.id));
            let rev = revision(tx, "projects")?;
            let mut v = base("project", id, *object_version + 1, None);
            v.projects_revision = Some(rev);
            v.projects_snapshot = Some(ProjectsSnapshotV1 {
                collection_version: rev,
                read_boundary: 0,
                affected_projects: affected,
            });
            v.migrated_task_set = Some(MigratedTaskSetV1 {
                count: *task_set_count,
                before_digest: p.task_set_digest,
                after_digest: after,
                target_project_id: target_project_id.clone(),
            });
            Ok(v)
        }
    }
}

fn restore_root(
    tx: &Transaction<'_>,
    r: &RestoreFromTrashV1Request,
    now: &str,
) -> Result<TrashCommandResultV1, WorkbenchError> {
    match r {
        RestoreFromTrashV1Request::Task { id, object_version } => {
            ensure(tx, "tasks", id, *object_version, false)?;
            one(tx.execute("UPDATE tasks SET trashed_at=NULL,is_current=0,version=version+1,updated_at=?1 WHERE id=?2",params![now,id]).map_err(db)?)?;
            Ok(base("task", id, *object_version + 1, Some(false)))
        }
        RestoreFromTrashV1Request::Idea { id, object_version } => {
            ensure(tx, "ideas", id, *object_version, false)?;
            one(tx
                .execute(
                    "UPDATE ideas SET trashed_at=NULL,version=version+1,updated_at=?1 WHERE id=?2",
                    params![now, id],
                )
                .map_err(db)?)?;
            bump(tx, "ideas", now)?;
            let mut v = base("idea", id, *object_version + 1, None);
            v.ideas_revision = Some(revision(tx, "ideas")?);
            Ok(v)
        }
        RestoreFromTrashV1Request::KnowledgeCard { id, object_version } => {
            ensure(tx, "knowledge_cards", id, *object_version, false)?;
            one(tx.execute("UPDATE knowledge_cards SET trashed_at=NULL,version=version+1,updated_at=?1 WHERE id=?2",params![now,id]).map_err(db)?)?;
            Ok(base("knowledge_card", id, *object_version + 1, None))
        }
        RestoreFromTrashV1Request::Project {
            id,
            object_version,
            projects_revision,
        } => {
            if revision(tx, "projects")? != *projects_revision {
                return Err(err(
                    ErrorCode::CollectionConflict,
                    "projects revision changed",
                ));
            }
            let row:Option<(i64,Option<String>,Option<String>,Option<i64>)>=tx.query_row("SELECT version,trashed_at,pre_trash_archived_at,pre_trash_sort_order FROM projects WHERE id=?1",[id],|x|Ok((x.get(0)?,x.get(1)?,x.get(2)?,x.get(3)?))).optional().map_err(db)?;
            let (actual, trash, pre_archive, pre_sort) =
                row.ok_or_else(|| err(ErrorCode::NotFound, "project not found"))?;
            if actual != *object_version {
                return Err(err(ErrorCode::VersionConflict, "project version changed"));
            }
            if trash.is_none() {
                return Err(err(ErrorCode::NotTrashed, "project is not trashed"));
            }
            let mut affected = Vec::new();
            if pre_archive.is_some() {
                one(tx.execute("UPDATE projects SET trashed_at=NULL,pre_trash_archived_at=NULL,pre_trash_sort_order=NULL,version=version+1,updated_at=?1 WHERE id=?2",params![now,id]).map_err(db)?)?;
                affected.push(project_row(tx, id)?)
            } else {
                let count:i64=tx.query_row("SELECT count(*) FROM projects WHERE retired_at IS NULL AND archived_at IS NULL AND trashed_at IS NULL",[],|x|x.get(0)).map_err(db)?;
                let pos = pre_sort
                    .ok_or_else(|| err(ErrorCode::InvariantViolation, "missing saved ordinal"))?
                    .min(count);
                for shifted in
                    project_ids(tx, "sort_order>=?1 ORDER BY sort_order DESC,id DESC", pos)?
                {
                    tx.execute("UPDATE projects SET sort_order=sort_order+1,version=version+1,updated_at=?1 WHERE id=?2",params![now,shifted]).map_err(db)?;
                    affected.push(project_row(tx, &shifted)?)
                }
                one(tx.execute("UPDATE projects SET trashed_at=NULL,archived_at=NULL,pre_trash_archived_at=NULL,pre_trash_sort_order=NULL,sort_order=?1,last_active_sort_order=?1,version=version+1,updated_at=?2 WHERE id=?3",params![pos,now,id]).map_err(db)?)?;
                affected.push(project_row(tx, id)?)
            }
            bump(tx, "projects", now)?;
            affected.sort_by(|a, b| a.id.cmp(&b.id));
            let rev = revision(tx, "projects")?;
            let mut v = base("project", id, *object_version + 1, None);
            v.projects_revision = Some(rev);
            v.projects_snapshot = Some(ProjectsSnapshotV1 {
                collection_version: rev,
                read_boundary: 0,
                affected_projects: affected,
            });
            Ok(v)
        }
    }
}

fn preview(
    c: &rusqlite::Connection,
    id: &str,
    target: Option<&str>,
) -> Result<PreviewProjectTrashV1Response, WorkbenchError> {
    let row: Option<(
        i64,
        Option<i64>,
        Option<String>,
        Option<String>,
        Option<String>,
    )> = c
        .query_row(
            "SELECT version,sort_order,archived_at,retired_at,trashed_at FROM projects WHERE id=?1",
            [id],
            |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?, x.get(3)?, x.get(4)?)),
        )
        .optional()
        .map_err(db)?;
    let (version, sort, archive, retired, trash) =
        row.ok_or_else(|| err(ErrorCode::NotFound, "project not found"))?;
    if retired.is_some() {
        return Err(err(
            ErrorCode::ProjectTrashRequiresMigration,
            "retired project cannot enter trash",
        ));
    }
    if trash.is_some() {
        return Err(err(ErrorCode::AlreadyTrashed, "project is already trashed"));
    }
    let target_version = if let Some(t) = target {
        if t == id {
            return Err(err(
                ErrorCode::ValidationFailed,
                "source and target must differ",
            ));
        }
        let row: Option<(i64, Option<String>, Option<String>, Option<String>)> = c
            .query_row(
                "SELECT version,archived_at,retired_at,trashed_at FROM projects WHERE id=?1",
                [t],
                |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?, x.get(3)?)),
            )
            .optional()
            .map_err(db)?;
        let (v, a, r, tr) =
            row.ok_or_else(|| err(ErrorCode::NotFound, "target project not found"))?;
        if a.is_some() || r.is_some() || tr.is_some() {
            return Err(err(ErrorCode::TargetInactive, "target project is inactive"));
        }
        Some(v)
    } else {
        None
    };
    let boundary: i64 = c
        .query_row("SELECT commit_seq FROM store_metadata", [], |x| x.get(0))
        .map_err(db)?;
    let project_rev = revision(c, "projects")?;
    let rows = task_rows(c, id)?;
    let counts = task_counts(c, id)?;
    let digest = task_digest(&rows)?;
    let generation: String = c
        .query_row("SELECT store_generation FROM store_metadata", [], |x| {
            x.get(0)
        })
        .map_err(db)?;
    let lifecycle = if archive.is_some() {
        ProjectLifecycle::Archived
    } else {
        ProjectLifecycle::Active
    };
    let token=sha(&serde_json::to_vec(&json!({"schemaVersion":1,"readBoundary":boundary,"projectId":id,"projectVersion":version,"originalLifecycle":lifecycle,"preTrashSortOrder":sort,"projectsRevision":project_rev,"targetProjectId":target,"targetProjectVersion":target_version,"taskSetCount":rows.len(),"taskSetDigest":digest,"storeGeneration":generation})).map_err(db)?);
    Ok(PreviewProjectTrashV1Response {
        preview_token: token,
        read_boundary: boundary,
        project_id: id.into(),
        project_version: version,
        original_lifecycle: lifecycle,
        pre_trash_sort_order: sort,
        projects_revision: project_rev,
        target_project_id: target.map(str::to_owned),
        target_project_version: target_version,
        task_set_count: rows.len() as i64,
        task_set_digest: digest,
        task_counts: counts,
        impact: ProjectTrashImpactV1 {
            task_project_assignment_changes: rows.len() as i64,
            task_migration_reversible: false,
        },
    })
}
fn task_rows(
    c: &rusqlite::Connection,
    id: &str,
) -> Result<Vec<(String, i64, Option<String>)>, WorkbenchError> {
    let mut s = c
        .prepare("SELECT id,version,project_id FROM tasks WHERE project_id=?1 ORDER BY id")
        .map_err(db)?;
    let rows = s
        .query_map([id], |x| Ok((x.get(0)?, x.get(1)?, x.get(2)?)))
        .map_err(db)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(db)?;
    Ok(rows)
}
fn task_counts(c: &rusqlite::Connection, id: &str) -> Result<ProjectTaskCountsV1, WorkbenchError> {
    let mut s = c
        .prepare("SELECT status,trashed_at FROM tasks WHERE project_id=?1")
        .map_err(db)?;
    let rows = s
        .query_map([id], |x| {
            Ok((
                x.get::<_, Option<String>>(0)?,
                x.get::<_, Option<String>>(1)?,
            ))
        })
        .map_err(db)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(db)?;
    let mut v = ProjectTaskCountsV1 {
        todo: 0,
        in_progress: 0,
        completed: 0,
        archived: 0,
        needs_repair: 0,
        trashed_total: 0,
    };
    for (s, t) in rows {
        match s.as_deref() {
            Some("todo") => v.todo += 1,
            Some("in_progress") => v.in_progress += 1,
            Some("completed") => v.completed += 1,
            Some("archived") => v.archived += 1,
            _ => v.needs_repair += 1,
        }
        if t.is_some() {
            v.trashed_total += 1
        }
    }
    Ok(v)
}
fn task_digest(rows: &[(String, i64, Option<String>)]) -> Result<String, WorkbenchError> {
    let values = rows
        .iter()
        .map(|(id, v, p)| json!({"id":id,"version":v,"project_id":p}))
        .collect::<Vec<_>>();
    Ok(sha(&serde_json::to_vec(&values).map_err(db)?))
}
fn base(kind: &str, id: &str, version: i64, current: Option<bool>) -> TrashCommandResultV1 {
    TrashCommandResultV1 {
        operation_id: String::new(),
        outcome: OperationStatus::Prepared,
        commit_seq: None,
        replayed: false,
        root_kind: kind.into(),
        root_id: id.into(),
        object_version: Some(version),
        trash_revision: None,
        root_snapshot: Some(json!({"id":id,"version":version})),
        projects_snapshot: None,
        projects_revision: None,
        ideas_revision: None,
        current_cleared: current,
        migrated_task_set: None,
        error_code: None,
    }
}
fn failed(op: &str, kind: &str, id: &str, code: &str, replayed: bool) -> TrashCommandResultV1 {
    TrashCommandResultV1 {
        operation_id: op.into(),
        outcome: OperationStatus::ExplicitFailed,
        commit_seq: None,
        replayed,
        root_kind: kind.into(),
        root_id: id.into(),
        object_version: None,
        trash_revision: None,
        root_snapshot: None,
        projects_snapshot: None,
        projects_revision: None,
        ideas_revision: None,
        current_cleared: None,
        migrated_task_set: None,
        error_code: Some(code.into()),
    }
}
fn unknown(op: &str, kind: &str, id: &str, replayed: bool) -> TrashCommandResultV1 {
    let mut v = failed(op, kind, id, "result_unknown", replayed);
    v.outcome = OperationStatus::ResultUnknown;
    v.error_code = None;
    v
}
fn validate_context(s: &D2Service, c: &TrashWriteContextV1) -> Result<(), WorkbenchError> {
    uuid(&c.operation_id)?;
    if c.actor.trim().is_empty() {
        return Err(err(ErrorCode::ValidationFailed, "actor is required"));
    }
    if s.store_generation()? != c.store_generation {
        return Err(err(
            ErrorCode::StoreGenerationMismatch,
            "store generation differs",
        ));
    }
    Ok(())
}
fn validate_move(r: &MoveToTrashV1Request) -> Result<(), WorkbenchError> {
    let (_, id) = move_identity(r);
    uuid(id)?;
    if move_version(r) < 1 {
        return Err(err(
            ErrorCode::ValidationFailed,
            "object version must be positive",
        ));
    }
    if let MoveToTrashV1Request::Project {
        target_project_id: Some(t),
        ..
    } = r
    {
        uuid(t)?
    }
    Ok(())
}
fn validate_restore(r: &RestoreFromTrashV1Request) -> Result<(), WorkbenchError> {
    let (_, id) = restore_identity(r);
    uuid(id)?;
    if restore_version(r) < 1 {
        return Err(err(
            ErrorCode::ValidationFailed,
            "object version must be positive",
        ));
    }
    Ok(())
}
fn move_identity(r: &MoveToTrashV1Request) -> (&'static str, &str) {
    match r {
        MoveToTrashV1Request::Task { id, .. } => ("task", id),
        MoveToTrashV1Request::Project { id, .. } => ("project", id),
        MoveToTrashV1Request::Idea { id, .. } => ("idea", id),
        MoveToTrashV1Request::KnowledgeCard { id, .. } => ("knowledge_card", id),
    }
}
fn move_version(r: &MoveToTrashV1Request) -> i64 {
    match r {
        MoveToTrashV1Request::Task { object_version, .. }
        | MoveToTrashV1Request::Project { object_version, .. }
        | MoveToTrashV1Request::Idea { object_version, .. }
        | MoveToTrashV1Request::KnowledgeCard { object_version, .. } => *object_version,
    }
}
fn restore_identity(r: &RestoreFromTrashV1Request) -> (&'static str, &str) {
    match r {
        RestoreFromTrashV1Request::Task { id, .. } => ("task", id),
        RestoreFromTrashV1Request::Project { id, .. } => ("project", id),
        RestoreFromTrashV1Request::Idea { id, .. } => ("idea", id),
        RestoreFromTrashV1Request::KnowledgeCard { id, .. } => ("knowledge_card", id),
    }
}
fn restore_version(r: &RestoreFromTrashV1Request) -> i64 {
    match r {
        RestoreFromTrashV1Request::Task { object_version, .. }
        | RestoreFromTrashV1Request::Project { object_version, .. }
        | RestoreFromTrashV1Request::Idea { object_version, .. }
        | RestoreFromTrashV1Request::KnowledgeCard { object_version, .. } => *object_version,
    }
}
fn request_digest<T: Serialize>(c: &TrashWriteContextV1, r: &T) -> Result<String, WorkbenchError> {
    Ok(sha(&serde_json::to_vec(&(
        c.store_generation.as_str(),
        c.actor.as_str(),
        r,
    ))
    .map_err(db)?))
}
fn ensure(
    tx: &Transaction<'_>,
    table: &str,
    id: &str,
    version: i64,
    untrashed: bool,
) -> Result<(), WorkbenchError> {
    let row: Option<(i64, Option<String>)> = tx
        .query_row(
            &format!("SELECT version,trashed_at FROM {table} WHERE id=?1"),
            [id],
            |x| Ok((x.get(0)?, x.get(1)?)),
        )
        .optional()
        .map_err(db)?;
    match row {
        None => Err(err(ErrorCode::NotFound, "object not found")),
        Some((v, _)) if v != version => {
            Err(err(ErrorCode::VersionConflict, "object version changed"))
        }
        Some((_, Some(_))) if untrashed => {
            Err(err(ErrorCode::AlreadyTrashed, "object is already trashed"))
        }
        Some((_, None)) if !untrashed => Err(err(ErrorCode::NotTrashed, "object is not trashed")),
        _ => Ok(()),
    }
}
fn state_error(
    tx: &Transaction<'_>,
    table: &str,
    id: &str,
    version: i64,
    untrashed: bool,
) -> WorkbenchError {
    ensure(tx, table, id, version, untrashed)
        .err()
        .unwrap_or_else(|| err(ErrorCode::InvariantViolation, "object state mismatch"))
}
fn bump(tx: &Transaction<'_>, key: &str, now: &str) -> Result<(), WorkbenchError> {
    one(tx.execute("UPDATE collection_revisions SET version=version+1,updated_at=?1 WHERE collection_key=?2",params![now,key]).map_err(db)?)
}
fn revision(c: &rusqlite::Connection, key: &str) -> Result<i64, WorkbenchError> {
    c.query_row(
        "SELECT version FROM collection_revisions WHERE collection_key=?1",
        [key],
        |x| x.get(0),
    )
    .map_err(db)
}
fn project_ids(
    tx: &Transaction<'_>,
    condition: &str,
    pos: i64,
) -> Result<Vec<String>, WorkbenchError> {
    let sql=format!("SELECT id FROM projects WHERE retired_at IS NULL AND archived_at IS NULL AND trashed_at IS NULL AND {condition}");
    let mut s = tx.prepare(&sql).map_err(db)?;
    let rows = s
        .query_map([pos], |x| x.get(0))
        .map_err(db)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(db)?;
    Ok(rows)
}
fn project_row(tx: &Transaction<'_>, id: &str) -> Result<AffectedProjectV1, WorkbenchError> {
    tx.query_row(
        "SELECT id,sort_order,version FROM projects WHERE id=?1",
        [id],
        |x| {
            Ok(AffectedProjectV1 {
                id: x.get(0)?,
                sort_order: x.get(1)?,
                version: x.get(2)?,
            })
        },
    )
    .map_err(db)
}
fn one(n: usize) -> Result<(), WorkbenchError> {
    if n == 1 {
        Ok(())
    } else {
        Err(err(
            ErrorCode::InvariantViolation,
            "expected exactly one affected row",
        ))
    }
}
fn uuid(s: &str) -> Result<(), WorkbenchError> {
    let v = Uuid::parse_str(s).map_err(|_| {
        err(
            ErrorCode::ValidationFailed,
            "identity must be canonical UUID",
        )
    })?;
    if v.is_nil() || v.hyphenated().to_string() != s.to_ascii_lowercase() {
        return Err(err(
            ErrorCode::ValidationFailed,
            "identity must be canonical UUID",
        ));
    }
    Ok(())
}
fn cmp_key(a: (&str, u8, &str), b: (&str, u8, &str)) -> Ordering {
    b.0.cmp(a.0).then(a.1.cmp(&b.1)).then(a.2.cmp(b.2))
}
fn rank(s: &str) -> Result<u8, WorkbenchError> {
    match s {
        "task" => Ok(0),
        "project" => Ok(1),
        "idea" => Ok(2),
        "knowledge_card" => Ok(3),
        _ => Err(err(ErrorCode::ValidationFailed, "invalid cursor root kind")),
    }
}
fn cursor_sum(
    schema: i64,
    filter: TrashFilter,
    boundary: i64,
    at: &str,
    kind: &str,
    id: &str,
) -> Result<String, WorkbenchError> {
    Ok(sha(&serde_json::to_vec(&(
        schema, filter, boundary, at, kind, id,
    ))
    .map_err(db)?))
}
fn encode_cursor(
    filter: TrashFilter,
    boundary: i64,
    item: &TrashItemV1,
) -> Result<String, WorkbenchError> {
    let (at, _, id) = item.key();
    let kind = item.kind();
    let c = Cursor {
        schema_version: 1,
        filter,
        read_boundary: boundary,
        last_trashed_at: at.into(),
        last_root_kind: kind.into(),
        last_id: id.into(),
        checksum: cursor_sum(1, filter, boundary, at, kind, id)?,
    };
    Ok(URL_SAFE_NO_PAD.encode(serde_json::to_vec(&c).map_err(db)?))
}
fn decode_cursor(s: &str) -> Result<Cursor, WorkbenchError> {
    let bytes = URL_SAFE_NO_PAD
        .decode(s)
        .map_err(|_| err(ErrorCode::ValidationFailed, "invalid cursor encoding"))?;
    let c: Cursor = serde_json::from_slice(&bytes)
        .map_err(|_| err(ErrorCode::ValidationFailed, "invalid cursor"))?;
    if c.checksum
        != cursor_sum(
            c.schema_version,
            c.filter,
            c.read_boundary,
            &c.last_trashed_at,
            &c.last_root_kind,
            &c.last_id,
        )?
    {
        return Err(err(ErrorCode::ValidationFailed, "cursor checksum mismatch"));
    }
    Ok(c)
}
fn sha(v: &[u8]) -> String {
    format!("{:x}", Sha256::digest(v))
}
fn err(code: ErrorCode, detail: impl Into<String>) -> WorkbenchError {
    WorkbenchError::new(code, detail)
}
fn db(e: impl std::fmt::Display) -> WorkbenchError {
    err(ErrorCode::StorageUnavailable, e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::domain::{OperationContext, Priority, TaskDraft, TaskStatus, TimePlan};
    use crate::data::knowledge::{
        KnowledgeLink, KnowledgePayload, KnowledgeRelation, KnowledgeRelationType,
    };
    use crate::data::store::{StoreBootstrap, TestStoreRoot};
    #[test]
    fn task_move_list_restore_is_idempotent() {
        let root = TestStoreRoot::new();
        let mut s = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        let generation = s.store_generation().unwrap();
        let id = "71000000-0000-4000-8000-000000000001";
        s.create_task(
            &OperationContext {
                operation_id: "71000000-0000-4000-8000-000000000002".into(),
                store_generation: generation.clone(),
            },
            &TaskDraft {
                id: id.into(),
                title: "T".into(),
                status: TaskStatus::Todo,
                priority: Priority::Normal,
                time_plan: TimePlan::default(),
                next_action: None,
                project_id: None,
                area_id: None,
                task_type_id: None,
            },
        )
        .unwrap();
        let c = TrashWriteContextV1 {
            operation_id: "71000000-0000-4000-8000-000000000003".into(),
            store_generation: generation.clone(),
            actor: "test".into(),
        };
        let moved = s
            .move_to_trash_v1(
                &c,
                &MoveToTrashV1Request::Task {
                    id: id.into(),
                    object_version: 1,
                },
            )
            .unwrap();
        assert_eq!(moved.outcome, OperationStatus::Committed);
        assert_eq!(
            s.move_to_trash_v1(
                &c,
                &MoveToTrashV1Request::Task {
                    id: id.into(),
                    object_version: 1
                }
            )
            .unwrap()
            .replayed,
            true
        );
        assert_eq!(
            s.list_trash_v1(&ListTrashV1Request {
                schema_version: 1,
                filter: TrashFilter::All,
                cursor: None,
                limit: 10
            })
            .unwrap()
            .items
            .len(),
            1
        );
        let r = TrashWriteContextV1 {
            operation_id: "71000000-0000-4000-8000-000000000004".into(),
            store_generation: generation,
            actor: "test".into(),
        };
        assert_eq!(
            s.restore_from_trash_v1(
                &r,
                &RestoreFromTrashV1Request::Task {
                    id: id.into(),
                    object_version: 2
                }
            )
            .unwrap()
            .outcome,
            OperationStatus::Committed
        )
    }

    #[test]
    fn knowledge_move_reopen_restore_preserves_content_children_relations_and_draft() {
        let root = TestStoreRoot::new();
        let mut service = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        let generation = service.store_generation().unwrap();
        let task_id = "72000000-0000-4000-8000-000000000001";
        service
            .create_task(
                &OperationContext {
                    operation_id: "72000000-0000-4000-8000-000000000002".into(),
                    store_generation: generation.clone(),
                },
                &TaskDraft {
                    id: task_id.into(),
                    title: "relation target".into(),
                    status: TaskStatus::Todo,
                    priority: Priority::Normal,
                    time_plan: TimePlan::default(),
                    next_action: None,
                    project_id: None,
                    area_id: None,
                    task_type_id: None,
                },
            )
            .unwrap();
        let card_id = "72000000-0000-4000-8000-000000000003";
        let draft_id = "72000000-0000-4000-8000-000000000004";
        let payload = KnowledgePayload {
            title: "preserved card".into(),
            body: "preserved body".into(),
            links: vec![KnowledgeLink {
                id: "72000000-0000-4000-8000-000000000005".into(),
                label: Some("docs".into()),
                url: "https://example.com/docs".into(),
            }],
            tags: vec!["tag-a".into(), "tag-b".into()],
            relations: vec![KnowledgeRelation {
                id: "72000000-0000-4000-8000-000000000006".into(),
                target_type: KnowledgeRelationType::Task,
                target_id: task_id.into(),
            }],
        };
        service
            .save_knowledge_draft(
                &OperationContext {
                    operation_id: "72000000-0000-4000-8000-000000000007".into(),
                    store_generation: generation.clone(),
                },
                draft_id,
                card_id,
                None,
                0,
                &payload,
            )
            .unwrap();
        let save_context = OperationContext {
            operation_id: "72000000-0000-4000-8000-000000000008".into(),
            store_generation: generation.clone(),
        };
        service
            .prepare_knowledge_save(&save_context, draft_id, 1, card_id, 0, &payload)
            .unwrap();
        service
            .commit_knowledge_save(&save_context, draft_id, card_id, 0, &payload)
            .unwrap();
        let pending_draft_id = "72000000-0000-4000-8000-000000000009";
        let mut pending_payload = payload.clone();
        pending_payload.body = "unsaved body remains a draft".into();
        service
            .save_knowledge_draft(
                &OperationContext {
                    operation_id: "72000000-0000-4000-8000-00000000000a".into(),
                    store_generation: generation.clone(),
                },
                pending_draft_id,
                card_id,
                None,
                1,
                &pending_payload,
            )
            .unwrap();
        let before = service.get_knowledge_card_for_edit(card_id).unwrap();
        service
            .move_to_trash_v1(
                &TrashWriteContextV1 {
                    operation_id: "72000000-0000-4000-8000-00000000000b".into(),
                    store_generation: generation.clone(),
                    actor: "test".into(),
                },
                &MoveToTrashV1Request::KnowledgeCard {
                    id: card_id.into(),
                    object_version: 1,
                },
            )
            .unwrap();
        let listed = service
            .list_trash_v1(&ListTrashV1Request {
                schema_version: 1,
                filter: TrashFilter::KnowledgeCard,
                cursor: None,
                limit: 10,
            })
            .unwrap();
        assert_eq!(listed.items.len(), 1);
        drop(service);

        let mut reopened = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        reopened
            .restore_from_trash_v1(
                &TrashWriteContextV1 {
                    operation_id: "72000000-0000-4000-8000-00000000000c".into(),
                    store_generation: generation,
                    actor: "test".into(),
                },
                &RestoreFromTrashV1Request::KnowledgeCard {
                    id: card_id.into(),
                    object_version: 2,
                },
            )
            .unwrap();
        let restored = reopened.get_knowledge_card_for_edit(card_id).unwrap();
        assert_eq!(restored.card_id, before.card_id);
        assert_eq!(restored.title, before.title);
        assert_eq!(restored.body, before.body);
        assert_eq!(restored.links, before.links);
        assert_eq!(restored.tags, before.tags);
        assert_eq!(restored.relations, before.relations);
        assert_eq!(restored.draft, before.draft);
        assert_eq!(restored.version, 3);
    }
}
