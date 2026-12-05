#![cfg(feature = "mcp-test-support")]
//! Independent BR01/03/11 evidence. Synthetic roots only; no production probes.
//! Written before the implementation freeze. Do not count as PASS until compiled/run.

use base64::{engine::general_purpose::STANDARD, Engine};
use rusqlite::{types::ValueRef, Connection, OpenFlags};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, path::Path};
use jisi_lib::{
    control::ControlStore,
    data::{
        detail::{DetailLink, TaskDetailPayload},
        domain::{
            CategoryKind, D2Service, OperationContext, Priority, TaskDraft, TaskStatus, TimePlan,
        },
        idea_attachments::UploadIdeaImageV1Request,
        ideas::{CaptureType, ConversionTargetType, IdeaPayload},
        knowledge::{KnowledgeLink, KnowledgePayload, KnowledgeRelation, KnowledgeRelationType},
        protection::{
            CreateManualBackupV1Request, DeleteBackupV1Request, GetBackupV1Request,
            ListBackupsV1Request,
        },
        store::{StoreBootstrap, APPLICATION_ID, SCHEMA_VERSION},
        ErrorCode,
    },
};

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;
// Explicit v8/format-v2 allowlist. Never derive the oracle table set from manifest.
const TABLES: &[(&str, &str)] = &[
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

fn id() -> String {
    uuid::Uuid::new_v4().to_string()
}
fn context(generation: &str) -> OperationContext {
    OperationContext {
        operation_id: id(),
        store_generation: generation.into(),
    }
}
fn readonly(path: &Path) -> Result<Connection> {
    Ok(Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?)
}
fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

#[derive(Clone, PartialEq)]
struct Ledger {
    generation: String,
    commit: i64,
    counts: BTreeMap<String, i64>,
    digest: String,
    rows: BTreeMap<String, Vec<Vec<Value>>>,
}
// No Debug: assertions do not dump table values (including synthetic receipts).
fn ledger(path: &Path) -> Result<Ledger> {
    let db = readonly(path)?;
    db.execute_batch("BEGIN")?;
    assert_eq!(
        db.query_row("PRAGMA application_id", [], |r| r.get::<_, i64>(0))?,
        APPLICATION_ID
    );
    assert_eq!(
        db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))?,
        SCHEMA_VERSION
    );
    let (generation, commit) = db.query_row(
        "SELECT store_generation,commit_seq FROM store_metadata WHERE id=1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let mut counts = BTreeMap::new();
    let mut all = BTreeMap::new();
    let mut hash = Sha256::new();
    for (table, count_key) in TABLES {
        let mut info = db.prepare(&format!("PRAGMA table_info({})", quoted(table)))?;
        let columns = info
            .query_map([], |r| Ok((r.get::<_, String>(1)?, r.get::<_, i64>(5)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        assert!(!columns.is_empty(), "required v8 table absent");
        let mut pk = columns.iter().filter(|(_, n)| *n > 0).collect::<Vec<_>>();
        pk.sort_by_key(|(_, n)| *n);
        assert!(!pk.is_empty(), "contract table lacks stable primary key");
        let order = pk
            .iter()
            .map(|(name, _)| quoted(name))
            .collect::<Vec<_>>()
            .join(",");
        hash.update(b"table\0");
        hash.update(table.as_bytes());
        hash.update(b"\0");
        for (name, _) in &columns {
            hash.update(b"column\0");
            hash.update(name.as_bytes());
            hash.update(b"\0");
        }
        let mut query = db.prepare(&format!("SELECT * FROM {} ORDER BY {order}", quoted(table)))?;
        let mut cursor = query.query([])?;
        let mut rows = Vec::new();
        while let Some(row) = cursor.next()? {
            hash.update(b"row\0");
            let mut values = Vec::new();
            for n in 0..columns.len() {
                values.push(match row.get_ref(n)? {
                    ValueRef::Null => {
                        hash.update(b"null\0");
                        json!(["null"])
                    }
                    ValueRef::Integer(v) => {
                        hash.update(b"integer\0");
                        hash.update(v.to_string().as_bytes());
                        hash.update(b"\0");
                        json!(["integer", v.to_string()])
                    }
                    ValueRef::Real(v) => {
                        hash.update(b"real\0");
                        hash.update(v.to_bits().to_be_bytes());
                        json!(["real", v.to_bits()])
                    }
                    ValueRef::Text(v) => {
                        hash.update(b"text\0");
                        hash.update((v.len() as u64).to_be_bytes());
                        hash.update(v);
                        json!(["text", STANDARD.encode(v)])
                    }
                    ValueRef::Blob(v) => {
                        hash.update(b"blob\0");
                        hash.update((v.len() as u64).to_be_bytes());
                        hash.update(v);
                        json!(["blob", STANDARD.encode(v)])
                    }
                });
            }
            rows.push(values);
        }
        counts.insert((*count_key).into(), rows.len() as i64);
        all.insert((*table).into(), rows);
    }
    db.execute_batch("COMMIT")?;
    Ok(Ledger {
        generation,
        commit,
        counts,
        digest: format!("{:x}", hash.finalize()),
        rows: all,
    })
}
fn checkpoint_ledger(root: &Path, history: &mut Vec<Ledger>) -> Result {
    let next = ledger(&root.join("data/workbench.sqlite3"))?;
    if let Some(previous) = history.last() {
        assert!(
            next.commit >= previous.commit,
            "commit ledger moved backwards"
        );
    }
    history.push(next);
    Ok(())
}
fn manual(
    service: &D2Service,
    generation: &str,
) -> Result<jisi_lib::data::protection::CreateManualBackupV1Result> {
    Ok(
        service.create_manual_backup_v1(&CreateManualBackupV1Request {
            schema_version: 1,
            operation_id: id(),
            store_generation: generation.into(),
        })?,
    )
}
fn verify_artifact(root: &Path, service: &D2Service, history: &[Ledger]) -> Result {
    let result = manual(service, &service.store_generation()?)?;
    assert_eq!(result.outcome, "committed");
    let artifact = root
        .join("protection/backups")
        .join(&result.backup.backup_id);
    let candidate = ledger(&artifact.join("business.sqlite3"))?;
    assert!(
        history.iter().any(|entry| entry == &candidate),
        "candidate is not a complete allowed commit ledger"
    );
    assert!(
        history.last().is_some_and(|entry| entry == &candidate),
        "quiescent backup must match the final complete ledger"
    );
    let manifest: Value = serde_json::from_slice(&std::fs::read(artifact.join("manifest.json"))?)?;
    assert_eq!(manifest["manifestVersion"], 2);
    assert_eq!(manifest["artifactFormatVersion"], 2);
    assert_eq!(manifest["applicationId"], APPLICATION_ID);
    assert_eq!(manifest["userVersion"], 8);
    assert_eq!(manifest["sourceStoreGeneration"], candidate.generation);
    assert_eq!(manifest["sourceCommitSeq"], candidate.commit);
    assert_eq!(manifest["businessDigest"], candidate.digest);
    assert_eq!(manifest["counts"], serde_json::to_value(&candidate.counts)?);
    assert_eq!(manifest["backupId"], result.backup.backup_id);
    assert_eq!(manifest["kind"], "manual");
    assert_eq!(manifest["purposeOperationId"], Value::Null);
    let bytes = std::fs::read(artifact.join("business.sqlite3"))?;
    assert_eq!(manifest["database"]["bytes"], bytes.len() as u64);
    assert_eq!(
        manifest["database"]["sha256"],
        format!("{:x}", Sha256::digest(&bytes))
    );
    let mut canonical = manifest.clone();
    canonical.as_object_mut().unwrap().remove("artifactDigest");
    assert_eq!(
        manifest["artifactDigest"],
        format!("{:x}", Sha256::digest(serde_json::to_vec(&canonical)?))
    );
    assert_eq!(
        manifest["artifactDigest"],
        result.backup.artifact_digest.unwrap()
    );
    assert_eq!(
        manifest["exclusions"],
        json!([
            "control_security_domain",
            "exports",
            "other_backups",
            "protection_catalog",
            "rebuildable_search_indexes_and_caches"
        ])
    );
    let names = std::fs::read_dir(&artifact)?
        .map(|e| e.map(|e| e.file_name().to_string_lossy().into_owned()))
        .collect::<std::io::Result<std::collections::BTreeSet<_>>>()?;
    let assets = manifest["assets"]
        .as_array()
        .ok_or("manifest assets absent")?;
    let mut expected_names =
        std::collections::BTreeSet::from(["business.sqlite3".into(), "manifest.json".into()]);
    if !assets.is_empty() {
        expected_names.insert("assets".into());
    }
    assert_eq!(names, expected_names);
    let mut asset_keys = std::collections::BTreeSet::new();
    let candidate_db = readonly(&artifact.join("business.sqlite3"))?;
    let mut attachment_query = candidate_db.prepare(
        "SELECT DISTINCT object_key,byte_length,asset_digest FROM idea_attachments ORDER BY object_key",
    )?;
    let attachment_rows = attachment_query
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut referenced_keys = std::collections::BTreeSet::new();
    let mut referenced_assets = Vec::new();
    for (key, bytes, digest) in attachment_rows {
        assert!(bytes > 0, "candidate attachment has invalid byte length");
        assert!(
            referenced_keys.insert(key.clone()),
            "candidate has conflicting descriptors for one object key"
        );
        referenced_assets.push(json!({"objectKey": key, "bytes": bytes, "sha256": digest}));
    }
    assert_eq!(
        *assets, referenced_assets,
        "manifest must equal the complete ordered candidate attachment descriptor set"
    );
    for asset in assets {
        let key = asset["objectKey"].as_str().ok_or("asset key absent")?;
        assert!(
            asset_keys.insert(key.to_owned()),
            "duplicate asset descriptor"
        );
        let path = artifact.join("assets/ideas").join(key);
        let metadata = std::fs::symlink_metadata(&path)?;
        assert!(metadata.is_file() && !metadata.file_type().is_symlink());
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(metadata.nlink(), 1);
        }
        let payload = std::fs::read(path)?;
        assert_eq!(asset["bytes"], payload.len() as u64);
        assert_eq!(asset["sha256"], format!("{:x}", Sha256::digest(payload)));
    }
    if !asset_keys.is_empty() {
        let actual_keys = std::fs::read_dir(artifact.join("assets/ideas"))?
            .map(|e| e.map(|e| e.file_name().to_string_lossy().into_owned()))
            .collect::<std::io::Result<std::collections::BTreeSet<_>>>()?;
        assert_eq!(actual_keys, asset_keys);
    }
    for excluded in [
        "credentials",
        "audit_entries",
        "protection_operations",
        "backup_artifacts",
        "maintenance_sessions",
    ] {
        assert_eq!(
            candidate_db.query_row(
                "SELECT count(*) FROM sqlite_schema WHERE type='table' AND name=?1",
                [excluded],
                |r| r.get::<_, i64>(0)
            )?,
            0
        );
    }
    let get = service.get_backup_v1(&GetBackupV1Request {
        schema_version: 1,
        backup_id: result.backup.backup_id,
    })?;
    assert_eq!(
        get.business_digest.as_deref(),
        Some(candidate.digest.as_str())
    );
    assert_eq!(get.counts, Some(candidate.counts));
    Ok(())
}

#[test]
fn br01_empty_v8_manual_matches_complete_ledger() -> Result {
    let root = tempfile::tempdir()?.keep().canonicalize()?;
    eprintln!("BR01 empty retained synthetic root: {}", root.display());
    let service = StoreBootstrap::open_for_mcp_test(&root)?;
    let mut history = Vec::new();
    checkpoint_ledger(&root, &mut history)?;
    verify_artifact(&root, &service, &history)
}

#[test]
fn br01_all_objects_drafts_receipts_relations_trash_v8_ledger() -> Result {
    let root = tempfile::tempdir()?.keep().canonicalize()?;
    eprintln!("BR01 rich retained synthetic root: {}", root.display());
    let _control = ControlStore::open_test_root(&root)?;
    let mut service = StoreBootstrap::open_for_mcp_test(&root)?;
    let generation = service.store_generation()?;
    let mut history = Vec::new();
    checkpoint_ledger(&root, &mut history)?;
    let project = id();
    let area = id();
    let task_type = id();
    let task = id();
    macro_rules! committed {
        ($action:expr) => {{
            $action?;
            checkpoint_ledger(&root, &mut history)?;
        }};
    }
    committed!(service.create_project(&context(&generation), &project, "BR01 project", 0, 1));
    committed!(service.create_category(
        &context(&generation),
        CategoryKind::Area,
        &area,
        "BR01 area",
        0,
        1
    ));
    committed!(service.create_category(
        &context(&generation),
        CategoryKind::TaskType,
        &task_type,
        "BR01 type",
        0,
        1
    ));
    committed!(service.create_task(
        &context(&generation),
        &TaskDraft {
            id: task.clone(),
            title: "BR01 task".into(),
            status: TaskStatus::Todo,
            priority: Priority::Normal,
            time_plan: TimePlan::default(),
            next_action: Some("BR01 next action".into()),
            project_id: Some(project.clone()),
            area_id: Some(area),
            task_type_id: Some(task_type)
        }
    ));
    let payload = TaskDetailPayload {
        notes: "BR01 detail".into(),
        links: vec![DetailLink {
            id: id(),
            label: Some("synthetic link".into()),
            url: "https://example.invalid/task".into(),
        }],
    };
    let draft = id();
    committed!(service.save_durable_draft(&context(&generation), &draft, &task, None, 0, &payload));
    let detail_op = context(&generation);
    committed!(service.prepare_detail_save(&detail_op, &draft, 1, &task, 0, &payload));
    committed!(service.commit_detail_save(&detail_op, &draft, &task, 0, &payload));
    committed!(service.save_durable_draft(&context(&generation), &id(), &task, None, 1, &payload));
    let capture = id();
    let captured = id();
    let next_capture = id();
    committed!(service.save_capture_draft(
        &context(&generation),
        &capture,
        None,
        Some(CaptureType::Idea),
        "BR01 capture committed"
    ));
    let capture_operation = context(&generation);
    let capture_result = service.commit_capture_reliable(
        &capture_operation,
        &capture,
        1,
        CaptureType::Idea,
        "BR01 capture committed",
        &captured,
        &next_capture,
    )?;
    checkpoint_ledger(&root, &mut history)?;
    assert_eq!(capture_result.capture_id, capture);
    assert_eq!(capture_result.operation_id, capture_operation.operation_id);
    assert_eq!(capture_result.target_id, captured);
    assert!(!capture_result.replayed);
    assert!(
        service.get_capture_draft()?.is_none(),
        "matched committed draft must be removed"
    );
    let capture_db = readonly(&root.join("data/workbench.sqlite3"))?;
    assert_eq!(
        capture_db.query_row(
            "SELECT count(*) FROM capture_drafts WHERE capture_id=?1",
            [&capture],
            |r| r.get::<_, i64>(0)
        )?,
        0
    );
    assert_eq!(capture_db.query_row("SELECT count(*) FROM capture_commits WHERE capture_id=?1 AND operation_id=?2 AND idea_id=?3 AND target_type='idea'", rusqlite::params![capture, capture_operation.operation_id, captured], |r| r.get::<_, i64>(0))?, 1);
    committed!(service.save_capture_draft(
        &context(&generation),
        &next_capture,
        None,
        Some(CaptureType::Task),
        "BR01 durable capture draft"
    ));
    committed!(service.convert_idea(
        &context(&generation),
        &captured,
        1,
        &id(),
        ConversionTargetType::Task,
        &id(),
        "BR01 converted task",
        "BR01 conversion body",
        &[]
    ));
    let image = service.upload_idea_image_v1(&UploadIdeaImageV1Request {
        schema_version: 1, mime_type: "image/png".into(),
        data_base64: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+a2ioAAAAASUVORK5CYII=".into(),
        width: 1, height: 1,
    })?;
    committed!(service.create_idea_with_image_v1(
        &context(&generation),
        &id(),
        &id(),
        &IdeaPayload {
            title: "BR01 attached idea".into(),
            notes: "BR01 attachment relation".into(),
            tags: vec![]
        },
        &image
    ));
    let idea = id();
    committed!(service.create_idea(
        &context(&generation),
        &idea,
        &IdeaPayload {
            title: "BR01 trash idea".into(),
            notes: "BR01 notes".into(),
            tags: vec!["BR01 tag".into()]
        }
    ));
    committed!(service.move_idea_to_trash(&context(&generation), &idea, 1));
    let knowledge = id();
    let knowledge_draft = id();
    let knowledge_payload = KnowledgePayload {
        title: "BR01 card".into(),
        body: "BR01 card body".into(),
        links: vec![KnowledgeLink {
            id: id(),
            label: None,
            url: "https://example.invalid/card".into(),
        }],
        tags: vec!["BR01 knowledge tag".into()],
        relations: vec![
            KnowledgeRelation {
                id: id(),
                target_type: KnowledgeRelationType::Task,
                target_id: task,
            },
            KnowledgeRelation {
                id: id(),
                target_type: KnowledgeRelationType::Project,
                target_id: project,
            },
        ],
    };
    committed!(service.save_knowledge_draft(
        &context(&generation),
        &knowledge_draft,
        &knowledge,
        None,
        0,
        &knowledge_payload
    ));
    let knowledge_op = context(&generation);
    committed!(service.prepare_knowledge_save(
        &knowledge_op,
        &knowledge_draft,
        1,
        &knowledge,
        0,
        &knowledge_payload
    ));
    committed!(service.commit_knowledge_save(
        &knowledge_op,
        &knowledge_draft,
        &knowledge,
        0,
        &knowledge_payload
    ));
    committed!(service.save_knowledge_draft(
        &context(&generation),
        &id(),
        &knowledge,
        None,
        1,
        &knowledge_payload
    ));
    assert_eq!(history.last().unwrap().counts.len(), 24);
    for name in [
        "projects",
        "areas",
        "taskTypes",
        "tasks",
        "taskDetails",
        "taskDetailLinks",
        "durableDrafts",
        "captureDrafts",
        "captureCommits",
        "ideas",
        "ideaTags",
        "ideaConversions",
        "ideaAttachments",
        "knowledgeCards",
        "knowledgeCardLinks",
        "knowledgeCardRelations",
        "knowledgeCardTags",
        "knowledgeDrafts",
        "commandReceipts",
        "collectionRevisions",
    ] {
        assert!(
            history.last().unwrap().counts[name] > 0,
            "rich fixture omitted required object family"
        );
    }
    let db = readonly(&root.join("data/workbench.sqlite3"))?;
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM ideas WHERE id=?1 AND trashed_at IS NOT NULL",
            [&idea],
            |r| r.get::<_, i64>(0)
        )?,
        1
    );
    verify_artifact(&root, &service, &history)
}

