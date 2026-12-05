use crate::control::{AuthenticatedCredential, ControlError, ControlStore, NewOperation, Scope};
use crate::data::detail::{DetailLink, OperationResultV1, OperationStatus, TaskDetailPayload};
use crate::data::domain::{
    CategoryKind, CommandCommit, D2Service, GroupBy, OperationContext, Priority, SortBy, TaskDraft,
    TaskLifecycleView, TaskStatus, TimePlan, TimePlanKind,
};
use crate::data::error::WorkbenchError;
use crate::data::export::{
    CreatePortableExportV1Request, GetPortableExportV1Request, PortableExportFormat,
    ReadPortableExportFileV1Request,
};
use crate::data::idea_attachments::{UploadIdeaImageV1Request, UploadedIdeaImageV1};
use crate::data::ideas::{
    CaptureCommitV1, CaptureType, ConversionResultV1, ConversionTargetType, IdeaPayload,
};
use crate::data::knowledge::{
    KnowledgeLink, KnowledgeOperationResultV1, KnowledgePayload, KnowledgeRelation,
    KnowledgeRelationType,
};
use crate::data::protection::{
    CreateManualBackupV1Request, DeleteBackupV1Request, GetBackupV1Request,
    GetProtectionOperationV1Request, ListBackupsV1Request, PreviewRestoreBackupV1Request,
    RestoreBackupV1Request, UpdateBackupPolicyV1Request, VerifyBackupV1Request,
};
use crate::data::runtime::{BusinessLease, BusinessRuntime};
use crate::data::trash::{
    ListTrashV1Request, MoveToTrashV1Request, PreviewProjectTrashV1Request,
    RestoreFromTrashV1Request, TrashCommandResultV1, TrashFilter, TrashWriteContextV1,
};
use crate::pairing::AgentSession;
use rmcp::{
    handler::server::{
        tool::{IntoCallToolResult, ToolCallContext},
        wrapper::Parameters,
    },
    model::{CallToolRequestParams, CallToolResponse, InitializeRequestParams, InitializeResult},
    schemars,
    service::RequestContext,
    tool, tool_handler, tool_router,
    transport::IntoTransport,
    ErrorData, RoleServer, ServerHandler, ServiceExt,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::Arc;

pub const SERVER_PROTOCOL_VERSION: &str = "workbench.v2";
pub const CATALOG_REVISION: &str = "2026-11-17.knowledge-images-v1";
pub const CATALOG_PUBLISHED_AT_MS: i64 = 1_788_100_000_000;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogDiagnostics {
    pub revision: &'static str,
    pub digest: String,
    pub published_at_ms: i64,
    pub total: usize,
    pub available: usize,
    pub read: usize,
    pub write: usize,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HomeQueryInput {
    pub group_by: GroupByDto,
    pub sort_by: SortByDto,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GroupByDto {
    Project,
    Area,
    TaskType,
}
#[derive(Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SortByDto {
    Priority,
    TimePlan,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LegacyHomeQueryInput {
    pub group_by: GroupByDto,
    pub sort_by: LegacySortByDto,
}
#[derive(Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LegacySortByDto {
    Priority,
    Due,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TaskIdInput {
    pub task_id: String,
}
#[derive(Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct KnowledgeListInput {
    pub archived: bool,
}
#[derive(Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct KnowledgeSearchInput {
    pub query: String,
    pub archived: bool,
}
#[derive(Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct KnowledgeIdInput {
    pub card_id: String,
}
#[derive(Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OperationIdInput {
    pub operation_id: String,
}
#[derive(Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AuditInput {
    pub limit: Option<usize>,
}
#[derive(Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EventInput {
    pub cursor: String,
    pub limit: Option<usize>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TrashListInput {
    pub schema_version: i64,
    pub filter: String,
    pub cursor: Option<String>,
    pub limit: usize,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectTrashPreviewInput {
    pub schema_version: i64,
    pub project_id: String,
    pub target_project_id: Option<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExportCreateInput {
    pub schema_version: i64,
    pub format: String,
    pub store_generation: String,
    pub operation_id: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExportGetInput {
    pub schema_version: i64,
    pub export_id: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExportFileReadInput {
    pub schema_version: i64,
    pub export_id: String,
    pub file_key: String,
    pub cursor: u64,
    pub limit: usize,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BackupListInput {
    pub schema_version: i64,
    pub filter: String,
    pub cursor: Option<String>,
    pub limit: usize,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BackupIdInput {
    pub schema_version: i64,
    pub backup_id: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BackupCreateInput {
    pub schema_version: i64,
    pub operation_id: String,
    pub store_generation: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BackupBoundWriteInput {
    pub schema_version: i64,
    pub operation_id: String,
    pub backup_id: String,
    pub artifact_digest: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BackupPolicyUpdateInput {
    pub schema_version: i64,
    pub operation_id: String,
    pub enabled: bool,
    pub policy_version: i64,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RestorePreviewInput {
    pub schema_version: i64,
    pub backup_id: String,
    pub artifact_digest: String,
    pub store_generation: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RestoreBackupInput {
    pub schema_version: i64,
    pub operation_id: String,
    pub backup_id: String,
    pub artifact_digest: String,
    pub store_generation: String,
    pub preview_token: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProtectionOperationInput {
    pub schema_version: i64,
    pub operation_id: String,
}

#[derive(Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TrashWriteInput {
    pub context: WriteContext,
    pub request: Value,
}
#[derive(Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CaptureDraftWriteInput {
    pub context: WriteContext,
    pub capture_id: String,
    pub expected_version: Option<i64>,
    pub capture_type: Option<String>,
    pub text: String,
}
#[derive(Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CapturePendingInput {
    pub store_generation: String,
    pub capture_id: String,
    pub operation_id: String,
}
#[derive(Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CaptureCommitInput {
    pub context: WriteContext,
    pub capture_id: String,
    pub version: i64,
    pub capture_type: String,
    pub text: String,
    pub target_id: String,
    pub next_capture_id: String,
    #[serde(default)]
    pub image: Option<UploadedIdeaImageInput>,
    #[serde(default)]
    pub attachment_id: Option<String>,
}
#[derive(Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IdeaListInput {
    pub status: Option<String>,
    pub query: Option<String>,
    pub include_archived: bool,
}
#[derive(Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TrashedIdeaListInput {
    pub query: Option<String>,
}
#[derive(Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IdeaIdInput {
    pub idea_id: String,
}
#[derive(Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImageAssetInput {
    /// `<sha256>.<png|jpg|webp>`, the part of a knowledge card `asset:` link before `#`.
    pub object_key: String,
}
#[derive(Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IdeaWriteInput {
    pub context: WriteContext,
    pub idea_id: String,
    pub version: Option<i64>,
    pub title: String,
    pub notes: String,
    pub tags: Vec<String>,
}
#[derive(Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IdeaImageUploadInput {
    pub context: WriteContext,
    pub schema_version: i64,
    pub mime_type: String,
    pub data_base64: String,
    pub width: i64,
    pub height: i64,
}
#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UploadedIdeaImageInput {
    pub asset_digest: String,
    pub object_key: String,
    pub mime_type: String,
    pub byte_length: i64,
    pub width: i64,
    pub height: i64,
}
impl From<UploadedIdeaImageInput> for UploadedIdeaImageV1 {
    fn from(value: UploadedIdeaImageInput) -> Self {
        Self {
            asset_digest: value.asset_digest,
            object_key: value.object_key,
            mime_type: value.mime_type,
            byte_length: value.byte_length,
            width: value.width,
            height: value.height,
        }
    }
}
#[derive(Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IdeaCreateWithImageInput {
    pub context: WriteContext,
    pub idea_id: String,
    pub attachment_id: String,
    pub title: String,
    pub notes: String,
    pub tags: Vec<String>,
    pub image: UploadedIdeaImageInput,
}
#[derive(Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IdeaImageSetInput {
    pub context: WriteContext,
    pub idea_id: String,
    pub version: i64,
    pub attachment_id: Option<String>,
    pub image: Option<UploadedIdeaImageInput>,
}
#[derive(Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IdeaStatusInput {
    pub context: WriteContext,
    pub idea_id: String,
    pub version: i64,
    pub status: String,
}
#[derive(Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IdeaTrashInput {
    pub context: WriteContext,
    pub idea_id: String,
    pub version: i64,
}
#[derive(Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IdeaConvertInput {
    pub context: WriteContext,
    pub idea_id: String,
    pub idea_version: i64,
    pub conversion_id: String,
    pub target_type: String,
    pub target_id: String,
    pub title: String,
    pub body: String,
    pub tags: Vec<String>,
}
#[derive(Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ShortcutUpdateInput {
    pub context: WriteContext,
    pub version: i64,
    pub enabled: bool,
    pub accelerator: Option<String>,
}

#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WriteContext {
    pub operation_id: String,
    pub store_generation: String,
}

#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LegacyTaskFields {
    pub task_id: String,
    pub title: String,
    pub priority: String,
    pub due_on: Option<String>,
    pub next_action: Option<String>,
    pub project_id: Option<String>,
    pub area_id: Option<String>,
    pub task_type_id: Option<String>,
}
#[derive(Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TaskCreateInput {
    pub context: WriteContext,
    #[serde(flatten)]
    pub fields: LegacyTaskFields,
}
#[derive(Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TaskUpdateInput {
    pub context: WriteContext,
    pub version: i64,
    #[serde(flatten)]
    pub fields: LegacyTaskFields,
}
#[derive(Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TaskStatusInput {
    pub context: WriteContext,
    pub task_id: String,
    pub version: i64,
    pub status: String,
}
#[derive(Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TaskLifecycleInput {
    pub context: WriteContext,
    pub task_id: String,
    pub version: i64,
}

#[derive(Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LifecycleViewInput {
    Completed,
    Archived,
}

#[derive(Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LifecycleListInput {
    pub view: LifecycleViewInput,
    pub query: String,
}

#[derive(Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CompatibilityCheckInput {
    pub protocol_version: String,
    pub catalog_revision: String,
    pub catalog_digest: String,
}

#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TimePlanKindDto {
    Unscheduled,
    Dated,
    ShortTerm,
    LongTerm,
}

#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TimePlanDto {
    pub kind: TimePlanKindDto,
    pub date: Option<String>,
}

#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TaskFieldsV2 {
    pub task_id: String,
    pub title: String,
    pub priority: String,
    pub time_plan: TimePlanDto,
    pub next_action: Option<String>,
    pub project_id: Option<String>,
    pub area_id: Option<String>,
    pub task_type_id: Option<String>,
}

#[derive(Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TaskCreateInputV2 {
    pub context: WriteContext,
    #[serde(flatten)]
    pub fields: TaskFieldsV2,
}

#[derive(Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TaskUpdateInputV2 {
    pub context: WriteContext,
    pub version: i64,
    #[serde(flatten)]
    pub fields: TaskFieldsV2,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TaskFieldReconcileInputV2 {
    pub store_generation: String,
    pub operation_id: String,
    pub base_task_version: i64,
    pub status: String,
    #[serde(flatten)]
    pub fields: TaskFieldsV2,
}

#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReferenceKindInput {
    Project,
    Area,
    TaskType,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TaskRestoreReconcileInputV2 {
    pub store_generation: String,
    pub operation_id: String,
    pub task_id: String,
    pub base_task_version: i64,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReferenceCreateReconcileInputV1 {
    pub store_generation: String,
    pub operation_id: String,
    pub kind: ReferenceKindInput,
    pub id: String,
    pub name: String,
    pub position: i64,
    pub collection_version: i64,
}

#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CategoryKindInput {
    Area,
    TaskType,
}

#[derive(Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectCreateInput {
    pub context: WriteContext,
    pub project_id: String,
    pub name: String,
    pub position: i64,
    pub collection_version: i64,
}

#[derive(Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectRenameInput {
    pub context: WriteContext,
    pub project_id: String,
    pub name: String,
    pub version: i64,
}

#[derive(Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectReorderInput {
    pub context: WriteContext,
    pub project_ids: Vec<String>,
    pub collection_version: i64,
}

#[derive(Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectLifecycleInput {
    pub context: WriteContext,
    pub project_id: String,
    pub version: i64,
    pub collection_version: i64,
}

#[derive(Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectRetireInput {
    pub context: WriteContext,
    pub source_id: String,
    pub target_id: Option<String>,
    pub source_version: i64,
    pub target_version: Option<i64>,
    pub collection_version: i64,
}

#[derive(Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CategoryCreateInput {
    pub context: WriteContext,
    pub kind: CategoryKindInput,
    pub category_id: String,
    pub name: String,
    pub position: i64,
    pub collection_version: i64,
}

#[derive(Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CategoryRenameInput {
    pub context: WriteContext,
    pub kind: CategoryKindInput,
    pub category_id: String,
    pub name: String,
    pub version: i64,
}

#[derive(Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CategoryReorderInput {
    pub context: WriteContext,
    pub kind: CategoryKindInput,
    pub category_ids: Vec<String>,
    pub collection_version: i64,
}

#[derive(Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CategoryMergeInput {
    pub context: WriteContext,
    pub kind: CategoryKindInput,
    pub source_id: String,
    pub target_id: String,
    pub source_version: i64,
    pub target_version: i64,
    pub collection_version: i64,
}

#[derive(Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CategoryRetireInput {
    pub context: WriteContext,
    pub kind: CategoryKindInput,
    pub source_id: String,
    pub source_version: i64,
    pub collection_version: i64,
}

#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DetailLinkInput {
    pub id: String,
    pub label: Option<String>,
    pub url: String,
}
#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DetailPayloadInput {
    pub notes: String,
    pub links: Vec<DetailLinkInput>,
}
#[derive(Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DetailDraftInput {
    pub context: WriteContext,
    pub draft_id: String,
    pub task_id: String,
    pub expected_draft_version: Option<i64>,
    pub base_version: i64,
    pub payload: DetailPayloadInput,
}
#[derive(Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DraftDiscardInput {
    pub context: WriteContext,
    pub draft_id: String,
    pub expected_draft_version: i64,
}
#[derive(Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DraftRebaseInput {
    pub context: WriteContext,
    pub draft_id: String,
    pub expected_draft_version: i64,
    pub new_base_version: i64,
}
#[derive(Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DetailSaveInput {
    pub context: WriteContext,
    pub draft_id: String,
    pub expected_draft_version: i64,
    pub task_id: String,
    pub base_version: i64,
    pub payload: DetailPayloadInput,
}

#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct KnowledgeLinkInput {
    pub id: String,
    pub label: Option<String>,
    pub url: String,
}
#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct KnowledgeRelationInput {
    pub id: String,
    pub target_type: String,
    pub target_id: String,
}
#[derive(Clone, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct KnowledgePayloadInput {
    pub title: String,
    pub body: String,
    pub links: Vec<KnowledgeLinkInput>,
    pub tags: Vec<String>,
    pub relations: Vec<KnowledgeRelationInput>,
}
#[derive(Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct KnowledgeDraftInput {
    pub context: WriteContext,
    pub draft_id: String,
    pub card_id: String,
    pub expected_draft_version: Option<i64>,
    pub base_version: i64,
    pub payload: KnowledgePayloadInput,
}
#[derive(Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct KnowledgeSaveInput {
    pub context: WriteContext,
    pub draft_id: String,
    pub expected_draft_version: i64,
    pub card_id: String,
    pub base_version: i64,
    pub payload: KnowledgePayloadInput,
}
#[derive(Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct KnowledgeLifecycleInput {
    pub context: WriteContext,
    pub card_id: String,
    pub version: i64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ToolEnvelope {
    protocol_version: &'static str,
    result: Value,
}

tokio::task_local! {
    static CALL_CREDENTIAL: AuthenticatedCredential;
}

pub struct McpServer {
    control: ControlStore,
    session: Arc<AgentSession>,
    business: Arc<BusinessRuntime>,
}

impl McpServer {
    #[cfg(test)]
    pub(crate) fn from_runtime(
        control: ControlStore,
        credential: AuthenticatedCredential,
        business: Arc<BusinessRuntime>,
    ) -> Self {
        Self {
            session: Arc::new(AgentSession::authenticated(control.clone(), credential)),
            control,
            business,
        }
    }

    /// 正式入口：环境变量凭证（可能为空）+ 按 AI 助手名字配对。
    pub(crate) fn with_pairing(
        control: ControlStore,
        token: String,
        root: &std::path::Path,
        business: Arc<BusinessRuntime>,
    ) -> Self {
        Self {
            session: Arc::new(AgentSession::with_pairing(control.clone(), token, root)),
            control,
            business,
        }
    }

    /// 这次调用的身份：`call_tool` 开头定下来，整次调用（权限检查、执行、operation、审计）都用它，
    /// 中途换钥匙只影响之后的调用。直接调工具函数的测试退回会话里的身份；都没有时用必然认证失败的空身份。
    fn credential(&self) -> AuthenticatedCredential {
        CALL_CREDENTIAL
            .try_with(Clone::clone)
            .ok()
            .or_else(|| self.session.credential())
            .unwrap_or_else(|| AuthenticatedCredential {
                credential_id: String::new(),
                actor_id: String::new(),
            })
    }

    pub fn new(
        control: ControlStore,
        credential: AuthenticatedCredential,
        business: D2Service,
    ) -> Self {
        let root = business.automatic_backup_root();
        drop(business);
        let opener_root = root.clone();
        let runtime = BusinessRuntime::start(root, "mcp", move || {
            crate::data::store::StoreBootstrap::open_d2_at_root(&opener_root)
        })
        .expect("MCP test business runtime must start");
        Self {
            session: Arc::new(AgentSession::authenticated(control.clone(), credential)),
            control,
            business: runtime,
        }
    }

    pub fn new_lazy(
        control: ControlStore,
        credential: AuthenticatedCredential,
        root: std::path::PathBuf,
        opener: impl Fn() -> Result<D2Service, WorkbenchError> + Send + Sync + 'static,
    ) -> Result<Self, String> {
        let business = BusinessRuntime::start_lazy(root, "mcp", opener)
            .map_err(|error| error.code.as_str().to_owned())?;
        Ok(Self {
            session: Arc::new(AgentSession::authenticated(control.clone(), credential)),
            control,
            business,
        })
    }

    fn execute<T: Serialize>(
        &self,
        capability: &'static str,
        required: &[Scope],
        work: impl FnOnce() -> Result<T, String>,
    ) -> Result<String, String> {
        self.execute_protocol("workbench.v1", capability, required, work)
    }

    fn execute_v2<T: Serialize>(
        &self,
        capability: &'static str,
        required: &[Scope],
        work: impl FnOnce() -> Result<T, String>,
    ) -> Result<String, String> {
        self.execute_protocol("workbench.v2", capability, required, work)
    }

    fn execute_protocol<T: Serialize>(
        &self,
        protocol: &'static str,
        capability: &'static str,
        required: &[Scope],
        work: impl FnOnce() -> Result<T, String>,
    ) -> Result<String, String> {
        let lease = self
            .control
            .begin_call(&self.credential(), capability, required)
            .map_err(control_message)?;
        if self.business.is_recovery_only() && capability != "workbench.v2.backup.operation.get" {
            lease.finish("failed", Some("restore_busy"));
            return Err("restore_busy".into());
        }
        match work() {
            Ok(value) => {
                lease.finish("committed", None);
                serde_json::to_string(&ToolEnvelope {
                    protocol_version: protocol,
                    result: serde_json::to_value(value)
                        .map_err(|_| "serialization_failed".to_owned())?,
                })
                .map_err(|_| "serialization_failed".to_owned())
            }
            Err(code) => {
                lease.finish("failed", Some(&code));
                Err(code)
            }
        }
    }

