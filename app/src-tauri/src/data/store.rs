use crate::data::error::{ErrorCode, WorkbenchError};
use rusqlite::{Connection, OpenFlags, TransactionBehavior};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Write};
#[cfg(test)]
use std::path::Component;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use tauri::Manager;
use time::format_description::FormatItem;
use time::macros::format_description;
use time::OffsetDateTime;
use uuid::Uuid;

pub const APPLICATION_ID: i64 = 0x5355_5355;
pub const SCHEMA_VERSION: i64 = 8;
pub const MINIMUM_SQLITE_VERSION_NUMBER: i32 = 3_051_003;
const DATABASE_RELATIVE_PATH: &str = "data/workbench.sqlite3";
const MIGRATION_NAME: &str = "0001_d1_store_foundation";
const MIGRATION_2_NAME: &str = "0002_d2_task_management";
const MIGRATION_3_NAME: &str = "0003_d3_task_detail_reliability";
const MIGRATION_4_NAME: &str = "0004_d6_local_knowledge_cards";
const MIGRATION_5_NAME: &str = "0005_quick_capture_and_ideas";
const MIGRATION_6_NAME: &str = "0006_task_time_plan_four_state";
const MIGRATION_7_NAME: &str = "0007_unified_trash";
const MIGRATION_8_NAME: &str = "0008_idea_image_attachments";
const WORKER_CAPACITY: usize = 16;
const TIMESTAMP_FORMAT: &[FormatItem<'static>] =
    format_description!("[year]-[month]-[day]T[hour]:[minute]:[second].[subsecond digits:6]Z");

const MIGRATION_STATEMENTS: [&str; 3] = [
    "CREATE TABLE schema_migrations (\
        version INTEGER PRIMARY KEY,\
        name TEXT NOT NULL UNIQUE,\
        checksum TEXT NOT NULL,\
        applied_at TEXT NOT NULL\
    ) STRICT",
    "CREATE TABLE store_metadata (\
        id INTEGER PRIMARY KEY CHECK (id = 1),\
        store_generation TEXT NOT NULL,\
        commit_seq INTEGER NOT NULL DEFAULT 0 CHECK (commit_seq >= 0),\
        created_at TEXT NOT NULL,\
        updated_at TEXT NOT NULL\
    ) STRICT",
    "CREATE TABLE collection_revisions (\
        collection_key TEXT PRIMARY KEY CHECK (collection_key IN ('projects', 'areas', 'task_types')),\
        version INTEGER NOT NULL CHECK (version >= 1),\
        updated_at TEXT NOT NULL\
    ) STRICT",
];

const MIGRATION_2_STATEMENTS: &[&str] = &[
    "CREATE TABLE projects (\
        id TEXT PRIMARY KEY, name TEXT NOT NULL CHECK (length(trim(name)) > 0),\
        normalized_name TEXT NOT NULL CHECK (length(normalized_name) > 0),\
        sort_order INTEGER, last_active_sort_order INTEGER,\
        version INTEGER NOT NULL CHECK (version >= 1),\
        created_at TEXT NOT NULL, updated_at TEXT NOT NULL, archived_at TEXT, retired_at TEXT,\
        CHECK ((retired_at IS NOT NULL AND sort_order IS NULL) OR\
               (retired_at IS NULL AND archived_at IS NULL AND sort_order IS NOT NULL AND sort_order >= 0) OR\
               (retired_at IS NULL AND archived_at IS NOT NULL AND sort_order IS NULL AND last_active_sort_order IS NOT NULL AND last_active_sort_order >= 0))\
    ) STRICT",
    "CREATE UNIQUE INDEX projects_active_sort_unique ON projects(sort_order)\
        WHERE retired_at IS NULL AND archived_at IS NULL",
    "CREATE TABLE areas (\
        id TEXT PRIMARY KEY, name TEXT NOT NULL CHECK (length(trim(name)) > 0),\
        normalized_name TEXT NOT NULL CHECK (length(normalized_name) > 0),\
        sort_order INTEGER, version INTEGER NOT NULL CHECK (version >= 1),\
        created_at TEXT NOT NULL, updated_at TEXT NOT NULL, retired_at TEXT,\
        CHECK ((retired_at IS NULL AND sort_order IS NOT NULL AND sort_order >= 0) OR\
               (retired_at IS NOT NULL AND sort_order IS NULL))\
    ) STRICT",
    "CREATE UNIQUE INDEX areas_active_name_unique ON areas(normalized_name) WHERE retired_at IS NULL",
    "CREATE UNIQUE INDEX areas_active_sort_unique ON areas(sort_order) WHERE retired_at IS NULL",
    "CREATE TABLE task_types (\
        id TEXT PRIMARY KEY, name TEXT NOT NULL CHECK (length(trim(name)) > 0),\
        normalized_name TEXT NOT NULL CHECK (length(normalized_name) > 0),\
        sort_order INTEGER, version INTEGER NOT NULL CHECK (version >= 1),\
        created_at TEXT NOT NULL, updated_at TEXT NOT NULL, retired_at TEXT,\
        CHECK ((retired_at IS NULL AND sort_order IS NOT NULL AND sort_order >= 0) OR\
               (retired_at IS NOT NULL AND sort_order IS NULL))\
    ) STRICT",
    "CREATE UNIQUE INDEX task_types_active_name_unique ON task_types(normalized_name) WHERE retired_at IS NULL",
    "CREATE UNIQUE INDEX task_types_active_sort_unique ON task_types(sort_order) WHERE retired_at IS NULL",
    "CREATE TABLE tasks (\
        id TEXT PRIMARY KEY, title TEXT NOT NULL CHECK (length(trim(title)) > 0),\
        status TEXT CHECK (status IN ('todo','in_progress','completed','archived')),\
        priority TEXT CHECK (priority IN ('urgent','high','normal','low')),\
        due_on TEXT CHECK (due_on IS NULL OR (length(due_on)=10 AND due_on GLOB '[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]')),\
        next_action TEXT, project_id TEXT, area_id TEXT, task_type_id TEXT,\
        is_current INTEGER NOT NULL DEFAULT 0 CHECK (is_current IN (0,1)),\
        version INTEGER NOT NULL CHECK (version >= 1), created_at TEXT NOT NULL, updated_at TEXT NOT NULL,\
        completed_at TEXT, archived_at TEXT, trashed_at TEXT,\
        FOREIGN KEY(project_id) REFERENCES projects(id) ON UPDATE RESTRICT ON DELETE RESTRICT,\
        FOREIGN KEY(area_id) REFERENCES areas(id) ON UPDATE RESTRICT ON DELETE RESTRICT,\
        FOREIGN KEY(task_type_id) REFERENCES task_types(id) ON UPDATE RESTRICT ON DELETE RESTRICT,\
        CHECK ((status = 'completed') = (completed_at IS NOT NULL)),\
        CHECK ((status = 'archived') = (archived_at IS NOT NULL)),\
        CHECK (is_current = 0 OR (status IN ('todo','in_progress') AND trashed_at IS NULL))\
    ) STRICT",
    "CREATE UNIQUE INDEX tasks_one_current ON tasks(is_current)\
        WHERE is_current = 1 AND status IN ('todo','in_progress') AND trashed_at IS NULL",
    "CREATE INDEX tasks_home_project ON tasks(status, trashed_at, project_id)",
    "CREATE INDEX tasks_home_area ON tasks(status, trashed_at, area_id)",
    "CREATE INDEX tasks_home_task_type ON tasks(status, trashed_at, task_type_id)",
    "CREATE INDEX tasks_project_lifecycle ON tasks(project_id, status)",
    "CREATE INDEX tasks_area_lifecycle ON tasks(area_id, status)",
    "CREATE INDEX tasks_type_lifecycle ON tasks(task_type_id, status)",
    "CREATE INDEX tasks_stable_sort ON tasks(priority, due_on, created_at, id)",
    "CREATE TABLE data_issues (\
        id TEXT PRIMARY KEY, entity_type TEXT NOT NULL, entity_id TEXT NOT NULL, field_name TEXT NOT NULL,\
        raw_value TEXT NOT NULL, source TEXT NOT NULL CHECK (source IN ('import','migration','legacy')),\
        status TEXT NOT NULL CHECK (status IN ('open','resolved','ignored')), resolved_value TEXT,\
        created_at TEXT NOT NULL, updated_at TEXT NOT NULL\
    ) STRICT",
    "CREATE UNIQUE INDEX data_issues_one_open_field ON data_issues(entity_type, entity_id, field_name) WHERE status = 'open'",
];

const MIGRATION_3_STATEMENTS: &[&str] = &[
    "CREATE TABLE task_details (\
        task_id TEXT PRIMARY KEY, notes TEXT NOT NULL DEFAULT '',\
        version INTEGER NOT NULL CHECK (version >= 1),\
        created_at TEXT NOT NULL, updated_at TEXT NOT NULL,\
        FOREIGN KEY(task_id) REFERENCES tasks(id) ON UPDATE RESTRICT ON DELETE RESTRICT\
    ) STRICT",
    "CREATE TABLE task_detail_links (\
        id TEXT PRIMARY KEY, task_id TEXT NOT NULL, label TEXT, url TEXT NOT NULL CHECK (length(trim(url)) > 0),\
        sort_order INTEGER NOT NULL CHECK (sort_order >= 0), created_at TEXT NOT NULL, updated_at TEXT NOT NULL,\
        FOREIGN KEY(task_id) REFERENCES task_details(task_id) ON UPDATE RESTRICT ON DELETE RESTRICT,\
        UNIQUE(task_id, sort_order)\
    ) STRICT",
    "CREATE INDEX task_detail_links_task ON task_detail_links(task_id, sort_order)",
    "CREATE TABLE durable_drafts (\
        draft_id TEXT PRIMARY KEY, aggregate_type TEXT NOT NULL CHECK (aggregate_type = 'task_detail'),\
        aggregate_id TEXT NOT NULL, base_version INTEGER NOT NULL CHECK (base_version >= 0),\
        payload_canonical TEXT NOT NULL, payload_digest TEXT NOT NULL CHECK (length(payload_digest) = 64),\
        pending_operation_id TEXT, pending_payload_canonical TEXT, pending_payload_digest TEXT,\
        state TEXT NOT NULL CHECK (state IN ('editing','pending','reconcile_required')),\
        version INTEGER NOT NULL CHECK (version >= 1), created_at TEXT NOT NULL, updated_at TEXT NOT NULL,\
        FOREIGN KEY(aggregate_id) REFERENCES tasks(id) ON UPDATE RESTRICT ON DELETE RESTRICT,\
        CHECK ((state = 'editing' AND pending_operation_id IS NULL AND pending_payload_canonical IS NULL AND pending_payload_digest IS NULL) OR\
               (state IN ('pending','reconcile_required') AND pending_operation_id IS NOT NULL AND pending_payload_canonical IS NOT NULL AND pending_payload_digest IS NOT NULL))\
    ) STRICT",
    "CREATE UNIQUE INDEX durable_drafts_pending_operation ON durable_drafts(pending_operation_id) WHERE pending_operation_id IS NOT NULL",
    "CREATE INDEX durable_drafts_aggregate ON durable_drafts(aggregate_type, aggregate_id, updated_at)",
    "CREATE TABLE command_receipts (\
        operation_id TEXT PRIMARY KEY, actor_id TEXT NOT NULL, capability TEXT NOT NULL,\
        target_type TEXT, target_id TEXT, precondition_canonical TEXT NOT NULL,\
        payload_digest TEXT NOT NULL CHECK (length(payload_digest) = 64),\
        outcome TEXT NOT NULL CHECK (outcome IN ('prepared','committed','explicit_failed')),\
        result_canonical TEXT, error_code TEXT, commit_seq INTEGER, prepared_at TEXT NOT NULL, finished_at TEXT,\
        CHECK ((outcome = 'prepared' AND result_canonical IS NULL AND error_code IS NULL AND commit_seq IS NULL AND finished_at IS NULL) OR\
               (outcome = 'committed' AND result_canonical IS NOT NULL AND error_code IS NULL AND commit_seq IS NOT NULL AND finished_at IS NOT NULL) OR\
               (outcome = 'explicit_failed' AND result_canonical IS NULL AND error_code IS NOT NULL AND commit_seq IS NULL AND finished_at IS NOT NULL))\
    ) STRICT",
    "CREATE INDEX command_receipts_target ON command_receipts(target_type, target_id, prepared_at)",
    "CREATE INDEX command_receipts_outcome ON command_receipts(outcome, prepared_at)",
];

const MIGRATION_4_STATEMENTS: &[&str] = &[
    "CREATE TABLE knowledge_cards (\
        id TEXT PRIMARY KEY, title TEXT NOT NULL CHECK (length(trim(title)) > 0),\
        body TEXT NOT NULL DEFAULT '', archived_at TEXT,\
        version INTEGER NOT NULL CHECK (version >= 1),\
        created_at TEXT NOT NULL, updated_at TEXT NOT NULL\
    ) STRICT",
    "CREATE INDEX knowledge_cards_lifecycle ON knowledge_cards(archived_at, updated_at DESC, id)",
    "CREATE TABLE knowledge_card_links (\
        id TEXT PRIMARY KEY, card_id TEXT NOT NULL, label TEXT,\
        url TEXT NOT NULL CHECK (length(trim(url)) > 0),\
        sort_order INTEGER NOT NULL CHECK (sort_order >= 0),\
        created_at TEXT NOT NULL, updated_at TEXT NOT NULL,\
        FOREIGN KEY(card_id) REFERENCES knowledge_cards(id) ON UPDATE RESTRICT ON DELETE RESTRICT,\
        UNIQUE(card_id, sort_order)\
    ) STRICT",
    "CREATE INDEX knowledge_card_links_card ON knowledge_card_links(card_id, sort_order)",
    "CREATE TABLE knowledge_card_tags (\
        card_id TEXT NOT NULL, tag TEXT NOT NULL CHECK (length(trim(tag)) > 0),\
        normalized_tag TEXT NOT NULL CHECK (length(normalized_tag) > 0),\
        sort_order INTEGER NOT NULL CHECK (sort_order >= 0),\
        created_at TEXT NOT NULL, updated_at TEXT NOT NULL,\
        PRIMARY KEY(card_id, normalized_tag),\
        FOREIGN KEY(card_id) REFERENCES knowledge_cards(id) ON UPDATE RESTRICT ON DELETE RESTRICT,\
        UNIQUE(card_id, sort_order)\
    ) STRICT",
    "CREATE INDEX knowledge_card_tags_search ON knowledge_card_tags(normalized_tag, card_id)",
    "CREATE TABLE knowledge_card_relations (\
        id TEXT PRIMARY KEY, card_id TEXT NOT NULL,\
        target_type TEXT NOT NULL CHECK (target_type IN ('task','project')), target_id TEXT NOT NULL,\
        sort_order INTEGER NOT NULL CHECK (sort_order >= 0), created_at TEXT NOT NULL, updated_at TEXT NOT NULL,\
        FOREIGN KEY(card_id) REFERENCES knowledge_cards(id) ON UPDATE RESTRICT ON DELETE RESTRICT,\
        UNIQUE(card_id, target_type, target_id), UNIQUE(card_id, sort_order)\
    ) STRICT",
    "CREATE INDEX knowledge_card_relations_card ON knowledge_card_relations(card_id, sort_order)",
    "CREATE TABLE knowledge_drafts (\
        draft_id TEXT PRIMARY KEY, card_id TEXT NOT NULL, base_version INTEGER NOT NULL CHECK (base_version >= 0),\
        payload_canonical TEXT NOT NULL, payload_digest TEXT NOT NULL CHECK (length(payload_digest) = 64),\
        pending_operation_id TEXT, pending_payload_canonical TEXT, pending_payload_digest TEXT,\
        state TEXT NOT NULL CHECK (state IN ('editing','pending','reconcile_required')),\
        version INTEGER NOT NULL CHECK (version >= 1), created_at TEXT NOT NULL, updated_at TEXT NOT NULL,\
        CHECK ((state = 'editing' AND pending_operation_id IS NULL AND pending_payload_canonical IS NULL AND pending_payload_digest IS NULL) OR\
               (state IN ('pending','reconcile_required') AND pending_operation_id IS NOT NULL AND pending_payload_canonical IS NOT NULL AND pending_payload_digest IS NOT NULL))\
    ) STRICT",
    "CREATE UNIQUE INDEX knowledge_drafts_card ON knowledge_drafts(card_id)",
    "CREATE UNIQUE INDEX knowledge_drafts_pending_operation ON knowledge_drafts(pending_operation_id) WHERE pending_operation_id IS NOT NULL",
];

const MIGRATION_5_STATEMENTS: &[&str] = &[
    "CREATE TABLE ideas (id TEXT PRIMARY KEY, title TEXT NOT NULL CHECK(length(trim(title))>0), notes TEXT NOT NULL DEFAULT '', status TEXT NOT NULL CHECK(status IN ('inbox','processed','archived')), pre_archive_status TEXT CHECK(pre_archive_status IS NULL OR pre_archive_status IN ('inbox','processed')), version INTEGER NOT NULL CHECK(version>=1), created_at TEXT NOT NULL, updated_at TEXT NOT NULL, processed_at TEXT, archived_at TEXT, trashed_at TEXT, CHECK((status='inbox' AND processed_at IS NULL AND archived_at IS NULL AND pre_archive_status IS NULL) OR (status='processed' AND processed_at IS NOT NULL AND archived_at IS NULL AND pre_archive_status IS NULL) OR (status='archived' AND archived_at IS NOT NULL AND pre_archive_status IS NOT NULL AND ((pre_archive_status='processed' AND processed_at IS NOT NULL) OR (pre_archive_status='inbox' AND processed_at IS NULL))))) STRICT",
    "CREATE INDEX ideas_lifecycle ON ideas(status,trashed_at,updated_at DESC,id); CREATE INDEX ideas_created ON ideas(trashed_at,created_at DESC,id)",
    "CREATE TABLE idea_tags (idea_id TEXT NOT NULL, tag TEXT NOT NULL CHECK(length(trim(tag))>0), normalized_tag TEXT NOT NULL CHECK(length(normalized_tag)>0), sort_order INTEGER NOT NULL CHECK(sort_order>=0), created_at TEXT NOT NULL, updated_at TEXT NOT NULL, PRIMARY KEY(idea_id,normalized_tag), FOREIGN KEY(idea_id) REFERENCES ideas(id) ON UPDATE RESTRICT ON DELETE RESTRICT, UNIQUE(idea_id,sort_order)) STRICT; CREATE INDEX idea_tags_search ON idea_tags(normalized_tag,idea_id)",
    "CREATE TABLE idea_conversions (id TEXT PRIMARY KEY, idea_id TEXT NOT NULL UNIQUE, operation_id TEXT NOT NULL UNIQUE, target_type TEXT NOT NULL CHECK(target_type IN ('task','project','knowledge')), task_id TEXT, project_id TEXT, knowledge_card_id TEXT, source_title_snapshot TEXT NOT NULL, source_notes_snapshot TEXT NOT NULL, created_at TEXT NOT NULL, FOREIGN KEY(idea_id) REFERENCES ideas(id) ON UPDATE RESTRICT ON DELETE RESTRICT, FOREIGN KEY(task_id) REFERENCES tasks(id) ON UPDATE RESTRICT ON DELETE RESTRICT, FOREIGN KEY(project_id) REFERENCES projects(id) ON UPDATE RESTRICT ON DELETE RESTRICT, FOREIGN KEY(knowledge_card_id) REFERENCES knowledge_cards(id) ON UPDATE RESTRICT ON DELETE RESTRICT, CHECK((target_type='task' AND task_id IS NOT NULL AND project_id IS NULL AND knowledge_card_id IS NULL) OR (target_type='project' AND task_id IS NULL AND project_id IS NOT NULL AND knowledge_card_id IS NULL) OR (target_type='knowledge' AND task_id IS NULL AND project_id IS NULL AND knowledge_card_id IS NOT NULL))) STRICT; CREATE UNIQUE INDEX idea_conversions_task ON idea_conversions(task_id) WHERE task_id IS NOT NULL; CREATE UNIQUE INDEX idea_conversions_project ON idea_conversions(project_id) WHERE project_id IS NOT NULL; CREATE UNIQUE INDEX idea_conversions_knowledge ON idea_conversions(knowledge_card_id) WHERE knowledge_card_id IS NOT NULL",
    "CREATE TABLE capture_drafts (capture_id TEXT PRIMARY KEY, slot TEXT NOT NULL UNIQUE CHECK(slot='default'), capture_type TEXT CHECK(capture_type IS NULL OR capture_type IN ('task','idea')), text TEXT NOT NULL DEFAULT '', payload_hash TEXT NOT NULL CHECK(length(payload_hash)=64), save_state TEXT NOT NULL CHECK(save_state IN ('editing','pending','reconcile_required')), pending_operation_id TEXT, pending_type TEXT CHECK(pending_type IS NULL OR pending_type IN ('task','idea')), pending_text TEXT, pending_hash TEXT CHECK(pending_hash IS NULL OR length(pending_hash)=64), version INTEGER NOT NULL CHECK(version>=1), created_at TEXT NOT NULL, updated_at TEXT NOT NULL, CHECK((save_state='editing' AND pending_operation_id IS NULL AND pending_type IS NULL AND pending_text IS NULL AND pending_hash IS NULL) OR (save_state IN ('pending','reconcile_required') AND pending_operation_id IS NOT NULL AND pending_type IS NOT NULL AND pending_text IS NOT NULL AND pending_hash IS NOT NULL))) STRICT; CREATE UNIQUE INDEX capture_drafts_pending_operation ON capture_drafts(pending_operation_id) WHERE pending_operation_id IS NOT NULL",
    "CREATE TABLE capture_commits (capture_id TEXT PRIMARY KEY, operation_id TEXT NOT NULL UNIQUE, payload_hash TEXT NOT NULL CHECK(length(payload_hash)=64), target_type TEXT NOT NULL CHECK(target_type IN ('task','idea')), task_id TEXT, idea_id TEXT, committed_at TEXT NOT NULL, FOREIGN KEY(task_id) REFERENCES tasks(id) ON UPDATE RESTRICT ON DELETE RESTRICT, FOREIGN KEY(idea_id) REFERENCES ideas(id) ON UPDATE RESTRICT ON DELETE RESTRICT, CHECK((target_type='task' AND task_id IS NOT NULL AND idea_id IS NULL) OR (target_type='idea' AND task_id IS NULL AND idea_id IS NOT NULL))) STRICT",
    "CREATE TABLE capture_settings (id INTEGER PRIMARY KEY CHECK(id=1), shortcut_enabled INTEGER NOT NULL CHECK(shortcut_enabled IN (0,1)), shortcut_accelerator TEXT, version INTEGER NOT NULL CHECK(version>=1), created_at TEXT NOT NULL, updated_at TEXT NOT NULL, CHECK(shortcut_enabled=0 OR shortcut_accelerator IS NOT NULL)) STRICT",
    // v1's closed CHECK cannot accept the v5 collection key. This metadata-only
    // rebuild preserves all existing values and never rewrites a business row.
    "ALTER TABLE collection_revisions RENAME TO collection_revisions_v4; CREATE TABLE collection_revisions (collection_key TEXT PRIMARY KEY CHECK(collection_key IN ('projects','areas','task_types','ideas')), version INTEGER NOT NULL CHECK(version>=1), updated_at TEXT NOT NULL) STRICT; INSERT INTO collection_revisions SELECT * FROM collection_revisions_v4; DROP TABLE collection_revisions_v4",
];

const MIGRATION_6_STATEMENTS: &[&str] = &[
    "ALTER TABLE tasks ADD COLUMN time_plan_kind TEXT NOT NULL DEFAULT 'unscheduled' CHECK(time_plan_kind IN ('unscheduled','dated','short_term','long_term'))",
    "ALTER TABLE tasks ADD COLUMN time_plan_date TEXT CHECK((time_plan_kind='dated' AND time_plan_date IS NOT NULL AND length(time_plan_date)=10 AND time_plan_date GLOB '[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]' AND CAST(substr(time_plan_date,1,4) AS INTEGER) BETWEEN 1 AND 9999 AND CAST(substr(time_plan_date,6,2) AS INTEGER) BETWEEN 1 AND 12 AND CAST(substr(time_plan_date,9,2) AS INTEGER) BETWEEN 1 AND CASE CAST(substr(time_plan_date,6,2) AS INTEGER) WHEN 1 THEN 31 WHEN 3 THEN 31 WHEN 5 THEN 31 WHEN 7 THEN 31 WHEN 8 THEN 31 WHEN 10 THEN 31 WHEN 12 THEN 31 WHEN 4 THEN 30 WHEN 6 THEN 30 WHEN 9 THEN 30 WHEN 11 THEN 30 WHEN 2 THEN CASE WHEN CAST(substr(time_plan_date,1,4) AS INTEGER)%400=0 OR (CAST(substr(time_plan_date,1,4) AS INTEGER)%4=0 AND CAST(substr(time_plan_date,1,4) AS INTEGER)%100<>0) THEN 29 ELSE 28 END END) OR (time_plan_kind IN ('unscheduled','short_term','long_term') AND time_plan_date IS NULL))",
    "UPDATE tasks SET time_plan_kind=CASE WHEN due_on IS NULL THEN 'unscheduled' ELSE 'dated' END,time_plan_date=due_on",
    "DROP INDEX tasks_stable_sort",
    "ALTER TABLE tasks DROP COLUMN due_on",
    "CREATE INDEX tasks_home_time_plan_sort ON tasks(CASE time_plan_kind WHEN 'dated' THEN 0 WHEN 'short_term' THEN 1 WHEN 'long_term' THEN 2 WHEN 'unscheduled' THEN 3 ELSE 4 END,time_plan_date,CASE priority WHEN 'urgent' THEN 0 WHEN 'high' THEN 1 WHEN 'normal' THEN 2 WHEN 'low' THEN 3 ELSE 4 END,created_at,id) WHERE trashed_at IS NULL AND (status IN ('todo','in_progress') OR status IS NULL)",
    "CREATE INDEX tasks_home_priority_sort ON tasks(CASE priority WHEN 'urgent' THEN 0 WHEN 'high' THEN 1 WHEN 'normal' THEN 2 WHEN 'low' THEN 3 ELSE 4 END,CASE time_plan_kind WHEN 'dated' THEN 0 WHEN 'short_term' THEN 1 WHEN 'long_term' THEN 2 WHEN 'unscheduled' THEN 3 ELSE 4 END,time_plan_date,created_at,id) WHERE trashed_at IS NULL AND (status IN ('todo','in_progress') OR status IS NULL)",
];

const MIGRATION_7_STATEMENTS: &[&str] = &[
    "ALTER TABLE projects ADD COLUMN trashed_at TEXT NULL",
    "ALTER TABLE projects ADD COLUMN pre_trash_archived_at TEXT NULL",
    "ALTER TABLE projects ADD COLUMN pre_trash_sort_order INTEGER NULL",
    "ALTER TABLE knowledge_cards ADD COLUMN trashed_at TEXT NULL",
    "CREATE INDEX tasks_trash_order_v7 ON tasks(trashed_at DESC,id) WHERE trashed_at IS NOT NULL",
    "CREATE INDEX projects_trash_order_v7 ON projects(trashed_at DESC,id) WHERE trashed_at IS NOT NULL",
    "CREATE INDEX ideas_trash_order_v7 ON ideas(trashed_at DESC,id) WHERE trashed_at IS NOT NULL",
    "CREATE INDEX knowledge_cards_trash_order_v7 ON knowledge_cards(trashed_at DESC,id) WHERE trashed_at IS NOT NULL",
    "CREATE TRIGGER projects_trash_invariant_insert_v7 AFTER INSERT ON projects BEGIN SELECT CASE WHEN NOT ((NEW.trashed_at IS NULL AND NEW.pre_trash_archived_at IS NULL AND NEW.pre_trash_sort_order IS NULL) OR (NEW.trashed_at IS NOT NULL AND NEW.retired_at IS NULL AND NEW.sort_order IS NULL AND NEW.archived_at=NEW.trashed_at AND NEW.pre_trash_archived_at IS NULL AND NEW.pre_trash_sort_order IS NOT NULL AND NEW.pre_trash_sort_order>=0 AND NEW.last_active_sort_order=NEW.pre_trash_sort_order) OR (NEW.trashed_at IS NOT NULL AND NEW.retired_at IS NULL AND NEW.sort_order IS NULL AND NEW.pre_trash_archived_at IS NOT NULL AND NEW.archived_at=NEW.pre_trash_archived_at AND NEW.pre_trash_sort_order IS NULL AND NEW.last_active_sort_order IS NOT NULL AND NEW.last_active_sort_order>=0)) THEN RAISE(ABORT,'project_trash_invariant') END; END",
    "CREATE TRIGGER projects_trash_invariant_update_v7 AFTER UPDATE ON projects BEGIN SELECT CASE WHEN NOT ((NEW.trashed_at IS NULL AND NEW.pre_trash_archived_at IS NULL AND NEW.pre_trash_sort_order IS NULL) OR (NEW.trashed_at IS NOT NULL AND NEW.retired_at IS NULL AND NEW.sort_order IS NULL AND NEW.archived_at=NEW.trashed_at AND NEW.pre_trash_archived_at IS NULL AND NEW.pre_trash_sort_order IS NOT NULL AND NEW.pre_trash_sort_order>=0 AND NEW.last_active_sort_order=NEW.pre_trash_sort_order) OR (NEW.trashed_at IS NOT NULL AND NEW.retired_at IS NULL AND NEW.sort_order IS NULL AND NEW.pre_trash_archived_at IS NOT NULL AND NEW.archived_at=NEW.pre_trash_archived_at AND NEW.pre_trash_sort_order IS NULL AND NEW.last_active_sort_order IS NOT NULL AND NEW.last_active_sort_order>=0)) THEN RAISE(ABORT,'project_trash_invariant') END; END",
];

const MIGRATION_8_STATEMENTS: &[&str] = &[
    "CREATE TABLE idea_attachments (id TEXT PRIMARY KEY, idea_id TEXT NOT NULL UNIQUE, asset_digest TEXT NOT NULL CHECK(length(asset_digest)=64), object_key TEXT NOT NULL CHECK(length(object_key)>64 AND length(object_key)<=80), mime_type TEXT NOT NULL CHECK(mime_type IN ('image/png','image/jpeg','image/webp')), byte_length INTEGER NOT NULL CHECK(byte_length>0 AND byte_length<=15728640), width INTEGER NOT NULL CHECK(width>0 AND width<=32768), height INTEGER NOT NULL CHECK(height>0 AND height<=32768), version INTEGER NOT NULL CHECK(version>=1), created_at TEXT NOT NULL, updated_at TEXT NOT NULL, FOREIGN KEY(idea_id) REFERENCES ideas(id) ON UPDATE RESTRICT ON DELETE RESTRICT) STRICT",
    "CREATE INDEX idea_attachments_asset_v8 ON idea_attachments(asset_digest,idea_id)",
];

const SNAPSHOT_COUNT_TABLES: &[&str] = &[
    "projects",
    "areas",
    "task_types",
    "tasks",
    "data_issues",
    "task_details",
    "task_detail_links",
    "durable_drafts",
    "command_receipts",
    "knowledge_cards",
    "knowledge_card_links",
    "knowledge_card_tags",
    "knowledge_card_relations",
    "knowledge_drafts",
    "ideas",
    "idea_tags",
    "idea_conversions",
    "capture_drafts",
    "capture_commits",
    "capture_settings",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MigrationSafetyManifestV1 {
    snapshot_id: String,
    purpose: String,
    source_application_id: i64,
    source_user_version: i64,
    source_store_generation: String,
    source_commit_seq: i64,
    source_digest: String,
    task_due_digest: String,
    counts: BTreeMap<String, i64>,
    migration_checksums: BTreeMap<String, String>,
    target_migration: String,
    target_checksum: String,
    database_length: u64,
    database_sha256: String,
    created_at: String,
    application_version: String,
    state: String,
}

#[derive(Debug, Clone)]
struct VerifiedMigrationSnapshot {
    manifest: MigrationSafetyManifestV1,
    database_path: PathBuf,
    manifest_path: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreMetadata {
    pub store_generation: String,
    pub commit_seq: i64,
    pub application_id: i64,
    pub user_version: i64,
    pub sqlite_version: String,
}

pub struct StoreBootstrap;

impl StoreBootstrap {
    pub(crate) fn production_root<R: tauri::Runtime>(
        app: &tauri::AppHandle<R>,
    ) -> Result<PathBuf, WorkbenchError> {
        app.path().app_data_dir().map_err(|error| {
            WorkbenchError::new(
                ErrorCode::StorageUnavailable,
                format!("Tauri App Data resolution failed: {error}"),
            )
        })
    }

    /// The only non-test store entry. The root comes exclusively from Tauri's resolver.
    pub fn open_production<R: tauri::Runtime>(
        app: &tauri::AppHandle<R>,
    ) -> Result<StoreWorker, WorkbenchError> {
        let app_data_root = app.path().app_data_dir().map_err(|error| {
            WorkbenchError::new(
                ErrorCode::StorageUnavailable,
                format!("Tauri App Data resolution failed: {error}"),
            )
        })?;
        StoreWorker::spawn(app_data_root)
    }

    /// Resolver-bound D2 application-service entry for future transports.
    pub(crate) fn open_d2_at_root(
        root: &Path,
    ) -> Result<crate::data::domain::D2Service, WorkbenchError> {
        let mut counters = IoCounters::default();
        open_store_at(root, MigrationInjection::None, &mut counters)
            .map(crate::data::domain::D2Service::from_store)
    }

    #[cfg(test)]
    pub(crate) fn open_internal_scheduler_peer(
        root: &Path,
    ) -> Result<crate::data::domain::D2Service, WorkbenchError> {
        let mut counters = IoCounters::default();
        open_store_at(root, MigrationInjection::None, &mut counters)
            .map(crate::data::domain::D2Service::from_store)
    }

    #[cfg(feature = "mcp-test-support")]
    pub fn open_for_mcp_test(
        root: &Path,
    ) -> Result<crate::data::domain::D2Service, WorkbenchError> {
        let mut counters = IoCounters::default();
        open_store_at(root, MigrationInjection::None, &mut counters)
            .map(crate::data::domain::D2Service::from_store)
    }

    #[cfg(test)]
    pub(crate) fn open_for_test(root: &TestStoreRoot) -> Result<Store, WorkbenchError> {
        let mut counters = IoCounters::default();
        validate_test_root(
            root.path(),
            &root.boundaries.app_data,
            &root.boundaries.user_home,
            &mut counters,
        )?;
        open_store_at(root.path(), MigrationInjection::None, &mut counters)
    }

    /// Test-only legacy normalization seam. It is deliberately absent from
    /// production builds and only accepts a guarded synthetic `TestStoreRoot`.
    #[cfg(test)]
    pub(crate) fn open_legacy_fixture_for_test(
        root: &TestStoreRoot,
    ) -> Result<Store, WorkbenchError> {
        let mut counters = IoCounters::default();
        validate_test_root(
            root.path(),
            &root.boundaries.app_data,
            &root.boundaries.user_home,
            &mut counters,
        )?;
        let database_path = root.database_path();
        inspect_existing_store(&database_path, &mut counters)?;
        let mut connection = open_read_write(&database_path, &mut counters)?;
        migrate_if_needed(
            &mut connection,
            root.path(),
            true,
            MigrationInjection::None,
            &mut counters,
        )?;
        configure_connection(&connection)?;
        crate::data::domain::normalize_legacy_fixture(&mut connection)?;
        verify_store(&connection)?;
        Ok(Store {
            connection,
            root: root.path().to_path_buf(),
        })
    }

    #[cfg(test)]
    fn open_for_test_with_injection(
        root: &TestStoreRoot,
        injection: MigrationInjection,
    ) -> Result<Store, WorkbenchError> {
        let mut counters = IoCounters::default();
        validate_test_root(
            root.path(),
            &root.boundaries.app_data,
            &root.boundaries.user_home,
            &mut counters,
        )?;
        open_store_at(root.path(), injection, &mut counters)
    }
}

/// Prepare a verified legacy business backup for restore without ever mutating the
/// immutable backup artifact. The returned database lives under the caller-owned
/// protection staging root and has passed the same migration/snapshot gates as a
/// normal store open.
#[allow(dead_code)] // retained for the later explicitly authorized full restore coordinator
pub(crate) fn prepare_legacy_restore_candidate(
    source: &Path,
    staging_root: &Path,
) -> Result<PathBuf, WorkbenchError> {
    let metadata = fs::symlink_metadata(source).map_err(storage_error)?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(WorkbenchError::new(
            ErrorCode::BackupValidationFailed,
            "legacy restore source is not a regular file",
        ));
    }
    let root = staging_root.join(Uuid::new_v4().hyphenated().to_string());
    let database = root.join(DATABASE_RELATIVE_PATH);
    fs::create_dir_all(database.parent().ok_or_else(|| {
        WorkbenchError::new(
            ErrorCode::BackupValidationFailed,
            "legacy restore staging path is invalid",
        )
    })?)
    .map_err(storage_error)?;
    let mut input = File::open(source).map_err(storage_error)?;
    let mut output = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&database)
        .map_err(storage_error)?;
    std::io::copy(&mut input, &mut output).map_err(storage_error)?;
    output.sync_all().map_err(storage_error)?;
    drop(output);

    let mut counters = IoCounters::default();
    let store = open_store_at(&root, MigrationInjection::None, &mut counters)?;
    let metadata = store.metadata()?;
    if metadata.user_version != SCHEMA_VERSION {
        return Err(WorkbenchError::new(
            ErrorCode::RestoreVersionUnsupported,
            "legacy restore candidate did not reach the current schema",
        ));
    }
    drop(store);
    Ok(database)
}

pub struct StoreWorker {
    sender: SyncSender<WorkerRequest>,
    join_handle: Option<JoinHandle<()>>,
}

impl StoreWorker {
    fn spawn(root: PathBuf) -> Result<Self, WorkbenchError> {
        verify_sqlite_runtime()?;
        let (sender, receiver) = mpsc::sync_channel(WORKER_CAPACITY);
        let (ready_sender, ready_receiver) = mpsc::sync_channel(1);
        let join_handle = thread::Builder::new()
            .name("workbench-sqlite-worker".to_owned())
            .spawn(move || worker_main(root, receiver, ready_sender))
            .map_err(|error| {
                WorkbenchError::new(
                    ErrorCode::WorkerUnavailable,
                    format!("database worker could not start: {error}"),
                )
            })?;

        match ready_receiver.recv() {
            Ok(Ok(())) => Ok(Self {
                sender,
                join_handle: Some(join_handle),
            }),
            Ok(Err(error)) => {
                let _ = join_handle.join();
                Err(error)
            }
            Err(error) => {
                let _ = join_handle.join();
                Err(WorkbenchError::new(
                    ErrorCode::WorkerUnavailable,
                    format!("database worker readiness channel closed: {error}"),
                ))
            }
        }
    }

    pub fn metadata(&self) -> Result<StoreMetadata, WorkbenchError> {
        let (reply_sender, reply_receiver) = mpsc::sync_channel(1);
        self.sender
            .send(WorkerRequest::Metadata(reply_sender))
            .map_err(|_| {
                WorkbenchError::new(ErrorCode::WorkerUnavailable, "database worker stopped")
            })?;
        reply_receiver.recv().map_err(|_| {
            WorkbenchError::new(
                ErrorCode::WorkerUnavailable,
                "database worker dropped reply",
            )
        })?
    }
}

impl Drop for StoreWorker {
    fn drop(&mut self) {
        let _ = self.sender.send(WorkerRequest::Shutdown);
        if let Some(join_handle) = self.join_handle.take() {
            let _ = join_handle.join();
        }
    }
}

enum WorkerRequest {
    Metadata(SyncSender<Result<StoreMetadata, WorkbenchError>>),
    Shutdown,
}

fn worker_main(
    root: PathBuf,
    receiver: Receiver<WorkerRequest>,
    ready: SyncSender<Result<(), WorkbenchError>>,
) {
    let mut counters = IoCounters::default();
    let store = open_store_at(&root, MigrationInjection::None, &mut counters);
    let Ok(store) = store else {
        let _ = ready.send(store.map(|_| ())); // forwards the stable open error
        return;
    };
    if ready.send(Ok(())).is_err() {
        return;
    }

    while let Ok(request) = receiver.recv() {
        match request {
            WorkerRequest::Metadata(reply) => {
                let _ = reply.send(store.metadata());
            }
            WorkerRequest::Shutdown => break,
        }
    }
}

pub(crate) struct Store {
    pub(crate) connection: Connection,
    pub(crate) root: PathBuf,
}

impl Store {
    pub(crate) fn metadata(&self) -> Result<StoreMetadata, WorkbenchError> {
        read_metadata(&self.connection)
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct IoCounters {
    sqlite_opens: u64,
    sqlite_reads: u64,
    sqlite_writes: u64,
    transactions: u64,
    receipt_writes: u64,
    business_writes: u64,
    v6_sql_writes: u64,
    v7_sql_writes: u64,
    v8_sql_writes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MigrationInjection {
    None,
    BeforeBegin,
    AfterBegin,
    AfterStatement(usize),
    BeforeMigrationRow,
    BeforeUserVersion,
    BeforeCommit,
    Migration2AfterStatement(usize),
    Migration3AfterStatement(usize),
    Migration4AfterStatement(usize),
    Migration5AfterStatement(usize),
    SnapshotBeforeBackup,
    SnapshotAfterBackup,
    SnapshotAfterVerification,
    Migration6AfterStatement(usize),
    Migration7AfterStatement(usize),
    Migration8AfterStatement(usize),
}

fn open_store_at(
    root: &Path,
    injection: MigrationInjection,
    counters: &mut IoCounters,
) -> Result<Store, WorkbenchError> {
    verify_sqlite_runtime()?;
    let database_path = root.join(DATABASE_RELATIVE_PATH);
    if database_path.exists() {
        inspect_existing_store(&database_path, counters)?;
        let mut connection = open_read_write(&database_path, counters)?;
        migrate_if_needed(&mut connection, root, true, injection, counters)?;
        configure_connection(&connection)?;
        verify_store(&connection)?;
        return Ok(Store {
            connection,
            root: root.to_path_buf(),
        });
    }

    let data_directory = database_path.parent().ok_or_else(|| {
        WorkbenchError::new(ErrorCode::UnsafeStoreRoot, "database path has no parent")
    })?;
    fs::create_dir_all(data_directory).map_err(storage_error)?;
    let temporary_path = data_directory.join(format!(".workbench-init-{}.sqlite3", Uuid::new_v4()));
    let creation_result = (|| {
        let mut connection = open_create(&temporary_path, counters)?;
        migrate_if_needed(&mut connection, root, false, injection, counters)?;
        verify_store(&connection)?;
        drop(connection);
        fs::rename(&temporary_path, &database_path).map_err(storage_error)?;
        let connection = open_read_write(&database_path, counters)?;
        configure_connection(&connection)?;
        verify_store(&connection)?;
        Ok(Store {
            connection,
            root: root.to_path_buf(),
        })
    })();
    if creation_result.is_err() && temporary_path.exists() {
        let _ = fs::remove_file(&temporary_path);
    }
    creation_result
}

fn verify_sqlite_runtime() -> Result<(), WorkbenchError> {
    let actual = rusqlite::version_number();
    if actual < MINIMUM_SQLITE_VERSION_NUMBER {
        return Err(WorkbenchError::new(
            ErrorCode::UnsupportedSqliteRuntime,
            format!(
                "bundled SQLite {} ({actual}) is below required 3.51.3",
                rusqlite::version()
            ),
        ));
    }
    Ok(())
}

fn inspect_existing_store(path: &Path, counters: &mut IoCounters) -> Result<(), WorkbenchError> {
    let mut file = File::open(path).map_err(storage_error)?;
    let length = file.metadata().map_err(storage_error)?.len();
    let mut header = [0_u8; 16];
    let read = file.read(&mut header).map_err(storage_error)?;
    if read < header.len() || &header != b"SQLite format 3\0" {
        return if read > 0 && header[..read].starts_with(b"SQLite format 3") {
            Err(WorkbenchError::new(
                ErrorCode::CorruptStore,
                "truncated SQLite header",
            ))
        } else {
            Err(WorkbenchError::new(
                ErrorCode::UnknownStoreFormat,
                "file is not a SQLite database",
            ))
        };
    }
    if length < 100 {
        return Err(WorkbenchError::new(
            ErrorCode::CorruptStore,
            "truncated SQLite file",
        ));
    }

    counters.sqlite_opens += 1;
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|error| WorkbenchError::new(ErrorCode::CorruptStore, error.to_string()))?;
    counters.sqlite_reads += 1;
    let application_id = pragma_i64(&connection, "application_id")
        .map_err(|error| WorkbenchError::new(ErrorCode::CorruptStore, error.to_string()))?;
    let user_version = pragma_i64(&connection, "user_version")
        .map_err(|error| WorkbenchError::new(ErrorCode::CorruptStore, error.to_string()))?;

    if application_id != 0 && application_id != APPLICATION_ID {
        return Err(WorkbenchError::new(
            ErrorCode::ForeignApplicationId,
            "database belongs to another application",
        ));
    }
    if user_version > SCHEMA_VERSION {
        return Err(WorkbenchError::new(
            ErrorCode::IncompatibleSchemaVersion,
            format!("database schema {user_version} is newer than supported {SCHEMA_VERSION}"),
        ));
    }
    if application_id == 0 {
        let object_count: i64 = connection
            .query_row(
                "SELECT count(*) FROM sqlite_schema WHERE name NOT LIKE 'sqlite_%'",
                [],
                |row| row.get(0),
            )
            .map_err(|error| WorkbenchError::new(ErrorCode::CorruptStore, error.to_string()))?;
        if user_version != 0 || object_count != 0 {
            return Err(WorkbenchError::new(
                ErrorCode::ForeignApplicationId,
                "unidentified non-empty SQLite database",
            ));
        }
    }
    Ok(())
}

fn open_create(path: &Path, counters: &mut IoCounters) -> Result<Connection, WorkbenchError> {
    counters.sqlite_opens += 1;
    counters.sqlite_writes += 1;
    Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(storage_error)
}

fn open_read_write(path: &Path, counters: &mut IoCounters) -> Result<Connection, WorkbenchError> {
    counters.sqlite_opens += 1;
    Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(storage_error)
}

fn configure_connection(connection: &Connection) -> Result<(), WorkbenchError> {
    connection
        .pragma_update(None, "foreign_keys", "ON")
        .map_err(storage_error)?;
    connection
        .busy_timeout(Duration::from_millis(5_000))
        .map_err(storage_error)?;
    connection
        .pragma_update(None, "trusted_schema", "OFF")
        .map_err(storage_error)?;
    connection
        .pragma_update(None, "synchronous", "FULL")
        .map_err(storage_error)?;
    connection
        .pragma_update(None, "journal_mode", "WAL")
        .map_err(storage_error)?;

    let foreign_keys = pragma_i64(connection, "foreign_keys").map_err(storage_error)?;
    let synchronous = pragma_i64(connection, "synchronous").map_err(storage_error)?;
    let trusted_schema = pragma_i64(connection, "trusted_schema").map_err(storage_error)?;
    let busy_timeout = pragma_i64(connection, "busy_timeout").map_err(storage_error)?;
    let journal_mode: String = connection
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .map_err(storage_error)?;
    if foreign_keys != 1
        || synchronous != 2
        || trusted_schema != 0
        || busy_timeout != 5_000
        || journal_mode.to_ascii_lowercase() != "wal"
    {
        return Err(WorkbenchError::new(
            ErrorCode::StorageUnavailable,
            "SQLite connection settings did not read back as required",
        ));
    }
    Ok(())
}

fn migrate_if_needed(
    connection: &mut Connection,
    root: &Path,
    existing_store: bool,
    injection: MigrationInjection,
    counters: &mut IoCounters,
) -> Result<(), WorkbenchError> {
    let mut current_version = pragma_i64(connection, "user_version").map_err(storage_error)?;
    if current_version > SCHEMA_VERSION {
        return Err(WorkbenchError::new(
            ErrorCode::IncompatibleSchemaVersion,
            format!("unsupported schema version {current_version}"),
        ));
    }
    if current_version == 0 {
        migrate_v1(connection, injection, counters)?;
        current_version = 1;
    } else {
        verify_migration_checksum(connection, 1)?;
    }
    if current_version == 1 {
        migrate_v2(connection, injection, counters)?;
        current_version = 2;
    } else if current_version >= 2 {
        verify_migration_checksum(connection, 2)?;
    }
    if current_version == 2 {
        migrate_v3(connection, injection, counters)?;
        current_version = 3;
    } else if current_version >= 3 {
        verify_migration_checksum(connection, 3)?;
    }
    if current_version == 3 {
        migrate_v4(connection, injection, counters)?;
        current_version = 4;
    }
    if current_version == 4 {
        migrate_v5(connection, injection, counters)?;
        current_version = 5;
    } else if current_version >= 5 {
        verify_migration_checksum(connection, 5)?;
    }
    if current_version == 5 {
        let snapshot = if existing_store {
            Some(create_verified_migration_snapshot(
                connection, root, injection, counters,
            )?)
        } else {
            None
        };
        migrate_v6(connection, snapshot.as_ref(), injection, counters)?;
        current_version = 6;
    }
    if current_version == 6 {
        let snapshot = if existing_store {
            Some(create_verified_migration_snapshot_v7(
                connection, root, injection, counters,
            )?)
        } else {
            None
        };
        migrate_v7(connection, snapshot.as_ref(), injection, counters)?;
        current_version = 7;
    }
    if current_version == 7 {
        let snapshot = if existing_store {
            Some(create_verified_migration_snapshot_v8(
                connection, root, injection, counters,
            )?)
        } else {
            None
        };
        migrate_v8(connection, snapshot.as_ref(), injection, counters)?;
    }
    verify_migration_checksum(connection, 1)?;
    verify_migration_checksum(connection, 2)?;
    verify_migration_checksum(connection, 3)?;
    verify_migration_checksum(connection, 4)?;
    verify_migration_checksum(connection, 5)?;
    verify_migration_checksum(connection, 6)?;
    verify_migration_checksum(connection, 7)?;
    verify_migration_checksum(connection, 8)
}

fn migrate_v1(
    connection: &mut Connection,
    injection: MigrationInjection,
    counters: &mut IoCounters,
) -> Result<(), WorkbenchError> {
    inject(injection, MigrationInjection::BeforeBegin)?;
    counters.transactions += 1;
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(storage_error)?;
    inject(injection, MigrationInjection::AfterBegin)?;
    let timestamp = utc_timestamp()?;
    let generation = Uuid::new_v4().hyphenated().to_string();
    for (index, statement) in MIGRATION_STATEMENTS.iter().enumerate() {
        transaction
            .execute_batch(statement)
            .map_err(migration_error)?;
        inject(injection, MigrationInjection::AfterStatement(index))?;
    }
    transaction.execute(
        "INSERT INTO store_metadata (id, store_generation, commit_seq, created_at, updated_at) VALUES (1, ?1, 0, ?2, ?2)",
        (&generation, &timestamp),
    ).map_err(migration_error)?;
    inject(injection, MigrationInjection::AfterStatement(3))?;
    transaction.execute(
        "INSERT INTO collection_revisions (collection_key, version, updated_at) VALUES ('projects', 1, ?1), ('areas', 1, ?1), ('task_types', 1, ?1)",
        [&timestamp],
    ).map_err(migration_error)?;
    inject(injection, MigrationInjection::AfterStatement(4))?;
    inject(injection, MigrationInjection::BeforeMigrationRow)?;
    transaction.execute(
        "INSERT INTO schema_migrations (version, name, checksum, applied_at) VALUES (1, ?1, ?2, ?3)",
        (MIGRATION_NAME, migration_checksum(), &timestamp),
    ).map_err(migration_error)?;
    transaction
        .pragma_update(None, "application_id", APPLICATION_ID)
        .map_err(migration_error)?;
    inject(injection, MigrationInjection::BeforeUserVersion)?;
    transaction
        .pragma_update(None, "user_version", 1)
        .map_err(migration_error)?;
    inject(injection, MigrationInjection::BeforeCommit)?;
    transaction.commit().map_err(migration_error)?;
    counters.sqlite_writes += 1;
    Ok(())
}

fn migrate_v2(
    connection: &mut Connection,
    injection: MigrationInjection,
    counters: &mut IoCounters,
) -> Result<(), WorkbenchError> {
    counters.transactions += 1;
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(storage_error)?;
    let timestamp = utc_timestamp()?;
    for (index, statement) in MIGRATION_2_STATEMENTS.iter().enumerate() {
        transaction
            .execute_batch(statement)
            .map_err(migration_error)?;
        inject(
            injection,
            MigrationInjection::Migration2AfterStatement(index),
        )?;
    }
    for (id, name, order) in [
        ("10000000-0000-4000-8000-000000000001", "工作", 0_i64),
        ("10000000-0000-4000-8000-000000000002", "生活", 1_i64),
    ] {
        transaction.execute(
            "INSERT INTO areas (id,name,normalized_name,sort_order,version,created_at,updated_at) VALUES (?1,?2,?2,?3,1,?4,?4)",
            (id, name, order, &timestamp),
        ).map_err(migration_error)?;
    }
    for (id, name, order) in [
        ("20000000-0000-4000-8000-000000000001", "AI 学习", 0_i64),
        ("20000000-0000-4000-8000-000000000002", "内容创作", 1_i64),
        ("20000000-0000-4000-8000-000000000003", "工具研究", 2_i64),
        ("20000000-0000-4000-8000-000000000004", "产品开发", 3_i64),
        ("20000000-0000-4000-8000-000000000005", "沟通协作", 4_i64),
        ("20000000-0000-4000-8000-000000000006", "日常事务", 5_i64),
    ] {
        transaction.execute(
            "INSERT INTO task_types (id,name,normalized_name,sort_order,version,created_at,updated_at) VALUES (?1,?2,?2,?3,1,?4,?4)",
            (id, name, order, &timestamp),
        ).map_err(migration_error)?;
    }
    transaction
        .execute(
            "INSERT INTO schema_migrations (version,name,checksum,applied_at) VALUES (2,?1,?2,?3)",
            (MIGRATION_2_NAME, migration_2_checksum(), &timestamp),
        )
        .map_err(migration_error)?;
    transaction
        .pragma_update(None, "user_version", 2)
        .map_err(migration_error)?;
    transaction.commit().map_err(migration_error)?;
    counters.sqlite_writes += 1;
    Ok(())
}

fn migrate_v3(
    connection: &mut Connection,
    injection: MigrationInjection,
    counters: &mut IoCounters,
) -> Result<(), WorkbenchError> {
    counters.transactions += 1;
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(storage_error)?;
    let timestamp = utc_timestamp()?;
    for (index, statement) in MIGRATION_3_STATEMENTS.iter().enumerate() {
        transaction
            .execute_batch(statement)
            .map_err(migration_error)?;
        inject(
            injection,
            MigrationInjection::Migration3AfterStatement(index),
        )?;
    }
    transaction
        .execute(
            "INSERT INTO schema_migrations (version,name,checksum,applied_at) VALUES (3,?1,?2,?3)",
            (MIGRATION_3_NAME, migration_3_checksum(), &timestamp),
        )
        .map_err(migration_error)?;
    transaction
        .pragma_update(None, "user_version", 3)
        .map_err(migration_error)?;
    transaction.commit().map_err(migration_error)?;
    counters.sqlite_writes += 1;
    Ok(())
}

fn migrate_v4(
    connection: &mut Connection,
    injection: MigrationInjection,
    counters: &mut IoCounters,
) -> Result<(), WorkbenchError> {
    counters.transactions += 1;
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(storage_error)?;
    let timestamp = utc_timestamp()?;
    for (index, statement) in MIGRATION_4_STATEMENTS.iter().enumerate() {
        transaction
            .execute_batch(statement)
            .map_err(migration_error)?;
        inject(
            injection,
            MigrationInjection::Migration4AfterStatement(index),
        )?;
    }
    transaction
        .execute(
            "INSERT INTO schema_migrations (version,name,checksum,applied_at) VALUES (4,?1,?2,?3)",
            (MIGRATION_4_NAME, migration_4_checksum(), &timestamp),
        )
        .map_err(migration_error)?;
    transaction
        .pragma_update(None, "user_version", 4)
        .map_err(migration_error)?;
    transaction.commit().map_err(migration_error)?;
    counters.sqlite_writes += 1;
    Ok(())
}

fn migrate_v5(
    connection: &mut Connection,
    injection: MigrationInjection,
    counters: &mut IoCounters,
) -> Result<(), WorkbenchError> {
    counters.transactions += 1;
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(storage_error)?;
    let timestamp = utc_timestamp()?;
    for (index, statement) in MIGRATION_5_STATEMENTS.iter().enumerate() {
        transaction
            .execute_batch(statement)
            .map_err(migration_error)?;
        inject(
            injection,
            MigrationInjection::Migration5AfterStatement(index),
        )?;
    }
    transaction.execute("INSERT INTO collection_revisions(collection_key,version,updated_at) VALUES('ideas',1,?1)", [&timestamp]).map_err(migration_error)?;
    inject(
        injection,
        MigrationInjection::Migration5AfterStatement(MIGRATION_5_STATEMENTS.len()),
    )?;
    transaction.execute("INSERT INTO capture_settings(id,shortcut_enabled,shortcut_accelerator,version,created_at,updated_at) VALUES(1,0,NULL,1,?1,?1)", [&timestamp]).map_err(migration_error)?;
    inject(
        injection,
        MigrationInjection::Migration5AfterStatement(MIGRATION_5_STATEMENTS.len() + 1),
    )?;
    inject(injection, MigrationInjection::BeforeMigrationRow)?;
    transaction
        .execute(
            "INSERT INTO schema_migrations(version,name,checksum,applied_at) VALUES(5,?1,?2,?3)",
            (MIGRATION_5_NAME, migration_5_checksum(), &timestamp),
        )
        .map_err(migration_error)?;
    inject(injection, MigrationInjection::BeforeUserVersion)?;
    transaction
        .pragma_update(None, "user_version", 5)
        .map_err(migration_error)?;
    let violations: i64 = transaction
        .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| {
            r.get(0)
        })
        .map_err(migration_error)?;
    if violations != 0 {
        return Err(WorkbenchError::new(
            ErrorCode::MigrationFailed,
            "v5 foreign-key verification failed",
        ));
    }
    inject(injection, MigrationInjection::BeforeCommit)?;
    transaction.commit().map_err(migration_error)?;
    counters.sqlite_writes += 1;
    Ok(())
}

fn migrate_v6(
    connection: &mut Connection,
    snapshot: Option<&VerifiedMigrationSnapshot>,
    injection: MigrationInjection,
    counters: &mut IoCounters,
) -> Result<(), WorkbenchError> {
    let before = v5_source_manifest(connection)?;
    if let Some(snapshot) = snapshot {
        verify_published_snapshot(snapshot)?;
        if snapshot.manifest.source_store_generation != before.store_generation
            || snapshot.manifest.source_commit_seq != before.commit_seq
            || snapshot.manifest.source_digest != before.source_digest
        {
            return Err(snapshot_error(
                "verified migration snapshot is stale for the live v5 source",
            ));
        }
    } else if before.counts.get("tasks").copied().unwrap_or_default() != 0 {
        return Err(snapshot_error(
            "an existing v5 store requires a verified migration snapshot",
        ));
    }

    let invalid_due_on = invalid_v5_dates(connection)?;
    if !invalid_due_on.is_empty() {
        return Err(WorkbenchError::new(
            ErrorCode::MigrationFailed,
            format!(
                "migration_failed_invalid_due_on: {} synthetic row(s) are invalid",
                invalid_due_on.len()
            ),
        ));
    }
    let non_time_digest = task_non_time_digest(connection)?;
    counters.transactions += 1;
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(migration_error)?;
    let locked = v5_source_manifest(&transaction)?;
    if locked.store_generation != before.store_generation
        || locked.commit_seq != before.commit_seq
        || locked.source_digest != before.source_digest
    {
        return Err(snapshot_error(
            "live v5 source changed after migration snapshot verification",
        ));
    }

    for (index, statement) in MIGRATION_6_STATEMENTS.iter().enumerate() {
        transaction
            .execute_batch(statement)
            .map_err(migration_error)?;
        counters.v6_sql_writes += 1;
        inject(
            injection,
            MigrationInjection::Migration6AfterStatement(index),
        )?;
        if index == 2 {
            let mismatch: i64 = transaction
                .query_row(
                    "SELECT count(*) FROM tasks WHERE (due_on IS NULL AND (time_plan_kind<>'unscheduled' OR time_plan_date IS NOT NULL)) OR (due_on IS NOT NULL AND (time_plan_kind<>'dated' OR time_plan_date IS NOT due_on))",
                    [],
                    |row| row.get(0),
                )
                .map_err(migration_error)?;
            let inferred: i64 = transaction
                .query_row(
                    "SELECT count(*) FROM tasks WHERE time_plan_kind IN ('short_term','long_term')",
                    [],
                    |row| row.get(0),
                )
                .map_err(migration_error)?;
            if mismatch != 0 || inferred != 0 {
                return Err(WorkbenchError::new(
                    ErrorCode::MigrationFailed,
                    "v6 due_on mapping oracle failed",
                ));
            }
        }
    }

    if column_exists(&transaction, "tasks", "due_on")?
        || !column_exists(&transaction, "tasks", "time_plan_kind")?
        || !column_exists(&transaction, "tasks", "time_plan_date")?
        || task_non_time_digest(&transaction)? != non_time_digest
    {
        return Err(WorkbenchError::new(
            ErrorCode::MigrationFailed,
            "v6 task identity/non-time-field oracle failed",
        ));
    }
    let after_counts = snapshot_counts(&transaction)?;
    if after_counts != before.counts {
        return Err(WorkbenchError::new(
            ErrorCode::MigrationFailed,
            "v6 object/relation/draft/receipt counts changed",
        ));
    }
    let metadata = read_metadata(&transaction)?;
    if metadata.store_generation != before.store_generation
        || metadata.commit_seq != before.commit_seq
    {
        return Err(WorkbenchError::new(
            ErrorCode::MigrationFailed,
            "v6 migration changed store metadata",
        ));
    }
    inject(injection, MigrationInjection::BeforeMigrationRow)?;
    let timestamp = utc_timestamp()?;
    transaction
        .execute(
            "INSERT INTO schema_migrations(version,name,checksum,applied_at) VALUES(6,?1,?2,?3)",
            (MIGRATION_6_NAME, migration_6_checksum(), timestamp),
        )
        .map_err(migration_error)?;
    inject(injection, MigrationInjection::BeforeUserVersion)?;
    transaction
        .pragma_update(None, "user_version", 6)
        .map_err(migration_error)?;
    let violations: i64 = transaction
        .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| {
            row.get(0)
        })
        .map_err(migration_error)?;
    if violations != 0 {
        return Err(WorkbenchError::new(
            ErrorCode::MigrationFailed,
            "v6 foreign-key verification failed",
        ));
    }
    inject(injection, MigrationInjection::BeforeCommit)?;
    transaction.commit().map_err(migration_error)?;
    counters.sqlite_writes += 1;
    Ok(())
}

fn migrate_v7(
    connection: &mut Connection,
    snapshot: Option<&VerifiedMigrationSnapshot>,
    injection: MigrationInjection,
    counters: &mut IoCounters,
) -> Result<(), WorkbenchError> {
    let before = read_metadata(connection)?;
    let counts = snapshot_counts(connection)?;
    let business_digest = v6_business_digest(connection)?;
    if let Some(snapshot) = snapshot {
        verify_published_snapshot(snapshot)?;
        if snapshot.manifest.source_user_version != 6
            || snapshot.manifest.source_store_generation != before.store_generation
            || snapshot.manifest.source_commit_seq != before.commit_seq
            || snapshot.manifest.source_digest != business_digest
            || snapshot.manifest.counts != counts
        {
            return Err(snapshot_error("verified v7 migration snapshot is stale"));
        }
    }
    counters.transactions += 1;
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(migration_error)?;
    for (index, statement) in MIGRATION_7_STATEMENTS.iter().enumerate() {
        transaction
            .execute_batch(statement)
            .map_err(migration_error)?;
        counters.v7_sql_writes += 1;
        inject(
            injection,
            MigrationInjection::Migration7AfterStatement(index),
        )?;
    }
    if snapshot_counts(&transaction)? != counts
        || v6_business_digest(&transaction)? != business_digest
    {
        return Err(WorkbenchError::new(
            ErrorCode::MigrationFailed,
            "v7 migration changed business content",
        ));
    }
    let timestamp = utc_timestamp()?;
    inject(injection, MigrationInjection::BeforeMigrationRow)?;
    transaction
        .execute(
            "INSERT INTO schema_migrations(version,name,checksum,applied_at) VALUES(7,?1,?2,?3)",
            (MIGRATION_7_NAME, migration_7_checksum(), timestamp),
        )
        .map_err(migration_error)?;
    inject(injection, MigrationInjection::BeforeUserVersion)?;
    transaction
        .pragma_update(None, "user_version", 7)
        .map_err(migration_error)?;
    let after = read_metadata(&transaction)?;
    if after.store_generation != before.store_generation || after.commit_seq != before.commit_seq {
        return Err(WorkbenchError::new(
            ErrorCode::MigrationFailed,
            "v7 migration changed store metadata",
        ));
    }
    let integrity: String = transaction
        .query_row("PRAGMA integrity_check", [], |row| row.get(0))
        .map_err(migration_error)?;
    let foreign_keys: i64 = transaction
        .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| {
            row.get(0)
        })
        .map_err(migration_error)?;
    if integrity != "ok" || foreign_keys != 0 {
        return Err(WorkbenchError::new(
            ErrorCode::MigrationFailed,
            "v7 integrity verification failed",
        ));
    }
    inject(injection, MigrationInjection::BeforeCommit)?;
    transaction.commit().map_err(migration_error)?;
    counters.sqlite_writes += 1;
    Ok(())
}