#[test]
fn br11_limit_pages_exact_get_and_catalog_create_delete_resync() -> Result {
    let root = tempfile::tempdir()?.keep().canonicalize()?;
    eprintln!("BR11 retained synthetic root: {}", root.display());
    let service = StoreBootstrap::open_for_mcp_test(&root)?;
    let generation = service.store_generation()?;
    let mut expected = Vec::new();
    for _ in 0..9 {
        expected.push(manual(&service, &generation)?.backup);
    }
    expected.sort_by(|a, b| {
        b.catalog_sequence
            .cmp(&a.catalog_sequence)
            .then(a.backup_id.cmp(&b.backup_id))
    });
    let list = |cursor| {
        service.list_backups_v1(&ListBackupsV1Request {
            schema_version: 1,
            filter: "all".into(),
            cursor,
            limit: 3,
        })
    };
    let first = list(None)?;
    let create_cursor = first
        .next_cursor
        .clone()
        .ok_or("missing first page cursor")?;
    let mut actual = first.items;
    let mut cursor = Some(create_cursor.clone());
    let mut pages = 1;
    while let Some(token) = cursor {
        let page = list(Some(token))?;
        assert_eq!(page.catalog_version, first.catalog_version);
        assert!(page.items.len() <= 3);
        actual.extend(page.items);
        cursor = page.next_cursor;
        pages += 1;
    }
    assert_eq!(pages, 3);
    assert_eq!(actual, expected);
    for summary in &actual {
        assert_eq!(
            service
                .get_backup_v1(&GetBackupV1Request {
                    schema_version: 1,
                    backup_id: summary.backup_id.clone()
                })?
                .summary,
            *summary
        );
    }
    let added = manual(&service, &generation)?.backup;
    assert_eq!(
        list(Some(create_cursor)).unwrap_err().code,
        ErrorCode::ResyncRequired
    );
    let delete_cursor = list(None)?.next_cursor.ok_or("missing deletion cursor")?;
    service.delete_backup_v1(&DeleteBackupV1Request {
        schema_version: 1,
        operation_id: id(),
        backup_id: added.backup_id.clone(),
        artifact_digest: added.artifact_digest.ok_or("new backup lacks digest")?,
    })?;
    assert_eq!(
        list(Some(delete_cursor)).unwrap_err().code,
        ErrorCode::ResyncRequired
    );
    Ok(())
}