    fn service(&self) -> Result<BusinessLease<'_>, String> {
        self.business
            .service()
            .map_err(|error| error.code.as_str().to_owned())
    }

    fn write<T: Serialize + WriteOutcome, P: Serialize>(
        &self,
        capability: &'static str,
        scopes: &[Scope],
        context: &WriteContext,
        target_type: &str,
        target_id: &str,
        precondition: String,
        before: Option<i64>,
        after: Option<i64>,
        event: &'static str,
        payload: &P,
        work: impl FnOnce(&mut D2Service) -> Result<T, WorkbenchError>,
    ) -> Result<String, String> {
        self.write_protocol(
            "workbench.v1",
            capability,
            scopes,
            context,
            target_type,
            target_id,
            precondition,
            before,
            after,
            event,
            payload,
            work,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn write_v2<T: Serialize + WriteOutcome, P: Serialize>(
        &self,
        capability: &'static str,
        scopes: &[Scope],
        context: &WriteContext,
        target_type: &str,
        target_id: &str,
        precondition: String,
        before: Option<i64>,
        after: Option<i64>,
        event: &'static str,
        payload: &P,
        work: impl FnOnce(&mut D2Service) -> Result<T, WorkbenchError>,
    ) -> Result<String, String> {
        self.write_protocol(
            "workbench.v2",
            capability,
            scopes,
            context,
            target_type,
            target_id,
            precondition,
            before,
            after,
            event,
            payload,
            work,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn write_protocol<T: Serialize + WriteOutcome, P: Serialize>(
        &self,
        protocol: &'static str,
        capability: &'static str,
        scopes: &[Scope],
        context: &WriteContext,
        target_type: &str,
        target_id: &str,
        precondition: String,
        before: Option<i64>,
        after: Option<i64>,
        event: &'static str,
        payload: &P,
        work: impl FnOnce(&mut D2Service) -> Result<T, WorkbenchError>,
    ) -> Result<String, String> {
        let lease = self
            .control
            .begin_call(&self.credential(), capability, scopes)
            .map_err(control_message)?;
        let canonical =
            serde_json::to_string(payload).map_err(|_| "serialization_failed".to_owned())?;
        {
            let service = self.service()?;
            let actual = service.store_generation().map_err(business_code)?;
            if actual != context.store_generation {
                lease.finish("failed", Some("store_generation_mismatch"));
                return Err("store_generation_mismatch".into());
            }
        }
        let existing = self
            .control
            .prepare_operation(
                &self.credential(),
                NewOperation {
                    operation_id: &context.operation_id,
                    capability_id: capability,
                    target_type,
                    target_id,
                    store_generation: &context.store_generation,
                    precondition: &precondition,
                    payload_canonical: &canonical,
                },
            )
            .map_err(control_message)?;
        match existing.status.as_str() {
            "committed" => {
                lease.finish("committed", None);
                return envelope_protocol(protocol, existing);
            }
            "explicit_failed" => {
                lease.finish("failed", existing.error_code.as_deref());
                return Err(existing
                    .error_code
                    .unwrap_or_else(|| "explicit_failed".into()));
            }
            "result_unknown" => {
                lease.finish("failed", Some("result_unknown"));
                return Err("result_unknown_use_operation_get".into());
            }
            _ => {}
        }
        let result = {
            let mut service = self.service()?;
            work(&mut service)
        };
        match result {
            Ok(business) if matches!(business.write_outcome(), BusinessOutcome::Committed) => {
                match self.control.settle_operation(
                    &context.operation_id,
                    "committed",
                    before,
                    after,
                    None,
                    Some(event),
                ) {
                    Ok(operation) => {
                        lease.finish("committed", None);
                        envelope_protocol(
                            protocol,
                            json!({"operation":operation,"businessResult":business}),
                        )
                    }
                    Err(_) => {
                        let _ = self.control.settle_operation(
                            &context.operation_id,
                            "result_unknown",
                            before,
                            after,
                            None,
                            None,
                        );
                        lease.finish("failed", Some("result_unknown"));
                        Err("result_unknown_use_operation_get".into())
                    }
                }
            }
            Ok(business) => match business.write_outcome() {
                BusinessOutcome::ExplicitFailed(code) => {
                    let _ = self.control.settle_operation(
                        &context.operation_id,
                        "explicit_failed",
                        before,
                        None,
                        Some(code),
                        None,
                    );
                    lease.finish("failed", Some(code));
                    Err(code.to_owned())
                }
                BusinessOutcome::ResultUnknown => {
                    let _ = self.control.settle_operation(
                        &context.operation_id,
                        "result_unknown",
                        before,
                        after,
                        None,
                        None,
                    );
                    lease.finish("failed", Some("result_unknown"));
                    Err("result_unknown_use_operation_get".into())
                }
                BusinessOutcome::Committed => unreachable!(),
            },
            Err(error) => {
                let code = error.code.as_str().to_owned();
                let _ = self.control.settle_operation(
                    &context.operation_id,
                    "explicit_failed",
                    before,
                    None,
                    Some(&code),
                    None,
                );
                lease.finish("failed", Some(&code));
                Err(code)
            }
        }
    }
}

enum BusinessOutcome<'a> {
    Committed,
    ExplicitFailed(&'a str),
    ResultUnknown,
}

trait WriteOutcome {
    fn write_outcome(&self) -> BusinessOutcome<'_>;
}

impl WriteOutcome for CommandCommit {
    fn write_outcome(&self) -> BusinessOutcome<'_> {
        BusinessOutcome::Committed
    }
}
impl WriteOutcome for CaptureCommitV1 {
    fn write_outcome(&self) -> BusinessOutcome<'_> {
        BusinessOutcome::Committed
    }
}
impl WriteOutcome for ConversionResultV1 {
    fn write_outcome(&self) -> BusinessOutcome<'_> {
        BusinessOutcome::Committed
    }
}
impl WriteOutcome for UploadedIdeaImageV1 {
    fn write_outcome(&self) -> BusinessOutcome<'_> {
        BusinessOutcome::Committed
    }
}

fn operation_outcome<'a>(status: &OperationStatus, error: Option<&'a str>) -> BusinessOutcome<'a> {
    match status {
        OperationStatus::Committed => BusinessOutcome::Committed,
        OperationStatus::ExplicitFailed => {
            BusinessOutcome::ExplicitFailed(error.unwrap_or("explicit_failed"))
        }
        OperationStatus::ResultUnknown | OperationStatus::NotFound => {
            BusinessOutcome::ResultUnknown
        }
        OperationStatus::Prepared => BusinessOutcome::ResultUnknown,
    }
}

impl WriteOutcome for OperationResultV1 {
    fn write_outcome(&self) -> BusinessOutcome<'_> {
        operation_outcome(&self.status, self.error_code.as_deref())
    }
}

impl WriteOutcome for KnowledgeOperationResultV1 {
    fn write_outcome(&self) -> BusinessOutcome<'_> {
        operation_outcome(&self.status, self.error_code.as_deref())
    }
}

impl WriteOutcome for TrashCommandResultV1 {
    fn write_outcome(&self) -> BusinessOutcome<'_> {
        operation_outcome(&self.outcome, self.error_code.as_deref())
    }
}

fn envelope_protocol<T: Serialize>(protocol: &'static str, value: T) -> Result<String, String> {
    serde_json::to_string(&ToolEnvelope {
        protocol_version: protocol,
        result: serde_json::to_value(value).map_err(|_| "serialization_failed".to_owned())?,
    })
    .map_err(|_| "serialization_failed".to_owned())
}
fn business_code(error: WorkbenchError) -> String {
    error.code.as_str().to_owned()
}
fn protocol_upgrade_required() -> String {
    let catalog = catalog_diagnostics();
    json!({
        "code": "protocol_upgrade_required",
        "minimumProtocolVersion": "workbench.v2",
        "businessSchemaVersion": crate::data::store::SCHEMA_VERSION,
        "catalogRevision": catalog.revision,
        "catalogDigest": catalog.digest,
        "resyncRequired": true
    })
    .to_string()
}
fn operation_context(context: &WriteContext) -> OperationContext {
    OperationContext {
        operation_id: context.operation_id.clone(),
        store_generation: context.store_generation.clone(),
    }
}
fn category_kind(value: &CategoryKindInput) -> CategoryKind {
    match value {
        CategoryKindInput::Area => CategoryKind::Area,
        CategoryKindInput::TaskType => CategoryKind::TaskType,
    }
}
fn priority(value: &str) -> Result<Priority, String> {
    match value {
        "urgent" => Ok(Priority::Urgent),
        "high" => Ok(Priority::High),
        "normal" => Ok(Priority::Normal),
        "low" => Ok(Priority::Low),
        _ => Err("validation_failed".into()),
    }
}
fn parse_capture_type(value: &str) -> Result<CaptureType, String> {
    match value {
        "task" => Ok(CaptureType::Task),
        "idea" => Ok(CaptureType::Idea),
        _ => Err("validation_failed".into()),
    }
}
fn parse_conversion_type(value: &str) -> Result<ConversionTargetType, String> {
    match value {
        "task" => Ok(ConversionTargetType::Task),
        "project" => Ok(ConversionTargetType::Project),
        "knowledge" => Ok(ConversionTargetType::Knowledge),
        _ => Err("validation_failed".into()),
    }
}
fn task_draft(fields: &TaskFieldsV2, status: TaskStatus) -> Result<TaskDraft, String> {
    let kind = match fields.time_plan.kind {
        TimePlanKindDto::Unscheduled => TimePlanKind::Unscheduled,
        TimePlanKindDto::Dated => TimePlanKind::Dated,
        TimePlanKindDto::ShortTerm => TimePlanKind::ShortTerm,
        TimePlanKindDto::LongTerm => TimePlanKind::LongTerm,
    };
    let legal = match (kind, fields.time_plan.date.as_deref()) {
        (TimePlanKind::Dated, Some(date)) => valid_calendar_date(date),
        (TimePlanKind::Unscheduled | TimePlanKind::ShortTerm | TimePlanKind::LongTerm, None) => {
            true
        }
        _ => false,
    };
    if !legal {
        return Err("validation_failed".to_owned());
    }
    Ok(TaskDraft {
        id: fields.task_id.clone(),
        title: fields.title.clone(),
        status,
        priority: priority(&fields.priority)?,
        time_plan: TimePlan {
            kind,
            date: fields.time_plan.date.clone(),
        },
        next_action: fields.next_action.clone(),
        project_id: fields.project_id.clone(),
        area_id: fields.area_id.clone(),
        task_type_id: fields.task_type_id.clone(),
    })
}

