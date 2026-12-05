import { invoke } from "@tauri-apps/api/core";
import {
  getTrashOperation,
  moveRootToTrash,
  restoreRootFromTrash,
  type BusinessReceipt,
  type TrashCommandResult,
  type TrashMoveBinding,
} from "../trash/trash-operation";

export type GroupBy = "project" | "area" | "task_type";
export type SortBy = "priority" | "time_plan";
export type PersistedStatus = "todo" | "in_progress" | "completed" | "archived";
export type PersistedPriority = "urgent" | "high" | "normal" | "low";
export type TimePlanKind = "unscheduled" | "dated" | "short_term" | "long_term";
export interface TimePlan {
  kind: TimePlanKind;
  date: string | null;
}

export interface ReferenceItem {
  id: string;
  name: string;
  sortOrder: number;
  version: number;
}

export interface ReferenceData {
  projects: ReferenceItem[];
  areas: ReferenceItem[];
  taskTypes: ReferenceItem[];
  readBoundary: number;
}

export interface PersistedTask {
  id: string;
  title: string;
  status: PersistedStatus | "repair";
  priority: PersistedPriority | "repair";
  timePlan: TimePlan;
  nextAction: string | null;
  projectId: string | null;
  areaId: string | null;
  taskTypeId: string | null;
  version: number;
  repairFields: string[];
  createdAt: string;
}

export interface PersistedGroup {
  key: string;
  label: string;
  archived: boolean;
  tasks: PersistedTask[];
}

export interface HomeQuery {
  readBoundary: number;
  groups: PersistedGroup[];
}

export type LifecycleView = "completed" | "archived";
export type RestoreStatus = "in_progress";
export interface LifecycleTask {
  task: PersistedTask;
  lifecycleAt: string | null;
}
export interface LifecycleTasks {
  storeGeneration?: string;
  readBoundary: number;
  total: number;
  tasks: LifecycleTask[];
}

export interface Bootstrap {
  storeGeneration: string;
  references: ReferenceData;
  home: HomeQuery;
}

export interface TaskInput {
  id: string;
  title: string;
  status: PersistedStatus;
  priority: PersistedPriority;
  timePlan: TimePlan;
  nextAction: string | null;
  projectId: string | null;
  areaId: string | null;
  taskTypeId: string | null;
}

export interface DetailLink {
  id: string;
  label: string | null;
  url: string;
}
export interface DetailPayload {
  notes: string;
  links: DetailLink[];
}
export interface DurableDraft {
  draftId: string;
  taskId: string;
  baseVersion: number;
  payload: DetailPayload;
  pendingOperationId: string | null;
  pendingPayload: DetailPayload | null;
  state: "editing" | "pending" | "reconcile_required";
  version: number;
}
export interface TaskDetail {
  taskId: string;
  version: number;
  notes: string;
  links: DetailLink[];
  draft: DurableDraft | null;
  readBoundary: number;
}
export interface OperationResult {
  operationId: string;
  status: "prepared" | "committed" | "explicit_failed" | "result_unknown" | "not_found";
  detailVersion: number | null;
  commitSeq: number | null;
  errorCode: string | null;
  reconcileAfter: string | null;
}

export interface CommandError {
  code: string;
  detail: string;
}
export interface CommandCommit {
  operationId: string;
  commitSeq: number;
  replayed: boolean;
}
export interface TaskWriteSnapshot {
  task: TaskInput;
  version: number;
}
export type RecoveryStatus = "committed" | "not_found" | "operation_conflict";
export interface TaskFieldRecovery {
  operationId: string;
  status: RecoveryStatus;
  commitSeq: number | null;
  snapshot: TaskWriteSnapshot | null;
}
export type ReferenceKind = "project" | "area" | "task_type";
export interface ManagedReferenceItem {
  id: string;
  name: string;
  sortOrder: number | null;
  version: number;
  archived: boolean;
  taskCount: number;
}
export interface ReferenceManagementSnapshot {
  storeGeneration: string;
  projectCollectionVersion: number;
  areaCollectionVersion: number;
  taskTypeCollectionVersion: number;
  projects: ManagedReferenceItem[];
  areas: ManagedReferenceItem[];
  taskTypes: ManagedReferenceItem[];
  readBoundary: number;
}
export interface ReferenceCreateRecovery {
  operationId: string;
  status: RecoveryStatus;
  commitSeq: number | null;
  snapshot: ReferenceManagementSnapshot | null;
}

