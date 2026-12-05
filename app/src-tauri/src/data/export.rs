use super::domain::D2Service;
use super::error::{ErrorCode, WorkbenchError};
use base64::{engine::general_purpose::STANDARD as BASE64, Engine};
use rusqlite::{params, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::{
    ffi::CString,
    os::fd::{AsRawFd, FromRawFd},
    os::unix::fs::OpenOptionsExt,
};
use time::{format_description::well_known::Rfc3339, macros::format_description, OffsetDateTime};
use uuid::{Uuid, Version};

const PRODUCT_ID: &str = "com.jisi.workbench";
const SCHEMA_VERSION: i64 = 8;
const TASK_DTO_VERSION: i64 = 2;
const MANIFEST_VERSION: i64 = 1;
const EXPORT_FORMAT_VERSION: i64 = 1;
const MAX_CHUNK: usize = 256 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PortableExportFormat {
    Json,
    Csv,
    Markdown,
}

impl PortableExportFormat {
    fn layout(self) -> &'static str {
        match self {
            Self::Json => "single_json_v1",
            Self::Csv => "csv_relational_v1",
            Self::Markdown => "single_markdown_v1",
        }
    }
    fn encoding(self) -> &'static str {
        if self == Self::Csv {
            "utf-8-bom"
        } else {
            "utf-8"
        }
    }
    fn newline(self) -> &'static str {
        if self == Self::Csv {
            "crlf"
        } else {
            "lf"
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreatePortableExportV1Request {
    pub schema_version: i64,
    pub format: PortableExportFormat,
    pub store_generation: String,
    pub operation_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExportFileV1 {
    pub name: String,
    pub media_type: String,
    pub bytes: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DraftCountsV1 {
    pub editing: i64,
    pub pending: i64,
    pub reconcile_required: i64,
    pub total: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DraftSummaryV1 {
    pub task_detail: DraftCountsV1,
    pub knowledge: DraftCountsV1,
    pub capture: DraftCountsV1,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreatePortableExportV1Result {
    pub operation_id: String,
    pub outcome: String,
    pub export_id: String,
    pub format: PortableExportFormat,
    pub store_generation: String,
    pub snapshot_boundary: i64,
    pub artifact_digest: String,
    pub files: Vec<ExportFileV1>,
    pub draft_summary: DraftSummaryV1,
    pub replayed: bool,
    pub warning: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GetPortableExportV1Request {
    pub schema_version: i64,
    pub export_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExportSourceV1 {
    pub schema_version: i64,
    pub task_dto_version: i64,
    pub store_generation: String,
    pub snapshot_boundary: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GetPortableExportV1Result {
    pub export_id: String,
    pub status: String,
    pub format: Option<PortableExportFormat>,
    pub created_at: Option<String>,
    pub source: Option<ExportSourceV1>,
    pub counts: Option<BTreeMap<String, i64>>,
    pub draft_summary: Option<DraftSummaryV1>,
    pub artifact_digest: Option<String>,
    pub files: Vec<ExportFileV1>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReadPortableExportFileV1Request {
    pub schema_version: i64,
    pub export_id: String,
    pub file_key: String,
    pub cursor: u64,
    pub limit: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ReadPortableExportFileV1Result {
    pub export_id: String,
    pub file_key: String,
    pub cursor: u64,
    pub data_base64: String,
    pub next_cursor: Option<u64>,
    pub eof: bool,
    pub file_sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SavePortableExportCopyV1Request {
    pub schema_version: i64,
    pub operation_id: String,
    pub export_id: String,
    pub mode: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SavePortableExportCopyV1Result {
    pub operation_id: String,
    pub export_id: String,
    pub mode: String,
    pub outcome: String,
    pub artifact_digest: Option<String>,
    pub file_count: usize,
    pub target_mutation_count: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct SourceFull {
    product_id: &'static str,
    app_version: String,
    schema_version: i64,
    task_dto_version: i64,
    store_generation: String,
    snapshot_boundary: i64,
}
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct RefV1 {
    id: String,
    name: Option<String>,
    availability: String,
}
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct LinkV1 {
    id: String,
    label: Option<String>,
    url: String,
    sort_order: i64,
    created_at: String,
    updated_at: String,
}
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct TagV1 {
    tag: String,
    sort_order: i64,
    created_at: String,
    updated_at: String,
}
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ProjectV1 {
    id: String,
    name: String,
    lifecycle: String,
    sort_order: Option<i64>,
    last_active_sort_order: Option<i64>,
    version: i64,
    created_at: String,
    updated_at: String,
    archived_at: Option<String>,
    retired_at: Option<String>,
    trashed_at: Option<String>,
    pre_trash_archived_at: Option<String>,
    pre_trash_sort_order: Option<i64>,
}
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct CategoryV1 {
    id: String,
    name: String,
    lifecycle: String,
    sort_order: Option<i64>,
    version: i64,
    created_at: String,
    updated_at: String,
    retired_at: Option<String>,
}
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct TimePlanV1 {
    kind: String,
    date: Option<String>,
}
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct DetailV1 {
    version: i64,
    notes: String,
    created_at: String,
    updated_at: String,
    links: Vec<LinkV1>,
}
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct TaskV1 {
    id: String,
    title: String,
    status: Option<String>,
    priority: Option<String>,
    time_plan: TimePlanV1,
    next_action: Option<String>,
    project_ref: Option<RefV1>,
    area_ref: Option<RefV1>,
    task_type_ref: Option<RefV1>,
    is_current: bool,
    version: i64,
    repair_fields: Vec<String>,
    created_at: String,
    updated_at: String,
    completed_at: Option<String>,
    archived_at: Option<String>,
    trashed_at: Option<String>,
    detail: Option<DetailV1>,
}
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct IdeaV1 {
    id: String,
    title: String,
    notes: String,
    status: String,
    pre_archive_status: Option<String>,
    version: i64,
    created_at: String,
    updated_at: String,
    processed_at: Option<String>,
    archived_at: Option<String>,
    trashed_at: Option<String>,
    tags: Vec<TagV1>,
    image: Option<IdeaImageExportV1>,
}
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct IdeaImageExportV1 {
    attachment_id: String,
    asset_digest: String,
    file_name: String,
    mime_type: String,
    byte_length: i64,
    width: i64,
    height: i64,
}
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct KnowledgeV1 {
    id: String,
    title: String,
    body: String,
    lifecycle: String,
    version: i64,
    created_at: String,
    updated_at: String,
    archived_at: Option<String>,
    trashed_at: Option<String>,
    links: Vec<LinkV1>,
    tags: Vec<TagV1>,
}
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct IdeaConversionV1 {
    id: String,
    idea_id: String,
    target_type: String,
    target_id: String,
    target_title: Option<String>,
    target_availability: String,
    source_title_snapshot: String,
    source_notes_snapshot: String,
    created_at: String,
}
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct KnowledgeRelationV1 {
    id: String,
    knowledge_card_id: String,
    target_type: String,
    target_id: String,
    target_title: Option<String>,
    target_availability: String,
    sort_order: i64,
    created_at: String,
    updated_at: String,
}
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct CaptureSourceV1 {
    capture_id: String,
    target_type: String,
    target_id: String,
    target_title: Option<String>,
    target_availability: String,
    committed_at: String,
}
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct RelationshipsV1 {
    capture_sources: Vec<CaptureSourceV1>,
    idea_conversions: Vec<IdeaConversionV1>,
    knowledge_relations: Vec<KnowledgeRelationV1>,
}
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct DataV1 {
    projects: Vec<ProjectV1>,
    areas: Vec<CategoryV1>,
    task_types: Vec<CategoryV1>,
    tasks: Vec<TaskV1>,
    ideas: Vec<IdeaV1>,
    knowledge_cards: Vec<KnowledgeV1>,
    relationships: RelationshipsV1,
}
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ExportDocumentV1 {
    export_format_version: i64,
    source: SourceFull,
    summary: BTreeMap<String, i64>,
    draft_summary: DraftSummaryV1,
    data: DataV1,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BindingV2 {
    app_version: String,
    binding_version: i64,
    created_at: String,
    encoding: String,
    export_format_version: i64,
    format: PortableExportFormat,
    manifest_version: i64,
    newline: String,
    payload_layout: String,
    product_id: String,
    renderer_profile: String,
    schema_version: i64,
    snapshot_boundary: i64,
    store_generation: String,
    task_dto_version: i64,
}

struct RenderedFile {
    name: String,
    media_type: String,
    bytes: Vec<u8>,
}
struct BuiltExport {
    files: Vec<RenderedFile>,
    descriptors: Vec<ExportFileV1>,
    drafts: DraftSummaryV1,
    artifact_digest: String,
    manifest: Vec<u8>,
}

struct ValidatedExport {
    result: GetPortableExportV1Result,
    directory: File,
    identities: BTreeMap<String, (u64, u64)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExportInjection {
    None,
    AfterPrepared,
    BeforeFinalRename,
    BeforeFinalRenameUnknown,
    AfterFinalRename,
    AfterRootSync,
    BeforeReceipt,
}

struct ExportReceiptRow {
    actor_id: String,
    capability: String,
    target_type: Option<String>,
    target_id: Option<String>,
    binding_text: String,
    payload_digest: String,
    outcome: String,
    result: Option<String>,
    error: Option<String>,
    commit_seq: Option<i64>,
    prepared_at: String,
    finished_at: Option<String>,
}

impl D2Service {
    #[cfg(feature = "mcp-test-support")]
    pub fn seed_portable_export_probe_v1(
        &mut self,
        card_id: &str,
        body: &str,
    ) -> Result<(), WorkbenchError> {
        validate_id(1, card_id)?;
        let now = timestamp()?;
        let tx = self
            .store
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage)?;
        tx.execute("INSERT INTO knowledge_cards(id,title,body,archived_at,version,created_at,updated_at,trashed_at) VALUES(?1,'MCP export probe',?2,NULL,1,?3,?3,NULL)", params![card_id, body, now]).map_err(storage)?;
        tx.execute(
            "UPDATE store_metadata SET commit_seq=commit_seq+1,updated_at=?1 WHERE id=1",
            [&now],
        )
        .map_err(storage)?;
        tx.commit().map_err(storage)
    }

    pub fn create_portable_export_v1(
        &mut self,
        request: &CreatePortableExportV1Request,
    ) -> Result<CreatePortableExportV1Result, WorkbenchError> {
        self.create_portable_export_v1_for_actor(request, "local_ui")
    }

    pub fn create_portable_export_v1_for_actor(
        &mut self,
        request: &CreatePortableExportV1Request,
        actor: &str,
    ) -> Result<CreatePortableExportV1Result, WorkbenchError> {
        self.create_portable_export_v1_inner(request, actor, configured_export_injection())
    }

    fn create_portable_export_v1_inner(
        &mut self,
        request: &CreatePortableExportV1Request,
        actor: &str,
        injection: ExportInjection,
    ) -> Result<CreatePortableExportV1Result, WorkbenchError> {
        validate_create(request)?;
        if actor.is_empty() || actor.len() > 128 {
            return Err(err(
                ErrorCode::ValidationFailed,
                "actor identity is invalid",
            ));
        }
        let request_value = json!({"format":request.format,"operationId":request.operation_id,"schemaVersion":1,"storeGeneration":request.store_generation});
        let request_digest = canonical_digest(&request_value)?;
        let existing: Option<ExportReceiptRow> = self.store.connection.query_row(
            "SELECT actor_id,capability,target_type,target_id,precondition_canonical,payload_digest,outcome,result_canonical,error_code,commit_seq,prepared_at,finished_at FROM command_receipts WHERE operation_id=?1",
            [&request.operation_id], |r| Ok(ExportReceiptRow { actor_id:r.get(0)?,capability:r.get(1)?,target_type:r.get(2)?,target_id:r.get(3)?,binding_text:r.get(4)?,payload_digest:r.get(5)?,outcome:r.get(6)?,result:r.get(7)?,error:r.get(8)?,commit_seq:r.get(9)?,prepared_at:r.get(10)?,finished_at:r.get(11)? })).optional().map_err(storage)?;
        if let Some(row) = existing {
            let export_id = row.target_id.as_deref().ok_or_else(|| {
                err(
                    ErrorCode::OperationConflict,
                    "export receipt target is missing",
                )
            })?;
            if row.actor_id.is_empty()
                || row.actor_id.len() > 128
                || row.capability != "CreatePortableExportV1"
                || row.target_type.as_deref() != Some("portable_export")
                || canonical_uuid(export_id).is_none()
                || row.payload_digest != request_digest
            {
                return Err(err(
                    ErrorCode::OperationConflict,
                    "export receipt identity differs",
                ));
            }
            let binding: BindingV2 = serde_json::from_str(&row.binding_text)
                .map_err(|_| err(ErrorCode::OperationConflict, "export binding is invalid"))?;
            validate_binding(&binding, request)?;
            if binding.created_at != row.prepared_at
                || canonical_string(&serde_json::to_value(&binding).map_err(serialization)?)?
                    != row.binding_text
                || !receipt_columns_valid(&row, &binding)
            {
                return Err(err(
                    ErrorCode::OperationConflict,
                    "export receipt columns are invalid",
                ));
            }
            if row.outcome == "committed" {
                let mut value: CreatePortableExportV1Result =
                    serde_json::from_str(row.result.as_deref().ok_or_else(|| {
                        err(
                            ErrorCode::ExportArtifactCorrupt,
                            "committed export result is missing",
                        )
                    })?)
                    .map_err(|_| {
                        err(
                            ErrorCode::ExportArtifactCorrupt,
                            "committed export result is invalid",
                        )
                    })?;
                if value.operation_id != request.operation_id
                    || value.export_id != export_id
                    || value.format != binding.format
                    || value.store_generation != binding.store_generation
                    || value.snapshot_boundary != binding.snapshot_boundary
                    || value.outcome != "committed"
                {
                    return Err(err(
                        ErrorCode::OperationConflict,
                        "committed export result differs from binding",
                    ));
                }
                let artifact = read_manifest(&self.store.root, export_id).map_err(|_| {
                    err(
                        ErrorCode::ExportArtifactCorrupt,
                        "committed export artifact is missing or corrupt",
                    )
                })?;
                if artifact.result.status != "available"
                    || artifact.result.format != Some(value.format)
                    || artifact.result.artifact_digest.as_deref()
                        != Some(value.artifact_digest.as_str())
                    || artifact.result.files != value.files
                    || artifact.result.draft_summary.as_ref() != Some(&value.draft_summary)
                {
                    return Err(err(
                        ErrorCode::ExportArtifactCorrupt,
                        "committed export artifact differs from receipt",
                    ));
                }
                value.replayed = true;
                return Ok(value);
            }
            if row.outcome == "explicit_failed" {
                return Err(error_from_code(
                    row.error.as_deref().unwrap_or("storage_unavailable"),
                ));
            }
            return self.resume_prepared_export(request, &export_id, &binding, injection, true);
        }
        let tx = self
            .store
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage)?;
        let metadata: (String, i64) = tx
            .query_row(
                "SELECT store_generation,commit_seq FROM store_metadata WHERE id=1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(storage)?;
        if metadata.0 != request.store_generation {
            return Err(err(
                ErrorCode::StoreGenerationMismatch,
                "store generation differs",
            ));
        }
        let export_id = Uuid::new_v4().hyphenated().to_string();
        let created_at = timestamp()?;
        let binding = BindingV2 {
            app_version: env!("CARGO_PKG_VERSION").into(),
            binding_version: 2,
            created_at,
            encoding: request.format.encoding().into(),
            export_format_version: 1,
            format: request.format,
            manifest_version: 1,
            newline: request.format.newline().into(),
            payload_layout: request.format.layout().into(),
            product_id: PRODUCT_ID.into(),
            renderer_profile: "portable_export_v1".into(),
            schema_version: SCHEMA_VERSION,
            snapshot_boundary: metadata.1,
            store_generation: metadata.0,
            task_dto_version: 2,
        };
        let binding_text =
            canonical_string(&serde_json::to_value(&binding).map_err(serialization)?)?;
        tx.execute("INSERT INTO command_receipts(operation_id,actor_id,capability,target_type,target_id,precondition_canonical,payload_digest,outcome,result_canonical,error_code,commit_seq,prepared_at,finished_at) VALUES(?1,?2,'CreatePortableExportV1','portable_export',?3,?4,?5,'prepared',NULL,NULL,NULL,?6,NULL)",params![request.operation_id,actor,export_id,binding_text,request_digest,binding.created_at]).map_err(storage)?;
        tx.commit().map_err(storage)?;
        if injection == ExportInjection::AfterPrepared {
            return Err(err(
                ErrorCode::ResultUnknown,
                "export remains prepared after interrupted response",
            ));
        }
        self.resume_prepared_export(request, &export_id, &binding, injection, false)
    }

    fn resume_prepared_export(
        &mut self,
        request: &CreatePortableExportV1Request,
        export_id: &str,
        binding: &BindingV2,
        injection: ExportInjection,
        resuming: bool,
    ) -> Result<CreatePortableExportV1Result, WorkbenchError> {
        let final_dir = export_root(&self.store.root).join(export_id);
        if final_dir.exists() {
            let got = self.get_portable_export_v1(&GetPortableExportV1Request {
                schema_version: 1,
                export_id: export_id.into(),
            })?;
            if got.status != "available" {
                return Err(err(
                    ErrorCode::ExportArtifactCorrupt,
                    "prepared export artifact is corrupt",
                ));
            }
            let result = CreatePortableExportV1Result {
                operation_id: request.operation_id.clone(),
                outcome: "committed".into(),
                export_id: export_id.into(),
                format: got.format.unwrap(),
                store_generation: binding.store_generation.clone(),
                snapshot_boundary: binding.snapshot_boundary,
                artifact_digest: got.artifact_digest.unwrap(),
                files: got.files,
                draft_summary: got.draft_summary.unwrap(),
                replayed: true,
                warning: "not_restorable".into(),
            };
            self.commit_export_receipt(&result, binding)?;
            return Ok(result);
        }
        let exports = export_root(&self.store.root);
        let staging = exports
            .join(".staging")
            .join(format!("{}-{export_id}", request.operation_id));
        if staging.exists() {
            let staged = open_directory_nofollow(&staging)
                .and_then(|directory| validate_opened_manifest(directory, export_id));
            if let Ok(staged) = staged {
                let got = staged.result;
                let source = got.source.as_ref();
                if got.format == Some(binding.format)
                    && got.created_at.as_deref() == Some(binding.created_at.as_str())
                    && source.is_some_and(|source| {
                        source.store_generation == binding.store_generation
                            && source.snapshot_boundary == binding.snapshot_boundary
                    })
                {
                    install_staging(&exports, &staging, &final_dir, injection)?;
                    let result = CreatePortableExportV1Result {
                        operation_id: request.operation_id.clone(),
                        outcome: "committed".into(),
                        export_id: export_id.into(),
                        format: binding.format,
                        store_generation: binding.store_generation.clone(),
                        snapshot_boundary: binding.snapshot_boundary,
                        artifact_digest: got.artifact_digest.unwrap(),
                        files: got.files,
                        draft_summary: got.draft_summary.unwrap(),
                        replayed: true,
                        warning: "not_restorable".into(),
                    };
                    self.commit_export_receipt(&result, binding)?;
                    return Ok(result);
                }
            }
            fs::remove_dir_all(&staging).map_err(storage)?;
        }
        let metadata = self.store.metadata()?;
        if metadata.store_generation != binding.store_generation {
            return self.fail_prepared(
                &request.operation_id,
                ErrorCode::StoreGenerationMismatch,
                "generation changed before export rebuild",
            );
        }
        if metadata.commit_seq != binding.snapshot_boundary {
            return self.fail_prepared(
                &request.operation_id,
                ErrorCode::ExportSnapshotStale,
                "snapshot boundary changed before export read",
            );
        }
        let build_result = self.build_export(export_id, binding, &request.operation_id);
        let built = match build_result {
            Ok(v) => v,
            Err(e) => {
                self.mark_failed(&request.operation_id, e.code)?;
                return Err(e);
            }
        };
        if let Err(error) = publish(
            &self.store.root,
            &request.operation_id,
            export_id,
            &built,
            injection,
        ) {
            if error.code != ErrorCode::ResultUnknown {
                self.mark_failed(&request.operation_id, error.code)?;
            }
            return Err(error);
        }
        let result = CreatePortableExportV1Result {
            operation_id: request.operation_id.clone(),
            outcome: "committed".into(),
            export_id: export_id.into(),
            format: binding.format,
            store_generation: binding.store_generation.clone(),
            snapshot_boundary: binding.snapshot_boundary,
            artifact_digest: built.artifact_digest,
            files: built.descriptors,
            draft_summary: built.drafts,
            replayed: resuming,
            warning: "not_restorable".into(),
        };
        if injection == ExportInjection::BeforeReceipt {
            return Err(err(
                ErrorCode::ResultUnknown,
                "export artifact is durable but receipt acknowledgement is uncertain",
            ));
        }
        self.commit_export_receipt(&result, binding)?;
        Ok(result)
    }

    fn build_export(
        &mut self,
        export_id: &str,
        binding: &BindingV2,
        _operation_id: &str,
    ) -> Result<BuiltExport, WorkbenchError> {
        let tx = self
            .store
            .connection
            .transaction_with_behavior(TransactionBehavior::Deferred)
            .map_err(storage)?;
        #[cfg(test)]
        super::s1_io_probe::wait(&self.store.root, "managed_export_build", 1);
        let meta: (String, i64) = tx
            .query_row(
                "SELECT store_generation,commit_seq FROM store_metadata WHERE id=1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(storage)?;
        if meta.0 != binding.store_generation {
            return Err(err(
                ErrorCode::StoreGenerationMismatch,
                "export snapshot generation is stale",
            ));
        }
        if meta.1 != binding.snapshot_boundary {
            return Err(err(
                ErrorCode::ExportSnapshotStale,
                "export snapshot boundary is stale",
            ));
        }
        let document = read_document(&tx, binding)?;
        let mut files = render_files(binding.format, &document)?;
        files.extend(render_idea_image_files(&self.store.root, &document)?);
        files.sort_by(|a, b| a.name.cmp(&b.name));
        let descriptors = files
            .iter()
            .map(|f| ExportFileV1 {
                name: f.name.clone(),
                media_type: f.media_type.clone(),
                bytes: f.bytes.len() as u64,
                sha256: hex(&f.bytes),
            })
            .collect::<Vec<_>>();
        tx.commit().map_err(storage)?;
        let after = self.store.metadata()?;
        if after.store_generation != binding.store_generation {
            return Err(err(
                ErrorCode::StoreGenerationMismatch,
                "generation changed before export publish",
            ));
        }
        let counts = document.summary.clone();
        let drafts = document.draft_summary.clone();
        let mut manifest = json!({"manifestVersion":MANIFEST_VERSION,"exportFormatVersion":EXPORT_FORMAT_VERSION,"exportId":export_id,"format":binding.format,"createdAt":binding.created_at,"productId":PRODUCT_ID,"appVersion":binding.app_version,"source":{"schemaVersion":SCHEMA_VERSION,"taskDtoVersion":TASK_DTO_VERSION,"storeGeneration":binding.store_generation,"snapshotBoundary":binding.snapshot_boundary},"encoding":binding.encoding,"newline":binding.newline,"payloadLayout":binding.payload_layout,"counts":counts,"draftSummary":drafts,"exclusions":["audit_and_events","backup_and_export_artifacts","credentials_and_tokens","durable_draft_content","internal_schema_metadata","machine_local_settings","obsidian_vault_content","operation_receipts","search_indexes_and_caches"],"featureAbsences":[{"feature":"embedded_checklists","reason":"feature_absent_in_source_schema_v7"},{"feature":"knowledge_relation.idea","reason":"feature_absent_in_source_schema_v7"},{"feature":"obsidian_references","reason":"feature_absent_in_source_schema_v7"},{"feature":"task_tags","reason":"feature_absent_in_source_schema_v7"}],"degradations":match binding.format{PortableExportFormat::Json=>json!(["not_restorable"]),PortableExportFormat::Csv=>json!(["nested_values_split_across_tables","not_restorable","null_empty_string_ambiguous","spreadsheet_formula_tab_prefix"]),PortableExportFormat::Markdown=>json!(["human_readable_not_round_trip","markdown_escaped","not_restorable"])},"files":descriptors});
        let artifact_digest = canonical_digest(&manifest)?;
        manifest.as_object_mut().unwrap().insert(
            "artifactDigest".into(),
            Value::String(artifact_digest.clone()),
        );
        let manifest = canonical_string(&manifest)?.into_bytes();
        Ok(BuiltExport {
            files,
            descriptors,
            drafts: document.draft_summary,
            artifact_digest,
            manifest,
        })
    }

    fn commit_export_receipt(
        &self,
        result: &CreatePortableExportV1Result,
        binding: &BindingV2,
    ) -> Result<(), WorkbenchError> {
        let canonical = canonical_string(&serde_json::to_value(result).map_err(serialization)?)?;
        let changed=self.store.connection.execute("UPDATE command_receipts SET outcome='committed',result_canonical=?1,error_code=NULL,commit_seq=?2,finished_at=?3 WHERE operation_id=?4 AND outcome='prepared'",params![canonical,binding.snapshot_boundary,timestamp()?,result.operation_id]).map_err(|e| err(ErrorCode::ResultUnknown, e.to_string()))?;
        if changed != 1 {
            return Err(err(
                ErrorCode::ResultUnknown,
                "export artifact exists but receipt terminal is uncertain",
            ));
        }
        Ok(())
    }
    fn mark_failed(&self, operation_id: &str, code: ErrorCode) -> Result<(), WorkbenchError> {
        let changed = self.store.connection.execute("UPDATE command_receipts SET outcome='explicit_failed',error_code=?1,finished_at=?2 WHERE operation_id=?3 AND outcome='prepared'",params![code.as_str(),timestamp()?,operation_id]).map_err(storage)?;
        if changed != 1 {
            return Err(err(
                ErrorCode::OperationConflict,
                "export failure receipt could not be finalized",
            ));
        }
        Ok(())
    }
    fn fail_prepared<T>(
        &self,
        operation_id: &str,
        code: ErrorCode,
        detail: &str,
    ) -> Result<T, WorkbenchError> {
        self.mark_failed(operation_id, code)?;
        Err(err(code, detail))
    }

    pub fn get_portable_export_v1(
        &self,
        request: &GetPortableExportV1Request,
    ) -> Result<GetPortableExportV1Result, WorkbenchError> {
        validate_id(request.schema_version, &request.export_id)?;
        let dir = export_root(&self.store.root).join(&request.export_id);
        if !dir.exists() {
            return Ok(missing(&request.export_id));
        }
        match read_manifest(&self.store.root, &request.export_id) {
            Ok(m) => Ok(m.result),
            Err(_) => Ok(GetPortableExportV1Result {
                export_id: request.export_id.clone(),
                status: "corrupt".into(),
                format: None,
                created_at: None,
                source: None,
                counts: None,
                draft_summary: None,
                artifact_digest: None,
                files: vec![],
            }),
        }
    }

    pub fn read_portable_export_file_v1(
        &self,
        request: &ReadPortableExportFileV1Request,
    ) -> Result<ReadPortableExportFileV1Result, WorkbenchError> {
        validate_id(request.schema_version, &request.export_id)?;
        if request.limit == 0
            || request.limit > MAX_CHUNK
            || request.file_key.contains('/')
            || request.file_key.contains('\\')
            || request.file_key.contains("..")
            || request.file_key.contains('\0')
        {
            return Err(err(
                ErrorCode::ValidationFailed,
                "invalid export file request",
            ));
        }
        let validated = read_manifest(&self.store.root, &request.export_id)?;
        let got = &validated.result;
        if got.status != "available" {
            return Err(err(
                ErrorCode::ExportArtifactCorrupt,
                "export artifact is unavailable",
            ));
        }
        let descriptor = got
            .files
            .iter()
            .find(|f| f.name == request.file_key)
            .ok_or_else(|| err(ErrorCode::ValidationFailed, "file key is outside manifest"))?;
        if request.cursor > descriptor.bytes {
            return Err(err(
                ErrorCode::ValidationFailed,
                "cursor exceeds file length",
            ));
        }
        let mut file = open_at_nofollow(&validated.directory, &request.file_key, false)?;
        let metadata = file.metadata().map_err(storage)?;
        if !metadata.is_file() || metadata.len() != descriptor.bytes {
            return Err(err(
                ErrorCode::ExportArtifactCorrupt,
                "opened artifact payload metadata differs from manifest",
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if metadata.nlink() != 1 {
                return Err(err(
                    ErrorCode::ExportArtifactCorrupt,
                    "opened artifact payload link count is invalid",
                ));
            }
            if validated.identities.get(&request.file_key)
                != Some(&(metadata.dev(), metadata.ino()))
            {
                return Err(err(
                    ErrorCode::ExportArtifactCorrupt,
                    "opened artifact payload identity changed after manifest validation",
                ));
            }
        }
        let mut hasher = Sha256::new();
        std::io::copy(&mut file, &mut hasher).map_err(storage)?;
        if format!("{:x}", hasher.finalize()) != descriptor.sha256 {
            return Err(err(
                ErrorCode::ExportArtifactCorrupt,
                "opened artifact payload digest differs from manifest",
            ));
        }
        file.seek(SeekFrom::Start(request.cursor))
            .map_err(storage)?;
        let remaining = (descriptor.bytes - request.cursor) as usize;
        let size = request.limit.min(remaining);
        let mut data = vec![0; size];
        file.read_exact(&mut data).map_err(storage)?;
        let end = request.cursor + size as u64;
        let eof = end == descriptor.bytes;
        Ok(ReadPortableExportFileV1Result {
            export_id: request.export_id.clone(),
            file_key: request.file_key.clone(),
            cursor: request.cursor,
            data_base64: BASE64.encode(data),
            next_cursor: (!eof).then_some(end),
            eof,
            file_sha256: descriptor.sha256.clone(),
        })
    }

    pub fn save_portable_export_copy_v1(
        &self,
        request: &SavePortableExportCopyV1Request,
        selected_target: &Path,
    ) -> Result<SavePortableExportCopyV1Result, WorkbenchError> {
        validate_id(request.schema_version, &request.operation_id)?;
        validate_id(request.schema_version, &request.export_id)?;
        if request.mode != "create" {
            return Err(err(
                ErrorCode::ValidationFailed,
                "only non-overwriting create mode is supported",
            ));
        }
        let validated = read_manifest(&self.store.root, &request.export_id)?;
        let artifact_digest = validated
            .result
            .artifact_digest
            .clone()
            .ok_or_else(|| err(ErrorCode::ExportArtifactCorrupt, "artifact digest missing"))?;
        let target_name = selected_target.file_name().ok_or_else(|| {
            err(
                ErrorCode::ValidationFailed,
                "selected export target has no basename",
            )
        })?;
        if target_name.is_empty() || target_name == "." || target_name == ".." {
            return Err(err(
                ErrorCode::ValidationFailed,
                "selected export target basename is invalid",
            ));
        }
        let selected_parent = selected_target.parent().ok_or_else(|| {
            err(
                ErrorCode::ValidationFailed,
                "selected export target has no parent",
            )
        })?;
        let parent_meta = fs::symlink_metadata(selected_parent).map_err(storage)?;
        if !parent_meta.is_dir() || parent_meta.file_type().is_symlink() {
            return Err(err(
                ErrorCode::ValidationFailed,
                "selected export parent must be a real directory",
            ));
        }
        let parent = selected_parent.canonicalize().map_err(storage)?;
        let business_root = self.store.root.canonicalize().map_err(storage)?;
        if parent.starts_with(&business_root) {
            return Err(err(
                ErrorCode::ValidationFailed,
                "export copies cannot be saved inside application data",
            ));
        }
        let target = parent.join(target_name);
        match fs::symlink_metadata(&target) {
            Ok(_) => {
                return Err(err(
                    ErrorCode::ExportTargetExists,
                    "selected export target already exists",
                ))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(storage(error)),
        }
        let temporary = parent.join(format!(".jisi-export-saveas-{}.new", request.operation_id));
        match fs::symlink_metadata(&temporary) {
            Ok(_) => {
                return Err(err(
                    ErrorCode::StorageUnavailable,
                    "save-as operation temporary identity already exists",
                ))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(storage(error)),
        }
        fs::create_dir(&temporary).map_err(storage)?;
        #[cfg(test)]
        super::s1_io_probe::wait(&self.store.root, "export_file_copy", 1);
        let copy_result = (|| {
            let mut names = validated
                .result
                .files
                .iter()
                .map(|file| file.name.clone())
                .collect::<Vec<_>>();
            names.push("manifest.json".into());
            for name in &names {
                let bytes = read_regular_at(&validated.directory, name)?;
                write_synced(&temporary.join(name), &bytes)?;
            }
            sync_dir(&temporary)?;
            fs::rename(&temporary, &target).map_err(storage)?;
            sync_dir(&parent)?;
            Ok::<_, WorkbenchError>(names.len())
        })();
        let file_count = match copy_result {
            Ok(count) => count,
            Err(error) => {
                if temporary.exists() {
                    let _ = fs::remove_dir_all(&temporary);
                    let _ = sync_dir(&parent);
                }
                return Err(error);
            }
        };
        Ok(SavePortableExportCopyV1Result {
            operation_id: request.operation_id.clone(),
            export_id: request.export_id.clone(),
            mode: request.mode.clone(),
            outcome: "committed".into(),
            artifact_digest: Some(artifact_digest),
            file_count,
            target_mutation_count: 1,
        })
    }
}

fn configured_export_injection() -> ExportInjection {
    #[cfg(feature = "mcp-test-support")]
    {
        return match std::env::var("JISI_WORKBENCH_EXPORT_INJECTION")
            .ok()
            .as_deref()
        {
            Some("after_prepared") => ExportInjection::AfterPrepared,
            Some("before_final_rename") => ExportInjection::BeforeFinalRename,
            Some("before_final_rename_unknown") => ExportInjection::BeforeFinalRenameUnknown,
            Some("after_final_rename") => ExportInjection::AfterFinalRename,
            Some("after_root_sync") => ExportInjection::AfterRootSync,
            Some("before_receipt") => ExportInjection::BeforeReceipt,
            _ => ExportInjection::None,
        };
    }
    #[cfg(not(feature = "mcp-test-support"))]
    ExportInjection::None
}

fn validate_create(r: &CreatePortableExportV1Request) -> Result<(), WorkbenchError> {
    validate_id(r.schema_version, &r.operation_id)?;
    canonical_uuid(&r.store_generation).ok_or_else(|| {
        err(
            ErrorCode::ValidationFailed,
            "store generation must be canonical UUID v4",
        )
    })?;
    Ok(())
}
fn validate_id(version: i64, id: &str) -> Result<(), WorkbenchError> {
    if version != 1 || canonical_uuid(id).is_none() {
        Err(err(
            ErrorCode::ValidationFailed,
            "schemaVersion=1 and canonical UUID v4 required",
        ))
    } else {
        Ok(())
    }
}
fn canonical_uuid(value: &str) -> Option<Uuid> {
    let id = Uuid::parse_str(value).ok()?;
    (id.get_version() == Some(Version::Random)
        && !id.is_nil()
        && id.hyphenated().to_string() == value)
        .then_some(id)
}
fn validate_binding(
    b: &BindingV2,
    r: &CreatePortableExportV1Request,
) -> Result<(), WorkbenchError> {
    if b.binding_version != 2
        || b.schema_version != SCHEMA_VERSION
        || b.task_dto_version != 2
        || b.format != r.format
        || b.store_generation != r.store_generation
        || b.product_id != PRODUCT_ID
        || b.renderer_profile != "portable_export_v1"
        || b.export_format_version != EXPORT_FORMAT_VERSION
        || b.manifest_version != MANIFEST_VERSION
        || b.encoding != r.format.encoding()
        || b.newline != r.format.newline()
        || b.payload_layout != r.format.layout()
        || b.app_version.is_empty()
        || !valid_timestamp(&b.created_at)
        || b.snapshot_boundary < 0
    {
        Err(err(ErrorCode::OperationConflict, "export binding differs"))
    } else {
        Ok(())
    }
}

fn receipt_columns_valid(row: &ExportReceiptRow, binding: &BindingV2) -> bool {
    match row.outcome.as_str() {
        "prepared" => {
            row.result.is_none()
                && row.error.is_none()
                && row.commit_seq.is_none()
                && row.finished_at.is_none()
        }
        "committed" => {
            row.result.is_some()
                && row.error.is_none()
                && row.commit_seq == Some(binding.snapshot_boundary)
                && row.finished_at.as_deref().is_some_and(valid_timestamp)
        }
        "explicit_failed" => {
            row.result.is_none()
                && row
                    .error
                    .as_deref()
                    .and_then(ErrorCode::from_str)
                    .is_some_and(|code| code != ErrorCode::ResultUnknown)
                && row.commit_seq.is_none()
                && row.finished_at.as_deref().is_some_and(valid_timestamp)
        }
        _ => false,
    }
}
fn export_root(root: &Path) -> PathBuf {
    root.join("exports")
}
fn timestamp() -> Result<String, WorkbenchError> {
    OffsetDateTime::now_utc()
        .format(format_description!(
            "[year]-[month]-[day]T[hour]:[minute]:[second].[subsecond digits:6]Z"
        ))
        .map_err(serialization)
}
fn err(code: ErrorCode, detail: impl Into<String>) -> WorkbenchError {
    WorkbenchError::new(code, detail)
}
fn storage(e: impl std::fmt::Display) -> WorkbenchError {
    err(ErrorCode::StorageUnavailable, e.to_string())
}
fn serialization(e: impl std::fmt::Display) -> WorkbenchError {
    err(ErrorCode::ExportArtifactCorrupt, e.to_string())
}
fn error_from_code(code: &str) -> WorkbenchError {
    err(
        ErrorCode::from_str(code).unwrap_or(ErrorCode::StorageUnavailable),
        "export operation explicitly failed",
    )
}
fn hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn canonicalize(v: &Value) -> Value {
    match v {
        Value::Object(m) => {
            let mut keys = m.keys().collect::<Vec<_>>();
            keys.sort();
            let mut out = Map::new();
            for k in keys {
                out.insert(k.clone(), canonicalize(&m[k]));
            }
            Value::Object(out)
        }
        Value::Array(a) => Value::Array(a.iter().map(canonicalize).collect()),
        _ => v.clone(),
    }
}
fn canonical_string(v: &Value) -> Result<String, WorkbenchError> {
    serde_json::to_string(&canonicalize(v)).map_err(serialization)
}
fn canonical_digest(v: &Value) -> Result<String, WorkbenchError> {
    Ok(hex(canonical_string(v)?.as_bytes()))
}

fn publish(
    root: &Path,
    operation_id: &str,
    export_id: &str,
    b: &BuiltExport,
    injection: ExportInjection,
) -> Result<(), WorkbenchError> {
    let exports = export_root(root);
    let staging_root = exports.join(".staging");
    fs::create_dir_all(&staging_root).map_err(storage)?;
    let staging = staging_root.join(format!("{operation_id}-{export_id}"));
    let final_dir = exports.join(export_id);
    if final_dir.exists() {
        return Err(err(
            ErrorCode::ExportTargetExists,
            "managed export identity already exists",
        ));
    }
    if staging.exists() {
        fs::remove_dir_all(&staging).map_err(storage)?;
    }
    fs::create_dir(&staging).map_err(storage)?;
    let result = (|| {
        for f in &b.files {
            write_synced(&staging.join(&f.name), &f.bytes)?;
        }
        write_synced(&staging.join("manifest.json.tmp"), &b.manifest)?;
        fs::rename(
            staging.join("manifest.json.tmp"),
            staging.join("manifest.json"),
        )
        .map_err(storage)?;
        let staged = validate_opened_manifest(open_directory_nofollow(&staging)?, export_id)?;
        if staged.result.artifact_digest.as_deref() != Some(b.artifact_digest.as_str()) {
            return Err(err(
                ErrorCode::ExportArtifactCorrupt,
                "staging digest differs from rendered export",
            ));
        }
        sync_dir(&staging)?;
        install_staging(&exports, &staging, &final_dir, injection)
    })();
    if result
        .as_ref()
        .is_err_and(|error| error.code != ErrorCode::ResultUnknown)
        && staging.exists()
    {
        let _ = fs::remove_dir_all(&staging);
    }
    result
}

fn install_staging(
    exports: &Path,
    staging: &Path,
    final_dir: &Path,
    injection: ExportInjection,
) -> Result<(), WorkbenchError> {
    if injection == ExportInjection::BeforeFinalRename {
        return Err(storage("injected explicit failure before final rename"));
    }
    if injection == ExportInjection::BeforeFinalRenameUnknown {
        return Err(err(
            ErrorCode::ResultUnknown,
            "injected uncertainty with complete durable staging",
        ));
    }
    fs::rename(staging, final_dir).map_err(|e| {
        err(
            ErrorCode::ResultUnknown,
            format!("final publish rename is uncertain: {e}"),
        )
    })?;
    if injection == ExportInjection::AfterFinalRename {
        return Err(err(
            ErrorCode::ResultUnknown,
            "injected uncertainty after final rename",
        ));
    }
    sync_dir(exports).map_err(|e| {
        err(
            ErrorCode::ResultUnknown,
            format!("export root fsync is uncertain: {e}"),
        )
    })?;
    if injection == ExportInjection::AfterRootSync {
        return Err(err(
            ErrorCode::ResultUnknown,
            "injected uncertainty after export root fsync",
        ));
    }
    Ok(())
}
fn write_synced(path: &Path, bytes: &[u8]) -> Result<(), WorkbenchError> {
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(storage)?;
    f.write_all(bytes).map_err(storage)?;
    f.flush().map_err(storage)?;
    f.sync_all().map_err(storage)
}
fn sync_dir(path: &Path) -> Result<(), WorkbenchError> {
    File::open(path).and_then(|f| f.sync_all()).map_err(storage)
}
fn read_manifest(root: &Path, export_id: &str) -> Result<ValidatedExport, WorkbenchError> {
    let directory = open_export_directory(root, export_id)?;
    validate_opened_manifest(directory, export_id)
}

fn validate_opened_manifest(
    directory: File,
    export_id: &str,
) -> Result<ValidatedExport, WorkbenchError> {
    let bytes = read_regular_at(&directory, "manifest.json")?;
    let mut v: Value = serde_json::from_slice(&bytes).map_err(serialization)?;
    require_object_keys(
        &v,
        &[
            "manifestVersion",
            "exportFormatVersion",
            "exportId",
            "format",
            "createdAt",
            "productId",
            "appVersion",
            "source",
            "encoding",
            "newline",
            "payloadLayout",
            "counts",
            "draftSummary",
            "exclusions",
            "featureAbsences",
            "degradations",
            "files",
            "artifactDigest",
        ],
        "manifest",
    )?;
    if v["exportId"] != export_id || v["manifestVersion"] != 1 || v["exportFormatVersion"] != 1 {
        return Err(err(
            ErrorCode::ExportArtifactCorrupt,
            "manifest identity is invalid",
        ));
    }
    if v["productId"] != PRODUCT_ID
        || v["appVersion"].as_str().is_none_or(str::is_empty)
        || v["createdAt"]
            .as_str()
            .is_none_or(|value| !valid_timestamp(value))
    {
        return Err(err(
            ErrorCode::ExportArtifactCorrupt,
            "manifest product or version identity is invalid",
        ));
    }
    let digest = v
        .get("artifactDigest")
        .and_then(Value::as_str)
        .ok_or_else(|| err(ErrorCode::ExportArtifactCorrupt, "manifest digest missing"))?
        .to_owned();
    v.as_object_mut().unwrap().remove("artifactDigest");
    if canonical_digest(&v)? != digest {
        return Err(err(
            ErrorCode::ExportArtifactCorrupt,
            "manifest digest mismatch",
        ));
    }
    let files: Vec<ExportFileV1> =
        serde_json::from_value(v["files"].clone()).map_err(serialization)?;
    let format: PortableExportFormat =
        serde_json::from_value(v["format"].clone()).map_err(serialization)?;
    let (encoding, newline, layout, expected_files, degradations) = manifest_profile(format);
    if v["encoding"] != encoding
        || v["newline"] != newline
        || v["payloadLayout"] != layout
        || v["exclusions"]
            != json!([
                "audit_and_events",
                "backup_and_export_artifacts",
                "credentials_and_tokens",
                "durable_draft_content",
                "internal_schema_metadata",
                "machine_local_settings",
                "obsidian_vault_content",
                "operation_receipts",
                "search_indexes_and_caches"
            ])
        || v["featureAbsences"]
            != json!([
                {"feature":"embedded_checklists","reason":"feature_absent_in_source_schema_v7"},
                {"feature":"knowledge_relation.idea","reason":"feature_absent_in_source_schema_v7"},
                {"feature":"obsidian_references","reason":"feature_absent_in_source_schema_v7"},
                {"feature":"task_tags","reason":"feature_absent_in_source_schema_v7"}
            ])
        || v["degradations"] != degradations
    {
        return Err(err(
            ErrorCode::ExportArtifactCorrupt,
            "manifest format semantics are invalid",
        ));
    }
    let source: ExportSourceV1 =
        serde_json::from_value(v["source"].clone()).map_err(serialization)?;
    if source.schema_version != SCHEMA_VERSION
        || source.task_dto_version != TASK_DTO_VERSION
        || canonical_uuid(&source.store_generation).is_none()
        || source.snapshot_boundary < 0
    {
        return Err(err(
            ErrorCode::ExportArtifactCorrupt,
            "manifest source is invalid",
        ));
    }
    let counts: BTreeMap<String, i64> =
        serde_json::from_value(v["counts"].clone()).map_err(serialization)?;
    let count_keys = [
        "projects",
        "areas",
        "taskTypes",
        "tasks",
        "taskDetails",
        "taskDetailLinks",
        "ideas",
        "ideaTags",
        "ideaAttachments",
        "ideaConversions",
        "knowledgeCards",
        "knowledgeCardLinks",
        "knowledgeCardTags",
        "knowledgeRelations",
        "captureSources",
        "trashedTasks",
        "trashedProjects",
        "trashedIdeas",
        "trashedKnowledgeCards",
    ];
    if counts.len() != count_keys.len()
        || count_keys
            .iter()
            .any(|key| counts.get(*key).is_none_or(|value| *value < 0))
    {
        return Err(err(
            ErrorCode::ExportArtifactCorrupt,
            "manifest counts are invalid",
        ));
    }
    let drafts: DraftSummaryV1 =
        serde_json::from_value(v["draftSummary"].clone()).map_err(serialization)?;
    if [&drafts.task_detail, &drafts.knowledge, &drafts.capture]
        .iter()
        .any(|x| {
            x.editing < 0
                || x.pending < 0
                || x.reconcile_required < 0
                || x.total != x.editing + x.pending + x.reconcile_required
        })
    {
        return Err(err(
            ErrorCode::ExportArtifactCorrupt,
            "manifest draft summary is invalid",
        ));
    }
    let expected_base = expected_files.iter().copied().collect::<BTreeMap<_, _>>();
    let base_files_valid = expected_base.iter().all(|(name, media_type)| {
        files
            .iter()
            .any(|file| file.name == *name && file.media_type == *media_type)
    });
    let additional_files_valid = files.iter().all(|file| {
        if expected_base.contains_key(file.name.as_str()) {
            return true;
        }
        let Some(key) = file.name.strip_prefix("idea_image_") else {
            return false;
        };
        let Some((digest, extension)) = key.split_once('.') else {
            return false;
        };
        digest == file.sha256
            && digest.len() == 64
            && digest
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            && matches!(
                (extension, file.media_type.as_str()),
                ("png", "image/png") | ("jpg", "image/jpeg") | ("webp", "image/webp")
            )
    });
    if files.len() < expected_files.len()
        || !base_files_valid
        || !additional_files_valid
        || files.windows(2).any(|pair| pair[0].name >= pair[1].name)
        || files.iter().any(|file| {
            file.sha256.len() != 64
                || !file
                    .sha256
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
    {
        return Err(err(
            ErrorCode::ExportArtifactCorrupt,
            "manifest file descriptors are invalid",
        ));
    }
    let expected = files
        .iter()
        .map(|file| file.name.as_str())
        .chain(std::iter::once("manifest.json"))
        .collect::<std::collections::BTreeSet<_>>();
    let actual = directory_entries(&directory)?;
    if expected.len() != files.len() + 1
        || actual.len() != expected.len()
        || !actual.iter().all(|name| expected.contains(name.as_str()))
    {
        return Err(err(
            ErrorCode::ExportArtifactCorrupt,
            "artifact file set differs from manifest",
        ));
    }
    let mut payloads = BTreeMap::new();
    let mut identities = BTreeMap::new();
    for f in &files {
        if f.name.contains('/')
            || f.name.contains('\\')
            || f.name.contains("..")
            || f.name == "manifest.json"
        {
            return Err(err(
                ErrorCode::ExportArtifactCorrupt,
                "manifest file key is unsafe",
            ));
        }
        let (data, identity) = read_regular_at_with_identity(&directory, &f.name)?;
        if data.len() as u64 != f.bytes || hex(&data) != f.sha256 {
            return Err(err(
                ErrorCode::ExportArtifactCorrupt,
                "artifact payload mismatch",
            ));
        }
        payloads.insert(f.name.clone(), data);
        identities.insert(f.name.clone(), identity);
    }
    validate_payload_counts(format, &payloads, &counts, &drafts)?;
    Ok(ValidatedExport {
        directory,
        identities,
        result: GetPortableExportV1Result {
            export_id: export_id.into(),
            status: "available".into(),
            format: Some(format),
            created_at: v["createdAt"].as_str().map(str::to_owned),
            source: Some(source),
            counts: Some(counts),
            draft_summary: Some(drafts),
            artifact_digest: Some(digest),
            files,
        },
    })
}

#[cfg(unix)]
fn open_export_directory(root: &Path, export_id: &str) -> Result<File, WorkbenchError> {
    let exports = export_root(root);
    let directory = OpenOptions::new()
        .read(true)
        .custom_flags(o_nofollow() | o_directory() | o_cloexec())
        .open(&exports)
        .map_err(storage)?;
    let metadata = directory.metadata().map_err(storage)?;
    if !metadata.is_dir() {
        return Err(err(
            ErrorCode::ExportArtifactCorrupt,
            "export root is not a directory",
        ));
    }
    open_at_nofollow(&directory, export_id, true)
}

#[cfg(unix)]
fn open_directory_nofollow(path: &Path) -> Result<File, WorkbenchError> {
    let directory = OpenOptions::new()
        .read(true)
        .custom_flags(o_nofollow() | o_directory() | o_cloexec())
        .open(path)
        .map_err(storage)?;
    if !directory.metadata().map_err(storage)?.is_dir() {
        return Err(err(
            ErrorCode::ExportArtifactCorrupt,
            "managed artifact is not a directory",
        ));
    }
    Ok(directory)
}

#[cfg(unix)]
fn open_at_nofollow(parent: &File, name: &str, directory: bool) -> Result<File, WorkbenchError> {
    if name.as_bytes().contains(&0) || name.contains('/') {
        return Err(err(
            ErrorCode::ValidationFailed,
            "managed artifact key is invalid",
        ));
    }
    let name = CString::new(name).map_err(|_| {
        err(
            ErrorCode::ValidationFailed,
            "managed artifact key is invalid",
        )
    })?;
    unsafe extern "C" {
        fn openat(
            fd: std::os::raw::c_int,
            path: *const std::os::raw::c_char,
            flags: std::os::raw::c_int,
            ...
        ) -> std::os::raw::c_int;
    }
    let flags = o_nofollow() | o_cloexec() | if directory { o_directory() } else { 0 };
    let fd = unsafe { openat(parent.as_raw_fd(), name.as_ptr(), flags) };
    if fd < 0 {
        return Err(storage(std::io::Error::last_os_error()));
    }
    let file = unsafe { File::from_raw_fd(fd) };
    let metadata = file.metadata().map_err(storage)?;
    if directory != metadata.is_dir() || (!directory && !metadata.is_file()) {
        return Err(err(
            ErrorCode::ExportArtifactCorrupt,
            "managed artifact entry type is invalid",
        ));
    }
    Ok(file)
}

#[cfg(target_os = "macos")]
const fn o_nofollow() -> i32 {
    0x00000100
}
#[cfg(target_os = "macos")]
const fn o_directory() -> i32 {
    0x00100000
}
#[cfg(target_os = "macos")]
const fn o_cloexec() -> i32 {
    0x01000000
}
#[cfg(all(unix, not(target_os = "macos")))]
const fn o_nofollow() -> i32 {
    0x00020000
}
#[cfg(all(unix, not(target_os = "macos")))]
const fn o_directory() -> i32 {
    0x00010000
}
#[cfg(all(unix, not(target_os = "macos")))]
const fn o_cloexec() -> i32 {
    0x00080000
}

fn read_regular_at(directory: &File, name: &str) -> Result<Vec<u8>, WorkbenchError> {
    Ok(read_regular_at_with_identity(directory, name)?.0)
}

fn read_regular_at_with_identity(
    directory: &File,
    name: &str,
) -> Result<(Vec<u8>, (u64, u64)), WorkbenchError> {
    let mut file = open_at_nofollow(directory, name, false)?;
    let metadata = file.metadata().map_err(storage)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() != 1 {
            return Err(err(
                ErrorCode::ExportArtifactCorrupt,
                "artifact entry link count is invalid",
            ));
        }
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).map_err(storage)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok((bytes, (metadata.dev(), metadata.ino())))
    }
}

#[cfg(target_os = "macos")]
fn directory_entries(
    directory: &File,
) -> Result<std::collections::BTreeSet<String>, WorkbenchError> {
    use std::ffi::CStr;
    #[repr(C)]
    struct Dirent {
        d_ino: u64,
        d_seekoff: u64,
        d_reclen: u16,
        d_namlen: u16,
        d_type: u8,
        d_name: [std::os::raw::c_char; 1024],
    }
    #[repr(C)]
    struct Dir {
        _private: [u8; 0],
    }
    unsafe extern "C" {
        fn dup(fd: std::os::raw::c_int) -> std::os::raw::c_int;
        fn fdopendir(fd: std::os::raw::c_int) -> *mut Dir;
        fn readdir(dir: *mut Dir) -> *mut Dirent;
        fn closedir(dir: *mut Dir) -> std::os::raw::c_int;
    }
    let duplicate = unsafe { dup(directory.as_raw_fd()) };
    if duplicate < 0 {
        return Err(storage(std::io::Error::last_os_error()));
    }
    let stream = unsafe { fdopendir(duplicate) };
    if stream.is_null() {
        unsafe { File::from_raw_fd(duplicate) };
        return Err(storage(std::io::Error::last_os_error()));
    }
    let mut names = std::collections::BTreeSet::new();
    loop {
        let entry = unsafe { readdir(stream) };
        if entry.is_null() {
            break;
        }
        let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) }
            .to_str()
            .map_err(|_| {
                err(
                    ErrorCode::ExportArtifactCorrupt,
                    "artifact file name is invalid",
                )
            })?;
        if name != "." && name != ".." {
            names.insert(name.to_owned());
        }
    }
    if unsafe { closedir(stream) } != 0 {
        return Err(storage(std::io::Error::last_os_error()));
    }
    Ok(names)
}

#[cfg(all(unix, not(target_os = "macos")))]
fn directory_entries(
    directory: &File,
) -> Result<std::collections::BTreeSet<String>, WorkbenchError> {
    fs::read_dir(format!("/proc/self/fd/{}", directory.as_raw_fd()))
        .map_err(storage)?
        .map(|entry| {
            entry
                .map_err(storage)?
                .file_name()
                .into_string()
                .map_err(|_| {
                    err(
                        ErrorCode::ExportArtifactCorrupt,
                        "artifact file name is invalid",
                    )
                })
        })
        .collect()
}

fn valid_timestamp(value: &str) -> bool {
    value.len() == 27 && OffsetDateTime::parse(value, &Rfc3339).is_ok()
}

fn manifest_profile(
    format: PortableExportFormat,
) -> (
    &'static str,
    &'static str,
    &'static str,
    &'static [(&'static str, &'static str)],
    Value,
) {
    const JSON: &[(&str, &str)] = &[("export.json", "application/json")];
    const MARKDOWN: &[(&str, &str)] = &[("export.md", "text/markdown")];
    const CSV: &[(&str, &str)] = &[
        ("areas.csv", "text/csv"),
        ("capture_sources.csv", "text/csv"),
        ("idea_conversions.csv", "text/csv"),
        ("idea_tags.csv", "text/csv"),
        ("ideas.csv", "text/csv"),
        ("knowledge_card_links.csv", "text/csv"),
        ("knowledge_card_relations.csv", "text/csv"),
        ("knowledge_card_tags.csv", "text/csv"),
        ("knowledge_cards.csv", "text/csv"),
        ("projects.csv", "text/csv"),
        ("task_detail_links.csv", "text/csv"),
        ("task_details.csv", "text/csv"),
        ("task_types.csv", "text/csv"),
        ("tasks.csv", "text/csv"),
    ];
    match format {
        PortableExportFormat::Json => (
            "utf-8",
            "lf",
            "single_json_v1",
            JSON,
            json!(["not_restorable"]),
        ),
        PortableExportFormat::Csv => (
            "utf-8-bom",
            "crlf",
            "csv_relational_v1",
            CSV,
            json!([
                "nested_values_split_across_tables",
                "not_restorable",
                "null_empty_string_ambiguous",
                "spreadsheet_formula_tab_prefix"
            ]),
        ),
        PortableExportFormat::Markdown => (
            "utf-8",
            "lf",
            "single_markdown_v1",
            MARKDOWN,
            json!([
                "human_readable_not_round_trip",
                "markdown_escaped",
                "not_restorable"
            ]),
        ),
    }
}

fn validate_payload_counts(
    format: PortableExportFormat,
    payloads: &BTreeMap<String, Vec<u8>>,
    counts: &BTreeMap<String, i64>,
    drafts: &DraftSummaryV1,
) -> Result<(), WorkbenchError> {
    match format {
        PortableExportFormat::Json => {
            let value: Value =
                serde_json::from_slice(&payloads["export.json"]).map_err(serialization)?;
            require_object_keys(
                &value,
                &[
                    "exportFormatVersion",
                    "source",
                    "summary",
                    "draftSummary",
                    "data",
                ],
                "JSON payload",
            )?;
            if value["exportFormatVersion"] != 1
                || value["summary"] != serde_json::to_value(counts).map_err(serialization)?
                || value["draftSummary"] != serde_json::to_value(drafts).map_err(serialization)?
            {
                return Err(err(
                    ErrorCode::ExportArtifactCorrupt,
                    "JSON payload summary differs from manifest",
                ));
            }
            let data = &value["data"];
            let actual = [
                ("projects", "projects"),
                ("areas", "areas"),
                ("taskTypes", "taskTypes"),
                ("tasks", "tasks"),
                ("ideas", "ideas"),
                ("knowledgeCards", "knowledgeCards"),
            ];
            for (count_key, data_key) in actual {
                if data[data_key].as_array().map(|x| x.len() as i64)
                    != counts.get(count_key).copied()
                {
                    return Err(err(
                        ErrorCode::ExportArtifactCorrupt,
                        "JSON root count differs from manifest",
                    ));
                }
            }
            let tasks = data["tasks"]
                .as_array()
                .ok_or_else(|| err(ErrorCode::ExportArtifactCorrupt, "JSON tasks are invalid"))?;
            let ideas = data["ideas"]
                .as_array()
                .ok_or_else(|| err(ErrorCode::ExportArtifactCorrupt, "JSON ideas are invalid"))?;
            let projects = data["projects"].as_array().ok_or_else(|| {
                err(
                    ErrorCode::ExportArtifactCorrupt,
                    "JSON projects are invalid",
                )
            })?;
            let cards = data["knowledgeCards"].as_array().ok_or_else(|| {
                err(
                    ErrorCode::ExportArtifactCorrupt,
                    "JSON knowledge cards are invalid",
                )
            })?;
            let relationships = &data["relationships"];
            let derived = [
                (
                    "taskDetails",
                    tasks.iter().filter(|x| !x["detail"].is_null()).count() as i64,
                ),
                (
                    "taskDetailLinks",
                    tasks
                        .iter()
                        .filter_map(|x| x["detail"]["links"].as_array())
                        .map(Vec::len)
                        .sum::<usize>() as i64,
                ),
                (
                    "ideaTags",
                    ideas
                        .iter()
                        .filter_map(|x| x["tags"].as_array())
                        .map(Vec::len)
                        .sum::<usize>() as i64,
                ),
                (
                    "ideaAttachments",
                    ideas.iter().filter(|idea| !idea["image"].is_null()).count() as i64,
                ),
                (
                    "ideaConversions",
                    relationships["ideaConversions"]
                        .as_array()
                        .map(Vec::len)
                        .unwrap_or(usize::MAX) as i64,
                ),
                (
                    "knowledgeCardLinks",
                    cards
                        .iter()
                        .filter_map(|x| x["links"].as_array())
                        .map(Vec::len)
                        .sum::<usize>() as i64,
                ),
                (
                    "knowledgeCardTags",
                    cards
                        .iter()
                        .filter_map(|x| x["tags"].as_array())
                        .map(Vec::len)
                        .sum::<usize>() as i64,
                ),
                (
                    "knowledgeRelations",
                    relationships["knowledgeRelations"]
                        .as_array()
                        .map(Vec::len)
                        .unwrap_or(usize::MAX) as i64,
                ),
                (
                    "captureSources",
                    relationships["captureSources"]
                        .as_array()
                        .map(Vec::len)
                        .unwrap_or(usize::MAX) as i64,
                ),
                (
                    "trashedTasks",
                    tasks.iter().filter(|x| !x["trashedAt"].is_null()).count() as i64,
                ),
                (
                    "trashedProjects",
                    projects
                        .iter()
                        .filter(|x| !x["trashedAt"].is_null())
                        .count() as i64,
                ),
                (
                    "trashedIdeas",
                    ideas.iter().filter(|x| !x["trashedAt"].is_null()).count() as i64,
                ),
                (
                    "trashedKnowledgeCards",
                    cards.iter().filter(|x| !x["trashedAt"].is_null()).count() as i64,
                ),
            ];
            if derived
                .iter()
                .any(|(key, actual)| counts.get(*key) != Some(actual))
            {
                return Err(err(
                    ErrorCode::ExportArtifactCorrupt,
                    "JSON nested count differs from manifest",
                ));
            }
        }
        PortableExportFormat::Csv => {
            let mapping = [
                ("projects.csv", "projects"),
                ("areas.csv", "areas"),
                ("task_types.csv", "taskTypes"),
                ("tasks.csv", "tasks"),
                ("task_details.csv", "taskDetails"),
                ("task_detail_links.csv", "taskDetailLinks"),
                ("ideas.csv", "ideas"),
                ("idea_tags.csv", "ideaTags"),
                ("idea_conversions.csv", "ideaConversions"),
                ("knowledge_cards.csv", "knowledgeCards"),
                ("knowledge_card_links.csv", "knowledgeCardLinks"),
                ("knowledge_card_tags.csv", "knowledgeCardTags"),
                ("knowledge_card_relations.csv", "knowledgeRelations"),
                ("capture_sources.csv", "captureSources"),
            ];
            let mut parsed = BTreeMap::new();
            for (file, key) in mapping {
                let records = csv_records(&payloads[file])?;
                if records
                    .first()
                    .map(|row| row.iter().map(String::as_str).collect::<Vec<_>>())
                    != Some(csv_expected_headers(file).to_vec())
                    || records.len() as i64 - 1 != counts[key]
                {
                    return Err(err(
                        ErrorCode::ExportArtifactCorrupt,
                        "CSV header or row count differs from manifest",
                    ));
                }
                parsed.insert(file, records);
            }
            for (file, column, key) in [
                ("projects.csv", 10, "trashedProjects"),
                ("tasks.csv", 23, "trashedTasks"),
                ("ideas.csv", 10, "trashedIdeas"),
                ("knowledge_cards.csv", 8, "trashedKnowledgeCards"),
            ] {
                let actual = parsed[file]
                    .iter()
                    .skip(1)
                    .filter(|row| !row[column].is_empty())
                    .count() as i64;
                if actual != counts[key] {
                    return Err(err(
                        ErrorCode::ExportArtifactCorrupt,
                        "CSV trash count differs from manifest",
                    ));
                }
            }
            let idea_attachment_count = parsed["ideas.csv"]
                .iter()
                .skip(1)
                .filter(|row| !row[11].is_empty())
                .count() as i64;
            if counts.get("ideaAttachments") != Some(&idea_attachment_count) {
                return Err(err(
                    ErrorCode::ExportArtifactCorrupt,
                    "CSV idea attachment count differs from manifest",
                ));
            }
        }
        PortableExportFormat::Markdown => {
            let text = std::str::from_utf8(&payloads["export.md"]).map_err(serialization)?;
            for (key, value) in counts {
                if !text.contains(&format!("- {key}: {value}\n")) {
                    return Err(err(
                        ErrorCode::ExportArtifactCorrupt,
                        "Markdown count differs from manifest",
                    ));
                }
            }
            for (name, x) in [
                ("draft.taskDetail", &drafts.task_detail),
                ("draft.knowledge", &drafts.knowledge),
                ("draft.capture", &drafts.capture),
            ] {
                if !text.contains(&format!(
                    "- {name}: editing={}, pending={}, reconcileRequired={}, total={}\n",
                    x.editing, x.pending, x.reconcile_required, x.total
                )) {
                    return Err(err(
                        ErrorCode::ExportArtifactCorrupt,
                        "Markdown draft count differs from manifest",
                    ));
                }
            }
            let sections = [
                ("projects", md_section(text, "## 项目", "## 领域")?),
                ("areas", md_section(text, "## 领域", "## 任务类型")?),
                ("taskTypes", md_section(text, "## 任务类型", "## 任务")?),
                ("tasks", md_section(text, "## 任务", "## 想法")?),
                ("ideas", md_section(text, "## 想法", "## 知识卡")?),
                (
                    "knowledgeCards",
                    md_section(text, "## 知识卡", "## 捕获来源")?,
                ),
            ];
            if let Some((key, section)) = sections
                .iter()
                .find(|(key, section)| section.matches("\n### ").count() as i64 != counts[*key])
            {
                return Err(err(
                    ErrorCode::ExportArtifactCorrupt,
                    format!(
                        "Markdown {key} sections {} differ from manifest {}",
                        section.matches("\n### ").count(),
                        counts[*key]
                    ),
                ));
            }
            let tasks = sections[3].1;
            let ideas = sections[4].1;
            let cards = sections[5].1;
            let derived = [
                ("taskDetails", tasks.matches("\n详情 v").count() as i64),
                (
                    "taskDetailLinks",
                    tasks.matches("\n- link `").count() as i64,
                ),
                ("ideaTags", ideas.matches("\n- tag: `").count() as i64),
                (
                    "ideaAttachments",
                    ideas.matches("\n- screenshot: `idea_image_").count() as i64,
                ),
                (
                    "knowledgeCardLinks",
                    cards.matches("\n- link `").count() as i64,
                ),
                (
                    "knowledgeCardTags",
                    cards.matches("\n- tag: `").count() as i64,
                ),
                (
                    "captureSources",
                    md_section(text, "## 捕获来源", "## 想法转换")?
                        .lines()
                        .filter(|x| x.starts_with("- `"))
                        .count() as i64,
                ),
                (
                    "ideaConversions",
                    md_section(text, "## 想法转换", "## 知识关系")?
                        .lines()
                        .filter(|x| x.starts_with("- `"))
                        .count() as i64,
                ),
                (
                    "knowledgeRelations",
                    md_section(text, "## 知识关系", "## 排除项与降级说明")?
                        .lines()
                        .filter(|x| x.starts_with("- `"))
                        .count() as i64,
                ),
                (
                    "trashedProjects",
                    sections[0].1.matches("\n- trashedAt: `—`").count() as i64,
                ),
                (
                    "trashedTasks",
                    tasks.matches("\n- trashedAt: `—`").count() as i64,
                ),
                (
                    "trashedIdeas",
                    ideas.matches("\n- trashedAt: `—`").count() as i64,
                ),
                (
                    "trashedKnowledgeCards",
                    cards.matches("\n- trashedAt: `—`").count() as i64,
                ),
            ];
            for (key, null_count) in &derived[9..] {
                let total_key = match *key {
                    "trashedProjects" => "projects",
                    "trashedTasks" => "tasks",
                    "trashedIdeas" => "ideas",
                    _ => "knowledgeCards",
                };
                if counts[*key] != counts[total_key] - *null_count {
                    return Err(err(
                        ErrorCode::ExportArtifactCorrupt,
                        "Markdown trash count differs from manifest",
                    ));
                }
            }
            if derived[..8]
                .iter()
                .any(|(key, actual)| counts.get(*key) != Some(actual))
            {
                return Err(err(
                    ErrorCode::ExportArtifactCorrupt,
                    "Markdown nested count differs from manifest",
                ));
            }
        }
    }
    Ok(())
}

fn md_section<'a>(text: &'a str, start: &str, end: &str) -> Result<&'a str, WorkbenchError> {
    let start_heading = format!("{start}\n");
    let end_heading = format!("{end}\n");
    let heading_len = start_heading.len();
    let start_at = text.find(&start_heading).ok_or_else(|| {
        err(
            ErrorCode::ExportArtifactCorrupt,
            "Markdown section is missing",
        )
    })?;
    let tail = &text[start_at + heading_len..];
    let end = tail.find(&end_heading).ok_or_else(|| {
        err(
            ErrorCode::ExportArtifactCorrupt,
            "Markdown section boundary is missing",
        )
    })?;
    Ok(&tail[..end])
}

fn csv_records(bytes: &[u8]) -> Result<Vec<Vec<String>>, WorkbenchError> {
    if !bytes.starts_with(&[0xef, 0xbb, 0xbf]) {
        return Err(err(ErrorCode::ExportArtifactCorrupt, "CSV BOM is missing"));
    }
    let mut quoted = false;
    let mut records = Vec::new();
    let mut record = Vec::new();
    let mut field = Vec::new();
    let mut at_field_start = true;
    let mut i = 3;
    while i < bytes.len() {
        if at_field_start {
            if bytes[i] != b'"' {
                return Err(err(
                    ErrorCode::ExportArtifactCorrupt,
                    "CSV cell is not quoted",
                ));
            }
            quoted = true;
            at_field_start = false;
            i += 1;
            continue;
        }
        if quoted {
            if bytes[i] == b'"' {
                if bytes.get(i + 1) == Some(&b'"') {
                    field.push(b'"');
                    i += 2;
                    continue;
                }
                quoted = false;
                i += 1;
                continue;
            }
            field.push(bytes[i]);
            i += 1;
            continue;
        }
        record.push(String::from_utf8(std::mem::take(&mut field)).map_err(serialization)?);
        if bytes[i] == b',' {
            at_field_start = true;
            i += 1;
            continue;
        }
        if bytes.get(i..i + 2) == Some(b"\r\n") {
            records.push(std::mem::take(&mut record));
            at_field_start = true;
            i += 2;
            continue;
        }
        return Err(err(
            ErrorCode::ExportArtifactCorrupt,
            "CSV framing is invalid",
        ));
    }
    if quoted || !at_field_start || record.len() != 0 || records.is_empty() {
        return Err(err(
            ErrorCode::ExportArtifactCorrupt,
            "CSV framing is invalid",
        ));
    }
    Ok(records)
}

fn csv_expected_headers(file: &str) -> &'static [&'static str] {
    match file {
        "projects.csv" => &[
            "id",
            "name",
            "lifecycle",
            "sort_order",
            "last_active_sort_order",
            "version",
            "created_at",
            "updated_at",
            "archived_at",
            "retired_at",
            "trashed_at",
            "pre_trash_archived_at",
            "pre_trash_sort_order",
        ],
        "areas.csv" | "task_types.csv" => &[
            "id",
            "name",
            "lifecycle",
            "sort_order",
            "version",
            "created_at",
            "updated_at",
            "retired_at",
        ],
        "tasks.csv" => &[
            "id",
            "title",
            "status",
            "priority",
            "time_plan_kind",
            "time_plan_date",
            "next_action",
            "project_id",
            "project_name",
            "project_availability",
            "area_id",
            "area_name",
            "area_availability",
            "task_type_id",
            "task_type_name",
            "task_type_availability",
            "is_current",
            "version",
            "repair_fields_json",
            "created_at",
            "updated_at",
            "completed_at",
            "archived_at",
            "trashed_at",
        ],
        "task_details.csv" => &["task_id", "notes", "version", "created_at", "updated_at"],
        "task_detail_links.csv" => &[
            "id",
            "task_id",
            "label",
            "url",
            "sort_order",
            "created_at",
            "updated_at",
        ],
        "ideas.csv" => &[
            "id",
            "title",
            "notes",
            "status",
            "pre_archive_status",
            "version",
            "created_at",
            "updated_at",
            "processed_at",
            "archived_at",
            "trashed_at",
            "image_attachment_id",
            "image_asset_digest",
            "image_file_name",
            "image_mime_type",
            "image_byte_length",
            "image_width",
            "image_height",
        ],
        "idea_tags.csv" => &["idea_id", "tag", "sort_order", "created_at", "updated_at"],
        "idea_conversions.csv" => &[
            "id",
            "idea_id",
            "target_type",
            "target_id",
            "target_title",
            "target_availability",
            "source_title_snapshot",
            "source_notes_snapshot",
            "created_at",
        ],
        "knowledge_cards.csv" => &[
            "id",
            "title",
            "body",
            "lifecycle",
            "version",
            "created_at",
            "updated_at",
            "archived_at",
            "trashed_at",
        ],
        "knowledge_card_links.csv" => &[
            "id",
            "knowledge_card_id",
            "label",
            "url",
            "sort_order",
            "created_at",
            "updated_at",
        ],
        "knowledge_card_tags.csv" => &[
            "knowledge_card_id",
            "tag",
            "sort_order",
            "created_at",
            "updated_at",
        ],
        "knowledge_card_relations.csv" => &[
            "id",
            "knowledge_card_id",
            "target_type",
            "target_id",
            "target_title",
            "target_availability",
            "sort_order",
            "created_at",
            "updated_at",
        ],
        "capture_sources.csv" => &[
            "capture_id",
            "target_type",
            "target_id",
            "target_title",
            "target_availability",
            "committed_at",
        ],
        _ => &[],
    }
}

fn require_object_keys(v: &Value, expected: &[&str], label: &str) -> Result<(), WorkbenchError> {
    let object = v.as_object().ok_or_else(|| {
        err(
            ErrorCode::ExportArtifactCorrupt,
            format!("{label} is not an object"),
        )
    })?;
    let actual = object
        .keys()
        .map(String::as_str)
        .collect::<std::collections::BTreeSet<_>>();
    let expected = expected
        .iter()
        .copied()
        .collect::<std::collections::BTreeSet<_>>();
    if actual != expected {
        return Err(err(
            ErrorCode::ExportArtifactCorrupt,
            format!("{label} field set is invalid"),
        ));
    }
    Ok(())
}
fn missing(id: &str) -> GetPortableExportV1Result {
    GetPortableExportV1Result {
        export_id: id.into(),
        status: "missing".into(),
        format: None,
        created_at: None,
        source: None,
        counts: None,
        draft_summary: None,
        artifact_digest: None,
        files: vec![],
    }
}

fn read_document(
    tx: &rusqlite::Transaction<'_>,
    b: &BindingV2,
) -> Result<ExportDocumentV1, WorkbenchError> {
    let projects = query_projects(tx)?;
    let areas = query_categories(tx, "areas")?;
    let task_types = query_categories(tx, "task_types")?;
    let tasks = query_tasks(tx)?;
    let ideas = query_ideas(tx)?;
    let knowledge_cards = query_knowledge(tx)?;
    let relationships = query_relationships(tx)?;
    let draft_summary = query_drafts(tx)?;
    let mut summary = BTreeMap::new();
    for (k, v) in [
        ("projects", projects.len()),
        ("areas", areas.len()),
        ("taskTypes", task_types.len()),
        ("tasks", tasks.len()),
        (
            "taskDetails",
            tasks.iter().filter(|x| x.detail.is_some()).count(),
        ),
        (
            "taskDetailLinks",
            tasks
                .iter()
                .filter_map(|x| x.detail.as_ref())
                .map(|x| x.links.len())
                .sum(),
        ),
        ("ideas", ideas.len()),
        ("ideaTags", ideas.iter().map(|x| x.tags.len()).sum()),
        (
            "ideaAttachments",
            ideas.iter().filter(|x| x.image.is_some()).count(),
        ),
        ("ideaConversions", relationships.idea_conversions.len()),
        ("knowledgeCards", knowledge_cards.len()),
        (
            "knowledgeCardLinks",
            knowledge_cards.iter().map(|x| x.links.len()).sum(),
        ),
        (
            "knowledgeCardTags",
            knowledge_cards.iter().map(|x| x.tags.len()).sum(),
        ),
        (
            "knowledgeRelations",
            relationships.knowledge_relations.len(),
        ),
        ("captureSources", relationships.capture_sources.len()),
        (
            "trashedTasks",
            tasks.iter().filter(|x| x.trashed_at.is_some()).count(),
        ),
        (
            "trashedProjects",
            projects.iter().filter(|x| x.trashed_at.is_some()).count(),
        ),
        (
            "trashedIdeas",
            ideas.iter().filter(|x| x.trashed_at.is_some()).count(),
        ),
        (
            "trashedKnowledgeCards",
            knowledge_cards
                .iter()
                .filter(|x| x.trashed_at.is_some())
                .count(),
        ),
    ] {
        summary.insert(k.into(), v as i64);
    }
    Ok(ExportDocumentV1 {
        export_format_version: 1,
        source: SourceFull {
            product_id: PRODUCT_ID,
            app_version: b.app_version.clone(),
            schema_version: SCHEMA_VERSION,
            task_dto_version: 2,
            store_generation: b.store_generation.clone(),
            snapshot_boundary: b.snapshot_boundary,
        },
        summary,
        draft_summary,
        data: DataV1 {
            projects,
            areas,
            task_types,
            tasks,
            ideas,
            knowledge_cards,
            relationships,
        },
    })
}

fn query_projects(c: &rusqlite::Connection) -> Result<Vec<ProjectV1>, WorkbenchError> {
    let mut s=c.prepare("SELECT id,name,sort_order,last_active_sort_order,version,created_at,updated_at,archived_at,retired_at,trashed_at,pre_trash_archived_at,pre_trash_sort_order FROM projects ORDER BY id").map_err(storage)?;
    let rows = s
        .query_map([], |r| {
            let archived: Option<String> = r.get(7)?;
            let retired: Option<String> = r.get(8)?;
            let trashed: Option<String> = r.get(9)?;
            let life = if trashed.is_some() {
                "trashed"
            } else if retired.is_some() {
                "retired"
            } else if archived.is_some() {
                "archived"
            } else {
                "active"
            };
            Ok(ProjectV1 {
                id: r.get(0)?,
                name: r.get(1)?,
                lifecycle: life.into(),
                sort_order: r.get(2)?,
                last_active_sort_order: r.get(3)?,
                version: r.get(4)?,
                created_at: r.get(5)?,
                updated_at: r.get(6)?,
                archived_at: archived,
                retired_at: retired,
                trashed_at: trashed,
                pre_trash_archived_at: r.get(10)?,
                pre_trash_sort_order: r.get(11)?,
            })
        })
        .map_err(storage)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(storage)?;
    for project in &rows {
        let valid = if let Some(trashed) = project.trashed_at.as_deref() {
            let from_active = project.retired_at.is_none()
                && project.sort_order.is_none()
                && project.archived_at.as_deref() == Some(trashed)
                && project.pre_trash_archived_at.is_none()
                && project.pre_trash_sort_order.is_some()
                && project.pre_trash_sort_order == project.last_active_sort_order
                && project.pre_trash_sort_order.is_some_and(|value| value >= 0);
            let from_archived = project.retired_at.is_none()
                && project.sort_order.is_none()
                && project.pre_trash_archived_at.is_some()
                && project.archived_at == project.pre_trash_archived_at
                && project.pre_trash_sort_order.is_none()
                && project
                    .last_active_sort_order
                    .is_some_and(|value| value >= 0);
            from_active || from_archived
        } else {
            project.pre_trash_archived_at.is_none() && project.pre_trash_sort_order.is_none()
        };
        if !valid {
            return Err(err(
                ErrorCode::ExportArtifactCorrupt,
                "project lifecycle combination is invalid",
            ));
        }
    }
    Ok(rows)
}
fn query_categories(
    c: &rusqlite::Connection,
    table: &str,
) -> Result<Vec<CategoryV1>, WorkbenchError> {
    let sql=format!("SELECT id,name,sort_order,version,created_at,updated_at,retired_at FROM {table} ORDER BY id");
    let mut s = c.prepare(&sql).map_err(storage)?;
    let rows = s
        .query_map([], |r| {
            let retired: Option<String> = r.get(6)?;
            Ok(CategoryV1 {
                id: r.get(0)?,
                name: r.get(1)?,
                lifecycle: if retired.is_some() {
                    "retired".into()
                } else {
                    "active".into()
                },
                sort_order: r.get(2)?,
                version: r.get(3)?,
                created_at: r.get(4)?,
                updated_at: r.get(5)?,
                retired_at: retired,
            })
        })
        .map_err(storage)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(storage)?;
    Ok(rows)
}
fn reference(
    c: &rusqlite::Connection,
    table: &str,
    id: Option<String>,
) -> Result<Option<RefV1>, WorkbenchError> {
    let Some(id) = id else { return Ok(None) };
    let sql = if table == "projects" {
        "SELECT name,retired_at,archived_at,trashed_at FROM projects WHERE id=?1"
    } else if table == "areas" {
        "SELECT name,retired_at,NULL,NULL FROM areas WHERE id=?1"
    } else {
        "SELECT name,retired_at,NULL,NULL FROM task_types WHERE id=?1"
    };
    let row: Option<(String, Option<String>, Option<String>, Option<String>)> = c
        .query_row(sql, [&id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .optional()
        .map_err(storage)?;
    Ok(Some(match row {
        None => RefV1 {
            id,
            name: None,
            availability: "missing".into(),
        },
        Some((name, retired, archived, trashed)) => RefV1 {
            id,
            name: Some(name),
            availability: if trashed.is_some() {
                "trashed"
            } else if retired.is_some() {
                "retired"
            } else if archived.is_some() {
                "archived"
            } else {
                "active"
            }
            .into(),
        },
    }))
}
fn links(
    c: &rusqlite::Connection,
    table: &str,
    column: &str,
    id: &str,
) -> Result<Vec<LinkV1>, WorkbenchError> {
    let sql=format!("SELECT id,label,url,sort_order,created_at,updated_at FROM {table} WHERE {column}=?1 ORDER BY sort_order,id");
    let mut s = c.prepare(&sql).map_err(storage)?;
    let rows = s
        .query_map([id], |r| {
            Ok(LinkV1 {
                id: r.get(0)?,
                label: r.get(1)?,
                url: r.get(2)?,
                sort_order: r.get(3)?,
                created_at: r.get(4)?,
                updated_at: r.get(5)?,
            })
        })
        .map_err(storage)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(storage)?;
    Ok(rows)
}
fn tags(
    c: &rusqlite::Connection,
    table: &str,
    column: &str,
    id: &str,
) -> Result<Vec<TagV1>, WorkbenchError> {
    let sql=format!("SELECT tag,sort_order,created_at,updated_at FROM {table} WHERE {column}=?1 ORDER BY sort_order,tag");
    let mut s = c.prepare(&sql).map_err(storage)?;
    let rows = s
        .query_map([id], |r| {
            Ok(TagV1 {
                tag: r.get(0)?,
                sort_order: r.get(1)?,
                created_at: r.get(2)?,
                updated_at: r.get(3)?,
            })
        })
        .map_err(storage)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(storage)?;
    Ok(rows)
}
fn query_tasks(c: &rusqlite::Connection) -> Result<Vec<TaskV1>, WorkbenchError> {
    let mut s=c.prepare("SELECT id,title,status,priority,time_plan_kind,time_plan_date,next_action,project_id,area_id,task_type_id,is_current,version,created_at,updated_at,completed_at,archived_at,trashed_at FROM tasks ORDER BY id").map_err(storage)?;
    let raw = s
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, Option<String>>(6)?,
                r.get::<_, Option<String>>(7)?,
                r.get::<_, Option<String>>(8)?,
                r.get::<_, Option<String>>(9)?,
                r.get::<_, i64>(10)?,
                r.get::<_, i64>(11)?,
                r.get::<_, String>(12)?,
                r.get::<_, String>(13)?,
                r.get::<_, Option<String>>(14)?,
                r.get::<_, Option<String>>(15)?,
                r.get::<_, Option<String>>(16)?,
            ))
        })
        .map_err(storage)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(storage)?;
    let mut out = Vec::new();
    for (
        id,
        title,
        status,
        priority,
        kind,
        date,
        next,
        p,
        a,
        t,
        current,
        version,
        created,
        updated,
        completed,
        archived,
        trashed,
    ) in raw
    {
        let valid_time_plan = match kind.as_str() {
            "dated" => date.is_some(),
            "unscheduled" | "short_term" | "long_term" => date.is_none(),
            _ => false,
        };
        let valid_status = status
            .as_deref()
            .is_none_or(|value| matches!(value, "todo" | "in_progress" | "completed" | "archived"));
        let valid_priority = priority
            .as_deref()
            .is_none_or(|value| matches!(value, "urgent" | "high" | "normal" | "low"));
        if !valid_time_plan
            || !valid_status
            || !valid_priority
            || (trashed.is_some() && current != 0)
        {
            return Err(err(
                ErrorCode::ExportArtifactCorrupt,
                "task state is invalid",
            ));
        }
        let mut q=c.prepare("SELECT field_name FROM data_issues WHERE entity_type='task' AND entity_id=?1 AND status='open' ORDER BY field_name").map_err(storage)?;
        let repairs = q
            .query_map([&id], |r| r.get(0))
            .map_err(storage)?
            .collect::<Result<Vec<String>, _>>()
            .map_err(storage)?;
        let detail: Option<(i64, String, String, String)> = c
            .query_row(
                "SELECT version,notes,created_at,updated_at FROM task_details WHERE task_id=?1",
                [&id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()
            .map_err(storage)?;
        let detail = detail
            .map(|(version, notes, created_at, updated_at)| {
                Ok(DetailV1 {
                    version,
                    notes,
                    created_at,
                    updated_at,
                    links: links(c, "task_detail_links", "task_id", &id)?,
                })
            })
            .transpose()?;
        out.push(TaskV1 {
            id: id.clone(),
            title,
            status,
            priority,
            time_plan: TimePlanV1 { kind, date },
            next_action: next,
            project_ref: reference(c, "projects", p)?,
            area_ref: reference(c, "areas", a)?,
            task_type_ref: reference(c, "task_types", t)?,
            is_current: current != 0,
            version,
            repair_fields: repairs,
            created_at: created,
            updated_at: updated,
            completed_at: completed,
            archived_at: archived,
            trashed_at: trashed,
            detail,
        });
    }
    Ok(out)
}
fn query_ideas(c: &rusqlite::Connection) -> Result<Vec<IdeaV1>, WorkbenchError> {
    let mut s=c.prepare("SELECT id,title,notes,status,pre_archive_status,version,created_at,updated_at,processed_at,archived_at,trashed_at FROM ideas ORDER BY id").map_err(storage)?;
    let raw = s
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
                r.get::<_, Option<String>>(9)?,
                r.get::<_, Option<String>>(10)?,
            ))
        })
        .map_err(storage)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(storage)?;
    raw.into_iter()
        .map(
            |(
                id,
                title,
                notes,
                status,
                pre,
                version,
                created,
                updated,
                processed,
                archived,
                trashed,
            )| {
                Ok(IdeaV1 {
                    tags: tags(c, "idea_tags", "idea_id", &id)?,
                    image: query_idea_image(c, &id)?,
                    id,
                    title,
                    notes,
                    status,
                    pre_archive_status: pre,
                    version,
                    created_at: created,
                    updated_at: updated,
                    processed_at: processed,
                    archived_at: archived,
                    trashed_at: trashed,
                })
            },
        )
        .collect()
}
fn query_idea_image(
    c: &rusqlite::Connection,
    idea_id: &str,
) -> Result<Option<IdeaImageExportV1>, WorkbenchError> {
    c.query_row(
        "SELECT id,asset_digest,object_key,mime_type,byte_length,width,height FROM idea_attachments WHERE idea_id=?1",
        [idea_id],
        |r| {
            let object_key: String = r.get(2)?;
            Ok(IdeaImageExportV1 {
                attachment_id: r.get(0)?,
                asset_digest: r.get(1)?,
                file_name: format!("idea_image_{object_key}"),
                mime_type: r.get(3)?,
                byte_length: r.get(4)?,
                width: r.get(5)?,
                height: r.get(6)?,
            })
        },
    )
    .optional()
    .map_err(storage)
}
fn render_idea_image_files(
    root: &Path,
    document: &ExportDocumentV1,
) -> Result<Vec<RenderedFile>, WorkbenchError> {
    let mut unique = BTreeMap::<String, (&IdeaImageExportV1, String)>::new();
    for image in document
        .data
        .ideas
        .iter()
        .filter_map(|idea| idea.image.as_ref())
    {
        let extension = match image.mime_type.as_str() {
            "image/png" => "png",
            "image/jpeg" => "jpg",
            "image/webp" => "webp",
            _ => {
                return Err(err(
                    ErrorCode::ExportArtifactCorrupt,
                    "idea image MIME type is invalid",
                ))
            }
        };
        let object_key = format!("{}.{}", image.asset_digest, extension);
        if image.file_name != format!("idea_image_{object_key}") {
            return Err(err(
                ErrorCode::ExportArtifactCorrupt,
                "idea image export key is invalid",
            ));
        }
        unique.insert(image.file_name.clone(), (image, object_key));
    }
    let mut files = Vec::with_capacity(unique.len());
    for (name, (image, object_key)) in unique {
        let path = root.join("data/assets/ideas").join(object_key);
        let metadata = fs::symlink_metadata(&path).map_err(storage)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if !metadata.is_file() || metadata.file_type().is_symlink() || metadata.nlink() != 1 {
                return Err(err(
                    ErrorCode::ExportArtifactCorrupt,
                    "idea image is not a private regular file",
                ));
            }
        }
        let bytes = fs::read(path).map_err(storage)?;
        if bytes.len() as i64 != image.byte_length || hex(&bytes) != image.asset_digest {
            return Err(err(
                ErrorCode::ExportArtifactCorrupt,
                "idea image bytes differ from metadata",
            ));
        }
        files.push(RenderedFile {
            name,
            media_type: image.mime_type.clone(),
            bytes,
        });
    }
    Ok(files)
}
fn query_knowledge(c: &rusqlite::Connection) -> Result<Vec<KnowledgeV1>, WorkbenchError> {
    let mut s=c.prepare("SELECT id,title,body,archived_at,version,created_at,updated_at,trashed_at FROM knowledge_cards ORDER BY id").map_err(storage)?;
    let raw = s
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, Option<String>>(7)?,
            ))
        })
        .map_err(storage)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(storage)?;
    raw.into_iter()
        .map(
            |(id, title, body, archived, version, created, updated, trashed)| {
                Ok(KnowledgeV1 {
                    links: links(c, "knowledge_card_links", "card_id", &id)?,
                    tags: tags(c, "knowledge_card_tags", "card_id", &id)?,
                    id,
                    title,
                    body,
                    lifecycle: if trashed.is_some() {
                        "trashed"
                    } else if archived.is_some() {
                        "archived"
                    } else {
                        "active"
                    }
                    .into(),
                    version,
                    created_at: created,
                    updated_at: updated,
                    archived_at: archived,
                    trashed_at: trashed,
                })
            },
        )
        .collect()
}
fn target(
    c: &rusqlite::Connection,
    kind: &str,
    id: &str,
) -> Result<(Option<String>, String), WorkbenchError> {
    let sql = match kind {
        "task" => "SELECT title,status,NULL,trashed_at FROM tasks WHERE id=?1",
        "idea" => "SELECT title,status,NULL,trashed_at FROM ideas WHERE id=?1",
        "project" => "SELECT name,retired_at,archived_at,trashed_at FROM projects WHERE id=?1",
        "knowledge" => "SELECT title,NULL,archived_at,trashed_at FROM knowledge_cards WHERE id=?1",
        _ => {
            return Err(err(
                ErrorCode::ExportArtifactCorrupt,
                "relation target type is invalid",
            ))
        }
    };
    let row: Option<(String, Option<String>, Option<String>, Option<String>)> = c
        .query_row(sql, [id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .optional()
        .map_err(storage)?;
    let Some((title, state, archived, trashed)) = row else {
        return Ok((None, "missing".into()));
    };
    let a = if trashed.is_some() {
        "trashed"
    } else {
        match kind {
            "task" => match state.as_deref() {
                Some("archived") => "archived",
                Some("completed") => "completed",
                Some("todo" | "in_progress") => "active",
                None => "repair_required",
                _ => return Err(err(ErrorCode::ExportArtifactCorrupt, "task state invalid")),
            },
            "idea" => match state.as_deref() {
                Some("archived") => "archived",
                Some("processed") => "processed",
                Some("inbox") => "active",
                _ => return Err(err(ErrorCode::ExportArtifactCorrupt, "idea state invalid")),
            },
            "project" => {
                if state.is_some() {
                    "retired"
                } else if archived.is_some() {
                    "archived"
                } else {
                    "active"
                }
            }
            "knowledge" => {
                if archived.is_some() {
                    "archived"
                } else {
                    "active"
                }
            }
            _ => unreachable!(),
        }
    };
    Ok((Some(title), a.into()))
}
fn query_relationships(c: &rusqlite::Connection) -> Result<RelationshipsV1, WorkbenchError> {
    let mut captures = Vec::new();
    {
        let mut s=c.prepare("SELECT capture_id,target_type,coalesce(task_id,idea_id),committed_at FROM capture_commits ORDER BY capture_id,target_type,coalesce(task_id,idea_id)").map_err(storage)?;
        for row in s
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })
            .map_err(storage)?
        {
            let (id, k, t, at) = row.map_err(storage)?;
            let (title, a) = target(c, &k, &t)?;
            captures.push(CaptureSourceV1 {
                capture_id: id,
                target_type: k,
                target_id: t,
                target_title: title,
                target_availability: a,
                committed_at: at,
            });
        }
    }
    let mut conversions = Vec::new();
    {
        let mut s=c.prepare("SELECT id,idea_id,target_type,coalesce(task_id,project_id,knowledge_card_id),source_title_snapshot,source_notes_snapshot,created_at FROM idea_conversions ORDER BY idea_id,target_type,coalesce(task_id,project_id,knowledge_card_id),id").map_err(storage)?;
        for row in s
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                ))
            })
            .map_err(storage)?
        {
            let (id, src, k, t, st, sn, at) = row.map_err(storage)?;
            let (title, a) = target(c, &k, &t)?;
            conversions.push(IdeaConversionV1 {
                id,
                idea_id: src,
                target_type: k,
                target_id: t,
                target_title: title,
                target_availability: a,
                source_title_snapshot: st,
                source_notes_snapshot: sn,
                created_at: at,
            });
        }
    }
    let mut knowledge = Vec::new();
    {
        let mut s=c.prepare("SELECT id,card_id,target_type,target_id,sort_order,created_at,updated_at FROM knowledge_card_relations ORDER BY card_id,target_type,target_id,id").map_err(storage)?;
        for row in s
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                ))
            })
            .map_err(storage)?
        {
            let (id, src, k, t, sort, created, updated) = row.map_err(storage)?;
            let (title, a) = target(c, &k, &t)?;
            knowledge.push(KnowledgeRelationV1 {
                id,
                knowledge_card_id: src,
                target_type: k,
                target_id: t,
                target_title: title,
                target_availability: a,
                sort_order: sort,
                created_at: created,
                updated_at: updated,
            });
        }
    }
    Ok(RelationshipsV1 {
        capture_sources: captures,
        idea_conversions: conversions,
        knowledge_relations: knowledge,
    })
}
fn query_drafts(c: &rusqlite::Connection) -> Result<DraftSummaryV1, WorkbenchError> {
    fn one(
        c: &rusqlite::Connection,
        table: &str,
        column: &str,
    ) -> Result<DraftCountsV1, WorkbenchError> {
        let sql=format!("SELECT coalesce(sum({column}='editing'),0),coalesce(sum({column}='pending'),0),coalesce(sum({column}='reconcile_required'),0),count(*) FROM {table}");
        c.query_row(&sql, [], |r| {
            Ok(DraftCountsV1 {
                editing: r.get(0)?,
                pending: r.get(1)?,
                reconcile_required: r.get(2)?,
                total: r.get(3)?,
            })
        })
        .map_err(storage)
    }
    Ok(DraftSummaryV1 {
        task_detail: one(c, "durable_drafts", "state")?,
        knowledge: one(c, "knowledge_drafts", "state")?,
        capture: one(c, "capture_drafts", "save_state")?,
    })
}