fn valid_calendar_date(value: &str) -> bool {
    let parts: Vec<_> = value.split('-').collect();
    if parts.len() != 3 || parts[0].len() != 4 || parts[1].len() != 2 || parts[2].len() != 2 {
        return false;
    }
    let (Ok(year), Ok(month), Ok(day)) = (
        parts[0].parse::<u32>(),
        parts[1].parse::<u32>(),
        parts[2].parse::<u32>(),
    ) else {
        return false;
    };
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
fn detail_payload(input: &DetailPayloadInput) -> TaskDetailPayload {
    TaskDetailPayload {
        notes: input.notes.clone(),
        links: input
            .links
            .iter()
            .map(|v| DetailLink {
                id: v.id.clone(),
                label: v.label.clone(),
                url: v.url.clone(),
            })
            .collect(),
    }
}
fn knowledge_payload(input: &KnowledgePayloadInput) -> Result<KnowledgePayload, String> {
    Ok(KnowledgePayload {
        title: input.title.clone(),
        body: input.body.clone(),
        links: input
            .links
            .iter()
            .map(|v| KnowledgeLink {
                id: v.id.clone(),
                label: v.label.clone(),
                url: v.url.clone(),
            })
            .collect(),
        tags: input.tags.clone(),
        relations: input
            .relations
            .iter()
            .map(|v| {
                Ok(KnowledgeRelation {
                    id: v.id.clone(),
                    target_type: match v.target_type.as_str() {
                        "task" => KnowledgeRelationType::Task,
                        "project" => KnowledgeRelationType::Project,
                        _ => return Err("validation_failed".to_owned()),
                    },
                    target_id: v.target_id.clone(),
                })
            })
            .collect::<Result<_, String>>()?,
    })
}

#[tool_router]
impl McpServer {
    #[tool(
        name = "workbench_control_capabilities_list_v1",
        description = "List all implemented read and business-write capabilities with exact DTO schemas and scope requirements."
    )]
    fn capabilities(&self) -> Result<String, String> {
        self.execute("workbench.v1.control.capabilities.list", &[], || {
            Ok(catalog(
                &self
                    .control
                    .credential_scopes(&self.credential())
                    .map_err(control_message)?,
            ))
        })
    }

    #[tool(
        name = "workbench_control_compatibility_check_v2",
        description = "Compare the calling client's protocol and catalog identity with the current server directory."
    )]
    fn compatibility_check_v2(
        &self,
        Parameters(input): Parameters<CompatibilityCheckInput>,
    ) -> Result<String, String> {
        self.execute_v2(
            "workbench.v2.control.compatibility.check",
            &[Scope::Read],
            || {
                let current = catalog_diagnostics();
                if input.protocol_version != SERVER_PROTOCOL_VERSION {
                    return Err(protocol_upgrade_required());
                }
                if input.catalog_revision != current.revision
                    || input.catalog_digest != current.digest
                {
                    return Err("client_catalog_stale".to_owned());
                }
                Ok(json!({"status":"current","checkedProtocolVersion":input.protocol_version,"catalogRevision":current.revision,"catalogDigest":current.digest}))
            },
        )
    }

    #[tool(
        name = "workbench_control_status_get_v1",
        description = "Read local MCP control lock, policy and business generation status."
    )]
    fn status(&self) -> Result<String, String> {
        self.execute("workbench.v1.control.status.get",&[],||{
            let snapshot=self.control.snapshot().map_err(control_message)?; let generation=self.business.status_generation().map_err(|e|e.code.as_str().to_owned())?;
            Ok(json!({"locked":snapshot.locked,"policyVersion":snapshot.policy_version,"storeGeneration":generation,"transport":"stdio","networkListeners":0}))
        })
    }

    #[tool(
        name = "workbench_export_create_v1",
        description = "Create one deterministic managed JSON, CSV or Markdown export without accepting a user path."
    )]
    fn export_create_v1(
        &self,
        Parameters(input): Parameters<ExportCreateInput>,
    ) -> Result<String, String> {
        let format = match input.format.as_str() {
            "json" => PortableExportFormat::Json,
            "csv" => PortableExportFormat::Csv,
            "markdown" => PortableExportFormat::Markdown,
            _ => return Err("validation_failed".to_owned()),
        };
        let actor = self.credential().actor_id;
        self.execute_v2(
            "workbench.v2.export.create",
            &[Scope::Read, Scope::Business],
            || {
                self.service()?
                    .create_portable_export_v1_for_actor(
                        &CreatePortableExportV1Request {
                            schema_version: input.schema_version,
                            format,
                            store_generation: input.store_generation,
                            operation_id: input.operation_id,
                        },
                        &actor,
                    )
                    .map_err(business_code)
            },
        )
    }

    #[tool(
        name = "workbench_export_get_v1",
        description = "Get a managed export by opaque export ID and verify its complete manifest and payload digests."
    )]
    fn export_get_v1(
        &self,
        Parameters(input): Parameters<ExportGetInput>,
    ) -> Result<String, String> {
        self.execute_v2("workbench.v2.export.get", &[Scope::Read], || {
            self.service()?
                .get_portable_export_v1(&GetPortableExportV1Request {
                    schema_version: input.schema_version,
                    export_id: input.export_id,
                })
                .map_err(business_code)
        })
    }

    #[tool(
        name = "workbench_export_file_read_v1",
        description = "Read at most 256 KiB from one manifest-listed managed export file using an opaque export ID and exact file key."
    )]
    fn export_file_read_v1(
        &self,
        Parameters(input): Parameters<ExportFileReadInput>,
    ) -> Result<String, String> {
        self.execute_v2("workbench.v2.export.file.read", &[Scope::Read], || {
            self.service()?
                .read_portable_export_file_v1(&ReadPortableExportFileV1Request {
                    schema_version: input.schema_version,
                    export_id: input.export_id,
                    file_key: input.file_key,
                    cursor: input.cursor,
                    limit: input.limit,
                })
                .map_err(business_code)
        })
    }

    #[tool(
        name = "workbench_backup_list_v1",
        description = "List managed local backups without exposing filesystem paths."
    )]
    fn backup_list_v1(
        &self,
        Parameters(input): Parameters<BackupListInput>,
    ) -> Result<String, String> {
        self.execute_v2("workbench.v2.backup.list", &[Scope::Read], || {
            self.business
                .protection_reader()
                .list_backups(&ListBackupsV1Request {
                    schema_version: input.schema_version,
                    filter: input.filter,
                    cursor: input.cursor,
                    limit: input.limit,
                })
                .map_err(business_code)
        })
    }

    #[tool(
        name = "workbench_backup_get_v1",
        description = "Get and inspect one managed backup using its opaque ID."
    )]
    fn backup_get_v1(
        &self,
        Parameters(input): Parameters<BackupIdInput>,
    ) -> Result<String, String> {
        self.execute_v2("workbench.v2.backup.get", &[Scope::Read], || {
            self.business
                .protection_reader()
                .get_backup(&GetBackupV1Request {
                    schema_version: input.schema_version,
                    backup_id: input.backup_id,
                })
                .map_err(business_code)
        })
    }

    #[tool(
        name = "workbench_backup_operation_get_v1",
        description = "Reconcile one backup-domain operation by stable operation ID."
    )]
    fn backup_operation_get_v1(
        &self,
        Parameters(input): Parameters<ProtectionOperationInput>,
    ) -> Result<String, String> {
        let actor = self.credential().actor_id;
        self.execute_v2("workbench.v2.backup.operation.get", &[Scope::Read], || {
            let operation = self
                .business
                .protection_reader()
                .get_operation_for_actor(
                    &GetProtectionOperationV1Request {
                        schema_version: input.schema_version,
                        operation_id: input.operation_id,
                    },
                    &actor,
                )
                .map_err(business_code)?;
            if self.business.is_recovery_only()
                && operation
                    .as_ref()
                    .is_none_or(|operation| operation.capability != "RestoreBackupV1")
            {
                return Err("restore_busy".into());
            }
            Ok(operation)
        })
    }

    #[tool(
        name = "workbench_backup_create_v1",
        description = "Create and fully verify one managed local backup."
    )]
    fn backup_create_v1(
        &self,
        Parameters(input): Parameters<BackupCreateInput>,
    ) -> Result<String, String> {
        self.execute_v2(
            "workbench.v2.backup.create",
            &[Scope::Read, Scope::Business],
            || {
                self.service()?
                    .create_manual_backup_v1_for_actor(
                        &CreateManualBackupV1Request {
                            schema_version: input.schema_version,
                            operation_id: input.operation_id,
                            store_generation: input.store_generation,
                        },
                        &self.credential().actor_id,
                    )
                    .map_err(business_code)
            },
        )
    }

    #[tool(
        name = "workbench_backup_verify_v1",
        description = "Re-verify one backup against its exact artifact digest."
    )]
    fn backup_verify_v1(
        &self,
        Parameters(input): Parameters<BackupBoundWriteInput>,
    ) -> Result<String, String> {
        self.execute_v2(
            "workbench.v2.backup.verify",
            &[Scope::Read, Scope::Business],
            || {
                self.service()?
                    .verify_backup_v1_for_actor(
                        &VerifyBackupV1Request {
                            schema_version: input.schema_version,
                            operation_id: input.operation_id,
                            backup_id: input.backup_id,
                            artifact_digest: input.artifact_digest,
                        },
                        &self.credential().actor_id,
                    )
                    .map_err(business_code)
            },
        )
    }

    #[tool(
        name = "workbench_backup_policy_update_v1",
        description = "Enable or disable the fixed automatic backup retention policy using version CAS."
    )]
    fn backup_policy_update_v1(
        &self,
        Parameters(input): Parameters<BackupPolicyUpdateInput>,
    ) -> Result<String, String> {
        self.execute_v2(
            "workbench.v2.backup.policy.update",
            &[Scope::Business],
            || {
                self.service()?
                    .update_backup_policy_v1_for_actor(
                        &UpdateBackupPolicyV1Request {
                            schema_version: input.schema_version,
                            operation_id: input.operation_id,
                            enabled: input.enabled,
                            policy_version: input.policy_version,
                        },
                        &self.credential().actor_id,
                    )
                    .map_err(business_code)
            },
        )
    }

    #[tool(
        name = "workbench_backup_restore_preview_v1",
        description = "Verify one backup and return an exact restore impact preview without writing business data."
    )]
    fn backup_restore_preview_v1(
        &self,
        Parameters(input): Parameters<RestorePreviewInput>,
    ) -> Result<String, String> {
        self.execute_v2(
            "workbench.v2.backup.restore.preview",
            &[Scope::Read],
            || {
                self.service()?
                    .preview_restore_backup_v1(&PreviewRestoreBackupV1Request {
                        schema_version: input.schema_version,
                        backup_id: input.backup_id,
                        artifact_digest: input.artifact_digest,
                        store_generation: input.store_generation,
                    })
                    .map_err(business_code)
            },
        )
    }

    #[tool(
        name = "workbench_backup_restore_v1",
        description = "Restore one verified backup after a fresh preview and mandatory safety backup; requires business AND destructive scopes."
    )]
    async fn backup_restore_v1(
        &self,
        Parameters(input): Parameters<RestoreBackupInput>,
    ) -> Result<String, String> {
        let actor = self.credential().actor_id;
        let lease = self
            .control
            .begin_call(
                &self.credential(),
                "workbench.v2.backup.restore",
                &[Scope::Business, Scope::Destructive],
            )
            .map_err(control_message)?;
        let receiver = self.business.restore_for_actor(
            RestoreBackupV1Request {
                schema_version: input.schema_version,
                operation_id: input.operation_id,
                backup_id: input.backup_id,
                artifact_digest: input.artifact_digest,
                store_generation: input.store_generation,
                preview_token: input.preview_token,
            },
            actor,
            Box::new(move |result| match result {
                Ok(result) if result.outcome == "committed" => lease.finish("committed", None),
                Ok(_) => lease.finish("failed", Some("result_unknown")),
                Err(error) => lease.finish("failed", Some(error.code.as_str())),
            }),
        );
        let value = tauri::async_runtime::spawn_blocking(move || receiver.recv())
            .await
            .map_err(|_| "worker_unavailable".to_owned())?
            .map_err(|_| "worker_unavailable".to_owned())?
            .map_err(business_code)?;
        serde_json::to_string(&ToolEnvelope {
            protocol_version: "workbench.v2".into(),
            result: serde_json::to_value(value).map_err(|_| "serialization_failed".to_owned())?,
        })
        .map_err(|_| "serialization_failed".to_owned())
    }

    #[tool(
        name = "workbench_backup_delete_v1",
        description = "Permanently delete one unprotected managed backup; requires business AND destructive scopes."
    )]
    fn backup_delete_v1(
        &self,
        Parameters(input): Parameters<BackupBoundWriteInput>,
    ) -> Result<String, String> {
        self.execute_v2(
            "workbench.v2.backup.delete",
            &[Scope::Business, Scope::Destructive],
            || {
                self.service()?
                    .delete_backup_v1_for_actor(
                        &DeleteBackupV1Request {
                            schema_version: input.schema_version,
                            operation_id: input.operation_id,
                            backup_id: input.backup_id,
                            artifact_digest: input.artifact_digest,
                        },
                        &self.credential().actor_id,
                    )
                    .map_err(business_code)
            },
        )
    }

    #[tool(
        name = "workbench_trash_list_v1",
        description = "List task, project, idea and knowledge-card trash at one stable read boundary."
    )]
    fn trash_list_v1(
        &self,
        Parameters(input): Parameters<TrashListInput>,
    ) -> Result<String, String> {
        self.execute_v2("workbench.v2.trash.list", &[Scope::Read], || {
            let filter = match input.filter.as_str() {
                "all" => TrashFilter::All,
                "task" => TrashFilter::Task,
                "project" => TrashFilter::Project,
                "idea" => TrashFilter::Idea,
                "knowledge_card" => TrashFilter::KnowledgeCard,
                _ => return Err("validation_failed".to_owned()),
            };
            self.service()?
                .list_trash_v1(&ListTrashV1Request {
                    schema_version: input.schema_version,
                    filter,
                    cursor: input.cursor,
                    limit: input.limit,
                })
                .map_err(business_code)
        })
    }

    #[tool(
        name = "workbench_trash_project_preview_v1",
        description = "Authoritatively preview the complete project task-set migration before trashing."
    )]
    fn trash_project_preview_v1(
        &self,
        Parameters(input): Parameters<ProjectTrashPreviewInput>,
    ) -> Result<String, String> {
        self.execute_v2("workbench.v2.trash.project.preview", &[Scope::Read], || {
            self.service()?
                .preview_project_trash_v1(&PreviewProjectTrashV1Request {
                    schema_version: input.schema_version,
                    project_id: input.project_id,
                    target_project_id: input.target_project_id,
                })
                .map_err(business_code)
        })
    }

    #[tool(
        name = "workbench_trash_move_v1",
        description = "Move one root object to trash using a stable operation and closed CAS request."
    )]
    fn trash_move_v1(
        &self,
        Parameters(input): Parameters<TrashWriteInput>,
    ) -> Result<String, String> {
        self.trash_write(input, false)
    }

    #[tool(
        name = "workbench_trash_restore_v1",
        description = "Restore one root object from trash without permanent deletion or relationship rebinding."
    )]
    fn trash_restore_v1(
        &self,
        Parameters(input): Parameters<TrashWriteInput>,
    ) -> Result<String, String> {
        self.trash_write(input, true)
    }

    fn trash_write(&self, input: TrashWriteInput, restore: bool) -> Result<String, String> {
        let context = TrashWriteContextV1 {
            operation_id: input.context.operation_id.clone(),
            store_generation: input.context.store_generation.clone(),
            actor: "mcp".into(),
        };
        if restore {
            let request: RestoreFromTrashV1Request = serde_json::from_value(input.request.clone())
                .map_err(|_| "validation_failed".to_owned())?;
            let (kind, id, before) = match &request {
                RestoreFromTrashV1Request::Task { id, object_version } => {
                    ("task", id.clone(), *object_version)
                }
                RestoreFromTrashV1Request::Project {
                    id, object_version, ..
                } => ("project", id.clone(), *object_version),
                RestoreFromTrashV1Request::Idea { id, object_version } => {
                    ("idea", id.clone(), *object_version)
                }
                RestoreFromTrashV1Request::KnowledgeCard { id, object_version } => {
                    ("knowledge_card", id.clone(), *object_version)
                }
            };
            self.write_v2(
                "workbench.v2.trash.restore",
                &[Scope::Business],
                &input.context,
                kind,
                &id,
                format!("object_version={before}"),
                Some(before),
                Some(before + 1),
                "trash.restored.v1",
                &input.request,
                move |service| service.restore_from_trash_v1(&context, &request),
            )
        } else {
            let request: MoveToTrashV1Request = serde_json::from_value(input.request.clone())
                .map_err(|_| "validation_failed".to_owned())?;
            let (kind, id, before) = match &request {
                MoveToTrashV1Request::Task { id, object_version } => {
                    ("task", id.clone(), *object_version)
                }
                MoveToTrashV1Request::Project {
                    id, object_version, ..
                } => ("project", id.clone(), *object_version),
                MoveToTrashV1Request::Idea { id, object_version } => {
                    ("idea", id.clone(), *object_version)
                }
                MoveToTrashV1Request::KnowledgeCard { id, object_version } => {
                    ("knowledge_card", id.clone(), *object_version)
                }
            };
            self.write_v2(
                "workbench.v2.trash.move",
                &[Scope::Business],
                &input.context,
                kind,
                &id,
                format!("object_version={before}"),
                Some(before),
                Some(before + 1),
                "trash.moved.v1",
                &input.request,
                move |service| service.move_to_trash_v1(&context, &request),
            )
        }
    }

    #[tool(
        name = "workbench_bootstrap_v1",
        description = "Read store generation, reference classifications and task home snapshot."
    )]
    fn bootstrap(&self) -> Result<String, String> {
        self.execute("workbench.v1.bootstrap", &[Scope::Read], || {
            Err::<Value, String>(protocol_upgrade_required())
        })
    }

    #[tool(
        name = "workbench_bootstrap_v2",
        description = "Read the v2 task snapshot with four-state time plans and a fresh event cursor."
    )]
    fn bootstrap_v2(&self) -> Result<String, String> {
        self.execute_v2("workbench.v2.bootstrap",&[Scope::Read],||{
            let generation_before=self.service()?.store_generation().map_err(business_code)?;
            let boundary=self.control.event_cursor(&self.credential(),&generation_before).map_err(control_message)?;
            let cursor=self.control.encode_event_cursor(&boundary).map_err(control_message)?;
            let s=self.service()?;
            let (references,home,generation_after)=s.read_snapshot(|snapshot|Ok((snapshot.query_reference_data()?,snapshot.query_home_tasks(GroupBy::Project,SortBy::Priority)?,snapshot.store_generation()?))).map_err(business_code)?;
            if generation_after!=generation_before{return Err("resync_required".into());}
            Ok(json!({"storeGeneration":generation_after,"references":references,"home":home,"snapshotBoundary":boundary,"eventCursor":cursor}))
        })
    }

    #[tool(
        name = "workbench_task_home_query_v1",
        description = "Query the authoritative task home with explicit grouping and sorting."
    )]
    fn home(&self, Parameters(input): Parameters<LegacyHomeQueryInput>) -> Result<String, String> {
        let _ = input;
        self.execute("workbench.v1.task.home.query", &[Scope::Read], || {
            Err::<Value, String>(protocol_upgrade_required())
        })
    }

    #[tool(
        name = "workbench_task_home_query_v2",
        description = "Query the authoritative task home using priority or four-state time-plan ordering."
    )]
    fn home_v2(&self, Parameters(input): Parameters<HomeQueryInput>) -> Result<String, String> {
        self.execute_v2("workbench.v2.task.home.query", &[Scope::Read], || {
            let group = match input.group_by {
                GroupByDto::Project => GroupBy::Project,
                GroupByDto::Area => GroupBy::Area,
                GroupByDto::TaskType => GroupBy::TaskType,
            };
            let sort = match input.sort_by {
                SortByDto::Priority => SortBy::Priority,
                SortByDto::TimePlan => SortBy::TimePlan,
            };
            self.service()?
                .query_home_tasks(group, sort)
                .map_err(|e| e.code.as_str().to_owned())
        })
    }

    #[tool(
        name = "workbench_classification_management_get_v1",
        description = "Read active and archived project/category management state with all-status task impact counts and collection versions."
    )]
    fn classification_management(&self) -> Result<String, String> {
        self.execute(
            "workbench.v1.classification.management.get",
            &[Scope::Read],
            || {
                self.service()?
                    .query_management_snapshot()
                    .map_err(business_code)
            },
        )
    }

    #[tool(
        name = "workbench_project_create_v1",
        description = "Create one empty active project with collection CAS."
    )]
    fn project_create(
        &self,
        Parameters(input): Parameters<ProjectCreateInput>,
    ) -> Result<String, String> {
        let wire = serde_json::to_value(&input).map_err(|_| "serialization_failed".to_owned())?;
        self.write(
            "workbench.v1.project.create",
            &[Scope::Business],
            &input.context,
            "project",
            &input.project_id,
            format!("collection_version={}", input.collection_version),
            None,
            Some(1),
            "project.created.v1",
            &wire,
            |service| {
                service.create_project(
                    &operation_context(&input.context),
                    &input.project_id,
                    &input.name,
                    input.position,
                    input.collection_version,
                )
            },
        )
    }

    #[tool(
        name = "workbench_project_rename_v1",
        description = "Rename one active project using object-version CAS."
    )]
    fn project_rename(
        &self,
        Parameters(input): Parameters<ProjectRenameInput>,
    ) -> Result<String, String> {
        let wire = serde_json::to_value(&input).map_err(|_| "serialization_failed".to_owned())?;
        self.write(
            "workbench.v1.project.rename",
            &[Scope::Business],
            &input.context,
            "project",
            &input.project_id,
            format!("object_version={}", input.version),
            Some(input.version),
            Some(input.version + 1),
            "project.renamed.v1",
            &wire,
            |service| {
                service.rename_project(
                    &operation_context(&input.context),
                    &input.project_id,
                    &input.name,
                    input.version,
                )
            },
        )
    }

    #[tool(
        name = "workbench_project_reorder_v1",
        description = "Replace the complete active project order using collection CAS."
    )]
    fn project_reorder(
        &self,
        Parameters(input): Parameters<ProjectReorderInput>,
    ) -> Result<String, String> {
        let wire = serde_json::to_value(&input).map_err(|_| "serialization_failed".to_owned())?;
        self.write(
            "workbench.v1.project.reorder",
            &[Scope::Business],
            &input.context,
            "project_collection",
            "projects",
            format!("collection_version={}", input.collection_version),
            Some(input.collection_version),
            Some(input.collection_version + 1),
            "project.reordered.v1",
            &wire,
            |service| {
                service.reorder_projects(
                    &operation_context(&input.context),
                    &input.project_ids,
                    input.collection_version,
                )
            },
        )
    }

    #[tool(
        name = "workbench_project_archive_v1",
        description = "Archive one project without moving or hiding its tasks."
    )]
    fn project_archive(
        &self,
        Parameters(input): Parameters<ProjectLifecycleInput>,
    ) -> Result<String, String> {
        self.project_lifecycle(input, true)
    }

    #[tool(
        name = "workbench_project_restore_v1",
        description = "Restore one archived project with stable identity and collection CAS."
    )]
    fn project_restore(
        &self,
        Parameters(input): Parameters<ProjectLifecycleInput>,
    ) -> Result<String, String> {
        self.project_lifecycle(input, false)
    }

    #[tool(
        name = "workbench_project_retire_v1",
        description = "Atomically migrate every associated task to an active project or no project, then retire the source; requires business AND destructive scopes."
    )]
    fn project_retire(
        &self,
        Parameters(input): Parameters<ProjectRetireInput>,
    ) -> Result<String, String> {
        let wire = serde_json::to_value(&input).map_err(|_| "serialization_failed".to_owned())?;
        self.write(
            "workbench.v1.project.retire",
            &[Scope::Business, Scope::Destructive],
            &input.context,
            "project",
            &input.source_id,
            format!(
                "object_version={};collection_version={}",
                input.source_version, input.collection_version
            ),
            Some(input.source_version),
            None,
            "project.retired.v1",
            &wire,
            |service| {
                service.retire_project(
                    &operation_context(&input.context),
                    &input.source_id,
                    input.target_id.as_deref(),
                    input.source_version,
                    input.target_version,
                    input.collection_version,
                )
            },
        )
    }

    #[tool(
        name = "workbench_category_create_v1",
        description = "Create one empty area or task type with collection CAS."
    )]
    fn category_create(
        &self,
        Parameters(input): Parameters<CategoryCreateInput>,
    ) -> Result<String, String> {
        let wire = serde_json::to_value(&input).map_err(|_| "serialization_failed".to_owned())?;
        let kind = category_kind(&input.kind);
        self.write(
            "workbench.v1.category.create",
            &[Scope::Business],
            &input.context,
            "category",
            &input.category_id,
            format!("collection_version={}", input.collection_version),
            None,
            Some(1),
            "category.created.v1",
            &wire,
            |service| {
                service.create_category(
                    &operation_context(&input.context),
                    kind,
                    &input.category_id,
                    &input.name,
                    input.position,
                    input.collection_version,
                )
            },
        )
    }

    #[tool(
        name = "workbench_category_rename_v1",
        description = "Rename one active area or task type using object-version CAS."
    )]
    fn category_rename(
        &self,
        Parameters(input): Parameters<CategoryRenameInput>,
    ) -> Result<String, String> {
        let wire = serde_json::to_value(&input).map_err(|_| "serialization_failed".to_owned())?;
        let kind = category_kind(&input.kind);
        self.write(
            "workbench.v1.category.rename",
            &[Scope::Business],
            &input.context,
            "category",
            &input.category_id,
            format!("object_version={}", input.version),
            Some(input.version),
            Some(input.version + 1),
            "category.renamed.v1",
            &wire,
            |service| {
                service.rename_category(
                    &operation_context(&input.context),
                    kind,
                    &input.category_id,
                    &input.name,
                    input.version,
                )
            },
        )
    }

    #[tool(
        name = "workbench_category_reorder_v1",
        description = "Replace the complete area or task-type order using collection CAS."
    )]
    fn category_reorder(
        &self,
        Parameters(input): Parameters<CategoryReorderInput>,
    ) -> Result<String, String> {
        let wire = serde_json::to_value(&input).map_err(|_| "serialization_failed".to_owned())?;
        let kind = category_kind(&input.kind);
        self.write(
            "workbench.v1.category.reorder",
            &[Scope::Business],
            &input.context,
            "category_collection",
            match kind {
                CategoryKind::Area => "areas",
                CategoryKind::TaskType => "task_types",
            },
            format!("collection_version={}", input.collection_version),
            Some(input.collection_version),
            Some(input.collection_version + 1),
            "category.reordered.v1",
            &wire,
            |service| {
                service.reorder_categories(
                    &operation_context(&input.context),
                    kind,
                    &input.category_ids,
                    input.collection_version,
                )
            },
        )
    }

    #[tool(
        name = "workbench_category_merge_v1",
        description = "Atomically move every task from one area or task type to another active item, then retire the source; requires business AND destructive scopes."
    )]
    fn category_merge(
        &self,
        Parameters(input): Parameters<CategoryMergeInput>,
    ) -> Result<String, String> {
        let wire = serde_json::to_value(&input).map_err(|_| "serialization_failed".to_owned())?;
        let kind = category_kind(&input.kind);
        self.write(
            "workbench.v1.category.merge",
            &[Scope::Business, Scope::Destructive],
            &input.context,
            "category",
            &input.source_id,
            format!(
                "object_version={};collection_version={}",
                input.source_version, input.collection_version
            ),
            Some(input.source_version),
            None,
            "category.merged.v1",
            &wire,
            |service| {
                service.merge_category(
                    &operation_context(&input.context),
                    kind,
                    &input.source_id,
                    &input.target_id,
                    input.source_version,
                    input.target_version,
                    input.collection_version,
                )
            },
        )
    }

    #[tool(
        name = "workbench_category_retire_v1",
        description = "Atomically move every task from one area or task type to its unclassified bucket, then retire the source; requires business AND destructive scopes."
    )]
    fn category_retire(
        &self,
        Parameters(input): Parameters<CategoryRetireInput>,
    ) -> Result<String, String> {
        let wire = serde_json::to_value(&input).map_err(|_| "serialization_failed".to_owned())?;
        let kind = category_kind(&input.kind);
        self.write(
            "workbench.v1.category.retire",
            &[Scope::Business, Scope::Destructive],
            &input.context,
            "category",
            &input.source_id,
            format!(
                "object_version={};collection_version={}",
                input.source_version, input.collection_version
            ),
            Some(input.source_version),
            None,
            "category.retired.v1",
            &wire,
            |service| {
                service.retire_category(
                    &operation_context(&input.context),
                    kind,
                    &input.source_id,
                    input.source_version,
                    input.collection_version,
                )
            },
        )
    }

    #[tool(
        name = "workbench_task_detail_get_v1",
        description = "Read one authoritative task and its saved detail/draft state."
    )]
    fn task_detail(&self, Parameters(input): Parameters<TaskIdInput>) -> Result<String, String> {
        self.execute("workbench.v1.task.detail.get", &[Scope::Read], || {
            self.service()?
                .get_task_detail_for_edit(&input.task_id)
                .map_err(|e| e.code.as_str().to_owned())
        })
    }

    #[tool(
        name = "workbench_task_write_snapshot_get_v2",
        description = "Read one complete authoritative task-field snapshot and current task version by stable task ID."
    )]
    fn task_write_snapshot_v2(
        &self,
        Parameters(input): Parameters<TaskIdInput>,
    ) -> Result<String, String> {
        self.execute_v2(
            "workbench.v2.task.write_snapshot.get",
            &[Scope::Read],
            || {
                self.service()?
                    .task_write_snapshot(&input.task_id)
                    .map_err(business_code)
            },
        )
    }

    #[tool(
        name = "workbench_task_restore_operation_reconcile_v2",
        description = "Strictly reconcile a task restore against its original generation, operation, task and base version without writing or replaying."
    )]
    fn task_restore_reconcile_v2(
        &self,
        Parameters(input): Parameters<TaskRestoreReconcileInputV2>,
    ) -> Result<String, String> {
        self.execute_v2(
            "workbench.v2.task.restore_operation.reconcile",
            &[Scope::Read],
            || {
                self.service()?
                    .reconcile_task_restore_operation(
                        &input.store_generation,
                        &input.operation_id,
                        &input.task_id,
                        input.base_task_version,
                    )
                    .map_err(business_code)
            },
        )
    }

    #[tool(
        name = "workbench_task_field_operation_reconcile_v2",
        description = "Strictly reconcile one task-field write against the original generation, operation, task, base version and frozen full fields without replaying it."
    )]
    fn task_field_reconcile_v2(
        &self,
        Parameters(input): Parameters<TaskFieldReconcileInputV2>,
    ) -> Result<String, String> {
        self.execute_v2(
            "workbench.v2.task.field_operation.reconcile",
            &[Scope::Read],
            || {
                let status = match input.status.as_str() {
                    "todo" => TaskStatus::Todo,
                    "in_progress" => TaskStatus::InProgress,
                    _ => return Err("validation_failed".into()),
                };
                let draft = task_draft(&input.fields, status)?;
                self.service()?
                    .reconcile_task_field_operation(
                        &input.store_generation,
                        &input.operation_id,
                        &draft,
                        input.base_task_version,
                    )
                    .map_err(business_code)
            },
        )
    }

    #[tool(
        name = "workbench_reference_create_operation_reconcile_v1",
        description = "Strictly reconcile one project, area or task-type create operation and return its authoritative management snapshot without replaying it."
    )]
    fn reference_create_reconcile_v1(
        &self,
        Parameters(input): Parameters<ReferenceCreateReconcileInputV1>,
    ) -> Result<String, String> {
        self.execute(
            "workbench.v1.classification.create_operation.reconcile",
            &[Scope::Read],
            || {
                let kind = match input.kind {
                    ReferenceKindInput::Project => None,
                    ReferenceKindInput::Area => Some(CategoryKind::Area),
                    ReferenceKindInput::TaskType => Some(CategoryKind::TaskType),
                };
                self.service()?
                    .reconcile_reference_create_operation(
                        &input.store_generation,
                        &input.operation_id,
                        kind,
                        &input.id,
                        &input.name,
                        input.position,
                        input.collection_version,
                    )
                    .map_err(business_code)
            },
        )
    }

    #[tool(
        name = "workbench_knowledge_list_v1",
        description = "List authoritative active or archived local knowledge cards."
    )]
    fn knowledge_list(
        &self,
        Parameters(input): Parameters<KnowledgeListInput>,
    ) -> Result<String, String> {
        self.execute("workbench.v1.knowledge.list", &[Scope::Read], || {
            self.service()?
                .list_knowledge_cards(None, input.archived)
                .map_err(|e| e.code.as_str().to_owned())
        })
    }

    #[tool(
        name = "workbench_knowledge_search_v1",
        description = "Search authoritative local knowledge titles, bodies, links and tags."
    )]
    fn knowledge_search(
        &self,
        Parameters(input): Parameters<KnowledgeSearchInput>,
    ) -> Result<String, String> {
        self.execute("workbench.v1.knowledge.search", &[Scope::Read], || {
            self.service()?
                .list_knowledge_cards(Some(&input.query), input.archived)
                .map_err(|e| e.code.as_str().to_owned())
        })
    }

    #[tool(
        name = "workbench_knowledge_get_v1",
        description = "Read one authoritative local knowledge card and draft state."
    )]
    fn knowledge_get(
        &self,
        Parameters(input): Parameters<KnowledgeIdInput>,
    ) -> Result<String, String> {
        self.execute("workbench.v1.knowledge.get", &[Scope::Read], || {
            self.service()?
                .get_knowledge_card_for_edit(&input.card_id)
                .map_err(|e| e.code.as_str().to_owned())
        })
    }

    #[tool(
        name = "workbench_operation_get_v1",
        description = "Read one control-ledger operation result without replaying it."
    )]
    fn operation_get(
        &self,
        Parameters(input): Parameters<OperationIdInput>,
    ) -> Result<String, String> {
        self.execute("workbench.v1.operation.get", &[Scope::Read], || {
            let current_generation=self.service()?.store_generation().map_err(business_code)?;
            let Some(mut operation) = self
                .control
                .operation_get(&input.operation_id)
                .map_err(control_message)?
            else {
                return Ok(None);
            };
            if matches!(operation.status.as_str(), "prepared" | "result_unknown") {
                let service = self.service()?;
                if current_generation != operation.store_generation {
                    operation.replay_disposition = "replay_forbidden_generation_changed".into();
                } else if let Some(receipt) = service
                    .business_receipt(&input.operation_id)
                    .map_err(business_code)?
                {
                    operation = match receipt.outcome.as_str() {
                        "committed" => self
                            .control
                            .settle_operation(
                                &input.operation_id,
                                "committed",
                                operation.before_version,
                                operation.after_version,
                                None,
                                event_for(&operation.capability_id),
                            )
                            .map_err(control_message)?,
                        "explicit_failed" => self
                            .control
                            .settle_operation(
                                &input.operation_id,
                                "explicit_failed",
                                operation.before_version,
                                None,
                                receipt.error_code.as_deref(),
                                None,
                            )
                            .map_err(control_message)?,
                        _ => self
                            .control
                            .settle_operation(
                                &input.operation_id,
                                "result_unknown",
                                operation.before_version,
                                None,
                                None,
                                None,
                            )
                            .map_err(control_message)?,
                    };
                } else {
                    operation = self
                        .control
                        .settle_operation(
                            &input.operation_id,
                            "result_unknown",
                            operation.before_version,
                            None,
                            None,
                            None,
                        )
                        .map_err(control_message)?;
                }
            }
            let impact=json!({"affectedCount":if operation.status=="committed"{1}else{0},"targetType":operation.target_type,"targetId":operation.target_id,"status":operation.status,"beforeVersion":operation.before_version,"afterVersion":operation.after_version});
            let mut value=serde_json::to_value(&operation).map_err(|_|"serialization_failed".to_owned())?;
            value["currentGeneration"]=json!(current_generation);
            value["impactSummary"]=impact;
            Ok(Some(value))
        })
    }

    #[tool(
        name = "workbench_control_audit_query_v1",
        description = "Read redacted control audit metadata; requires explicit admin scope."
    )]
    fn audit(&self, Parameters(input): Parameters<AuditInput>) -> Result<String, String> {
        self.execute("workbench.v1.control.audit.query", &[Scope::Admin], || {
            self.control
                .audit_query(input.limit.unwrap_or(20))
                .map_err(control_message)
        })
    }

    #[tool(
        name = "workbench_control_events_poll_v1",
        description = "Poll committed, redacted control event metadata by monotonic sequence."
    )]
    fn events(&self, Parameters(input): Parameters<EventInput>) -> Result<String, String> {
        self.execute("workbench.v1.control.events.poll", &[Scope::Read], || {
            let cursor=self.control.decode_event_cursor(&input.cursor).map_err(control_message)?;
            let generation=self.service()?.store_generation().map_err(business_code)?;
            if let Some(reason)=self.control.validate_event_cursor(&self.credential(),&cursor,&generation).map_err(control_message)? {
                return Ok(json!({"status":"resync_required","resyncRequired":true,"reason":reason,"events":[]}));
            }
            let events = self
                .control
                .events_poll(cursor.sequence, input.limit.unwrap_or(50))
                .map_err(control_message)?;
            let next_sequence = events.last().map(|v| v.sequence).unwrap_or(cursor.sequence);
            let mut next=cursor.clone();next.sequence=next_sequence;
            let next_cursor=self.control.encode_event_cursor(&next).map_err(control_message)?;
            Ok(json!({"status":"ok","resyncRequired":false,"events":events,"nextCursor":next_cursor,"nextSequence":next_sequence}))
        })
    }

    #[tool(
        name = "workbench_control_events_poll_v2",
        description = "Poll v2 committed event metadata; older event-schema cursors require resync."
    )]
    fn events_v2(&self, Parameters(input): Parameters<EventInput>) -> Result<String, String> {
        self.execute_v2("workbench.v2.control.events.poll", &[Scope::Read], || {
            let cursor=self.control.decode_event_cursor(&input.cursor).map_err(control_message)?;
            let generation=self.service()?.store_generation().map_err(business_code)?;
            if let Some(reason)=self.control.validate_event_cursor(&self.credential(),&cursor,&generation).map_err(control_message)? {
                return Ok(json!({"status":"resync_required","resyncRequired":true,"reason":reason,"events":[]}));
            }
            let events=self.control.events_poll(cursor.sequence,input.limit.unwrap_or(50)).map_err(control_message)?;
            let next_sequence=events.last().map(|value|value.sequence).unwrap_or(cursor.sequence);
            let mut next=cursor.clone();next.sequence=next_sequence;
            let next_cursor=self.control.encode_event_cursor(&next).map_err(control_message)?;
            Ok(json!({"status":"ok","resyncRequired":false,"events":events,"nextCursor":next_cursor,"nextSequence":next_sequence}))
        })
    }

    #[tool(
        name = "workbench_task_lifecycle_list_v2",
        description = "List completed or archived v2 tasks with stable lifecycle ordering and title search."
    )]
    fn task_lifecycle_list_v2(
        &self,
        Parameters(input): Parameters<LifecycleListInput>,
    ) -> Result<String, String> {
        self.execute_v2("workbench.v2.task.lifecycle.list", &[Scope::Read], || {
            self.service()?
                .query_tasks_by_lifecycle(
                    match input.view {
                        LifecycleViewInput::Completed => TaskLifecycleView::Completed,
                        LifecycleViewInput::Archived => TaskLifecycleView::Archived,
                    },
                    &input.query,
                )
                .map_err(business_code)
        })
    }

    #[tool(
        name = "workbench_task_create_v1",
        description = "Create one todo task with a stable operation and must-not-exist precondition."
    )]
    fn task_create(
        &self,
        Parameters(input): Parameters<TaskCreateInput>,
    ) -> Result<String, String> {
        let _ = input;
        Err(protocol_upgrade_required())
    }

    #[tool(
        name = "workbench_task_create_v2",
        description = "Create one todo task with a closed four-state timePlan and must-not-exist precondition."
    )]
    fn task_create_v2(
        &self,
        Parameters(input): Parameters<TaskCreateInputV2>,
    ) -> Result<String, String> {
        let draft = task_draft(&input.fields, TaskStatus::Todo)?;
        let payload = input.fields.clone();
        self.write_v2(
            "workbench.v2.task.create",
            &[Scope::Business],
            &input.context,
            "task",
            &input.fields.task_id,
            "must_not_exist".into(),
            None,
            Some(1),
            "task.created.v2",
            &payload,
            |s| s.create_task(&operation_context(&input.context), &draft),
        )
    }

    #[tool(
        name = "workbench_task_update_v1",
        description = "Update task fields without changing status; object-version CAS required."
    )]
    fn task_update(
        &self,
        Parameters(input): Parameters<TaskUpdateInput>,
    ) -> Result<String, String> {
        let _ = input;
        Err(protocol_upgrade_required())
    }

    #[tool(
        name = "workbench_task_update_v2",
        description = "Update task fields and four-state timePlan without changing status; object-version CAS required."
    )]
    fn task_update_v2(
        &self,
        Parameters(input): Parameters<TaskUpdateInputV2>,
    ) -> Result<String, String> {
        let fields = input.fields.clone();
        let payload =
            serde_json::to_value(&input).map_err(|_| "serialization_failed".to_owned())?;
        self.write_v2(
            "workbench.v2.task.update",
            &[Scope::Business],
            &input.context,
            "task",
            &input.fields.task_id,
            format!("object_version={}", input.version),
            Some(input.version),
            Some(input.version + 1),
            "task.updated.v2",
            &payload,
            |s| {
                let snap = s.task_write_snapshot(&fields.task_id)?;
                let draft = task_draft(&fields, snap.task.status).map_err(|c| {
                    crate::data::error::WorkbenchError::new(
                        crate::data::error::ErrorCode::ValidationFailed,
                        c,
                    )
                })?;
                s.update_task(&operation_context(&input.context), &draft, input.version)
            },
        )
    }

    #[tool(
        name = "workbench_task_status_set_v1",
        description = "Start or pause one task using object-version CAS."
    )]
    fn task_status_set(
        &self,
        Parameters(input): Parameters<TaskStatusInput>,
    ) -> Result<String, String> {
        let _ = input;
        Err(protocol_upgrade_required())
    }

    #[tool(
        name = "workbench_task_status_set_v2",
        description = "Start or pause one v2 task using object-version CAS while preserving timePlan."
    )]
    fn task_status_set_v2(
        &self,
        Parameters(input): Parameters<TaskStatusInput>,
    ) -> Result<String, String> {
        let next = match input.status.as_str() {
            "todo" => TaskStatus::Todo,
            "in_progress" => TaskStatus::InProgress,
            _ => return Err("validation_failed".into()),
        };
        let payload =
            serde_json::to_value(&input).map_err(|_| "serialization_failed".to_owned())?;
        self.write_v2(
            "workbench.v2.task.status.set",
            &[Scope::Business],
            &input.context,
            "task",
            &input.task_id,
            format!("object_version={}", input.version),
            Some(input.version),
            Some(input.version + 1),
            "task.status_changed.v2",
            &payload,
            |s| {
                let mut snap = s.task_write_snapshot(&input.task_id)?;
                if !matches!(snap.task.status, TaskStatus::Todo | TaskStatus::InProgress) {
                    return Err(crate::data::error::WorkbenchError::new(
                        crate::data::error::ErrorCode::ValidationFailed,
                        "only active task status can be changed",
                    ));
                }
                snap.task.status = next;
                s.update_task(
                    &operation_context(&input.context),
                    &snap.task,
                    input.version,
                )
            },
        )
    }

    #[tool(
        name = "workbench_task_complete_v1",
        description = "Complete one task using object-version CAS."
    )]
    fn task_complete(
        &self,
        Parameters(input): Parameters<TaskLifecycleInput>,
    ) -> Result<String, String> {
        let _ = input;
        Err(protocol_upgrade_required())
    }

    #[tool(
        name = "workbench_task_complete_v2",
        description = "Complete one v2 task using object-version CAS while preserving timePlan."
    )]
    fn task_complete_v2(
        &self,
        Parameters(input): Parameters<TaskLifecycleInput>,
    ) -> Result<String, String> {
        let payload =
            serde_json::to_value(&input).map_err(|_| "serialization_failed".to_owned())?;
        self.write_v2(
            "workbench.v2.task.complete",
            &[Scope::Business],
            &input.context,
            "task",
            &input.task_id,
            format!("object_version={}", input.version),
            Some(input.version),
            Some(input.version + 1),
            "task.completed.v2",
            &payload,
            |s| {
                s.complete_task(
                    &operation_context(&input.context),
                    &input.task_id,
                    input.version,
                )
            },
        )
    }

    #[tool(
        name = "workbench_task_archive_v1",
        description = "Archive one task using object-version CAS."
    )]
    fn task_archive(
        &self,
        Parameters(input): Parameters<TaskLifecycleInput>,
    ) -> Result<String, String> {
        let _ = input;
        Err(protocol_upgrade_required())
    }

    #[tool(
        name = "workbench_task_archive_v2",
        description = "Archive one v2 task using object-version CAS while preserving timePlan."
    )]
    fn task_archive_v2(
        &self,
        Parameters(input): Parameters<TaskLifecycleInput>,
    ) -> Result<String, String> {
        let payload =
            serde_json::to_value(&input).map_err(|_| "serialization_failed".to_owned())?;
        self.write_v2(
            "workbench.v2.task.archive",
            &[Scope::Business],
            &input.context,
            "task",
            &input.task_id,
            format!("object_version={}", input.version),
            Some(input.version),
            Some(input.version + 1),
            "task.archived.v2",
            &payload,
            |s| {
                s.archive_task(
                    &operation_context(&input.context),
                    &input.task_id,
                    input.version,
                )
            },
        )
    }

    #[tool(
        name = "workbench_task_restore_v2",
        description = "Restore one completed or archived task to todo with the same identity and object-version CAS."
    )]
    fn task_restore_v2(
        &self,
        Parameters(input): Parameters<TaskLifecycleInput>,
    ) -> Result<String, String> {
        let payload =
            serde_json::to_value(&input).map_err(|_| "serialization_failed".to_owned())?;
        self.write_v2(
            "workbench.v2.task.restore",
            &[Scope::Business],
            &input.context,
            "task",
            &input.task_id,
            format!("object_version={}", input.version),
            Some(input.version),
            Some(input.version + 1),
            "task.restored.v2",
            &payload,
            |service| {
                service.restore_task(
                    &operation_context(&input.context),
                    &input.task_id,
                    input.version,
                )
            },
        )
    }

    #[tool(
        name = "workbench_task_detail_draft_create_v1",
        description = "Persist a first task-detail draft with must-not-exist precondition."
    )]
    fn detail_draft_create(
        &self,
        Parameters(input): Parameters<DetailDraftInput>,
    ) -> Result<String, String> {
        let payload = detail_payload(&input.payload);
        let wire = serde_json::to_value(&input).map_err(|_| "serialization_failed".to_owned())?;
        self.write(
            "workbench.v1.task.detail.draft.create",
            &[Scope::Business],
            &input.context,
            "task_detail_draft",
            &input.draft_id,
            "must_not_exist".into(),
            None,
            Some(1),
            "task_detail.draft_created.v1",
            &wire,
            |s| {
                if input.expected_draft_version.is_some() {
                    return Err(crate::data::error::WorkbenchError::new(
                        crate::data::error::ErrorCode::ValidationFailed,
                        "draft create forbids expected version",
                    ));
                }
                s.save_durable_draft(
                    &operation_context(&input.context),
                    &input.draft_id,
                    &input.task_id,
                    None,
                    input.base_version,
                    &payload,
                )
            },
        )
    }

    #[tool(
        name = "workbench_task_detail_draft_update_v1",
        description = "Update a task-detail draft with draft-version CAS."
    )]
    fn detail_draft_update(
        &self,
        Parameters(input): Parameters<DetailDraftInput>,
    ) -> Result<String, String> {
        let expected = input
            .expected_draft_version
            .ok_or_else(|| "validation_failed".to_owned())?;
        let payload = detail_payload(&input.payload);
        let wire = serde_json::to_value(&input).map_err(|_| "serialization_failed".to_owned())?;
        self.write(
            "workbench.v1.task.detail.draft.update",
            &[Scope::Business],
            &input.context,
            "task_detail_draft",
            &input.draft_id,
            format!("object_version={expected}"),
            Some(expected),
            Some(expected + 1),
            "task_detail.draft_updated.v1",
            &wire,
            |s| {
                s.save_durable_draft(
                    &operation_context(&input.context),
                    &input.draft_id,
                    &input.task_id,
                    Some(expected),
                    input.base_version,
                    &payload,
                )
            },
        )
    }

    #[tool(
        name = "workbench_task_detail_draft_rebase_v1",
        description = "Rebase a preserved task-detail draft with draft-version CAS."
    )]
    fn detail_draft_rebase(
        &self,
        Parameters(input): Parameters<DraftRebaseInput>,
    ) -> Result<String, String> {
        let wire = serde_json::to_value(&input).map_err(|_| "serialization_failed".to_owned())?;
        self.write(
            "workbench.v1.task.detail.draft.rebase",
            &[Scope::Business],
            &input.context,
            "task_detail_draft",
            &input.draft_id,
            format!("object_version={}", input.expected_draft_version),
            Some(input.expected_draft_version),
            Some(input.expected_draft_version + 1),
            "task_detail.draft_rebased.v1",
            &wire,
            |s| {
                s.rebase_durable_draft(
                    &operation_context(&input.context),
                    &input.draft_id,
                    input.expected_draft_version,
                    input.new_base_version,
                )
            },
        )
    }

    #[tool(
        name = "workbench_task_detail_draft_discard_v1",
        description = "Discard a task-detail draft; requires business AND destructive scopes."
    )]
    fn detail_draft_discard(
        &self,
        Parameters(input): Parameters<DraftDiscardInput>,
    ) -> Result<String, String> {
        let wire = serde_json::to_value(&input).map_err(|_| "serialization_failed".to_owned())?;
        self.write(
            "workbench.v1.task.detail.draft.discard",
            &[Scope::Business, Scope::Destructive],
            &input.context,
            "task_detail_draft",
            &input.draft_id,
            format!("object_version={}", input.expected_draft_version),
            Some(input.expected_draft_version),
            None,
            "task_detail.draft_discarded.v1",
            &wire,
            |s| {
                s.discard_durable_draft(
                    &operation_context(&input.context),
                    &input.draft_id,
                    input.expected_draft_version,
                )
            },
        )
    }

    #[tool(
        name = "workbench_task_detail_save_v1",
        description = "Explicitly save the task-detail aggregate with business-version CAS."
    )]
    fn detail_save(
        &self,
        Parameters(input): Parameters<DetailSaveInput>,
    ) -> Result<String, String> {
        let payload = detail_payload(&input.payload);
        let wire = serde_json::to_value(&input).map_err(|_| "serialization_failed".to_owned())?;
        self.write(
            "workbench.v1.task.detail.save",
            &[Scope::Business],
            &input.context,
            "task_detail",
            &input.task_id,
            format!("object_version={}", input.base_version),
            Some(input.base_version),
            Some(input.base_version + 1),
            "task_detail.saved.v1",
            &wire,
            |s| {
                let context = operation_context(&input.context);
                let prepared = s.prepare_detail_save(
                    &context,
                    &input.draft_id,
                    input.expected_draft_version,
                    &input.task_id,
                    input.base_version,
                    &payload,
                )?;
                if matches!(
                    prepared.status,
                    crate::data::detail::OperationStatus::Committed
                        | crate::data::detail::OperationStatus::ExplicitFailed
                ) {
                    Ok(prepared)
                } else {
                    s.commit_detail_save(
                        &context,
                        &input.draft_id,
                        &input.task_id,
                        input.base_version,
                        &payload,
                    )
                }
            },
        )
    }

    #[tool(
        name = "workbench_knowledge_draft_create_v1",
        description = "Persist a first knowledge draft with must-not-exist precondition."
    )]
    fn knowledge_draft_create(
        &self,
        Parameters(input): Parameters<KnowledgeDraftInput>,
    ) -> Result<String, String> {
        let payload = knowledge_payload(&input.payload)?;
        let wire = serde_json::to_value(&input).map_err(|_| "serialization_failed".to_owned())?;
        self.write(
            "workbench.v1.knowledge.draft.create",
            &[Scope::Business],
            &input.context,
            "knowledge_draft",
            &input.draft_id,
            "must_not_exist".into(),
            None,
            Some(1),
            "knowledge.draft_created.v1",
            &wire,
            |s| {
                if input.expected_draft_version.is_some() {
                    return Err(crate::data::error::WorkbenchError::new(
                        crate::data::error::ErrorCode::ValidationFailed,
                        "draft create forbids expected version",
                    ));
                }
                s.save_knowledge_draft(
                    &operation_context(&input.context),
                    &input.draft_id,
                    &input.card_id,
                    None,
                    input.base_version,
                    &payload,
                )
            },
        )
    }

    #[tool(
        name = "workbench_knowledge_draft_update_v1",
        description = "Update a knowledge draft with draft-version CAS."
    )]
    fn knowledge_draft_update(
        &self,
        Parameters(input): Parameters<KnowledgeDraftInput>,
    ) -> Result<String, String> {
        let expected = input
            .expected_draft_version
            .ok_or_else(|| "validation_failed".to_owned())?;
        let payload = knowledge_payload(&input.payload)?;
        let wire = serde_json::to_value(&input).map_err(|_| "serialization_failed".to_owned())?;
        self.write(
            "workbench.v1.knowledge.draft.update",
            &[Scope::Business],
            &input.context,
            "knowledge_draft",
            &input.draft_id,
            format!("object_version={expected}"),
            Some(expected),
            Some(expected + 1),
            "knowledge.draft_updated.v1",
            &wire,
            |s| {
                s.save_knowledge_draft(
                    &operation_context(&input.context),
                    &input.draft_id,
                    &input.card_id,
                    Some(expected),
                    input.base_version,
                    &payload,
                )
            },
        )
    }

    #[tool(
        name = "workbench_knowledge_draft_rebase_v1",
        description = "Rebase a preserved knowledge draft with draft-version CAS."
    )]
    fn knowledge_draft_rebase(
        &self,
        Parameters(input): Parameters<DraftRebaseInput>,
    ) -> Result<String, String> {
        let wire = serde_json::to_value(&input).map_err(|_| "serialization_failed".to_owned())?;
        self.write(
            "workbench.v1.knowledge.draft.rebase",
            &[Scope::Business],
            &input.context,
            "knowledge_draft",
            &input.draft_id,
            format!("object_version={}", input.expected_draft_version),
            Some(input.expected_draft_version),
            Some(input.expected_draft_version + 1),
            "knowledge.draft_rebased.v1",
            &wire,
            |s| {
                s.rebase_knowledge_draft(
                    &operation_context(&input.context),
                    &input.draft_id,
                    input.expected_draft_version,
                    input.new_base_version,
                )
            },
        )
    }

    #[tool(
        name = "workbench_knowledge_draft_discard_v1",
        description = "Discard a knowledge draft; requires business AND destructive scopes."
    )]
    fn knowledge_draft_discard(
        &self,
        Parameters(input): Parameters<DraftDiscardInput>,
    ) -> Result<String, String> {
        let wire = serde_json::to_value(&input).map_err(|_| "serialization_failed".to_owned())?;
        self.write(
            "workbench.v1.knowledge.draft.discard",
            &[Scope::Business, Scope::Destructive],
            &input.context,
            "knowledge_draft",
            &input.draft_id,
            format!("object_version={}", input.expected_draft_version),
            Some(input.expected_draft_version),
            None,
            "knowledge.draft_discarded.v1",
            &wire,
            |s| {
                s.discard_knowledge_draft(
                    &operation_context(&input.context),
                    &input.draft_id,
                    input.expected_draft_version,
                )
            },
        )
    }

    #[tool(
        name = "workbench_knowledge_create_v1",
        description = "Explicitly create a knowledge card from its durable draft."
    )]
    fn knowledge_create(
        &self,
        Parameters(input): Parameters<KnowledgeSaveInput>,
    ) -> Result<String, String> {
        self.knowledge_save_impl(input, true)
    }

    #[tool(
        name = "workbench_knowledge_update_v1",
        description = "Explicitly update a knowledge card with object-version CAS."
    )]
    fn knowledge_update(
        &self,
        Parameters(input): Parameters<KnowledgeSaveInput>,
    ) -> Result<String, String> {
        self.knowledge_save_impl(input, false)
    }

    #[tool(
        name = "workbench_knowledge_archive_v1",
        description = "Archive a knowledge card using object-version CAS."
    )]
    fn knowledge_archive(
        &self,
        Parameters(input): Parameters<KnowledgeLifecycleInput>,
    ) -> Result<String, String> {
        self.knowledge_lifecycle(input, true)
    }

    #[tool(
        name = "workbench_knowledge_restore_v1",
        description = "Restore a knowledge card using object-version CAS."
    )]
    fn knowledge_restore(
        &self,
        Parameters(input): Parameters<KnowledgeLifecycleInput>,
    ) -> Result<String, String> {
        self.knowledge_lifecycle(input, false)
    }

    #[tool(
        name = "workbench_capture_draft_get_v1",
        description = "Read the single durable quick-capture draft and pending reconciliation identity."
    )]
    fn capture_draft_get(&self) -> Result<String, String> {
        self.execute("workbench.v1.capture.draft.get", &[Scope::Read], || {
            self.service()?.get_capture_draft().map_err(business_code)
        })
    }
    #[tool(
        name = "workbench_capture_pending_get_v1",
        description = "Read the authoritative frozen S0 binding for one pending quick-capture operation."
    )]
    fn capture_pending_get(
        &self,
        Parameters(input): Parameters<CapturePendingInput>,
    ) -> Result<String, String> {
        self.execute("workbench.v1.capture.pending.get", &[Scope::Read], || {
            self.service()?
                .get_capture_pending(
                    &input.store_generation,
                    &input.capture_id,
                    &input.operation_id,
                )
                .map_err(business_code)
        })
    }
    #[tool(
        name = "workbench_ideas_list_v1",
        description = "List or search authoritative ideas by lifecycle, title, notes and tags."
    )]
    fn ideas_list(&self, Parameters(input): Parameters<IdeaListInput>) -> Result<String, String> {
        self.execute("workbench.v1.ideas.list", &[Scope::Read], || {
            self.service()?
                .list_ideas(
                    input.status.as_deref(),
                    input.query.as_deref(),
                    input.include_archived,
                )
                .map_err(business_code)
        })
    }
    #[tool(
        name = "workbench_ideas_search_v1",
        description = "Search authoritative ideas by literal title, notes and normalized tag match."
    )]
    fn ideas_search(&self, Parameters(input): Parameters<IdeaListInput>) -> Result<String, String> {
        self.execute("workbench.v1.ideas.search", &[Scope::Read], || {
            self.service()?
                .list_ideas(
                    input.status.as_deref(),
                    input.query.as_deref(),
                    input.include_archived,
                )
                .map_err(business_code)
        })
    }
    #[tool(
        name = "workbench_idea_get_v1",
        description = "Get one idea aggregate, ordered tags and immutable conversion trace."
    )]
    fn idea_get(&self, Parameters(input): Parameters<IdeaIdInput>) -> Result<String, String> {
        self.execute("workbench.v1.idea.get", &[Scope::Read], || {
            self.service()?
                .get_idea(&input.idea_id)
                .map_err(business_code)
        })
    }
    #[tool(
        name = "workbench_idea_image_read_v1",
        description = "Read one idea screenshot with verified metadata and base64 image bytes."
    )]
    fn idea_image_read(
        &self,
        Parameters(input): Parameters<IdeaIdInput>,
    ) -> Result<String, String> {
        self.execute("workbench.v1.idea.image.read", &[Scope::Read], || {
            self.service()?
                .read_idea_image_v1(&input.idea_id)
                .map_err(business_code)
        })
    }
    #[tool(
        name = "workbench_image_asset_read_v1",
        description = "Read one stored image by object key, e.g. a knowledge card image referenced as `asset:<objectKey>#<bytes>` in its links. Add images to a card by uploading with workbench_idea_image_upload_v1 and adding a link whose url is `asset:<objectKey>#<byteLength>`."
    )]
    fn image_asset_read(
        &self,
        Parameters(input): Parameters<ImageAssetInput>,
    ) -> Result<String, String> {
        self.execute("workbench.v1.image.asset.read", &[Scope::Read], || {
            self.service()?
                .read_image_asset_v1(&input.object_key)
                .map_err(business_code)
        })
    }
    #[tool(
        name = "workbench_idea_trash_list_v1",
        description = "List recoverable trashed ideas while preserving content, tags and conversion trace."
    )]
    fn idea_trash_list(
        &self,
        Parameters(input): Parameters<TrashedIdeaListInput>,
    ) -> Result<String, String> {
        self.execute("workbench.v1.idea.trash.list", &[Scope::Read], || {
            self.service()?
                .list_trashed_ideas(input.query.as_deref())
                .map_err(business_code)
        })
    }
    #[tool(
        name = "workbench_capture_shortcut_state_get_v1",
        description = "Read desired shortcut policy. MCP never owns the GUI OS registration handle."
    )]
    fn shortcut_get(&self) -> Result<String, String> {
        self.execute(
            "workbench.v1.capture.shortcut.state.get",
            &[Scope::Read],
            || self.service()?.shortcut_policy().map_err(business_code),
        )
    }

    #[tool(
        name = "workbench_capture_draft_create_v1",
        description = "Create the one durable capture draft slot."
    )]
    fn capture_draft_create(
        &self,
        Parameters(input): Parameters<CaptureDraftWriteInput>,
    ) -> Result<String, String> {
        self.capture_draft_write(input, true)
    }
    #[tool(
        name = "workbench_capture_draft_update_v1",
        description = "Update the durable capture draft with object-version CAS."
    )]
    fn capture_draft_update(
        &self,
        Parameters(input): Parameters<CaptureDraftWriteInput>,
    ) -> Result<String, String> {
        self.capture_draft_write(input, false)
    }
    #[tool(
        name = "workbench_capture_draft_discard_v1",
        description = "Explicitly discard an editing capture draft; pending reconciliation is protected."
    )]
    fn capture_draft_discard(
        &self,
        Parameters(input): Parameters<CaptureDraftWriteInput>,
    ) -> Result<String, String> {
        let wire = serde_json::to_value(&input).map_err(|_| "serialization_failed".to_owned())?;
        let version = input
            .expected_version
            .ok_or_else(|| "validation_failed".to_owned())?;
        self.write(
            "workbench.v1.capture.draft.discard",
            &[Scope::Business, Scope::Destructive],
            &input.context,
            "capture",
            &input.capture_id,
            format!("object_version={version}"),
            Some(version),
            None,
            "capture.draft_discarded.v1",
            &wire,
            |s| {
                s.discard_capture_draft(
                    &operation_context(&input.context),
                    &input.capture_id,
                    version,
                )
            },
        )
    }
    #[tool(
        name = "workbench_capture_commit_v1",
        description = "Insert-once commit a durable capture to exactly one task or idea."
    )]
    fn capture_commit(
        &self,
        Parameters(input): Parameters<CaptureCommitInput>,
    ) -> Result<String, String> {
        let wire = serde_json::to_value(&input).map_err(|_| "serialization_failed".to_owned())?;
        let kind = parse_capture_type(&input.capture_type)?;
        self.write(
            "workbench.v1.capture.commit",
            &[Scope::Business],
            &input.context,
            "capture",
            &input.capture_id,
            format!("object_version={}", input.version),
            Some(input.version),
            None,
            "capture.committed.v1",
            &wire,
            |s| {
                let image = input.image.clone().map(UploadedIdeaImageV1::from);
                s.commit_capture_with_image_reliable(
                    &operation_context(&input.context),
                    &input.capture_id,
                    input.version,
                    kind,
                    &input.text,
                    &input.target_id,
                    &input.next_capture_id,
                    image.as_ref(),
                    input.attachment_id.as_deref(),
                )
            },
        )
    }
    #[tool(
        name = "workbench_idea_create_v1",
        description = "Create one authoritative inbox idea aggregate."
    )]
    fn idea_create(&self, Parameters(input): Parameters<IdeaWriteInput>) -> Result<String, String> {
        self.idea_write(input, true)
    }
    #[tool(
        name = "workbench_idea_image_upload_v1",
        description = "Upload one PNG, JPEG, or WebP image into the private content-addressed asset store. The returned descriptor can be atomically bound to an idea."
    )]
    fn idea_image_upload(
        &self,
        Parameters(input): Parameters<IdeaImageUploadInput>,
    ) -> Result<String, String> {
        let wire = serde_json::to_value(&input).map_err(|_| "serialization_failed".to_owned())?;
        self.write(
            "workbench.v1.idea.image.upload",
            &[Scope::Business],
            &input.context,
            "idea_image_upload",
            &input.context.operation_id,
            "content_digest".into(),
            None,
            None,
            "idea.image_uploaded.v1",
            &wire,
            |service| {
                service.upload_idea_image_v1(&UploadIdeaImageV1Request {
                    schema_version: input.schema_version,
                    mime_type: input.mime_type,
                    data_base64: input.data_base64,
                    width: input.width,
                    height: input.height,
                })
            },
        )
    }
    #[tool(
        name = "workbench_idea_create_with_image_v1",
        description = "Atomically create one inbox idea and bind a previously uploaded screenshot."
    )]
    fn idea_create_with_image(
        &self,
        Parameters(input): Parameters<IdeaCreateWithImageInput>,
    ) -> Result<String, String> {
        let wire = serde_json::to_value(&input).map_err(|_| "serialization_failed".to_owned())?;
        let payload = IdeaPayload {
            title: input.title.clone(),
            notes: input.notes.clone(),
            tags: input.tags.clone(),
        };
        let image: UploadedIdeaImageV1 = input.image.clone().into();
        self.write(
            "workbench.v1.idea.create_with_image",
            &[Scope::Business],
            &input.context,
            "idea",
            &input.idea_id,
            "must_not_exist".into(),
            None,
            Some(1),
            "idea.created_with_image.v1",
            &wire,
            |service| {
                service.create_idea_with_image_v1(
                    &operation_context(&input.context),
                    &input.idea_id,
                    &input.attachment_id,
                    &payload,
                    &image,
                )
            },
        )
    }
    #[tool(
        name = "workbench_idea_image_set_v1",
        description = "Replace or remove an idea screenshot using object-version CAS. Pass both attachmentId and image to replace, or both null to remove."
    )]
    fn idea_image_set(
        &self,
        Parameters(input): Parameters<IdeaImageSetInput>,
    ) -> Result<String, String> {
        let wire = serde_json::to_value(&input).map_err(|_| "serialization_failed".to_owned())?;
        let image = input.image.clone().map(UploadedIdeaImageV1::from);
        self.write(
            "workbench.v1.idea.image.set",
            &[Scope::Business],
            &input.context,
            "idea",
            &input.idea_id,
            format!("object_version={}", input.version),
            Some(input.version),
            Some(input.version + 1),
            "idea.image_changed.v1",
            &wire,
            |service| {
                service.set_idea_image_v1(
                    &operation_context(&input.context),
                    &input.idea_id,
                    input.version,
                    input.attachment_id.as_deref(),
                    image.as_ref(),
                )
            },
        )
    }
    #[tool(
        name = "workbench_idea_update_v1",
        description = "Update title, notes and complete tag set with object-version CAS."
    )]
    fn idea_update(&self, Parameters(input): Parameters<IdeaWriteInput>) -> Result<String, String> {
        self.idea_write(input, false)
    }
    #[tool(
        name = "workbench_idea_status_set_v1",
        description = "Set inbox or processed idea lifecycle using object-version CAS."
    )]
    fn idea_status(
        &self,
        Parameters(input): Parameters<IdeaStatusInput>,
    ) -> Result<String, String> {
        self.idea_status_write(input, false)
    }
    #[tool(
        name = "workbench_idea_archive_v1",
        description = "Archive an idea while preserving its pre-archive lifecycle."
    )]
    fn idea_archive(
        &self,
        Parameters(mut input): Parameters<IdeaStatusInput>,
    ) -> Result<String, String> {
        input.status = "archived".into();
        self.idea_status_write(input, false)
    }
    #[tool(
        name = "workbench_idea_restore_v1",
        description = "Restore an archived idea to its prior lifecycle."
    )]
    fn idea_restore(
        &self,
        Parameters(input): Parameters<IdeaStatusInput>,
    ) -> Result<String, String> {
        self.idea_status_write(input, true)
    }
    #[tool(
        name = "workbench_idea_trash_v1",
        description = "Move one idea to recoverable trash using object-version CAS; no content is physically deleted."
    )]
    fn idea_trash(&self, Parameters(input): Parameters<IdeaTrashInput>) -> Result<String, String> {
        self.idea_trash_write(input, false)
    }
    #[tool(
        name = "workbench_idea_trash_restore_v1",
        description = "Restore one trashed idea with the same stable identity, content and relations."
    )]
    fn idea_trash_restore(
        &self,
        Parameters(input): Parameters<IdeaTrashInput>,
    ) -> Result<String, String> {
        self.idea_trash_write(input, true)
    }
    #[tool(
        name = "workbench_idea_convert_task_v1",
        description = "Atomically convert an idea to exactly one task with immutable source trace."
    )]
    fn idea_convert_task(
        &self,
        Parameters(mut input): Parameters<IdeaConvertInput>,
    ) -> Result<String, String> {
        input.target_type = "task".into();
        self.idea_convert(input)
    }
    #[tool(
        name = "workbench_idea_convert_project_v1",
        description = "Atomically convert an idea to an appended active project with immutable source trace."
    )]
    fn idea_convert_project(
        &self,
        Parameters(mut input): Parameters<IdeaConvertInput>,
    ) -> Result<String, String> {
        input.target_type = "project".into();
        self.idea_convert(input)
    }
    #[tool(
        name = "workbench_idea_convert_knowledge_v1",
        description = "Atomically convert an idea to a substantive local knowledge card with source trace."
    )]
    fn idea_convert_knowledge(
        &self,
        Parameters(mut input): Parameters<IdeaConvertInput>,
    ) -> Result<String, String> {
        input.target_type = "knowledge".into();
        self.idea_convert(input)
    }
    #[tool(
        name = "workbench_capture_shortcut_update_v1",
        description = "Update shortcut policy only through the GUI runtime owner; stdio MCP fails closed."
    )]
    fn shortcut_update(
        &self,
        Parameters(_input): Parameters<ShortcutUpdateInput>,
    ) -> Result<String, String> {
        Err("shortcut_runtime_unavailable".into())
    }
}