#[test]
fn br03_wal_committed_snapshot_and_main_copy_negative() -> Result {
    let root = tempfile::tempdir()?.keep().canonicalize()?;
    eprintln!("BR03 retained synthetic root: {}", root.display());
    let mut service = StoreBootstrap::open_for_mcp_test(&root)?;
    let generation = service.store_generation()?;
    let path = root.join("data/workbench.sqlite3");
    let reader = readonly(&path)?;
    reader.execute_batch("BEGIN")?;
    let _: i64 = reader.query_row(
        "SELECT commit_seq FROM store_metadata WHERE id=1",
        [],
        |r| r.get(0),
    )?;
    let sentinel = id();
    service.create_project(
        &context(&generation),
        &sentinel,
        "BR03 committed WAL-only sentinel",
        0,
        1,
    )?;
    assert!(std::fs::metadata(root.join("data/workbench.sqlite3-wal"))?.len() > 0);
    let expected = ledger(&path)?;
    let copied = root.join("main-copy-negative.sqlite3");
    std::fs::copy(&path, &copied)?;
    // A main-only copy is never submitted/registered as a managed artifact.
    // It may be structurally readable; it must not match the committed WAL ledger.
    assert!(
        ledger(&copied).map(|copy| copy != expected).unwrap_or(true),
        "main-only copy incorrectly contains the complete committed WAL snapshot"
    );
    verify_artifact(&root, &service, &[expected])?;
    reader.execute_batch("ROLLBACK")?;
    Ok(())
}

