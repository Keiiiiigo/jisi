use crate::data::error::{ErrorCode, WorkbenchError};
use crate::data::store::{utc_timestamp, Store};
use rusqlite::{params, OptionalExtension, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashSet};
use unicode_normalization::UnicodeNormalization;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperationContext {
    pub operation_id: String,
    pub store_generation: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandCommit {
    pub operation_id: String,
    pub commit_seq: i64,
    pub replayed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BusinessReceiptV1 {
    pub operation_id: String,
    pub outcome: String,
    pub commit_seq: Option<i64>,
    pub error_code: Option<String>,
    pub result_canonical: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskWriteSnapshotV1 {
    pub task: TaskDraft,
    pub version: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryStatusV1 {
    Committed,
    NotFound,
    OperationConflict,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskFieldRecoveryV2 {
    pub operation_id: String,
    pub status: RecoveryStatusV1,
    pub commit_seq: Option<i64>,
    pub snapshot: Option<TaskWriteSnapshotV1>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReferenceCreateRecoveryV1 {
    pub operation_id: String,
    pub status: RecoveryStatusV1,
    pub commit_seq: Option<i64>,
    pub snapshot: Option<ManagementSnapshotV1>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Priority {
    Urgent,
    High,
    Normal,
    Low,
}

impl Priority {
    fn code(self) -> &'static str {
        match self {
            Self::Urgent => "urgent",
            Self::High => "high",
            Self::Normal => "normal",
            Self::Low => "low",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Todo,
    InProgress,
    Completed,
    Archived,
}

fn restore_task_digest(
    id: &str,
    version: i64,
    target: TaskStatus,
) -> Result<String, WorkbenchError> {
    match target {
        TaskStatus::Todo => Ok(format!("restore_task:{id}:{version}")),
        TaskStatus::InProgress => Ok(format!("restore_task:{id}:{version}:in_progress")),
        TaskStatus::Completed | TaskStatus::Archived => Err(domain_error(
            ErrorCode::ValidationFailed,
            "restore target must be todo or in_progress",
        )),
    }
}

impl TaskStatus {
    fn code(self) -> &'static str {
        match self {
            Self::Todo => "todo",
            Self::InProgress => "in_progress",
            Self::Completed => "completed",
            Self::Archived => "archived",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GroupBy {
    Project,
    Area,
    TaskType,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SortBy {
    Priority,
    TimePlan,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskLifecycleView {
    Completed,
    Archived,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimePlanKind {
    Unscheduled,
    Dated,
    ShortTerm,
    LongTerm,
}

impl TimePlanKind {
    fn code(self) -> &'static str {
        match self {
            Self::Unscheduled => "unscheduled",
            Self::Dated => "dated",
            Self::ShortTerm => "short_term",
            Self::LongTerm => "long_term",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TimePlan {
    pub kind: TimePlanKind,
    pub date: Option<String>,
}

impl Default for TimePlan {
    fn default() -> Self {
        Self {
            kind: TimePlanKind::Unscheduled,
            date: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskDraft {
    pub id: String,
    pub title: String,
    pub status: TaskStatus,
    pub priority: Priority,
    pub time_plan: TimePlan,
    pub next_action: Option<String>,
    pub project_id: Option<String>,
    pub area_id: Option<String>,
    pub task_type_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HomeTask {
    pub id: String,
    pub title: String,
    pub status: String,
    pub priority: String,
    pub time_plan: TimePlan,
    pub next_action: Option<String>,
    pub project_id: Option<String>,
    pub area_id: Option<String>,
    pub task_type_id: Option<String>,
    pub version: i64,
    pub repair_fields: Vec<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LifecycleTaskV2 {
    pub task: HomeTask,
    pub lifecycle_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LifecycleTasksV2 {
    pub store_generation: String,
    pub read_boundary: i64,
    pub total: i64,
    pub tasks: Vec<LifecycleTaskV2>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskExportProjectionV2 {
    pub json: serde_json::Value,
    pub csv_header: &'static str,
    pub csv_row: String,
    pub markdown: String,
}

/// Lossless v6 task projection shared by future export adapters. It is not a
/// user-facing export/backup capability and deliberately has no filesystem IO.
pub fn task_export_projection_v2(task: &HomeTask) -> TaskExportProjectionV2 {
    fn csv(value: &str) -> String {
        format!("\"{}\"", value.replace('"', "\"\""))
    }
    fn markdown(value: &str) -> String {
        value.replace('|', "\\|").replace(['\r', '\n'], " ")
    }
    let kind = task.time_plan.kind.code();
    let date = task.time_plan.date.as_deref().unwrap_or("");
    let display = match task.time_plan.kind {
        TimePlanKind::Unscheduled => "无安排".to_owned(),
        TimePlanKind::Dated => date.to_owned(),
        TimePlanKind::ShortTerm => "短期".to_owned(),
        TimePlanKind::LongTerm => "长期".to_owned(),
    };
    TaskExportProjectionV2 {
        json: serde_json::json!({
            "id": task.id,
            "title": task.title,
            "status": task.status,
            "priority": task.priority,
            "timePlan": task.time_plan,
            "nextAction": task.next_action,
            "projectId": task.project_id,
            "areaId": task.area_id,
            "taskTypeId": task.task_type_id,
            "version": task.version,
            "createdAt": task.created_at,
        }),
        csv_header: "id,title,status,priority,time_plan_kind,time_plan_date,next_action,project_id,area_id,task_type_id,version,created_at",
        csv_row: [
            csv(&task.id),
            csv(&task.title),
            csv(&task.status),
            csv(&task.priority),
            csv(kind),
            csv(date),
            csv(task.next_action.as_deref().unwrap_or("")),
            csv(task.project_id.as_deref().unwrap_or("")),
            csv(task.area_id.as_deref().unwrap_or("")),
            csv(task.task_type_id.as_deref().unwrap_or("")),
            task.version.to_string(),
            csv(&task.created_at),
        ]
        .join(","),
        markdown: format!(
            "- {} · {} · {} · {}",
            markdown(&task.title),
            markdown(&task.status),
            markdown(&task.priority),
            markdown(&display)
        ),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HomeGroup {
    pub key: String,
    pub label: String,
    pub archived: bool,
    pub tasks: Vec<HomeTask>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HomeTasksV1 {
    pub read_boundary: i64,
    pub groups: Vec<HomeGroup>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReferenceItem {
    pub id: String,
    pub name: String,
    pub sort_order: i64,
    pub version: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReferenceDataV1 {
    pub projects: Vec<ReferenceItem>,
    pub areas: Vec<ReferenceItem>,
    pub task_types: Vec<ReferenceItem>,
    pub read_boundary: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagedReferenceItemV1 {
    pub id: String,
    pub name: String,
    pub sort_order: Option<i64>,
    pub version: i64,
    pub archived: bool,
    pub task_count: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagementSnapshotV1 {
    pub store_generation: String,
    pub project_collection_version: i64,
    pub area_collection_version: i64,
    pub task_type_collection_version: i64,
    pub projects: Vec<ManagedReferenceItemV1>,
    pub areas: Vec<ManagedReferenceItemV1>,
    pub task_types: Vec<ManagedReferenceItemV1>,
    pub read_boundary: i64,
}

/// D2's single authoritative business entry. Transport adapters must call this
/// service rather than issuing SQL or duplicating lifecycle rules.
pub struct D2Service {
    pub(crate) store: Store,
}

impl D2Service {
    /// All component reads share one SQLite snapshot, including independent MCP writers.
    /// Nested read helpers reuse the outer transaction rather than opening a second one.
    pub fn read_snapshot<T>(
        &self,
        read: impl FnOnce(&Self) -> Result<T, WorkbenchError>,
    ) -> Result<T, WorkbenchError> {
        if !self.store.connection.is_autocommit() {
            return read(self);
        }
        let transaction = self
            .store
            .connection
            .unchecked_transaction()
            .map_err(storage)?;
        let result = read(self)?;
        transaction.commit().map_err(storage)?;
        Ok(result)
    }

    pub(crate) fn from_store(store: Store) -> Self {
        Self { store }
    }

    pub(crate) fn automatic_backup_root(&self) -> std::path::PathBuf {
        self.store.root.clone()
    }

    pub fn store_generation(&self) -> Result<String, WorkbenchError> {
        self.store
            .connection
            .query_row(
                "SELECT store_generation FROM store_metadata WHERE id=1",
                [],
                |row| row.get(0),
            )
            .map_err(storage)
    }

    pub fn business_receipt(
        &self,
        operation_id: &str,
    ) -> Result<Option<BusinessReceiptV1>, WorkbenchError> {
        canonical_uuid(operation_id)?;
        self.store.connection.query_row(
            "SELECT outcome,commit_seq,error_code,result_canonical FROM command_receipts WHERE operation_id=?1",
            [operation_id],
            |row| Ok(BusinessReceiptV1 { operation_id: operation_id.to_owned(), outcome: row.get(0)?, commit_seq: row.get(1)?, error_code: row.get(2)?, result_canonical: row.get(3)? }),
        ).optional().map_err(storage)
    }

    pub fn task_write_snapshot(
        &self,
        task_id: &str,
    ) -> Result<TaskWriteSnapshotV1, WorkbenchError> {
        canonical_uuid(task_id)?;
        self.store.connection.query_row(
            "SELECT title,status,priority,time_plan_kind,time_plan_date,next_action,project_id,area_id,task_type_id,version FROM tasks WHERE id=?1 AND trashed_at IS NULL",
            [task_id],
            |row| {
                let status:String=row.get(1)?; let priority:String=row.get(2)?;
                Ok((row.get::<_,String>(0)?,status,priority,row.get::<_,String>(3)?,row.get(4)?,row.get(5)?,row.get(6)?,row.get(7)?,row.get(8)?,row.get::<_,i64>(9)?))
            },
        ).optional().map_err(storage)?.map(|(title,status,priority,time_plan_kind,time_plan_date,next_action,project_id,area_id,task_type_id,version)| {
            let status=match status.as_str(){"todo"=>TaskStatus::Todo,"in_progress"=>TaskStatus::InProgress,"completed"=>TaskStatus::Completed,"archived"=>TaskStatus::Archived,_=>return Err(domain_error(ErrorCode::InvariantViolation,"task status is invalid"))};
            let priority=match priority.as_str(){"urgent"=>Priority::Urgent,"high"=>Priority::High,"normal"=>Priority::Normal,"low"=>Priority::Low,_=>return Err(domain_error(ErrorCode::InvariantViolation,"task priority is invalid"))};
            let kind=parse_time_plan_kind(&time_plan_kind)?;
            Ok(TaskWriteSnapshotV1{task:TaskDraft{id:task_id.to_owned(),title,status,priority,time_plan:TimePlan{kind,date:time_plan_date},next_action,project_id,area_id,task_type_id},version})
        }).transpose()?.ok_or_else(||domain_error(ErrorCode::NotFound,"task not found"))
    }

    fn reconcile_d2_digest(
        &self,
        store_generation: &str,
        operation_id: &str,
        digest: &str,
    ) -> Result<(RecoveryStatusV1, Option<i64>), WorkbenchError> {
        canonical_uuid(operation_id)?;
        if self.store_generation()? != store_generation {
            return Err(domain_error(
                ErrorCode::StoreGenerationMismatch,
                "store generation does not match",
            ));
        }
        let expected_digest = format!("{:x}", Sha256::digest(digest.as_bytes()));
        let receipt: Option<(String, String, String, String, Option<i64>)> = self
            .store
            .connection
            .query_row(
                "SELECT capability,precondition_canonical,payload_digest,outcome,commit_seq FROM command_receipts WHERE operation_id=?1",
                [operation_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
            )
            .optional()
            .map_err(storage)?;
        let Some((capability, precondition, actual_digest, outcome, commit_seq)) = receipt else {
            return Ok((RecoveryStatusV1::NotFound, None));
        };
        if capability != "D2CommandV1"
            || precondition != format!("store_generation={store_generation}")
            || actual_digest != expected_digest
            || outcome != "committed"
        {
            return Ok((RecoveryStatusV1::OperationConflict, None));
        }
        Ok((RecoveryStatusV1::Committed, commit_seq))
    }

    pub fn reconcile_task_restore_operation(
        &self,
        store_generation: &str,
        operation_id: &str,
        task_id: &str,
        base_version: i64,
    ) -> Result<TaskFieldRecoveryV2, WorkbenchError> {
        self.reconcile_task_restore_operation_as(
            store_generation,
            operation_id,
            task_id,
            base_version,
            TaskStatus::Todo,
        )
    }

    pub fn reconcile_task_restore_operation_as(
        &self,
        store_generation: &str,
        operation_id: &str,
        task_id: &str,
        base_version: i64,
        target: TaskStatus,
    ) -> Result<TaskFieldRecoveryV2, WorkbenchError> {
        canonical_uuid(task_id)?;
        let (status, commit_seq) = self.reconcile_d2_digest(
            store_generation,
            operation_id,
            &restore_task_digest(task_id, base_version, target)?,
        )?;
        // Keep receipt confirmation independent of snapshot availability: an already
        // committed restore must not become unknown merely because a later read fails.
        Ok(TaskFieldRecoveryV2 {
            operation_id: operation_id.to_owned(),
            status,
            commit_seq,
            snapshot: None,
        })
    }

    pub fn reconcile_task_field_operation(
        &self,
        store_generation: &str,
        operation_id: &str,
        task: &TaskDraft,
        base_version: i64,
    ) -> Result<TaskFieldRecoveryV2, WorkbenchError> {
        validate_task(task)?;
        let (status, commit_seq) = self.reconcile_d2_digest(
            store_generation,
            operation_id,
            &format!("update_task:{task:?}:{base_version}"),
        )?;
        let snapshot = if status == RecoveryStatusV1::Committed {
            Some(self.task_write_snapshot(&task.id)?)
        } else {
            None
        };
        Ok(TaskFieldRecoveryV2 {
            operation_id: operation_id.to_owned(),
            status,
            commit_seq,
            snapshot,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn reconcile_reference_create_operation(
        &self,
        store_generation: &str,
        operation_id: &str,
        kind: Option<CategoryKind>,
        id: &str,
        name: &str,
        position: i64,
        collection_version: i64,
    ) -> Result<ReferenceCreateRecoveryV1, WorkbenchError> {
        canonical_uuid(id)?;
        let digest = if let Some(kind) = kind {
            let name = clean_reference_name(name, "category name")?;
            format!("create_category:{kind:?}:{id}:{name}:{position}:{collection_version}")
        } else {
            let name = clean_reference_name(name, "project name")?;
            format!("create_project:{id}:{name}:{position}:{collection_version}")
        };
        let (status, commit_seq) =
            self.reconcile_d2_digest(store_generation, operation_id, &digest)?;
        let snapshot = if status == RecoveryStatusV1::Committed {
            Some(self.query_management_snapshot()?)
        } else {
            None
        };
        Ok(ReferenceCreateRecoveryV1 {
            operation_id: operation_id.to_owned(),
            status,
            commit_seq,
            snapshot,
        })
    }

    pub fn query_reference_data(&self) -> Result<ReferenceDataV1, WorkbenchError> {
        self.read_snapshot(|service| service.query_reference_data_in_snapshot())
    }

    fn query_reference_data_in_snapshot(&self) -> Result<ReferenceDataV1, WorkbenchError> {
        fn active_items(
            connection: &rusqlite::Connection,
            table: &str,
            predicate: &str,
        ) -> Result<Vec<ReferenceItem>, WorkbenchError> {
            let sql = format!(
                "SELECT id,name,sort_order,version FROM {table} WHERE {predicate} ORDER BY sort_order,id"
            );
            let mut statement = connection.prepare(&sql).map_err(storage)?;
            let items = statement
                .query_map([], |row| {
                    Ok(ReferenceItem {
                        id: row.get(0)?,
                        name: row.get(1)?,
                        sort_order: row.get(2)?,
                        version: row.get(3)?,
                    })
                })
                .map_err(storage)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(storage)?;
            Ok(items)
        }

        let read_boundary = self
            .store
            .connection
            .query_row(
                "SELECT commit_seq FROM store_metadata WHERE id=1",
                [],
                |row| row.get(0),
            )
            .map_err(storage)?;
        Ok(ReferenceDataV1 {
            projects: active_items(
                &self.store.connection,
                "projects",
                "retired_at IS NULL AND archived_at IS NULL",
            )?,
            areas: active_items(&self.store.connection, "areas", "retired_at IS NULL")?,
            task_types: active_items(&self.store.connection, "task_types", "retired_at IS NULL")?,
            read_boundary,
        })
    }

    pub fn query_management_snapshot(&self) -> Result<ManagementSnapshotV1, WorkbenchError> {
        fn collection_version(
            connection: &rusqlite::Connection,
            key: &str,
        ) -> Result<i64, WorkbenchError> {
            connection
                .query_row(
                    "SELECT version FROM collection_revisions WHERE collection_key=?1",
                    [key],
                    |row| row.get(0),
                )
                .map_err(storage)
        }
        fn items(
            connection: &rusqlite::Connection,
            table: &str,
            task_field: &str,
            projects: bool,
        ) -> Result<Vec<ManagedReferenceItemV1>, WorkbenchError> {
            let predicate = if projects {
                "entity.retired_at IS NULL AND entity.trashed_at IS NULL"
            } else {
                "entity.retired_at IS NULL"
            };
            let archived = if projects {
                "entity.archived_at IS NOT NULL"
            } else {
                "0"
            };
            let order = if projects {
                "entity.archived_at IS NOT NULL, coalesce(entity.sort_order, entity.last_active_sort_order, 2147483647), entity.id"
            } else {
                "entity.sort_order, entity.id"
            };
            let sql = format!(
                "SELECT entity.id,entity.name,entity.sort_order,entity.version,{archived},count(task.id) \
                 FROM {table} entity LEFT JOIN tasks task ON task.{task_field}=entity.id AND task.trashed_at IS NULL \
                 WHERE {predicate} GROUP BY entity.id ORDER BY {order}"
            );
            let mut statement = connection.prepare(&sql).map_err(storage)?;
            let values = statement
                .query_map([], |row| {
                    Ok(ManagedReferenceItemV1 {
                        id: row.get(0)?,
                        name: row.get(1)?,
                        sort_order: row.get(2)?,
                        version: row.get(3)?,
                        archived: row.get::<_, i64>(4)? == 1,
                        task_count: row.get(5)?,
                    })
                })
                .map_err(storage)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(storage)?;
            Ok(values)
        }

        let read_boundary = self
            .store
            .connection
            .query_row(
                "SELECT commit_seq FROM store_metadata WHERE id=1",
                [],
                |row| row.get(0),
            )
            .map_err(storage)?;
        Ok(ManagementSnapshotV1 {
            store_generation: self.store_generation()?,
            project_collection_version: collection_version(&self.store.connection, "projects")?,
            area_collection_version: collection_version(&self.store.connection, "areas")?,
            task_type_collection_version: collection_version(&self.store.connection, "task_types")?,
            projects: items(&self.store.connection, "projects", "project_id", true)?,
            areas: items(&self.store.connection, "areas", "area_id", false)?,
            task_types: items(&self.store.connection, "task_types", "task_type_id", false)?,
            read_boundary,
        })
    }

    pub(crate) fn execute<F>(
        &mut self,
        context: &OperationContext,
        digest: String,
        work: F,
    ) -> Result<CommandCommit, WorkbenchError>
    where
        F: FnOnce(&Transaction<'_>, &str) -> Result<(), WorkbenchError>,
    {
        canonical_uuid(&context.operation_id)?;
        let payload_digest = format!("{:x}", Sha256::digest(digest.as_bytes()));
        let actual_generation = self.store_generation()?;
        if context.store_generation != actual_generation {
            return Err(domain_error(
                ErrorCode::StoreGenerationMismatch,
                "store generation does not match",
            ));
        }
        let existing: Option<(String, String, String, Option<i64>)> = self
            .store
            .connection
            .query_row(
                "SELECT capability,payload_digest,outcome,commit_seq FROM command_receipts WHERE operation_id=?1",
                [&context.operation_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()
            .map_err(storage)?;
        if let Some((capability, existing_digest, outcome, commit_seq)) = existing {
            if capability != "D2CommandV1" || existing_digest != payload_digest {
                return Err(domain_error(
                    ErrorCode::OperationConflict,
                    "operation_id is already bound to another command",
                ));
            }
            if outcome != "committed" {
                return Err(domain_error(
                    ErrorCode::OperationConflict,
                    "operation_id is bound to a non-committed operation",
                ));
            }
            return Ok(CommandCommit {
                operation_id: context.operation_id.clone(),
                commit_seq: commit_seq.ok_or_else(|| {
                    domain_error(
                        ErrorCode::InvariantViolation,
                        "committed receipt lacks commit_seq",
                    )
                })?,
                replayed: true,
            });
        }
        let timestamp = utc_timestamp()?;
        let transaction = self
            .store
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage)?;
        work(&transaction, &timestamp)?;
        transaction
            .execute(
                "UPDATE store_metadata SET commit_seq=commit_seq+1, updated_at=?1 WHERE id=1",
                [&timestamp],
            )
            .map_err(storage)?;
        let commit_seq: i64 = transaction
            .query_row(
                "SELECT commit_seq FROM store_metadata WHERE id=1",
                [],
                |row| row.get(0),
            )
            .map_err(storage)?;
        let result_canonical = format!("{{\"commit_seq\":{commit_seq}}}");
        transaction
            .execute(
                "INSERT INTO command_receipts (operation_id,actor_id,capability,target_type,target_id,precondition_canonical,payload_digest,outcome,result_canonical,error_code,commit_seq,prepared_at,finished_at) \
                 VALUES (?1,'local-ui','D2CommandV1',NULL,NULL,?2,?3,'committed',?4,NULL,?5,?6,?6)",
                params![
                    context.operation_id,
                    format!("store_generation={}", context.store_generation),
                    payload_digest,
                    result_canonical,
                    commit_seq,
                    timestamp
                ],
            )
            .map_err(storage)?;
        transaction.commit().map_err(storage)?;
        Ok(CommandCommit {
            operation_id: context.operation_id.clone(),
            commit_seq,
            replayed: false,
        })
    }

    /// A narrowly-scoped two-phase command runner used by v6 reliability
    /// commands.  Unlike `execute`, a matching prepared receipt resumes the
    /// original command instead of being reported as an operation conflict.
    pub(crate) fn execute_resumable<F>(
        &mut self,
        context: &OperationContext,
        digest: String,
        work: F,
    ) -> Result<CommandCommit, WorkbenchError>
    where
        F: FnOnce(&Transaction<'_>, &str) -> Result<(), WorkbenchError>,
    {
        canonical_uuid(&context.operation_id)?;
        let payload_digest = format!("{:x}", Sha256::digest(digest.as_bytes()));
        if context.store_generation != self.store_generation()? {
            return Err(domain_error(
                ErrorCode::StoreGenerationMismatch,
                "store generation does not match",
            ));
        }
        let existing: Option<(String, String, String, Option<i64>, Option<String>)> = self.store.connection.query_row(
            "SELECT capability,payload_digest,outcome,commit_seq,error_code FROM command_receipts WHERE operation_id=?1",
            [&context.operation_id],
            |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?)),
        ).optional().map_err(storage)?;
        if let Some((capability, existing_digest, outcome, commit_seq, error_code)) =
            existing.as_ref()
        {
            if capability != "D2CommandV1" || existing_digest != &payload_digest {
                return Err(domain_error(
                    ErrorCode::OperationConflict,
                    "operation_id is already bound to another command",
                ));
            }
            if outcome == "committed" {
                return Ok(CommandCommit {
                    operation_id: context.operation_id.clone(),
                    commit_seq: commit_seq.ok_or_else(|| {
                        domain_error(
                            ErrorCode::InvariantViolation,
                            "committed receipt lacks commit_seq",
                        )
                    })?,
                    replayed: true,
                });
            }
            if outcome == "explicit_failed" {
                let code = error_code
                    .as_deref()
                    .and_then(ErrorCode::from_str)
                    .unwrap_or(ErrorCode::InvariantViolation);
                return Err(domain_error(code, "original operation explicitly failed"));
            }
            if outcome != "prepared" {
                return Err(domain_error(
                    ErrorCode::OperationConflict,
                    "operation has an unsupported recovery state",
                ));
            }
        } else {
            let now = utc_timestamp()?;
            self.store.connection.execute(
                "INSERT INTO command_receipts(operation_id,actor_id,capability,target_type,target_id,precondition_canonical,payload_digest,outcome,prepared_at) VALUES(?1,'local-ui','D2CommandV1',NULL,NULL,?2,?3,'prepared',?4)",
                params![context.operation_id,format!("store_generation={}",context.store_generation),payload_digest,now],
            ).map_err(storage)?;
        }
        let timestamp = utc_timestamp()?;
        let transaction = self
            .store
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage)?;
        if let Err(error) = work(&transaction, &timestamp) {
            drop(transaction);
            self.store.connection.execute(
                "UPDATE command_receipts SET outcome='explicit_failed',error_code=?1,result_canonical=NULL,finished_at=?2 WHERE operation_id=?3 AND outcome='prepared'",
                params![error.code.as_str(),timestamp,context.operation_id],
            ).map_err(storage)?;
            return Err(error);
        }
        transaction
            .execute(
                "UPDATE store_metadata SET commit_seq=commit_seq+1,updated_at=?1 WHERE id=1",
                [&timestamp],
            )
            .map_err(storage)?;
        let commit_seq: i64 = transaction
            .query_row(
                "SELECT commit_seq FROM store_metadata WHERE id=1",
                [],
                |row| row.get(0),
            )
            .map_err(storage)?;
        let changed=transaction.execute(
            "UPDATE command_receipts SET outcome='committed',result_canonical=?1,error_code=NULL,commit_seq=?2,finished_at=?3 WHERE operation_id=?4 AND outcome='prepared'",
            params![format!("{{\"commit_seq\":{commit_seq}}}"),commit_seq,timestamp,context.operation_id],
        ).map_err(storage)?;
        if changed != 1 {
            return Err(domain_error(
                ErrorCode::OperationConflict,
                "prepared operation lost ownership",
            ));
        }
        transaction.commit().map_err(storage)?;
        Ok(CommandCommit {
            operation_id: context.operation_id.clone(),
            commit_seq,
            replayed: existing.is_some(),
        })
    }

    pub fn create_project(
        &mut self,
        context: &OperationContext,
        id: &str,
        name: &str,
        position: i64,
        collection_version: i64,
    ) -> Result<CommandCommit, WorkbenchError> {
        canonical_uuid(id)?;
        let name = clean_reference_name(name, "project name")?;
        let normalized = normalize_name(&name);
        let id_owned = id.to_owned();
        self.execute(
            context,
            format!("create_project:{id}:{name}:{position}:{collection_version}"),
            move |tx, now| {
                check_collection(tx, "projects", collection_version)?;
                let count = active_count(tx, "projects")?;
                if position < 0 || position > count {
                    return Err(domain_error(ErrorCode::ValidationFailed, "invalid insertion position"));
                }
                shift_for_insert(tx, "projects", position, now)?;
                tx.execute(
                    "INSERT INTO projects (id,name,normalized_name,sort_order,version,created_at,updated_at) VALUES (?1,?2,?3,?4,1,?5,?5)",
                    params![id_owned, name, normalized, position, now],
                ).map_err(map_constraint)?;
                bump_collection(tx, "projects", now)?;
                Ok(())
            },
        )
    }

    pub fn rename_project(
        &mut self,
        context: &OperationContext,
        id: &str,
        name: &str,
        version: i64,
    ) -> Result<CommandCommit, WorkbenchError> {
        canonical_uuid(id)?;
        let name = clean_reference_name(name, "project name")?;
        let normalized = normalize_name(&name);
        let id_owned = id.to_owned();
        self.execute(context, format!("rename_project:{id}:{name}:{version}"), move |tx, now| {
            check_entity(tx, "projects", &id_owned, version, true)?;
            exact_one(tx.execute(
                "UPDATE projects SET name=?1,normalized_name=?2,version=version+1,updated_at=?3 WHERE id=?4",
                params![name, normalized, now, id_owned],
            ).map_err(map_constraint)?)
        })
    }

    pub fn reorder_projects(
        &mut self,
        context: &OperationContext,
        ids: &[String],
        collection_version: i64,
    ) -> Result<CommandCommit, WorkbenchError> {
        validate_id_list(ids)?;
        let owned = ids.to_vec();
        self.execute(
            context,
            format!("reorder_projects:{owned:?}:{collection_version}"),
            move |tx, now| {
                check_collection(tx, "projects", collection_version)?;
                reorder(tx, "projects", &owned, now)?;
                bump_collection(tx, "projects", now)
            },
        )
    }

    pub fn archive_project(
        &mut self,
        context: &OperationContext,
        id: &str,
        version: i64,
        collection_version: i64,
    ) -> Result<CommandCommit, WorkbenchError> {
        self.project_exit(
            context,
            id,
            None,
            version,
            None,
            collection_version,
            ProjectExit::Archive,
        )
    }

    pub fn restore_project(
        &mut self,
        context: &OperationContext,
        id: &str,
        version: i64,
        collection_version: i64,
    ) -> Result<CommandCommit, WorkbenchError> {
        canonical_uuid(id)?;
        let id_owned = id.to_owned();
        self.execute(context, format!("restore_project:{id}:{version}:{collection_version}"), move |tx, now| {
            check_collection(tx, "projects", collection_version)?;
            let (actual, archived, retired, saved): (i64, Option<String>, Option<String>, Option<i64>) = tx
                .query_row("SELECT version,archived_at,retired_at,last_active_sort_order FROM projects WHERE id=?1 AND trashed_at IS NULL", [&id_owned], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))
                .optional().map_err(storage)?.ok_or_else(|| domain_error(ErrorCode::NotFound, "project not found"))?;
            if actual != version { return Err(domain_error(ErrorCode::VersionConflict, "project version conflict")); }
            if archived.is_none() || retired.is_some() { return Err(domain_error(ErrorCode::TargetInactive, "project is not restorable")); }
            let position = saved.unwrap_or(0).min(active_count(tx, "projects")?);
            shift_for_insert(tx, "projects", position, now)?;
            exact_one(tx.execute("UPDATE projects SET archived_at=NULL,sort_order=?1,version=version+1,updated_at=?2 WHERE id=?3", params![position,now,id_owned]).map_err(storage)?)?;
            bump_collection(tx, "projects", now)
        })
    }

    pub fn retire_project(
        &mut self,
        context: &OperationContext,
        source_id: &str,
        target_id: Option<&str>,
        source_version: i64,
        target_version: Option<i64>,
        collection_version: i64,
    ) -> Result<CommandCommit, WorkbenchError> {
        self.project_exit(
            context,
            source_id,
            target_id,
            source_version,
            target_version,
            collection_version,
            ProjectExit::Retire,
        )
    }

    fn project_exit(
        &mut self,
        context: &OperationContext,
        source_id: &str,
        target_id: Option<&str>,
        source_version: i64,
        target_version: Option<i64>,
        collection_version: i64,
        mode: ProjectExit,
    ) -> Result<CommandCommit, WorkbenchError> {
        canonical_uuid(source_id)?;
        if let Some(target) = target_id {
            canonical_uuid(target)?;
            if target == source_id {
                return Err(domain_error(
                    ErrorCode::ValidationFailed,
                    "source and target must differ",
                ));
            }
        }
        let source = source_id.to_owned();
        let target = target_id.map(str::to_owned);
        let digest = format!("project_exit:{mode:?}:{source}:{target:?}:{source_version}:{target_version:?}:{collection_version}");
        self.execute(context, digest, move |tx, now| {
            check_collection(tx, "projects", collection_version)?;
            let (_, order) = check_active_with_order(tx, "projects", &source, source_version)?;
            if mode == ProjectExit::Retire {
                if let Some(target_id) = target.as_deref() {
                    check_entity(tx, "projects", target_id, target_version.ok_or_else(|| domain_error(ErrorCode::ValidationFailed, "target version required"))?, true)?;
                }
                migrate_task_refs(tx, "project_id", &source, target.as_deref(), now)?;
            }
            compact_remove(tx, "projects", &source, order, now)?;
            match mode {
                ProjectExit::Archive => exact_one(tx.execute("UPDATE projects SET archived_at=?1,sort_order=NULL,last_active_sort_order=?2,version=version+1,updated_at=?1 WHERE id=?3", params![now,order,source]).map_err(storage)?)?,
                ProjectExit::Retire => exact_one(tx.execute("UPDATE projects SET retired_at=?1,archived_at=NULL,sort_order=NULL,last_active_sort_order=?2,version=version+1,updated_at=?1 WHERE id=?3", params![now,order,source]).map_err(storage)?)?,
            }
            bump_collection(tx, "projects", now)
        })
    }

    pub fn create_category(
        &mut self,
        context: &OperationContext,
        kind: CategoryKind,
        id: &str,
        name: &str,
        position: i64,
        collection_version: i64,
    ) -> Result<CommandCommit, WorkbenchError> {
        canonical_uuid(id)?;
        let name = clean_reference_name(name, "category name")?;
        let normalized = normalize_name(&name);
        let table = kind.table();
        let id_owned = id.to_owned();
        self.execute(context, format!("create_category:{kind:?}:{id}:{name}:{position}:{collection_version}"), move |tx, now| {
            check_collection(tx, table, collection_version)?;
            let count = active_count(tx, table)?;
            if position < 0 || position > count { return Err(domain_error(ErrorCode::ValidationFailed, "invalid insertion position")); }
            shift_for_insert(tx, table, position, now)?;
            let sql = format!("INSERT INTO {table} (id,name,normalized_name,sort_order,version,created_at,updated_at) VALUES (?1,?2,?3,?4,1,?5,?5)");
            tx.execute(&sql, params![id_owned,name,normalized,position,now]).map_err(map_constraint)?;
            bump_collection(tx, table, now)
        })
    }

    pub fn rename_category(
        &mut self,
        context: &OperationContext,
        kind: CategoryKind,
        id: &str,
        name: &str,
        version: i64,
    ) -> Result<CommandCommit, WorkbenchError> {
        canonical_uuid(id)?;
        let name = clean_reference_name(name, "category name")?;
        let normalized = normalize_name(&name);
        let table = kind.table();
        let id_owned = id.to_owned();
        self.execute(context, format!("rename_category:{kind:?}:{id}:{name}:{version}"), move |tx, now| {
            check_entity(tx, table, &id_owned, version, true)?;
            let sql = format!("UPDATE {table} SET name=?1,normalized_name=?2,version=version+1,updated_at=?3 WHERE id=?4");
            exact_one(tx.execute(&sql, params![name,normalized,now,id_owned]).map_err(map_constraint)?)
        })
    }

    pub fn reorder_categories(
        &mut self,
        context: &OperationContext,
        kind: CategoryKind,
        ids: &[String],
        collection_version: i64,
    ) -> Result<CommandCommit, WorkbenchError> {
        validate_id_list(ids)?;
        let owned = ids.to_vec();
        let table = kind.table();
        self.execute(
            context,
            format!("reorder_category:{kind:?}:{owned:?}:{collection_version}"),
            move |tx, now| {
                check_collection(tx, table, collection_version)?;
                reorder(tx, table, &owned, now)?;
                bump_collection(tx, table, now)
            },
        )
    }

    pub fn merge_category(
        &mut self,
        context: &OperationContext,
        kind: CategoryKind,
        source_id: &str,
        target_id: &str,
        source_version: i64,
        target_version: i64,
        collection_version: i64,
    ) -> Result<CommandCommit, WorkbenchError> {
        self.category_exit(
            context,
            kind,
            source_id,
            Some(target_id),
            source_version,
            Some(target_version),
            collection_version,
            false,
        )
    }

    pub fn retire_category(
        &mut self,
        context: &OperationContext,
        kind: CategoryKind,
        source_id: &str,
        source_version: i64,
        collection_version: i64,
    ) -> Result<CommandCommit, WorkbenchError> {
        self.category_exit(
            context,
            kind,
            source_id,
            None,
            source_version,
            None,
            collection_version,
            false,
        )
    }

    fn category_exit(
        &mut self,
        context: &OperationContext,
        kind: CategoryKind,
        source_id: &str,
        target_id: Option<&str>,
        source_version: i64,
        target_version: Option<i64>,
        collection_version: i64,
        inject_failure: bool,
    ) -> Result<CommandCommit, WorkbenchError> {
        canonical_uuid(source_id)?;
        if let Some(target) = target_id {
            canonical_uuid(target)?;
            if target == source_id {
                return Err(domain_error(
                    ErrorCode::ValidationFailed,
                    "source and target must differ",
                ));
            }
        }
        let source = source_id.to_owned();
        let target = target_id.map(str::to_owned);
        let table = kind.table();
        let field = kind.task_field();
        self.execute(context, format!("category_exit:{kind:?}:{source}:{target:?}:{source_version}:{target_version:?}:{collection_version}"), move |tx, now| {
            check_collection(tx, table, collection_version)?;
            let (_, order) = check_active_with_order(tx, table, &source, source_version)?;
            if let Some(target_id) = target.as_deref() {
                check_entity(tx, table, target_id, target_version.ok_or_else(|| domain_error(ErrorCode::ValidationFailed, "target version required"))?, true)?;
            }
            migrate_task_refs(tx, field, &source, target.as_deref(), now)?;
            if inject_failure { return Err(domain_error(ErrorCode::InvariantViolation, "injected after task migration")); }
            compact_remove(tx, table, &source, order, now)?;
            let sql = format!("UPDATE {table} SET retired_at=?1,sort_order=NULL,version=version+1,updated_at=?1 WHERE id=?2");
            exact_one(tx.execute(&sql, params![now,source]).map_err(storage)?)?;
            bump_collection(tx, table, now)
        })
    }

    pub fn create_task(
        &mut self,
        context: &OperationContext,
        task: &TaskDraft,
    ) -> Result<CommandCommit, WorkbenchError> {
        validate_task(task)?;
        if task.status != TaskStatus::Todo {
            return Err(domain_error(
                ErrorCode::ValidationFailed,
                "CreateTaskV1 always starts in todo",
            ));
        }
        let task = task.clone();
        self.execute(context, format!("create_task:{task:?}"), move |tx, now| {
            validate_associations(tx, task.project_id.as_deref(), task.area_id.as_deref(), task.task_type_id.as_deref())?;
            let (completed_at, archived_at) = status_times(task.status, now);
            tx.execute(
                "INSERT INTO tasks (id,title,status,priority,time_plan_kind,time_plan_date,next_action,project_id,area_id,task_type_id,is_current,version,created_at,updated_at,completed_at,archived_at) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,0,1,?11,?11,?12,?13)",
                params![task.id,clean_required(&task.title,"task title")?,task.status.code(),task.priority.code(),task.time_plan.kind.code(),task.time_plan.date,clean_optional(task.next_action),task.project_id,task.area_id,task.task_type_id,now,completed_at,archived_at],
            ).map_err(map_constraint)?;
            Ok(())
        })
    }

    pub fn update_task(
        &mut self,
        context: &OperationContext,
        task: &TaskDraft,
        version: i64,
    ) -> Result<CommandCommit, WorkbenchError> {
        validate_task(task)?;
        if matches!(task.status, TaskStatus::Completed | TaskStatus::Archived) {
            return Err(domain_error(
                ErrorCode::ValidationFailed,
                "use lifecycle command for completed or archived status",
            ));
        }
        let task = task.clone();
        self.execute(context, format!("update_task:{task:?}:{version}"), move |tx, now| {
            check_task_version(tx, &task.id, version)?;
            validate_update_associations(tx, &task.id, task.project_id.as_deref(), task.area_id.as_deref(), task.task_type_id.as_deref())?;
                exact_one(tx.execute(
                "UPDATE tasks SET title=?1,status=?2,priority=?3,time_plan_kind=?4,time_plan_date=?5,next_action=?6,project_id=?7,area_id=?8,task_type_id=?9,version=version+1,updated_at=?10 WHERE id=?11",
                params![clean_required(&task.title,"task title")?,task.status.code(),task.priority.code(),task.time_plan.kind.code(),task.time_plan.date,clean_optional(task.next_action),task.project_id,task.area_id,task.task_type_id,now,task.id],
            ).map_err(map_constraint)?)?;
                resolve_task_issue(tx, &task.id, "status", Some(task.status.code()), now)?;
                resolve_task_issue(tx, &task.id, "priority", Some(task.priority.code()), now)?;
                resolve_task_issue(tx, &task.id, "time_plan", Some(task.time_plan.kind.code()), now)?;
                resolve_task_issue(tx, &task.id, "project_id", task.project_id.as_deref(), now)?;
                resolve_task_issue(tx, &task.id, "area_id", task.area_id.as_deref(), now)?;
                resolve_task_issue(tx, &task.id, "task_type_id", task.task_type_id.as_deref(), now)?;
                Ok(())
        })
    }

    pub fn complete_task(
        &mut self,
        context: &OperationContext,
        id: &str,
        version: i64,
    ) -> Result<CommandCommit, WorkbenchError> {
        self.change_task_lifecycle(context, id, version, TaskStatus::Completed)
    }

    pub fn archive_task(
        &mut self,
        context: &OperationContext,
        id: &str,
        version: i64,
    ) -> Result<CommandCommit, WorkbenchError> {
        self.change_task_lifecycle(context, id, version, TaskStatus::Archived)
    }

    pub fn restore_task(
        &mut self,
        context: &OperationContext,
        id: &str,
        version: i64,
    ) -> Result<CommandCommit, WorkbenchError> {
        self.restore_task_as(context, id, version, TaskStatus::Todo)
    }

    /// Restores a completed/archived task to `todo` or `in_progress`. The default
    /// `todo` keeps the original digest so existing receipts reconcile unchanged.
    pub fn restore_task_as(
        &mut self,
        context: &OperationContext,
        id: &str,
        version: i64,
        target: TaskStatus,
    ) -> Result<CommandCommit, WorkbenchError> {
        canonical_uuid(id)?;
        let digest = restore_task_digest(id, version, target)?;
        let id_owned = id.to_owned();
        self.execute(
            context,
            digest,
            move |tx, now| {
                check_task_version(tx, &id_owned, version)?;
                let status: String = tx
                    .query_row("SELECT status FROM tasks WHERE id=?1 AND trashed_at IS NULL", [&id_owned], |row| row.get(0))
                    .map_err(storage)?;
                if !matches!(status.as_str(), "completed" | "archived") {
                    return Err(domain_error(
                        ErrorCode::ValidationFailed,
                        "only completed or archived tasks can be restored",
                    ));
                }
                exact_one(
                    tx.execute(
                        "UPDATE tasks SET status=?1,completed_at=NULL,archived_at=NULL,is_current=0,version=version+1,updated_at=?2 WHERE id=?3",
                        params![target.code(), now, id_owned],
                    )
                    .map_err(storage)?,
                )
            },
        )
    }

    pub fn query_tasks_by_lifecycle(
        &self,
        view: TaskLifecycleView,
        query: &str,
    ) -> Result<LifecycleTasksV2, WorkbenchError> {
        self.read_snapshot(|service| service.query_tasks_by_lifecycle_in_snapshot(view, query))
    }

    fn query_tasks_by_lifecycle_in_snapshot(
        &self,
        view: TaskLifecycleView,
        query: &str,
    ) -> Result<LifecycleTasksV2, WorkbenchError> {
        let status = match view {
            TaskLifecycleView::Completed => "completed",
            TaskLifecycleView::Archived => "archived",
        };
        let clean_query = query.trim().to_lowercase();
        let mut statement = self.store.connection.prepare(
            "SELECT t.id,t.title,t.status,t.priority,t.time_plan_kind,t.time_plan_date,t.next_action,t.project_id,t.area_id,t.task_type_id,t.version,t.created_at,CASE WHEN ?1='completed' THEN t.completed_at ELSE t.archived_at END,coalesce((SELECT group_concat(d.field_name,'|') FROM data_issues d WHERE d.entity_type='task' AND d.entity_id=t.id AND d.status='open'),'') FROM tasks t WHERE t.trashed_at IS NULL AND t.status=?1 AND (?2='' OR instr(lower(t.title),?2)>0) ORDER BY (CASE WHEN ?1='completed' THEN t.completed_at ELSE t.archived_at END) IS NULL,CASE WHEN ?1='completed' THEN t.completed_at ELSE t.archived_at END DESC,t.id"
        ).map_err(storage)?;
        let tasks = statement
            .query_map(params![status, clean_query], |row| {
                let priority: String = row.get(3)?;
                let time_plan_kind: String = row.get(4)?;
                let time_plan_date: Option<String> = row.get(5)?;
                let parsed_kind = parse_time_plan_kind(&time_plan_kind).ok();
                let mut repair_fields: Vec<String> = row
                    .get::<_, String>(13)?
                    .split('|')
                    .filter(|field| !field.is_empty())
                    .map(str::to_owned)
                    .collect();
                if !matches!(priority.as_str(), "urgent" | "high" | "normal" | "low") {
                    repair_fields.push("priority".to_owned());
                }
                if !parsed_kind.is_some_and(|kind| valid_time_plan(kind, time_plan_date.as_deref()))
                {
                    repair_fields.push("time_plan".to_owned());
                }
                if row.get::<_, Option<String>>(12)?.is_none() {
                    repair_fields.push("lifecycle_at".to_owned());
                }
                repair_fields.sort();
                repair_fields.dedup();
                Ok(LifecycleTaskV2 {
                    task: HomeTask {
                        id: row.get(0)?,
                        title: row.get(1)?,
                        status: row.get(2)?,
                        priority,
                        time_plan: TimePlan {
                            kind: parsed_kind.unwrap_or(TimePlanKind::Unscheduled),
                            date: time_plan_date,
                        },
                        next_action: row.get(6)?,
                        project_id: row.get(7)?,
                        area_id: row.get(8)?,
                        task_type_id: row.get(9)?,
                        version: row.get(10)?,
                        created_at: row.get(11)?,
                        repair_fields,
                    },
                    lifecycle_at: row.get(12)?,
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
        Ok(LifecycleTasksV2 {
            store_generation: self.store_generation()?,
            read_boundary,
            total: tasks.len() as i64,
            tasks,
        })
    }

    pub fn confirm_cleared_current_issue(
        &mut self,
        context: &OperationContext,
        id: &str,
        version: i64,
    ) -> Result<CommandCommit, WorkbenchError> {
        canonical_uuid(id)?;
        let id_owned = id.to_owned();
        self.execute(
            context,
            format!("confirm_cleared_current_issue:{id}:{version}"),
            move |tx, now| {
                check_task_version(tx, &id_owned, version)?;
                let current: i64 = tx
                    .query_row("SELECT is_current FROM tasks WHERE id=?1", [&id_owned], |row| {
                        row.get(0)
                    })
                    .map_err(storage)?;
                if current != 0 {
                    return Err(domain_error(
                        ErrorCode::ValidationFailed,
                        "current marker must be cleared before confirming repair",
                    ));
                }
                let open: i64 = tx
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM data_issues WHERE entity_type='task' AND entity_id=?1 AND field_name='is_current' AND status='open')",
                        [&id_owned],
                        |row| row.get(0),
                    )
                    .map_err(storage)?;
                if open != 1 {
                    return Err(domain_error(ErrorCode::NotFound, "open current-marker issue not found"));
                }
                exact_one(
                    tx.execute(
                        "UPDATE tasks SET version=version+1,updated_at=?1 WHERE id=?2",
                        params![now, id_owned],
                    )
                    .map_err(storage)?,
                )?;
                resolve_task_issue(tx, &id_owned, "is_current", Some("0"), now)
            },
        )
    }

    fn change_task_lifecycle(
        &mut self,
        context: &OperationContext,
        id: &str,
        version: i64,
        target: TaskStatus,
    ) -> Result<CommandCommit, WorkbenchError> {
        canonical_uuid(id)?;
        let id_owned = id.to_owned();
        self.execute(context, format!("task_lifecycle:{id}:{version}:{target:?}"), move |tx, now| {
            check_task_version(tx, &id_owned, version)?;
            let (completed_at, archived_at) = status_times(target, now);
            exact_one(tx.execute(
                "UPDATE tasks SET status=?1,completed_at=?2,archived_at=?3,is_current=0,version=version+1,updated_at=?4 WHERE id=?5",
                params![target.code(),completed_at,archived_at,now,id_owned],
            ).map_err(storage)?)
        })
    }

    pub fn query_home_tasks(
        &self,
        group_by: GroupBy,
        sort_by: SortBy,
    ) -> Result<HomeTasksV1, WorkbenchError> {
        self.read_snapshot(|service| service.query_home_tasks_in_snapshot(group_by, sort_by))
    }

    fn query_home_tasks_in_snapshot(
        &self,
        group_by: GroupBy,
        sort_by: SortBy,
    ) -> Result<HomeTasksV1, WorkbenchError> {
        let mut statement = self.store.connection.prepare(
            "SELECT t.id,t.title,t.status,t.priority,t.time_plan_kind,t.time_plan_date,t.next_action,t.project_id,t.area_id,t.task_type_id,t.version,t.created_at,\
             coalesce((SELECT group_concat(d.field_name,'|') FROM data_issues d WHERE d.entity_type='task' AND d.entity_id=t.id AND d.status='open'),'')\
             FROM tasks t WHERE t.trashed_at IS NULL AND (t.status IN ('todo','in_progress') OR t.status IS NULL)"
        ).map_err(storage)?;
        let rows = statement
            .query_map([], |row| {
                let status: Option<String> = row.get(2)?;
                let priority: Option<String> = row.get(3)?;
                let time_plan_kind: String = row.get(4)?;
                let time_plan_date: Option<String> = row.get(5)?;
                let mut repair_fields = Vec::new();
                if status.is_none() {
                    repair_fields.push("status".to_owned());
                }
                if priority.is_none() {
                    repair_fields.push("priority".to_owned());
                }
                let parsed_kind = parse_time_plan_kind(&time_plan_kind).ok();
                let valid_plan = parsed_kind
                    .is_some_and(|kind| valid_time_plan(kind, time_plan_date.as_deref()));
                if !valid_plan {
                    repair_fields.push("time_plan".to_owned());
                }
                for field in row
                    .get::<_, String>(12)?
                    .split('|')
                    .filter(|field| !field.is_empty())
                {
                    repair_fields.push(field.to_owned());
                }
                repair_fields.sort();
                repair_fields.dedup();
                Ok(HomeTask {
                    id: row.get(0)?,
                    title: row.get(1)?,
                    status: status.unwrap_or_else(|| "repair".to_owned()),
                    priority: priority.unwrap_or_else(|| "repair".to_owned()),
                    time_plan: TimePlan {
                        kind: parsed_kind.unwrap_or(TimePlanKind::Unscheduled),
                        date: time_plan_date,
                    },
                    next_action: row.get(6)?,
                    project_id: row.get(7)?,
                    area_id: row.get(8)?,
                    task_type_id: row.get(9)?,
                    version: row.get(10)?,
                    created_at: row.get(11)?,
                    repair_fields,
                })
            })
            .map_err(storage)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(storage)?;
        let mut groups: BTreeMap<String, HomeGroup> = BTreeMap::new();
        for task in rows {
            let id = match group_by {
                GroupBy::Project => task.project_id.as_deref(),
                GroupBy::Area => task.area_id.as_deref(),
                GroupBy::TaskType => task.task_type_id.as_deref(),
            };
            let (key, label, archived, order) =
                group_descriptor(&self.store.connection, group_by, id)?;
            let map_key = format!("{order:010}:{key}");
            groups
                .entry(map_key)
                .or_insert_with(|| HomeGroup {
                    key,
                    label,
                    archived,
                    tasks: Vec::new(),
                })
                .tasks
                .push(task);
        }
        let mut groups: Vec<HomeGroup> = groups.into_values().collect();
        for group in &mut groups {
            group
                .tasks
                .sort_by(|left, right| compare_tasks(left, right, sort_by));
        }
        let read_boundary = self
            .store
            .connection
            .query_row(
                "SELECT commit_seq FROM store_metadata WHERE id=1",
                [],
                |row| row.get(0),
            )
            .map_err(storage)?;
        Ok(HomeTasksV1 {
            read_boundary,
            groups,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CategoryKind {
    Area,
    TaskType,
}

impl CategoryKind {
    fn table(self) -> &'static str {
        match self {
            Self::Area => "areas",
            Self::TaskType => "task_types",
        }
    }
    fn task_field(self) -> &'static str {
        match self {
            Self::Area => "area_id",
            Self::TaskType => "task_type_id",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProjectExit {
    Archive,
    Retire,
}

fn domain_error(code: ErrorCode, detail: impl Into<String>) -> WorkbenchError {
    WorkbenchError::new(code, detail)
}

fn storage(error: impl std::fmt::Display) -> WorkbenchError {
    WorkbenchError::new(ErrorCode::StorageUnavailable, error.to_string())
}

fn map_constraint(error: rusqlite::Error) -> WorkbenchError {
    match error {
        rusqlite::Error::SqliteFailure(_, Some(message))
            if message.contains("constraint failed") || message.contains("UNIQUE constraint") =>
        {
            domain_error(ErrorCode::ValidationFailed, message)
        }
        other => storage(other),
    }
}

fn exact_one(changes: usize) -> Result<(), WorkbenchError> {
    if changes == 1 {
        Ok(())
    } else {
        Err(domain_error(
            ErrorCode::InvariantViolation,
            format!("expected one changed row, got {changes}"),
        ))
    }
}

fn canonical_uuid(value: &str) -> Result<(), WorkbenchError> {
    let parsed = Uuid::parse_str(value)
        .map_err(|_| domain_error(ErrorCode::ValidationFailed, "ID must be a canonical UUID"))?;
    if parsed.is_nil() || parsed.hyphenated().to_string() != value.to_ascii_lowercase() {
        return Err(domain_error(
            ErrorCode::ValidationFailed,
            "ID must be a non-nil canonical UUID",
        ));
    }
    Ok(())
}

fn clean_required(value: &str, field: &str) -> Result<String, WorkbenchError> {
    let cleaned = value.trim();
    if cleaned.is_empty() {
        return Err(domain_error(
            ErrorCode::ValidationFailed,
            format!("{field} cannot be blank"),
        ));
    }
    Ok(cleaned.to_owned())
}

fn clean_optional(value: Option<String>) -> Option<String> {
    value.and_then(|value| {
        let value = value.trim().to_owned();
        (!value.is_empty()).then_some(value)
    })
}

fn normalize_name(value: &str) -> String {
    value.nfkc().collect::<String>().to_lowercase()
}

fn clean_reference_name(value: &str, field: &str) -> Result<String, WorkbenchError> {
    let cleaned = clean_required(value, field)?;
    let normalized = normalize_name(&cleaned);
    if ["无项目", "未分领域", "未分类型"]
        .into_iter()
        .any(|reserved| normalized == normalize_name(reserved))
    {
        return Err(domain_error(
            ErrorCode::ValidationFailed,
            "reference name is reserved for a system bucket",
        ));
    }
    Ok(cleaned)
}

fn valid_calendar_date(value: &str) -> bool {
    let parts: Vec<_> = value.split('-').collect();
    if parts.len() != 3 || parts[0].len() != 4 || parts[1].len() != 2 || parts[2].len() != 2 {
        return false;
    }
    let Ok(year) = parts[0].parse::<i32>() else {
        return false;
    };
    let Ok(month) = parts[1].parse::<u32>() else {
        return false;
    };
    let Ok(day) = parts[2].parse::<u32>() else {
        return false;
    };
    if year < 1 || !(1..=12).contains(&month) {
        return false;
    }
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let maximum = match month {
        2 if leap => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    };
    (1..=maximum).contains(&day)
}

fn parse_time_plan_kind(value: &str) -> Result<TimePlanKind, WorkbenchError> {
    match value {
        "unscheduled" => Ok(TimePlanKind::Unscheduled),
        "dated" => Ok(TimePlanKind::Dated),
        "short_term" => Ok(TimePlanKind::ShortTerm),
        "long_term" => Ok(TimePlanKind::LongTerm),
        _ => Err(domain_error(
            ErrorCode::InvariantViolation,
            "time plan kind is invalid",
        )),
    }
}

fn valid_time_plan(kind: TimePlanKind, date: Option<&str>) -> bool {
    match (kind, date) {
        (TimePlanKind::Dated, Some(value)) => valid_calendar_date(value),
        (TimePlanKind::Unscheduled | TimePlanKind::ShortTerm | TimePlanKind::LongTerm, None) => {
            true
        }
        _ => false,
    }
}

fn validate_task(task: &TaskDraft) -> Result<(), WorkbenchError> {
    canonical_uuid(&task.id)?;
    clean_required(&task.title, "task title")?;
    if !valid_time_plan(task.time_plan.kind, task.time_plan.date.as_deref()) {
        return Err(domain_error(
            ErrorCode::ValidationFailed,
            "timePlan kind/date must be one legal closed combination",
        ));
    }
    for id in [
        task.project_id.as_deref(),
        task.area_id.as_deref(),
        task.task_type_id.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        canonical_uuid(id)?;
    }
    Ok(())
}

fn validate_id_list(ids: &[String]) -> Result<(), WorkbenchError> {
    let mut unique = HashSet::new();
    for id in ids {
        canonical_uuid(id)?;
        if !unique.insert(id) {
            return Err(domain_error(
                ErrorCode::ValidationFailed,
                "reorder list contains duplicate IDs",
            ));
        }
    }
    Ok(())
}

fn check_collection(tx: &Transaction<'_>, key: &str, expected: i64) -> Result<(), WorkbenchError> {
    let actual: i64 = tx
        .query_row(
            "SELECT version FROM collection_revisions WHERE collection_key=?1",
            [key],
            |row| row.get(0),
        )
        .map_err(storage)?;
    if actual != expected {
        return Err(domain_error(
            ErrorCode::CollectionConflict,
            format!("{key} collection version is {actual}"),
        ));
    }
    Ok(())
}

fn bump_collection(tx: &Transaction<'_>, key: &str, now: &str) -> Result<(), WorkbenchError> {
    exact_one(tx.execute("UPDATE collection_revisions SET version=version+1,updated_at=?1 WHERE collection_key=?2", params![now,key]).map_err(storage)?)
}

fn active_count(tx: &Transaction<'_>, table: &str) -> Result<i64, WorkbenchError> {
    let predicate = if table == "projects" {
        "retired_at IS NULL AND archived_at IS NULL"
    } else {
        "retired_at IS NULL"
    };
    tx.query_row(
        &format!("SELECT count(*) FROM {table} WHERE {predicate}"),
        [],
        |row| row.get(0),
    )
    .map_err(storage)
}

fn check_entity(
    tx: &Transaction<'_>,
    table: &str,
    id: &str,
    expected: i64,
    require_active: bool,
) -> Result<(), WorkbenchError> {
    let sql = if table == "projects" {
        format!(
            "SELECT version, retired_at IS NULL AND archived_at IS NULL FROM {table} WHERE id=?1"
        )
    } else {
        format!("SELECT version, retired_at IS NULL FROM {table} WHERE id=?1")
    };
    let found: Option<(i64, i64)> = tx
        .query_row(&sql, [id], |row| Ok((row.get(0)?, row.get(1)?)))
        .optional()
        .map_err(storage)?;
    let Some((actual, active)) = found else {
        return Err(domain_error(
            ErrorCode::NotFound,
            format!("{table} entity not found"),
        ));
    };
    if actual != expected {
        return Err(domain_error(
            ErrorCode::VersionConflict,
            format!("{table} version is {actual}"),
        ));
    }
    if require_active && active != 1 {
        return Err(domain_error(
            ErrorCode::TargetInactive,
            format!("{table} entity is inactive"),
        ));
    }
    Ok(())
}

fn check_active_with_order(
    tx: &Transaction<'_>,
    table: &str,
    id: &str,
    expected: i64,
) -> Result<(i64, i64), WorkbenchError> {
    check_entity(tx, table, id, expected, true)?;
    let order = tx
        .query_row(
            &format!("SELECT sort_order FROM {table} WHERE id=?1"),
            [id],
            |row| row.get(0),
        )
        .map_err(storage)?;
    Ok((expected, order))
}

fn check_task_version(tx: &Transaction<'_>, id: &str, expected: i64) -> Result<(), WorkbenchError> {
    let actual: Option<i64> = tx
        .query_row("SELECT version FROM tasks WHERE id=?1", [id], |row| {
            row.get(0)
        })
        .optional()
        .map_err(storage)?;
    let Some(actual) = actual else {
        return Err(domain_error(ErrorCode::NotFound, "task not found"));
    };
    if actual != expected {
        return Err(domain_error(
            ErrorCode::VersionConflict,
            format!("task version is {actual}"),
        ));
    }
    Ok(())
}

fn validate_associations(
    tx: &Transaction<'_>,
    project: Option<&str>,
    area: Option<&str>,
    task_type: Option<&str>,
) -> Result<(), WorkbenchError> {
    for (table, id) in [
        ("projects", project),
        ("areas", area),
        ("task_types", task_type),
    ] {
        if let Some(id) = id {
            let predicate = if table == "projects" {
                "retired_at IS NULL AND archived_at IS NULL"
            } else {
                "retired_at IS NULL"
            };
            let exists: i64 = tx
                .query_row(
                    &format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE id=?1 AND {predicate})"),
                    [id],
                    |row| row.get(0),
                )
                .map_err(storage)?;
            if exists != 1 {
                return Err(domain_error(
                    ErrorCode::TargetInactive,
                    format!("{table} association is missing or inactive"),
                ));
            }
        }
    }
    Ok(())
}

fn validate_update_associations(
    tx: &Transaction<'_>,
    task_id: &str,
    project: Option<&str>,
    area: Option<&str>,
    task_type: Option<&str>,
) -> Result<(), WorkbenchError> {
    let original_project: Option<String> = tx
        .query_row(
            "SELECT project_id FROM tasks WHERE id=?1 AND trashed_at IS NULL",
            [task_id],
            |row| row.get(0),
        )
        .map_err(storage)?;
    if project == original_project.as_deref() {
        if let Some(project_id) = project {
            let grandfathered: i64 = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM projects WHERE id=?1 AND retired_at IS NULL)",
                    [project_id],
                    |row| row.get(0),
                )
                .map_err(storage)?;
            if grandfathered != 1 {
                return Err(domain_error(
                    ErrorCode::TargetInactive,
                    "projects association is missing or retired",
                ));
            }
        }
        validate_associations(tx, None, area, task_type)
    } else {
        validate_associations(tx, project, area, task_type)
    }
}

fn shift_for_insert(
    tx: &Transaction<'_>,
    table: &str,
    position: i64,
    now: &str,
) -> Result<(), WorkbenchError> {
    let predicate = if table == "projects" {
        "retired_at IS NULL AND archived_at IS NULL"
    } else {
        "retired_at IS NULL"
    };
    tx.execute(
        &format!("UPDATE {table} SET sort_order=sort_order+1000000000 WHERE {predicate}"),
        [],
    )
    .map_err(storage)?;
    tx.execute(&format!("UPDATE {table} SET \
        version=version+CASE WHEN (sort_order-1000000000)>=?1 THEN 1 ELSE 0 END,\
        updated_at=CASE WHEN (sort_order-1000000000)>=?1 THEN ?2 ELSE updated_at END,\
        sort_order=CASE WHEN (sort_order-1000000000)>=?1 THEN (sort_order-1000000000)+1 ELSE (sort_order-1000000000) END \
        WHERE {predicate}"), params![position,now]).map_err(storage)?;
    Ok(())
}

fn compact_remove(
    tx: &Transaction<'_>,
    table: &str,
    source_id: &str,
    removed_order: i64,
    now: &str,
) -> Result<(), WorkbenchError> {
    let predicate = if table == "projects" {
        "retired_at IS NULL AND archived_at IS NULL"
    } else {
        "retired_at IS NULL"
    };
    tx.execute(
        &format!("UPDATE {table} SET sort_order=sort_order+1000000000 WHERE {predicate}"),
        [],
    )
    .map_err(storage)?;
    tx.execute(&format!("UPDATE {table} SET \
        version=version+CASE WHEN (sort_order-1000000000)>?1 THEN 1 ELSE 0 END,\
        updated_at=CASE WHEN (sort_order-1000000000)>?1 THEN ?3 ELSE updated_at END,\
        sort_order=CASE WHEN (sort_order-1000000000)>?1 THEN (sort_order-1000000000)-1 ELSE (sort_order-1000000000) END \
        WHERE {predicate} AND id<>?2"), params![removed_order,source_id,now]).map_err(storage)?;
    Ok(())
}

fn reorder(
    tx: &Transaction<'_>,
    table: &str,
    ids: &[String],
    now: &str,
) -> Result<(), WorkbenchError> {
    if active_count(tx, table)? != ids.len() as i64 {
        return Err(domain_error(
            ErrorCode::ValidationFailed,
            "reorder must contain every active ID",
        ));
    }
    let predicate = if table == "projects" {
        "retired_at IS NULL AND archived_at IS NULL"
    } else {
        "retired_at IS NULL"
    };
    tx.execute(
        &format!("UPDATE {table} SET sort_order=sort_order+1000000000 WHERE {predicate}"),
        [],
    )
    .map_err(storage)?;
    for (order, id) in ids.iter().enumerate() {
        let changed = tx
            .execute(
                &format!(
                    "UPDATE {table} SET \
                    version=version+CASE WHEN sort_order-1000000000<>?1 THEN 1 ELSE 0 END,\
                    updated_at=CASE WHEN sort_order-1000000000<>?1 THEN ?3 ELSE updated_at END,\
                    sort_order=?1 WHERE id=?2 AND {predicate}"
                ),
                params![order as i64, id, now],
            )
            .map_err(storage)?;
        if changed != 1 {
            return Err(domain_error(
                ErrorCode::ValidationFailed,
                "reorder contains unknown or inactive ID",
            ));
        }
    }
    Ok(())
}

fn migrate_task_refs(
    tx: &Transaction<'_>,
    field: &str,
    source: &str,
    target: Option<&str>,
    now: &str,
) -> Result<(), WorkbenchError> {
    let before: i64 = tx
        .query_row(
            &format!("SELECT count(*) FROM tasks WHERE {field}=?1"),
            [source],
            |row| row.get(0),
        )
        .map_err(storage)?;
    let changed = tx
        .execute(
            &format!(
                "UPDATE tasks SET {field}=?1,version=version+1,updated_at=?3 WHERE {field}=?2"
            ),
            params![target, source, now],
        )
        .map_err(storage)?;
    if changed as i64 != before {
        return Err(domain_error(
            ErrorCode::InvariantViolation,
            "task migration count mismatch",
        ));
    }
    let after: i64 = tx
        .query_row(
            &format!("SELECT count(*) FROM tasks WHERE {field}=?1"),
            [source],
            |row| row.get(0),
        )
        .map_err(storage)?;
    if after != 0 {
        return Err(domain_error(
            ErrorCode::InvariantViolation,
            "task migration left source references",
        ));
    }
    Ok(())
}

fn status_times(status: TaskStatus, now: &str) -> (Option<&str>, Option<&str>) {
    match status {
        TaskStatus::Completed => (Some(now), None),
        TaskStatus::Archived => (None, Some(now)),
        _ => (None, None),
    }
}

fn group_descriptor(
    connection: &rusqlite::Connection,
    group_by: GroupBy,
    id: Option<&str>,
) -> Result<(String, String, bool, i64), WorkbenchError> {
    let Some(id) = id else {
        let label = match group_by {
            GroupBy::Project => "无项目",
            GroupBy::Area => "未分领域",
            GroupBy::TaskType => "未分类型",
        };
        return Ok(("unassigned".to_owned(), label.to_owned(), false, 9_000_000));
    };
    let (table, archived_expression) = match group_by {
        GroupBy::Project => ("projects", "archived_at IS NOT NULL"),
        GroupBy::Area => ("areas", "0"),
        GroupBy::TaskType => ("task_types", "0"),
    };
    let sql = if group_by == GroupBy::Project {
        format!("SELECT name,{archived_expression},retired_at IS NOT NULL,coalesce(sort_order,1000000+coalesce(last_active_sort_order,0)) FROM {table} WHERE id=?1")
    } else {
        format!("SELECT name,{archived_expression},retired_at IS NOT NULL,coalesce(sort_order,8000000) FROM {table} WHERE id=?1")
    };
    let row: Option<(String, i64, i64, i64)> = connection
        .query_row(&sql, [id], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })
        .optional()
        .map_err(storage)?;
    match row {
        Some((_name, _archived, retired, _order)) if retired == 1 => Ok((
            format!("repair:{id}"),
            "引用待修复".to_owned(),
            false,
            8_500_000,
        )),
        Some((name, archived, _, order)) => Ok((id.to_owned(), name, archived == 1, order)),
        None => Ok((
            format!("repair:{id}"),
            "引用待修复".to_owned(),
            false,
            8_500_000,
        )),
    }
}

fn compare_tasks(left: &HomeTask, right: &HomeTask, sort: SortBy) -> Ordering {
    let priority_rank = |value: &str| match value {
        "urgent" => 0,
        "high" => 1,
        "normal" => 2,
        "low" => 3,
        _ => 4,
    };
    let time_plan_key = |value: &TimePlan| match (value.kind, value.date.as_deref()) {
        (TimePlanKind::Dated, Some(date)) if valid_calendar_date(date) => (0, date.to_owned()),
        (TimePlanKind::ShortTerm, None) => (1, String::new()),
        (TimePlanKind::LongTerm, None) => (2, String::new()),
        (TimePlanKind::Unscheduled, None) => (3, String::new()),
        _ => (4, String::new()),
    };
    let primary = match sort {
        SortBy::Priority => priority_rank(&left.priority)
            .cmp(&priority_rank(&right.priority))
            .then_with(|| time_plan_key(&left.time_plan).cmp(&time_plan_key(&right.time_plan))),
        SortBy::TimePlan => time_plan_key(&left.time_plan)
            .cmp(&time_plan_key(&right.time_plan))
            .then_with(|| priority_rank(&left.priority).cmp(&priority_rank(&right.priority))),
    };
    primary
        .then_with(|| left.created_at.cmp(&right.created_at))
        .then_with(|| left.id.cmp(&right.id))
}

fn resolve_task_issue(
    tx: &Transaction<'_>,
    task_id: &str,
    field_name: &str,
    resolved_value: Option<&str>,
    now: &str,
) -> Result<(), WorkbenchError> {
    tx.execute(
        "UPDATE data_issues SET status='resolved',resolved_value=?1,updated_at=?2 \
         WHERE entity_type='task' AND entity_id=?3 AND field_name=?4 AND status='open'",
        params![
            resolved_value.unwrap_or("<unassigned>"),
            now,
            task_id,
            field_name
        ],
    )
    .map_err(storage)?;
    Ok(())
}

#[cfg(test)]
#[derive(Debug)]
struct LegacyTaskRow {
    id: String,
    status: Option<String>,
    priority: Option<String>,
    time_plan_kind: String,
    time_plan_date: Option<String>,
    project_id: Option<String>,
    area_id: Option<String>,
    task_type_id: Option<String>,
    is_current: i64,
    trashed_at: Option<String>,
}

/// Normalizes only a guarded synthetic legacy fixture. Production builds do
/// not contain this seam, and normal D2 commands continue to enforce FK/checks.
#[cfg(test)]
pub(crate) fn normalize_legacy_fixture(
    connection: &mut rusqlite::Connection,
) -> Result<(), WorkbenchError> {
    connection
        .pragma_update(None, "foreign_keys", "OFF")
        .map_err(storage)?;
    let result = normalize_legacy_fixture_transaction(connection);
    let foreign_keys_result = connection
        .pragma_update(None, "foreign_keys", "ON")
        .map_err(storage);
    result?;
    foreign_keys_result
}

#[cfg(test)]
fn normalize_legacy_fixture_transaction(
    connection: &mut rusqlite::Connection,
) -> Result<(), WorkbenchError> {
    let now = utc_timestamp()?;
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(storage)?;
    let rows = {
        let mut statement = transaction
            .prepare(
                "SELECT id,status,priority,time_plan_kind,time_plan_date,project_id,area_id,task_type_id,is_current,trashed_at FROM tasks ORDER BY id",
            )
            .map_err(storage)?;
        let rows = statement
            .query_map([], |row| {
                Ok(LegacyTaskRow {
                    id: row.get(0)?,
                    status: row.get(1)?,
                    priority: row.get(2)?,
                    time_plan_kind: row.get(3)?,
                    time_plan_date: row.get(4)?,
                    project_id: row.get(5)?,
                    area_id: row.get(6)?,
                    task_type_id: row.get(7)?,
                    is_current: row.get(8)?,
                    trashed_at: row.get(9)?,
                })
            })
            .map_err(storage)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(storage)?;
        rows
    };

    let mut repaired_any = false;
    for row in rows {
        let mut status = row.status.clone();
        let mut priority = row.priority.clone();
        let mut time_plan_kind = row.time_plan_kind.clone();
        let mut time_plan_date = row.time_plan_date.clone();
        let mut project_id = row.project_id.clone();
        let mut area_id = row.area_id.clone();
        let mut task_type_id = row.task_type_id.clone();
        let mut is_current = row.is_current;
        let mut issues = Vec::new();

        if !matches!(
            status.as_deref(),
            Some("todo" | "in_progress" | "completed" | "archived")
        ) {
            if status.is_some() || !open_issue_exists(&transaction, &row.id, "status")? {
                issues.push((
                    "status",
                    status.clone().unwrap_or_else(|| "<missing>".to_owned()),
                ));
            }
            status = None;
        }
        if !matches!(
            priority.as_deref(),
            Some("urgent" | "high" | "normal" | "low")
        ) {
            if priority.is_some() || !open_issue_exists(&transaction, &row.id, "priority")? {
                issues.push((
                    "priority",
                    priority.clone().unwrap_or_else(|| "<missing>".to_owned()),
                ));
            }
            priority = None;
        }
        let parsed_time_plan = parse_time_plan_kind(&time_plan_kind).ok();
        if !parsed_time_plan.is_some_and(|kind| valid_time_plan(kind, time_plan_date.as_deref())) {
            issues.push((
                "time_plan",
                format!("{}:{:?}", time_plan_kind, time_plan_date),
            ));
            time_plan_kind = "unscheduled".to_owned();
            time_plan_date = None;
        }
        normalize_reference(
            &transaction,
            "projects",
            "project_id",
            &row.id,
            &mut project_id,
            &mut issues,
        )?;
        normalize_reference(
            &transaction,
            "areas",
            "area_id",
            &row.id,
            &mut area_id,
            &mut issues,
        )?;
        normalize_reference(
            &transaction,
            "task_types",
            "task_type_id",
            &row.id,
            &mut task_type_id,
            &mut issues,
        )?;
        if is_current != 0
            && (is_current != 1
                || !matches!(status.as_deref(), Some("todo" | "in_progress"))
                || row.trashed_at.is_some())
        {
            issues.push(("is_current", is_current.to_string()));
            is_current = 0;
        }

        let changed = status != row.status
            || priority != row.priority
            || time_plan_kind != row.time_plan_kind
            || time_plan_date != row.time_plan_date
            || project_id != row.project_id
            || area_id != row.area_id
            || task_type_id != row.task_type_id
            || is_current != row.is_current;
        if changed {
            transaction
                .execute(
                    "UPDATE tasks SET status=?1,priority=?2,time_plan_kind=?3,time_plan_date=?4,project_id=?5,area_id=?6,task_type_id=?7,is_current=?8,version=version+1,updated_at=?9 WHERE id=?10",
                    params![status,priority,time_plan_kind,time_plan_date,project_id,area_id,task_type_id,is_current,now,row.id],
                )
                .map_err(storage)?;
            repaired_any = true;
        }
        for (field_name, raw_value) in issues {
            upsert_legacy_issue(&transaction, &row.id, field_name, &raw_value, &now)?;
            repaired_any = true;
        }
    }
    if repaired_any {
        transaction
            .execute(
                "UPDATE store_metadata SET commit_seq=commit_seq+1,updated_at=?1 WHERE id=1",
                [&now],
            )
            .map_err(storage)?;
    }
    transaction.commit().map_err(storage)
}

#[cfg(test)]
fn normalize_reference(
    tx: &Transaction<'_>,
    table: &str,
    field_name: &'static str,
    task_id: &str,
    value: &mut Option<String>,
    issues: &mut Vec<(&'static str, String)>,
) -> Result<(), WorkbenchError> {
    let Some(reference) = value.as_deref() else {
        return Ok(());
    };
    let active_predicate = if table == "projects" {
        "retired_at IS NULL"
    } else {
        "retired_at IS NULL"
    };
    let exists: i64 = tx
        .query_row(
            &format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE id=?1 AND {active_predicate})"),
            [reference],
            |row| row.get(0),
        )
        .map_err(storage)?;
    if exists != 1 {
        let raw = reference.to_owned();
        if !open_issue_exists(tx, task_id, field_name)? {
            issues.push((field_name, raw));
        }
        *value = None;
    }
    Ok(())
}

#[cfg(test)]
fn open_issue_exists(
    tx: &Transaction<'_>,
    task_id: &str,
    field_name: &str,
) -> Result<bool, WorkbenchError> {
    tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM data_issues WHERE entity_type='task' AND entity_id=?1 AND field_name=?2 AND status='open')",
        params![task_id, field_name],
        |row| row.get::<_, i64>(0),
    )
    .map(|value| value == 1)
    .map_err(storage)
}

#[cfg(test)]
fn upsert_legacy_issue(
    tx: &Transaction<'_>,
    task_id: &str,
    field_name: &str,
    raw_value: &str,
    now: &str,
) -> Result<(), WorkbenchError> {
    tx.execute(
        "INSERT INTO data_issues (id,entity_type,entity_id,field_name,raw_value,source,status,resolved_value,created_at,updated_at) \
         VALUES (?1,'task',?2,?3,?4,'legacy','open',NULL,?5,?5) \
         ON CONFLICT(id) DO UPDATE SET raw_value=excluded.raw_value,source='legacy',status='open',resolved_value=NULL,updated_at=excluded.updated_at",
        params![stable_issue_id(task_id, field_name),task_id,field_name,raw_value,now],
    )
    .map_err(storage)?;
    Ok(())
}

#[cfg(test)]
fn stable_issue_id(task_id: &str, field_name: &str) -> String {
    let digest = Sha256::digest(
        format!("jisi:data-issue:v1:task:{task_id}:{field_name}").as_bytes(),
    );
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x50;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Uuid::from_bytes(bytes).hyphenated().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::store::{StoreBootstrap, TestStoreRoot};

    const WORK_AREA: &str = "10000000-0000-4000-8000-000000000001";
    const LIFE_AREA: &str = "10000000-0000-4000-8000-000000000002";
    const AI_TYPE: &str = "20000000-0000-4000-8000-000000000001";

    fn fixture() -> (TestStoreRoot, D2Service) {
        let root = TestStoreRoot::new();
        let store = StoreBootstrap::open_for_test(&root).expect("D2 fixture");
        (root, D2Service::from_store(store))
    }

    fn id(value: u128) -> String {
        Uuid::from_u128(0x30000000000040008000000000000000 + value)
            .hyphenated()
            .to_string()
    }

    fn context(service: &D2Service, value: u128) -> OperationContext {
        OperationContext {
            operation_id: Uuid::from_u128(0x90000000000040008000000000000000 + value)
                .hyphenated()
                .to_string(),
            store_generation: service.store_generation().unwrap(),
        }
    }

    fn draft(value: u128, title: &str, project: Option<&str>) -> TaskDraft {
        TaskDraft {
            id: id(value),
            title: title.to_owned(),
            status: TaskStatus::Todo,
            priority: Priority::Normal,
            time_plan: TimePlan::default(),
            next_action: None,
            project_id: project.map(str::to_owned),
            area_id: Some(WORK_AREA.to_owned()),
            task_type_id: Some(AI_TYPE.to_owned()),
        }
    }

    #[test]
    fn commands_enforce_operation_and_cas_without_conflict_writes() {
        let (root, mut service) = fixture();
        let project = id(100);
        let first_context = context(&service, 1);
        let first = service
            .create_project(&first_context, &project, "同名项目", 0, 1)
            .unwrap();
        let second_project = id(101);
        service
            .create_project(&context(&service, 2), &second_project, "同名项目", 1, 2)
            .unwrap();
        let replay = service
            .create_project(&first_context, &project, "同名项目", 0, 1)
            .unwrap();
        assert!(replay.replayed);
        assert_eq!(replay.commit_seq, first.commit_seq);
        let before: i64 = service
            .store
            .connection
            .query_row("SELECT commit_seq FROM store_metadata", [], |row| {
                row.get(0)
            })
            .unwrap();
        let conflict = service
            .rename_project(&context(&service, 3), &project, "新名称", 99)
            .unwrap_err();
        assert_eq!(conflict.code, ErrorCode::VersionConflict);
        let after: i64 = service
            .store
            .connection
            .query_row("SELECT commit_seq FROM store_metadata", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(before, after);
        let different_binding = service
            .create_project(&first_context, &id(102), "不同", 2, 3)
            .unwrap_err();
        assert_eq!(different_binding.code, ErrorCode::OperationConflict);
        let project_count: i64 = service
            .store
            .connection
            .query_row("SELECT count(*) FROM projects", [], |row| row.get(0))
            .unwrap();
        assert_eq!(project_count, 2);
        drop(service);
        let mut reopened = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        let replay_after_restart = reopened
            .create_project(&first_context, &project, "同名项目", 0, 1)
            .unwrap();
        assert!(replay_after_restart.replayed);
        assert_eq!(replay_after_restart.commit_seq, first.commit_seq);
        assert_eq!(
            reopened
                .store
                .connection
                .query_row("SELECT count(*) FROM projects", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            2
        );
    }

    #[test]
    fn six_home_views_are_complete_unique_and_deterministic() {
        let (_root, mut service) = fixture();
        let project = id(200);
        service
            .create_project(&context(&service, 10), &project, "D2", 0, 1)
            .unwrap();
        let mut tasks = Vec::new();
        for value in 1..=6_u128 {
            let mut task = draft(
                300 + value,
                if value <= 2 { "同名任务" } else { "任务" },
                (value != 4).then_some(project.as_str()),
            );
            task.priority = match value {
                1 => Priority::Low,
                2 => Priority::Urgent,
                3 => Priority::High,
                _ => Priority::Normal,
            };
            task.time_plan = match value {
                1 => TimePlan {
                    kind: TimePlanKind::Dated,
                    date: Some("2026-09-10".to_owned()),
                },
                2 => TimePlan {
                    kind: TimePlanKind::Dated,
                    date: Some("2026-09-01".to_owned()),
                },
                3 => TimePlan {
                    kind: TimePlanKind::ShortTerm,
                    date: None,
                },
                4 => TimePlan {
                    kind: TimePlanKind::LongTerm,
                    date: None,
                },
                _ => TimePlan::default(),
            };
            if value == 5 {
                task.area_id = None;
            }
            if value == 6 {
                task.task_type_id = None;
            }
            service
                .create_task(&context(&service, 20 + value), &task)
                .unwrap();
            tasks.push(task);
        }
        service
            .complete_task(&context(&service, 40), &tasks[4].id, 1)
            .unwrap();
        service
            .archive_task(&context(&service, 41), &tasks[5].id, 1)
            .unwrap();
        let expected: HashSet<_> = tasks[..4].iter().map(|task| task.id.clone()).collect();
        for group_by in [GroupBy::Project, GroupBy::Area, GroupBy::TaskType] {
            for sort_by in [SortBy::Priority, SortBy::TimePlan] {
                let result = service.query_home_tasks(group_by, sort_by).unwrap();
                let ids: Vec<_> = result
                    .groups
                    .iter()
                    .flat_map(|group| group.tasks.iter().map(|task| task.id.clone()))
                    .collect();
                assert_eq!(ids.len(), expected.len());
                assert_eq!(ids.iter().cloned().collect::<HashSet<_>>(), expected);
                assert_eq!(result, service.query_home_tasks(group_by, sort_by).unwrap());
            }
        }
        let by_priority = service
            .query_home_tasks(GroupBy::Project, SortBy::Priority)
            .unwrap();
        let project_group = by_priority
            .groups
            .iter()
            .find(|group| group.key == project)
            .unwrap();
        assert_eq!(project_group.tasks[0].priority, "urgent");
        assert_ne!(tasks[0].id, tasks[1].id);
        assert_eq!(tasks[0].title, tasks[1].title);
    }

    #[test]
    fn project_retire_migrates_every_status_atomically() {
        let (_root, mut service) = fixture();
        let source = id(400);
        let target = id(401);
        service
            .create_project(&context(&service, 50), &source, "源", 0, 1)
            .unwrap();
        service
            .create_project(&context(&service, 51), &target, "目标", 1, 2)
            .unwrap();
        let mut tasks: Vec<_> = (0..4)
            .map(|index| draft(410 + index, "生命周期", Some(&source)))
            .collect();
        for (index, task) in tasks.iter().enumerate() {
            service
                .create_task(&context(&service, 60 + index as u128), task)
                .unwrap();
        }
        tasks[1].status = TaskStatus::InProgress;
        service
            .update_task(&context(&service, 70), &tasks[1], 1)
            .unwrap();
        service
            .complete_task(&context(&service, 71), &tasks[2].id, 1)
            .unwrap();
        service
            .archive_task(&context(&service, 72), &tasks[3].id, 1)
            .unwrap();
        service
            .archive_project(&context(&service, 73), &source, 1, 3)
            .unwrap();
        let archived_home = service
            .query_home_tasks(GroupBy::Project, SortBy::Priority)
            .unwrap();
        let archived_group = archived_home
            .groups
            .iter()
            .find(|group| group.key == source)
            .unwrap();
        assert!(archived_group.archived);
        assert_eq!(archived_group.tasks.len(), 2);
        assert_eq!(
            service
                .query_management_snapshot()
                .unwrap()
                .projects
                .iter()
                .find(|item| item.id == source)
                .unwrap()
                .task_count,
            4
        );
        service
            .restore_project(&context(&service, 74), &source, 2, 4)
            .unwrap();
        let before_exit = service.query_management_snapshot().unwrap();
        assert_eq!(
            before_exit.store_generation,
            service.store_generation().unwrap()
        );
        assert_eq!(
            before_exit
                .projects
                .iter()
                .find(|item| item.id == source)
                .unwrap()
                .task_count,
            4
        );
        service
            .retire_project(
                &context(&service, 76),
                &source,
                Some(&target),
                3,
                Some(3),
                5,
            )
            .unwrap();
        let migrated: i64 = service
            .store
            .connection
            .query_row(
                "SELECT count(*) FROM tasks WHERE project_id=?1",
                [&target],
                |row| row.get(0),
            )
            .unwrap();
        let left: i64 = service
            .store
            .connection
            .query_row(
                "SELECT count(*) FROM tasks WHERE project_id=?1",
                [&source],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(migrated, 4);
        assert_eq!(left, 0);
        let after_exit = service.query_management_snapshot().unwrap();
        assert!(after_exit.projects.iter().all(|item| item.id != source));
        assert_eq!(
            after_exit
                .projects
                .iter()
                .find(|item| item.id == target)
                .unwrap()
                .task_count,
            4
        );
        let statuses: HashSet<String> = service
            .store
            .connection
            .prepare("SELECT status FROM tasks WHERE project_id=?1")
            .unwrap()
            .query_map([&target], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(
            statuses,
            HashSet::from([
                "todo".to_owned(),
                "in_progress".to_owned(),
                "completed".to_owned(),
                "archived".to_owned()
            ])
        );
    }

    #[test]
    fn reference_commands_reject_system_bucket_names_without_writes() {
        let (_root, mut service) = fixture();
        let before = service.query_management_snapshot().unwrap();
        let project_error = service
            .create_project(&context(&service, 74), &id(450), " 无项目 ", 0, 1)
            .unwrap_err();
        let category_error = service
            .rename_category(
                &context(&service, 75),
                CategoryKind::Area,
                WORK_AREA,
                "未分领域",
                1,
            )
            .unwrap_err();
        assert_eq!(project_error.code, ErrorCode::ValidationFailed);
        assert_eq!(category_error.code, ErrorCode::ValidationFailed);
        assert_eq!(service.query_management_snapshot().unwrap(), before);
    }

    #[test]
    fn category_migration_failure_rolls_back_tasks_and_tombstone() {
        let (_root, mut service) = fixture();
        for value in 0..4_u128 {
            let task = draft(500 + value, "回滚", None);
            service
                .create_task(&context(&service, 80 + value), &task)
                .unwrap();
        }
        let error = service
            .category_exit(
                &context(&service, 90),
                CategoryKind::Area,
                WORK_AREA,
                Some(LIFE_AREA),
                1,
                Some(1),
                1,
                true,
            )
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::InvariantViolation);
        let source_refs: i64 = service
            .store
            .connection
            .query_row(
                "SELECT count(*) FROM tasks WHERE area_id=?1",
                [WORK_AREA],
                |row| row.get(0),
            )
            .unwrap();
        let retired: Option<String> = service
            .store
            .connection
            .query_row(
                "SELECT retired_at FROM areas WHERE id=?1",
                [WORK_AREA],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(source_refs, 4);
        assert!(retired.is_none());
        assert_eq!(
            service
                .store
                .connection
                .query_row("SELECT commit_seq FROM store_metadata", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            4
        );
    }

    #[test]
    fn project_and_category_lifecycle_commands_keep_contiguous_order() {
        let (_root, mut service) = fixture();
        let project = id(600);
        service
            .create_project(&context(&service, 100), &project, "项目", 0, 1)
            .unwrap();
        service
            .archive_project(&context(&service, 101), &project, 1, 2)
            .unwrap();
        service
            .restore_project(&context(&service, 102), &project, 2, 3)
            .unwrap();
        service
            .rename_project(&context(&service, 103), &project, "重命名项目", 3)
            .unwrap();
        service
            .reorder_projects(&context(&service, 104), std::slice::from_ref(&project), 4)
            .unwrap();

        let category = id(601);
        service
            .create_category(
                &context(&service, 105),
                CategoryKind::Area,
                &category,
                "学习",
                2,
                1,
            )
            .unwrap();
        service
            .rename_category(
                &context(&service, 106),
                CategoryKind::Area,
                &category,
                "深度学习",
                1,
            )
            .unwrap();
        let reordered = vec![category.clone(), WORK_AREA.to_owned(), LIFE_AREA.to_owned()];
        service
            .reorder_categories(&context(&service, 107), CategoryKind::Area, &reordered, 2)
            .unwrap();
        let duplicate = service
            .create_category(
                &context(&service, 108),
                CategoryKind::Area,
                &id(602),
                " 工作 ",
                3,
                3,
            )
            .unwrap_err();
        assert_eq!(duplicate.code, ErrorCode::ValidationFailed);
        service
            .merge_category(
                &context(&service, 109),
                CategoryKind::Area,
                &category,
                WORK_AREA,
                3,
                2,
                3,
            )
            .unwrap();
        service
            .retire_category(
                &context(&service, 110),
                CategoryKind::TaskType,
                AI_TYPE,
                1,
                1,
            )
            .unwrap();

        let project_row: (String, i64, Option<String>) = service
            .store
            .connection
            .query_row(
                "SELECT name,sort_order,archived_at FROM projects WHERE id=?1",
                [&project],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(project_row, ("重命名项目".to_owned(), 0, None));
        let active_orders: Vec<i64> = service
            .store
            .connection
            .prepare("SELECT sort_order FROM areas WHERE retired_at IS NULL ORDER BY sort_order")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(active_orders, vec![0, 1]);
        let retired: Option<String> = service
            .store
            .connection
            .query_row(
                "SELECT retired_at FROM areas WHERE id=?1",
                [&category],
                |row| row.get(0),
            )
            .unwrap();
        assert!(retired.is_some());
        let active_type_orders: Vec<i64> = service
            .store
            .connection
            .prepare(
                "SELECT sort_order FROM task_types WHERE retired_at IS NULL ORDER BY sort_order",
            )
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(active_type_orders, vec![0, 1, 2, 3, 4]);
    }

    #[test]
    fn synthetic_legacy_anomalies_write_deduplicate_and_resolve_precise_issues() {
        let (root, service) = fixture();
        drop(service);
        let bad_project_task = id(700);
        let bad_area_task = id(701);
        let bad_type_task = id(702);
        let bad_values_task = id(703);
        let missing_project = id(710);
        let missing_area = id(711);
        let missing_type = id(712);
        {
            let connection = rusqlite::Connection::open(root.database_path()).unwrap();
            connection
                .pragma_update(None, "foreign_keys", "OFF")
                .unwrap();
            connection
                .pragma_update(None, "ignore_check_constraints", "ON")
                .unwrap();
            let insert = |task_id: &str,
                          status: &str,
                          priority: &str,
                          time_plan_date: Option<&str>,
                          project_id: Option<&str>,
                          area_id: Option<&str>,
                          task_type_id: Option<&str>,
                          is_current: i64| {
                connection.execute(
                    "INSERT INTO tasks (id,title,status,priority,time_plan_kind,time_plan_date,project_id,area_id,task_type_id,is_current,version,created_at,updated_at) \
                     VALUES (?1,'合成异常任务',?2,?3,CASE WHEN ?4 IS NULL THEN 'unscheduled' ELSE 'dated' END,?4,?5,?6,?7,?8,1,'2026-08-30T00:00:00.000000Z','2026-08-30T00:00:00.000000Z')",
                    params![task_id,status,priority,time_plan_date,project_id,area_id,task_type_id,is_current],
                ).unwrap();
            };
            insert(
                &bad_project_task,
                "todo",
                "normal",
                None,
                Some(&missing_project),
                Some(WORK_AREA),
                Some(AI_TYPE),
                0,
            );
            insert(
                &bad_area_task,
                "todo",
                "normal",
                None,
                None,
                Some(&missing_area),
                Some(AI_TYPE),
                0,
            );
            insert(
                &bad_type_task,
                "todo",
                "normal",
                None,
                None,
                Some(WORK_AREA),
                Some(&missing_type),
                0,
            );
            insert(
                &bad_values_task,
                "blocked",
                "critical",
                Some("2026-02-31"),
                None,
                Some(WORK_AREA),
                Some(AI_TYPE),
                1,
            );
            connection
                .pragma_update(None, "ignore_check_constraints", "OFF")
                .unwrap();
        }

        let rejected = StoreBootstrap::open_for_test(&root)
            .err()
            .expect("normal open rejects bad foreign keys");
        assert_eq!(rejected.code, ErrorCode::CorruptStore);

        let first_store = StoreBootstrap::open_legacy_fixture_for_test(&root).unwrap();
        let first_issue_rows: Vec<(String, String, String, String)> = first_store
            .connection
            .prepare("SELECT id,entity_id,field_name,raw_value FROM data_issues WHERE status='open' ORDER BY entity_id,field_name")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?)))
            .unwrap()
            .collect::<Result<_,_>>()
            .unwrap();
        assert_eq!(first_issue_rows.len(), 7);
        assert!(first_issue_rows
            .iter()
            .all(|(issue_id, _, _, _)| Uuid::parse_str(issue_id).is_ok()));
        assert!(first_issue_rows
            .iter()
            .any(|(_, entity, field, raw)| entity == &bad_project_task
                && field == "project_id"
                && raw == &missing_project));
        assert!(first_issue_rows
            .iter()
            .any(|(_, entity, field, raw)| entity == &bad_values_task
                && field == "priority"
                && raw == "critical"));
        assert!(first_issue_rows
            .iter()
            .any(|(_, entity, field, raw)| entity == &bad_values_task
                && field == "time_plan"
                && raw.contains("2026-02-31")));
        let first_commit_seq: i64 = first_store
            .connection
            .query_row("SELECT commit_seq FROM store_metadata", [], |row| {
                row.get(0)
            })
            .unwrap();
        drop(first_store);

        let second_store = StoreBootstrap::open_legacy_fixture_for_test(&root).unwrap();
        let second_issue_rows: Vec<(String, String, String, String)> = second_store
            .connection
            .prepare("SELECT id,entity_id,field_name,raw_value FROM data_issues WHERE status='open' ORDER BY entity_id,field_name")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?)))
            .unwrap()
            .collect::<Result<_,_>>()
            .unwrap();
        assert_eq!(second_issue_rows, first_issue_rows);
        assert_eq!(
            second_store
                .connection
                .query_row("SELECT commit_seq FROM store_metadata", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            first_commit_seq
        );

        let mut service = D2Service::from_store(second_store);
        let expected = HashSet::from([
            bad_project_task.clone(),
            bad_area_task.clone(),
            bad_type_task.clone(),
            bad_values_task.clone(),
        ]);
        for group_by in [GroupBy::Project, GroupBy::Area, GroupBy::TaskType] {
            for sort_by in [SortBy::Priority, SortBy::TimePlan] {
                let home = service.query_home_tasks(group_by, sort_by).unwrap();
                let returned: Vec<_> = home
                    .groups
                    .iter()
                    .flat_map(|group| group.tasks.iter())
                    .collect();
                assert_eq!(returned.len(), 4);
                assert_eq!(
                    returned
                        .iter()
                        .map(|task| task.id.clone())
                        .collect::<HashSet<_>>(),
                    expected
                );
            }
        }
        let project_home = service
            .query_home_tasks(GroupBy::Project, SortBy::Priority)
            .unwrap();
        let unassigned = project_home
            .groups
            .iter()
            .find(|group| group.label == "无项目")
            .unwrap();
        let repaired_project = unassigned
            .tasks
            .iter()
            .find(|task| task.id == bad_project_task)
            .unwrap();
        assert!(repaired_project
            .repair_fields
            .contains(&"project_id".to_owned()));
        let repaired_values = unassigned
            .tasks
            .iter()
            .find(|task| task.id == bad_values_task)
            .unwrap();
        assert_eq!(repaired_values.priority, "repair");
        assert_eq!(repaired_values.status, "repair");
        assert!(repaired_values
            .repair_fields
            .contains(&"time_plan".to_owned()));
        let area_home = service
            .query_home_tasks(GroupBy::Area, SortBy::Priority)
            .unwrap();
        let unassigned_area = area_home
            .groups
            .iter()
            .find(|group| group.label == "未分领域")
            .unwrap();
        assert!(unassigned_area
            .tasks
            .iter()
            .find(|task| task.id == bad_area_task)
            .unwrap()
            .repair_fields
            .contains(&"area_id".to_owned()));
        let type_home = service
            .query_home_tasks(GroupBy::TaskType, SortBy::Priority)
            .unwrap();
        let unassigned_type = type_home
            .groups
            .iter()
            .find(|group| group.label == "未分类型")
            .unwrap();
        assert!(unassigned_type
            .tasks
            .iter()
            .find(|task| task.id == bad_type_task)
            .unwrap()
            .repair_fields
            .contains(&"task_type_id".to_owned()));

        for (offset, task_id) in [
            (&bad_project_task, 120_u128),
            (&bad_area_task, 121),
            (&bad_type_task, 122),
        ] {
            let mut repaired = draft(999, "unused", None);
            repaired.id = offset.clone();
            repaired.area_id = (offset != &bad_area_task).then_some(WORK_AREA.to_owned());
            repaired.task_type_id = (offset != &bad_type_task).then_some(AI_TYPE.to_owned());
            service
                .update_task(&context(&service, task_id), &repaired, 2)
                .unwrap();
        }
        let mut repaired_values = draft(999, "修复后的任务", None);
        repaired_values.id = bad_values_task.clone();
        service
            .update_task(&context(&service, 123), &repaired_values, 2)
            .unwrap();
        service
            .confirm_cleared_current_issue(&context(&service, 124), &bad_values_task, 3)
            .unwrap();
        let open_after: i64 = service
            .store
            .connection
            .query_row(
                "SELECT count(*) FROM data_issues WHERE status='open'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let resolved_after: i64 = service
            .store
            .connection
            .query_row(
                "SELECT count(*) FROM data_issues WHERE status='resolved'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(open_after, 0);
        assert_eq!(resolved_after, 7);
        assert_eq!(
            service
                .store
                .connection
                .query_row(
                    "SELECT count(*) FROM tasks WHERE id IN (?1,?2,?3,?4)",
                    params![
                        bad_project_task,
                        bad_area_task,
                        bad_type_task,
                        bad_values_task
                    ],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            4
        );

        let invalid_update = TaskDraft {
            project_id: Some(missing_project),
            ..repaired_values
        };
        let before_version: i64 = service
            .store
            .connection
            .query_row(
                "SELECT version FROM tasks WHERE id=?1",
                [&invalid_update.id],
                |row| row.get(0),
            )
            .unwrap();
        let error = service
            .update_task(&context(&service, 125), &invalid_update, 4)
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::TargetInactive);
        assert_eq!(
            service
                .store
                .connection
                .query_row(
                    "SELECT version FROM tasks WHERE id=?1",
                    [&invalid_update.id],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            before_version
        );
    }

    #[test]
    fn v2_export_projection_preserves_all_time_plan_states_without_due_on() {
        for (kind, date, expected) in [
            (TimePlanKind::Dated, Some("2026-09-01"), "2026-09-01"),
            (TimePlanKind::ShortTerm, None, "短期"),
            (TimePlanKind::LongTerm, None, "长期"),
            (TimePlanKind::Unscheduled, None, "无安排"),
        ] {
            let task = HomeTask {
                id: id(900),
                title: "导出任务".to_owned(),
                status: "todo".to_owned(),
                priority: "normal".to_owned(),
                time_plan: TimePlan {
                    kind,
                    date: date.map(str::to_owned),
                },
                next_action: None,
                project_id: None,
                area_id: None,
                task_type_id: None,
                version: 1,
                repair_fields: vec![],
                created_at: "2026-08-30T00:00:00Z".to_owned(),
            };
            let export = task_export_projection_v2(&task);
            assert!(export.json.get("dueOn").is_none());
            assert!(export.json.get("due_on").is_none());
            assert_eq!(export.json["timePlan"]["kind"], kind.code());
            assert!(export.csv_header.contains("time_plan_kind,time_plan_date"));
            assert!(!export.csv_header.contains("due_on"));
            assert!(export.markdown.ends_with(expected));
        }
    }

    #[test]
    fn lifecycle_views_and_restore_preserve_identity_fields_and_are_idempotent() {
        let (_root, mut service) = fixture();
        let mut completed = draft(910, "同名终态任务", None);
        completed.priority = Priority::High;
        completed.time_plan = TimePlan {
            kind: TimePlanKind::ShortTerm,
            date: None,
        };
        completed.next_action = Some("保留下一步".to_owned());
        service
            .create_task(&context(&service, 910), &completed)
            .unwrap();
        service
            .complete_task(&context(&service, 911), &completed.id, 1)
            .unwrap();
        let before = service.task_write_snapshot(&completed.id).unwrap();
        let completed_view = service
            .query_tasks_by_lifecycle(TaskLifecycleView::Completed, "同名")
            .unwrap();
        assert_eq!(completed_view.total, 1);
        assert_eq!(completed_view.tasks[0].task.id, completed.id);
        assert!(completed_view.tasks[0].lifecycle_at.is_some());
        assert_eq!(
            service
                .query_tasks_by_lifecycle(TaskLifecycleView::Archived, "")
                .unwrap()
                .total,
            0
        );

        let restore_context = context(&service, 912);
        let committed = service
            .restore_task(&restore_context, &completed.id, before.version)
            .unwrap();
        let replay = service
            .restore_task(&restore_context, &completed.id, before.version)
            .unwrap();
        assert_eq!(committed.commit_seq, replay.commit_seq);
        assert!(replay.replayed);
        let after = service.task_write_snapshot(&completed.id).unwrap();
        assert_eq!(after.task.id, before.task.id);
        assert_eq!(after.task.title, before.task.title);
        assert_eq!(after.task.priority, before.task.priority);
        assert_eq!(after.task.time_plan, before.task.time_plan);
        assert_eq!(after.task.next_action, before.task.next_action);
        assert_eq!(after.task.project_id, before.task.project_id);
        assert_eq!(after.task.area_id, before.task.area_id);
        assert_eq!(after.task.task_type_id, before.task.task_type_id);
        assert_eq!(after.task.status, TaskStatus::Todo);
        assert_eq!(after.version, before.version + 1);
        assert_eq!(
            service
                .query_tasks_by_lifecycle(TaskLifecycleView::Completed, "")
                .unwrap()
                .total,
            0
        );
        let stale = service
            .restore_task(&context(&service, 913), &completed.id, before.version)
            .unwrap_err();
        assert_eq!(stale.code, ErrorCode::VersionConflict);

        let mut archived = draft(914, "同名终态任务", None);
        archived.time_plan = TimePlan {
            kind: TimePlanKind::LongTerm,
            date: None,
        };
        service
            .create_task(&context(&service, 914), &archived)
            .unwrap();
        service
            .archive_task(&context(&service, 915), &archived.id, 1)
            .unwrap();
        let archived_view = service
            .query_tasks_by_lifecycle(TaskLifecycleView::Archived, "同名")
            .unwrap();
        assert_eq!(archived_view.total, 1);
        assert_eq!(archived_view.tasks[0].task.id, archived.id);
        assert_eq!(
            archived_view.tasks[0].task.time_plan.kind,
            TimePlanKind::LongTerm
        );
    }

    #[test]
    fn archived_project_is_grandfathered_only_for_the_original_task_binding() {
        let (_root, mut service) = fixture();
        let project = id(920);
        service
            .create_project(&context(&service, 920), &project, "归档前项目", 0, 1)
            .unwrap();
        let mut task = draft(921, "保留原归属", Some(&project));
        service.create_task(&context(&service, 921), &task).unwrap();
        service
            .archive_project(&context(&service, 922), &project, 1, 2)
            .unwrap();

        task.title = "已修改标题".into();
        service
            .update_task(&context(&service, 923), &task, 1)
            .unwrap();
        assert_eq!(
            service
                .task_write_snapshot(&task.id)
                .unwrap()
                .task
                .project_id,
            Some(project.clone())
        );

        task.project_id = None;
        service
            .update_task(&context(&service, 924), &task, 2)
            .unwrap();
        task.project_id = Some(project.clone());
        let reselect = service
            .update_task(&context(&service, 925), &task, 3)
            .unwrap_err();
        assert_eq!(reselect.code, ErrorCode::TargetInactive);

        let another = draft(926, "新任务不能选归档项目", Some(&project));
        let create = service
            .create_task(&context(&service, 926), &another)
            .unwrap_err();
        assert_eq!(create.code, ErrorCode::TargetInactive);
    }

    #[test]
    fn read_snapshot_keeps_bootstrap_consistent_across_an_independent_writer() {
        let (root, mut reader) = fixture();
        let project = id(980);
        reader
            .create_project(&context(&reader, 980), &project, "before", 0, 1)
            .unwrap();
        let mut task = draft(981, "before", Some(&project));
        reader.create_task(&context(&reader, 981), &task).unwrap();
        let mut writer = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        let before = reader.query_reference_data().unwrap();
        let (generation, references, home) = reader
            .read_snapshot(|snapshot| {
                // Pin the read snapshot, then commit through another actual SQLite connection.
                let generation = snapshot.store_generation()?;
                let references = snapshot.query_reference_data()?;
                writer.rename_project(&context(&writer, 982), &project, "after", 1)?;
                task.title = "after".into();
                writer.update_task(&context(&writer, 983), &task, 1)?;
                let home = snapshot.query_home_tasks(GroupBy::Project, SortBy::Priority)?;
                Ok((generation, references, home))
            })
            .unwrap();
        assert_eq!(generation, writer.store_generation().unwrap());
        assert_eq!(references, before);
        assert_eq!(references.read_boundary, home.read_boundary);
        let group = home
            .groups
            .iter()
            .find(|group| group.tasks.iter().any(|item| item.id == task.id))
            .unwrap();
        assert_eq!(group.label, "before");
        assert_eq!(group.tasks[0].title, "before");
        let after = reader
            .query_home_tasks(GroupBy::Project, SortBy::Priority)
            .unwrap();
        assert!(after.read_boundary > home.read_boundary);
        assert_eq!(after.groups[0].tasks[0].title, "after");
        assert_eq!(
            reader
                .store
                .connection
                .pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
                .unwrap(),
            8
        );
    }

    #[test]
    fn restore_task_as_in_progress_binds_target_into_receipt_and_rejects_terminal_targets() {
        let (_root, mut service) = fixture();
        let task = draft(970, "撤销回到进行中", None);
        service.create_task(&context(&service, 970), &task).unwrap();
        service
            .complete_task(&context(&service, 971), &task.id, 1)
            .unwrap();
        for target in [TaskStatus::Completed, TaskStatus::Archived] {
            let rejected = service
                .restore_task_as(&context(&service, 972), &task.id, 2, target)
                .unwrap_err();
            assert_eq!(rejected.code, ErrorCode::ValidationFailed);
        }
        let restore = context(&service, 973);
        let commit = service
            .restore_task_as(&restore, &task.id, 2, TaskStatus::InProgress)
            .unwrap();
        let replay = service
            .restore_task_as(&restore, &task.id, 2, TaskStatus::InProgress)
            .unwrap();
        assert!(replay.replayed);
        assert_eq!(replay.commit_seq, commit.commit_seq);
        let after = service.task_write_snapshot(&task.id).unwrap();
        assert_eq!(after.task.status, TaskStatus::InProgress);
        assert_eq!(after.version, 3);
        let reconcile = |target| {
            service
                .reconcile_task_restore_operation_as(
                    &restore.store_generation,
                    &restore.operation_id,
                    &task.id,
                    2,
                    target,
                )
                .unwrap()
                .status
        };
        assert_eq!(
            reconcile(TaskStatus::InProgress),
            RecoveryStatusV1::Committed
        );
        // The same operation can never be reinterpreted as a different restore target.
        assert_eq!(
            reconcile(TaskStatus::Todo),
            RecoveryStatusV1::OperationConflict
        );
        let rebound = service.restore_task(&restore, &task.id, 2).unwrap_err();
        assert_eq!(rebound.code, ErrorCode::OperationConflict);
        assert_eq!(service.task_write_snapshot(&task.id).unwrap().version, 3);
    }

    #[test]
    fn restore_recovery_strictly_binds_generation_command_task_and_base_without_writes() {
        let (_root, mut service) = fixture();
        let task = draft(960, "恢复严格对账", None);
        service.create_task(&context(&service, 960), &task).unwrap();
        let complete = context(&service, 961);
        service.complete_task(&complete, &task.id, 1).unwrap();
        let restore = context(&service, 962);
        let missing = service
            .reconcile_task_restore_operation(
                &restore.store_generation,
                &restore.operation_id,
                &task.id,
                2,
            )
            .unwrap();
        assert_eq!(missing.status, RecoveryStatusV1::NotFound);
        let commit = service.restore_task(&restore, &task.id, 2).unwrap();
        let seq = service.query_reference_data().unwrap().read_boundary;
        let receipt_count: i64 = service
            .store
            .connection
            .query_row("SELECT count(*) FROM command_receipts", [], |row| {
                row.get(0)
            })
            .unwrap();
        let found = service
            .reconcile_task_restore_operation(
                &restore.store_generation,
                &restore.operation_id,
                &task.id,
                2,
            )
            .unwrap();
        assert_eq!(found.status, RecoveryStatusV1::Committed);
        assert_eq!(found.commit_seq, Some(commit.commit_seq));
        assert!(found.snapshot.is_none());
        for (operation_id, task_id, base) in [
            (&restore.operation_id, task.id.clone(), 1),
            (&restore.operation_id, id(963), 2),
            (&complete.operation_id, task.id.clone(), 1),
        ] {
            assert_eq!(
                service
                    .reconcile_task_restore_operation(
                        &restore.store_generation,
                        operation_id,
                        &task_id,
                        base
                    )
                    .unwrap()
                    .status,
                RecoveryStatusV1::OperationConflict
            );
        }
        assert_eq!(
            service
                .reconcile_task_restore_operation(&id(964), &restore.operation_id, &task.id, 2)
                .unwrap_err()
                .code,
            ErrorCode::StoreGenerationMismatch
        );
        assert_eq!(service.task_write_snapshot(&task.id).unwrap().version, 3);
        assert_eq!(service.query_reference_data().unwrap().read_boundary, seq);
        assert_eq!(
            service
                .store
                .connection
                .query_row("SELECT count(*) FROM command_receipts", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            receipt_count
        );
        assert_eq!(
            service
                .store
                .connection
                .pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
                .unwrap(),
            8
        );
    }

    #[test]
    fn task_and_reference_recovery_strictly_bind_the_original_d2_digest() {
        let (_root, mut service) = fixture();
        let mut task = draft(930, "原任务", None);
        service.create_task(&context(&service, 930), &task).unwrap();
        task.title = "已保存字段".into();
        let update_context = context(&service, 931);
        let update = service.update_task(&update_context, &task, 1).unwrap();
        let recovered = service
            .reconcile_task_field_operation(
                &update_context.store_generation,
                &update_context.operation_id,
                &task,
                1,
            )
            .unwrap();
        assert_eq!(recovered.status, RecoveryStatusV1::Committed);
        assert_eq!(recovered.commit_seq, Some(update.commit_seq));
        assert_eq!(recovered.snapshot.unwrap().version, 2);

        let mut wrong = task.clone();
        wrong.title = "不同冻结载荷".into();
        assert_eq!(
            service
                .reconcile_task_field_operation(
                    &update_context.store_generation,
                    &update_context.operation_id,
                    &wrong,
                    1,
                )
                .unwrap()
                .status,
            RecoveryStatusV1::OperationConflict
        );
        assert_eq!(
            service
                .reconcile_task_field_operation(
                    &update_context.store_generation,
                    &id(999),
                    &task,
                    1,
                )
                .unwrap()
                .status,
            RecoveryStatusV1::NotFound
        );

        let project = id(932);
        let create_context = context(&service, 932);
        let created = service
            .create_project(&create_context, &project, "恢复项目", 0, 1)
            .unwrap();
        let reference = service
            .reconcile_reference_create_operation(
                &create_context.store_generation,
                &create_context.operation_id,
                None,
                &project,
                "恢复项目",
                0,
                1,
            )
            .unwrap();
        assert_eq!(reference.status, RecoveryStatusV1::Committed);
        assert_eq!(reference.commit_seq, Some(created.commit_seq));
        assert!(reference
            .snapshot
            .unwrap()
            .projects
            .iter()
            .any(|item| item.id == project));
        assert_eq!(
            service
                .reconcile_reference_create_operation(
                    &create_context.store_generation,
                    &create_context.operation_id,
                    None,
                    &project,
                    "另一名称",
                    0,
                    1,
                )
                .unwrap()
                .status,
            RecoveryStatusV1::OperationConflict
        );
    }
}