fn migrate_v8(
    connection: &mut Connection,
    snapshot: Option<&VerifiedMigrationSnapshot>,
    injection: MigrationInjection,
    counters: &mut IoCounters,
) -> Result<(), WorkbenchError> {
    let before = read_metadata(connection)?;
    let counts = snapshot_counts(connection)?;
    let business_digest = v7_business_digest(connection)?;
    if let Some(snapshot) = snapshot {
        verify_published_snapshot(snapshot)?;
        if snapshot.manifest.source_user_version != 7
            || snapshot.manifest.source_store_generation != before.store_generation
            || snapshot.manifest.source_commit_seq != before.commit_seq
            || snapshot.manifest.source_digest != business_digest
            || snapshot.manifest.counts != counts
        {
            return Err(snapshot_error("verified v8 migration snapshot is stale"));
        }
    }
    counters.transactions += 1;
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(migration_error)?;
    for (index, statement) in MIGRATION_8_STATEMENTS.iter().enumerate() {
        transaction
            .execute_batch(statement)
            .map_err(migration_error)?;
        counters.v8_sql_writes += 1;
        inject(
            injection,
            MigrationInjection::Migration8AfterStatement(index),
        )?;
    }
    let attachment_count: i64 = transaction
        .query_row("SELECT count(*) FROM idea_attachments", [], |row| {
            row.get(0)
        })
        .map_err(migration_error)?;
    if attachment_count != 0
        || snapshot_counts(&transaction)? != counts
        || v7_business_digest(&transaction)? != business_digest
    {
        return Err(WorkbenchError::new(
            ErrorCode::MigrationFailed,
            "v8 migration changed existing business content",
        ));
    }
    let timestamp = utc_timestamp()?;
    inject(injection, MigrationInjection::BeforeMigrationRow)?;
    transaction
        .execute(
            "INSERT INTO schema_migrations(version,name,checksum,applied_at) VALUES(8,?1,?2,?3)",
            (MIGRATION_8_NAME, migration_8_checksum(), timestamp),
        )
        .map_err(migration_error)?;
    inject(injection, MigrationInjection::BeforeUserVersion)?;
    transaction
        .pragma_update(None, "user_version", 8)
        .map_err(migration_error)?;
    let after = read_metadata(&transaction)?;
    if after.store_generation != before.store_generation || after.commit_seq != before.commit_seq {
        return Err(WorkbenchError::new(
            ErrorCode::MigrationFailed,
            "v8 migration changed store metadata",
        ));
    }
    let integrity: String = transaction
        .query_row("PRAGMA integrity_check", [], |row| row.get(0))
        .map_err(migration_error)?;
    let foreign_keys: i64 = transaction
        .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| {
            row.get(0)
        })
        .map_err(migration_error)?;
    if integrity != "ok" || foreign_keys != 0 {
        return Err(WorkbenchError::new(
            ErrorCode::MigrationFailed,
            "v8 integrity verification failed",
        ));
    }
    inject(injection, MigrationInjection::BeforeCommit)?;
    transaction.commit().map_err(migration_error)?;
    counters.sqlite_writes += 1;
    Ok(())
}