impl McpServer {
    fn capture_draft_write(
        &self,
        input: CaptureDraftWriteInput,
        create: bool,
    ) -> Result<String, String> {
        if create != input.expected_version.is_none() {
            return Err("validation_failed".into());
        }
        let wire = serde_json::to_value(&input).map_err(|_| "serialization_failed".to_owned())?;
        let kind = input
            .capture_type
            .as_deref()
            .map(parse_capture_type)
            .transpose()?;
        let cap = if create {
            "workbench.v1.capture.draft.create"
        } else {
            "workbench.v1.capture.draft.update"
        };
        let event = if create {
            "capture.draft_created.v1"
        } else {
            "capture.draft_updated.v1"
        };
        self.write(
            cap,
            &[Scope::Business],
            &input.context,
            "capture",
            &input.capture_id,
            if create {
                "must_not_exist".into()
            } else {
                format!("object_version={}", input.expected_version.unwrap())
            },
            input.expected_version,
            input.expected_version.map(|x| x + 1).or(Some(1)),
            event,
            &wire,
            |s| {
                s.save_capture_draft(
                    &operation_context(&input.context),
                    &input.capture_id,
                    input.expected_version,
                    kind,
                    &input.text,
                )
            },
        )
    }
    fn idea_write(&self, input: IdeaWriteInput, create: bool) -> Result<String, String> {
        if create != input.version.is_none() {
            return Err("validation_failed".into());
        }
        let wire = serde_json::to_value(&input).map_err(|_| "serialization_failed".to_owned())?;
        let payload = IdeaPayload {
            title: input.title.clone(),
            notes: input.notes.clone(),
            tags: input.tags.clone(),
        };
        let cap = if create {
            "workbench.v1.idea.create"
        } else {
            "workbench.v1.idea.update"
        };
        let event = if create {
            "idea.created.v1"
        } else {
            "idea.updated.v1"
        };
        self.write(
            cap,
            &[Scope::Business],
            &input.context,
            "idea",
            &input.idea_id,
            if create {
                "must_not_exist".into()
            } else {
                format!("object_version={}", input.version.unwrap())
            },
            input.version,
            input.version.map(|x| x + 1).or(Some(1)),
            event,
            &wire,
            |s| {
                if create {
                    s.create_idea(&operation_context(&input.context), &input.idea_id, &payload)
                } else {
                    s.update_idea(
                        &operation_context(&input.context),
                        &input.idea_id,
                        input.version.unwrap(),
                        &payload,
                    )
                }
            },
        )
    }
    fn idea_status_write(&self, input: IdeaStatusInput, restore: bool) -> Result<String, String> {
        let wire = serde_json::to_value(&input).map_err(|_| "serialization_failed".to_owned())?;
        let cap = if restore {
            "workbench.v1.idea.restore"
        } else if input.status == "archived" {
            "workbench.v1.idea.archive"
        } else {
            "workbench.v1.idea.status.set"
        };
        let event = if restore {
            "idea.restored.v1"
        } else if input.status == "archived" {
            "idea.archived.v1"
        } else {
            "idea.status_changed.v1"
        };
        self.write(
            cap,
            &[Scope::Business],
            &input.context,
            "idea",
            &input.idea_id,
            format!("object_version={}", input.version),
            Some(input.version),
            Some(input.version + 1),
            event,
            &wire,
            |s| {
                if restore {
                    s.restore_idea(
                        &operation_context(&input.context),
                        &input.idea_id,
                        input.version,
                    )
                } else {
                    s.set_idea_status(
                        &operation_context(&input.context),
                        &input.idea_id,
                        input.version,
                        &input.status,
                    )
                }
            },
        )
    }
    fn idea_trash_write(&self, input: IdeaTrashInput, restore: bool) -> Result<String, String> {
        let wire = serde_json::to_value(&input).map_err(|_| "serialization_failed".to_owned())?;
        let capability = if restore {
            "workbench.v1.idea.trash.restore"
        } else {
            "workbench.v1.idea.trash"
        };
        let event = if restore {
            "idea.restored_from_trash.v1"
        } else {
            "idea.trashed.v1"
        };
        self.write(
            capability,
            &[Scope::Business],
            &input.context,
            "idea",
            &input.idea_id,
            format!("object_version={}", input.version),
            Some(input.version),
            Some(input.version + 1),
            event,
            &wire,
            |service| {
                if restore {
                    service.restore_idea_from_trash(
                        &operation_context(&input.context),
                        &input.idea_id,
                        input.version,
                    )
                } else {
                    service.move_idea_to_trash(
                        &operation_context(&input.context),
                        &input.idea_id,
                        input.version,
                    )
                }
            },
        )
    }
    fn idea_convert(&self, input: IdeaConvertInput) -> Result<String, String> {
        let wire = serde_json::to_value(&input).map_err(|_| "serialization_failed".to_owned())?;
        let kind = parse_conversion_type(&input.target_type)?;
        let cap = match kind {
            ConversionTargetType::Task => "workbench.v1.idea.convert.task",
            ConversionTargetType::Project => "workbench.v1.idea.convert.project",
            ConversionTargetType::Knowledge => "workbench.v1.idea.convert.knowledge",
        };
        self.write(
            cap,
            &[Scope::Business],
            &input.context,
            "idea",
            &input.idea_id,
            format!("object_version={}", input.idea_version),
            Some(input.idea_version),
            Some(input.idea_version + 1),
            "idea.converted.v1",
            &wire,
            |s| {
                s.convert_idea(
                    &operation_context(&input.context),
                    &input.idea_id,
                    input.idea_version,
                    &input.conversion_id,
                    kind,
                    &input.target_id,
                    &input.title,
                    &input.body,
                    &input.tags,
                )
            },
        )
    }
    fn project_lifecycle(
        &self,
        input: ProjectLifecycleInput,
        archive: bool,
    ) -> Result<String, String> {
        let wire = serde_json::to_value(&input).map_err(|_| "serialization_failed".to_owned())?;
        let capability = if archive {
            "workbench.v1.project.archive"
        } else {
            "workbench.v1.project.restore"
        };
        let event = if archive {
            "project.archived.v1"
        } else {
            "project.restored.v1"
        };
        self.write(
            capability,
            &[Scope::Business],
            &input.context,
            "project",
            &input.project_id,
            format!(
                "object_version={};collection_version={}",
                input.version, input.collection_version
            ),
            Some(input.version),
            Some(input.version + 1),
            event,
            &wire,
            |service| {
                if archive {
                    service.archive_project(
                        &operation_context(&input.context),
                        &input.project_id,
                        input.version,
                        input.collection_version,
                    )
                } else {
                    service.restore_project(
                        &operation_context(&input.context),
                        &input.project_id,
                        input.version,
                        input.collection_version,
                    )
                }
            },
        )
    }