#[test]
fn br01_v8_missing_required_data_issues_cannot_publish_available() -> Result {
    // Deliberately damaged synthetic fixture, not a production schema migration.
    // data_issues has no inbound FK; user_version/generation/migration ledger are
    // retained to distinguish a missing required table from normal identity errors.
    let root = tempfile::tempdir()?.keep().canonicalize()?;
    eprintln!(
        "BR01 missing-table retained synthetic root: {}",
        root.display()
    );
    let service = StoreBootstrap::open_for_mcp_test(&root)?;
    let generation = service.store_generation()?;
    let path = root.join("data/workbench.sqlite3");
    let migrations = |db: &Connection| -> Result<Vec<(i64, String, String)>> {
        let mut statement =
            db.prepare("SELECT version,name,checksum FROM schema_migrations ORDER BY version")?;
        let rows = statement
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    };
    let before = migrations(&readonly(&path)?)?;
    let damaged = Connection::open_with_flags(
        &path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    damaged.execute_batch("DROP TABLE data_issues")?;
    damaged.close().map_err(|(_, error)| error)?;
    let db = readonly(&path)?;
    assert_eq!(migrations(&db)?, before);
    assert_eq!(
        db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))?,
        8
    );
    assert_eq!(
        db.query_row(
            "SELECT store_generation FROM store_metadata WHERE id=1",
            [],
            |r| r.get::<_, String>(0)
        )?,
        generation
    );
    assert_eq!(
        db.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| r
            .get::<_, i64>(
            0
        ))?,
        0
    );
    let rejected = manual(&service, &generation);
    assert!(
        rejected.is_err(),
        "v8 backup accepted a missing required contract table"
    );
    let protection_path = root.join("protection/protection.sqlite3");
    if protection_path.try_exists()? {
        let protection = readonly(&protection_path)?;
        assert_eq!(protection.query_row("SELECT count(*) FROM backup_artifacts WHERE validation_status='verified' AND storage_state='available'", [], |r| r.get::<_, i64>(0))?, 0);
    }
    Ok(())
}
