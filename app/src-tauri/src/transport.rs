use crate::control::{ControlSnapshot, ControlStore, IssuedCredential, Scope};
use crate::data::detail::{OperationResultV1, TaskDetailPayload, TaskDetailV1};
use crate::data::domain::{
    BusinessReceiptV1, CategoryKind, CommandCommit, D2Service, GroupBy, HomeTasksV1,
    LifecycleTasksV2, ManagementSnapshotV1, OperationContext, Priority, ReferenceCreateRecoveryV1,
    ReferenceDataV1, SortBy, TaskDraft, TaskFieldRecoveryV2, TaskLifecycleView, TaskStatus,
    TaskWriteSnapshotV1, TimePlan,
};
use crate::data::error::{ErrorCode, WorkbenchError};
use crate::data::export::{
    CreatePortableExportV1Request, CreatePortableExportV1Result, GetPortableExportV1Request,
    GetPortableExportV1Result, ReadPortableExportFileV1Request, ReadPortableExportFileV1Result,
    SavePortableExportCopyV1Request, SavePortableExportCopyV1Result,
};
use crate::data::idea_attachments::{
    ReadIdeaImageV1Result, ReadImageAssetV1Result, UploadIdeaImageV1Request, UploadedIdeaImageV1,
};
use crate::data::ideas::{
    CaptureCommitV1, CaptureDraftV1, CapturePendingV1, CaptureType, ConversionResultV1,
    ConversionTargetType, IdeaListV1, IdeaPayload, IdeaV1, ShortcutPolicyV1,
};
use crate::data::knowledge::{
    KnowledgeCardV1, KnowledgeListV1, KnowledgeOperationResultV1, KnowledgePayload,
};
use crate::data::protection::{
    CreateManualBackupV1Request, CreateManualBackupV1Result, DeleteBackupV1Request,
    DeleteBackupV1Result, GetBackupV1Request, GetBackupV1Result, GetProtectionOperationV1Request,
    ListBackupsV1Request, ListBackupsV1Result, PreviewRestoreBackupV1Request,
    PreviewRestoreBackupV1Result, ProtectionOperationV1, ProtectionOverviewV1,
    RestoreBackupV1Request, RestoreBackupV1Result, UpdateBackupPolicyV1Request,
    UpdateBackupPolicyV1Result, VerifyBackupV1Request,
};
use crate::data::runtime::{BusinessLease, BusinessRuntime};
use crate::data::trash::{
    ListTrashV1Request, ListTrashV1Response, MoveToTrashV1Request, PreviewProjectTrashV1Request,
    PreviewProjectTrashV1Response, RestoreFromTrashV1Request, TrashCommandResultV1,
    TrashWriteContextV1,
};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager, State};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_global_shortcut::GlobalShortcutExt;

pub struct AppState {
    runtime: Arc<BusinessRuntime>,
    capture_lease: Arc<Mutex<CaptureSlotLeaseCoordinator>>,
}
#[derive(Debug, Clone)]
struct CaptureLease {
    store_generation: String,
    slot: String,
    operation_id: String,
    lease_id: String,
    owner_window_label: String,
    lease_version: u64,
    expires_at: Instant,
}
#[derive(Default)]
struct CaptureSlotLeaseCoordinator {
    lease: Option<CaptureLease>,
}