export function referenceDataFromManagement(snapshot: ReferenceManagementSnapshot): ReferenceData {
  return {
    projects: snapshot.projects
      .filter((item) => !item.archived && item.sortOrder !== null)
      .map((item) => ({ id: item.id, name: item.name, sortOrder: item.sortOrder ?? 0, version: item.version })),
    areas: snapshot.areas
      .filter((item) => !item.archived)
      .map((item) => ({ id: item.id, name: item.name, sortOrder: item.sortOrder ?? 0, version: item.version })),
    taskTypes: snapshot.taskTypes
      .filter((item) => !item.archived)
      .map((item) => ({ id: item.id, name: item.name, sortOrder: item.sortOrder ?? 0, version: item.version })),
    readBoundary: snapshot.readBoundary,
  };
}

export function preferNewerReferenceData(current: ReferenceData, incoming: ReferenceData): ReferenceData {
  return incoming.readBoundary >= current.readBoundary ? incoming : current;
}

export function preferNewerManagementSnapshot(
  current: ReferenceManagementSnapshot | null,
  incoming: ReferenceManagementSnapshot,
): ReferenceManagementSnapshot {
  return !current || incoming.readBoundary >= current.readBoundary ? incoming : current;
}

export interface WorkbenchClient {
  bootstrap(groupBy: GroupBy, sortBy: SortBy): Promise<Bootstrap>;
  queryHome(groupBy: GroupBy, sortBy: SortBy): Promise<HomeQuery>;
  createTask(storeGeneration: string, task: TaskInput, operationId?: string): Promise<void | CommandCommit>;
  updateTask(storeGeneration: string, task: TaskInput, version: number, operationId?: string): Promise<CommandCommit>;
  getTaskWriteSnapshot(taskId: string): Promise<TaskWriteSnapshot>;
  reconcileTaskFieldOperation(
    storeGeneration: string,
    operationId: string,
    task: TaskInput,
    baseTaskVersion: number,
  ): Promise<TaskFieldRecovery>;
  getManagementSnapshot(): Promise<ReferenceManagementSnapshot>;
  createReference(
    storeGeneration: string,
    kind: ReferenceKind,
    id: string,
    name: string,
    position: number,
    collectionVersion: number,
    operationId: string,
  ): Promise<CommandCommit>;
  reconcileReferenceCreate(
    storeGeneration: string,
    operationId: string,
    kind: ReferenceKind,
    id: string,
    name: string,
    position: number,
    collectionVersion: number,
  ): Promise<ReferenceCreateRecovery>;
  completeTask(storeGeneration: string, taskId: string, version: number): Promise<void>;
  archiveTask(storeGeneration: string, taskId: string, version: number): Promise<void>;
  queryTasksByLifecycle(view: LifecycleView, query: string): Promise<LifecycleTasks>;
  /** 有几条已归档任务（决定要不要显示「已归档」页签）。没实现时页签照常显示。 */
  countArchivedTasks?(): Promise<number>;
  /** `restoreStatus` omitted restores to todo; it is part of the operation identity. */
  restoreTask(
    storeGeneration: string,
    taskId: string,
    version: number,
    operationId: string,
    restoreStatus?: RestoreStatus,
  ): Promise<CommandCommit>;
  reconcileTaskRestoreOperation(
    storeGeneration: string,
    operationId: string,
    taskId: string,
    baseTaskVersion: number,
    restoreStatus?: RestoreStatus,
  ): Promise<TaskFieldRecovery>;
  moveTaskToTrash(storeGeneration: string, binding: TrashMoveBinding, operationId: string): Promise<TrashCommandResult>;
  restoreTaskFromTrash?(storeGeneration: string, binding: TrashMoveBinding): Promise<TrashCommandResult>;
  getTrashOperation(operationId: string): Promise<BusinessReceipt | null>;
  getTaskDetail(taskId: string): Promise<TaskDetail>;
  saveDraft(
    storeGeneration: string,
    taskId: string,
    baseVersion: number,
    draftId: string,
    expectedDraftVersion: number | null,
    payload: DetailPayload,
  ): Promise<void>;
  discardDraft(storeGeneration: string, draftId: string, expectedDraftVersion: number): Promise<void>;
  rebaseDraft(
    storeGeneration: string,
    draftId: string,
    expectedDraftVersion: number,
    newBaseVersion: number,
  ): Promise<void>;
  saveDetail(
    storeGeneration: string,
    taskId: string,
    baseVersion: number,
    draftId: string,
    expectedDraftVersion: number,
    operationId: string,
    payload: DetailPayload,
  ): Promise<OperationResult>;
  reconcileDetail(
    taskId: string,
    baseVersion: number,
    draftId: string,
    operationId: string,
    payload: DetailPayload,
  ): Promise<OperationResult>;
}