fn render_files(
    format: PortableExportFormat,
    d: &ExportDocumentV1,
) -> Result<Vec<RenderedFile>, WorkbenchError> {
    match format {
        PortableExportFormat::Json => Ok(vec![RenderedFile {
            name: "export.json".into(),
            media_type: "application/json".into(),
            bytes: serde_json::to_vec(d).map_err(serialization)?,
        }]),
        PortableExportFormat::Csv => render_csv(d),
        PortableExportFormat::Markdown => render_markdown(d),
    }
}
fn cell(v: impl Into<String>) -> String {
    let mut s = v.into();
    let first = s.trim_start().chars().next();
    if matches!(first, Some('=' | '+' | '-' | '@')) {
        s.insert(0, '\t');
    }
    format!("\"{}\"", s.replace('"', "\"\""))
}
fn opt(v: &Option<impl ToString>) -> String {
    cell(v.as_ref().map(ToString::to_string).unwrap_or_default())
}
fn csv_file(name: &str, headers: &[&str], rows: Vec<Vec<String>>) -> RenderedFile {
    let mut text = String::from("\u{feff}");
    text.push_str(
        &headers
            .iter()
            .map(|h| cell(*h))
            .collect::<Vec<_>>()
            .join(","),
    );
    text.push_str("\r\n");
    for row in rows {
        text.push_str(&row.join(","));
        text.push_str("\r\n");
    }
    RenderedFile {
        name: name.into(),
        media_type: "text/csv".into(),
        bytes: text.into_bytes(),
    }
}
fn render_csv(d: &ExportDocumentV1) -> Result<Vec<RenderedFile>, WorkbenchError> {
    let x = &d.data;
    let mut out = Vec::new();
    out.push(csv_file(
        "projects.csv",
        &[
            "id",
            "name",
            "lifecycle",
            "sort_order",
            "last_active_sort_order",
            "version",
            "created_at",
            "updated_at",
            "archived_at",
            "retired_at",
            "trashed_at",
            "pre_trash_archived_at",
            "pre_trash_sort_order",
        ],
        x.projects
            .iter()
            .map(|p| {
                vec![
                    cell(&p.id),
                    cell(&p.name),
                    cell(&p.lifecycle),
                    opt(&p.sort_order),
                    opt(&p.last_active_sort_order),
                    cell(p.version.to_string()),
                    cell(&p.created_at),
                    cell(&p.updated_at),
                    opt(&p.archived_at),
                    opt(&p.retired_at),
                    opt(&p.trashed_at),
                    opt(&p.pre_trash_archived_at),
                    opt(&p.pre_trash_sort_order),
                ]
            })
            .collect(),
    ));
    for (name, items) in [("areas.csv", &x.areas), ("task_types.csv", &x.task_types)] {
        out.push(csv_file(
            name,
            &[
                "id",
                "name",
                "lifecycle",
                "sort_order",
                "version",
                "created_at",
                "updated_at",
                "retired_at",
            ],
            items
                .iter()
                .map(|p| {
                    vec![
                        cell(&p.id),
                        cell(&p.name),
                        cell(&p.lifecycle),
                        opt(&p.sort_order),
                        cell(p.version.to_string()),
                        cell(&p.created_at),
                        cell(&p.updated_at),
                        opt(&p.retired_at),
                    ]
                })
                .collect(),
        ));
    }
    out.push(csv_file(
        "tasks.csv",
        &[
            "id",
            "title",
            "status",
            "priority",
            "time_plan_kind",
            "time_plan_date",
            "next_action",
            "project_id",
            "project_name",
            "project_availability",
            "area_id",
            "area_name",
            "area_availability",
            "task_type_id",
            "task_type_name",
            "task_type_availability",
            "is_current",
            "version",
            "repair_fields_json",
            "created_at",
            "updated_at",
            "completed_at",
            "archived_at",
            "trashed_at",
        ],
        x.tasks
            .iter()
            .map(|t| {
                let rf = serde_json::to_string(&t.repair_fields).unwrap_or_default();
                vec![
                    cell(&t.id),
                    cell(&t.title),
                    opt(&t.status),
                    opt(&t.priority),
                    cell(&t.time_plan.kind),
                    opt(&t.time_plan.date),
                    opt(&t.next_action),
                    opt(&t.project_ref.as_ref().map(|v| &v.id)),
                    opt(&t.project_ref.as_ref().and_then(|v| v.name.as_ref())),
                    opt(&t.project_ref.as_ref().map(|v| &v.availability)),
                    opt(&t.area_ref.as_ref().map(|v| &v.id)),
                    opt(&t.area_ref.as_ref().and_then(|v| v.name.as_ref())),
                    opt(&t.area_ref.as_ref().map(|v| &v.availability)),
                    opt(&t.task_type_ref.as_ref().map(|v| &v.id)),
                    opt(&t.task_type_ref.as_ref().and_then(|v| v.name.as_ref())),
                    opt(&t.task_type_ref.as_ref().map(|v| &v.availability)),
                    cell(t.is_current.to_string()),
                    cell(t.version.to_string()),
                    cell(rf),
                    cell(&t.created_at),
                    cell(&t.updated_at),
                    opt(&t.completed_at),
                    opt(&t.archived_at),
                    opt(&t.trashed_at),
                ]
            })
            .collect(),
    ));
    out.push(csv_file(
        "task_details.csv",
        &["task_id", "notes", "version", "created_at", "updated_at"],
        x.tasks
            .iter()
            .filter_map(|t| {
                t.detail.as_ref().map(|v| {
                    vec![
                        cell(&t.id),
                        cell(&v.notes),
                        cell(v.version.to_string()),
                        cell(&v.created_at),
                        cell(&v.updated_at),
                    ]
                })
            })
            .collect(),
    ));
    out.push(csv_file(
        "task_detail_links.csv",
        &[
            "id",
            "task_id",
            "label",
            "url",
            "sort_order",
            "created_at",
            "updated_at",
        ],
        x.tasks
            .iter()
            .flat_map(|t| {
                t.detail.iter().flat_map(|d| {
                    d.links.iter().map(|l| {
                        vec![
                            cell(&l.id),
                            cell(&t.id),
                            opt(&l.label),
                            cell(&l.url),
                            cell(l.sort_order.to_string()),
                            cell(&l.created_at),
                            cell(&l.updated_at),
                        ]
                    })
                })
            })
            .collect(),
    ));
    out.push(csv_file(
        "ideas.csv",
        &[
            "id",
            "title",
            "notes",
            "status",
            "pre_archive_status",
            "version",
            "created_at",
            "updated_at",
            "processed_at",
            "archived_at",
            "trashed_at",
            "image_attachment_id",
            "image_asset_digest",
            "image_file_name",
            "image_mime_type",
            "image_byte_length",
            "image_width",
            "image_height",
        ],
        x.ideas
            .iter()
            .map(|v| {
                vec![
                    cell(&v.id),
                    cell(&v.title),
                    cell(&v.notes),
                    cell(&v.status),
                    opt(&v.pre_archive_status),
                    cell(v.version.to_string()),
                    cell(&v.created_at),
                    cell(&v.updated_at),
                    opt(&v.processed_at),
                    opt(&v.archived_at),
                    opt(&v.trashed_at),
                    opt(&v.image.as_ref().map(|image| image.attachment_id.clone())),
                    opt(&v.image.as_ref().map(|image| image.asset_digest.clone())),
                    opt(&v.image.as_ref().map(|image| image.file_name.clone())),
                    opt(&v.image.as_ref().map(|image| image.mime_type.clone())),
                    opt(&v.image.as_ref().map(|image| image.byte_length.to_string())),
                    opt(&v.image.as_ref().map(|image| image.width.to_string())),
                    opt(&v.image.as_ref().map(|image| image.height.to_string())),
                ]
            })
            .collect(),
    ));
    out.push(csv_file(
        "idea_tags.csv",
        &["idea_id", "tag", "sort_order", "created_at", "updated_at"],
        x.ideas
            .iter()
            .flat_map(|v| {
                v.tags.iter().map(|t| {
                    vec![
                        cell(&v.id),
                        cell(&t.tag),
                        cell(t.sort_order.to_string()),
                        cell(&t.created_at),
                        cell(&t.updated_at),
                    ]
                })
            })
            .collect(),
    ));
    out.push(csv_file(
        "idea_conversions.csv",
        &[
            "id",
            "idea_id",
            "target_type",
            "target_id",
            "target_title",
            "target_availability",
            "source_title_snapshot",
            "source_notes_snapshot",
            "created_at",
        ],
        x.relationships
            .idea_conversions
            .iter()
            .map(|v| {
                vec![
                    cell(&v.id),
                    cell(&v.idea_id),
                    cell(&v.target_type),
                    cell(&v.target_id),
                    opt(&v.target_title),
                    cell(&v.target_availability),
                    cell(&v.source_title_snapshot),
                    cell(&v.source_notes_snapshot),
                    cell(&v.created_at),
                ]
            })
            .collect(),
    ));
    out.push(csv_file(
        "knowledge_cards.csv",
        &[
            "id",
            "title",
            "body",
            "lifecycle",
            "version",
            "created_at",
            "updated_at",
            "archived_at",
            "trashed_at",
        ],
        x.knowledge_cards
            .iter()
            .map(|v| {
                vec![
                    cell(&v.id),
                    cell(&v.title),
                    cell(&v.body),
                    cell(&v.lifecycle),
                    cell(v.version.to_string()),
                    cell(&v.created_at),
                    cell(&v.updated_at),
                    opt(&v.archived_at),
                    opt(&v.trashed_at),
                ]
            })
            .collect(),
    ));
    out.push(csv_file(
        "knowledge_card_links.csv",
        &[
            "id",
            "knowledge_card_id",
            "label",
            "url",
            "sort_order",
            "created_at",
            "updated_at",
        ],
        x.knowledge_cards
            .iter()
            .flat_map(|v| {
                v.links.iter().map(|l| {
                    vec![
                        cell(&l.id),
                        cell(&v.id),
                        opt(&l.label),
                        cell(&l.url),
                        cell(l.sort_order.to_string()),
                        cell(&l.created_at),
                        cell(&l.updated_at),
                    ]
                })
            })
            .collect(),
    ));
    out.push(csv_file(
        "knowledge_card_tags.csv",
        &[
            "knowledge_card_id",
            "tag",
            "sort_order",
            "created_at",
            "updated_at",
        ],
        x.knowledge_cards
            .iter()
            .flat_map(|v| {
                v.tags.iter().map(|t| {
                    vec![
                        cell(&v.id),
                        cell(&t.tag),
                        cell(t.sort_order.to_string()),
                        cell(&t.created_at),
                        cell(&t.updated_at),
                    ]
                })
            })
            .collect(),
    ));
    out.push(csv_file(
        "knowledge_card_relations.csv",
        &[
            "id",
            "knowledge_card_id",
            "target_type",
            "target_id",
            "target_title",
            "target_availability",
            "sort_order",
            "created_at",
            "updated_at",
        ],
        x.relationships
            .knowledge_relations
            .iter()
            .map(|v| {
                vec![
                    cell(&v.id),
                    cell(&v.knowledge_card_id),
                    cell(&v.target_type),
                    cell(&v.target_id),
                    opt(&v.target_title),
                    cell(&v.target_availability),
                    cell(v.sort_order.to_string()),
                    cell(&v.created_at),
                    cell(&v.updated_at),
                ]
            })
            .collect(),
    ));
    out.push(csv_file(
        "capture_sources.csv",
        &[
            "capture_id",
            "target_type",
            "target_id",
            "target_title",
            "target_availability",
            "committed_at",
        ],
        x.relationships
            .capture_sources
            .iter()
            .map(|v| {
                vec![
                    cell(&v.capture_id),
                    cell(&v.target_type),
                    cell(&v.target_id),
                    opt(&v.target_title),
                    cell(&v.target_availability),
                    cell(&v.committed_at),
                ]
            })
            .collect(),
    ));
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}
fn md_escape(s: &str) -> String {
    s.replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\\', "\\\\")
        .replace('|', "\\|")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('\n', "<br>")
}
fn fenced_text(value: &str) -> String {
    let value = value.replace("\r\n", "\n").replace('\r', "\n");
    let longest = value
        .split(|character| character != '`')
        .map(str::len)
        .max()
        .unwrap_or(0);
    let fence = "`".repeat((longest + 1).max(3));
    format!("{fence}text\n{value}\n{fence}\n")
}
fn shown(value: Option<&str>) -> &str {
    value.unwrap_or("—")
}
fn render_markdown(d: &ExportDocumentV1) -> Result<Vec<RenderedFile>, WorkbenchError> {
    let mut s=format!("# 集思导出\n\n> 不可用于备份恢复。\n\n## 源快照\n\n- productId: `{}`\n- appVersion: `{}`\n- schemaVersion: `{}`\n- taskDtoVersion: `2`\n- storeGeneration: `{}`\n- snapshotBoundary: `{}`\n\n## 对象与草稿计数\n\n",PRODUCT_ID,d.source.app_version,SCHEMA_VERSION,d.source.store_generation,d.source.snapshot_boundary);
    for (k, v) in &d.summary {
        s.push_str(&format!("- {}: {}\n", k, v));
    }
    for (name, counts) in [
        ("draft.taskDetail", &d.draft_summary.task_detail),
        ("draft.knowledge", &d.draft_summary.knowledge),
        ("draft.capture", &d.draft_summary.capture),
    ] {
        s.push_str(&format!(
            "- {name}: editing={}, pending={}, reconcileRequired={}, total={}\n",
            counts.editing, counts.pending, counts.reconcile_required, counts.total
        ));
    }
    s.push_str("\n## 项目\n");
    for v in &d.data.projects {
        s.push_str(&format!("\n### {} (`{}`)\n\n- lifecycle: `{}`\n- sortOrder: `{}`\n- lastActiveSortOrder: `{}`\n- version: `{}`\n- createdAt: `{}`\n- updatedAt: `{}`\n- archivedAt: `{}`\n- retiredAt: `{}`\n- trashedAt: `{}`\n- preTrashArchivedAt: `{}`\n- preTrashSortOrder: `{}`\n",md_escape(&v.name),v.id,v.lifecycle,v.sort_order.map(|x|x.to_string()).unwrap_or_else(||"—".into()),v.last_active_sort_order.map(|x|x.to_string()).unwrap_or_else(||"—".into()),v.version,v.created_at,v.updated_at,shown(v.archived_at.as_deref()),shown(v.retired_at.as_deref()),shown(v.trashed_at.as_deref()),shown(v.pre_trash_archived_at.as_deref()),v.pre_trash_sort_order.map(|x|x.to_string()).unwrap_or_else(||"—".into())));
    }
    for (title, items) in [("领域", &d.data.areas), ("任务类型", &d.data.task_types)] {
        s.push_str(&format!("\n## {title}\n"));
        for v in items {
            s.push_str(&format!("\n### {} (`{}`)\n\n- lifecycle: `{}`\n- sortOrder: `{}`\n- version: `{}`\n- createdAt: `{}`\n- updatedAt: `{}`\n- retiredAt: `{}`\n",md_escape(&v.name),v.id,v.lifecycle,v.sort_order.map(|x|x.to_string()).unwrap_or_else(||"—".into()),v.version,v.created_at,v.updated_at,shown(v.retired_at.as_deref())));
        }
    }
    s.push_str("\n## 任务\n");
    for v in &d.data.tasks {
        s.push_str(&format!("\n### {} (`{}`)\n\n- status: `{}`\n- priority: `{}`\n- timePlan: `{}` / `{}`\n- nextAction: `{}`\n- projectRef: `{}`\n- areaRef: `{}`\n- taskTypeRef: `{}`\n- isCurrent: `{}`\n- version: `{}`\n- repairFields: `{}`\n- createdAt: `{}`\n- updatedAt: `{}`\n- completedAt: `{}`\n- archivedAt: `{}`\n- trashedAt: `{}`\n",md_escape(&v.title),v.id,shown(v.status.as_deref()),shown(v.priority.as_deref()),v.time_plan.kind,shown(v.time_plan.date.as_deref()),shown(v.next_action.as_deref()),v.project_ref.as_ref().map(|r|format!("{}:{}",r.id,r.availability)).unwrap_or_else(||"—".into()),v.area_ref.as_ref().map(|r|format!("{}:{}",r.id,r.availability)).unwrap_or_else(||"—".into()),v.task_type_ref.as_ref().map(|r|format!("{}:{}",r.id,r.availability)).unwrap_or_else(||"—".into()),v.is_current,v.version,serde_json::to_string(&v.repair_fields).unwrap_or_default(),v.created_at,v.updated_at,shown(v.completed_at.as_deref()),shown(v.archived_at.as_deref()),shown(v.trashed_at.as_deref())));
        if let Some(detail) = &v.detail {
            s.push_str(&format!(
                "\n详情 v{}，createdAt `{}`，updatedAt `{}`\n\n",
                detail.version, detail.created_at, detail.updated_at
            ));
            s.push_str(&fenced_text(&detail.notes));
            for link in &detail.links {
                s.push_str(&format!(
                    "- link `{}`: {} <{}> order={}\n",
                    link.id,
                    md_escape(link.label.as_deref().unwrap_or("")),
                    md_escape(&link.url),
                    link.sort_order
                ));
            }
        }
    }
    s.push_str("\n## 想法\n");
    for v in &d.data.ideas {
        s.push_str(&format!("\n### {} (`{}`)\n\n- status: `{}`\n- preArchiveStatus: `{}`\n- version: `{}`\n- createdAt: `{}`\n- updatedAt: `{}`\n- processedAt: `{}`\n- archivedAt: `{}`\n- trashedAt: `{}`\n",md_escape(&v.title),v.id,v.status,shown(v.pre_archive_status.as_deref()),v.version,v.created_at,v.updated_at,shown(v.processed_at.as_deref()),shown(v.archived_at.as_deref()),shown(v.trashed_at.as_deref())));
        for tag in &v.tags {
            s.push_str(&format!(
                "- tag: `{}`; sortOrder={}; createdAt=`{}`; updatedAt=`{}`\n",
                md_escape(&tag.tag),
                tag.sort_order,
                tag.created_at,
                tag.updated_at
            ));
        }
        if let Some(image) = &v.image {
            s.push_str(&format!(
                "- screenshot: `{}`; mime=`{}`; bytes={}; size={}x{}\n",
                image.file_name, image.mime_type, image.byte_length, image.width, image.height
            ));
        }
        s.push_str(&fenced_text(&v.notes));
    }
    s.push_str("\n## 知识卡\n");
    for v in &d.data.knowledge_cards {
        s.push_str(&format!("\n### {} (`{}`)\n\n- lifecycle: `{}`\n- version: `{}`\n- createdAt: `{}`\n- updatedAt: `{}`\n- archivedAt: `{}`\n- trashedAt: `{}`\n",md_escape(&v.title),v.id,v.lifecycle,v.version,v.created_at,v.updated_at,shown(v.archived_at.as_deref()),shown(v.trashed_at.as_deref())));
        for tag in &v.tags {
            s.push_str(&format!(
                "- tag: `{}`; sortOrder={}; createdAt=`{}`; updatedAt=`{}`\n",
                md_escape(&tag.tag),
                tag.sort_order,
                tag.created_at,
                tag.updated_at
            ));
        }
        s.push_str(&fenced_text(&v.body));
        for link in &v.links {
            s.push_str(&format!(
                "- link `{}`: {} <{}> order={}\n",
                link.id,
                md_escape(link.label.as_deref().unwrap_or("")),
                md_escape(&link.url),
                link.sort_order
            ));
        }
    }
    s.push_str("\n## 捕获来源\n\n");
    for v in &d.data.relationships.capture_sources {
        s.push_str(&format!(
            "- `{}` -> {} `{}` / {} / {}; committedAt=`{}`\n",
            v.capture_id,
            v.target_type,
            v.target_id,
            md_escape(v.target_title.as_deref().unwrap_or("—")),
            v.target_availability,
            v.committed_at
        ));
    }
    s.push_str("\n## 想法转换\n\n");
    for v in &d.data.relationships.idea_conversions {
        s.push_str(&format!(
            "- `{}` idea `{}` -> {} `{}` / {} / {}; createdAt=`{}`\n",
            v.id,
            v.idea_id,
            v.target_type,
            v.target_id,
            md_escape(v.target_title.as_deref().unwrap_or("—")),
            v.target_availability,
            v.created_at
        ));
        s.push_str(&fenced_text(&v.source_title_snapshot));
        s.push_str(&fenced_text(&v.source_notes_snapshot));
    }
    s.push_str("\n## 知识关系\n\n");
    for v in &d.data.relationships.knowledge_relations {
        s.push_str(&format!(
            "- `{}` knowledge `{}` -> {} `{}` / {} / {}, order={}, createdAt=`{}`, updatedAt=`{}`\n",
            v.id,
            v.knowledge_card_id,
            v.target_type,
            v.target_id,
            md_escape(v.target_title.as_deref().unwrap_or("—")),
            v.target_availability,
            v.sort_order,
            v.created_at,
            v.updated_at
        ));
    }
    s.push_str("## 排除项与降级说明\n\n- not_restorable\n- operation_receipts excluded\n- credentials_and_tokens excluded\n");
    Ok(vec![RenderedFile {
        name: "export.md".into(),
        media_type: "text/markdown".into(),
        bytes: s.into_bytes(),
    }])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::domain::OperationContext;
    use crate::data::idea_attachments::{synthetic_png_bytes, UploadIdeaImageV1Request};
    use crate::data::ideas::IdeaPayload;
    use crate::data::store::{StoreBootstrap, TestStoreRoot};

    #[test]
    fn portable_export_includes_image_metadata_and_verified_binary() {
        let root = TestStoreRoot::new();
        let mut service = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        let bytes = synthetic_png_bytes(200, 100, b"portable-image");
        let uploaded = service
            .upload_idea_image_v1(&UploadIdeaImageV1Request {
                schema_version: 1,
                mime_type: "image/png".into(),
                data_base64: BASE64.encode(&bytes),
                width: 200,
                height: 100,
            })
            .unwrap();
        let generation = service.store_generation().unwrap();
        service
            .create_idea_with_image_v1(
                &OperationContext {
                    operation_id: Uuid::new_v4().hyphenated().to_string(),
                    store_generation: generation.clone(),
                },
                &Uuid::new_v4().hyphenated().to_string(),
                &Uuid::new_v4().hyphenated().to_string(),
                &IdeaPayload {
                    title: "导出截图".into(),
                    notes: String::new(),
                    tags: vec![],
                },
                &uploaded,
            )
            .unwrap();
        let result = service
            .create_portable_export_v1(&CreatePortableExportV1Request {
                schema_version: 1,
                format: PortableExportFormat::Json,
                store_generation: generation,
                operation_id: Uuid::new_v4().hyphenated().to_string(),
            })
            .unwrap();
        let file_name = format!("idea_image_{}", uploaded.object_key);
        let descriptor = result
            .files
            .iter()
            .find(|file| file.name == file_name)
            .unwrap();
        assert_eq!(descriptor.media_type, "image/png");
        assert_eq!(descriptor.sha256, uploaded.asset_digest);
        assert_eq!(
            fs::read(
                service
                    .store
                    .root
                    .join("exports")
                    .join(result.export_id)
                    .join(file_name)
            )
            .unwrap(),
            bytes
        );
    }
    #[test]
    fn empty_store_all_formats_and_replay() {
        let root = TestStoreRoot::new();
        let store = StoreBootstrap::open_for_test(&root).unwrap();
        let mut service = D2Service::from_store(store);
        let generation = service.store_generation().unwrap();
        for format in [
            PortableExportFormat::Json,
            PortableExportFormat::Csv,
            PortableExportFormat::Markdown,
        ] {
            let request = CreatePortableExportV1Request {
                schema_version: 1,
                format,
                store_generation: generation.clone(),
                operation_id: Uuid::new_v4().hyphenated().to_string(),
            };
            let before = service.store.metadata().unwrap();
            let first = service.create_portable_export_v1(&request).unwrap();
            let second = service.create_portable_export_v1(&request).unwrap();
            assert!(!first.replayed && second.replayed);
            assert_eq!(first.export_id, second.export_id);
            assert_eq!(first.artifact_digest, second.artifact_digest);
            assert_eq!(service.store.metadata().unwrap(), before);
            read_manifest(&service.store.root, &first.export_id).unwrap();
            let got = service
                .get_portable_export_v1(&GetPortableExportV1Request {
                    schema_version: 1,
                    export_id: first.export_id.clone(),
                })
                .unwrap();
            assert_eq!(got.status, "available");
            assert_eq!(
                got.files.len(),
                if format == PortableExportFormat::Csv {
                    14
                } else {
                    1
                }
            );
            for file in got.files {
                let mut cursor = 0;
                let mut bytes = Vec::new();
                loop {
                    let part = service
                        .read_portable_export_file_v1(&ReadPortableExportFileV1Request {
                            schema_version: 1,
                            export_id: first.export_id.clone(),
                            file_key: file.name.clone(),
                            cursor,
                            limit: 7,
                        })
                        .unwrap();
                    bytes.extend(BASE64.decode(part.data_base64).unwrap());
                    if part.eof {
                        break;
                    }
                    cursor = part.next_cursor.unwrap();
                }
                assert_eq!(hex(&bytes), file.sha256);
            }
        }
    }

    #[test]
    fn synthetic_v7_trash_and_draft_secrets_export_in_all_formats() {
        let root = TestStoreRoot::new();
        let store = StoreBootstrap::open_for_test(&root).unwrap();
        let mut service = D2Service::from_store(store);
        let at = "2026-09-04T01:02:03.000000Z";
        let archived = "2026-09-03T01:02:03.000000Z";
        let secret = "EXPORT_MUST_NOT_LEAK_DRAFT_SECRET_7F6E";
        service.store.connection.execute_batch(&format!(r#"
INSERT INTO projects(id,name,normalized_name,sort_order,last_active_sort_order,version,created_at,updated_at,archived_at,retired_at,trashed_at,pre_trash_archived_at,pre_trash_sort_order) VALUES('00000000-0000-4000-8000-000000000101','=Project','export-project',NULL,0,2,'{at}','{at}','{at}',NULL,'{at}',NULL,0);
INSERT INTO tasks(id,title,status,priority,next_action,project_id,area_id,task_type_id,is_current,version,created_at,updated_at,completed_at,archived_at,trashed_at,time_plan_kind,time_plan_date) VALUES('00000000-0000-4000-8000-000000000102','task','todo','normal',NULL,'00000000-0000-4000-8000-000000000101',NULL,NULL,0,2,'{at}','{at}',NULL,NULL,'{at}','dated','2026-09-04');
INSERT INTO task_details(task_id,notes,version,created_at,updated_at) VALUES('00000000-0000-4000-8000-000000000102','detail ````` multiline',1,'{at}','{at}');
INSERT INTO task_detail_links(id,task_id,label,url,sort_order,created_at,updated_at) VALUES('00000000-0000-4000-8000-000000000103','00000000-0000-4000-8000-000000000102','label','https://example.invalid',0,'{at}','{at}');
INSERT INTO ideas(id,title,notes,status,pre_archive_status,version,created_at,updated_at,processed_at,archived_at,trashed_at) VALUES('00000000-0000-4000-8000-000000000104','idea','notes','inbox',NULL,2,'{at}','{at}',NULL,NULL,'{at}');
INSERT INTO idea_tags(idea_id,tag,normalized_tag,sort_order,created_at,updated_at) VALUES('00000000-0000-4000-8000-000000000104','x|\
<y>','special-tag',3,'2031-01-01T00:00:00.000000Z','2031-01-02T00:00:00.000000Z');
INSERT INTO knowledge_cards(id,title,body,archived_at,version,created_at,updated_at,trashed_at) VALUES('00000000-0000-4000-8000-000000000105','card','body','{archived}',2,'{at}','{at}','{at}');
INSERT INTO knowledge_card_relations(id,card_id,target_type,target_id,sort_order,created_at,updated_at) VALUES('00000000-0000-4000-8000-000000000106','00000000-0000-4000-8000-000000000105','project','00000000-0000-4000-8000-000000000101',0,'{at}','{at}');
INSERT INTO knowledge_card_tags(card_id,tag,normalized_tag,sort_order,created_at,updated_at) VALUES('00000000-0000-4000-8000-000000000105','k|<z>','special-k-tag',4,'2032-01-01T00:00:00.000000Z','2032-01-02T00:00:00.000000Z');
INSERT INTO capture_commits(capture_id,operation_id,payload_hash,target_type,task_id,idea_id,committed_at) VALUES('00000000-0000-4000-8000-000000000110','00000000-0000-4000-8000-000000000111','1111111111111111111111111111111111111111111111111111111111111111','task','00000000-0000-4000-8000-000000000102',NULL,'2033-01-01T00:00:00.000000Z');
INSERT INTO idea_conversions(id,idea_id,operation_id,target_type,task_id,project_id,knowledge_card_id,source_title_snapshot,source_notes_snapshot,created_at) VALUES('00000000-0000-4000-8000-000000000112','00000000-0000-4000-8000-000000000104','00000000-0000-4000-8000-000000000113','knowledge',NULL,NULL,'00000000-0000-4000-8000-000000000105','source title','source notes', '2034-01-01T00:00:00.000000Z');
INSERT INTO durable_drafts(draft_id,aggregate_type,aggregate_id,base_version,payload_canonical,payload_digest,state,version,created_at,updated_at) VALUES('00000000-0000-4000-8000-000000000107','task_detail','00000000-0000-4000-8000-000000000102',1,'{secret}','0000000000000000000000000000000000000000000000000000000000000000','editing',1,'{at}','{at}');
INSERT INTO knowledge_drafts(draft_id,card_id,base_version,payload_canonical,payload_digest,state,version,created_at,updated_at) VALUES('00000000-0000-4000-8000-000000000108','00000000-0000-4000-8000-000000000105',1,'{secret}','0000000000000000000000000000000000000000000000000000000000000000','editing',1,'{at}','{at}');
INSERT INTO capture_drafts(capture_id,slot,capture_type,text,payload_hash,save_state,version,created_at,updated_at) VALUES('00000000-0000-4000-8000-000000000109','default','task','{secret}','0000000000000000000000000000000000000000000000000000000000000000','editing',1,'{at}','{at}');
"#)).unwrap();
        let generation = service.store_generation().unwrap();
        let before = service.store.metadata().unwrap();
        for format in [
            PortableExportFormat::Json,
            PortableExportFormat::Csv,
            PortableExportFormat::Markdown,
        ] {
            let result = service
                .create_portable_export_v1(&CreatePortableExportV1Request {
                    schema_version: 1,
                    format,
                    store_generation: generation.clone(),
                    operation_id: Uuid::new_v4().to_string(),
                })
                .unwrap();
            let dir = service.store.root.join("exports").join(&result.export_id);
            let all = fs::read_dir(&dir)
                .unwrap()
                .filter_map(Result::ok)
                .filter_map(|e| fs::read(e.path()).ok())
                .flatten()
                .collect::<Vec<_>>();
            assert!(!String::from_utf8_lossy(&all).contains(secret));
            assert_eq!(result.draft_summary.task_detail.editing, 1);
            assert_eq!(result.draft_summary.knowledge.editing, 1);
            assert_eq!(result.draft_summary.capture.editing, 1);
            if format == PortableExportFormat::Json {
                let value: Value =
                    serde_json::from_slice(&fs::read(dir.join("export.json")).unwrap()).unwrap();
                for key in [
                    "trashedTasks",
                    "trashedProjects",
                    "trashedIdeas",
                    "trashedKnowledgeCards",
                ] {
                    assert_eq!(value["summary"][key], 1);
                }
                assert_eq!(
                    value["data"]["relationships"]["knowledgeRelations"][0]["targetAvailability"],
                    "trashed"
                );
            } else if format == PortableExportFormat::Csv {
                assert!(
                    String::from_utf8_lossy(&fs::read(dir.join("projects.csv")).unwrap())
                        .contains("\t=Project")
                );
            } else {
                let markdown = fs::read_to_string(dir.join("export.md")).unwrap();
                assert!(markdown.contains("00000000-0000-4000-8000-000000000105"));
                assert!(markdown.contains("trashedAt"));
                assert!(markdown.contains(
                    "draft.taskDetail: editing=1, pending=0, reconcileRequired=0, total=1"
                ));
                assert!(markdown.contains("x\\|\\\\<br>&lt;y&gt;"));
                for sentinel in [
                    "2031-01-01T00:00:00.000000Z",
                    "2032-01-02T00:00:00.000000Z",
                    "2033-01-01T00:00:00.000000Z",
                    "2034-01-01T00:00:00.000000Z",
                ] {
                    assert!(markdown.contains(sentinel));
                }
            }
        }
        assert_eq!(service.store.metadata().unwrap(), before);
    }

    #[test]
    fn self_consistent_manifest_tampering_and_link_entries_are_corrupt() {
        let root = TestStoreRoot::new();
        let store = StoreBootstrap::open_for_test(&root).unwrap();
        let mut service = D2Service::from_store(store);
        let generation = service.store_generation().unwrap();
        let create = |service: &mut D2Service| {
            service
                .create_portable_export_v1(&CreatePortableExportV1Request {
                    schema_version: 1,
                    format: PortableExportFormat::Json,
                    store_generation: generation.clone(),
                    operation_id: Uuid::new_v4().to_string(),
                })
                .unwrap()
        };

        for mutation in ["source", "counts", "extra"] {
            let result = create(&mut service);
            let manifest_path = service
                .store
                .root
                .join("exports")
                .join(&result.export_id)
                .join("manifest.json");
            let mut manifest: Value =
                serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
            manifest.as_object_mut().unwrap().remove("artifactDigest");
            match mutation {
                "source" => manifest["source"]["schemaVersion"] = json!(6),
                "counts" => manifest["counts"]["projects"] = json!(99),
                _ => {
                    manifest["unexpected"] = json!(true);
                }
            }
            let digest = canonical_digest(&manifest).unwrap();
            manifest["artifactDigest"] = json!(digest);
            fs::write(&manifest_path, canonical_string(&manifest).unwrap()).unwrap();
            assert_eq!(
                service
                    .get_portable_export_v1(&GetPortableExportV1Request {
                        schema_version: 1,
                        export_id: result.export_id
                    })
                    .unwrap()
                    .status,
                "corrupt"
            );
        }

        let hardlink = create(&mut service);
        let hardlink_dir = service.store.root.join("exports").join(&hardlink.export_id);
        let outside = service.store.root.join("hardlink-source");
        fs::write(
            &outside,
            fs::read(hardlink_dir.join("export.json")).unwrap(),
        )
        .unwrap();
        fs::remove_file(hardlink_dir.join("export.json")).unwrap();
        fs::hard_link(&outside, hardlink_dir.join("export.json")).unwrap();
        assert_eq!(
            service
                .get_portable_export_v1(&GetPortableExportV1Request {
                    schema_version: 1,
                    export_id: hardlink.export_id
                })
                .unwrap()
                .status,
            "corrupt"
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let swapped = create(&mut service);
            let original = service.store.root.join("exports").join(&swapped.export_id);
            let opened = read_manifest(&service.store.root, &swapped.export_id).unwrap();
            let pinned_payload = read_regular_at(&opened.directory, "export.json").unwrap();
            let moved = service
                .store
                .root
                .join("exports")
                .join(format!("{}.moved", swapped.export_id));
            fs::rename(&original, &moved).unwrap();
            let external = service.store.root.join("external");
            fs::create_dir(&external).unwrap();
            fs::write(external.join("export.json"), b"EXTERNAL_SECRET").unwrap();
            symlink(&external, &original).unwrap();
            assert_eq!(
                read_regular_at(&opened.directory, "export.json").unwrap(),
                pinned_payload
            );
            assert!(!String::from_utf8_lossy(&pinned_payload).contains("EXTERNAL_SECRET"));
            assert_eq!(
                service
                    .get_portable_export_v1(&GetPortableExportV1Request {
                        schema_version: 1,
                        export_id: swapped.export_id
                    })
                    .unwrap()
                    .status,
                "corrupt"
            );
        }
    }

    #[test]
    fn prepared_explicit_failure_unknown_and_replay_follow_one_receipt() {
        for injection in [
            ExportInjection::AfterPrepared,
            ExportInjection::BeforeFinalRenameUnknown,
            ExportInjection::AfterFinalRename,
            ExportInjection::AfterRootSync,
            ExportInjection::BeforeReceipt,
        ] {
            let root = TestStoreRoot::new();
            let store = StoreBootstrap::open_for_test(&root).unwrap();
            let mut service = D2Service::from_store(store);
            let request = CreatePortableExportV1Request {
                schema_version: 1,
                format: PortableExportFormat::Json,
                store_generation: service.store_generation().unwrap(),
                operation_id: Uuid::new_v4().to_string(),
            };
            let error = service
                .create_portable_export_v1_inner(&request, "local_ui", injection)
                .unwrap_err();
            assert_eq!(error.code, ErrorCode::ResultUnknown);
            let (export_id, outcome): (String, String) = service
                .store
                .connection
                .query_row(
                    "SELECT target_id,outcome FROM command_receipts WHERE operation_id=?1",
                    [&request.operation_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            assert_eq!(outcome, "prepared");
            let replay = service.create_portable_export_v1(&request).unwrap();
            assert_eq!(replay.export_id, export_id);
            assert!(replay.replayed);
            let terminal: String = service
                .store
                .connection
                .query_row(
                    "SELECT outcome FROM command_receipts WHERE operation_id=?1",
                    [&request.operation_id],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(terminal, "committed");
        }

        let root = TestStoreRoot::new();
        let store = StoreBootstrap::open_for_test(&root).unwrap();
        let mut service = D2Service::from_store(store);
        let request = CreatePortableExportV1Request {
            schema_version: 1,
            format: PortableExportFormat::Json,
            store_generation: service.store_generation().unwrap(),
            operation_id: Uuid::new_v4().to_string(),
        };
        let error = service
            .create_portable_export_v1_inner(
                &request,
                "local_ui",
                ExportInjection::BeforeFinalRename,
            )
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::StorageUnavailable);
        let (outcome, code): (String, String) = service
            .store
            .connection
            .query_row(
                "SELECT outcome,error_code FROM command_receipts WHERE operation_id=?1",
                [&request.operation_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            (outcome.as_str(), code.as_str()),
            ("explicit_failed", "storage_unavailable")
        );
        assert_eq!(
            service
                .create_portable_export_v1(&request)
                .unwrap_err()
                .code,
            ErrorCode::StorageUnavailable
        );
    }

    #[test]
    fn prepared_replay_prioritizes_generation_and_strictly_validates_binding() {
        for generation_changes in [true, false] {
            let root = TestStoreRoot::new();
            let store = StoreBootstrap::open_for_test(&root).unwrap();
            let mut service = D2Service::from_store(store);
            let request = CreatePortableExportV1Request {
                schema_version: 1,
                format: PortableExportFormat::Json,
                store_generation: service.store_generation().unwrap(),
                operation_id: Uuid::new_v4().to_string(),
            };
            service
                .create_portable_export_v1_inner(
                    &request,
                    "local_ui",
                    ExportInjection::AfterPrepared,
                )
                .unwrap_err();
            if generation_changes {
                service.store.connection.execute("UPDATE store_metadata SET store_generation=?1,commit_seq=commit_seq+1 WHERE id=1", [Uuid::new_v4().to_string()]).unwrap();
            } else {
                service
                    .store
                    .connection
                    .execute(
                        "UPDATE store_metadata SET commit_seq=commit_seq+1 WHERE id=1",
                        [],
                    )
                    .unwrap();
            }
            let error = service.create_portable_export_v1(&request).unwrap_err();
            assert_eq!(
                error.code,
                if generation_changes {
                    ErrorCode::StoreGenerationMismatch
                } else {
                    ErrorCode::ExportSnapshotStale
                }
            );
        }

        let root = TestStoreRoot::new();
        let store = StoreBootstrap::open_for_test(&root).unwrap();
        let mut service = D2Service::from_store(store);
        let request = CreatePortableExportV1Request {
            schema_version: 1,
            format: PortableExportFormat::Json,
            store_generation: service.store_generation().unwrap(),
            operation_id: Uuid::new_v4().to_string(),
        };
        service
            .create_portable_export_v1_inner(&request, "local_ui", ExportInjection::AfterPrepared)
            .unwrap_err();
        let text: String = service
            .store
            .connection
            .query_row(
                "SELECT precondition_canonical FROM command_receipts WHERE operation_id=?1",
                [&request.operation_id],
                |r| r.get(0),
            )
            .unwrap();
        let mut binding: Value = serde_json::from_str(&text).unwrap();
        binding["extra"] = json!(true);
        service
            .store
            .connection
            .execute(
                "UPDATE command_receipts SET precondition_canonical=?1 WHERE operation_id=?2",
                params![canonical_string(&binding).unwrap(), request.operation_id],
            )
            .unwrap();
        assert_eq!(
            service
                .create_portable_export_v1(&request)
                .unwrap_err()
                .code,
            ErrorCode::OperationConflict
        );
    }

    #[test]
    fn native_save_copy_backend_creates_one_verified_non_overwriting_directory() {
        let root = TestStoreRoot::new();
        let store = StoreBootstrap::open_for_test(&root).unwrap();
        let mut service = D2Service::from_store(store);
        let created = service
            .create_portable_export_v1(&CreatePortableExportV1Request {
                schema_version: 1,
                format: PortableExportFormat::Json,
                store_generation: service.store_generation().unwrap(),
                operation_id: Uuid::new_v4().to_string(),
            })
            .unwrap();
        let destination = tempfile::tempdir().unwrap();
        let target = destination.path().join("portable.jisi-export");
        let request = SavePortableExportCopyV1Request {
            schema_version: 1,
            operation_id: Uuid::new_v4().to_string(),
            export_id: created.export_id.clone(),
            mode: "create".into(),
        };
        let saved = service
            .save_portable_export_copy_v1(&request, &target)
            .unwrap();
        assert_eq!(saved.outcome, "committed");
        assert_eq!(saved.artifact_digest, Some(created.artifact_digest));
        assert_eq!(saved.target_mutation_count, 1);
        assert!(target.join("manifest.json").is_file());
        assert!(target.join("export.json").is_file());
        assert_eq!(
            service
                .save_portable_export_copy_v1(
                    &SavePortableExportCopyV1Request {
                        operation_id: Uuid::new_v4().to_string(),
                        ..request
                    },
                    &target
                )
                .unwrap_err()
                .code,
            ErrorCode::ExportTargetExists
        );
    }
}