pub struct ControlState {
    store: ControlStore,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentDiagnosticsV2 {
    pub server_protocol_version: &'static str,
    pub business_schema_version: i64,
    pub catalog: crate::mcp::CatalogDiagnostics,
    pub control: ControlSnapshot,
}
impl ControlState {
    pub fn new(store: ControlStore) -> Self {
        Self { store }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IssueCredentialArgs {
    pub label: String,
    pub scopes: Vec<Scope>,
    pub expires_in_hours: i64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CredentialIdArgs {
    pub credential_id: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ControlLockArgs {
    pub locked: bool,
}

#[tauri::command]
pub fn agent_control_snapshot(state: State<'_, ControlState>) -> CommandResult<AgentDiagnosticsV2> {
    let catalog = crate::mcp::catalog_diagnostics();
    let mut control = state.store.snapshot().map_err(|error| CommandError {
        code: error.code.to_owned(),
        detail: error.detail.to_owned(),
    })?;
    if let Some(check) = control.client_check.as_mut() {
        if check.status == "current" && check.checked_at_ms < catalog.published_at_ms {
            check.status = "stale".to_owned();
        }
    }
    Ok(AgentDiagnosticsV2 {
        server_protocol_version: crate::mcp::SERVER_PROTOCOL_VERSION,
        business_schema_version: crate::data::store::SCHEMA_VERSION,
        catalog,
        control,
    })
}

#[tauri::command]
pub fn create_agent_credential(
    args: IssueCredentialArgs,
    state: State<'_, ControlState>,
) -> CommandResult<IssuedCredential> {
    state
        .store
        .issue_credential(&args.label, &args.scopes, args.expires_in_hours)
        .map_err(|error| CommandError {
            code: error.code.to_owned(),
            detail: error.detail.to_owned(),
        })
}

#[tauri::command]
pub fn revoke_agent_credential(
    args: CredentialIdArgs,
    state: State<'_, ControlState>,
    app: AppHandle,
) -> CommandResult<()> {
    state
        .store
        .revoke(&args.credential_id)
        .map_err(|error| CommandError {
            code: error.code.to_owned(),
            detail: error.detail.to_owned(),
        })?;
    // 断开后删掉这个凭证的钥匙，那个 AI 助手下次连上来会重新请求允许。
    if let Ok(dirs) = pairing_dirs(&app) {
        crate::pairing::remove_keys_for_credential(&dirs, &args.credential_id);
    }
    Ok(())
}

fn pairing_dirs(app: &AppHandle) -> CommandResult<crate::pairing::PairingDirs> {
    let root = app.path().app_data_dir().map_err(|_| CommandError {
        code: "control_unavailable".to_owned(),
        detail: "app data directory is unavailable".to_owned(),
    })?;
    Ok(crate::pairing::PairingDirs::at_root(&root))
}

fn pairing_error(code: &'static str) -> CommandError {
    CommandError {
        code: code.to_owned(),
        detail: "agent pairing failed".to_owned(),
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PairingRejectArgs {
    pub request_id: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PairingDecisionArgs {
    pub request_id: String,
    pub access: crate::pairing::PairingAccess,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentConnectionInfo {
    pub server_name: &'static str,
    pub command: String,
    pub args: Vec<&'static str>,
}

/// 等工作台点「允许」的 AI 助手。
#[tauri::command]
pub fn list_agent_pairing_requests(
    app: AppHandle,
) -> CommandResult<Vec<crate::pairing::PairingRequest>> {
    Ok(crate::pairing::list_requests(&pairing_dirs(&app)?))
}

#[tauri::command]
pub fn approve_agent_pairing(
    args: PairingDecisionArgs,
    state: State<'_, ControlState>,
    app: AppHandle,
) -> CommandResult<()> {
    crate::pairing::approve(
        &state.store,
        &pairing_dirs(&app)?,
        &args.request_id,
        args.access,
    )
    .map_err(pairing_error)
}

#[tauri::command]
pub fn reject_agent_pairing(args: PairingRejectArgs, app: AppHandle) -> CommandResult<()> {
    crate::pairing::reject(&pairing_dirs(&app)?, &args.request_id).map_err(pairing_error)
}

/// 给 AI 助手的那句话里要写的命令：本应用自己的可执行文件。
#[tauri::command]
pub fn agent_connection_info() -> CommandResult<AgentConnectionInfo> {
    let command = std::env::current_exe()
        .ok()
        .and_then(|path| path.to_str().map(str::to_owned))
        .ok_or_else(|| pairing_error("executable_path_unavailable"))?;
    Ok(AgentConnectionInfo {
        server_name: crate::pairing::SERVER_NAME,
        command,
        args: vec!["--mcp-stdio"],
    })
}

#[tauri::command]
pub fn set_agent_control_lock(
    args: ControlLockArgs,
    state: State<'_, ControlState>,
) -> CommandResult<()> {
    state
        .store
        .set_locked(args.locked)
        .map_err(|error| CommandError {
            code: error.code.to_owned(),
            detail: error.detail.to_owned(),
        })
}

impl AppState {
    pub fn new(service: D2Service) -> Self {
        let root = service.automatic_backup_root();
        drop(service);
        let opener_root = root.clone();
        let runtime = BusinessRuntime::start(root, "gui", move || {
            crate::data::store::StoreBootstrap::open_d2_at_root(&opener_root)
        })
        .expect("test AppState business runtime must start");
        Self::from_runtime(runtime)
    }

    pub(crate) fn from_runtime(runtime: Arc<BusinessRuntime>) -> Self {
        let capture_lease = Arc::new(Mutex::new(CaptureSlotLeaseCoordinator::default()));
        let capture_for_drain = Arc::clone(&capture_lease);
        runtime.set_drain_hook(Arc::new(move || {
            if let Ok(mut coordinator) = capture_for_drain.lock() {
                coordinator.lease = None;
            }
        }));
        Self {
            runtime,
            capture_lease,
        }
    }

    fn service(&self) -> Result<BusinessLease<'_>, CommandError> {
        self.runtime.service().map_err(Into::into)
    }

    #[cfg(test)]
    pub(crate) fn shutdown(&self) -> Result<(), CommandError> {
        self.runtime.shutdown().map_err(Into::into)
    }

    pub(crate) fn shutdown_observed(
        &self,
        before_admission_stop: impl FnOnce(),
        after_admission_stop: impl FnOnce(),
    ) -> Result<(), CommandError> {
        self.runtime
            .shutdown_observed(before_admission_stop, after_admission_stop)
            .map_err(Into::into)
    }

    fn bootstrap(&self, group_by: GroupBy, sort_by: SortBy) -> CommandResult<BootstrapV2> {
        let service = self.service()?;
        Ok(service.read_snapshot(|service| {
            Ok(BootstrapV2 {
                store_generation: service.store_generation()?,
                references: service.query_reference_data()?,
                home: service.query_home_tasks(group_by, sort_by)?,
            })
        })?)
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CaptureLeaseArgs {
    pub store_generation: String,
    pub slot: String,
    pub operation_id: String,
    pub lease_id: String,
    pub owner_window_label: String,
}
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CaptureLeaseResult {
    pub acquired: bool,
    pub lease_id: String,
    pub lease_version: u64,
    pub expires_in_ms: u64,
}
impl CaptureSlotLeaseCoordinator {
    fn acquire(&mut self, args: &CaptureLeaseArgs, now: Instant) -> CaptureLeaseResult {
        if let Some(current) = self.lease.as_ref().filter(|x| x.expires_at > now) {
            return CaptureLeaseResult {
                acquired: false,
                lease_id: current.lease_id.clone(),
                lease_version: current.lease_version,
                expires_in_ms: current
                    .expires_at
                    .saturating_duration_since(now)
                    .as_millis() as u64,
            };
        }
        let version = self.lease.as_ref().map_or(1, |x| x.lease_version + 1);
        self.lease = Some(CaptureLease {
            store_generation: args.store_generation.clone(),
            slot: args.slot.clone(),
            operation_id: args.operation_id.clone(),
            lease_id: args.lease_id.clone(),
            owner_window_label: args.owner_window_label.clone(),
            lease_version: version,
            expires_at: now + Duration::from_secs(30),
        });
        CaptureLeaseResult {
            acquired: true,
            lease_id: args.lease_id.clone(),
            lease_version: version,
            expires_in_ms: 30_000,
        }
    }
    fn renew(&mut self, args: &CaptureLeaseArgs, now: Instant) -> CaptureLeaseResult {
        let Some(current) = self.lease.as_mut() else {
            return CaptureLeaseResult {
                acquired: false,
                lease_id: args.lease_id.clone(),
                lease_version: 0,
                expires_in_ms: 0,
            };
        };
        let owns = current.expires_at > now
            && current.store_generation == args.store_generation
            && current.slot == args.slot
            && current.operation_id == args.operation_id
            && current.lease_id == args.lease_id
            && current.owner_window_label == args.owner_window_label;
        if !owns {
            return CaptureLeaseResult {
                acquired: false,
                lease_id: current.lease_id.clone(),
                lease_version: current.lease_version,
                expires_in_ms: current
                    .expires_at
                    .saturating_duration_since(now)
                    .as_millis() as u64,
            };
        }
        current.lease_version += 1;
        current.expires_at = now + Duration::from_secs(30);
        CaptureLeaseResult {
            acquired: true,
            lease_id: current.lease_id.clone(),
            lease_version: current.lease_version,
            expires_in_ms: 30_000,
        }
    }
    fn release(&mut self, args: &CaptureLeaseArgs, now: Instant) -> bool {
        let owns = self.lease.as_ref().is_some_and(|current| {
            current.expires_at > now
                && current.store_generation == args.store_generation
                && current.slot == args.slot
                && current.operation_id == args.operation_id
                && current.lease_id == args.lease_id
                && current.owner_window_label == args.owner_window_label
        });
        if owns {
            self.lease = None
        }
        owns
    }
}
#[tauri::command]
pub fn acquire_capture_slot(
    args: CaptureLeaseArgs,
    state: State<'_, AppState>,
) -> CommandResult<CaptureLeaseResult> {
    let _admission = state.runtime.service()?;
    let mut lease = state.capture_lease.lock().map_err(|_| CommandError {
        code: "worker_unavailable".into(),
        detail: "capture lease coordinator unavailable".into(),
    })?;
    Ok(lease.acquire(&args, Instant::now()))
}
#[tauri::command]
pub fn renew_capture_slot(
    args: CaptureLeaseArgs,
    state: State<'_, AppState>,
) -> CommandResult<CaptureLeaseResult> {
    let _admission = state.runtime.service()?;
    let mut lease = state.capture_lease.lock().map_err(|_| CommandError {
        code: "worker_unavailable".into(),
        detail: "capture lease coordinator unavailable".into(),
    })?;
    Ok(lease.renew(&args, Instant::now()))
}
#[tauri::command]
pub fn release_capture_slot(
    args: CaptureLeaseArgs,
    state: State<'_, AppState>,
) -> CommandResult<bool> {
    let mut lease = state.capture_lease.lock().map_err(|_| CommandError {
        code: "worker_unavailable".into(),
        detail: "capture lease coordinator unavailable".into(),
    })?;
    Ok(lease.release(&args, Instant::now()))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CommandError {
    pub code: String,
    pub detail: String,
}

impl From<WorkbenchError> for CommandError {
    fn from(value: WorkbenchError) -> Self {
        Self {
            code: value.code.as_str().to_owned(),
            detail: value.detail,
        }
    }
}

type CommandResult<T> = Result<T, CommandError>;

#[tauri::command]
pub fn list_trash_v1(
    request: ListTrashV1Request,
    state: State<'_, AppState>,
) -> CommandResult<ListTrashV1Response> {
    Ok(state.service()?.list_trash_v1(&request)?)
}

#[tauri::command]
pub fn preview_project_trash_v1(
    request: PreviewProjectTrashV1Request,
    state: State<'_, AppState>,
) -> CommandResult<PreviewProjectTrashV1Response> {
    Ok(state.service()?.preview_project_trash_v1(&request)?)
}

#[tauri::command]
pub fn move_to_trash_v1(
    context: TrashWriteContextV1,
    request: MoveToTrashV1Request,
    state: State<'_, AppState>,
) -> CommandResult<TrashCommandResultV1> {
    Ok(state.service()?.move_to_trash_v1(&context, &request)?)
}

#[tauri::command]
pub fn restore_from_trash_v1(
    context: TrashWriteContextV1,
    request: RestoreFromTrashV1Request,
    state: State<'_, AppState>,
) -> CommandResult<TrashCommandResultV1> {
    Ok(state.service()?.restore_from_trash_v1(&context, &request)?)
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CaptureDraftArgs {
    pub context: ContextArgs,
    pub capture_id: String,
    pub expected_version: Option<i64>,
    pub capture_type: Option<CaptureType>,
    pub text: String,
}
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CaptureDiscardArgs {
    pub context: ContextArgs,
    pub capture_id: String,
    pub version: i64,
}
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BusinessOperationArgs {
    pub operation_id: String,
}
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CapturePendingArgs {
    pub store_generation: String,
    pub capture_id: String,
    pub operation_id: String,
}

#[tauri::command]
pub fn get_business_operation(
    args: BusinessOperationArgs,
    state: State<'_, AppState>,
) -> CommandResult<Option<BusinessReceiptV1>> {
    Ok(state.service()?.business_receipt(&args.operation_id)?)
}
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CaptureCommitArgs {
    pub context: ContextArgs,
    pub capture_id: String,
    pub version: i64,
    pub capture_type: CaptureType,
    pub text: String,
    pub target_id: String,
    pub next_capture_id: String,
    #[serde(default)]
    pub image: Option<UploadedIdeaImageV1>,
    #[serde(default)]
    pub attachment_id: Option<String>,
}
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IdeaListArgs {
    pub status: Option<String>,
    pub query: Option<String>,
    pub include_archived: bool,
}
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TrashedIdeaListArgs {
    pub query: Option<String>,
}
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IdeaIdArgs {
    pub idea_id: String,
}
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IdeaMutationArgs {
    pub context: ContextArgs,
    pub idea_id: String,
    pub version: Option<i64>,
    pub payload: IdeaPayload,
}
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IdeaImageMutationArgs {
    pub context: ContextArgs,
    pub idea_id: String,
    pub version: i64,
    pub attachment_id: Option<String>,
    pub image: Option<UploadedIdeaImageV1>,
}
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IdeaCreateWithImageArgs {
    pub context: ContextArgs,
    pub idea_id: String,
    pub attachment_id: String,
    pub payload: IdeaPayload,
    pub image: UploadedIdeaImageV1,
}
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IdeaStatusArgs {
    pub context: ContextArgs,
    pub idea_id: String,
    pub version: i64,
    pub status: String,
}
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IdeaTrashArgs {
    pub context: ContextArgs,
    pub idea_id: String,
    pub version: i64,
}
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IdeaConversionArgs {
    pub context: ContextArgs,
    pub idea_id: String,
    pub idea_version: i64,
    pub conversion_id: String,
    pub target_type: ConversionTargetType,
    pub target_id: String,
    pub title: String,
    pub body: String,
    pub tags: Vec<String>,
}
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ShortcutPolicyArgs {
    pub context: ContextArgs,
    pub version: i64,
    pub enabled: bool,
    pub accelerator: Option<String>,
}

#[tauri::command]
pub fn get_capture_draft(state: State<'_, AppState>) -> CommandResult<Option<CaptureDraftV1>> {
    Ok(state.service()?.get_capture_draft()?)
}
#[tauri::command]
pub fn get_capture_pending_v1(
    args: CapturePendingArgs,
    state: State<'_, AppState>,
) -> CommandResult<Option<CapturePendingV1>> {
    Ok(state.service()?.get_capture_pending(
        &args.store_generation,
        &args.capture_id,
        &args.operation_id,
    )?)
}
#[tauri::command]
pub fn save_capture_draft(
    args: CaptureDraftArgs,
    state: State<'_, AppState>,
) -> CommandResult<CommandCommit> {
    Ok(state.service()?.save_capture_draft(
        &(&args.context).into(),
        &args.capture_id,
        args.expected_version,
        args.capture_type,
        &args.text,
    )?)
}
#[tauri::command]
pub fn discard_capture_draft(
    args: CaptureDiscardArgs,
    state: State<'_, AppState>,
) -> CommandResult<CommandCommit> {
    Ok(state.service()?.discard_capture_draft(
        &(&args.context).into(),
        &args.capture_id,
        args.version,
    )?)
}
#[tauri::command]
pub fn commit_capture(
    args: CaptureCommitArgs,
    state: State<'_, AppState>,
) -> CommandResult<CaptureCommitV1> {
    Ok(state.service()?.commit_capture_with_image_reliable(
        &(&args.context).into(),
        &args.capture_id,
        args.version,
        args.capture_type,
        &args.text,
        &args.target_id,
        &args.next_capture_id,
        args.image.as_ref(),
        args.attachment_id.as_deref(),
    )?)
}
#[tauri::command]
pub fn upload_idea_image_v1(
    request: UploadIdeaImageV1Request,
    state: State<'_, AppState>,
) -> CommandResult<UploadedIdeaImageV1> {
    Ok(state.service()?.upload_idea_image_v1(&request)?)
}
#[tauri::command]
pub fn read_idea_image_v1(
    args: IdeaIdArgs,
    state: State<'_, AppState>,
) -> CommandResult<ReadIdeaImageV1Result> {
    Ok(state.service()?.read_idea_image_v1(&args.idea_id)?)
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImageAssetArgs {
    pub object_key: String,
}
#[tauri::command]
pub fn read_image_asset_v1(
    args: ImageAssetArgs,
    state: State<'_, AppState>,
) -> CommandResult<ReadImageAssetV1Result> {
    Ok(state.service()?.read_image_asset_v1(&args.object_key)?)
}
#[tauri::command]
pub fn create_idea_with_image_v1(
    args: IdeaCreateWithImageArgs,
    state: State<'_, AppState>,
) -> CommandResult<CommandCommit> {
    Ok(state.service()?.create_idea_with_image_v1(
        &(&args.context).into(),
        &args.idea_id,
        &args.attachment_id,
        &args.payload,
        &args.image,
    )?)
}
#[tauri::command]
pub fn set_idea_image_v1(
    args: IdeaImageMutationArgs,
    state: State<'_, AppState>,
) -> CommandResult<CommandCommit> {
    Ok(state.service()?.set_idea_image_v1(
        &(&args.context).into(),
        &args.idea_id,
        args.version,
        args.attachment_id.as_deref(),
        args.image.as_ref(),
    )?)
}
#[tauri::command]
pub fn list_ideas(args: IdeaListArgs, state: State<'_, AppState>) -> CommandResult<IdeaListV1> {
    Ok(state.service()?.list_ideas(
        args.status.as_deref(),
        args.query.as_deref(),
        args.include_archived,
    )?)
}
#[tauri::command]
pub fn list_trashed_ideas(
    args: TrashedIdeaListArgs,
    state: State<'_, AppState>,
) -> CommandResult<IdeaListV1> {
    Ok(state.service()?.list_trashed_ideas(args.query.as_deref())?)
}
#[tauri::command]
pub fn get_idea(args: IdeaIdArgs, state: State<'_, AppState>) -> CommandResult<IdeaV1> {
    Ok(state.service()?.get_idea(&args.idea_id)?)
}
#[tauri::command]
pub fn create_idea(
    args: IdeaMutationArgs,
    state: State<'_, AppState>,
) -> CommandResult<CommandCommit> {
    Ok(state
        .service()?
        .create_idea(&(&args.context).into(), &args.idea_id, &args.payload)?)
}
#[tauri::command]
pub fn update_idea(
    args: IdeaMutationArgs,
    state: State<'_, AppState>,
) -> CommandResult<CommandCommit> {
    Ok(state.service()?.update_idea(
        &(&args.context).into(),
        &args.idea_id,
        args.version.ok_or_else(|| CommandError {
            code: "validation_failed".into(),
            detail: "version required".into(),
        })?,
        &args.payload,
    )?)
}
#[tauri::command]
pub fn set_idea_status(
    args: IdeaStatusArgs,
    state: State<'_, AppState>,
) -> CommandResult<CommandCommit> {
    Ok(state.service()?.set_idea_status(
        &(&args.context).into(),
        &args.idea_id,
        args.version,
        &args.status,
    )?)
}
#[tauri::command]
pub fn restore_idea(
    args: IdeaStatusArgs,
    state: State<'_, AppState>,
) -> CommandResult<CommandCommit> {
    Ok(state
        .service()?
        .restore_idea(&(&args.context).into(), &args.idea_id, args.version)?)
}
#[tauri::command]
pub fn move_idea_to_trash(
    args: IdeaTrashArgs,
    state: State<'_, AppState>,
) -> CommandResult<CommandCommit> {
    Ok(state
        .service()?
        .move_idea_to_trash(&(&args.context).into(), &args.idea_id, args.version)?)
}
#[tauri::command]
pub fn restore_idea_from_trash(
    args: IdeaTrashArgs,
    state: State<'_, AppState>,
) -> CommandResult<CommandCommit> {
    Ok(state.service()?.restore_idea_from_trash(
        &(&args.context).into(),
        &args.idea_id,
        args.version,
    )?)
}
#[tauri::command]
pub fn convert_idea(
    args: IdeaConversionArgs,
    state: State<'_, AppState>,
) -> CommandResult<ConversionResultV1> {
    Ok(state.service()?.convert_idea(
        &(&args.context).into(),
        &args.idea_id,
        args.idea_version,
        &args.conversion_id,
        args.target_type,
        &args.target_id,
        &args.title,
        &args.body,
        &args.tags,
    )?)
}
fn runtime_shortcut(value: &str) -> Result<tauri_plugin_global_shortcut::Shortcut, CommandError> {
    let runtime = value
        .split('+')
        .map(|x| {
            x.strip_prefix("Key")
                .or_else(|| x.strip_prefix("Digit"))
                .unwrap_or(x)
        })
        .collect::<Vec<_>>()
        .join("+");
    runtime.parse().map_err(|e| CommandError {
        code: "validation_failed".into(),
        detail: format!("unsupported runtime shortcut: {e}"),
    })
}
trait ShortcutRuntime {
    fn register_with_listener(&mut self, value: &str) -> Result<(), CommandError>;
    fn unregister(&mut self, value: &str) -> Result<(), CommandError>;
    fn is_registered(&self, value: &str) -> Result<bool, CommandError>;
}

struct TauriShortcutRuntime<'a> {
    app: &'a AppHandle,
}

fn show_capture_window_with<W>(
    locate: impl FnOnce() -> Option<W>,
    show: impl FnOnce(&W) -> Result<(), String>,
    focus: impl FnOnce(&W) -> Result<(), String>,
) -> CommandResult<()> {
    let window = locate().ok_or_else(|| CommandError {
        code: "capture_window_unavailable".into(),
        detail: "快速记录窗口尚未就绪".into(),
    })?;
    show(&window).map_err(|error| CommandError {
        code: "capture_window_unavailable".into(),
        detail: format!("无法显示快速记录窗口：{error}"),
    })?;
    focus(&window).map_err(|error| CommandError {
        code: "capture_window_unavailable".into(),
        detail: format!("无法聚焦快速记录窗口：{error}"),
    })?;
    Ok(())
}

fn show_capture_window(app: &AppHandle) -> CommandResult<()> {
    show_capture_window_with(
        || app.get_webview_window("capture"),
        |window| window.show().map_err(|error| error.to_string()),
        |window| window.set_focus().map_err(|error| error.to_string()),
    )
}

#[tauri::command]
pub fn open_capture_window(app: AppHandle) -> CommandResult<()> {
    show_capture_window(&app)
}

impl ShortcutRuntime for TauriShortcutRuntime<'_> {
    fn register_with_listener(&mut self, value: &str) -> Result<(), CommandError> {
        let runtime = runtime_shortcut(value)?;
        self.app
            .global_shortcut()
            .on_shortcut(runtime, |app, _, event| {
                if event.state == tauri_plugin_global_shortcut::ShortcutState::Pressed {
                    if let Err(error) = show_capture_window(app) {
                        eprintln!("capture shortcut failed: {}", error.code);
                    }
                }
            })
            .map_err(|e| CommandError {
                code: "shortcut_conflict".into(),
                detail: e.to_string(),
            })
    }

    fn unregister(&mut self, value: &str) -> Result<(), CommandError> {
        self.app
            .global_shortcut()
            .unregister(runtime_shortcut(value)?)
            .map_err(|e| CommandError {
                code: "shortcut_runtime_unavailable".into(),
                detail: e.to_string(),
            })
    }

    fn is_registered(&self, value: &str) -> Result<bool, CommandError> {
        Ok(self
            .app
            .global_shortcut()
            .is_registered(runtime_shortcut(value)?))
    }
}

fn ensure_shortcut_registered(
    runtime: &mut impl ShortcutRuntime,
    value: &str,
) -> Result<bool, CommandError> {
    if runtime.is_registered(value)? {
        return Ok(false);
    }
    runtime.register_with_listener(value)?;
    Ok(true)
}

fn restore_old_shortcut(runtime: &mut impl ShortcutRuntime, old: &ShortcutPolicyV1) {
    if old.enabled {
        if let Some(value) = old.accelerator.as_deref() {
            let _ = ensure_shortcut_registered(runtime, value);
        }
    }
}

fn shortcut_state_with_runtime(
    runtime: &impl ShortcutRuntime,
    service: &D2Service,
) -> CommandResult<ShortcutPolicyV1> {
    let mut policy = service.shortcut_policy()?;
    if policy.enabled {
        let value = policy.accelerator.as_deref().ok_or_else(|| CommandError {
            code: "invariant_violation".into(),
            detail: "enabled shortcut lacks accelerator".into(),
        })?;
        if runtime.is_registered(value)? {
            policy.runtime_state = "active".into()
        } else {
            policy.runtime_state = "registration_failed".into();
            policy.runtime_error = Some("当前 GUI 进程未持有已提交组合".into());
        }
    }
    Ok(policy)
}
#[tauri::command]
pub fn get_capture_shortcut_state(
    app: AppHandle,
    state: State<'_, AppState>,
) -> CommandResult<ShortcutPolicyV1> {
    let service = state.service()?;
    shortcut_state_with_runtime(&TauriShortcutRuntime { app: &app }, &service)
}

fn update_shortcut_with_runtime(
    runtime: &mut impl ShortcutRuntime,
    service: &mut D2Service,
    args: &ShortcutPolicyArgs,
) -> CommandResult<CommandCommit> {
    let old = service.shortcut_policy()?;
    let candidate = args
        .accelerator
        .as_deref()
        .map(crate::data::ideas::validate_accelerator)
        .transpose()?;
    if args.enabled {
        let new_value = candidate.as_deref().ok_or_else(|| CommandError {
            code: "validation_failed".into(),
            detail: "enabled shortcut requires an accelerator".into(),
        })?;
        let changed = !old.enabled || old.accelerator.as_deref() != Some(new_value);
        let registered_new = ensure_shortcut_registered(runtime, new_value)?;
        if old.enabled && old.accelerator.as_deref() != Some(new_value) {
            if let Some(old_value) = old.accelerator.as_deref() {
                if let Err(error) = runtime.unregister(old_value) {
                    if registered_new {
                        let _ = runtime.unregister(new_value);
                    }
                    restore_old_shortcut(runtime, &old);
                    return Err(error);
                }
            }
        }
        match service.update_shortcut_policy(
            &(&args.context).into(),
            args.version,
            true,
            Some(new_value),
        ) {
            Ok(commit) => Ok(commit),
            Err(error) => {
                if changed && registered_new {
                    let _ = runtime.unregister(new_value);
                }
                restore_old_shortcut(runtime, &old);
                Err(error.into())
            }
        }
    } else {
        if old.enabled {
            if let Some(old_value) = old.accelerator.as_deref() {
                if let Err(error) = runtime.unregister(old_value) {
                    restore_old_shortcut(runtime, &old);
                    return Err(error);
                }
            }
        }
        match service.update_shortcut_policy(
            &(&args.context).into(),
            args.version,
            false,
            candidate.as_deref(),
        ) {
            Ok(commit) => Ok(commit),
            Err(error) => {
                restore_old_shortcut(runtime, &old);
                Err(error.into())
            }
        }
    }
}

#[tauri::command]
pub fn update_capture_shortcut(
    app: AppHandle,
    args: ShortcutPolicyArgs,
    state: State<'_, AppState>,
) -> CommandResult<CommandCommit> {
    let mut service = state.service()?;
    update_shortcut_with_runtime(&mut TauriShortcutRuntime { app: &app }, &mut service, &args)
}

fn restore_shortcut_with_runtime(
    runtime: &mut impl ShortcutRuntime,
    service: &D2Service,
) -> Result<(), CommandError> {
    let policy = service.shortcut_policy()?;
    if policy.enabled {
        ensure_shortcut_registered(
            runtime,
            policy.accelerator.as_deref().ok_or_else(|| CommandError {
                code: "invariant_violation".into(),
                detail: "enabled shortcut lacks accelerator".into(),
            })?,
        )?;
    }
    Ok(())
}

pub fn restore_shortcut_registration(
    app: &AppHandle,
    service: &D2Service,
) -> Result<(), CommandError> {
    restore_shortcut_with_runtime(&mut TauriShortcutRuntime { app }, service)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BootstrapV2 {
    pub store_generation: String,
    pub references: ReferenceDataV1,
    pub home: HomeTasksV1,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct QueryHomeArgs {
    pub group_by: GroupBy,
    pub sort_by: SortBy,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ContextArgs {
    pub operation_id: String,
    pub store_generation: String,
}

impl From<&ContextArgs> for OperationContext {
    fn from(value: &ContextArgs) -> Self {
        Self {
            operation_id: value.operation_id.clone(),
            store_generation: value.store_generation.clone(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TaskInput {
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

impl From<TaskInput> for TaskDraft {
    fn from(value: TaskInput) -> Self {
        Self {
            id: value.id,
            title: value.title,
            status: value.status,
            priority: value.priority,
            time_plan: value.time_plan,
            next_action: value.next_action,
            project_id: value.project_id,
            area_id: value.area_id,
            task_type_id: value.task_type_id,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TaskMutationArgs {
    pub context: ContextArgs,
    pub task: TaskInput,
    pub version: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReconcileTaskFieldArgs {
    pub store_generation: String,
    pub operation_id: String,
    pub task: TaskInput,
    pub base_task_version: i64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReconcileTaskRestoreArgs {
    pub store_generation: String,
    pub operation_id: String,
    pub task_id: String,
    pub base_task_version: i64,
    #[serde(default)]
    pub restore_status: Option<TaskStatus>,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReferenceCreateKind {
    Project,
    Area,
    TaskType,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReconcileReferenceCreateArgs {
    pub store_generation: String,
    pub operation_id: String,
    pub kind: ReferenceCreateKind,
    pub id: String,
    pub name: String,
    pub position: i64,
    pub collection_version: i64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LifecycleArgs {
    pub context: ContextArgs,
    pub task_id: String,
    pub version: i64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RestoreTaskArgs {
    pub context: ContextArgs,
    pub task_id: String,
    pub version: i64,
    /// Absent means `todo`, the original restore semantics.
    #[serde(default)]
    pub restore_status: Option<TaskStatus>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LifecycleQueryArgs {
    pub view: TaskLifecycleView,
    pub query: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TaskDetailArgs {
    pub task_id: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DraftMutationArgs {
    pub context: ContextArgs,
    pub draft_id: String,
    pub task_id: String,
    pub expected_draft_version: Option<i64>,
    pub base_version: i64,
    pub payload: TaskDetailPayload,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DiscardDraftArgs {
    pub context: ContextArgs,
    pub draft_id: String,
    pub expected_draft_version: i64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RebaseDraftArgs {
    pub context: ContextArgs,
    pub draft_id: String,
    pub expected_draft_version: i64,
    pub new_base_version: i64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SaveDetailArgs {
    pub context: ContextArgs,
    pub draft_id: String,
    pub expected_draft_version: i64,
    pub task_id: String,
    pub base_version: i64,
    pub payload: TaskDetailPayload,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReconcileDetailArgs {
    pub operation_id: String,
    pub task_id: String,
    pub draft_id: String,
    pub base_version: i64,
    pub payload: TaskDetailPayload,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct KnowledgeListArgs {
    pub query: Option<String>,
    pub archived: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct KnowledgeCardArgs {
    pub card_id: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct KnowledgeDraftArgs {
    pub context: ContextArgs,
    pub draft_id: String,
    pub card_id: String,
    pub expected_draft_version: Option<i64>,
    pub base_version: i64,
    pub payload: KnowledgePayload,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct KnowledgeDraftLifecycleArgs {
    pub context: ContextArgs,
    pub draft_id: String,
    pub expected_draft_version: i64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct KnowledgeRebaseArgs {
    pub context: ContextArgs,
    pub draft_id: String,
    pub expected_draft_version: i64,
    pub new_base_version: i64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SaveKnowledgeArgs {
    pub context: ContextArgs,
    pub draft_id: String,
    pub expected_draft_version: i64,
    pub card_id: String,
    pub base_version: i64,
    pub payload: KnowledgePayload,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReconcileKnowledgeArgs {
    pub operation_id: String,
    pub card_id: String,
    pub draft_id: String,
    pub base_version: i64,
    pub payload: KnowledgePayload,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct KnowledgeLifecycleArgs {
    pub context: ContextArgs,
    pub card_id: String,
    pub version: i64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReferenceCreateArgs {
    pub context: ContextArgs,
    pub id: String,
    pub name: String,
    pub position: i64,
    pub collection_version: i64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReferenceRenameArgs {
    pub context: ContextArgs,
    pub id: String,
    pub name: String,
    pub version: i64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReferenceReorderArgs {
    pub context: ContextArgs,
    pub ids: Vec<String>,
    pub collection_version: i64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectLifecycleArgs {
    pub context: ContextArgs,
    pub id: String,
    pub version: i64,
    pub collection_version: i64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectRetireArgs {
    pub context: ContextArgs,
    pub source_id: String,
    pub target_id: Option<String>,
    pub source_version: i64,
    pub target_version: Option<i64>,
    pub collection_version: i64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CategoryCreateArgs {
    pub context: ContextArgs,
    pub kind: CategoryKind,
    pub id: String,
    pub name: String,
    pub position: i64,
    pub collection_version: i64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CategoryRenameArgs {
    pub context: ContextArgs,
    pub kind: CategoryKind,
    pub id: String,
    pub name: String,
    pub version: i64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CategoryReorderArgs {
    pub context: ContextArgs,
    pub kind: CategoryKind,
    pub ids: Vec<String>,
    pub collection_version: i64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CategoryMergeArgs {
    pub context: ContextArgs,
    pub kind: CategoryKind,
    pub source_id: String,
    pub target_id: String,
    pub source_version: i64,
    pub target_version: i64,
    pub collection_version: i64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CategoryRetireArgs {
    pub context: ContextArgs,
    pub kind: CategoryKind,
    pub source_id: String,
    pub source_version: i64,
    pub collection_version: i64,
}

#[tauri::command]
pub fn get_management_snapshot(state: State<'_, AppState>) -> CommandResult<ManagementSnapshotV1> {
    Ok(state.service()?.query_management_snapshot()?)
}

#[tauri::command]
pub fn create_project(
    state: State<'_, AppState>,
    args: ReferenceCreateArgs,
) -> CommandResult<CommandCommit> {
    Ok(state.service()?.create_project(
        &OperationContext::from(&args.context),
        &args.id,
        &args.name,
        args.position,
        args.collection_version,
    )?)
}

#[tauri::command]
pub fn rename_project(
    state: State<'_, AppState>,
    args: ReferenceRenameArgs,
) -> CommandResult<CommandCommit> {
    Ok(state.service()?.rename_project(
        &OperationContext::from(&args.context),
        &args.id,
        &args.name,
        args.version,
    )?)
}

#[tauri::command]
pub fn reorder_projects(
    state: State<'_, AppState>,
    args: ReferenceReorderArgs,
) -> CommandResult<CommandCommit> {
    Ok(state.service()?.reorder_projects(
        &OperationContext::from(&args.context),
        &args.ids,
        args.collection_version,
    )?)
}

#[tauri::command]
pub fn archive_project(
    state: State<'_, AppState>,
    args: ProjectLifecycleArgs,
) -> CommandResult<CommandCommit> {
    Ok(state.service()?.archive_project(
        &OperationContext::from(&args.context),
        &args.id,
        args.version,
        args.collection_version,
    )?)
}

#[tauri::command]
pub fn restore_project(
    state: State<'_, AppState>,
    args: ProjectLifecycleArgs,
) -> CommandResult<CommandCommit> {
    Ok(state.service()?.restore_project(
        &OperationContext::from(&args.context),
        &args.id,
        args.version,
        args.collection_version,
    )?)
}

#[tauri::command]
pub fn retire_project(
    state: State<'_, AppState>,
    args: ProjectRetireArgs,
) -> CommandResult<CommandCommit> {
    Ok(state.service()?.retire_project(
        &OperationContext::from(&args.context),
        &args.source_id,
        args.target_id.as_deref(),
        args.source_version,
        args.target_version,
        args.collection_version,
    )?)
}

#[tauri::command]
pub fn create_category(
    state: State<'_, AppState>,
    args: CategoryCreateArgs,
) -> CommandResult<CommandCommit> {
    Ok(state.service()?.create_category(
        &OperationContext::from(&args.context),
        args.kind,
        &args.id,
        &args.name,
        args.position,
        args.collection_version,
    )?)
}

#[tauri::command]
pub fn rename_category(
    state: State<'_, AppState>,
    args: CategoryRenameArgs,
) -> CommandResult<CommandCommit> {
    Ok(state.service()?.rename_category(
        &OperationContext::from(&args.context),
        args.kind,
        &args.id,
        &args.name,
        args.version,
    )?)
}

#[tauri::command]
pub fn reorder_categories(
    state: State<'_, AppState>,
    args: CategoryReorderArgs,
) -> CommandResult<CommandCommit> {
    Ok(state.service()?.reorder_categories(
        &OperationContext::from(&args.context),
        args.kind,
        &args.ids,
        args.collection_version,
    )?)
}

#[tauri::command]
pub fn merge_category(
    state: State<'_, AppState>,
    args: CategoryMergeArgs,
) -> CommandResult<CommandCommit> {
    Ok(state.service()?.merge_category(
        &OperationContext::from(&args.context),
        args.kind,
        &args.source_id,
        &args.target_id,
        args.source_version,
        args.target_version,
        args.collection_version,
    )?)
}

#[tauri::command]
pub fn retire_category(
    state: State<'_, AppState>,
    args: CategoryRetireArgs,
) -> CommandResult<CommandCommit> {
    Ok(state.service()?.retire_category(
        &OperationContext::from(&args.context),
        args.kind,
        &args.source_id,
        args.source_version,
        args.collection_version,
    )?)
}

#[tauri::command]
pub fn bootstrap_workbench(
    _state: State<'_, AppState>,
    _args: QueryHomeArgs,
) -> CommandResult<BootstrapV2> {
    Err(protocol_upgrade_required())
}

#[tauri::command]
pub fn bootstrap_workbench_v2(
    state: State<'_, AppState>,
    args: QueryHomeArgs,
) -> CommandResult<BootstrapV2> {
    state.bootstrap(args.group_by, args.sort_by)
}

#[tauri::command]
pub fn query_home_tasks(
    _state: State<'_, AppState>,
    _args: QueryHomeArgs,
) -> CommandResult<HomeTasksV1> {
    Err(protocol_upgrade_required())
}

#[tauri::command]
pub fn query_home_tasks_v2(
    state: State<'_, AppState>,
    args: QueryHomeArgs,
) -> CommandResult<HomeTasksV1> {
    Ok(state
        .service()?
        .query_home_tasks(args.group_by, args.sort_by)?)
}

#[tauri::command]
pub fn create_task(
    _state: State<'_, AppState>,
    _args: TaskMutationArgs,
) -> CommandResult<CommandCommit> {
    Err(protocol_upgrade_required())
}

#[tauri::command]
pub fn create_task_v2(
    state: State<'_, AppState>,
    args: TaskMutationArgs,
) -> CommandResult<CommandCommit> {
    if args.version.is_some() {
        return Err(CommandError {
            code: ErrorCode::ValidationFailed.as_str().to_owned(),
            detail: "create task must not provide a version".to_owned(),
        });
    }
    Ok(state
        .service()?
        .create_task(&OperationContext::from(&args.context), &args.task.into())?)
}

#[tauri::command]
pub fn update_task(
    _state: State<'_, AppState>,
    _args: TaskMutationArgs,
) -> CommandResult<CommandCommit> {
    Err(protocol_upgrade_required())
}

#[tauri::command]
pub fn update_task_v2(
    state: State<'_, AppState>,
    args: TaskMutationArgs,
) -> CommandResult<CommandCommit> {
    let version = args.version.ok_or_else(|| CommandError {
        code: ErrorCode::ValidationFailed.as_str().to_owned(),
        detail: "update task requires a version".to_owned(),
    })?;
    Ok(state.service()?.update_task(
        &OperationContext::from(&args.context),
        &args.task.into(),
        version,
    )?)
}

#[tauri::command]
pub fn get_task_write_snapshot_v2(
    state: State<'_, AppState>,
    args: TaskDetailArgs,
) -> CommandResult<TaskWriteSnapshotV1> {
    Ok(state.service()?.task_write_snapshot(&args.task_id)?)
}

#[tauri::command]
pub fn reconcile_task_restore_operation_v2(
    state: State<'_, AppState>,
    args: ReconcileTaskRestoreArgs,
) -> CommandResult<TaskFieldRecoveryV2> {
    Ok(state.service()?.reconcile_task_restore_operation_as(
        &args.store_generation,
        &args.operation_id,
        &args.task_id,
        args.base_task_version,
        args.restore_status.unwrap_or(TaskStatus::Todo),
    )?)
}

#[tauri::command]
pub fn reconcile_task_field_operation_v2(
    state: State<'_, AppState>,
    args: ReconcileTaskFieldArgs,
) -> CommandResult<TaskFieldRecoveryV2> {
    Ok(state.service()?.reconcile_task_field_operation(
        &args.store_generation,
        &args.operation_id,
        &args.task.into(),
        args.base_task_version,
    )?)
}

#[tauri::command]
pub fn reconcile_reference_create_operation_v1(
    state: State<'_, AppState>,
    args: ReconcileReferenceCreateArgs,
) -> CommandResult<ReferenceCreateRecoveryV1> {
    let category_kind = match args.kind {
        ReferenceCreateKind::Project => None,
        ReferenceCreateKind::Area => Some(CategoryKind::Area),
        ReferenceCreateKind::TaskType => Some(CategoryKind::TaskType),
    };
    Ok(state.service()?.reconcile_reference_create_operation(
        &args.store_generation,
        &args.operation_id,
        category_kind,
        &args.id,
        &args.name,
        args.position,
        args.collection_version,
    )?)
}

fn protocol_upgrade_required() -> CommandError {
    CommandError {
        code: ErrorCode::ProtocolUpgradeRequired.as_str().to_owned(),
        detail: "task DTO v1 is unavailable on schema v6; minimumProtocolVersion=workbench.v2; resyncRequired=true".to_owned(),
    }
}

#[tauri::command]
pub fn complete_task(
    state: State<'_, AppState>,
    args: LifecycleArgs,
) -> CommandResult<CommandCommit> {
    Ok(state.service()?.complete_task(
        &OperationContext::from(&args.context),
        &args.task_id,
        args.version,
    )?)
}

#[tauri::command]
pub fn archive_task(
    state: State<'_, AppState>,
    args: LifecycleArgs,
) -> CommandResult<CommandCommit> {
    Ok(state.service()?.archive_task(
        &OperationContext::from(&args.context),
        &args.task_id,
        args.version,
    )?)
}

#[tauri::command]
pub fn query_tasks_by_lifecycle_v2(
    state: State<'_, AppState>,
    args: LifecycleQueryArgs,
) -> CommandResult<LifecycleTasksV2> {
    Ok(state
        .service()?
        .query_tasks_by_lifecycle(args.view, &args.query)?)
}

#[tauri::command]
pub fn restore_task_v2(
    state: State<'_, AppState>,
    args: RestoreTaskArgs,
) -> CommandResult<CommandCommit> {
    Ok(state.service()?.restore_task_as(
        &OperationContext::from(&args.context),
        &args.task_id,
        args.version,
        args.restore_status.unwrap_or(TaskStatus::Todo),
    )?)
}

#[tauri::command]
pub fn get_task_detail(
    state: State<'_, AppState>,
    args: TaskDetailArgs,
) -> CommandResult<TaskDetailV1> {
    Ok(state.service()?.get_task_detail_for_edit(&args.task_id)?)
}

#[tauri::command]
pub fn save_detail_draft(
    state: State<'_, AppState>,
    args: DraftMutationArgs,
) -> CommandResult<CommandCommit> {
    Ok(state.service()?.save_durable_draft(
        &OperationContext::from(&args.context),
        &args.draft_id,
        &args.task_id,
        args.expected_draft_version,
        args.base_version,
        &args.payload,
    )?)
}

#[tauri::command]
pub fn discard_detail_draft(
    state: State<'_, AppState>,
    args: DiscardDraftArgs,
) -> CommandResult<CommandCommit> {
    Ok(state.service()?.discard_durable_draft(
        &OperationContext::from(&args.context),
        &args.draft_id,
        args.expected_draft_version,
    )?)
}

#[tauri::command]
pub fn rebase_detail_draft(
    state: State<'_, AppState>,
    args: RebaseDraftArgs,
) -> CommandResult<CommandCommit> {
    Ok(state.service()?.rebase_durable_draft(
        &OperationContext::from(&args.context),
        &args.draft_id,
        args.expected_draft_version,
        args.new_base_version,
    )?)
}

#[tauri::command]
pub fn save_task_detail(
    state: State<'_, AppState>,
    args: SaveDetailArgs,
) -> CommandResult<OperationResultV1> {
    let context = OperationContext::from(&args.context);
    let mut service = state.service()?;
    let prepared = service.prepare_detail_save(
        &context,
        &args.draft_id,
        args.expected_draft_version,
        &args.task_id,
        args.base_version,
        &args.payload,
    )?;
    if matches!(
        prepared.status,
        crate::data::detail::OperationStatus::Committed
            | crate::data::detail::OperationStatus::ExplicitFailed
    ) {
        return Ok(prepared);
    }
    Ok(service.commit_detail_save(
        &context,
        &args.draft_id,
        &args.task_id,
        args.base_version,
        &args.payload,
    )?)
}

#[tauri::command]
pub fn reconcile_task_detail(
    state: State<'_, AppState>,
    args: ReconcileDetailArgs,
) -> CommandResult<OperationResultV1> {
    Ok(state.service()?.get_operation_result(
        &args.operation_id,
        &args.task_id,
        &args.draft_id,
        args.base_version,
        &args.payload,
    )?)
}

#[tauri::command]
pub fn list_knowledge_cards(
    state: State<'_, AppState>,
    args: KnowledgeListArgs,
) -> CommandResult<KnowledgeListV1> {
    Ok(state
        .service()?
        .list_knowledge_cards(args.query.as_deref(), args.archived)?)
}

#[tauri::command]
pub fn get_knowledge_card(
    state: State<'_, AppState>,
    args: KnowledgeCardArgs,
) -> CommandResult<KnowledgeCardV1> {
    Ok(state
        .service()?
        .get_knowledge_card_for_edit(&args.card_id)?)
}

#[tauri::command]
pub fn save_knowledge_draft(
    state: State<'_, AppState>,
    args: KnowledgeDraftArgs,
) -> CommandResult<CommandCommit> {
    Ok(state.service()?.save_knowledge_draft(
        &OperationContext::from(&args.context),
        &args.draft_id,
        &args.card_id,
        args.expected_draft_version,
        args.base_version,
        &args.payload,
    )?)
}

#[tauri::command]
pub fn discard_knowledge_draft(
    state: State<'_, AppState>,
    args: KnowledgeDraftLifecycleArgs,
) -> CommandResult<CommandCommit> {
    Ok(state.service()?.discard_knowledge_draft(
        &OperationContext::from(&args.context),
        &args.draft_id,
        args.expected_draft_version,
    )?)
}

#[tauri::command]
pub fn rebase_knowledge_draft(
    state: State<'_, AppState>,
    args: KnowledgeRebaseArgs,
) -> CommandResult<CommandCommit> {
    Ok(state.service()?.rebase_knowledge_draft(
        &OperationContext::from(&args.context),
        &args.draft_id,
        args.expected_draft_version,
        args.new_base_version,
    )?)
}

#[tauri::command]
pub fn save_knowledge_card(
    state: State<'_, AppState>,
    args: SaveKnowledgeArgs,
) -> CommandResult<KnowledgeOperationResultV1> {
    let context = OperationContext::from(&args.context);
    let mut service = state.service()?;
    let prepared = service.prepare_knowledge_save(
        &context,
        &args.draft_id,
        args.expected_draft_version,
        &args.card_id,
        args.base_version,
        &args.payload,
    )?;
    if matches!(
        prepared.status,
        crate::data::detail::OperationStatus::Committed
            | crate::data::detail::OperationStatus::ExplicitFailed
    ) {
        return Ok(prepared);
    }
    Ok(service.commit_knowledge_save(
        &context,
        &args.draft_id,
        &args.card_id,
        args.base_version,
        &args.payload,
    )?)
}

#[tauri::command]
pub fn reconcile_knowledge_card(
    state: State<'_, AppState>,
    args: ReconcileKnowledgeArgs,
) -> CommandResult<KnowledgeOperationResultV1> {
    Ok(state.service()?.get_knowledge_operation_result(
        &args.operation_id,
        &args.card_id,
        &args.draft_id,
        args.base_version,
        &args.payload,
    )?)
}

#[tauri::command]
pub fn archive_knowledge_card(
    state: State<'_, AppState>,
    args: KnowledgeLifecycleArgs,
) -> CommandResult<CommandCommit> {
    Ok(state.service()?.set_knowledge_archived(
        &OperationContext::from(&args.context),
        &args.card_id,
        args.version,
        true,
    )?)
}

#[tauri::command]
pub fn restore_knowledge_card(
    state: State<'_, AppState>,
    args: KnowledgeLifecycleArgs,
) -> CommandResult<CommandCommit> {
    Ok(state.service()?.set_knowledge_archived(
        &OperationContext::from(&args.context),
        &args.card_id,
        args.version,
        false,
    )?)
}

#[tauri::command]
pub fn create_portable_export_v1(
    request: CreatePortableExportV1Request,
    state: State<'_, AppState>,
) -> CommandResult<CreatePortableExportV1Result> {
    Ok(state.service()?.create_portable_export_v1(&request)?)
}

#[tauri::command]
pub fn get_portable_export_v1(
    request: GetPortableExportV1Request,
    state: State<'_, AppState>,
) -> CommandResult<GetPortableExportV1Result> {
    Ok(state.service()?.get_portable_export_v1(&request)?)
}

#[tauri::command]
pub fn read_portable_export_file_v1(
    request: ReadPortableExportFileV1Request,
    state: State<'_, AppState>,
) -> CommandResult<ReadPortableExportFileV1Result> {
    Ok(state.service()?.read_portable_export_file_v1(&request)?)
}

#[tauri::command]
pub async fn save_portable_export_copy_v1(
    request: SavePortableExportCopyV1Request,
    app: AppHandle,
    state: State<'_, AppState>,
) -> CommandResult<SavePortableExportCopyV1Result> {
    if request.schema_version != 1 || request.mode != "create" {
        return Err(CommandError {
            code: ErrorCode::ValidationFailed.as_str().into(),
            detail: "schemaVersion=1 and create mode are required".into(),
        });
    }
    let has_canonical_v4_id = |value: &str| {
        uuid::Uuid::parse_str(value).is_ok_and(|id| {
            id.get_version() == Some(uuid::Version::Random)
                && !id.is_nil()
                && id.hyphenated().to_string() == value
        })
    };
    if !has_canonical_v4_id(&request.operation_id) || !has_canonical_v4_id(&request.export_id) {
        return Err(CommandError {
            code: ErrorCode::ValidationFailed.as_str().into(),
            detail: "operationId and exportId must be canonical UUID v4 values".into(),
        });
    }
    let short_export_id: String = request.export_id.chars().take(8).collect();
    let default_name = format!("工作台导出-{}.jisi-export", short_export_id);
    let (sender, receiver) = std::sync::mpsc::sync_channel(1);
    app.dialog()
        .file()
        .set_title("另存工作台导出副本")
        .set_file_name(default_name)
        .save_file(move |selected| {
            let _ = sender.send(selected);
        });
    let selected = tauri::async_runtime::spawn_blocking(move || receiver.recv())
        .await
        .map_err(|_| CommandError {
            code: ErrorCode::WorkerUnavailable.as_str().into(),
            detail: "native save panel worker stopped".into(),
        })?
        .map_err(|_| CommandError {
            code: ErrorCode::WorkerUnavailable.as_str().into(),
            detail: "native save panel did not return a result".into(),
        })?;
    let selected_path = match selected {
        Some(selected) => Some(selected.into_path().map_err(|_| CommandError {
            code: ErrorCode::ValidationFailed.as_str().into(),
            detail: "native save panel returned an unsupported target".into(),
        })?),
        None => None,
    };
    save_portable_export_after_dialog(request, selected_path, &state)
}

fn save_portable_export_after_dialog(
    request: SavePortableExportCopyV1Request,
    selected: Option<std::path::PathBuf>,
    state: &AppState,
) -> CommandResult<SavePortableExportCopyV1Result> {
    let Some(path) = selected else {
        return Ok(SavePortableExportCopyV1Result {
            operation_id: request.operation_id,
            export_id: request.export_id,
            mode: request.mode,
            outcome: "cancelled".into(),
            artifact_digest: None,
            file_count: 0,
            target_mutation_count: 0,
        });
    };
    Ok(state
        .service()?
        .save_portable_export_copy_v1(&request, &path)?)
}

#[tauri::command]
pub fn protection_overview_v1(state: State<'_, AppState>) -> CommandResult<ProtectionOverviewV1> {
    Ok(state.runtime.protection_reader().overview()?)
}

#[tauri::command]
pub fn get_protection_operation_v1(
    request: GetProtectionOperationV1Request,
    state: State<'_, AppState>,
) -> CommandResult<Option<ProtectionOperationV1>> {
    Ok(state
        .runtime
        .protection_reader()
        .get_operation_for_actor(&request, "local_ui")?)
}

#[tauri::command]
pub fn list_backups_v1(
    request: ListBackupsV1Request,
    state: State<'_, AppState>,
) -> CommandResult<ListBackupsV1Result> {
    Ok(state.runtime.protection_reader().list_backups(&request)?)
}

#[tauri::command]
pub fn get_backup_v1(
    request: GetBackupV1Request,
    state: State<'_, AppState>,
) -> CommandResult<GetBackupV1Result> {
    Ok(state.runtime.protection_reader().get_backup(&request)?)
}

#[tauri::command]
pub fn create_manual_backup_v1(
    request: CreateManualBackupV1Request,
    state: State<'_, AppState>,
) -> CommandResult<CreateManualBackupV1Result> {
    Ok(state.service()?.create_manual_backup_v1(&request)?)
}

#[tauri::command]
pub fn verify_backup_v1(
    request: VerifyBackupV1Request,
    state: State<'_, AppState>,
) -> CommandResult<CreateManualBackupV1Result> {
    Ok(state.service()?.verify_backup_v1(&request)?)
}

#[tauri::command]
pub fn update_backup_policy_v1(
    request: UpdateBackupPolicyV1Request,
    state: State<'_, AppState>,
) -> CommandResult<UpdateBackupPolicyV1Result> {
    Ok(state.service()?.update_backup_policy_v1(&request)?)
}

#[tauri::command]
pub fn preview_restore_backup_v1(
    request: PreviewRestoreBackupV1Request,
    state: State<'_, AppState>,
) -> CommandResult<PreviewRestoreBackupV1Result> {
    Ok(state.service()?.preview_restore_backup_v1(&request)?)
}

#[tauri::command]
pub async fn restore_backup_v1(
    request: RestoreBackupV1Request,
    state: State<'_, AppState>,
) -> CommandResult<RestoreBackupV1Result> {
    let receiver = state
        .runtime
        .restore_for_actor(request, "local_ui".into(), Box::new(|_| {}));
    Ok(
        tauri::async_runtime::spawn_blocking(move || receiver.recv())
            .await
            .map_err(|_| CommandError {
                code: "worker_unavailable".into(),
                detail: "restore response waiter failed".into(),
            })?
            .map_err(|_| CommandError {
                code: "worker_unavailable".into(),
                detail: "restore worker response unavailable".into(),
            })??,
    )
}

#[tauri::command]
pub fn delete_backup_v1(
    request: DeleteBackupV1Request,
    state: State<'_, AppState>,
) -> CommandResult<DeleteBackupV1Result> {
    Ok(state.service()?.delete_backup_v1(&request)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::export::PortableExportFormat;
    use crate::data::s1_io_probe;
    use crate::data::store::{StoreBootstrap, TestStoreRoot};
    use rusqlite::params;
    use sha2::{Digest, Sha256};
    use std::collections::{HashMap, HashSet};
    use uuid::Uuid;

    #[test]
    fn capture_window_open_reports_missing_show_and_focus_without_touching_business_data() {
        let missing = show_capture_window_with::<()>(|| None, |_| Ok(()), |_| Ok(())).unwrap_err();
        assert_eq!(missing.code, "capture_window_unavailable");
        assert!(missing.detail.contains("尚未就绪"));

        let focus_called = std::cell::Cell::new(false);
        let show_failed = show_capture_window_with(
            || Some(()),
            |_| Err("synthetic show failure".into()),
            |_| {
                focus_called.set(true);
                Ok(())
            },
        )
        .unwrap_err();
        assert!(show_failed.detail.contains("synthetic show failure"));
        assert!(!focus_called.get());

        let focus_failed = show_capture_window_with(
            || Some(()),
            |_| Ok(()),
            |_| Err("synthetic focus failure".into()),
        )
        .unwrap_err();
        assert!(focus_failed.detail.contains("synthetic focus failure"));
        assert!(show_capture_window_with(|| Some(()), |_| Ok(()), |_| Ok(())).is_ok());
    }

    #[derive(Default)]
    struct MockShortcutRuntime {
        active_callbacks: HashMap<String, usize>,
        callback_hits: usize,
        fail_register: HashSet<String>,
        fail_unregister: HashSet<String>,
    }

    impl ShortcutRuntime for MockShortcutRuntime {
        fn register_with_listener(&mut self, value: &str) -> Result<(), CommandError> {
            if self.fail_register.contains(value) {
                return Err(CommandError {
                    code: "shortcut_conflict".into(),
                    detail: format!("injected register conflict: {value}"),
                });
            }
            if self.active_callbacks.contains_key(value) {
                return Err(CommandError {
                    code: "shortcut_conflict".into(),
                    detail: format!("duplicate listener: {value}"),
                });
            }
            self.active_callbacks.insert(value.to_owned(), 1);
            Ok(())
        }

        fn unregister(&mut self, value: &str) -> Result<(), CommandError> {
            if self.fail_unregister.contains(value) {
                return Err(CommandError {
                    code: "shortcut_runtime_unavailable".into(),
                    detail: format!("injected unregister failure: {value}"),
                });
            }
            self.active_callbacks.remove(value);
            Ok(())
        }

        fn is_registered(&self, value: &str) -> Result<bool, CommandError> {
            Ok(self.active_callbacks.contains_key(value))
        }
    }

    impl MockShortcutRuntime {
        fn fire(&mut self, value: &str) {
            self.callback_hits += self.active_callbacks.get(value).copied().unwrap_or(0);
        }

        fn active_count(&self) -> usize {
            self.active_callbacks.values().sum()
        }
    }

    fn context(state: &AppState) -> ContextArgs {
        ContextArgs {
            operation_id: Uuid::new_v4().hyphenated().to_string(),
            store_generation: state.service().unwrap().store_generation().unwrap(),
        }
    }

    fn lease_args(operation: &str, lease: &str, window: &str) -> CaptureLeaseArgs {
        CaptureLeaseArgs {
            store_generation: "generation-a".into(),
            slot: "default".into(),
            operation_id: operation.into(),
            lease_id: lease.into(),
            owner_window_label: window.into(),
        }
    }

    fn shortcut_args(
        service: &D2Service,
        version: i64,
        enabled: bool,
        accelerator: Option<&str>,
    ) -> ShortcutPolicyArgs {
        ShortcutPolicyArgs {
            context: ContextArgs {
                operation_id: Uuid::new_v4().hyphenated().to_string(),
                store_generation: service.store_generation().unwrap(),
            },
            version,
            enabled,
            accelerator: accelerator.map(str::to_owned),
        }
    }

    fn insert_prepared_shortcut_receipt(
        service: &D2Service,
        args: &ShortcutPolicyArgs,
        digest: &str,
    ) {
        let hash = format!("{:x}", Sha256::digest(digest.as_bytes()));
        service.store.connection.execute(
            "INSERT INTO command_receipts(operation_id,actor_id,capability,precondition_canonical,payload_digest,outcome,prepared_at) VALUES(?1,'local-ui','D2CommandV1',?2,?3,'prepared','2026-08-31T00:00:00Z')",
            params![args.context.operation_id, format!("store_generation={}", args.context.store_generation), hash],
        ).unwrap();
    }

    fn begin_s1_io_maintenance(runtime: &Arc<BusinessRuntime>) -> String {
        let operation_id = Uuid::new_v4().hyphenated().to_string();
        let mut connection =
            rusqlite::Connection::open(runtime.root().join("protection/protection.sqlite3"))
                .unwrap();
        let tx = connection.transaction().unwrap();
        tx.execute(
            "INSERT INTO maintenance_sessions(operation_id,state,leader_epoch,leader_id,leader_process_id,leader_process_start_nonce,leader_lease_token,leader_boot_id,leader_lease_until_continuous_ns,handoff_ack_at,requested_at,updated_at) VALUES(?1,'requested',1,'io-probe',?2,'io-probe-start','io-probe-token','io-probe-boot',1,NULL,'2026-09-06T00:00:00.000000Z','2026-09-06T00:00:00.000000Z')",
            params![operation_id, std::process::id() as i64],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO maintenance_participant_acks(operation_id,instance_id,process_id,process_start_nonce,state,inflight_count,close_ack_at) SELECT ?1,instance_id,process_id,process_start_nonce,'draining',0,NULL FROM business_participants WHERE state='active'",
            [&operation_id],
        )
        .unwrap();
        tx.commit().unwrap();
        operation_id
    }

    fn run_actual_s1_io_barrier<T: Send + 'static>(
        runtime: &Arc<BusinessRuntime>,
        kind: &'static str,
        expected_handles: usize,
        operation: impl FnOnce(Arc<BusinessRuntime>) -> Result<T, WorkbenchError> + Send + 'static,
    ) -> T {
        let probe = s1_io_probe::install(runtime.root(), kind);
        let worker_runtime = Arc::clone(runtime);
        let worker = std::thread::spawn(move || operation(worker_runtime));
        probe.observed.wait();
        assert_eq!(probe.handle_count(), expected_handles);
        let maintenance_id = begin_s1_io_maintenance(runtime);
        let before: (String, String) = rusqlite::Connection::open(
            runtime.root().join("protection/protection.sqlite3"),
        )
        .unwrap()
        .query_row(
            "SELECT bp.state,ack.state FROM business_participants bp JOIN maintenance_participant_acks ack ON ack.instance_id=bp.instance_id WHERE ack.operation_id=?1",
            [&maintenance_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
        assert_eq!(before, ("active".into(), "draining".into()));
        probe.resume.wait();
        let result = worker.join().unwrap().unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let after: (String, String, i64) = rusqlite::Connection::open(
                runtime.root().join("protection/protection.sqlite3"),
            )
            .unwrap()
            .query_row(
                "SELECT bp.state,ack.state,ack.inflight_count FROM business_participants bp JOIN maintenance_participant_acks ack ON ack.instance_id=bp.instance_id WHERE ack.operation_id=?1",
                [&maintenance_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
            if after == ("closed".into(), "closed".into(), 0) {
                break;
            }
            assert!(Instant::now() < deadline, "actual I/O did not drain");
            std::thread::sleep(Duration::from_millis(10));
        }
        rusqlite::Connection::open(runtime.root().join("protection/protection.sqlite3"))
            .unwrap()
            .execute(
                "UPDATE maintenance_sessions SET state='rolled_back' WHERE operation_id=?1",
                [&maintenance_id],
            )
            .unwrap();
        drop(runtime.service().unwrap());
        result
    }

    #[test]
    fn c09_same_operation_two_windows_has_exactly_one_lease_owner() {
        let now = Instant::now();
        let mut coordinator = CaptureSlotLeaseCoordinator::default();
        let main = lease_args("operation-a", "lease-main", "main");
        let capture = lease_args("operation-a", "lease-capture", "capture");
        assert!(coordinator.acquire(&main, now).acquired);
        assert!(!coordinator.acquire(&capture, now).acquired);
        assert!(!coordinator.renew(&capture, now).acquired);
        assert!(!coordinator.release(&capture, now));
        assert!(coordinator.renew(&main, now).acquired);
    }

    #[test]
    fn c12_expired_owner_can_be_taken_over_but_stale_identity_cannot_release() {
        let now = Instant::now();
        let mut coordinator = CaptureSlotLeaseCoordinator::default();
        let main = lease_args("operation-a", "lease-main", "main");
        let capture = lease_args("operation-b", "lease-capture", "capture");
        let first = coordinator.acquire(&main, now);
        assert_eq!(first.lease_version, 1);
        let takeover = coordinator.acquire(&capture, now + Duration::from_secs(31));
        assert!(takeover.acquired);
        assert!(takeover.lease_version > first.lease_version);
        assert!(!coordinator.release(&main, now + Duration::from_secs(31)));
        assert!(coordinator.release(&capture, now + Duration::from_secs(31)));
    }

    #[test]
    fn s1_requested_invalidates_capture_and_stale_callbacks_cannot_reopen_business() {
        let root = TestStoreRoot::new();
        let state = AppState::new(D2Service::from_store(
            StoreBootstrap::open_for_test(&root).unwrap(),
        ));
        let args = lease_args("operation-a", "lease-main", "capture");
        assert!(
            state
                .capture_lease
                .lock()
                .unwrap()
                .acquire(&args, Instant::now())
                .acquired
        );
        let operation_id = Uuid::new_v4().hyphenated().to_string();
        let mut connection =
            rusqlite::Connection::open(state.runtime.root().join("protection/protection.sqlite3"))
                .unwrap();
        let tx = connection.transaction().unwrap();
        tx.execute(
            "INSERT INTO maintenance_sessions(operation_id,state,leader_epoch,leader_id,leader_process_id,leader_process_start_nonce,leader_lease_token,leader_boot_id,leader_lease_until_continuous_ns,handoff_ack_at,requested_at,updated_at) VALUES(?1,'requested',1,'test-leader',?2,'test-start','test-token','test-boot',1,NULL,'2026-09-06T00:00:00.000000Z','2026-09-06T00:00:00.000000Z')",
            params![operation_id, std::process::id() as i64],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO maintenance_participant_acks(operation_id,instance_id,process_id,process_start_nonce,state,inflight_count,close_ack_at) SELECT ?1,instance_id,process_id,process_start_nonce,'draining',0,NULL FROM business_participants WHERE state='active'",
            [&operation_id],
        )
        .unwrap();
        tx.commit().unwrap();

        let frozen = state.runtime.status_generation().unwrap();
        assert!(!frozen.is_empty());
        assert!(state.capture_lease.lock().unwrap().lease.is_none());
        assert_eq!(
            state.runtime.service().err().unwrap().code,
            ErrorCode::RestoreBusy
        );
        assert!(
            !state
                .capture_lease
                .lock()
                .unwrap()
                .renew(&args, Instant::now())
                .acquired
        );
        assert!(!state
            .capture_lease
            .lock()
            .unwrap()
            .release(&args, Instant::now()));

        let target = root.path().join("dialog-return-must-not-write.jisi-export");
        let dialog_error = save_portable_export_after_dialog(
            SavePortableExportCopyV1Request {
                schema_version: 1,
                operation_id: Uuid::new_v4().hyphenated().to_string(),
                export_id: Uuid::new_v4().hyphenated().to_string(),
                mode: "create".into(),
            },
            Some(target.clone()),
            &state,
        )
        .unwrap_err();
        assert_eq!(dialog_error.code, ErrorCode::RestoreBusy.as_str());
        assert!(!target.exists());

        connection
            .execute(
                "UPDATE maintenance_sessions SET state='rolled_back' WHERE operation_id=?1",
                [&operation_id],
            )
            .unwrap();
        state.shutdown().unwrap();
    }

    #[test]
    fn s1_actual_manual_verify_preview_and_managed_export_handles_drain_before_ack() {
        let root = TestStoreRoot::new();
        let state = AppState::new(D2Service::from_store(
            StoreBootstrap::open_for_test(&root).unwrap(),
        ));
        let runtime = Arc::clone(&state.runtime);
        let generation = runtime.service().unwrap().store_generation().unwrap();

        let manual_request = CreateManualBackupV1Request {
            schema_version: 1,
            operation_id: Uuid::new_v4().hyphenated().to_string(),
            store_generation: generation.clone(),
        };
        let manual = run_actual_s1_io_barrier(&runtime, "manual_backup", 3, move |runtime| {
            runtime.service()?.create_manual_backup_v1(&manual_request)
        });
        let artifact_digest = manual.backup.artifact_digest.clone().unwrap();
        let backup_id = manual.backup.backup_id.clone();

        let verify_request = VerifyBackupV1Request {
            schema_version: 1,
            operation_id: Uuid::new_v4().hyphenated().to_string(),
            backup_id: backup_id.clone(),
            artifact_digest: artifact_digest.clone(),
        };
        run_actual_s1_io_barrier(&runtime, "verify_backup", 3, move |runtime| {
            runtime.service()?.verify_backup_v1(&verify_request)
        });

        let preview_request = PreviewRestoreBackupV1Request {
            schema_version: 1,
            backup_id,
            artifact_digest,
            store_generation: generation.clone(),
        };
        run_actual_s1_io_barrier(&runtime, "preview_backup", 3, move |runtime| {
            runtime
                .service()?
                .preview_restore_backup_v1(&preview_request)
        });

        let export_request = CreatePortableExportV1Request {
            schema_version: 1,
            format: PortableExportFormat::Json,
            store_generation: generation,
            operation_id: Uuid::new_v4().hyphenated().to_string(),
        };
        run_actual_s1_io_barrier(&runtime, "managed_export_build", 1, move |runtime| {
            runtime
                .service()?
                .create_portable_export_v1(&export_request)
        });
        state.shutdown().unwrap();
    }

    #[test]
    fn s01_runtime_register_conflict_keeps_old_policy_and_only_old_callback() {
        let root = TestStoreRoot::new();
        let mut service = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        let mut runtime = MockShortcutRuntime::default();
        let enable_a = shortcut_args(&service, 1, true, Some("Command+KeyI"));
        update_shortcut_with_runtime(&mut runtime, &mut service, &enable_a).unwrap();
        runtime.fail_register.insert("Command+KeyJ".into());

        let change_b = shortcut_args(&service, 2, true, Some("Command+KeyJ"));
        let error =
            update_shortcut_with_runtime(&mut runtime, &mut service, &change_b).unwrap_err();
        assert_eq!(error.code, "shortcut_conflict");
        let policy = service.shortcut_policy().unwrap();
        assert_eq!(policy.accelerator.as_deref(), Some("Command+KeyI"));
        assert_eq!(policy.version, 2);
        assert!(runtime.is_registered("Command+KeyI").unwrap());
        assert!(!runtime.is_registered("Command+KeyJ").unwrap());
        runtime.fire("Command+KeyI");
        assert_eq!((runtime.active_count(), runtime.callback_hits), (1, 1));
    }

    #[test]
    fn s02_runtime_unregister_failure_removes_candidate_and_restores_old_callback() {
        let root = TestStoreRoot::new();
        let mut service = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        let mut runtime = MockShortcutRuntime::default();
        let enable_a = shortcut_args(&service, 1, true, Some("Command+KeyI"));
        update_shortcut_with_runtime(&mut runtime, &mut service, &enable_a).unwrap();
        runtime.fail_unregister.insert("Command+KeyI".into());

        let change_b = shortcut_args(&service, 2, true, Some("Command+KeyJ"));
        let error =
            update_shortcut_with_runtime(&mut runtime, &mut service, &change_b).unwrap_err();
        assert_eq!(error.code, "shortcut_runtime_unavailable");
        let policy = service.shortcut_policy().unwrap();
        assert_eq!(policy.accelerator.as_deref(), Some("Command+KeyI"));
        assert_eq!(policy.version, 2);
        assert!(runtime.is_registered("Command+KeyI").unwrap());
        assert!(!runtime.is_registered("Command+KeyJ").unwrap());
        runtime.fire("Command+KeyI");
        assert_eq!((runtime.active_count(), runtime.callback_hits), (1, 1));
    }

    #[test]
    fn s04_runtime_restart_and_repeat_restore_have_one_callback() {
        let root = TestStoreRoot::new();
        let mut service = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        let mut first_runtime = MockShortcutRuntime::default();
        let enable = shortcut_args(&service, 1, true, Some("Command+Shift+KeyI"));
        update_shortcut_with_runtime(&mut first_runtime, &mut service, &enable).unwrap();
        restore_shortcut_with_runtime(&mut first_runtime, &service).unwrap();
        restore_shortcut_with_runtime(&mut first_runtime, &service).unwrap();
        assert_eq!(first_runtime.active_count(), 1);

        let reopened = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        let mut restarted_runtime = MockShortcutRuntime::default();
        restore_shortcut_with_runtime(&mut restarted_runtime, &reopened).unwrap();
        restore_shortcut_with_runtime(&mut restarted_runtime, &reopened).unwrap();
        restarted_runtime.fire("Shift+Command+KeyI");
        assert_eq!(
            (
                restarted_runtime.active_count(),
                restarted_runtime.callback_hits
            ),
            (1, 1)
        );
        assert_eq!(
            shortcut_state_with_runtime(&restarted_runtime, &reopened)
                .unwrap()
                .runtime_state,
            "active"
        );
    }

    #[test]
    fn s08_prepared_change_and_full_runtime_restarts_restore_enable_change_disable() {
        let root = TestStoreRoot::new();
        let mut service = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        let mut first_runtime = MockShortcutRuntime::default();
        let enable_a = shortcut_args(&service, 1, true, Some("Command+KeyI"));
        update_shortcut_with_runtime(&mut first_runtime, &mut service, &enable_a).unwrap();

        let prepared_change = shortcut_args(&service, 2, true, Some("Command+KeyJ"));
        insert_prepared_shortcut_receipt(
            &service,
            &prepared_change,
            "shortcut:2:true:Some(\"Command+KeyJ\")",
        );
        let change =
            update_shortcut_with_runtime(&mut first_runtime, &mut service, &prepared_change)
                .unwrap();
        assert!(change.replayed);
        assert!(!first_runtime.is_registered("Command+KeyI").unwrap());
        assert!(first_runtime.is_registered("Command+KeyJ").unwrap());

        let mut restarted_after_change = MockShortcutRuntime::default();
        let mut reopened = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        restore_shortcut_with_runtime(&mut restarted_after_change, &reopened).unwrap();
        restore_shortcut_with_runtime(&mut restarted_after_change, &reopened).unwrap();
        assert_eq!(restarted_after_change.active_count(), 1);
        restarted_after_change.fire("Command+KeyJ");
        assert_eq!(restarted_after_change.callback_hits, 1);

        let disable = shortcut_args(&reopened, 3, false, Some("Command+KeyJ"));
        update_shortcut_with_runtime(&mut restarted_after_change, &mut reopened, &disable).unwrap();
        assert_eq!(restarted_after_change.active_count(), 0);

        let disabled_service = D2Service::from_store(StoreBootstrap::open_for_test(&root).unwrap());
        let mut restarted_disabled = MockShortcutRuntime::default();
        restore_shortcut_with_runtime(&mut restarted_disabled, &disabled_service).unwrap();
        assert_eq!(restarted_disabled.active_count(), 0);
        assert!(!disabled_service.shortcut_policy().unwrap().enabled);
    }

    #[test]
    fn task_write_snapshot_tauri_shape_is_camel_case_at_every_level() {
        let snapshot = TaskWriteSnapshotV1 {
            task: TaskDraft {
                id: Uuid::new_v4().hyphenated().to_string(),
                title: "snapshot shape".to_owned(),
                status: TaskStatus::Todo,
                priority: Priority::Normal,
                time_plan: crate::data::domain::TimePlan::default(),
                next_action: Some("continue".to_owned()),
                project_id: None,
                area_id: None,
                task_type_id: None,
            },
            version: 2,
        };

        let value = serde_json::to_value(snapshot).unwrap();
        let task = value["task"].as_object().unwrap();
        assert!(task.contains_key("timePlan"), "actual task shape: {task:?}");
        assert!(
            task.contains_key("nextAction"),
            "actual task shape: {task:?}"
        );
        assert!(
            task.contains_key("projectId"),
            "actual task shape: {task:?}"
        );
        assert!(task.contains_key("areaId"), "actual task shape: {task:?}");
        assert!(
            task.contains_key("taskTypeId"),
            "actual task shape: {task:?}"
        );
        assert!(
            !task.keys().any(|key| key.contains('_')),
            "actual task shape: {task:?}"
        );
    }

    #[test]
    fn trash_tauri_envelopes_accept_only_camel_case_for_every_root_kind() {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct MoveEnvelope {
            context: TrashWriteContextV1,
            request: MoveToTrashV1Request,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct RestoreEnvelope {
            context: TrashWriteContextV1,
            request: RestoreFromTrashV1Request,
        }

        let context = serde_json::json!({
            "operationId": "71000000-0000-4000-8000-000000000001",
            "storeGeneration": "generation",
            "actor": "local-ui"
        });
        let move_requests = [
            serde_json::json!({"rootKind":"task","id":"71000000-0000-4000-8000-000000000002","objectVersion":1}),
            serde_json::json!({
                "rootKind":"project",
                "id":"71000000-0000-4000-8000-000000000003",
                "objectVersion":2,
                "projectsRevision":3,
                "readBoundary":4,
                "targetProjectId":"71000000-0000-4000-8000-000000000004",
                "targetProjectVersion":5,
                "taskSetCount":6,
                "taskSetDigest":"digest",
                "previewToken":"preview"
            }),
            serde_json::json!({"rootKind":"idea","id":"71000000-0000-4000-8000-000000000005","objectVersion":7}),
            serde_json::json!({"rootKind":"knowledge_card","id":"71000000-0000-4000-8000-000000000006","objectVersion":8}),
        ];
        for request in move_requests {
            let envelope: MoveEnvelope = serde_json::from_value(
                serde_json::json!({"context":context.clone(),"request":request.clone()}),
            )
            .unwrap_or_else(|error| panic!("camelCase move envelope rejected: {request}: {error}"));
            assert_eq!(envelope.context.actor, "local-ui");
            assert!(matches!(
                envelope.request,
                MoveToTrashV1Request::Task { .. }
                    | MoveToTrashV1Request::Project { .. }
                    | MoveToTrashV1Request::Idea { .. }
                    | MoveToTrashV1Request::KnowledgeCard { .. }
            ));
            let mut legacy = request;
            let object = legacy.as_object_mut().unwrap();
            let version = object.remove("objectVersion").unwrap();
            object.insert("object_version".into(), version);
            assert!(serde_json::from_value::<MoveEnvelope>(
                serde_json::json!({"context":context.clone(),"request":legacy})
            )
            .is_err());
        }

        let restore_requests = [
            serde_json::json!({"rootKind":"task","id":"71000000-0000-4000-8000-000000000007","objectVersion":1}),
            serde_json::json!({"rootKind":"project","id":"71000000-0000-4000-8000-000000000008","objectVersion":2,"projectsRevision":3}),
            serde_json::json!({"rootKind":"idea","id":"71000000-0000-4000-8000-000000000009","objectVersion":4}),
            serde_json::json!({"rootKind":"knowledge_card","id":"71000000-0000-4000-8000-000000000010","objectVersion":5}),
        ];
        for request in restore_requests {
            let envelope: RestoreEnvelope = serde_json::from_value(
                serde_json::json!({"context":context.clone(),"request":request.clone()}),
            )
            .unwrap_or_else(|error| {
                panic!("camelCase restore envelope rejected: {request}: {error}")
            });
            assert_eq!(envelope.context.store_generation, "generation");
            assert!(matches!(
                envelope.request,
                RestoreFromTrashV1Request::Task { .. }
                    | RestoreFromTrashV1Request::Project { .. }
                    | RestoreFromTrashV1Request::Idea { .. }
                    | RestoreFromTrashV1Request::KnowledgeCard { .. }
            ));
            let mut legacy = request;
            let object = legacy.as_object_mut().unwrap();
            let version = object.remove("objectVersion").unwrap();
            object.insert("object_version".into(), version);
            assert!(serde_json::from_value::<RestoreEnvelope>(
                serde_json::json!({"context":context.clone(),"request":legacy})
            )
            .is_err());
        }
    }

    #[test]
    fn restore_task_args_default_to_todo_and_only_accept_camel_case_target() {
        let context = serde_json::json!({"operationId":"op","storeGeneration":"generation"});
        let legacy: RestoreTaskArgs = serde_json::from_value(
            serde_json::json!({"context":context.clone(),"taskId":"task","version":2}),
        )
        .unwrap();
        assert_eq!(legacy.restore_status, None);
        let targeted: RestoreTaskArgs = serde_json::from_value(serde_json::json!({
            "context":context.clone(),"taskId":"task","version":2,"restoreStatus":"in_progress"
        }))
        .unwrap();
        assert_eq!(targeted.restore_status, Some(TaskStatus::InProgress));
        assert!(
            serde_json::from_value::<RestoreTaskArgs>(serde_json::json!({
                "context":context,"taskId":"task","version":2,"restore_status":"in_progress"
            }))
            .is_err()
        );
        let reconcile: ReconcileTaskRestoreArgs = serde_json::from_value(serde_json::json!({
            "storeGeneration":"generation","operationId":"op","taskId":"task","baseTaskVersion":2
        }))
        .unwrap();
        assert_eq!(reconcile.restore_status, None);
    }

    #[test]
    fn state_adapter_keeps_empty_bootstrap_and_persists_task_and_detail_across_reopen() {
        let root = TestStoreRoot::new();
        let state = AppState::new(D2Service::from_store(
            StoreBootstrap::open_for_test(&root).unwrap(),
        ));
        let empty = state.bootstrap(GroupBy::Project, SortBy::Priority).unwrap();
        assert!(empty.home.groups.is_empty());
        assert!(empty.references.projects.is_empty());
        assert_eq!(empty.references.areas.len(), 2);
        assert_eq!(empty.references.task_types.len(), 6);

        let task_id = Uuid::new_v4().hyphenated().to_string();
        let task = TaskDraft {
            id: task_id.clone(),
            title: "真实接线任务".to_owned(),
            status: TaskStatus::Todo,
            priority: Priority::Normal,
            time_plan: crate::data::domain::TimePlan::default(),
            next_action: Some("打开详情".to_owned()),
            project_id: None,
            area_id: Some(empty.references.areas[0].id.clone()),
            task_type_id: Some(empty.references.task_types[0].id.clone()),
        };
        let create_context = OperationContext::from(&context(&state));
        state
            .service()
            .unwrap()
            .create_task(&create_context, &task)
            .unwrap();
        let draft_id = Uuid::new_v4().hyphenated().to_string();
        let payload = TaskDetailPayload {
            notes: "跨重启长备注".to_owned(),
            links: vec![],
        };
        let draft_context = OperationContext::from(&context(&state));
        state
            .service()
            .unwrap()
            .save_durable_draft(&draft_context, &draft_id, &task_id, None, 0, &payload)
            .unwrap();
        let save = OperationContext::from(&context(&state));
        {
            let mut service = state.service().unwrap();
            service
                .prepare_detail_save(&save, &draft_id, 1, &task_id, 0, &payload)
                .unwrap();
            service
                .commit_detail_save(&save, &draft_id, &task_id, 0, &payload)
                .unwrap();
        }
        state.shutdown().unwrap();
        drop(state);

        let reopened = AppState::new(D2Service::from_store(
            StoreBootstrap::open_for_test(&root).unwrap(),
        ));
        let home = reopened.bootstrap(GroupBy::Area, SortBy::TimePlan).unwrap();
        assert_eq!(home.home.groups[0].tasks[0].id, task_id);
        let detail = reopened
            .service()
            .unwrap()
            .get_task_detail_for_edit(&task_id)
            .unwrap();
        assert_eq!(detail.notes, "跨重启长备注");
        assert_eq!(detail.version, 1);
        reopened.shutdown().unwrap();
    }

    #[test]
    fn state_adapter_persists_knowledge_aggregate_and_lifecycle_across_reopen() {
        let root = TestStoreRoot::new();
        let state = AppState::new(D2Service::from_store(
            StoreBootstrap::open_for_test(&root).unwrap(),
        ));
        let bootstrap = state.bootstrap(GroupBy::Project, SortBy::Priority).unwrap();
        let task_id = Uuid::new_v4().hyphenated().to_string();
        let task_context = OperationContext::from(&context(&state));
        state
            .service()
            .unwrap()
            .create_task(
                &task_context,
                &TaskDraft {
                    id: task_id.clone(),
                    title: "知识来源任务".to_owned(),
                    status: TaskStatus::Todo,
                    priority: Priority::Normal,
                    time_plan: crate::data::domain::TimePlan::default(),
                    next_action: None,
                    project_id: None,
                    area_id: Some(bootstrap.references.areas[0].id.clone()),
                    task_type_id: Some(bootstrap.references.task_types[0].id.clone()),
                },
            )
            .unwrap();
        let card_id = Uuid::new_v4().hyphenated().to_string();
        let draft_id = Uuid::new_v4().hyphenated().to_string();
        let payload = KnowledgePayload {
            title: "真实知识卡".to_owned(),
            body: "本地唯一主副本".to_owned(),
            links: vec![],
            tags: vec!["验收".to_owned()],
            relations: vec![crate::data::knowledge::KnowledgeRelation {
                id: Uuid::new_v4().hyphenated().to_string(),
                target_type: crate::data::knowledge::KnowledgeRelationType::Task,
                target_id: task_id,
            }],
        };
        let draft_context = OperationContext::from(&context(&state));
        state
            .service()
            .unwrap()
            .save_knowledge_draft(&draft_context, &draft_id, &card_id, None, 0, &payload)
            .unwrap();
        let save_context = OperationContext::from(&context(&state));
        {
            let mut service = state.service().unwrap();
            service
                .prepare_knowledge_save(&save_context, &draft_id, 1, &card_id, 0, &payload)
                .unwrap();
            service
                .commit_knowledge_save(&save_context, &draft_id, &card_id, 0, &payload)
                .unwrap();
        }
        state.shutdown().unwrap();
        drop(state);
        let reopened = AppState::new(D2Service::from_store(
            StoreBootstrap::open_for_test(&root).unwrap(),
        ));
        let card = reopened
            .service()
            .unwrap()
            .get_knowledge_card_for_edit(&card_id)
            .unwrap();
        assert_eq!(card.title, "真实知识卡");
        assert_eq!(card.body, "本地唯一主副本");
        assert_eq!(card.tags, vec!["验收"]);
        assert_eq!(card.relations.len(), 1);
        assert_eq!(card.version, 1);
        reopened.shutdown().unwrap();
    }

    #[test]
    fn agent_diagnostics_v2_serializes_control_as_a_nested_camel_case_object() {
        let root = tempfile::tempdir().unwrap();
        let control = ControlStore::open_test_root(root.path()).unwrap();
        let value = serde_json::to_value(AgentDiagnosticsV2 {
            server_protocol_version: crate::mcp::SERVER_PROTOCOL_VERSION,
            business_schema_version: crate::data::store::SCHEMA_VERSION,
            catalog: crate::mcp::catalog_diagnostics(),
            control: control.snapshot().unwrap(),
        })
        .unwrap();
        assert_eq!(value["serverProtocolVersion"], "workbench.v2");
        assert_eq!(value["businessSchemaVersion"], 8);
        assert!(value["catalog"]["total"].as_u64().unwrap() > 0);
        assert!(value["catalog"]["available"].as_u64().unwrap() > 0);
        assert!(value["control"]["credentials"].is_array());
        assert!(value["control"]["recentAudit"].is_array());
        assert!(value["control"]["unknownOperations"].is_array());
        assert!(value["control"]["serverNowMs"].is_i64());
        assert!(value.get("credentials").is_none());
    }
}