function operationContext(storeGeneration: string) {
  return { operationId: crypto.randomUUID(), storeGeneration };
}

async function call<T>(command: string, args: object): Promise<T> {
  return invoke<T>(command, { args });
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function isNullableString(value: unknown): value is string | null {
  return value === null || typeof value === "string";
}

export function validateTaskWriteSnapshot(value: unknown): TaskWriteSnapshot {
  if (!isRecord(value) || !Number.isInteger(value.version) || !isRecord(value.task)) {
    throw {
      code: "invalid_response",
      detail: "任务字段权威快照缺少 task 或整数 version，可重新同步",
    } satisfies CommandError;
  }
  const task = value.task;
  const timePlan = task.timePlan;
  const valid =
    typeof task.id === "string" &&
    typeof task.title === "string" &&
    ["todo", "in_progress", "completed", "archived"].includes(String(task.status)) &&
    ["urgent", "high", "normal", "low"].includes(String(task.priority)) &&
    isRecord(timePlan) &&
    ["unscheduled", "dated", "short_term", "long_term"].includes(String(timePlan.kind)) &&
    isNullableString(timePlan.date) &&
    isNullableString(task.nextAction) &&
    isNullableString(task.projectId) &&
    isNullableString(task.areaId) &&
    isNullableString(task.taskTypeId);
  if (!valid) {
    throw {
      code: "invalid_response",
      detail: "任务字段权威快照形状不兼容；本地编辑已保留，可重新同步",
    } satisfies CommandError;
  }
  return value as unknown as TaskWriteSnapshot;
}

export const tauriWorkbenchClient: WorkbenchClient = {
  bootstrap: (groupBy, sortBy) => call("bootstrap_workbench_v2", { groupBy, sortBy }),
  queryHome: (groupBy, sortBy) => call("query_home_tasks_v2", { groupBy, sortBy }),
  createTask: (storeGeneration, task, operationId) =>
    call<CommandCommit>("create_task_v2", {
      context: { ...operationContext(storeGeneration), ...(operationId ? { operationId } : {}) },
      task,
      version: null,
    }),
  updateTask: (storeGeneration, task, version, operationId = crypto.randomUUID()) =>
    call("update_task_v2", { context: { operationId, storeGeneration }, task, version }),
  getTaskWriteSnapshot: async (taskId) =>
    validateTaskWriteSnapshot(await call<unknown>("get_task_write_snapshot_v2", { taskId })),
  reconcileTaskFieldOperation: (storeGeneration, operationId, task, baseTaskVersion) =>
    call("reconcile_task_field_operation_v2", { storeGeneration, operationId, task, baseTaskVersion }),
  getManagementSnapshot: () => invoke("get_management_snapshot"),
  createReference: (storeGeneration, kind, id, name, position, collectionVersion, operationId) =>
    kind === "project"
      ? call("create_project", { context: { operationId, storeGeneration }, id, name, position, collectionVersion })
      : call("create_category", {
          context: { operationId, storeGeneration },
          kind,
          id,
          name,
          position,
          collectionVersion,
        }),
  reconcileReferenceCreate: (storeGeneration, operationId, kind, id, name, position, collectionVersion) =>
    call("reconcile_reference_create_operation_v1", {
      storeGeneration,
      operationId,
      kind,
      id,
      name,
      position,
      collectionVersion,
    }),
  completeTask: async (storeGeneration, taskId, version) => {
    await call("complete_task", { context: operationContext(storeGeneration), taskId, version });
  },
  archiveTask: async (storeGeneration, taskId, version) => {
    await call("archive_task", { context: operationContext(storeGeneration), taskId, version });
  },
  queryTasksByLifecycle: (view, query) => call("query_tasks_by_lifecycle_v2", { view, query }),
  countArchivedTasks: async () =>
    (await call<LifecycleTasks>("query_tasks_by_lifecycle_v2", { view: "archived", query: "" })).total,
  restoreTask: (storeGeneration, taskId, version, operationId, restoreStatus) =>
    call("restore_task_v2", {
      context: { storeGeneration, operationId },
      taskId,
      version,
      ...(restoreStatus ? { restoreStatus } : {}),
    }),
  reconcileTaskRestoreOperation: (storeGeneration, operationId, taskId, baseTaskVersion, restoreStatus) =>
    call("reconcile_task_restore_operation_v2", {
      storeGeneration,
      operationId,
      taskId,
      baseTaskVersion,
      ...(restoreStatus ? { restoreStatus } : {}),
    }),
  moveTaskToTrash: (storeGeneration, binding, operationId) => moveRootToTrash(storeGeneration, operationId, binding),
  restoreTaskFromTrash: (storeGeneration, binding) => restoreRootFromTrash(storeGeneration, binding),
  getTrashOperation,
  getTaskDetail: (taskId) => call("get_task_detail", { taskId }),
  saveDraft: async (storeGeneration, taskId, baseVersion, draftId, expectedDraftVersion, payload) => {
    await call("save_detail_draft", {
      context: operationContext(storeGeneration),
      draftId,
      taskId,
      expectedDraftVersion,
      baseVersion,
      payload,
    });
  },
  discardDraft: async (storeGeneration, draftId, expectedDraftVersion) => {
    await call("discard_detail_draft", { context: operationContext(storeGeneration), draftId, expectedDraftVersion });
  },
  rebaseDraft: async (storeGeneration, draftId, expectedDraftVersion, newBaseVersion) => {
    await call("rebase_detail_draft", {
      context: operationContext(storeGeneration),
      draftId,
      expectedDraftVersion,
      newBaseVersion,
    });
  },
  saveDetail: (storeGeneration, taskId, baseVersion, draftId, expectedDraftVersion, operationId, payload) =>
    call("save_task_detail", {
      context: { operationId, storeGeneration },
      draftId,
      expectedDraftVersion,
      taskId,
      baseVersion,
      payload,
    }),
  reconcileDetail: (taskId, baseVersion, draftId, operationId, payload) =>
    call("reconcile_task_detail", {
      operationId,
      taskId,
      draftId,
      baseVersion,
      payload,
    }),
};

export function commandError(error: unknown): CommandError {
  if (typeof error === "object" && error !== null && "code" in error && "detail" in error) {
    return { code: String(error.code), detail: String(error.detail) };
  }
  return { code: "transport_error", detail: error instanceof Error ? error.message : String(error) };
}