    fn knowledge_save_impl(
        &self,
        input: KnowledgeSaveInput,
        create: bool,
    ) -> Result<String, String> {
        if create != (input.base_version == 0) {
            return Err("validation_failed".into());
        }
        let payload = knowledge_payload(&input.payload)?;
        let wire = serde_json::to_value(&input).map_err(|_| "serialization_failed".to_owned())?;
        let capability = if create {
            "workbench.v1.knowledge.create"
        } else {
            "workbench.v1.knowledge.update"
        };
        let event = if create {
            "knowledge.created.v1"
        } else {
            "knowledge.updated.v1"
        };
        let precondition = if create {
            "must_not_exist".into()
        } else {
            format!("object_version={}", input.base_version)
        };
        self.write(
            capability,
            &[Scope::Business],
            &input.context,
            "knowledge_card",
            &input.card_id,
            precondition,
            if create {
                None
            } else {
                Some(input.base_version)
            },
            Some(input.base_version + 1),
            event,
            &wire,
            |s| {
                let context = operation_context(&input.context);
                let prepared = s.prepare_knowledge_save(
                    &context,
                    &input.draft_id,
                    input.expected_draft_version,
                    &input.card_id,
                    input.base_version,
                    &payload,
                )?;
                if matches!(
                    prepared.status,
                    crate::data::detail::OperationStatus::Committed
                        | crate::data::detail::OperationStatus::ExplicitFailed
                ) {
                    Ok(prepared)
                } else {
                    s.commit_knowledge_save(
                        &context,
                        &input.draft_id,
                        &input.card_id,
                        input.base_version,
                        &payload,
                    )
                }
            },
        )
    }
    fn knowledge_lifecycle(
        &self,
        input: KnowledgeLifecycleInput,
        archived: bool,
    ) -> Result<String, String> {
        let wire = serde_json::to_value(&input).map_err(|_| "serialization_failed".to_owned())?;
        let capability = if archived {
            "workbench.v1.knowledge.archive"
        } else {
            "workbench.v1.knowledge.restore"
        };
        let event = if archived {
            "knowledge.archived.v1"
        } else {
            "knowledge.restored.v1"
        };
        self.write(
            capability,
            &[Scope::Business],
            &input.context,
            "knowledge_card",
            &input.card_id,
            format!("object_version={}", input.version),
            Some(input.version),
            Some(input.version + 1),
            event,
            &wire,
            |s| {
                s.set_knowledge_archived(
                    &operation_context(&input.context),
                    &input.card_id,
                    input.version,
                    archived,
                )
            },
        )
    }
}