fn v7_business_digest(connection: &Connection) -> Result<String, WorkbenchError> {
    let mut hasher = Sha256::new();
    for (sql, columns) in [
        ("SELECT id,name,normalized_name,sort_order,last_active_sort_order,version,created_at,updated_at,archived_at,retired_at,trashed_at,pre_trash_archived_at,pre_trash_sort_order FROM projects ORDER BY id", 13),
        ("SELECT id,title,status,priority,time_plan_kind,time_plan_date,next_action,project_id,area_id,task_type_id,is_current,version,created_at,updated_at,completed_at,archived_at,trashed_at FROM tasks ORDER BY id", 17),
        ("SELECT id,title,notes,status,pre_archive_status,version,created_at,updated_at,processed_at,archived_at,trashed_at FROM ideas ORDER BY id", 11),
        ("SELECT id,title,body,archived_at,trashed_at,version,created_at,updated_at FROM knowledge_cards ORDER BY id", 8),
    ] {
        hasher.update(query_digest(connection, sql, columns)?.as_bytes());
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn v6_business_digest(connection: &Connection) -> Result<String, WorkbenchError> {
    let mut hasher = Sha256::new();
    for (sql, columns) in [
        ("SELECT id,name,normalized_name,sort_order,last_active_sort_order,version,created_at,updated_at,archived_at,retired_at FROM projects ORDER BY id", 10),
        ("SELECT id,title,status,priority,time_plan_kind,time_plan_date,next_action,project_id,area_id,task_type_id,is_current,version,created_at,updated_at,completed_at,archived_at,trashed_at FROM tasks ORDER BY id", 17),
        ("SELECT id,title,notes,status,pre_archive_status,version,created_at,updated_at,processed_at,archived_at,trashed_at FROM ideas ORDER BY id", 11),
        ("SELECT id,title,body,archived_at,version,created_at,updated_at FROM knowledge_cards ORDER BY id", 7),
    ] {
        hasher.update(query_digest(connection, sql, columns)?.as_bytes());
    }
    Ok(format!("{:x}", hasher.finalize()))
}

#[derive(Debug, Clone)]
struct V5SourceManifest {
    store_generation: String,
    commit_seq: i64,
    source_digest: String,
    task_due_digest: String,
    counts: BTreeMap<String, i64>,
}

fn v5_source_manifest(connection: &Connection) -> Result<V5SourceManifest, WorkbenchError> {
    let (store_generation, commit_seq): (String, i64) = connection
        .query_row(
            "SELECT store_generation,commit_seq FROM store_metadata WHERE id=1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(storage_error)?;
    let task_due_digest = query_digest(connection, "SELECT id,due_on FROM tasks ORDER BY id", 2)?;
    let task_digest = query_digest(
        connection,
        "SELECT id,title,status,priority,due_on,next_action,project_id,area_id,task_type_id,is_current,version,created_at,updated_at,completed_at,archived_at,trashed_at FROM tasks ORDER BY id",
        16,
    )?;
    let counts = snapshot_counts(connection)?;
    let canonical = serde_json::to_vec(&(
        &store_generation,
        commit_seq,
        &task_due_digest,
        &task_digest,
        &counts,
    ))
    .map_err(storage_error)?;
    Ok(V5SourceManifest {
        store_generation,
        commit_seq,
        source_digest: format!("{:x}", Sha256::digest(canonical)),
        task_due_digest,
        counts,
    })
}

fn task_non_time_digest(connection: &Connection) -> Result<String, WorkbenchError> {
    query_digest(
        connection,
        "SELECT id,title,status,priority,next_action,project_id,area_id,task_type_id,is_current,version,created_at,updated_at,completed_at,archived_at,trashed_at FROM tasks ORDER BY id",
        15,
    )
}

fn query_digest(
    connection: &Connection,
    sql: &str,
    columns: usize,
) -> Result<String, WorkbenchError> {
    let mut statement = connection.prepare(sql).map_err(storage_error)?;
    let mut rows = statement.query([]).map_err(storage_error)?;
    let mut hasher = Sha256::new();
    while let Some(row) = rows.next().map_err(storage_error)? {
        hasher.update(b"row\0");
        for index in 0..columns {
            use rusqlite::types::ValueRef;
            match row.get_ref(index).map_err(storage_error)? {
                ValueRef::Null => hasher.update(b"n\0"),
                ValueRef::Integer(value) => {
                    hasher.update(b"i");
                    hasher.update(value.to_be_bytes());
                }
                ValueRef::Real(value) => {
                    hasher.update(b"r");
                    hasher.update(value.to_bits().to_be_bytes());
                }
                ValueRef::Text(value) => {
                    hasher.update(b"t");
                    hasher.update((value.len() as u64).to_be_bytes());
                    hasher.update(value);
                }
                ValueRef::Blob(value) => {
                    hasher.update(b"b");
                    hasher.update((value.len() as u64).to_be_bytes());
                    hasher.update(value);
                }
            }
        }
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn snapshot_counts(connection: &Connection) -> Result<BTreeMap<String, i64>, WorkbenchError> {
    let mut counts = BTreeMap::new();
    for table in SNAPSHOT_COUNT_TABLES {
        let count = connection
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .map_err(storage_error)?;
        counts.insert((*table).to_owned(), count);
    }
    Ok(counts)
}

fn invalid_v5_dates(connection: &Connection) -> Result<Vec<String>, WorkbenchError> {
    let mut statement = connection
        .prepare("SELECT id,due_on FROM tasks WHERE due_on IS NOT NULL ORDER BY id")
        .map_err(storage_error)?;
    let rows = statement
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(storage_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(storage_error)?;
    Ok(rows
        .into_iter()
        .filter_map(|(id, due)| (!valid_calendar_date(&due)).then_some(id))
        .collect())
}

fn valid_calendar_date(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 10
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes
            .iter()
            .enumerate()
            .any(|(index, value)| index != 4 && index != 7 && !value.is_ascii_digit())
    {
        return false;
    }
    let year = value[0..4].parse::<u32>().unwrap_or_default();
    let month = value[5..7].parse::<u32>().unwrap_or_default();
    let day = value[8..10].parse::<u32>().unwrap_or_default();
    if year == 0 || !(1..=12).contains(&month) {
        return false;
    }
    let leap = year % 400 == 0 || (year % 4 == 0 && year % 100 != 0);
    let maximum = match month {
        2 if leap => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    };
    (1..=maximum).contains(&day)
}

fn create_verified_migration_snapshot(
    source: &Connection,
    root: &Path,
    injection: MigrationInjection,
    counters: &mut IoCounters,
) -> Result<VerifiedMigrationSnapshot, WorkbenchError> {
    inject_snapshot(injection, MigrationInjection::SnapshotBeforeBackup)?;
    for version in 1..=5 {
        verify_migration_checksum(source, version)?;
    }
    if pragma_i64(source, "application_id").map_err(storage_error)? != APPLICATION_ID
        || pragma_i64(source, "user_version").map_err(storage_error)? != 5
    {
        return Err(snapshot_error(
            "migration snapshot source is not a v5 workbench store",
        ));
    }
    let source_manifest = v5_source_manifest(source)?;
    let snapshot_id = Uuid::new_v4().hyphenated().to_string();
    let directory = root.join("migration-safety").join("0006");
    ensure_internal_snapshot_directory(root, &directory)?;
    let temporary_database = directory.join(format!(".{snapshot_id}.sqlite3.tmp"));
    let database_path = directory.join(format!("{snapshot_id}.sqlite3"));
    let temporary_manifest = directory.join(format!(".{snapshot_id}.manifest.json.tmp"));
    let manifest_path = directory.join(format!("{snapshot_id}.manifest.json"));
    for path in [
        &temporary_database,
        &database_path,
        &temporary_manifest,
        &manifest_path,
    ] {
        if path.exists() {
            return Err(snapshot_error("migration snapshot identity already exists"));
        }
    }

    {
        let mut destination = Connection::open_with_flags(
            &temporary_database,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(snapshot_storage_error)?;
        let backup = rusqlite::backup::Backup::new(source, &mut destination)
            .map_err(snapshot_storage_error)?;
        backup
            .run_to_completion(64, Duration::from_millis(1), None)
            .map_err(snapshot_storage_error)?;
        drop(backup);
        destination
            .pragma_update(None, "journal_mode", "DELETE")
            .map_err(snapshot_storage_error)?;
    }
    File::open(&temporary_database)
        .and_then(|file| file.sync_all())
        .map_err(snapshot_storage_error)?;
    inject_snapshot(injection, MigrationInjection::SnapshotAfterBackup)?;
    let database_length = fs::metadata(&temporary_database)
        .map_err(snapshot_storage_error)?
        .len();
    let database_sha256 = file_sha256(&temporary_database)?;
    let mut checksums = BTreeMap::new();
    for version in 1..=5 {
        let checksum: String = source
            .query_row(
                "SELECT checksum FROM schema_migrations WHERE version=?1",
                [version],
                |row| row.get(0),
            )
            .map_err(snapshot_storage_error)?;
        checksums.insert(version.to_string(), checksum);
    }
    let manifest = MigrationSafetyManifestV1 {
        snapshot_id,
        purpose: "migration_safety".to_owned(),
        source_application_id: APPLICATION_ID,
        source_user_version: 5,
        source_store_generation: source_manifest.store_generation,
        source_commit_seq: source_manifest.commit_seq,
        source_digest: source_manifest.source_digest,
        task_due_digest: source_manifest.task_due_digest,
        counts: source_manifest.counts,
        migration_checksums: checksums,
        target_migration: MIGRATION_6_NAME.to_owned(),
        target_checksum: migration_6_checksum(),
        database_length,
        database_sha256,
        created_at: utc_timestamp()?,
        application_version: env!("CARGO_PKG_VERSION").to_owned(),
        state: "verified".to_owned(),
    };
    verify_snapshot_database(&temporary_database, &manifest)?;
    inject_snapshot(injection, MigrationInjection::SnapshotAfterVerification)?;

    let encoded = serde_json::to_vec_pretty(&manifest).map_err(snapshot_storage_error)?;
    let mut file = File::create(&temporary_manifest).map_err(snapshot_storage_error)?;
    file.write_all(&encoded).map_err(snapshot_storage_error)?;
    file.sync_all().map_err(snapshot_storage_error)?;
    drop(file);
    fs::rename(&temporary_database, &database_path).map_err(snapshot_storage_error)?;
    fs::rename(&temporary_manifest, &manifest_path).map_err(snapshot_storage_error)?;
    File::open(&directory)
        .and_then(|file| file.sync_all())
        .map_err(snapshot_storage_error)?;
    counters.sqlite_writes += 1;
    let snapshot = VerifiedMigrationSnapshot {
        manifest,
        database_path,
        manifest_path,
    };
    verify_published_snapshot(&snapshot)?;
    Ok(snapshot)
}

fn create_verified_migration_snapshot_v7(
    source: &Connection,
    root: &Path,
    injection: MigrationInjection,
    counters: &mut IoCounters,
) -> Result<VerifiedMigrationSnapshot, WorkbenchError> {
    inject_snapshot(injection, MigrationInjection::SnapshotBeforeBackup)?;
    for version in 1..=6 {
        verify_migration_checksum(source, version)?;
    }
    if pragma_i64(source, "application_id").map_err(storage_error)? != APPLICATION_ID
        || pragma_i64(source, "user_version").map_err(storage_error)? != 6
    {
        return Err(snapshot_error(
            "migration snapshot source is not a v6 workbench store",
        ));
    }
    let metadata = read_metadata(source)?;
    let counts = snapshot_counts(source)?;
    let source_digest = v6_business_digest(source)?;
    let snapshot_id = Uuid::new_v4().hyphenated().to_string();
    let directory = root.join("migration-safety").join("0007");
    ensure_internal_snapshot_directory(root, &directory)?;
    let temporary_database = directory.join(format!(".{snapshot_id}.sqlite3.tmp"));
    let database_path = directory.join(format!("{snapshot_id}.sqlite3"));
    let temporary_manifest = directory.join(format!(".{snapshot_id}.manifest.json.tmp"));
    let manifest_path = directory.join(format!("{snapshot_id}.manifest.json"));
    for path in [
        &temporary_database,
        &database_path,
        &temporary_manifest,
        &manifest_path,
    ] {
        if path.exists() {
            return Err(snapshot_error("migration snapshot identity already exists"));
        }
    }
    {
        let mut destination = Connection::open_with_flags(
            &temporary_database,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(snapshot_storage_error)?;
        let backup = rusqlite::backup::Backup::new(source, &mut destination)
            .map_err(snapshot_storage_error)?;
        backup
            .run_to_completion(64, Duration::from_millis(1), None)
            .map_err(snapshot_storage_error)?;
        drop(backup);
        destination
            .pragma_update(None, "journal_mode", "DELETE")
            .map_err(snapshot_storage_error)?;
    }
    File::open(&temporary_database)
        .and_then(|file| file.sync_all())
        .map_err(snapshot_storage_error)?;
    inject_snapshot(injection, MigrationInjection::SnapshotAfterBackup)?;
    let database_length = fs::metadata(&temporary_database)
        .map_err(snapshot_storage_error)?
        .len();
    let database_sha256 = file_sha256(&temporary_database)?;
    let mut checksums = BTreeMap::new();
    for version in 1..=6 {
        let checksum: String = source
            .query_row(
                "SELECT checksum FROM schema_migrations WHERE version=?1",
                [version],
                |row| row.get(0),
            )
            .map_err(snapshot_storage_error)?;
        checksums.insert(version.to_string(), checksum);
    }
    let manifest = MigrationSafetyManifestV1 {
        snapshot_id,
        purpose: "migration_safety".to_owned(),
        source_application_id: APPLICATION_ID,
        source_user_version: 6,
        source_store_generation: metadata.store_generation,
        source_commit_seq: metadata.commit_seq,
        source_digest: source_digest.clone(),
        task_due_digest: source_digest,
        counts,
        migration_checksums: checksums,
        target_migration: MIGRATION_7_NAME.to_owned(),
        target_checksum: migration_7_checksum(),
        database_length,
        database_sha256,
        created_at: utc_timestamp()?,
        application_version: env!("CARGO_PKG_VERSION").to_owned(),
        state: "verified".to_owned(),
    };
    verify_snapshot_database(&temporary_database, &manifest)?;
    inject_snapshot(injection, MigrationInjection::SnapshotAfterVerification)?;
    let encoded = serde_json::to_vec_pretty(&manifest).map_err(snapshot_storage_error)?;
    let mut file = File::create(&temporary_manifest).map_err(snapshot_storage_error)?;
    file.write_all(&encoded).map_err(snapshot_storage_error)?;
    file.sync_all().map_err(snapshot_storage_error)?;
    drop(file);
    fs::rename(&temporary_database, &database_path).map_err(snapshot_storage_error)?;
    fs::rename(&temporary_manifest, &manifest_path).map_err(snapshot_storage_error)?;
    File::open(&directory)
        .and_then(|file| file.sync_all())
        .map_err(snapshot_storage_error)?;
    counters.sqlite_writes += 1;
    let snapshot = VerifiedMigrationSnapshot {
        manifest,
        database_path,
        manifest_path,
    };
    verify_published_snapshot(&snapshot)?;
    Ok(snapshot)
}

fn create_verified_migration_snapshot_v8(
    source: &Connection,
    root: &Path,
    injection: MigrationInjection,
    counters: &mut IoCounters,
) -> Result<VerifiedMigrationSnapshot, WorkbenchError> {
    inject_snapshot(injection, MigrationInjection::SnapshotBeforeBackup)?;
    for version in 1..=7 {
        verify_migration_checksum(source, version)?;
    }
    if pragma_i64(source, "application_id").map_err(storage_error)? != APPLICATION_ID
        || pragma_i64(source, "user_version").map_err(storage_error)? != 7
    {
        return Err(snapshot_error(
            "migration snapshot source is not a v7 workbench store",
        ));
    }
    let metadata = read_metadata(source)?;
    let counts = snapshot_counts(source)?;
    let source_digest = v7_business_digest(source)?;
    let snapshot_id = Uuid::new_v4().hyphenated().to_string();
    let directory = root.join("migration-safety").join("0008");
    ensure_internal_snapshot_directory(root, &directory)?;
    let temporary_database = directory.join(format!(".{snapshot_id}.sqlite3.tmp"));
    let database_path = directory.join(format!("{snapshot_id}.sqlite3"));
    let temporary_manifest = directory.join(format!(".{snapshot_id}.manifest.json.tmp"));
    let manifest_path = directory.join(format!("{snapshot_id}.manifest.json"));
    for path in [
        &temporary_database,
        &database_path,
        &temporary_manifest,
        &manifest_path,
    ] {
        if path.exists() {
            return Err(snapshot_error("migration snapshot identity already exists"));
        }
    }
    {
        let mut destination = Connection::open_with_flags(
            &temporary_database,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(snapshot_storage_error)?;
        let backup = rusqlite::backup::Backup::new(source, &mut destination)
            .map_err(snapshot_storage_error)?;
        backup
            .run_to_completion(64, Duration::from_millis(1), None)
            .map_err(snapshot_storage_error)?;
        drop(backup);
        destination
            .pragma_update(None, "journal_mode", "DELETE")
            .map_err(snapshot_storage_error)?;
    }
    File::open(&temporary_database)
        .and_then(|file| file.sync_all())
        .map_err(snapshot_storage_error)?;
    inject_snapshot(injection, MigrationInjection::SnapshotAfterBackup)?;
    let database_length = fs::metadata(&temporary_database)
        .map_err(snapshot_storage_error)?
        .len();
    let database_sha256 = file_sha256(&temporary_database)?;
    let mut checksums = BTreeMap::new();
    for version in 1..=7 {
        let checksum: String = source
            .query_row(
                "SELECT checksum FROM schema_migrations WHERE version=?1",
                [version],
                |row| row.get(0),
            )
            .map_err(snapshot_storage_error)?;
        checksums.insert(version.to_string(), checksum);
    }
    let manifest = MigrationSafetyManifestV1 {
        snapshot_id,
        purpose: "migration_safety".to_owned(),
        source_application_id: APPLICATION_ID,
        source_user_version: 7,
        source_store_generation: metadata.store_generation,
        source_commit_seq: metadata.commit_seq,
        source_digest: source_digest.clone(),
        task_due_digest: source_digest,
        counts,
        migration_checksums: checksums,
        target_migration: MIGRATION_8_NAME.to_owned(),
        target_checksum: migration_8_checksum(),
        database_length,
        database_sha256,
        created_at: utc_timestamp()?,
        application_version: env!("CARGO_PKG_VERSION").to_owned(),
        state: "verified".to_owned(),
    };
    verify_snapshot_database(&temporary_database, &manifest)?;
    inject_snapshot(injection, MigrationInjection::SnapshotAfterVerification)?;
    let encoded = serde_json::to_vec_pretty(&manifest).map_err(snapshot_storage_error)?;
    let mut file = File::create(&temporary_manifest).map_err(snapshot_storage_error)?;
    file.write_all(&encoded).map_err(snapshot_storage_error)?;
    file.sync_all().map_err(snapshot_storage_error)?;
    drop(file);
    fs::rename(&temporary_database, &database_path).map_err(snapshot_storage_error)?;
    fs::rename(&temporary_manifest, &manifest_path).map_err(snapshot_storage_error)?;
    File::open(&directory)
        .and_then(|file| file.sync_all())
        .map_err(snapshot_storage_error)?;
    counters.sqlite_writes += 1;
    let snapshot = VerifiedMigrationSnapshot {
        manifest,
        database_path,
        manifest_path,
    };
    verify_published_snapshot(&snapshot)?;
    Ok(snapshot)
}

fn ensure_internal_snapshot_directory(root: &Path, directory: &Path) -> Result<(), WorkbenchError> {
    let migration_root = root.join("migration-safety");
    for path in [&migration_root, directory] {
        if path.exists() {
            if fs::symlink_metadata(path)
                .map_err(snapshot_storage_error)?
                .file_type()
                .is_symlink()
            {
                return Err(snapshot_error(
                    "migration snapshot directory cannot be a symlink",
                ));
            }
        } else {
            fs::create_dir(path).map_err(snapshot_storage_error)?;
        }
    }
    Ok(())
}

fn verify_published_snapshot(snapshot: &VerifiedMigrationSnapshot) -> Result<(), WorkbenchError> {
    let encoded = fs::read(&snapshot.manifest_path).map_err(snapshot_storage_error)?;
    let decoded: MigrationSafetyManifestV1 =
        serde_json::from_slice(&encoded).map_err(snapshot_storage_error)?;
    if decoded != snapshot.manifest {
        return Err(snapshot_error(
            "migration snapshot manifest changed after publication",
        ));
    }
    verify_snapshot_database(&snapshot.database_path, &decoded)
}

fn verify_snapshot_database(
    path: &Path,
    manifest: &MigrationSafetyManifestV1,
) -> Result<(), WorkbenchError> {
    let (expected_target, expected_checksum) = match manifest.source_user_version {
        5 => (MIGRATION_6_NAME, migration_6_checksum()),
        6 => (MIGRATION_7_NAME, migration_7_checksum()),
        7 => (MIGRATION_8_NAME, migration_8_checksum()),
        _ => {
            return Err(snapshot_error(
                "unsupported migration snapshot source version",
            ))
        }
    };
    if manifest.purpose != "migration_safety"
        || manifest.state != "verified"
        || manifest.source_application_id != APPLICATION_ID
        || manifest.target_migration != expected_target
        || manifest.target_checksum != expected_checksum
        || fs::metadata(path).map_err(snapshot_storage_error)?.len() != manifest.database_length
        || file_sha256(path)? != manifest.database_sha256
    {
        return Err(snapshot_error(
            "migration snapshot identity or file digest is invalid",
        ));
    }
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(snapshot_storage_error)?;
    if pragma_i64(&connection, "application_id").map_err(snapshot_storage_error)? != APPLICATION_ID
        || pragma_i64(&connection, "user_version").map_err(snapshot_storage_error)?
            != manifest.source_user_version
    {
        return Err(snapshot_error(
            "migration snapshot SQLite identity is invalid",
        ));
    }
    for version in 1..=manifest.source_user_version {
        verify_migration_checksum(&connection, version).map_err(|error| {
            snapshot_error(format!(
                "migration snapshot checksum failed: {}",
                error.detail
            ))
        })?;
        let actual: String = connection
            .query_row(
                "SELECT checksum FROM schema_migrations WHERE version=?1",
                [version],
                |row| row.get(0),
            )
            .map_err(snapshot_storage_error)?;
        if manifest.migration_checksums.get(&version.to_string()) != Some(&actual) {
            return Err(snapshot_error(
                "migration snapshot manifest checksum mismatch",
            ));
        }
    }
    let integrity: String = connection
        .query_row("PRAGMA integrity_check", [], |row| row.get(0))
        .map_err(snapshot_storage_error)?;
    let foreign_keys: i64 = connection
        .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| {
            row.get(0)
        })
        .map_err(snapshot_storage_error)?;
    let metadata = read_metadata(&connection)?;
    let counts = snapshot_counts(&connection)?;
    let (source_digest, auxiliary_digest) = if manifest.source_user_version == 5 {
        let source = v5_source_manifest(&connection)?;
        (source.source_digest, source.task_due_digest)
    } else if manifest.source_user_version == 7 {
        let digest = v7_business_digest(&connection)?;
        (digest.clone(), digest)
    } else {
        let digest = v6_business_digest(&connection)?;
        (digest.clone(), digest)
    };
    if integrity != "ok"
        || foreign_keys != 0
        || metadata.store_generation != manifest.source_store_generation
        || metadata.commit_seq != manifest.source_commit_seq
        || source_digest != manifest.source_digest
        || auxiliary_digest != manifest.task_due_digest
        || counts != manifest.counts
    {
        return Err(snapshot_error(
            "migration snapshot business verification failed",
        ));
    }
    Ok(())
}

fn file_sha256(path: &Path) -> Result<String, WorkbenchError> {
    let mut file = File::open(path).map_err(snapshot_storage_error)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).map_err(snapshot_storage_error)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn column_exists(
    connection: &Connection,
    table: &str,
    column: &str,
) -> Result<bool, WorkbenchError> {
    let sql = format!("SELECT EXISTS(SELECT 1 FROM pragma_table_info('{table}') WHERE name=?1)");
    connection
        .query_row(&sql, [column], |row| row.get::<_, i64>(0))
        .map(|value| value == 1)
        .map_err(storage_error)
}

fn snapshot_error(detail: impl Into<String>) -> WorkbenchError {
    WorkbenchError::new(ErrorCode::MigrationSnapshotRequired, detail)
}

fn snapshot_storage_error(error: impl std::fmt::Display) -> WorkbenchError {
    snapshot_error(error.to_string())
}

fn inject_snapshot(
    configured: MigrationInjection,
    current: MigrationInjection,
) -> Result<(), WorkbenchError> {
    if configured == current {
        return Err(snapshot_error(format!(
            "injected migration snapshot barrier: {current:?}"
        )));
    }
    Ok(())
}

/// Restore-only adapter. The caller owns an EX-fenced candidate connection;
/// this function never opens a store, creates a migration snapshot or commits.
pub(crate) fn verify_restore_candidate_schema(
    connection: &Connection,
) -> Result<i64, WorkbenchError> {
    let version = pragma_i64(connection, "user_version").map_err(storage_error)?;
    if pragma_i64(connection, "application_id").map_err(storage_error)? != APPLICATION_ID
        || !matches!(version, 7 | 8)
    {
        return Err(WorkbenchError::new(
            ErrorCode::RestoreVersionUnsupported,
            "restore supports only schema v7 or v8",
        ));
    }
    for migration in 1..=version {
        verify_migration_checksum(connection, migration)?;
    }
    let count: i64 = connection
        .query_row("SELECT count(*) FROM schema_migrations", [], |r| r.get(0))
        .map_err(storage_error)?;
    if count != version {
        return Err(WorkbenchError::new(
            ErrorCode::MigrationChecksumMismatch,
            "unexpected restore migration history",
        ));
    }
    if version == SCHEMA_VERSION {
        verify_store(connection)?;
    }
    Ok(version)
}

/// Apply the already-shipped v8 statements inside the caller's explicit
/// candidate transaction. On fence loss the caller retains the transaction:
/// no RAII rollback or implicit close may continue filesystem writes.
pub(crate) fn migrate_restore_candidate_v7(
    connection: &Connection,
    pulse: &mut impl FnMut(&'static str) -> Result<(), WorkbenchError>,
) -> Result<(), WorkbenchError> {
    if connection.is_autocommit() || verify_restore_candidate_schema(connection)? != 7 {
        return Err(WorkbenchError::new(
            ErrorCode::RestoreVersionUnsupported,
            "v7 candidate transaction required",
        ));
    }
    for statement in MIGRATION_8_STATEMENTS {
        pulse("before_candidate_migration_statement")?;
        connection
            .execute_batch(statement)
            .map_err(migration_error)?;
        pulse("candidate_migration_statement")?;
    }
    pulse("before_candidate_migration_row")?;
    connection
        .execute(
            "INSERT INTO schema_migrations(version,name,checksum,applied_at) VALUES(8,?1,?2,?3)",
            (MIGRATION_8_NAME, migration_8_checksum(), utc_timestamp()?),
        )
        .map_err(migration_error)?;
    pulse("candidate_migration_row")?;
    connection
        .pragma_update(None, "user_version", 8)
        .map_err(migration_error)?;
    pulse("candidate_migration_version")?;
    verify_restore_candidate_schema(connection)?;
    Ok(())
}

fn verify_store(connection: &Connection) -> Result<(), WorkbenchError> {
    if pragma_i64(connection, "application_id").map_err(storage_error)? != APPLICATION_ID {
        return Err(WorkbenchError::new(
            ErrorCode::ForeignApplicationId,
            "application_id mismatch after migration",
        ));
    }
    if pragma_i64(connection, "user_version").map_err(storage_error)? != SCHEMA_VERSION {
        return Err(WorkbenchError::new(
            ErrorCode::IncompatibleSchemaVersion,
            "user_version mismatch after migration",
        ));
    }
    verify_migration_checksum(connection, 1)?;
    verify_migration_checksum(connection, 2)?;
    verify_migration_checksum(connection, 3)?;
    verify_migration_checksum(connection, 4)?;
    verify_migration_checksum(connection, 5)?;
    verify_migration_checksum(connection, 6)?;
    verify_migration_checksum(connection, 7)?;
    let metadata_count: i64 = connection
        .query_row(
            "SELECT count(*) FROM store_metadata WHERE id = 1",
            [],
            |row| row.get(0),
        )
        .map_err(storage_error)?;
    let collection_count: i64 = connection
        .query_row("SELECT count(*) FROM collection_revisions", [], |row| {
            row.get(0)
        })
        .map_err(storage_error)?;
    if metadata_count != 1 || collection_count != 4 {
        return Err(WorkbenchError::new(
            ErrorCode::CorruptStore,
            "D1 metadata rows are incomplete",
        ));
    }
    let migration_count: i64 = connection
        .query_row("SELECT count(*) FROM schema_migrations", [], |row| {
            row.get(0)
        })
        .map_err(storage_error)?;
    let area_count: i64 = connection
        .query_row("SELECT count(*) FROM areas", [], |row| row.get(0))
        .map_err(storage_error)?;
    let task_type_count: i64 = connection
        .query_row("SELECT count(*) FROM task_types", [], |row| row.get(0))
        .map_err(storage_error)?;
    let foreign_key_violations: i64 = connection
        .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| {
            row.get(0)
        })
        .map_err(storage_error)?;
    if migration_count != 8 || area_count < 2 || task_type_count < 6 || foreign_key_violations != 0
    {
        return Err(WorkbenchError::new(
            ErrorCode::CorruptStore,
            "D2 schema, default seed, or foreign keys are inconsistent",
        ));
    }
    Ok(())
}

fn verify_migration_checksum(connection: &Connection, version: i64) -> Result<(), WorkbenchError> {
    let (name, expected) = match version {
        1 => (MIGRATION_NAME, migration_checksum()),
        2 => (MIGRATION_2_NAME, migration_2_checksum()),
        3 => (MIGRATION_3_NAME, migration_3_checksum()),
        4 => (MIGRATION_4_NAME, migration_4_checksum()),
        5 => (MIGRATION_5_NAME, migration_5_checksum()),
        6 => (MIGRATION_6_NAME, migration_6_checksum()),
        7 => (MIGRATION_7_NAME, migration_7_checksum()),
        8 => (MIGRATION_8_NAME, migration_8_checksum()),
        _ => unreachable!("known migration version"),
    };
    let actual: String = connection
        .query_row(
            "SELECT checksum FROM schema_migrations WHERE version = ?1 AND name = ?2",
            (version, name),
            |row| row.get(0),
        )
        .map_err(|error| {
            WorkbenchError::new(ErrorCode::MigrationChecksumMismatch, error.to_string())
        })?;
    if actual != expected {
        return Err(WorkbenchError::new(
            ErrorCode::MigrationChecksumMismatch,
            format!("migration {version} checksum differs from the compiled contract"),
        ));
    }
    Ok(())
}

fn read_metadata(connection: &Connection) -> Result<StoreMetadata, WorkbenchError> {
    let (store_generation, commit_seq) = connection
        .query_row(
            "SELECT store_generation, commit_seq FROM store_metadata WHERE id = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(storage_error)?;
    Ok(StoreMetadata {
        store_generation,
        commit_seq,
        application_id: pragma_i64(connection, "application_id").map_err(storage_error)?,
        user_version: pragma_i64(connection, "user_version").map_err(storage_error)?,
        sqlite_version: rusqlite::version().to_owned(),
    })
}

fn migration_checksum() -> String {
    let mut hasher = Sha256::new();
    hasher.update(MIGRATION_NAME.as_bytes());
    for statement in MIGRATION_STATEMENTS {
        hasher.update([0]);
        hasher.update(statement.as_bytes());
    }
    hasher.update(b"store_metadata_v1;collection_revisions_projects_areas_task_types;application_id;user_version");
    format!("{:x}", hasher.finalize())
}

fn migration_2_checksum() -> String {
    let mut hasher = Sha256::new();
    hasher.update(MIGRATION_2_NAME.as_bytes());
    for statement in MIGRATION_2_STATEMENTS {
        hasher.update([0]);
        hasher.update(statement.as_bytes());
    }
    hasher.update(
        b"areas:work,life;task_types:ai_learning,content,tools,product,collaboration,daily",
    );
    format!("{:x}", hasher.finalize())
}

fn migration_3_checksum() -> String {
    let mut hasher = Sha256::new();
    hasher.update(MIGRATION_3_NAME.as_bytes());
    for statement in MIGRATION_3_STATEMENTS {
        hasher.update([0]);
        hasher.update(statement.as_bytes());
    }
    hasher.update(b"detail_v1;links_ordered;draft_pending_snapshot;receipt_terminal_v1");
    format!("{:x}", hasher.finalize())
}

fn migration_4_checksum() -> String {
    let mut hasher = Sha256::new();
    hasher.update(MIGRATION_4_NAME.as_bytes());
    for statement in MIGRATION_4_STATEMENTS {
        hasher.update([0]);
        hasher.update(statement.as_bytes());
    }
    hasher.update(b"knowledge_card_v1;ordered_links_tags_relations;draft_pending_snapshot;source_search_fallback");
    format!("{:x}", hasher.finalize())
}

fn migration_5_checksum() -> String {
    let mut hasher = Sha256::new();
    hasher.update(MIGRATION_5_NAME.as_bytes());
    for statement in MIGRATION_5_STATEMENTS {
        hasher.update([0]);
        hasher.update(statement.as_bytes());
    }
    hasher.update(b"ideas_v1;capture_insert_once;shortcut_default_off;ideas_collection_revision");
    format!("{:x}", hasher.finalize())
}

fn migration_6_checksum() -> String {
    let mut hasher = Sha256::new();
    hasher.update(MIGRATION_6_NAME.as_bytes());
    for statement in MIGRATION_6_STATEMENTS {
        hasher.update([0]);
        hasher.update(statement.as_bytes());
    }
    hasher.update(b"real_calendar_date_v1;mechanical_due_on_map;task_non_time_digest;counts;metadata;foreign_keys;user_version_last");
    format!("{:x}", hasher.finalize())
}

fn migration_7_checksum() -> String {
    let mut hasher = Sha256::new();
    hasher.update(MIGRATION_7_NAME.as_bytes());
    for statement in MIGRATION_7_STATEMENTS {
        hasher.update([0]);
        hasher.update(statement.as_bytes());
    }
    hasher.update(b"four_root_partial_indexes;closed_project_invariant;content_and_metadata_digest;user_version_last");
    format!("{:x}", hasher.finalize())
}

fn migration_8_checksum() -> String {
    let mut hasher = Sha256::new();
    hasher.update(MIGRATION_8_NAME.as_bytes());
    for statement in MIGRATION_8_STATEMENTS {
        hasher.update([0]);
        hasher.update(statement.as_bytes());
    }
    hasher.update(b"one_image_per_idea;content_addressed_object_key;no_business_row_rewrite;user_version_last");
    format!("{:x}", hasher.finalize())
}

pub(crate) fn utc_timestamp() -> Result<String, WorkbenchError> {
    OffsetDateTime::now_utc()
        .format(TIMESTAMP_FORMAT)
        .map_err(|error| {
            WorkbenchError::new(
                ErrorCode::StorageUnavailable,
                format!("UTC timestamp formatting failed: {error}"),
            )
        })
}

fn pragma_i64(connection: &Connection, pragma: &str) -> rusqlite::Result<i64> {
    connection.query_row(&format!("PRAGMA {pragma}"), [], |row| row.get(0))
}

fn storage_error(error: impl std::fmt::Display) -> WorkbenchError {
    WorkbenchError::new(ErrorCode::StorageUnavailable, error.to_string())
}

fn migration_error(error: impl std::fmt::Display) -> WorkbenchError {
    WorkbenchError::new(ErrorCode::MigrationFailed, error.to_string())
}

fn inject(
    configured: MigrationInjection,
    current: MigrationInjection,
) -> Result<(), WorkbenchError> {
    if configured == current {
        return Err(WorkbenchError::new(
            ErrorCode::MigrationFailed,
            format!("injected migration barrier: {current:?}"),
        ));
    }
    Ok(())
}

#[cfg(test)]
#[derive(Debug)]
pub(crate) struct TestStoreRoot {
    directory: tempfile::TempDir,
    _boundary_directory: tempfile::TempDir,
    boundaries: TestBoundaries,
}

#[cfg(test)]
#[derive(Debug)]
struct TestBoundaries {
    app_data: PathBuf,
    user_home: PathBuf,
}

#[cfg(test)]
impl TestStoreRoot {
    pub(crate) fn new() -> Self {
        let directory = tempfile::Builder::new()
            .prefix("jisi-d1-")
            .tempdir()
            .expect("test temp root");
        let boundary_directory = tempfile::Builder::new()
            .prefix("jisi-boundary-")
            .tempdir()
            .expect("boundary temp root");
        let app_data = boundary_directory.path().join("app-data");
        let user_home = boundary_directory.path().join("user-home");
        fs::create_dir_all(&app_data).expect("synthetic app data boundary");
        fs::create_dir_all(&user_home).expect("synthetic user home boundary");
        Self {
            directory,
            _boundary_directory: boundary_directory,
            boundaries: TestBoundaries {
                app_data,
                user_home,
            },
        }
    }

    pub(crate) fn path(&self) -> &Path {
        self.directory.path()
    }

    pub(crate) fn database_path(&self) -> PathBuf {
        self.path().join(DATABASE_RELATIVE_PATH)
    }
}

#[cfg(test)]
fn validate_test_root(
    candidate: &Path,
    app_data: &Path,
    user_home: &Path,
    counters: &mut IoCounters,
) -> Result<(), WorkbenchError> {
    if !candidate.is_absolute()
        || candidate
            .components()
            .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(unsafe_root(
            "test root must be absolute and lexically contained",
        ));
    }
    // Protected boundaries are rejected lexically before any filesystem metadata call.
    // A negative probe therefore needs only resolver-returned path values, never contents.
    if paths_overlap(candidate, app_data) || paths_overlap(candidate, user_home) {
        return Err(unsafe_root(
            "test root overlaps a protected production boundary",
        ));
    }
    if fs::symlink_metadata(candidate)
        .map_err(|_| unsafe_root("test root must exist"))?
        .file_type()
        .is_symlink()
    {
        return Err(unsafe_root("test root itself cannot be a symlink"));
    }
    let canonical = candidate
        .canonicalize()
        .map_err(|_| unsafe_root("test root must exist"))?;
    let app_data = app_data
        .canonicalize()
        .map_err(|_| unsafe_root("App Data boundary unavailable"))?;
    let user_home = user_home
        .canonicalize()
        .map_err(|_| unsafe_root("home boundary unavailable"))?;
    if paths_overlap(&canonical, &app_data) || paths_overlap(&canonical, &user_home) {
        return Err(unsafe_root(
            "test root overlaps a protected production boundary",
        ));
    }

    let database_path = canonical.join(DATABASE_RELATIVE_PATH);
    reject_relative_symlinks(&canonical, &database_path)?;
    if database_path.exists() {
        let metadata = fs::symlink_metadata(&database_path)
            .map_err(|_| unsafe_root("DB metadata unavailable"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if metadata.nlink() > 1 {
                return Err(unsafe_root("database target has multiple hard links"));
            }
        }
    }
    debug_assert_eq!(*counters, IoCounters::default());
    Ok(())
}

#[cfg(test)]
fn reject_relative_symlinks(root: &Path, path: &Path) -> Result<(), WorkbenchError> {
    let relative = path
        .strip_prefix(root)
        .map_err(|_| unsafe_root("database path escaped the test root"))?;
    let mut current = root.to_path_buf();
    for component in relative.components() {
        current.push(component.as_os_str());
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(unsafe_root("symlink component is forbidden"));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
            Err(_) => return Err(unsafe_root("path component metadata unavailable")),
        }
    }
    Ok(())
}

#[cfg(test)]
fn paths_overlap(left: &Path, right: &Path) -> bool {
    left == right || left.starts_with(right) || right.starts_with(left)
}

#[cfg(test)]
fn unsafe_root(detail: &str) -> WorkbenchError {
    WorkbenchError::new(ErrorCode::UnsafeStoreRoot, detail)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::io::Write;
    #[cfg(unix)]
    use std::os::unix::fs::{symlink, MetadataExt};

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct ManifestFile {
        identity: String,
        size: u64,
        sha256: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct FixtureManifestV1 {
        case_id: String,
        main_file: Option<ManifestFile>,
        sidecars: BTreeMap<String, Option<ManifestFile>>,
        application_id: Option<i64>,
        user_version: Option<i64>,
        canonical_schema_sha256: Option<String>,
        migration_rows_sha256: Option<String>,
        seed_ids_and_counts_sha256: Option<String>,
        business_digest: Option<String>,
        store_generation: Option<String>,
    }

    impl FixtureManifestV1 {
        fn capture(case_id: &str, database_path: &Path) -> Self {
            let main_file = manifest_file(database_path);
            let sidecars = [
                (
                    "wal",
                    PathBuf::from(format!("{}-wal", database_path.display())),
                ),
                (
                    "shm",
                    PathBuf::from(format!("{}-shm", database_path.display())),
                ),
                (
                    "journal",
                    PathBuf::from(format!("{}-journal", database_path.display())),
                ),
            ]
            .into_iter()
            .map(|(kind, path)| (kind.to_owned(), manifest_file(&path)))
            .collect();

            let readable =
                Connection::open_with_flags(database_path, OpenFlags::SQLITE_OPEN_READ_ONLY).ok();
            let application_id = readable
                .as_ref()
                .and_then(|connection| pragma_i64(connection, "application_id").ok());
            let user_version = readable
                .as_ref()
                .and_then(|connection| pragma_i64(connection, "user_version").ok());
            let canonical_schema_sha256 = readable.as_ref().and_then(|connection| {
                query_digest(
                    connection,
                    "SELECT type || ':' || name || ':' || coalesce(sql, '') \
                     FROM sqlite_schema WHERE name NOT LIKE 'sqlite_%' ORDER BY type, name",
                )
            });
            let migration_rows_sha256 = readable.as_ref().and_then(|connection| {
                table_exists(connection, "schema_migrations").then(|| {
                    query_digest(
                        connection,
                        "SELECT printf('%d:%s:%s', version, name, checksum) \
                         FROM schema_migrations ORDER BY version",
                    )
                    .unwrap_or_default()
                })
            });
            let seed_ids_and_counts_sha256 = readable.as_ref().and_then(|connection| {
                table_exists(connection, "collection_revisions").then(|| {
                    query_digest(
                        connection,
                        "SELECT collection_key || ':' || version \
                         FROM collection_revisions ORDER BY collection_key",
                    )
                    .unwrap_or_default()
                })
            });
            let store_generation = readable.as_ref().and_then(|connection| {
                table_exists(connection, "store_metadata")
                    .then(|| {
                        connection
                            .query_row(
                                "SELECT store_generation FROM store_metadata WHERE id = 1",
                                [],
                                |row| row.get(0),
                            )
                            .ok()
                    })
                    .flatten()
            });
            let business_digest = readable.as_ref().map(|connection| {
                let business_tables: i64 = connection
                    .query_row(
                        "SELECT count(*) FROM sqlite_schema WHERE type = 'table' \
                         AND name IN ('projects','areas','task_types','tasks','task_details',\
                         'task_detail_links','durable_drafts','command_receipts','data_issues',\
                         'knowledge_cards','knowledge_card_links','knowledge_card_tags',\
                         'knowledge_card_relations','knowledge_drafts')",
                        [],
                        |row| row.get(0),
                    )
                    .unwrap_or(-1);
                format!(
                    "{:x}",
                    Sha256::digest(business_tables.to_string().as_bytes())
                )
            });

            Self {
                case_id: case_id.to_owned(),
                main_file,
                sidecars,
                application_id,
                user_version,
                canonical_schema_sha256,
                migration_rows_sha256,
                seed_ids_and_counts_sha256,
                business_digest,
                store_generation,
            }
        }

        fn assert_byte_identical(&self, after: &Self) {
            assert_eq!(self.main_file, after.main_file, "main file changed");
            assert_eq!(self.sidecars, after.sidecars, "sidecar set changed");
        }

        fn assert_logically_identical(&self, after: &Self) {
            assert_eq!(self.application_id, after.application_id);
            assert_eq!(self.user_version, after.user_version);
            assert_eq!(self.canonical_schema_sha256, after.canonical_schema_sha256);
            assert_eq!(self.migration_rows_sha256, after.migration_rows_sha256);
            assert_eq!(
                self.seed_ids_and_counts_sha256,
                after.seed_ids_and_counts_sha256
            );
            assert_eq!(self.business_digest, after.business_digest);
            assert_eq!(self.store_generation, after.store_generation);
        }
    }

    fn manifest_file(path: &Path) -> Option<ManifestFile> {
        let metadata = fs::metadata(path).ok()?;
        let bytes = fs::read(path).ok()?;
        #[cfg(unix)]
        let identity = format!("{}:{}", metadata.dev(), metadata.ino());
        #[cfg(not(unix))]
        let identity = format!("{}", metadata.len());
        Some(ManifestFile {
            identity,
            size: metadata.len(),
            sha256: format!("{:x}", Sha256::digest(bytes)),
        })
    }

    fn table_exists(connection: &Connection, name: &str) -> bool {
        connection
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?1)",
                [name],
                |row| row.get::<_, i64>(0),
            )
            .unwrap_or(0)
            == 1
    }

    fn query_digest(connection: &Connection, sql: &str) -> Option<String> {
        let mut statement = connection.prepare(sql).ok()?;
        let rows = statement
            .query_map([], |row| row.get::<_, String>(0))
            .ok()?
            .collect::<Result<Vec<_>, _>>()
            .ok()?;
        Some(format!("{:x}", Sha256::digest(rows.join("\n").as_bytes())))
    }

    fn create_parent(root: &TestStoreRoot) {
        fs::create_dir_all(root.database_path().parent().expect("DB parent"))
            .expect("fixture parent");
    }

    fn create_v0_fixture(root: &TestStoreRoot) {
        create_parent(root);
        let connection = Connection::open(root.database_path()).expect("v0 fixture open");
        connection
            .pragma_update(None, "application_id", APPLICATION_ID)
            .expect("fixture application id");
        connection
            .execute_batch(
                "CREATE TABLE fixture_sentinel (id INTEGER PRIMARY KEY, value TEXT NOT NULL) STRICT;\
                 INSERT INTO fixture_sentinel (id, value) VALUES (1, 'synthetic');",
            )
            .expect("fixture sentinel");
    }

    fn create_v1_fixture(root: &TestStoreRoot) {
        create_parent(root);
        let mut counters = IoCounters::default();
        let mut connection = open_create(&root.database_path(), &mut counters).expect("v1 open");
        migrate_v1(&mut connection, MigrationInjection::None, &mut counters).expect("v1 migration");
    }

    fn create_v2_fixture(root: &TestStoreRoot) {
        create_parent(root);
        let mut counters = IoCounters::default();
        let mut connection = open_create(&root.database_path(), &mut counters).expect("v2 open");
        migrate_v1(&mut connection, MigrationInjection::None, &mut counters).expect("v1 migration");
        migrate_v2(&mut connection, MigrationInjection::None, &mut counters).expect("v2 migration");
    }

    fn create_v3_fixture(root: &TestStoreRoot) {
        create_parent(root);
        let mut counters = IoCounters::default();
        let mut connection = open_create(&root.database_path(), &mut counters).expect("v3 open");
        migrate_v1(&mut connection, MigrationInjection::None, &mut counters).expect("v1 migration");
        migrate_v2(&mut connection, MigrationInjection::None, &mut counters).expect("v2 migration");
        migrate_v3(&mut connection, MigrationInjection::None, &mut counters).expect("v3 migration");
    }

    fn create_v4_fixture(root: &TestStoreRoot) {
        create_parent(root);
        let mut counters = IoCounters::default();
        let mut connection = open_create(&root.database_path(), &mut counters).expect("v4 open");
        migrate_v1(&mut connection, MigrationInjection::None, &mut counters).unwrap();
        migrate_v2(&mut connection, MigrationInjection::None, &mut counters).unwrap();
        migrate_v3(&mut connection, MigrationInjection::None, &mut counters).unwrap();
        migrate_v4(&mut connection, MigrationInjection::None, &mut counters).unwrap();
    }

    fn create_v5_fixture(root: &TestStoreRoot) {
        create_v4_fixture(root);
        let mut counters = IoCounters::default();
        let mut connection = open_read_write(&root.database_path(), &mut counters).unwrap();
        migrate_v5(&mut connection, MigrationInjection::None, &mut counters).unwrap();
    }

    fn create_v6_fixture(root: &TestStoreRoot) {
        create_v5_fixture(root);
        let mut counters = IoCounters::default();
        let mut connection = open_read_write(&root.database_path(), &mut counters).unwrap();
        migrate_v6(
            &mut connection,
            None,
            MigrationInjection::None,
            &mut counters,
        )
        .unwrap();
    }

    fn create_v7_fixture(root: &TestStoreRoot) {
        create_v6_fixture(root);
        let mut counters = IoCounters::default();
        let mut connection = open_read_write(&root.database_path(), &mut counters).unwrap();
        migrate_v7(
            &mut connection,
            None,
            MigrationInjection::None,
            &mut counters,
        )
        .unwrap();
    }

    fn create_identified_fixture(root: &TestStoreRoot, application_id: i64, user_version: i64) {
        create_parent(root);
        let connection = Connection::open(root.database_path()).expect("fixture open");
        connection
            .pragma_update(None, "application_id", application_id)
            .expect("fixture application id");
        connection
            .pragma_update(None, "user_version", user_version)
            .expect("fixture user version");
    }

    #[test]
    fn bundled_runtime_meets_the_security_gate() {
        let backup_api = std::any::type_name::<rusqlite::backup::Backup<'static, 'static>>();
        assert!(backup_api.contains("rusqlite::backup::Backup"));
        assert!(rusqlite::version_number() >= MINIMUM_SQLITE_VERSION_NUMBER);
        assert!(rusqlite::version_number() >= 3_053_002);
        println!(
            "bundled_sqlite_runtime={} ({}) backup_api={backup_api}",
            rusqlite::version(),
            rusqlite::version_number()
        );
        verify_sqlite_runtime().expect("bundled runtime gate");
    }

    #[test]
    fn first_boot_is_empty_and_second_boot_is_idempotent() {
        let root = TestStoreRoot::new();
        let store = StoreBootstrap::open_for_test(&root).expect("first boot");
        let metadata = store.metadata().expect("metadata");
        assert_eq!(metadata.application_id, APPLICATION_ID);
        assert_eq!(metadata.user_version, SCHEMA_VERSION);
        assert_eq!(metadata.commit_seq, 0);
        assert_eq!(
            Uuid::parse_str(&metadata.store_generation)
                .unwrap()
                .get_version(),
            Some(uuid::Version::Random)
        );
        let tables: Vec<String> = {
            let mut statement = store
                .connection
                .prepare("SELECT name FROM sqlite_schema WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name")
                .unwrap();
            statement
                .query_map([], |row| row.get(0))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap()
        };
        assert_eq!(
            tables,
            vec![
                "areas",
                "capture_commits",
                "capture_drafts",
                "capture_settings",
                "collection_revisions",
                "command_receipts",
                "data_issues",
                "durable_drafts",
                "idea_attachments",
                "idea_conversions",
                "idea_tags",
                "ideas",
                "knowledge_card_links",
                "knowledge_card_relations",
                "knowledge_card_tags",
                "knowledge_cards",
                "knowledge_drafts",
                "projects",
                "schema_migrations",
                "store_metadata",
                "task_detail_links",
                "task_details",
                "task_types",
                "tasks"
            ]
        );
        assert_eq!(
            store
                .connection
                .query_row("SELECT count(*) FROM areas", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            2
        );
        assert_eq!(
            store
                .connection
                .query_row("SELECT count(*) FROM task_types", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            6
        );
        assert_eq!(
            store
                .connection
                .query_row("SELECT count(*) FROM tasks", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            0
        );
        drop(store);
        let first = FixtureManifestV1::capture("second_boot", &root.database_path());

        let reopened = StoreBootstrap::open_for_test(&root).expect("second boot");
        assert_eq!(
            reopened.metadata().unwrap().store_generation,
            metadata.store_generation
        );
        drop(reopened);
        let second = FixtureManifestV1::capture("second_boot", &root.database_path());
        first.assert_logically_identical(&second);
    }

    #[test]
    fn high_schema_is_rejected_without_touching_the_fixture() {
        let root = TestStoreRoot::new();
        create_identified_fixture(&root, APPLICATION_ID, SCHEMA_VERSION + 1);
        let before = FixtureManifestV1::capture("high_schema", &root.database_path());
        let error = StoreBootstrap::open_for_test(&root)
            .err()
            .expect("high schema rejection");
        assert_eq!(error.code, ErrorCode::IncompatibleSchemaVersion);
        let after = FixtureManifestV1::capture("high_schema", &root.database_path());
        before.assert_byte_identical(&after);
    }

    #[test]
    fn unknown_corrupt_and_foreign_fixtures_are_never_overwritten() {
        let cases = ["random", "truncated", "foreign"];
        for case in cases {
            let root = TestStoreRoot::new();
            create_parent(&root);
            match case {
                "random" => {
                    fs::write(root.database_path(), b"not-a-database-and-never-user-data").unwrap()
                }
                "truncated" => fs::write(root.database_path(), b"SQLite format 3\0short").unwrap(),
                "foreign" => create_identified_fixture(&root, 0x1122_3344, 1),
                _ => unreachable!(),
            }
            let before = FixtureManifestV1::capture(case, &root.database_path());
            let error = StoreBootstrap::open_for_test(&root)
                .err()
                .expect("fixture rejection");
            let expected = match case {
                "random" => ErrorCode::UnknownStoreFormat,
                "truncated" => ErrorCode::CorruptStore,
                "foreign" => ErrorCode::ForeignApplicationId,
                _ => unreachable!(),
            };
            assert_eq!(error.code, expected, "case {case}");
            let after = FixtureManifestV1::capture(case, &root.database_path());
            before.assert_byte_identical(&after);
        }
    }

    #[test]
    fn every_migration_barrier_rolls_back_without_replacing_existing_data() {
        let barriers = [
            MigrationInjection::BeforeBegin,
            MigrationInjection::AfterBegin,
            MigrationInjection::AfterStatement(0),
            MigrationInjection::AfterStatement(1),
            MigrationInjection::AfterStatement(2),
            MigrationInjection::AfterStatement(3),
            MigrationInjection::AfterStatement(4),
            MigrationInjection::BeforeMigrationRow,
            MigrationInjection::BeforeUserVersion,
            MigrationInjection::BeforeCommit,
        ];
        for barrier in barriers {
            let root = TestStoreRoot::new();
            create_v0_fixture(&root);
            let before = FixtureManifestV1::capture("migration_failure", &root.database_path());
            let error = StoreBootstrap::open_for_test_with_injection(&root, barrier)
                .err()
                .expect("migration barrier rejection");
            assert_eq!(
                error.code,
                ErrorCode::MigrationFailed,
                "barrier {barrier:?}"
            );
            assert!(error.detail.contains(&format!("{barrier:?}")));
            let after = FixtureManifestV1::capture("migration_failure", &root.database_path());
            before.assert_logically_identical(&after);
            let connection =
                Connection::open_with_flags(root.database_path(), OpenFlags::SQLITE_OPEN_READ_ONLY)
                    .unwrap();
            let sentinel: String = connection
                .query_row("SELECT value FROM fixture_sentinel WHERE id=1", [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(sentinel, "synthetic");
        }
    }

    #[test]
    fn every_migration_2_statement_failure_preserves_the_d1_database() {
        for index in 0..MIGRATION_2_STATEMENTS.len() {
            let root = TestStoreRoot::new();
            create_v1_fixture(&root);
            let before = FixtureManifestV1::capture("migration_2_failure", &root.database_path());
            let error = StoreBootstrap::open_for_test_with_injection(
                &root,
                MigrationInjection::Migration2AfterStatement(index),
            )
            .err()
            .expect("migration 2 barrier rejection");
            assert_eq!(error.code, ErrorCode::MigrationFailed, "statement {index}");
            let after = FixtureManifestV1::capture("migration_2_failure", &root.database_path());
            before.assert_logically_identical(&after);
            let connection =
                Connection::open_with_flags(root.database_path(), OpenFlags::SQLITE_OPEN_READ_ONLY)
                    .unwrap();
            assert_eq!(pragma_i64(&connection, "user_version").unwrap(), 1);
            assert!(!table_exists(&connection, "projects"));
        }
    }

    #[test]
    fn every_migration_3_statement_failure_preserves_the_d2_database() {
        for index in 0..MIGRATION_3_STATEMENTS.len() {
            let root = TestStoreRoot::new();
            create_v2_fixture(&root);
            let before = FixtureManifestV1::capture("migration_3_failure", &root.database_path());
            let error = StoreBootstrap::open_for_test_with_injection(
                &root,
                MigrationInjection::Migration3AfterStatement(index),
            )
            .err()
            .expect("migration 3 barrier rejection");
            assert_eq!(error.code, ErrorCode::MigrationFailed, "statement {index}");
            let after = FixtureManifestV1::capture("migration_3_failure", &root.database_path());
            before.assert_logically_identical(&after);
            let connection =
                Connection::open_with_flags(root.database_path(), OpenFlags::SQLITE_OPEN_READ_ONLY)
                    .unwrap();
            assert_eq!(pragma_i64(&connection, "user_version").unwrap(), 2);
            assert!(!table_exists(&connection, "task_details"));
        }
    }

    #[test]
    fn every_migration_4_statement_failure_preserves_the_d3_database() {
        for index in 0..MIGRATION_4_STATEMENTS.len() {
            let root = TestStoreRoot::new();
            create_v3_fixture(&root);
            let before = FixtureManifestV1::capture("migration_4_failure", &root.database_path());
            let error = StoreBootstrap::open_for_test_with_injection(
                &root,
                MigrationInjection::Migration4AfterStatement(index),
            )
            .err()
            .expect("migration 4 barrier rejection");
            assert_eq!(error.code, ErrorCode::MigrationFailed, "statement {index}");
            let after = FixtureManifestV1::capture("migration_4_failure", &root.database_path());
            before.assert_logically_identical(&after);
            let connection =
                Connection::open_with_flags(root.database_path(), OpenFlags::SQLITE_OPEN_READ_ONLY)
                    .unwrap();
            assert_eq!(pragma_i64(&connection, "user_version").unwrap(), 3);
            assert!(!table_exists(&connection, "knowledge_cards"));
        }
    }

    #[test]
    fn every_migration_5_statement_and_seed_failure_preserves_the_v4_database() {
        for index in 0..(MIGRATION_5_STATEMENTS.len() + 2) {
            let root = TestStoreRoot::new();
            create_v4_fixture(&root);
            let before = FixtureManifestV1::capture("migration_5_failure", &root.database_path());
            let error = StoreBootstrap::open_for_test_with_injection(
                &root,
                MigrationInjection::Migration5AfterStatement(index),
            )
            .err()
            .expect("migration 5 barrier rejection");
            assert_eq!(error.code, ErrorCode::MigrationFailed, "statement {index}");
            let after = FixtureManifestV1::capture("migration_5_failure", &root.database_path());
            before.assert_logically_identical(&after);
            let connection =
                Connection::open_with_flags(root.database_path(), OpenFlags::SQLITE_OPEN_READ_ONLY)
                    .unwrap();
            assert_eq!(pragma_i64(&connection, "user_version").unwrap(), 4);
            assert!(!table_exists(&connection, "ideas"));
            assert_eq!(
                connection
                    .query_row("SELECT count(*) FROM collection_revisions", [], |r| r
                        .get::<_, i64>(0))
                    .unwrap(),
                3
            );
        }
        for injection in [
            MigrationInjection::BeforeMigrationRow,
            MigrationInjection::BeforeUserVersion,
            MigrationInjection::BeforeCommit,
        ] {
            let root = TestStoreRoot::new();
            create_v4_fixture(&root);
            let before =
                FixtureManifestV1::capture("migration_5_terminal_failure", &root.database_path());
            assert_eq!(
                StoreBootstrap::open_for_test_with_injection(&root, injection)
                    .err()
                    .expect("terminal v5 barrier")
                    .code,
                ErrorCode::MigrationFailed
            );
            before.assert_logically_identical(&FixtureManifestV1::capture(
                "migration_5_terminal_failure",
                &root.database_path(),
            ));
        }
    }

    #[test]
    fn v5_to_v6_creates_verified_snapshot_and_preserves_due_mapping() {
        let root = TestStoreRoot::new();
        create_v5_fixture(&root);
        let dated = "30000000-0000-4000-8000-000000000601";
        let empty = "30000000-0000-4000-8000-000000000602";
        {
            let connection = Connection::open(root.database_path()).unwrap();
            connection.execute("INSERT INTO tasks(id,title,status,priority,due_on,is_current,version,created_at,updated_at) VALUES(?1,'日期任务','todo','normal','2024-02-29',0,7,'2026-08-30T00:00:00Z','2026-08-30T00:00:00Z')",[dated]).unwrap();
            connection.execute("INSERT INTO tasks(id,title,status,priority,due_on,is_current,version,created_at,updated_at) VALUES(?1,'无日期任务','todo','high',NULL,0,3,'2026-08-30T00:00:00Z','2026-08-30T00:00:00Z')",[empty]).unwrap();
        }
        let store = StoreBootstrap::open_for_test(&root).unwrap();
        assert_eq!(
            pragma_i64(&store.connection, "user_version").unwrap(),
            SCHEMA_VERSION
        );
        assert!(!column_exists(&store.connection, "tasks", "due_on").unwrap());
        assert_eq!(store.connection.query_row("SELECT time_plan_kind,time_plan_date,version,updated_at FROM tasks WHERE id=?1",[dated],|row|Ok((row.get::<_,String>(0)?,row.get::<_,Option<String>>(1)?,row.get::<_,i64>(2)?,row.get::<_,String>(3)?))).unwrap(),("dated".to_owned(),Some("2024-02-29".to_owned()),7,"2026-08-30T00:00:00Z".to_owned()));
        assert_eq!(
            store
                .connection
                .query_row(
                    "SELECT time_plan_kind,time_plan_date,version FROM tasks WHERE id=?1",
                    [empty],
                    |row| Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, i64>(2)?
                    ))
                )
                .unwrap(),
            ("unscheduled".to_owned(), None, 3)
        );
        assert_eq!(
            store
                .connection
                .query_row(
                    "SELECT count(*) FROM tasks WHERE time_plan_kind IN ('short_term','long_term')",
                    [],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            0
        );
        let directory = root.path().join("migration-safety/0006");
        let manifests: Vec<_> = fs::read_dir(directory)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .ends_with(".manifest.json")
            })
            .collect();
        assert_eq!(manifests.len(), 1);
        assert_eq!(
            fs::read_dir(root.path().join("migration-safety/0006"))
                .unwrap()
                .filter_map(Result::ok)
                .count(),
            2
        );
        let manifest: MigrationSafetyManifestV1 =
            serde_json::from_slice(&fs::read(manifests[0].path()).unwrap()).unwrap();
        assert_eq!(manifest.state, "verified");
        assert_eq!(manifest.source_user_version, 5);
        assert_eq!(manifest.target_migration, MIGRATION_6_NAME);
    }

    #[test]
    fn invalid_real_v5_date_stops_before_first_v6_statement() {
        let root = TestStoreRoot::new();
        create_v5_fixture(&root);
        let task = "30000000-0000-4000-8000-000000000603";
        Connection::open(root.database_path()).unwrap().execute("INSERT INTO tasks(id,title,status,priority,due_on,is_current,version,created_at,updated_at) VALUES(?1,'非法日期','todo','normal','2025-02-29',0,1,'2026-08-30T00:00:00Z','2026-08-30T00:00:00Z')",[task]).unwrap();
        let mut counters = IoCounters::default();
        let error = open_store_at(root.path(), MigrationInjection::None, &mut counters)
            .err()
            .expect("invalid date rejection");
        assert_eq!(error.code, ErrorCode::MigrationFailed);
        assert!(error.detail.contains("migration_failed_invalid_due_on"));
        assert_eq!(counters.v6_sql_writes, 0);
        let connection = Connection::open(root.database_path()).unwrap();
        assert_eq!(pragma_i64(&connection, "user_version").unwrap(), 5);
        assert!(column_exists(&connection, "tasks", "due_on").unwrap());
        assert_eq!(
            connection
                .query_row("SELECT due_on FROM tasks WHERE id=?1", [task], |row| row
                    .get::<_, String>(
                    0
                ))
                .unwrap(),
            "2025-02-29"
        );
    }

    #[test]
    fn snapshot_failure_and_stale_binding_execute_zero_v6_sql() {
        for barrier in [
            MigrationInjection::SnapshotBeforeBackup,
            MigrationInjection::SnapshotAfterBackup,
            MigrationInjection::SnapshotAfterVerification,
        ] {
            let root = TestStoreRoot::new();
            create_v5_fixture(&root);
            let mut counters = IoCounters::default();
            let error = open_store_at(root.path(), barrier, &mut counters)
                .err()
                .expect("snapshot rejection");
            assert_eq!(error.code, ErrorCode::MigrationSnapshotRequired);
            assert_eq!(counters.v6_sql_writes, 0);
            let connection = Connection::open(root.database_path()).unwrap();
            assert_eq!(pragma_i64(&connection, "user_version").unwrap(), 5);
            assert!(column_exists(&connection, "tasks", "due_on").unwrap());
        }
        let root = TestStoreRoot::new();
        create_v5_fixture(&root);
        let mut counters = IoCounters::default();
        let mut connection = open_read_write(&root.database_path(), &mut counters).unwrap();
        let snapshot = create_verified_migration_snapshot(
            &connection,
            root.path(),
            MigrationInjection::None,
            &mut counters,
        )
        .unwrap();
        connection
            .execute("UPDATE store_metadata SET commit_seq=commit_seq+1", [])
            .unwrap();
        let before = counters.v6_sql_writes;
        let error = migrate_v6(
            &mut connection,
            Some(&snapshot),
            MigrationInjection::None,
            &mut counters,
        )
        .unwrap_err();
        assert_eq!(error.code, ErrorCode::MigrationSnapshotRequired);
        assert_eq!(counters.v6_sql_writes, before);
        assert_eq!(pragma_i64(&connection, "user_version").unwrap(), 5);
    }

    #[test]
    fn every_v6_statement_and_terminal_barrier_rolls_back_to_complete_v5() {
        let mut barriers: Vec<_> = (0..MIGRATION_6_STATEMENTS.len())
            .map(MigrationInjection::Migration6AfterStatement)
            .collect();
        barriers.extend([
            MigrationInjection::BeforeMigrationRow,
            MigrationInjection::BeforeUserVersion,
            MigrationInjection::BeforeCommit,
        ]);
        for barrier in barriers {
            let root = TestStoreRoot::new();
            create_v5_fixture(&root);
            let task = "30000000-0000-4000-8000-000000000604";
            Connection::open(root.database_path()).unwrap().execute("INSERT INTO tasks(id,title,status,priority,due_on,is_current,version,created_at,updated_at) VALUES(?1,'回滚任务','todo','normal','2026-09-01',0,9,'2026-08-30T00:00:00Z','2026-08-30T00:00:00Z')",[task]).unwrap();
            let before = {
                let connection = Connection::open(root.database_path()).unwrap();
                v5_source_manifest(&connection).unwrap()
            };
            let mut counters = IoCounters::default();
            let error = open_store_at(root.path(), barrier, &mut counters)
                .err()
                .expect("v6 barrier rejection");
            assert_eq!(error.code, ErrorCode::MigrationFailed, "{barrier:?}");
            let connection = Connection::open(root.database_path()).unwrap();
            assert_eq!(pragma_i64(&connection, "user_version").unwrap(), 5);
            assert!(column_exists(&connection, "tasks", "due_on").unwrap());
            let after = v5_source_manifest(&connection).unwrap();
            assert_eq!(before.source_digest, after.source_digest);
            assert_eq!(before.counts, after.counts);
            assert_eq!(
                connection
                    .query_row(
                        "SELECT count(*) FROM schema_migrations WHERE version=6",
                        [],
                        |row| row.get::<_, i64>(0)
                    )
                    .unwrap(),
                0
            );
        }
    }

    #[test]
    fn v6_to_v7_creates_verified_snapshot_and_preserves_business_digest() {
        let root = TestStoreRoot::new();
        create_v6_fixture(&root);
        let before = {
            let connection = Connection::open(root.database_path()).unwrap();
            (
                read_metadata(&connection).unwrap(),
                snapshot_counts(&connection).unwrap(),
                v6_business_digest(&connection).unwrap(),
            )
        };

        let store = StoreBootstrap::open_for_test(&root).unwrap();
        assert_eq!(
            pragma_i64(&store.connection, "user_version").unwrap(),
            SCHEMA_VERSION
        );
        assert!(column_exists(&store.connection, "projects", "trashed_at").unwrap());
        assert!(column_exists(&store.connection, "knowledge_cards", "trashed_at").unwrap());
        let after_metadata = read_metadata(&store.connection).unwrap();
        assert_eq!(after_metadata.store_generation, before.0.store_generation);
        assert_eq!(after_metadata.commit_seq, before.0.commit_seq);
        assert_eq!(after_metadata.application_id, before.0.application_id);
        assert_eq!(after_metadata.sqlite_version, before.0.sqlite_version);
        assert_eq!(after_metadata.user_version, SCHEMA_VERSION);
        assert_eq!(snapshot_counts(&store.connection).unwrap(), before.1);
        assert_eq!(v6_business_digest(&store.connection).unwrap(), before.2);

        let directory = root.path().join("migration-safety/0007");
        let manifests: Vec<_> = fs::read_dir(&directory)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .ends_with(".manifest.json")
            })
            .collect();
        assert_eq!(manifests.len(), 1);
        assert_eq!(
            fs::read_dir(directory)
                .unwrap()
                .filter_map(Result::ok)
                .count(),
            2
        );
        let manifest: MigrationSafetyManifestV1 =
            serde_json::from_slice(&fs::read(manifests[0].path()).unwrap()).unwrap();
        assert_eq!(manifest.state, "verified");
        assert_eq!(manifest.source_user_version, 6);
        assert_eq!(manifest.target_migration, MIGRATION_7_NAME);
        assert_eq!(manifest.source_digest, before.2);
    }

    #[test]
    fn v7_snapshot_barriers_and_stale_binding_execute_zero_v7_sql() {
        for barrier in [
            MigrationInjection::SnapshotBeforeBackup,
            MigrationInjection::SnapshotAfterBackup,
            MigrationInjection::SnapshotAfterVerification,
        ] {
            let root = TestStoreRoot::new();
            create_v6_fixture(&root);
            let before = FixtureManifestV1::capture("v7_snapshot_failure", &root.database_path());
            let mut counters = IoCounters::default();
            let error = open_store_at(root.path(), barrier, &mut counters)
                .err()
                .expect("snapshot rejection");
            assert_eq!(error.code, ErrorCode::MigrationSnapshotRequired);
            assert_eq!(counters.v7_sql_writes, 0);
            let after = FixtureManifestV1::capture("v7_snapshot_failure", &root.database_path());
            before.assert_byte_identical(&after);
        }

        let root = TestStoreRoot::new();
        create_v6_fixture(&root);
        let mut counters = IoCounters::default();
        let mut connection = open_read_write(&root.database_path(), &mut counters).unwrap();
        let snapshot = create_verified_migration_snapshot_v7(
            &connection,
            root.path(),
            MigrationInjection::None,
            &mut counters,
        )
        .unwrap();
        connection
            .execute("UPDATE store_metadata SET commit_seq=commit_seq+1", [])
            .unwrap();
        let error = migrate_v7(
            &mut connection,
            Some(&snapshot),
            MigrationInjection::None,
            &mut counters,
        )
        .unwrap_err();
        assert_eq!(error.code, ErrorCode::MigrationSnapshotRequired);
        assert_eq!(counters.v7_sql_writes, 0);
        assert_eq!(pragma_i64(&connection, "user_version").unwrap(), 6);
    }

    #[test]
    fn every_v7_statement_and_terminal_barrier_rolls_back_to_complete_v6() {
        let mut barriers: Vec<_> = (0..MIGRATION_7_STATEMENTS.len())
            .map(MigrationInjection::Migration7AfterStatement)
            .collect();
        barriers.extend([
            MigrationInjection::BeforeMigrationRow,
            MigrationInjection::BeforeUserVersion,
            MigrationInjection::BeforeCommit,
        ]);
        for barrier in barriers {
            let root = TestStoreRoot::new();
            create_v6_fixture(&root);
            let before = {
                let connection = Connection::open(root.database_path()).unwrap();
                (
                    read_metadata(&connection).unwrap(),
                    snapshot_counts(&connection).unwrap(),
                    v6_business_digest(&connection).unwrap(),
                )
            };
            let mut counters = IoCounters::default();
            let error = open_store_at(root.path(), barrier, &mut counters)
                .err()
                .expect("v7 barrier rejection");
            assert_eq!(error.code, ErrorCode::MigrationFailed, "{barrier:?}");
            let connection = Connection::open(root.database_path()).unwrap();
            assert_eq!(pragma_i64(&connection, "user_version").unwrap(), 6);
            assert!(!column_exists(&connection, "projects", "trashed_at").unwrap());
            assert!(!column_exists(&connection, "knowledge_cards", "trashed_at").unwrap());
            assert_eq!(read_metadata(&connection).unwrap(), before.0);
            assert_eq!(snapshot_counts(&connection).unwrap(), before.1);
            assert_eq!(v6_business_digest(&connection).unwrap(), before.2);
            assert_eq!(
                connection
                    .query_row(
                        "SELECT count(*) FROM schema_migrations WHERE version=7",
                        [],
                        |row| row.get::<_, i64>(0),
                    )
                    .unwrap(),
                0
            );
        }
    }

    #[test]
    fn v7_to_v8_creates_verified_snapshot_and_preserves_business_digest() {
        let root = TestStoreRoot::new();
        create_v7_fixture(&root);
        let before = {
            let connection = Connection::open(root.database_path()).unwrap();
            (
                read_metadata(&connection).unwrap(),
                snapshot_counts(&connection).unwrap(),
                v7_business_digest(&connection).unwrap(),
            )
        };

        let store = StoreBootstrap::open_for_test(&root).unwrap();
        assert_eq!(pragma_i64(&store.connection, "user_version").unwrap(), 8);
        assert_eq!(
            store
                .connection
                .query_row("SELECT count(*) FROM idea_attachments", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            0
        );
        let after_metadata = read_metadata(&store.connection).unwrap();
        assert_eq!(after_metadata.store_generation, before.0.store_generation);
        assert_eq!(after_metadata.commit_seq, before.0.commit_seq);
        assert_eq!(snapshot_counts(&store.connection).unwrap(), before.1);
        assert_eq!(v7_business_digest(&store.connection).unwrap(), before.2);

        let directory = root.path().join("migration-safety/0008");
        let manifests: Vec<_> = fs::read_dir(&directory)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .ends_with(".manifest.json")
            })
            .collect();
        assert_eq!(manifests.len(), 1);
        let manifest: MigrationSafetyManifestV1 =
            serde_json::from_slice(&fs::read(manifests[0].path()).unwrap()).unwrap();
        assert_eq!(manifest.state, "verified");
        assert_eq!(manifest.source_user_version, 7);
        assert_eq!(manifest.target_migration, MIGRATION_8_NAME);
        assert_eq!(manifest.source_digest, before.2);
    }

    #[test]
    fn v8_snapshot_failures_execute_zero_v8_sql_and_leave_v7_byte_identical() {
        for barrier in [
            MigrationInjection::SnapshotBeforeBackup,
            MigrationInjection::SnapshotAfterBackup,
            MigrationInjection::SnapshotAfterVerification,
        ] {
            let root = TestStoreRoot::new();
            create_v7_fixture(&root);
            let before = FixtureManifestV1::capture("v8_snapshot_failure", &root.database_path());
            let mut counters = IoCounters::default();
            let error = open_store_at(root.path(), barrier, &mut counters)
                .err()
                .expect("snapshot rejection");
            assert_eq!(error.code, ErrorCode::MigrationSnapshotRequired);
            assert_eq!(counters.v8_sql_writes, 0);
            let after = FixtureManifestV1::capture("v8_snapshot_failure", &root.database_path());
            before.assert_byte_identical(&after);
        }
    }

    #[test]
    fn every_v8_statement_and_terminal_barrier_rolls_back_to_complete_v7() {
        let mut barriers: Vec<_> = (0..MIGRATION_8_STATEMENTS.len())
            .map(MigrationInjection::Migration8AfterStatement)
            .collect();
        barriers.extend([
            MigrationInjection::BeforeMigrationRow,
            MigrationInjection::BeforeUserVersion,
            MigrationInjection::BeforeCommit,
        ]);
        for barrier in barriers {
            let root = TestStoreRoot::new();
            create_v7_fixture(&root);
            let before = {
                let connection = Connection::open(root.database_path()).unwrap();
                (
                    read_metadata(&connection).unwrap(),
                    snapshot_counts(&connection).unwrap(),
                    v7_business_digest(&connection).unwrap(),
                )
            };
            let mut counters = IoCounters::default();
            let error = open_store_at(root.path(), barrier, &mut counters)
                .err()
                .expect("v8 barrier rejection");
            assert_eq!(error.code, ErrorCode::MigrationFailed, "{barrier:?}");
            let connection = Connection::open(root.database_path()).unwrap();
            assert_eq!(pragma_i64(&connection, "user_version").unwrap(), 7);
            assert!(!table_exists(&connection, "idea_attachments"));
            assert_eq!(read_metadata(&connection).unwrap(), before.0);
            assert_eq!(snapshot_counts(&connection).unwrap(), before.1);
            assert_eq!(v7_business_digest(&connection).unwrap(), before.2);
            assert_eq!(
                connection
                    .query_row(
                        "SELECT count(*) FROM schema_migrations WHERE version=8",
                        [],
                        |row| row.get::<_, i64>(0),
                    )
                    .unwrap(),
                0
            );
        }
    }

    #[test]
    fn migration_4_preserves_existing_task_rows_byte_for_byte_logically() {
        let root = TestStoreRoot::new();
        create_v3_fixture(&root);
        let task_id = "30000000-0000-4000-8000-000000000099";
        {
            let connection = Connection::open(root.database_path()).unwrap();
            connection.execute(
                "INSERT INTO tasks (id,title,status,priority,next_action,version,created_at,updated_at) VALUES (?1,'既有验收任务','in_progress','normal','必须保留',3,'2026-08-30T00:00:00Z','2026-08-30T00:00:00Z')",
                [task_id],
            ).unwrap();
        }
        let before = {
            let connection = Connection::open(root.database_path()).unwrap();
            connection.query_row(
                "SELECT id,title,status,priority,next_action,version,created_at,updated_at FROM tasks WHERE id=?1",
                [task_id],
                |row| Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?,row.get::<_,String>(2)?,row.get::<_,String>(3)?,row.get::<_,String>(4)?,row.get::<_,i64>(5)?,row.get::<_,String>(6)?,row.get::<_,String>(7)?)),
            ).unwrap()
        };
        let store = StoreBootstrap::open_for_test(&root).unwrap();
        let after = store.connection.query_row(
            "SELECT id,title,status,priority,next_action,version,created_at,updated_at FROM tasks WHERE id=?1",
            [task_id],
            |row| Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?,row.get::<_,String>(2)?,row.get::<_,String>(3)?,row.get::<_,String>(4)?,row.get::<_,i64>(5)?,row.get::<_,String>(6)?,row.get::<_,String>(7)?)),
        ).unwrap();
        assert_eq!(before, after);
        assert_eq!(
            pragma_i64(&store.connection, "user_version").unwrap(),
            SCHEMA_VERSION
        );
    }

    #[test]
    fn protected_symlink_hardlink_and_lexical_roots_fail_before_sqlite_io() {
        let root = TestStoreRoot::new();
        let mut counters = IoCounters::default();
        let app_data_child = root.boundaries.app_data.join("child");
        fs::create_dir_all(&app_data_child).unwrap();
        let protected_candidates = [
            root.boundaries.app_data.clone(),
            root.boundaries.app_data.parent().unwrap().to_path_buf(),
            app_data_child,
            root.boundaries.user_home.clone(),
        ];
        for candidate in protected_candidates {
            let error = validate_test_root(
                &candidate,
                &root.boundaries.app_data,
                &root.boundaries.user_home,
                &mut counters,
            )
            .unwrap_err();
            assert_eq!(error.code, ErrorCode::UnsafeStoreRoot);
            assert_eq!(counters, IoCounters::default());
        }

        let unresolved_home = PathBuf::from("/Users/synthetic-d1-user");
        let unresolved_app_data = unresolved_home.join("Library/Application Support/workbench");
        let error = validate_test_root(
            &unresolved_app_data,
            &unresolved_app_data,
            &unresolved_home,
            &mut counters,
        )
        .unwrap_err();
        assert_eq!(error.code, ErrorCode::UnsafeStoreRoot);
        assert_eq!(counters, IoCounters::default());

        let lexical = root.path().join("child").join("..");
        let error = validate_test_root(
            &lexical,
            &root.boundaries.app_data,
            &root.boundaries.user_home,
            &mut counters,
        )
        .unwrap_err();
        assert_eq!(error.code, ErrorCode::UnsafeStoreRoot);
        assert_eq!(counters, IoCounters::default());

        #[cfg(unix)]
        {
            let link_parent = tempfile::tempdir().unwrap();
            let link = link_parent.path().join("linked-root");
            symlink(&root.boundaries.app_data, &link).unwrap();
            let error = validate_test_root(
                &link,
                &root.boundaries.app_data,
                &root.boundaries.user_home,
                &mut counters,
            )
            .unwrap_err();
            assert_eq!(error.code, ErrorCode::UnsafeStoreRoot);
            assert_eq!(counters, IoCounters::default());

            let nested = TestStoreRoot::new();
            symlink(&nested.boundaries.app_data, nested.path().join("data")).unwrap();
            let error = validate_test_root(
                nested.path(),
                &nested.boundaries.app_data,
                &nested.boundaries.user_home,
                &mut counters,
            )
            .unwrap_err();
            assert_eq!(error.code, ErrorCode::UnsafeStoreRoot);
            assert_eq!(counters, IoCounters::default());

            create_parent(&root);
            let mut file = File::create(root.database_path()).unwrap();
            file.write_all(b"synthetic-hardlink-fixture").unwrap();
            fs::hard_link(root.database_path(), root.path().join("second-link")).unwrap();
            let error = validate_test_root(
                root.path(),
                &root.boundaries.app_data,
                &root.boundaries.user_home,
                &mut counters,
            )
            .unwrap_err();
            assert_eq!(error.code, ErrorCode::UnsafeStoreRoot);
            assert_eq!(counters, IoCounters::default());
        }
    }

    #[test]
    fn worker_is_bounded_and_returns_one_authoritative_generation() {
        let root = TestStoreRoot::new();
        let mut guard_counters = IoCounters::default();
        validate_test_root(
            root.path(),
            &root.boundaries.app_data,
            &root.boundaries.user_home,
            &mut guard_counters,
        )
        .unwrap();
        let worker = StoreWorker::spawn(root.path().to_owned()).expect("worker");
        let first = worker.metadata().unwrap();
        let second = worker.metadata().unwrap();
        assert_eq!(first.store_generation, second.store_generation);
        assert_eq!(first.commit_seq, 0);
    }
}