fn control_message(error: ControlError) -> String {
    match error.retry_after_ms {
        Some(retry_after_ms) => {
            json!({"code":error.code,"retry_after_ms":retry_after_ms}).to_string()
        }
        None => error.code.to_owned(),
    }
}

fn event_for(capability: &str) -> Option<&'static str> {
    match capability {
        "workbench.v2.task.create" => Some("task.created.v2"),
        "workbench.v2.task.update" => Some("task.updated.v2"),
        "workbench.v2.task.status.set" => Some("task.status_changed.v2"),
        "workbench.v2.task.complete" => Some("task.completed.v2"),
        "workbench.v2.task.archive" => Some("task.archived.v2"),
        "workbench.v2.task.restore" => Some("task.restored.v2"),
        "workbench.v1.task.create" => Some("task.created.v1"),
        "workbench.v1.task.update" => Some("task.updated.v1"),
        "workbench.v1.task.status.set" => Some("task.status_changed.v1"),
        "workbench.v1.task.complete" => Some("task.completed.v1"),
        "workbench.v1.task.archive" => Some("task.archived.v1"),
        "workbench.v1.task.detail.draft.create" => Some("task_detail.draft_created.v1"),
        "workbench.v1.task.detail.draft.update" => Some("task_detail.draft_updated.v1"),
        "workbench.v1.task.detail.draft.rebase" => Some("task_detail.draft_rebased.v1"),
        "workbench.v1.task.detail.draft.discard" => Some("task_detail.draft_discarded.v1"),
        "workbench.v1.task.detail.save" => Some("task_detail.saved.v1"),
        "workbench.v1.knowledge.draft.create" => Some("knowledge.draft_created.v1"),
        "workbench.v1.knowledge.draft.update" => Some("knowledge.draft_updated.v1"),
        "workbench.v1.knowledge.draft.rebase" => Some("knowledge.draft_rebased.v1"),
        "workbench.v1.knowledge.draft.discard" => Some("knowledge.draft_discarded.v1"),
        "workbench.v1.knowledge.create" => Some("knowledge.created.v1"),
        "workbench.v1.knowledge.update" => Some("knowledge.updated.v1"),
        "workbench.v1.knowledge.archive" => Some("knowledge.archived.v1"),
        "workbench.v1.knowledge.restore" => Some("knowledge.restored.v1"),
        "workbench.v1.project.create" => Some("project.created.v1"),
        "workbench.v1.project.rename" => Some("project.renamed.v1"),
        "workbench.v1.project.reorder" => Some("project.reordered.v1"),
        "workbench.v1.project.archive" => Some("project.archived.v1"),
        "workbench.v1.project.restore" => Some("project.restored.v1"),
        "workbench.v1.project.retire" => Some("project.retired.v1"),
        "workbench.v1.category.create" => Some("category.created.v1"),
        "workbench.v1.category.rename" => Some("category.renamed.v1"),
        "workbench.v1.category.reorder" => Some("category.reordered.v1"),
        "workbench.v1.category.merge" => Some("category.merged.v1"),
        "workbench.v1.category.retire" => Some("category.retired.v1"),
        "workbench.v1.idea.trash" => Some("idea.trashed.v1"),
        "workbench.v1.idea.trash.restore" => Some("idea.restored_from_trash.v1"),
        "workbench.v2.trash.move" => Some("trash.moved.v1"),
        "workbench.v2.trash.restore" => Some("trash.restored.v1"),
        _ => None,
    }
}

fn catalog(granted: &[String]) -> Value {
    let entries = [
        (
            "workbench.v1.control.capabilities.list",
            "workbench_control_capabilities_list_v1",
            vec![],
        ),
        (
            "workbench.v1.control.status.get",
            "workbench_control_status_get_v1",
            vec![],
        ),
        (
            "workbench.v2.control.compatibility.check",
            "workbench_control_compatibility_check_v2",
            vec!["read"],
        ),
        (
            "workbench.v1.bootstrap",
            "workbench_bootstrap_v1",
            vec!["read"],
        ),
        (
            "workbench.v2.bootstrap",
            "workbench_bootstrap_v2",
            vec!["read"],
        ),
        (
            "workbench.v1.classification.management.get",
            "workbench_classification_management_get_v1",
            vec!["read"],
        ),
        (
            "workbench.v1.classification.create_operation.reconcile",
            "workbench_reference_create_operation_reconcile_v1",
            vec!["read"],
        ),
        (
            "workbench.v1.task.home.query",
            "workbench_task_home_query_v1",
            vec!["read"],
        ),
        (
            "workbench.v2.task.home.query",
            "workbench_task_home_query_v2",
            vec!["read"],
        ),
        (
            "workbench.v2.task.lifecycle.list",
            "workbench_task_lifecycle_list_v2",
            vec!["read"],
        ),
        (
            "workbench.v1.task.detail.get",
            "workbench_task_detail_get_v1",
            vec!["read"],
        ),
        (
            "workbench.v2.task.write_snapshot.get",
            "workbench_task_write_snapshot_get_v2",
            vec!["read"],
        ),
        (
            "workbench.v2.task.restore_operation.reconcile",
            "workbench_task_restore_operation_reconcile_v2",
            vec!["read"],
        ),
        (
            "workbench.v2.task.field_operation.reconcile",
            "workbench_task_field_operation_reconcile_v2",
            vec!["read"],
        ),
        (
            "workbench.v1.knowledge.list",
            "workbench_knowledge_list_v1",
            vec!["read"],
        ),
        (
            "workbench.v1.knowledge.search",
            "workbench_knowledge_search_v1",
            vec!["read"],
        ),
        (
            "workbench.v1.knowledge.get",
            "workbench_knowledge_get_v1",
            vec!["read"],
        ),
        (
            "workbench.v1.operation.get",
            "workbench_operation_get_v1",
            vec!["read"],
        ),
        (
            "workbench.v1.control.audit.query",
            "workbench_control_audit_query_v1",
            vec!["admin"],
        ),
        (
            "workbench.v1.control.events.poll",
            "workbench_control_events_poll_v1",
            vec!["read"],
        ),
        (
            "workbench.v2.control.events.poll",
            "workbench_control_events_poll_v2",
            vec!["read"],
        ),
        (
            "workbench.v1.capture.draft.get",
            "workbench_capture_draft_get_v1",
            vec!["read"],
        ),
        (
            "workbench.v1.capture.pending.get",
            "workbench_capture_pending_get_v1",
            vec!["read"],
        ),
        (
            "workbench.v1.ideas.list",
            "workbench_ideas_list_v1",
            vec!["read"],
        ),
        (
            "workbench.v1.ideas.search",
            "workbench_ideas_search_v1",
            vec!["read"],
        ),
        (
            "workbench.v1.idea.get",
            "workbench_idea_get_v1",
            vec!["read"],
        ),
        (
            "workbench.v1.idea.image.read",
            "workbench_idea_image_read_v1",
            vec!["read"],
        ),
        (
            "workbench.v1.image.asset.read",
            "workbench_image_asset_read_v1",
            vec!["read"],
        ),
        (
            "workbench.v1.idea.trash.list",
            "workbench_idea_trash_list_v1",
            vec!["read"],
        ),
        (
            "workbench.v1.capture.shortcut.state.get",
            "workbench_capture_shortcut_state_get_v1",
            vec!["read"],
        ),
        (
            "workbench.v2.trash.list",
            "workbench_trash_list_v1",
            vec!["read"],
        ),
        (
            "workbench.v2.trash.project.preview",
            "workbench_trash_project_preview_v1",
            vec!["read"],
        ),
        (
            "workbench.v2.export.get",
            "workbench_export_get_v1",
            vec!["read"],
        ),
        (
            "workbench.v2.export.file.read",
            "workbench_export_file_read_v1",
            vec!["read"],
        ),
        (
            "workbench.v2.backup.list",
            "workbench_backup_list_v1",
            vec!["read"],
        ),
        (
            "workbench.v2.backup.get",
            "workbench_backup_get_v1",
            vec!["read"],
        ),
        (
            "workbench.v2.backup.operation.get",
            "workbench_backup_operation_get_v1",
            vec!["read"],
        ),
        (
            "workbench.v2.backup.restore.preview",
            "workbench_backup_restore_preview_v1",
            vec!["read"],
        ),
    ];
    let mut values:Vec<Value>=entries.into_iter().map(|(id,name,scopes)|{
        let legacy_task=id=="workbench.v1.bootstrap"||id=="workbench.v1.task.home.query";
        let protocol=if id.starts_with("workbench.v2."){"workbench.v2"}else{"workbench.v1"};
        let available=!legacy_task&&scopes.iter().all(|scope|granted.iter().any(|value|value==scope));
        json!({"capabilityId":id,"toolName":name,"protocolVersion":protocol,"commandVersion":if protocol=="workbench.v2"{2}else{1},"requiredScopes":scopes,"available":available,"inputSchema":input_schema(name),"resultSchema":read_result_schema(name),"write":false,"reversible":false,"batchMode":"single_only","concurrencyPrecondition":"none","operationRequirement":"none","events":[],"auditClass":"access","rateLimitPolicyId":"rate-limit-v1","deprecatedAt":if legacy_task{Some("2026-08-30")}else{None},"removeAfter":null,"upgradeRequired":legacy_task})
    }).collect();
    let writes = [
        (
            "workbench.v1.task.create",
            "workbench_task_create_v1",
            vec!["business"],
            "must_not_exist",
            "task.created.v1",
        ),
        (
            "workbench.v1.task.update",
            "workbench_task_update_v1",
            vec!["business"],
            "object_version",
            "task.updated.v1",
        ),
        (
            "workbench.v1.task.status.set",
            "workbench_task_status_set_v1",
            vec!["business"],
            "object_version",
            "task.status_changed.v1",
        ),
        (
            "workbench.v1.task.complete",
            "workbench_task_complete_v1",
            vec!["business"],
            "object_version",
            "task.completed.v1",
        ),
        (
            "workbench.v1.task.archive",
            "workbench_task_archive_v1",
            vec!["business"],
            "object_version",
            "task.archived.v1",
        ),
        (
            "workbench.v2.task.create",
            "workbench_task_create_v2",
            vec!["business"],
            "must_not_exist",
            "task.created.v2",
        ),
        (
            "workbench.v2.task.update",
            "workbench_task_update_v2",
            vec!["business"],
            "object_version",
            "task.updated.v2",
        ),
        (
            "workbench.v2.task.status.set",
            "workbench_task_status_set_v2",
            vec!["business"],
            "object_version",
            "task.status_changed.v2",
        ),
        (
            "workbench.v2.task.complete",
            "workbench_task_complete_v2",
            vec!["business"],
            "object_version",
            "task.completed.v2",
        ),
        (
            "workbench.v2.task.archive",
            "workbench_task_archive_v2",
            vec!["business"],
            "object_version",
            "task.archived.v2",
        ),
        (
            "workbench.v2.task.restore",
            "workbench_task_restore_v2",
            vec!["business"],
            "object_version",
            "task.restored.v2",
        ),
        (
            "workbench.v1.task.detail.draft.create",
            "workbench_task_detail_draft_create_v1",
            vec!["business"],
            "must_not_exist",
            "task_detail.draft_created.v1",
        ),
        (
            "workbench.v1.task.detail.draft.update",
            "workbench_task_detail_draft_update_v1",
            vec!["business"],
            "object_version",
            "task_detail.draft_updated.v1",
        ),
        (
            "workbench.v1.task.detail.draft.rebase",
            "workbench_task_detail_draft_rebase_v1",
            vec!["business"],
            "object_version",
            "task_detail.draft_rebased.v1",
        ),
        (
            "workbench.v1.task.detail.draft.discard",
            "workbench_task_detail_draft_discard_v1",
            vec!["business", "destructive"],
            "object_version",
            "task_detail.draft_discarded.v1",
        ),
        (
            "workbench.v1.task.detail.save",
            "workbench_task_detail_save_v1",
            vec!["business"],
            "object_version",
            "task_detail.saved.v1",
        ),
        (
            "workbench.v1.knowledge.draft.create",
            "workbench_knowledge_draft_create_v1",
            vec!["business"],
            "must_not_exist",
            "knowledge.draft_created.v1",
        ),
        (
            "workbench.v1.knowledge.draft.update",
            "workbench_knowledge_draft_update_v1",
            vec!["business"],
            "object_version",
            "knowledge.draft_updated.v1",
        ),
        (
            "workbench.v1.knowledge.draft.rebase",
            "workbench_knowledge_draft_rebase_v1",
            vec!["business"],
            "object_version",
            "knowledge.draft_rebased.v1",
        ),
        (
            "workbench.v1.knowledge.draft.discard",
            "workbench_knowledge_draft_discard_v1",
            vec!["business", "destructive"],
            "object_version",
            "knowledge.draft_discarded.v1",
        ),
        (
            "workbench.v1.knowledge.create",
            "workbench_knowledge_create_v1",
            vec!["business"],
            "must_not_exist",
            "knowledge.created.v1",
        ),
        (
            "workbench.v1.knowledge.update",
            "workbench_knowledge_update_v1",
            vec!["business"],
            "object_version",
            "knowledge.updated.v1",
        ),
        (
            "workbench.v1.knowledge.archive",
            "workbench_knowledge_archive_v1",
            vec!["business"],
            "object_version",
            "knowledge.archived.v1",
        ),
        (
            "workbench.v1.knowledge.restore",
            "workbench_knowledge_restore_v1",
            vec!["business"],
            "object_version",
            "knowledge.restored.v1",
        ),
        (
            "workbench.v1.project.create",
            "workbench_project_create_v1",
            vec!["business"],
            "collection_version",
            "project.created.v1",
        ),
        (
            "workbench.v1.project.rename",
            "workbench_project_rename_v1",
            vec!["business"],
            "object_version",
            "project.renamed.v1",
        ),
        (
            "workbench.v1.project.reorder",
            "workbench_project_reorder_v1",
            vec!["business"],
            "collection_version",
            "project.reordered.v1",
        ),
        (
            "workbench.v1.project.archive",
            "workbench_project_archive_v1",
            vec!["business"],
            "object_and_collection_version",
            "project.archived.v1",
        ),
        (
            "workbench.v1.project.restore",
            "workbench_project_restore_v1",
            vec!["business"],
            "object_and_collection_version",
            "project.restored.v1",
        ),
        (
            "workbench.v1.project.retire",
            "workbench_project_retire_v1",
            vec!["business", "destructive"],
            "object_and_collection_version",
            "project.retired.v1",
        ),
        (
            "workbench.v1.category.create",
            "workbench_category_create_v1",
            vec!["business"],
            "collection_version",
            "category.created.v1",
        ),
        (
            "workbench.v1.category.rename",
            "workbench_category_rename_v1",
            vec!["business"],
            "object_version",
            "category.renamed.v1",
        ),
        (
            "workbench.v1.category.reorder",
            "workbench_category_reorder_v1",
            vec!["business"],
            "collection_version",
            "category.reordered.v1",
        ),
        (
            "workbench.v1.category.merge",
            "workbench_category_merge_v1",
            vec!["business", "destructive"],
            "object_and_collection_version",
            "category.merged.v1",
        ),
        (
            "workbench.v1.category.retire",
            "workbench_category_retire_v1",
            vec!["business", "destructive"],
            "object_and_collection_version",
            "category.retired.v1",
        ),
        (
            "workbench.v1.capture.draft.create",
            "workbench_capture_draft_create_v1",
            vec!["business"],
            "must_not_exist",
            "capture.draft_created.v1",
        ),
        (
            "workbench.v1.capture.draft.update",
            "workbench_capture_draft_update_v1",
            vec!["business"],
            "object_version",
            "capture.draft_updated.v1",
        ),
        (
            "workbench.v1.capture.draft.discard",
            "workbench_capture_draft_discard_v1",
            vec!["business", "destructive"],
            "object_version",
            "capture.draft_discarded.v1",
        ),
        (
            "workbench.v1.capture.commit",
            "workbench_capture_commit_v1",
            vec!["business"],
            "object_version",
            "capture.committed.v1",
        ),
        (
            "workbench.v1.idea.create",
            "workbench_idea_create_v1",
            vec!["business"],
            "must_not_exist",
            "idea.created.v1",
        ),
        (
            "workbench.v1.idea.image.upload",
            "workbench_idea_image_upload_v1",
            vec!["business"],
            "content_digest",
            "idea.image_uploaded.v1",
        ),
        (
            "workbench.v1.idea.create_with_image",
            "workbench_idea_create_with_image_v1",
            vec!["business"],
            "must_not_exist",
            "idea.created_with_image.v1",
        ),
        (
            "workbench.v1.idea.image.set",
            "workbench_idea_image_set_v1",
            vec!["business"],
            "object_version",
            "idea.image_changed.v1",
        ),
        (
            "workbench.v1.idea.update",
            "workbench_idea_update_v1",
            vec!["business"],
            "object_version",
            "idea.updated.v1",
        ),
        (
            "workbench.v1.idea.status.set",
            "workbench_idea_status_set_v1",
            vec!["business"],
            "object_version",
            "idea.status_changed.v1",
        ),
        (
            "workbench.v1.idea.archive",
            "workbench_idea_archive_v1",
            vec!["business"],
            "object_version",
            "idea.archived.v1",
        ),
        (
            "workbench.v1.idea.restore",
            "workbench_idea_restore_v1",
            vec!["business"],
            "object_version",
            "idea.restored.v1",
        ),
        (
            "workbench.v1.idea.trash",
            "workbench_idea_trash_v1",
            vec!["business"],
            "object_version",
            "idea.trashed.v1",
        ),
        (
            "workbench.v1.idea.trash.restore",
            "workbench_idea_trash_restore_v1",
            vec!["business"],
            "object_version",
            "idea.restored_from_trash.v1",
        ),
        (
            "workbench.v1.idea.convert.task",
            "workbench_idea_convert_task_v1",
            vec!["business"],
            "object_version",
            "idea.converted.v1",
        ),
        (
            "workbench.v1.idea.convert.project",
            "workbench_idea_convert_project_v1",
            vec!["business"],
            "object_version",
            "idea.converted.v1",
        ),
        (
            "workbench.v1.idea.convert.knowledge",
            "workbench_idea_convert_knowledge_v1",
            vec!["business"],
            "object_version",
            "idea.converted.v1",
        ),
        (
            "workbench.v1.capture.shortcut.update",
            "workbench_capture_shortcut_update_v1",
            vec!["business"],
            "policy_version",
            "capture.shortcut_changed.v1",
        ),
        (
            "workbench.v2.trash.move",
            "workbench_trash_move_v1",
            vec!["business"],
            "object_or_project_task_set_cas",
            "trash.moved.v1",
        ),
        (
            "workbench.v2.trash.restore",
            "workbench_trash_restore_v1",
            vec!["business"],
            "object_and_optional_collection_version",
            "trash.restored.v1",
        ),
        (
            "workbench.v2.export.create",
            "workbench_export_create_v1",
            vec!["read", "business"],
            "store_generation_and_operation_id",
            "export.created.v1",
        ),
        (
            "workbench.v2.backup.create",
            "workbench_backup_create_v1",
            vec!["read", "business"],
            "store_generation_and_operation_id",
            "backup.created.v1",
        ),
        (
            "workbench.v2.backup.verify",
            "workbench_backup_verify_v1",
            vec!["read", "business"],
            "artifact_digest_and_operation_id",
            "backup.verified.v1",
        ),
        (
            "workbench.v2.backup.policy.update",
            "workbench_backup_policy_update_v1",
            vec!["business"],
            "policy_version_and_operation_id",
            "backup.policy_changed.v1",
        ),
        (
            "workbench.v2.backup.restore",
            "workbench_backup_restore_v1",
            vec!["business", "destructive"],
            "preview_token_generation_digest_and_operation_id",
            "backup.restored.v1",
        ),
        (
            "workbench.v2.backup.delete",
            "workbench_backup_delete_v1",
            vec!["business", "destructive"],
            "artifact_digest_and_operation_id",
            "backup.deleted.v1",
        ),
    ];
    values.extend(writes.into_iter().map(|(id,name,scopes,precondition,event)|{let legacy_task=id.starts_with("workbench.v1.task.")&&!id.contains("detail");let restore_paused=id=="workbench.v2.backup.restore";let protocol=if id.starts_with("workbench.v2."){"workbench.v2"}else{"workbench.v1"};let available=!legacy_task&&!restore_paused&&scopes.iter().all(|scope|granted.iter().any(|value|value==scope));json!({"capabilityId":id,"toolName":name,"protocolVersion":protocol,"commandVersion":if protocol=="workbench.v2"{2}else{1},"requiredScopes":scopes,"available":available,"inputSchema":write_input_schema(name),"resultSchema":{"type":"object","required":["protocolVersion","result"],"properties":{"protocolVersion":{"const":protocol}}},"write":true,"reversible":!name.contains("discard")&&!name.contains("retire")&&!name.contains("merge")&&!name.contains("backup_restore")&&!name.contains("backup_delete"),"batchMode":"single_only","concurrencyPrecondition":precondition,"operationRequirement":"required","events":[event],"auditClass":"operation","rateLimitPolicyId":"rate-limit-v1","deprecatedAt":if legacy_task{Some("2026-08-30")}else{None},"removeAfter":null,"upgradeRequired":legacy_task})}));
    Value::Array(values)
}

pub fn catalog_diagnostics() -> CatalogDiagnostics {
    let value = catalog(&[
        "read".to_owned(),
        "business".to_owned(),
        "destructive".to_owned(),
        "admin".to_owned(),
    ]);
    let encoded = serde_json::to_vec(&value).unwrap_or_default();
    let digest = format!("{:x}", Sha256::digest(encoded));
    let entries = value.as_array().cloned().unwrap_or_default();
    CatalogDiagnostics {
        revision: CATALOG_REVISION,
        digest,
        published_at_ms: CATALOG_PUBLISHED_AT_MS,
        total: entries.len(),
        available: entries
            .iter()
            .filter(|entry| entry["available"] == true)
            .count(),
        read: entries
            .iter()
            .filter(|entry| entry["write"] == false && entry["available"] == true)
            .count(),
        write: entries
            .iter()
            .filter(|entry| entry["write"] == true && entry["available"] == true)
            .count(),
    }
}

fn dto_schema<T: schemars::JsonSchema>() -> Value {
    serde_json::to_value(schemars::schema_for!(T)).unwrap_or_else(|_| json!({}))
}

fn write_input_schema(name: &str) -> Value {
    match name {
        "workbench_export_create_v1" => dto_schema::<ExportCreateInput>(),
        "workbench_backup_create_v1" => dto_schema::<BackupCreateInput>(),
        "workbench_backup_verify_v1" | "workbench_backup_delete_v1" => {
            dto_schema::<BackupBoundWriteInput>()
        }
        "workbench_backup_policy_update_v1" => dto_schema::<BackupPolicyUpdateInput>(),
        "workbench_backup_restore_v1" => dto_schema::<RestoreBackupInput>(),
        "workbench_trash_move_v1" | "workbench_trash_restore_v1" => dto_schema::<TrashWriteInput>(),
        "workbench_task_create_v1" => dto_schema::<TaskCreateInput>(),
        "workbench_task_update_v1" => dto_schema::<TaskUpdateInput>(),
        "workbench_task_create_v2" => dto_schema::<TaskCreateInputV2>(),
        "workbench_task_update_v2" => dto_schema::<TaskUpdateInputV2>(),
        "workbench_task_status_set_v1" => dto_schema::<TaskStatusInput>(),
        "workbench_task_status_set_v2" => dto_schema::<TaskStatusInput>(),
        "workbench_task_complete_v1"
        | "workbench_task_archive_v1"
        | "workbench_task_complete_v2"
        | "workbench_task_archive_v2"
        | "workbench_task_restore_v2" => dto_schema::<TaskLifecycleInput>(),
        "workbench_task_detail_draft_create_v1" | "workbench_task_detail_draft_update_v1" => {
            dto_schema::<DetailDraftInput>()
        }
        "workbench_task_detail_draft_rebase_v1" | "workbench_knowledge_draft_rebase_v1" => {
            dto_schema::<DraftRebaseInput>()
        }
        "workbench_task_detail_draft_discard_v1" | "workbench_knowledge_draft_discard_v1" => {
            dto_schema::<DraftDiscardInput>()
        }
        "workbench_task_detail_save_v1" => dto_schema::<DetailSaveInput>(),
        "workbench_knowledge_draft_create_v1" | "workbench_knowledge_draft_update_v1" => {
            dto_schema::<KnowledgeDraftInput>()
        }
        "workbench_knowledge_create_v1" | "workbench_knowledge_update_v1" => {
            dto_schema::<KnowledgeSaveInput>()
        }
        "workbench_knowledge_archive_v1" | "workbench_knowledge_restore_v1" => {
            dto_schema::<KnowledgeLifecycleInput>()
        }
        "workbench_project_create_v1" => dto_schema::<ProjectCreateInput>(),
        "workbench_project_rename_v1" => dto_schema::<ProjectRenameInput>(),
        "workbench_project_reorder_v1" => dto_schema::<ProjectReorderInput>(),
        "workbench_project_archive_v1" | "workbench_project_restore_v1" => {
            dto_schema::<ProjectLifecycleInput>()
        }
        "workbench_project_retire_v1" => dto_schema::<ProjectRetireInput>(),
        "workbench_category_create_v1" => dto_schema::<CategoryCreateInput>(),
        "workbench_category_rename_v1" => dto_schema::<CategoryRenameInput>(),
        "workbench_category_reorder_v1" => dto_schema::<CategoryReorderInput>(),
        "workbench_category_merge_v1" => dto_schema::<CategoryMergeInput>(),
        "workbench_category_retire_v1" => dto_schema::<CategoryRetireInput>(),
        "workbench_capture_draft_create_v1"
        | "workbench_capture_draft_update_v1"
        | "workbench_capture_draft_discard_v1" => dto_schema::<CaptureDraftWriteInput>(),
        "workbench_capture_commit_v1" => dto_schema::<CaptureCommitInput>(),
        "workbench_idea_create_v1" | "workbench_idea_update_v1" => dto_schema::<IdeaWriteInput>(),
        "workbench_idea_image_upload_v1" => dto_schema::<IdeaImageUploadInput>(),
        "workbench_idea_create_with_image_v1" => dto_schema::<IdeaCreateWithImageInput>(),
        "workbench_idea_image_set_v1" => dto_schema::<IdeaImageSetInput>(),
        "workbench_idea_status_set_v1"
        | "workbench_idea_archive_v1"
        | "workbench_idea_restore_v1" => dto_schema::<IdeaStatusInput>(),
        "workbench_idea_trash_v1" | "workbench_idea_trash_restore_v1" => {
            dto_schema::<IdeaTrashInput>()
        }
        "workbench_idea_convert_task_v1"
        | "workbench_idea_convert_project_v1"
        | "workbench_idea_convert_knowledge_v1" => dto_schema::<IdeaConvertInput>(),
        "workbench_capture_shortcut_update_v1" => dto_schema::<ShortcutUpdateInput>(),
        _ => json!({}),
    }
}

fn input_schema(name: &str) -> Value {
    match name {
        "workbench_export_get_v1" => dto_schema::<ExportGetInput>(),
        "workbench_export_file_read_v1" => dto_schema::<ExportFileReadInput>(),
        "workbench_backup_list_v1" => dto_schema::<BackupListInput>(),
        "workbench_backup_get_v1" => dto_schema::<BackupIdInput>(),
        "workbench_backup_operation_get_v1" => dto_schema::<ProtectionOperationInput>(),
        "workbench_backup_restore_preview_v1" => dto_schema::<RestorePreviewInput>(),
        "workbench_task_home_query_v1" => {
            json!({"type":"object","additionalProperties":false,"required":["groupBy","sortBy"],"properties":{"groupBy":{"enum":["project","area","task_type"]},"sortBy":{"enum":["priority","due"]}}})
        }
        "workbench_task_home_query_v2" => {
            json!({"type":"object","additionalProperties":false,"required":["groupBy","sortBy"],"properties":{"groupBy":{"enum":["project","area","task_type"]},"sortBy":{"enum":["priority","time_plan"]}}})
        }
        "workbench_classification_management_get_v1" => {
            json!({"type":"object","additionalProperties":false})
        }
        "workbench_task_detail_get_v1" => id_schema("taskId"),
        "workbench_task_write_snapshot_get_v2" => id_schema("taskId"),
        "workbench_task_field_operation_reconcile_v2" => dto_schema::<TaskFieldReconcileInputV2>(),
        "workbench_task_restore_operation_reconcile_v2" => {
            dto_schema::<TaskRestoreReconcileInputV2>()
        }
        "workbench_reference_create_operation_reconcile_v1" => {
            dto_schema::<ReferenceCreateReconcileInputV1>()
        }
        "workbench_knowledge_get_v1" => id_schema("cardId"),
        "workbench_operation_get_v1" => id_schema("operationId"),
        "workbench_knowledge_list_v1" => {
            json!({"type":"object","additionalProperties":false,"required":["archived"],"properties":{"archived":{"type":"boolean"}}})
        }
        "workbench_knowledge_search_v1" => {
            json!({"type":"object","additionalProperties":false,"required":["query","archived"],"properties":{"query":{"type":"string"},"archived":{"type":"boolean"}}})
        }
        "workbench_control_audit_query_v1" => {
            json!({"type":"object","additionalProperties":false,"properties":{"limit":{"type":"integer","minimum":1,"maximum":50}}})
        }
        "workbench_control_events_poll_v1" | "workbench_control_events_poll_v2" => {
            json!({"type":"object","additionalProperties":false,"required":["cursor"],"properties":{"cursor":{"type":"string","minLength":1},"limit":{"type":"integer","minimum":1,"maximum":100}}})
        }
        "workbench_task_lifecycle_list_v2" => dto_schema::<LifecycleListInput>(),
        "workbench_capture_pending_get_v1" => dto_schema::<CapturePendingInput>(),
        "workbench_control_compatibility_check_v2" => dto_schema::<CompatibilityCheckInput>(),
        "workbench_ideas_list_v1" | "workbench_ideas_search_v1" => dto_schema::<IdeaListInput>(),
        "workbench_idea_get_v1" | "workbench_idea_image_read_v1" => dto_schema::<IdeaIdInput>(),
        "workbench_idea_trash_list_v1" => dto_schema::<TrashedIdeaListInput>(),
        "workbench_trash_list_v1" => dto_schema::<TrashListInput>(),
        "workbench_trash_project_preview_v1" => dto_schema::<ProjectTrashPreviewInput>(),
        _ => json!({"type":"object","additionalProperties":false}),
    }
}

fn read_result_schema(name: &str) -> Value {
    let result = match name {
        "workbench_bootstrap_v1" | "workbench_bootstrap_v2" => {
            json!({"type":"object","additionalProperties":true,"required":["storeGeneration","references","home","snapshotBoundary","eventCursor"],"properties":{"storeGeneration":{"type":"string"},"snapshotBoundary":{"type":"object","additionalProperties":false,"required":["credentialId","policyVersion","storeGeneration","scopeSnapshot","sequence"],"properties":{"credentialId":{"type":"string"},"policyVersion":{"type":"integer"},"storeGeneration":{"type":"string"},"scopeSnapshot":{"type":"array","items":{"type":"string"}},"sequence":{"type":"integer","minimum":0}}},"eventCursor":{"type":"string","minLength":1}}})
        }
        "workbench_operation_get_v1" => {
            json!({"type":["object","null"],"additionalProperties":false,"required":["operationId","capabilityId","status","storeGeneration","currentGeneration","targetType","targetId","beforeVersion","afterVersion","impactSummary","errorCode","replayDisposition"],"properties":{"operationId":{"type":"string"},"capabilityId":{"type":"string"},"status":{"enum":["prepared","committed","explicit_failed","result_unknown"]},"storeGeneration":{"type":"string"},"currentGeneration":{"type":"string"},"targetType":{"type":["string","null"]},"targetId":{"type":["string","null"]},"beforeVersion":{"type":["integer","null"]},"afterVersion":{"type":["integer","null"]},"impactSummary":{"type":"object"},"errorCode":{"type":["string","null"]},"replayDisposition":{"type":"string"}}})
        }
        "workbench_control_audit_query_v1" => {
            json!({"type":"array","items":{"type":"object","additionalProperties":false,"required":["auditId","createdAtMs","credentialId","actorId","scopeSnapshot","capabilityId","targetId","operationId","beforeVersion","afterVersion","impactSummary","outcome","errorCode"]}})
        }
        "workbench_control_events_poll_v1" | "workbench_control_events_poll_v2" => {
            json!({"type":"object","additionalProperties":true,"required":["status","resyncRequired","events"],"properties":{"status":{"enum":["ok","resync_required"]},"resyncRequired":{"type":"boolean"},"events":{"type":"array"},"nextCursor":{"type":"string"},"reason":{"type":"string"}}})
        }
        "workbench_classification_management_get_v1" => {
            json!({"type":"object","additionalProperties":true,"required":["storeGeneration","projectCollectionVersion","areaCollectionVersion","taskTypeCollectionVersion","projects","areas","taskTypes","readBoundary"]})
        }
        "workbench_task_write_snapshot_get_v2" => {
            json!({"type":"object","additionalProperties":false,"required":["task","version"],"properties":{"task":{"type":"object"},"version":{"type":"integer","minimum":1}}})
        }
        "workbench_task_field_operation_reconcile_v2"
        | "workbench_task_restore_operation_reconcile_v2" => {
            json!({"type":"object","additionalProperties":false,"required":["operationId","status","commitSeq","snapshot"],"properties":{"operationId":{"type":"string"},"status":{"enum":["committed","not_found","operation_conflict"]},"commitSeq":{"type":["integer","null"]},"snapshot":{"type":["object","null"]}}})
        }
        "workbench_capture_pending_get_v1" => {
            json!({"type":["object","null"],"additionalProperties":false,"required":["storeGeneration","captureId","operationId","captureType","text","payloadHash","currentDraftVersion"]})
        }
        "workbench_reference_create_operation_reconcile_v1" => {
            json!({"type":"object","additionalProperties":false,"required":["operationId","status","commitSeq","snapshot"],"properties":{"operationId":{"type":"string"},"status":{"enum":["committed","not_found","operation_conflict"]},"commitSeq":{"type":["integer","null"]},"snapshot":{"type":["object","null"]}}})
        }
        _ => json!({}),
    };
    let protocol = if name.ends_with("_v2")
        || name.starts_with("workbench_export_")
        || name.starts_with("workbench_backup_")
    {
        "workbench.v2"
    } else {
        "workbench.v1"
    };
    json!({"type":"object","required":["protocolVersion","result"],"additionalProperties":false,"properties":{"protocolVersion":{"const":protocol},"result":result}})
}
fn id_schema(field: &str) -> Value {
    json!({"type":"object","additionalProperties":false,"required":[field],"properties":{(field):{"type":"string","minLength":1}}})
}

/// 握手时按 AI 助手名字找钥匙或发起连接请求；每次调用工具前确认已经被允许。
#[tool_handler(router = Self::tool_router())]
impl ServerHandler for McpServer {
    async fn initialize(
        &self,
        request: InitializeRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<InitializeResult, ErrorData> {
        self.session
            .on_initialize(&request.client_info.name, &request.client_info.version);
        context.peer.set_peer_info(request);
        // 协议版本由 rmcp 在发回响应前统一协商。
        Ok(self.get_info())
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let credential = match self.session.ensure() {
            Ok(credential) => credential,
            Err(message) => return Err::<String, String>(message).into_call_tool_result(),
        };
        CALL_CREDENTIAL
            .scope(
                credential,
                Self::tool_router().call(ToolCallContext::new(self, request, context)),
            )
            .await
    }
}

pub async fn serve_stdio(server: McpServer) -> Result<(), String> {
    serve_with_transport(server, rmcp::transport::stdio()).await
}

async fn serve_with_transport<T, E, A>(server: McpServer, transport: T) -> Result<(), String>
where
    T: IntoTransport<RoleServer, E, A>,
    E: std::error::Error + Send + Sync + 'static,
{
    let business = Arc::clone(&server.business);
    let session = Arc::clone(&server.session);
    let running = match server.serve(transport).await {
        Ok(running) => running,
        Err(_) => {
            return match business.shutdown() {
                Ok(()) => Err("mcp_start_failed".to_owned()),
                Err(shutdown) => Err(format!(
                    "mcp_start_failed;mcp_shutdown_failed:{}",
                    shutdown.code.as_str()
                )),
            };
        }
    };
    let outcome = running
        .waiting()
        .await
        .map_err(|_| "mcp_transport_failed".to_owned());
    session.on_exit();
    let shutdown = business
        .shutdown()
        .map_err(|error| error.code.as_str().to_owned());
    match (outcome, shutdown) {
        (Ok(_), Ok(())) => Ok(()),
        (Err(transport), Ok(())) => Err(transport),
        (Ok(_), Err(shutdown)) => Err(format!("mcp_shutdown_failed:{shutdown}")),
        (Err(transport), Err(shutdown)) => {
            Err(format!("{transport};mcp_shutdown_failed:{shutdown}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn g1_real_rmcp_server_start_failure_runs_explicit_runtime_shutdown() {
        let root = tempfile::tempdir().unwrap();
        let control = ControlStore::open_test_root(root.path()).unwrap();
        let issued = control
            .issue_credential("rmcp-start-failure", &[Scope::Read], 1)
            .unwrap();
        let mut token = issued.token;
        let credential = control.authenticate_token(&mut token).unwrap();
        let opens = Arc::new(AtomicUsize::new(0));
        let observed = Arc::clone(&opens);
        let opener_root = root.path().to_path_buf();
        let runtime = BusinessRuntime::start_lazy(root.path().to_path_buf(), "mcp", move || {
            observed.fetch_add(1, Ordering::SeqCst);
            crate::data::store::StoreBootstrap::open_d2_at_root(&opener_root)
        })
        .unwrap();
        let server = McpServer::from_runtime(control, credential, Arc::clone(&runtime));

        let error = serve_with_transport(server, (tokio::io::empty(), tokio::io::sink()))
            .await
            .unwrap_err();
        assert_eq!(error, "mcp_start_failed");
        assert_eq!(opens.load(Ordering::SeqCst), 0);
        assert_eq!(
            runtime.test_resource_state(),
            (false, false, false, false, 0, true)
        );
        let row: (String, i64) =
            rusqlite::Connection::open(root.path().join("protection/protection.sqlite3"))
                .unwrap()
                .query_row(
                    "SELECT state,COUNT(*) FROM business_participants WHERE process_kind='mcp'",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .unwrap();
        assert_eq!(row, ("closed".into(), 1));

        let failed_root = tempfile::tempdir().unwrap();
        let failed_control = ControlStore::open_test_root(failed_root.path()).unwrap();
        let failed_issued = failed_control
            .issue_credential("rmcp-start-plus-shutdown-failure", &[Scope::Read], 1)
            .unwrap();
        let mut failed_token = failed_issued.token;
        let failed_credential = failed_control
            .authenticate_token(&mut failed_token)
            .unwrap();
        let failed_opener_root = failed_root.path().to_path_buf();
        let failed_runtime =
            BusinessRuntime::start_lazy(failed_root.path().to_path_buf(), "mcp", move || {
                crate::data::store::StoreBootstrap::open_d2_at_root(&failed_opener_root)
            })
            .unwrap();
        failed_runtime.test_fail_unlock_once();
        let failed_server = McpServer::from_runtime(
            failed_control,
            failed_credential,
            Arc::clone(&failed_runtime),
        );
        let combined = serve_with_transport(failed_server, (tokio::io::empty(), tokio::io::sink()))
            .await
            .unwrap_err();
        assert_eq!(
            combined,
            "mcp_start_failed;mcp_shutdown_failed:storage_unavailable"
        );
        assert!(failed_runtime.test_resource_state().1);
        failed_runtime.shutdown().unwrap();
        assert_eq!(
            failed_runtime.test_resource_state(),
            (false, false, false, false, 0, true)
        );
    }

    #[test]
    fn g2_maintenance_status_keeps_business_closed_but_records_control_admission_and_final_audit() {
        let root = tempfile::tempdir().unwrap();
        let control = ControlStore::open_test_root(root.path()).unwrap();
        let issued = control
            .issue_credential("g2-status", &[Scope::Read], 1)
            .unwrap();
        let mut token = issued.token;
        let credential = control.authenticate_token(&mut token).unwrap();
        let opens = Arc::new(AtomicUsize::new(0));
        let observed = Arc::clone(&opens);
        let opener_root = root.path().to_path_buf();
        let runtime = BusinessRuntime::start(root.path().to_path_buf(), "mcp", move || {
            observed.fetch_add(1, Ordering::SeqCst);
            crate::data::store::StoreBootstrap::open_d2_at_root(&opener_root)
        })
        .unwrap();
        let server = McpServer::from_runtime(control.clone(), credential, Arc::clone(&runtime));
        let first = server.status().unwrap();
        let generation = serde_json::from_str::<serde_json::Value>(&first).unwrap()["result"]
            ["storeGeneration"]
            .as_str()
            .unwrap()
            .to_owned();
        let audit_before = control.snapshot().unwrap().recent_audit.len();
        let operation_id = uuid::Uuid::new_v4().to_string();
        let mut connection =
            rusqlite::Connection::open(root.path().join("protection/protection.sqlite3")).unwrap();
        let tx = connection.transaction().unwrap();
        tx.execute(
            "INSERT INTO maintenance_sessions(operation_id,state,leader_epoch,leader_id,leader_process_id,leader_process_start_nonce,leader_lease_token,leader_boot_id,leader_lease_until_continuous_ns,handoff_ack_at,requested_at,updated_at) VALUES(?1,'requested',1,'g2-status',?2,'start','token','boot',1,NULL,'2026-09-06T00:00:00.000000Z','2026-09-06T00:00:00.000000Z')",
            rusqlite::params![operation_id, std::process::id() as i64],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO maintenance_participant_acks(operation_id,instance_id,process_id,process_start_nonce,state,inflight_count,close_ack_at) SELECT ?1,instance_id,process_id,process_start_nonce,'draining',0,NULL FROM business_participants WHERE state='active'",
            [&operation_id],
        )
        .unwrap();
        tx.commit().unwrap();

        let frozen = server.status().unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&frozen).unwrap()["result"]
                ["storeGeneration"],
            generation
        );
        assert_eq!(opens.load(Ordering::SeqCst), 1);
        assert_eq!(
            control.snapshot().unwrap().recent_audit.len(),
            audit_before + 2,
            "control admission and final audit are the only two allowed writes"
        );
        connection
            .execute(
                "UPDATE maintenance_sessions SET state='rolled_back' WHERE operation_id=?1",
                [&operation_id],
            )
            .unwrap();
        runtime.shutdown().unwrap();
    }

    #[test]
    fn g2_authenticated_mcp_status_observes_real_reopening_barrier_without_old_cache() {
        let root = tempfile::tempdir().unwrap();
        let control = ControlStore::open_test_root(root.path()).unwrap();
        let issued = control
            .issue_credential("g2-reopening", &[Scope::Read], 1)
            .unwrap();
        let mut token = issued.token;
        let credential = control.authenticate_token(&mut token).unwrap();
        let opens = Arc::new(AtomicUsize::new(0));
        let observed = Arc::clone(&opens);
        let opener_root = root.path().to_path_buf();
        let runtime = BusinessRuntime::start(root.path().to_path_buf(), "mcp", move || {
            observed.fetch_add(1, Ordering::SeqCst);
            crate::data::store::StoreBootstrap::open_d2_at_root(&opener_root)
        })
        .unwrap();
        let server = Arc::new(McpServer::from_runtime(
            control.clone(),
            credential,
            Arc::clone(&runtime),
        ));
        let initial = server.status().unwrap();
        let generation = serde_json::from_str::<serde_json::Value>(&initial).unwrap()["result"]
            ["storeGeneration"]
            .as_str()
            .unwrap()
            .to_owned();
        let operation_id = uuid::Uuid::new_v4().to_string();
        let mut connection =
            rusqlite::Connection::open(root.path().join("protection/protection.sqlite3")).unwrap();
        let tx = connection.transaction().unwrap();
        tx.execute(
            "INSERT INTO maintenance_sessions(operation_id,state,leader_epoch,leader_id,leader_process_id,leader_process_start_nonce,leader_lease_token,leader_boot_id,leader_lease_until_continuous_ns,handoff_ack_at,requested_at,updated_at) VALUES(?1,'requested',1,'g2-reopen',?2,'start','token','boot',1,NULL,'2026-09-06T00:00:00.000000Z','2026-09-06T00:00:00.000000Z')",
            rusqlite::params![operation_id, std::process::id() as i64],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO maintenance_participant_acks(operation_id,instance_id,process_id,process_start_nonce,state,inflight_count,close_ack_at) SELECT ?1,instance_id,process_id,process_start_nonce,'draining',0,NULL FROM business_participants WHERE state='active'",
            [&operation_id],
        )
        .unwrap();
        tx.commit().unwrap();
        runtime.test_wait_for_phase("Drained");
        connection
            .execute(
                "UPDATE maintenance_sessions SET state='rolled_back' WHERE operation_id=?1",
                [&operation_id],
            )
            .unwrap();
        let barrier = runtime.test_install_reopen_barrier();
        let reopening_server = Arc::clone(&server);
        let verified = std::thread::spawn(move || reopening_server.status());
        barrier.wait_until_entered();
        runtime.test_wait_for_phase("Reopening");
        let audits_before = control.snapshot().unwrap().recent_audit.len();
        let error = server.status().unwrap_err();
        assert_eq!(error, "restore_busy");
        assert_eq!(opens.load(Ordering::SeqCst), 1);
        assert_eq!(
            control.snapshot().unwrap().recent_audit.len(),
            audits_before + 2
        );
        barrier.resume();
        let reopened = verified.join().unwrap().unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&reopened).unwrap()["result"]
                ["storeGeneration"],
            generation
        );
        assert_eq!(opens.load(Ordering::SeqCst), 2);
        runtime.shutdown().unwrap();
    }

    #[test]
    fn catalog_contains_exact_read_and_write_capabilities() {
        let values = catalog(&["read".into(), "business".into()])
            .as_array()
            .unwrap()
            .clone();
        assert_eq!(values.len(), 99);
        assert_eq!(values.iter().filter(|v| v["write"] == true).count(), 61);
        assert_eq!(values.iter().filter(|v| v["write"] == false).count(), 38);
        let names: std::collections::HashSet<_> = values
            .iter()
            .map(|v| v["toolName"].as_str().unwrap())
            .collect();
        assert_eq!(names.len(), 99);
        assert_eq!(
            values
                .iter()
                .find(|value| value["capabilityId"] == "workbench.v2.backup.restore")
                .unwrap()["available"],
            false
        );
        for capability in [
            "workbench.v2.backup.restore.preview",
            "workbench.v2.backup.operation.get",
        ] {
            assert_eq!(
                values
                    .iter()
                    .find(|value| value["capabilityId"] == capability)
                    .unwrap()["available"],
                true
            );
        }
        for name in [
            "workbench_idea_image_read_v1",
            "workbench_idea_image_upload_v1",
            "workbench_idea_create_with_image_v1",
            "workbench_idea_image_set_v1",
        ] {
            assert!(names.contains(name));
        }
        let writes = values.iter().filter(|value| value["write"] == true);
        for value in writes {
            assert_eq!(value["operationRequirement"], "required");
            assert_ne!(value["inputSchema"], json!({}));
            assert_eq!(value["events"].as_array().unwrap().len(), 1);
        }
        let create = values
            .iter()
            .find(|value| value["toolName"] == "workbench_task_create_v2")
            .unwrap();
        let required = create["inputSchema"]["required"].as_array().unwrap();
        assert!(required.iter().any(|value| value == "context"));
        assert!(required.iter().any(|value| value == "taskId"));
        assert!(required.iter().any(|value| value == "title"));
        assert!(required.iter().any(|value| value == "timePlan"));
        assert_eq!(create["inputSchema"]["additionalProperties"], false);
        assert_eq!(create["protocolVersion"], "workbench.v2");
        assert_eq!(
            values
                .iter()
                .find(|value| value["toolName"] == "workbench_task_create_v1")
                .unwrap()["available"],
            false
        );
        assert_eq!(
            values
                .iter()
                .find(|v| v["toolName"] == "workbench_knowledge_draft_discard_v1")
                .unwrap()["available"],
            false
        );
        assert_eq!(
            values
                .iter()
                .find(|v| v["toolName"] == "workbench_control_audit_query_v1")
                .unwrap()["available"],
            false
        );
        let retire = values
            .iter()
            .find(|v| v["toolName"] == "workbench_project_retire_v1")
            .unwrap();
        assert_eq!(retire["requiredScopes"], json!(["business", "destructive"]));
        assert_eq!(retire["available"], false);
        assert_eq!(retire["reversible"], false);
        assert_eq!(
            values
                .iter()
                .find(|v| v["toolName"] == "workbench_category_create_v1")
                .unwrap()["available"],
            true
        );
        assert!(names.contains("workbench_capture_commit_v1"));
        assert!(names.contains("workbench_capture_pending_get_v1"));
        assert!(names.contains("workbench_idea_convert_task_v1"));
        assert!(names.contains("workbench_idea_convert_project_v1"));
        assert!(names.contains("workbench_idea_convert_knowledge_v1"));
        assert!(names.contains("workbench_idea_trash_list_v1"));
        assert!(names.contains("workbench_idea_trash_v1"));
        assert!(names.contains("workbench_idea_trash_restore_v1"));
        assert!(names.contains("workbench_export_create_v1"));
        assert!(names.contains("workbench_export_get_v1"));
        assert!(names.contains("workbench_export_file_read_v1"));
        let trash = values
            .iter()
            .find(|v| v["toolName"] == "workbench_idea_trash_v1")
            .unwrap();
        assert_eq!(trash["requiredScopes"], json!(["business"]));
        assert_eq!(trash["reversible"], true);
        assert_eq!(
            values
                .iter()
                .find(|v| v["toolName"] == "workbench_capture_draft_discard_v1")
                .unwrap()["requiredScopes"],
            json!(["business", "destructive"])
        );
    }

    #[test]
    fn catalog_diagnostics_counts_are_a_closed_partition_of_available_tools() {
        let diagnostics = catalog_diagnostics();
        assert!(diagnostics.available <= diagnostics.total);
        assert_eq!(diagnostics.read + diagnostics.write, diagnostics.available);
        assert!(diagnostics.total > 0);
        assert!(diagnostics.available > 0);
    }
}
