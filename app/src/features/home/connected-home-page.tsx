import { useEffect, useMemo, useRef, useState } from "react";
import { DEFAULT_AUTO_SAVE_DELAY_MS } from "../../lib/auto-save";
import {
  commandError,
  preferNewerManagementSnapshot,
  preferNewerReferenceData,
  referenceDataFromManagement,
  tauriWorkbenchClient,
  validateTaskWriteSnapshot,
  type DetailPayload,
  type GroupBy,
  type LifecycleTasks,
  type LifecycleView,
  type PersistedPriority,
  type PersistedTask,
  type ReferenceData,
  type ReferenceKind,
  type ReferenceManagementSnapshot,
  type SortBy,
  type TaskDetail,
  type TaskInput,
  type TimePlanKind,
  type WorkbenchClient,
} from "./workbench-client";
import { QuickCapture } from "../capture/quick-capture";
import type { IdeaNavigationRequest } from "../capture/capture-client";
import { useTaskRestoreRecovery } from "./task-restore-recovery";
import { newTaskDraftKey, readNewTaskDraft, type NewTaskDraft } from "./new-task-draft";
import { useBoundedRefresh } from "../../lib/use-bounded-refresh";
import { ToastTitle, slowUndoMs, useTrashUndo, type TrashedRoot } from "../trash/trash-undo";
import { usePausableTimeout } from "../../lib/use-pausable-timeout";
import { useListMotion } from "../../lib/motion/use-list-motion";
import { DangerConfirm } from "../../components/danger-confirm";
import { listJournals, removeJournal, writeJournal, type RecoveryJournalV1 } from "../capture/recovery-journal";
import type { TrashCommandResult, TrashMoveBinding } from "../trash/trash-operation";
import {
  cancelProtectedLeave,
  hasProtectedLeave,
  notifyLeaveProtectionChanged,
  registerLeaveProtection,
  requestProtectedLeave,
  type LeaveReason,
} from "../editing/leave-protection";

type PrimaryDimension = "project" | "area" | "task-type";
type GroupMode = "flat" | "task-type";
type SortDimension = "priority" | "time-plan";
const primaryOptions = [
  { value: "flat", label: "列表" },
  { value: "task-type", label: "按类型" },
] as const;
const sortOptions = [
  { value: "priority", label: "优先级" },
  { value: "time-plan", label: "时间计划" },
] as const;
/** 任务类型下拉框里「＋ 新建类型…」的占位值，选中时打开就地新建，不改任务字段。 */
const CREATE_REFERENCE = "__create_reference__";
const statusLabels: Record<PersistedTask["status"], string> = {
  in_progress: "进行中",
  todo: "未开始",
  completed: "已完成",
  archived: "已归档",
  repair: "状态待修复",
};
const priorityLabels: Record<PersistedTask["priority"], string> = {
  urgent: "紧急",
  high: "高",
  normal: "普通",
  low: "低",
  repair: "优先级待修复",
};
const emptyReferences: ReferenceData = { projects: [], areas: [], taskTypes: [], readBoundary: 0 };
const toGroupBy = (value: GroupMode): GroupBy => (value === "task-type" ? "task_type" : "project");
const toSortBy = (value: SortDimension): SortBy => (value === "time-plan" ? "time_plan" : "priority");
const newId = () => crypto.randomUUID();

function SegmentedControl<T extends string>({
  label,
  options,
  value,
  onChange,
}: {
  label: string;
  options: ReadonlyArray<{ value: T; label: string }>;
  value: T;
  onChange: (value: T) => void;
}) {
  return (
    <div className="control-group">
      <span className="control-label">{label}</span>
      <div className="segmented-control" aria-label={label}>
        {options.map((option) => (
          <button
            type="button"
            key={option.value}
            aria-pressed={value === option.value}
            onClick={() => onChange(option.value)}
          >
            {option.label}
          </button>
        ))}
      </div>
    </div>
  );
}
function validDate(value: string) {
  if (!/^\d{4}-\d{2}-\d{2}$/.test(value)) return false;
  const [year, month, day] = value.split("-").map(Number);
  const date = new Date(Date.UTC(year, month - 1, day));
  return date.getUTCFullYear() === year && date.getUTCMonth() === month - 1 && date.getUTCDate() === day;
}
function validTimePlan(value: TaskInput["timePlan"]) {
  return value.kind === "dated" ? Boolean(value.date && validDate(value.date)) : value.date === null;
}
function localToday() {
  const now = new Date();
  return `${now.getFullYear()}-${String(now.getMonth() + 1).padStart(2, "0")}-${String(now.getDate()).padStart(2, "0")}`;
}
function formatTimePlan(task: PersistedTask) {
  const { kind, date } = task.timePlan;
  if (kind === "short_term" && date === null) return "短期";
  if (kind === "long_term" && date === null) return "长期";
  if (kind === "unscheduled" && date === null) return "无安排";
  if (kind !== "dated" || !date || !validDate(date)) return "时间计划待修复";
  if (date === localToday()) return "今天";
  if (date < localToday()) return `逾期 · ${date.slice(5).replace("-", "/")}`;
  return date.slice(5).replace("-", "/");
}
function timePlanRankValue(task: PersistedTask): [number, number] {
  const { kind, date } = task.timePlan;
  if (kind === "short_term" && date === null) return [1, 0];
  if (kind === "long_term" && date === null) return [2, 0];
  if (kind === "unscheduled" && date === null) return [3, 0];
  if (kind === "dated" && date && validDate(date)) return [0, Date.parse(`${date}T00:00:00Z`)];
  return [4, 0];
}
function priorityRankValue(priority: PersistedTask["priority"]): number {
  return priority === "urgent" ? 0 : priority === "high" ? 1 : priority === "normal" ? 2 : priority === "low" ? 3 : 4;
}
function comparePersistedTasks(left: PersistedTask, right: PersistedTask, sortBy: SortDimension): number {
  const [ld, lv] = timePlanRankValue(left);
  const [rd, rv] = timePlanRankValue(right);
  const byTimePlan = ld - rd || lv - rv;
  const byPriority = priorityRankValue(left.priority) - priorityRankValue(right.priority);
  const fallback = left.createdAt.localeCompare(right.createdAt) || left.id.localeCompare(right.id);
  return sortBy === "priority" ? byPriority || byTimePlan || fallback : byTimePlan || byPriority || fallback;
}
function PriorityScale({ priority }: { priority: PersistedTask["priority"] }) {
  const level = priority === "urgent" ? 3 : priority === "high" ? 2 : priority === "normal" ? 1 : 0;
  return (
    <span className={`priority-scale priority-${priority}`} aria-label={`优先级：${priorityLabels[priority]}`}>
      <span className="scale-slashes" aria-hidden="true">
        {[1, 2, 3].map((segment) => (
          <i className={segment <= level ? "filled" : ""} key={segment} />
        ))}
      </span>
      <strong>{priorityLabels[priority]}</strong>
    </span>
  );
}
function referenceName(items: ReferenceData["areas"], id: string | null, fallback: string) {
  return id ? (items.find((item) => item.id === id)?.name ?? `${fallback}待修复`) : fallback;
}
function taskContext(task: PersistedTask, references: ReferenceData) {
  return referenceName(references.taskTypes, task.taskTypeId, "未分类型");
}
const contextHeading = "类型";

type CompletionUndo = { task: PersistedTask; state: "ready" | "undoing" | "undone" | "failed"; message?: string };
const completionUndoMs = 6000;
function TaskRow({
  task,
  primary,
  references,
  onOpen,
  onComplete,
  onReload,
  completing,
  completionError,
}: {
  task: PersistedTask;
  primary: GroupMode;
  references: ReferenceData;
  onOpen: () => void;
  onComplete: () => void;
  onReload: () => void;
  completing: boolean;
  completionError: string | null;
}) {
  const errorId = `completion-error-${task.id}`;
  return (
    <article className="task-item" data-testid="task-row" data-task-id={task.id} data-motion-key={`task:${task.id}`}>
      <div className="task-row">
        <div
          className="task-main task-main-open"
          onClick={(event) => {
            if (!(event.target as HTMLElement).closest("button")) onOpen();
          }}
        >
          <button
            className={`completion-ring completion-action completion-${task.status}`}
            type="button"
            aria-label={`完成“${task.title}”`}
            aria-describedby={completionError ? errorId : undefined}
            title="完成任务"
            disabled={completing}
            onClick={onComplete}
          >
            <span aria-hidden="true">✓</span>
          </button>
          <h3>{task.title}</h3>
        </div>
        <span className={`status-text status-${task.status}`} aria-label={`状态：${statusLabels[task.status]}`}>
          {statusLabels[task.status]}
        </span>
        <PriorityScale priority={task.priority} />
        <span className="task-context">{taskContext(task, references)}</span>
        <span
          className={`due-date ${task.timePlan.kind === "dated" && task.timePlan.date && validDate(task.timePlan.date) && task.timePlan.date < localToday() ? "overdue" : ""}`}
        >
          {formatTimePlan(task)}
        </span>
        <button className="detail-toggle" type="button" aria-label={`打开 ${task.title} 详情`} onClick={onOpen}>
          ›
        </button>
      </div>
      {completionError ? (
        <div className="completion-confirm" role="group" aria-label={`完成“${task.title}”失败`}>
          <div>
            <span className="completion-confirm-error" id={errorId} role="alert">
              {completionError}；任务未改变。
            </span>
          </div>
          <div className="completion-confirm-actions">
            <button type="button" disabled={completing} onClick={onReload}>
              刷新任务
            </button>
            <button className="primary-action" type="button" disabled={completing} onClick={onComplete}>
              {completing ? "正在完成…" : "重试完成"}
            </button>
          </div>
        </div>
      ) : null}
    </article>
  );
}
function taskInput(task: PersistedTask): TaskInput {
  return {
    id: task.id,
    title: task.title,
    status: task.status === "repair" ? "todo" : task.status,
    priority: task.priority === "repair" ? "normal" : task.priority,
    timePlan: task.timePlan,
    nextAction: task.nextAction,
    projectId: task.projectId,
    areaId: task.areaId,
    taskTypeId: task.taskTypeId,
  };
}
const referenceCopy = {
  project: {
    label: "项目",
    empty: "无项目（可稍后选择）",
    emptyHelp: "这项任务暂不属于任何项目，以后可以再选择。",
    create: "新建项目",
    manage: "管理全部项目",
  },
  area: {
    label: "领域",
    empty: "未分领域（可稍后选择）",
    emptyHelp: "这项任务暂不归入长期责任范围，以后可以再选择。",
    create: "新建领域",
    manage: "管理全部领域",
  },
  task_type: {
    label: "任务类型",
    empty: "未分类型（可稍后选择）",
    emptyHelp: "这项任务暂不指定工作类型，以后可以再选择。",
    create: "新建任务类型",
    manage: "管理全部任务类型",
  },
} as const;

function TaskFields({
  value,
  references,
  onChange,
  displayStatus,
  original,
  management,
  onCreateReference,
  hideTitle = false,
  onProgress,
  progressDisabled = false,
  collapseEmptyNextAction = false,
}: {
  value: TaskInput;
  references: ReferenceData;
  onChange: (next: TaskInput) => void;
  displayStatus?: PersistedTask["status"];
  original?: TaskInput;
  management?: ReferenceManagementSnapshot | null;
  onCreateReference?: (kind: ReferenceKind, name: string) => Promise<boolean>;
  /** 详情面板里标题已经在头部，表单里不再重复。 */
  hideTitle?: boolean;
  /** 给了就把状态做成「未开始 / 进行中」直接切换。 */
  onProgress?: (next: "todo" | "in_progress") => void;
  progressDisabled?: boolean;
  /** 下一步行动没内容时收成一行「＋ 下一步行动」。 */
  collapseEmptyNextAction?: boolean;
}) {
  const [nextActionOpen, setNextActionOpen] = useState(false);
  // 一旦有过内容就保持展开：清空重写时输入框不会中途消失。
  useEffect(() => {
    if (value.nextAction) setNextActionOpen(true);
  }, [value.nextAction]);
  const [removedDateNotice, setRemovedDateNotice] = useState(false);
  const [createKind, setCreateKind] = useState<ReferenceKind | null>(null);
  const [createName, setCreateName] = useState("");
  const [createBusy, setCreateBusy] = useState(false);
  const set = <K extends keyof TaskInput>(key: K, next: TaskInput[K]) => onChange({ ...value, [key]: next });
  const setTimePlanKind = (kind: TimePlanKind) => {
    setRemovedDateNotice(kind !== "dated" && value.timePlan.kind === "dated" && Boolean(value.timePlan.date));
    set("timePlan", { kind, date: kind === "dated" ? value.timePlan.date : null });
  };
  const referenceField = (
    kind: ReferenceKind,
    field: "projectId" | "areaId" | "taskTypeId",
    items: ReferenceData["projects"],
  ) => {
    const copy = referenceCopy[kind];
    const currentId = value[field];
    const originalId = original?.[field] ?? null;
    const managedItems =
      kind === "project" ? management?.projects : kind === "area" ? management?.areas : management?.taskTypes;
    const managedCurrent = currentId ? managedItems?.find((item) => item.id === currentId) : null;
    const grandfather = kind === "project" && currentId === originalId && managedCurrent?.archived;
    const invalid = Boolean(currentId && !items.some((item) => item.id === currentId) && !grandfather);
    return (
      <div className="reference-field" key={kind}>
        <label>
          {copy.label}
          <select
            aria-label={kind === "task_type" ? "任务类型" : `任务${copy.label}`}
            value={currentId ?? ""}
            onChange={(event) => {
              if (event.target.value === CREATE_REFERENCE) {
                // 选项只是入口：下拉框保持原来的值，不当成改了任务类型。
                event.target.value = currentId ?? "";
                setCreateKind(kind);
                setCreateName("");
                return;
              }
              set(field, event.target.value || null);
            }}
          >
            <option value="">{copy.empty}</option>
            {grandfather ? (
              <option value={currentId ?? ""}>{managedCurrent?.name} · 已归档｜原项目已归档，可保留或改选</option>
            ) : null}
            {invalid ? (
              <option value={currentId ?? ""}>{managedCurrent?.name ?? "原归属"} · 原归属待修复</option>
            ) : null}
            {items.map((item) => (
              <option value={item.id} key={item.id}>
                {item.name}
              </option>
            ))}
            {onCreateReference ? <option value={CREATE_REFERENCE}>＋ 新建{copy.label}…</option> : null}
          </select>
        </label>
        {invalid ? <small>该选择已不可用于新保存，请选择活动项或空归属。</small> : null}
        {createKind === kind && onCreateReference ? (
          <div className="inline-reference-create">
            <input
              aria-label={`${copy.create}名称`}
              autoFocus
              value={createName}
              onChange={(event) => setCreateName(event.target.value)}
              placeholder={`输入${copy.label}名称`}
            />
            <button
              type="button"
              disabled={createBusy || !createName.trim()}
              onClick={() => {
                setCreateBusy(true);
                void onCreateReference(kind, createName)
                  .then((success) => {
                    if (success) {
                      setCreateKind(null);
                      setCreateName("");
                    }
                  })
                  .finally(() => setCreateBusy(false));
              }}
            >
              {createBusy ? "新建中…" : "确认新建"}
            </button>
            <button type="button" disabled={createBusy} onClick={() => setCreateKind(null)}>
              取消
            </button>
          </div>
        ) : null}
      </div>
    );
  };
  return (
    <div className="form-grid">
      {hideTitle ? null : (
        <label className="field-wide">
          标题
          <input aria-label="任务标题" value={value.title} onChange={(event) => set("title", event.target.value)} />
        </label>
      )}
      {displayStatus && onProgress && (displayStatus === "todo" || displayStatus === "in_progress") ? (
        <div className="status-field">
          <span>状态</span>
          <div className="status-switch" role="radiogroup" aria-label="任务状态">
            {(["todo", "in_progress"] as const).map((status) => (
              <button
                key={status}
                type="button"
                role="radio"
                aria-checked={displayStatus === status}
                disabled={progressDisabled}
                onClick={() => {
                  if (displayStatus !== status) onProgress(status);
                }}
              >
                {statusLabels[status]}
              </button>
            ))}
          </div>
        </div>
      ) : displayStatus ? (
        <label>
          状态
          <output className="readonly-field" aria-label="任务状态">
            {statusLabels[displayStatus]}
          </output>
        </label>
      ) : null}
      <label>
        优先级
        <select
          aria-label="任务优先级"
          value={value.priority}
          onChange={(event) => set("priority", event.target.value as PersistedPriority)}
        >
          <option value="urgent">紧急</option>
          <option value="high">高</option>
          <option value="normal">普通</option>
          <option value="low">低</option>
        </select>
      </label>
      <label>
        时间计划
        <select
          aria-label="任务时间计划"
          value={value.timePlan.kind}
          onChange={(event) => setTimePlanKind(event.target.value as TimePlanKind)}
        >
          <option value="unscheduled">无安排</option>
          <option value="dated">具体日期</option>
          <option value="short_term">短期</option>
          <option value="long_term">长期</option>
        </select>
      </label>
      {value.timePlan.kind === "dated" ? (
        <label>
          具体日期
          <input
            aria-label="任务具体日期"
            type="date"
            required
            value={value.timePlan.date ?? ""}
            onChange={(event) => {
              setRemovedDateNotice(false);
              set("timePlan", { kind: "dated", date: event.target.value || null });
            }}
          />
        </label>
      ) : null}
      {removedDateNotice ? (
        <p className="inline-warning" role="status">
          保存将移除原具体日期。
        </p>
      ) : null}
      {referenceField("task_type", "taskTypeId", references.taskTypes)}
      {collapseEmptyNextAction && !value.nextAction && !nextActionOpen ? (
        <button type="button" className="add-line field-wide" onClick={() => setNextActionOpen(true)}>
          ＋ 下一步行动
        </button>
      ) : (
        <label className="field-wide">
          下一步行动
          <input
            aria-label="下一步行动"
            value={value.nextAction ?? ""}
            autoFocus={collapseEmptyNextAction && nextActionOpen && !value.nextAction}
            onChange={(event) => set("nextAction", event.target.value || null)}
          />
        </label>
      )}
    </div>
  );
}

type CreateTaskPanelProps = {
  client: WorkbenchClient;
  storeGeneration: string;
  references: ReferenceData;
  onSaved: () => Promise<void>;
  onClose: () => void;
};
function CreateTaskPanel(props: CreateTaskPanelProps) {
  return <NewTaskPanelSession key={props.storeGeneration} {...props} />;
}
function NewTaskPanelSession({ client, storeGeneration, references, onSaved, onClose }: CreateTaskPanelProps) {
  const key = newTaskDraftKey(storeGeneration);
  const initial = useRef<{ record: NewTaskDraft; raw: string | null; invalid: boolean } | null>(null);
  if (!initial.current) {
    const fresh: NewTaskDraft = {
      version: 1,
      generation: storeGeneration,
      revision: 0,
      task: {
        id: newId(),
        title: "",
        status: "todo",
        priority: "normal",
        timePlan: { kind: "unscheduled", date: null },
        nextAction: null,
        projectId: null,
        areaId: null,
        taskTypeId: null,
      },
      created: null,
      pending: null,
    };
    let raw: string | null = null;
    try {
      raw = localStorage.getItem(key);
      initial.current = { record: raw ? readNewTaskDraft(raw, storeGeneration) : fresh, raw, invalid: false };
    } catch {
      initial.current = { record: fresh, raw, invalid: true };
    }
  }
  const record = useRef(initial.current.record);
  const expectedRaw = useRef(initial.current.raw);
  const invalid = useRef(initial.current.invalid);
  const mounted = useRef(true);
  const lock = useRef(false);
  const flight = useRef<Promise<void> | null>(null);
  const token = useRef({}).current;
  const protectionId = `new-task:${storeGeneration}`;
  const [task, setTask] = useState(record.current.task);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [phase, setPhase] = useState(record.current.pending?.state ?? "editing");
  const [created, setCreated] = useState(Boolean(record.current.created));
  const persist = () => {
    if (invalid.current) throw new Error("草稿恢复记录异常，原记录已保留；请先保留异常记录并重新开始");
    if (!mounted.current || localStorage.getItem(key) !== expectedRaw.current)
      throw new Error("草稿已由另一实例变化，当前输入保留，未派发");
    const raw = JSON.stringify(record.current);
    localStorage.setItem(key, raw);
    if (localStorage.getItem(key) !== raw) throw new Error("草稿写入未确认");
    expectedRaw.current = raw;
  };
  const edit = (next: TaskInput) => {
    record.current = { ...record.current, task: next, revision: record.current.revision + 1 };
    setTask(next);
    notifyLeaveProtectionChanged(protectionId, token);
    try {
      persist();
      setError("");
    } catch (cause) {
      setError(`草稿尚未安全保留：${cause instanceof Error ? cause.message : "本地存储不可用"}`);
    }
  };
  const submit = (): Promise<void> => {
    if (lock.current) return flight.current ?? Promise.resolve();
    lock.current = true;
    setBusy(true);
    setError("");
    const work = (async () => {
      try {
        const pending = record.current.pending ?? {
          operationId: newId(),
          task: structuredClone(record.current.task),
          revision: record.current.revision,
          baseVersion: record.current.created?.version ?? null,
          state: "pending" as const,
        };
        const alreadyPending = record.current.pending;
        record.current = { ...record.current, pending };
        try {
          persist();
        } catch (cause) {
          if (!alreadyPending) record.current = { ...record.current, pending: null };
          throw cause;
        }
        if (pending.state === "pending") {
          const result =
            pending.baseVersion === null
              ? await client.createTask(storeGeneration, pending.task, pending.operationId)
              : await client.updateTask(storeGeneration, pending.task, pending.baseVersion, pending.operationId);
          if (result && result.operationId !== pending.operationId) throw new Error("原操作回执身份不匹配");
          if (!mounted.current) return;
          record.current.pending = { ...pending, state: "sync_pending" };
          persist();
          setPhase("sync_pending");
        }
        const snapshot = validateTaskWriteSnapshot(await client.getTaskWriteSnapshot(pending.task.id));
        if (!mounted.current) return;
        if (snapshot.task.id !== pending.task.id) throw new Error("权威任务身份不匹配");
        if (snapshot.version !== (pending.baseVersion ?? 0) + 1 || !sameAuthorityFields(snapshot.task, pending.task)) {
          record.current.pending = { ...pending, state: "conflict" };
          persist();
          throw new Error("原请求已提交，但权威字段另有变化；本地继续输入仍保留，请核对该同ID任务");
        }
        record.current = { ...record.current, created: snapshot };
        const unchanged = record.current.revision === pending.revision;
        if (unchanged) record.current.task = snapshot.task;
        persist();
        setCreated(true);
        setTask(record.current.task);
        await onSaved();
        if (!mounted.current) return;
        record.current = { ...record.current, pending: null };
        persist();
        setPhase("editing");
        if (unchanged && record.current.revision === pending.revision) {
          if (localStorage.getItem(key) !== expectedRaw.current) throw new Error("草稿实例已改变");
          localStorage.removeItem(key);
          expectedRaw.current = null;
          onClose();
        }
      } catch (cause) {
        if (mounted.current) {
          const problem = commandError(cause);
          if (
            record.current.pending?.state === "pending" &&
            ["validation_failed", "version_conflict", "target_inactive"].includes(problem.code)
          ) {
            record.current.pending = { ...record.current.pending, state: "explicit_failed" };
            try {
              persist();
            } catch {
              /* Keep both the input and prior durable request; no new dispatch. */
            }
          }
          setPhase(record.current.pending?.state ?? "editing");
          setError(`草稿和原操作已保留：${problem.detail || problem.code}；未确认时只能核对或重试原请求`);
        }
      } finally {
        lock.current = false;
        flight.current = null;
        if (mounted.current) setBusy(false);
      }
    })();
    flight.current = work;
    return work;
  };
  useEffect(() => {
    mounted.current = true;
    if (invalid.current) setError("草稿恢复记录异常；原记录已保留，未派发任何任务");
    return () => {
      mounted.current = false;
    };
  }, []);
  useEffect(
    () =>
      registerLeaveProtection({
        id: protectionId,
        instanceToken: token,
        shouldProtect: () =>
          Boolean(record.current.revision || record.current.pending || lock.current || invalid.current),
        revision: () => record.current.revision,
        request: (continueLeave, reason) => {
          void (async () => {
            try {
              if (flight.current) await flight.current;
              if (!mounted.current) return;
              persist();
              readNewTaskDraft(localStorage.getItem(key)!, storeGeneration);
              continueLeave();
            } catch (cause) {
              cancelProtectedLeave(reason);
              if (mounted.current)
                setError(`草稿未安全保留，已阻止离开：${cause instanceof Error ? cause.message : "本地存储不可用"}`);
            }
          })();
        },
      }),
    [storeGeneration],
  );
  const close = () => requestProtectedLeave(onClose, "close");
  const recoverInvalid = () => {
    try {
      if (initial.current?.raw !== null) localStorage.setItem(`${key}:invalid:${newId()}`, initial.current!.raw!);
      invalid.current = false;
      expectedRaw.current = localStorage.getItem(key);
      persist();
      setError("");
    } catch {
      invalid.current = true;
      setError("异常草稿副本未安全保留，仍未派发");
    }
  };
  const correctFailure = async () => {
    if (lock.current) return;
    lock.current = true;
    setBusy(true);
    const before = record.current;
    const promise = (async () => {
      try {
        const pending = record.current.pending;
        if (!pending || !["explicit_failed", "conflict"].includes(pending.state)) return;
        if (pending.baseVersion !== null || pending.state === "conflict") {
          const snapshot = validateTaskWriteSnapshot(await client.getTaskWriteSnapshot(pending.task.id));
          if (!mounted.current || snapshot.task.id !== pending.task.id) throw new Error("权威任务身份不匹配");
          record.current = { ...record.current, created: snapshot };
        }
        record.current = { ...record.current, pending: null };
        persist();
        setCreated(Boolean(record.current.created));
        setPhase("editing");
        setError("当前输入保持，已基于同ID最新版本继续编辑；仍需显式保存，不会另建任务");
      } catch (cause) {
        record.current = { ...record.current, created: before.created, pending: before.pending };
        if (mounted.current) setError(`核对未结束：${commandError(cause).detail}`);
      } finally {
        lock.current = false;
        flight.current = null;
        if (mounted.current) setBusy(false);
      }
    })();
    flight.current = promise;
    await promise;
  };
  return (
    <aside className="detail-panel" aria-label="新建任务面板">
      <div className="panel-header">
        <div>
          <h2>{created ? "继续编辑已创建任务" : "新建任务"}</h2>
        </div>
        <button type="button" aria-label="关闭新建任务" onClick={close}>
          ×
        </button>
      </div>
      <TaskFields value={task} references={references} onChange={edit} />
      {!validTimePlan(task.timePlan) ? (
        <p className="inline-error" role="alert">
          具体日期计划必须选择有效日期。
        </p>
      ) : null}
      {error ? (
        <p className="inline-error" role="alert">
          {error}
        </p>
      ) : null}
      {invalid.current ? (
        <button type="button" onClick={recoverInvalid}>
          保留异常记录并重新开始
        </button>
      ) : null}
      <div className="panel-actions">
        {["explicit_failed", "conflict"].includes(phase) ? (
          <button type="button" disabled={busy} onClick={() => void correctFailure()}>
            {phase === "conflict" ? "核对最新版本后继续编辑" : "纠正明确失败的请求"}
          </button>
        ) : (
          <button
            className="primary-action"
            type="button"
            disabled={busy || !task.title.trim() || !validTimePlan(task.timePlan)}
            onClick={() => void submit()}
          >
            {busy
              ? "处理中…"
              : phase === "sync_pending"
                ? "重新同步已提交任务"
                : phase === "pending"
                  ? "核对并重试原请求"
                  : created
                    ? "保存任务"
                    : "创建任务"}
          </button>
        )}
        <button type="button" onClick={close}>
          取消
        </button>
      </div>
    </aside>
  );
}

interface PendingSave {
  operationId: string;
  baseVersion: number;
  payload: DetailPayload;
}
interface FieldJournal {
  storeGeneration: string;
  operationId: string;
  taskId: string;
  baseVersion: number;
  frozenFields: TaskInput;
  editedFields: TaskInput;
  state: "editing" | "saving" | "result_unknown" | "sync_pending";
}
interface ReferenceJournal {
  storeGeneration: string;
  taskId: string;
  kind: ReferenceKind;
  categoryId: string;
  operationId: string;
  collectionVersion: number;
  position: number;
  name: string;
  normalizedName: string;
  editedFields: TaskInput;
  state: "saving" | "result_unknown" | "sync_pending";
}
type FieldSaveOutcome =
  | { kind: "none" }
  | { kind: "success"; version: number; confirmedAt: string; prefix: string }
  | { kind: "failed"; message: string }
  | { kind: "unknown"; message: string };
type FieldSaveMode = "clean" | "dirty" | "saving" | "failed" | "pending";
const fieldJournalKey = (taskId: string) => `workbench:task-field-recovery:${taskId}`;
const referenceJournalKey = (taskId: string) => `workbench:reference-create-recovery:${taskId}`;
const sameTaskFields = (left: TaskInput, right: TaskInput) =>
  left.id === right.id &&
  left.title === right.title &&
  left.status === right.status &&
  left.priority === right.priority &&
  left.timePlan.kind === right.timePlan.kind &&
  left.timePlan.date === right.timePlan.date &&
  left.nextAction === right.nextAction &&
  left.projectId === right.projectId &&
  left.areaId === right.areaId &&
  left.taskTypeId === right.taskTypeId;
// Mirror only the existing authority's title/nextAction trim + empty-to-null rules.
const authorityTrim = (value: string) => value.replace(/^\p{White_Space}+|\p{White_Space}+$/gu, "");
const normalizedTaskFields = (value: TaskInput): TaskInput => ({
  id: value.id,
  title: authorityTrim(value.title),
  status: value.status,
  priority: value.priority,
  timePlan: { kind: value.timePlan.kind, date: value.timePlan.date },
  nextAction: value.nextAction === null ? null : authorityTrim(value.nextAction) || null,
  projectId: value.projectId,
  areaId: value.areaId,
  taskTypeId: value.taskTypeId,
});
const sameAuthorityFields = (left: TaskInput, right: TaskInput) =>
  sameTaskFields(normalizedTaskFields(left), normalizedTaskFields(right));
type FieldCoordination = {
  token: symbol;
  journal: FieldJournal;
  phase: "pending" | "current" | "ack" | "settled" | "failed";
  snapshot?: { task: TaskInput; version: number };
};
const sameDetailPayload = (left: DetailPayload, right: DetailPayload) => JSON.stringify(left) === JSON.stringify(right);
const saveJournal = (key: string, value: object) => localStorage.setItem(key, JSON.stringify(value));
const readJournal = <T,>(key: string): T | null => {
  try {
    const raw = localStorage.getItem(key);
    return raw ? (JSON.parse(raw) as T) : null;
  } catch {
    return null;
  }
};
const pendingRecoveryTaskId = () => {
  const trash = listJournals<TrashMoveBinding>("trash.move.task")[0];
  if (trash?.binding.rootKind === "task") return trash.binding.rootId;
  for (let index = 0; index < localStorage.length; index += 1) {
    const key = localStorage.key(index);
    const prefix = key?.startsWith("workbench:task-field-recovery:")
      ? "workbench:task-field-recovery:"
      : key?.startsWith("workbench:reference-create-recovery:")
        ? "workbench:reference-create-recovery:"
        : null;
    if (key && prefix) return key.slice(prefix.length);
  }
  return null;
};

function DetailPanel({
  client,
  storeGeneration,
  task,
  references,
  onRefresh,
  onReferencesSnapshot,
  onClose,
  externalFeedback,
  onFieldSession,
  onFieldOperation,
  onTrashed,
  autoSaveDelayMs = null,
}: {
  autoSaveDelayMs?: number | null;
  /** Called once a move to the trash is committed, so the page can offer 「撤销」. */
  onTrashed?: (root: TrashedRoot) => void;
  client: WorkbenchClient;
  storeGeneration: string;
  task: PersistedTask;
  references: ReferenceData;
  onRefresh: () => Promise<void>;
  onReferencesSnapshot: (snapshot: ReferenceManagementSnapshot) => void;
  onClose: () => void;
  externalFeedback?: React.ReactNode;
  onFieldSession: (token: symbol, attached: boolean) => void;
  onFieldOperation: (event: FieldCoordination) => boolean;
}) {
  const fieldSession = useRef(Symbol("task-field-detail"));
  const fieldContext = useRef({ mounted: true, taskId: task.id, storeGeneration });
  fieldContext.current.taskId = task.id;
  fieldContext.current.storeGeneration = storeGeneration;
  useEffect(() => {
    fieldContext.current.mounted = true;
    onFieldSession(fieldSession.current, true);
    return () => {
      fieldContext.current.mounted = false;
      onFieldSession(fieldSession.current, false);
    };
  }, [task.id, storeGeneration]);
  const currentFieldRequest = (journal: FieldJournal) =>
    fieldContext.current.mounted &&
    fieldContext.current.taskId === journal.taskId &&
    fieldContext.current.storeGeneration === journal.storeGeneration;
  const coordinateField = (
    journal: FieldJournal,
    phase: FieldCoordination["phase"],
    snapshot?: FieldCoordination["snapshot"],
  ) => currentFieldRequest(journal) && onFieldOperation({ token: fieldSession.current, journal, phase, snapshot });
  const initialTask = taskInput(task);
  const [editedTask, setEditedTaskState] = useState(initialTask);
  const editedTaskRef = useRef(initialTask);
  const setEditedTask = (next: TaskInput | ((current: TaskInput) => TaskInput)) =>
    setEditedTaskState((current) => {
      const value = typeof next === "function" ? next(current) : next;
      editedTaskRef.current = value;
      return value;
    });
  const [baseline, setBaseline] = useState(initialTask);
  const [taskVersion, setTaskVersion] = useState(task.version);
  const [fieldPending, setFieldPending] = useState<FieldJournal | null>(null);
  const [fieldNotice, setFieldNotice] = useState("");
  const [fieldBusy, setFieldBusy] = useState(false);
  const [fieldConflict, setFieldConflict] = useState<FieldJournal | null>(null);
  const [fieldOutcome, setFieldOutcome] = useState<FieldSaveOutcome>({ kind: "none" });
  const fieldWriteLock = useRef(false);
  const [management, setManagement] = useState<ReferenceManagementSnapshot | null>(null);
  const [referencePending, setReferencePending] = useState<ReferenceJournal | null>(null);
  const [detail, setDetail] = useState<TaskDetail | null>(null);
  const [payload, setPayload] = useState<DetailPayload>({ notes: "", links: [] });
  const [draftId, setDraftId] = useState("");
  const [draftVersion, setDraftVersion] = useState<number | null>(null);
  const [detailBaseVersion, setDetailBaseVersion] = useState(0);
  const [pending, setPending] = useState<PendingSave | null>(null);
  const [draftDirty, setDraftDirty] = useState(false);
  const [detailNotice, setDetailNotice] = useState("");
  const [detailBusy, setDetailBusy] = useState(false);
  const payloadRef = useRef(payload);
  const payloadRevision = useRef(0);
  const draftVersionRef = useRef<number | null>(null);
  const detailBaseVersionRef = useRef(0);
  const draftIdRef = useRef("");
  const draftWriteQueue = useRef<Promise<void>>(Promise.resolve());
  const detailPendingRef = useRef<PendingSave | null>(null);
  const detailWriteLock = useRef(false);
  const baselineRef = useRef(baseline);
  const taskVersionRef = useRef(taskVersion);
  const autoSaveFailedKey = useRef<string | null>(null);
  /** Set while completing/archiving/trashing so a due autosave timer does not fire mid-action. */
  const autoSaveSuspended = useRef(false);
  const flushBeforeActionRef = useRef<() => Promise<boolean>>(async () => true);
  const fieldPendingRef = useRef<FieldJournal | null>(null);
  const fieldConflictRef = useRef<FieldJournal | null>(null);
  const referencePendingRef = useRef<ReferenceJournal | null>(null);
  const draftDirtyRef = useRef(false);
  const [leaveRequest, setLeaveRequest] = useState<{ continueLeave: () => void; reason: LeaveReason } | null>(null);
  const leaveRequestRef = useRef<{ continueLeave: () => void; reason: LeaveReason } | null>(null);
  const [leaveBusy, setLeaveBusy] = useState(false);
  const leaveWriteLock = useRef(false);
  const [leaveFailure, setLeaveFailure] = useState<{ code: string; message: string } | null>(null);
  const leaveAttempt = useRef(0);
  useEffect(
    () => () => {
      leaveAttempt.current += 1;
      leaveRequestRef.current = null;
    },
    [task.id, storeGeneration],
  );
  const leaveContentRevision = useRef(0);
  const leaveProtectionId = `task-detail:${task.id}`;
  const leaveInstanceToken = useRef({}).current;
  const [trashPending, setTrashPending] = useState<RecoveryJournalV1<TrashMoveBinding> | null>(null);
  const [trashNotice, setTrashNotice] = useState("");
  const [trashBusy, setTrashBusy] = useState(false);
  /** While completing/archiving/trashing/leaving, editing is locked so nothing typed meanwhile is lost on close. */
  const [acting, setActing] = useState(false);
  /** After a committed complete/archive/trash: refresh (a failed refresh must not keep the panel open and locked) and close only this panel. */
  const finishAndClose = async () => {
    await onRefresh().catch(() => undefined);
    if (fieldContext.current.mounted) onClose();
  };
  const [dangerConfirm, setDangerConfirm] = useState<"complete" | "archive" | "discard" | null>(null);
  const [notesOpen, setNotesOpen] = useState(false);
  const trashWriteLock = useRef(false);
  payloadRef.current = payload;
  draftVersionRef.current = draftVersion;
  detailBaseVersionRef.current = detailBaseVersion;
  draftIdRef.current = draftId;
  detailPendingRef.current = pending;
  baselineRef.current = baseline;
  taskVersionRef.current = taskVersion;
  fieldPendingRef.current = fieldPending;
  fieldConflictRef.current = fieldConflict;
  referencePendingRef.current = referencePending;
  draftDirtyRef.current = draftDirty;
  const fieldDirty = !sameTaskFields(editedTask, baseline);
  const fieldSaveMode: FieldSaveMode = fieldBusy
    ? "saving"
    : fieldPending
      ? "pending"
      : fieldDirty
        ? fieldOutcome.kind === "failed"
          ? "failed"
          : "dirty"
        : "clean";
  const fieldSaveLabel: Record<FieldSaveMode, string> = {
    clean: "任务信息无更改",
    dirty: "保存任务信息",
    saving: "正在保存任务信息…",
    failed: "重试保存任务信息",
    pending: "任务信息保存待确认",
  };
  const fieldStatusText =
    fieldSaveMode === "saving"
      ? "正在保存任务信息…"
      : fieldSaveMode === "pending"
        ? fieldOutcome.kind === "unknown"
          ? fieldOutcome.message
          : fieldNotice || "保存结果待确认；请先对账。"
        : fieldSaveMode === "failed"
          ? fieldOutcome.kind === "failed"
            ? fieldOutcome.message
            : "保存失败；当前更改仍保留。"
          : fieldSaveMode === "dirty"
            ? fieldNotice || "有未保存更改"
            : fieldSaveMode === "clean" && fieldOutcome.kind === "success"
              ? `${fieldOutcome.prefix} · 任务 v${fieldOutcome.version} · 本机确认 ${fieldOutcome.confirmedAt}`
              : fieldNotice || "无更改";
  const activeReferences: ReferenceData = management ? referenceDataFromManagement(management) : references;
  const fieldDisplayText =
    fieldSaveMode === "clean" && fieldOutcome.kind === "success" ? "任务信息：已保存" : `任务信息：${fieldStatusText}`;
  const detailSuccess = /^(对账确认)?详情 v\d+ 已保存$/.test(detailNotice);
  const detailDisplayText = detailBusy
    ? "备注与链接正在处理…"
    : pending
      ? `备注与链接：${detailNotice || "保存结果待确认；请核对原操作。"}`
      : detailSuccess
        ? draftDirty
          ? "备注与链接有未保存更改；上一版已保存"
          : "备注与链接已保存"
        : detailNotice
          ? `备注与链接：${detailNotice}`
          : draftDirty
            ? "备注与链接有未保存更改"
            : "备注与链接无更改";
  const applyManagementSnapshot = (snapshot: ReferenceManagementSnapshot) => {
    setManagement((current) => preferNewerManagementSnapshot(current, snapshot));
    onReferencesSnapshot(snapshot);
  };
  const grandfatheredProject = Boolean(
    editedTask.projectId &&
      editedTask.projectId === baseline.projectId &&
      management?.projects.some((item) => item.id === editedTask.projectId && item.archived),
  );
  const referencesValid =
    (!editedTask.projectId ||
      activeReferences.projects.some((item) => item.id === editedTask.projectId) ||
      grandfatheredProject) &&
    (!editedTask.areaId || activeReferences.areas.some((item) => item.id === editedTask.areaId)) &&
    (!editedTask.taskTypeId || activeReferences.taskTypes.some((item) => item.id === editedTask.taskTypeId));
  const fieldInputValid = Boolean(editedTask.title.trim() && validTimePlan(editedTask.timePlan) && referencesValid);
  const editTaskFields = (next: TaskInput) => {
    setEditedTask(next);
    if (!fieldPending) setFieldOutcome({ kind: "none" });
    if (!referencePending && !fieldConflict) setFieldNotice("");
    if (fieldPending) {
      const updated = { ...fieldPending, editedFields: next };
      saveJournal(fieldJournalKey(task.id), updated);
      setFieldPending(updated);
      fieldPendingRef.current = updated;
    } else if (fieldConflictRef.current) {
      const updated = { ...fieldConflictRef.current, editedFields: next };
      saveJournal(fieldJournalKey(task.id), updated);
      setFieldConflict(updated);
      fieldConflictRef.current = updated;
    } else {
      const recovery: FieldJournal = {
        storeGeneration,
        operationId: "",
        taskId: task.id,
        baseVersion: taskVersionRef.current,
        frozenFields: baselineRef.current,
        editedFields: next,
        state: "editing",
      };
      if (sameTaskFields(next, baselineRef.current)) localStorage.removeItem(fieldJournalKey(task.id));
      else saveJournal(fieldJournalKey(task.id), recovery);
    }
    if (referencePending) {
      const updated = { ...referencePending, editedFields: next };
      saveJournal(referenceJournalKey(task.id), updated);
      setReferencePending(updated);
      referencePendingRef.current = updated;
    }
    leaveContentRevision.current += 1;
    notifyLeaveProtectionChanged(leaveProtectionId, leaveInstanceToken);
  };

  useEffect(() => {
    if (fieldPending && !sameTaskFields(fieldPending.editedFields, editedTask)) {
      const updated = { ...fieldPending, editedFields: editedTask };
      saveJournal(fieldJournalKey(task.id), updated);
      setFieldPending(updated);
    }
    if (fieldConflict && !sameTaskFields(fieldConflict.editedFields, editedTask)) {
      const updated = { ...fieldConflict, editedFields: editedTask };
      saveJournal(fieldJournalKey(task.id), updated);
      setFieldConflict(updated);
      fieldConflictRef.current = updated;
    }
    if (referencePending && !sameTaskFields(referencePending.editedFields, editedTask)) {
      const updated = { ...referencePending, editedFields: editedTask };
      saveJournal(referenceJournalKey(task.id), updated);
      setReferencePending(updated);
    }
  }, [editedTask]);

  const loadDetail = async (preserve?: DetailPayload, preserveRevision?: number) => {
    const loaded = await client.getTaskDetail(task.id);
    const inputAdvanced = preserveRevision !== undefined && payloadRevision.current !== preserveRevision;
    const nextPayload = inputAdvanced
      ? payloadRef.current
      : (preserve ?? loaded.draft?.payload ?? { notes: loaded.notes, links: loaded.links });
    const nextDraftId = loaded.draft?.draftId ?? (draftIdRef.current || newId());
    const nextDraftVersion = loaded.draft?.version ?? null;
    const nextBaseVersion = loaded.draft?.baseVersion ?? loaded.version;
    setDetail(loaded);
    setPayload(nextPayload);
    payloadRef.current = nextPayload;
    setDraftId(nextDraftId);
    draftIdRef.current = nextDraftId;
    setDraftVersion(nextDraftVersion);
    draftVersionRef.current = nextDraftVersion;
    setDetailBaseVersion(nextBaseVersion);
    detailBaseVersionRef.current = nextBaseVersion;
    const loadedPending =
      loaded.draft?.pendingOperationId && loaded.draft.pendingPayload
        ? {
            operationId: loaded.draft.pendingOperationId,
            baseVersion: loaded.draft.baseVersion,
            payload: loaded.draft.pendingPayload,
          }
        : null;
    setPending(loadedPending);
    detailPendingRef.current = loadedPending;
    const keepDirty = Boolean(preserve) || inputAdvanced;
    setDraftDirty(keepDirty);
    draftDirtyRef.current = keepDirty;
    return loaded;
  };
  const syncTaskSnapshot = async (journal: FieldJournal, prefix = "已保存") => {
    try {
      const snapshot = validateTaskWriteSnapshot(await client.getTaskWriteSnapshot(task.id));
      if (!coordinateField(journal, "current")) return false;
      if (snapshot.task.id !== journal.taskId) throw { code: "invalid_response", detail: "权威任务快照身份未匹配" };
      if (snapshot.version !== journal.baseVersion + 1 || !sameAuthorityFields(snapshot.task, journal.frozenFields)) {
        if (!coordinateField(journal, "settled", snapshot)) return false;
        setBaseline(snapshot.task);
        baselineRef.current = snapshot.task;
        setTaskVersion(snapshot.version);
        taskVersionRef.current = snapshot.version;
        const conflict = {
          ...journal,
          operationId: "",
          editedFields: editedTaskRef.current,
          state: "editing" as const,
        };
        saveJournal(fieldJournalKey(task.id), conflict);
        setFieldPending(null);
        fieldPendingRef.current = null;
        setFieldConflict(conflict);
        fieldConflictRef.current = conflict;
        const message = "已提交，但权威任务另有变化；本地输入已保留，请核对最新版本。";
        setFieldNotice(message);
        setFieldOutcome({ kind: "failed", message });
        await onRefresh();
        return false;
      }
      if (!coordinateField(journal, "settled", snapshot)) return false;
      const submittedInputIsCurrent = sameTaskFields(editedTaskRef.current, journal.frozenFields);
      setBaseline(snapshot.task);
      baselineRef.current = snapshot.task;
      setTaskVersion(snapshot.version);
      taskVersionRef.current = snapshot.version;
      setEditedTask((current) => (sameTaskFields(current, journal.frozenFields) ? snapshot.task : current));
      if (submittedInputIsCurrent) localStorage.removeItem(fieldJournalKey(task.id));
      else
        saveJournal(fieldJournalKey(task.id), {
          ...journal,
          operationId: "",
          baseVersion: snapshot.version,
          frozenFields: snapshot.task,
          editedFields: editedTaskRef.current,
          state: "editing",
        });
      setFieldPending(null);
      fieldPendingRef.current = null;
      setFieldConflict(null);
      fieldConflictRef.current = null;
      setFieldNotice("");
      setFieldOutcome(
        submittedInputIsCurrent
          ? {
              kind: "success",
              version: snapshot.version,
              confirmedAt: new Date().toLocaleTimeString("zh-CN", { hour12: false }),
              prefix,
            }
          : { kind: "none" },
      );
      await onRefresh();
      return true;
    } catch (cause) {
      if (!coordinateField(journal, "current")) return false;
      const next = { ...journal, editedFields: editedTaskRef.current, state: "sync_pending" as const };
      saveJournal(fieldJournalKey(task.id), next);
      setFieldPending(next);
      const problem = commandError(cause);
      const message = `已提交，版本同步待重试：${problem.code}`;
      setFieldNotice(message);
      setFieldOutcome({ kind: "unknown", message });
      return false;
    }
  };
  const reconcileField = async (journal = fieldPending) => {
    if (!journal || fieldWriteLock.current) return;
    fieldWriteLock.current = true;
    setFieldBusy(true);
    if (!coordinateField(journal, "pending")) {
      fieldWriteLock.current = false;
      setFieldBusy(false);
      return;
    }
    try {
      const result = await client.reconcileTaskFieldOperation(
        journal.storeGeneration,
        journal.operationId,
        journal.frozenFields,
        journal.baseVersion,
      );
      if (!coordinateField(journal, "current")) return;
      if (result.operationId !== journal.operationId)
        throw { code: "invalid_response", detail: "原任务操作身份未匹配" };
      if (result.status === "committed") {
        if (coordinateField(journal, "ack")) await syncTaskSnapshot(journal, "对账确认已保存");
      } else if (result.status === "not_found") {
        const message = "权威层未找到原操作，只能使用原操作重试。";
        setFieldNotice(message);
        setFieldOutcome({ kind: "unknown", message });
      } else {
        coordinateField(journal, "failed");
        saveJournal(fieldJournalKey(task.id), {
          ...journal,
          operationId: "",
          editedFields: editedTaskRef.current,
          state: "editing",
        });
        setFieldPending(null);
        fieldPendingRef.current = null;
        const message = "操作绑定冲突，零写入；当前输入已保留。";
        setFieldNotice(message);
        setFieldOutcome({ kind: "failed", message });
      }
    } catch (cause) {
      if (!coordinateField(journal, "current")) return;
      const problem = commandError(cause);
      const message = `对账失败：${problem.code}：${problem.detail}`;
      setFieldNotice(message);
      setFieldOutcome({ kind: "unknown", message });
    } finally {
      fieldWriteLock.current = false;
      setFieldBusy(false);
    }
  };
  const saveTaskFields = async (after?: () => void, forced?: FieldJournal) => {
    if (fieldWriteLock.current || (!forced && (!fieldDirty || fieldPending || fieldConflictRef.current))) return;
    fieldWriteLock.current = true;
    const frozen = forced?.frozenFields ?? editedTaskRef.current;
    const journal: FieldJournal = forced ?? {
      storeGeneration,
      operationId: newId(),
      taskId: task.id,
      baseVersion: taskVersion,
      frozenFields: frozen,
      editedFields: frozen,
      state: "saving",
    };
    saveJournal(fieldJournalKey(task.id), journal);
    setFieldPending(journal);
    fieldPendingRef.current = journal;
    setFieldBusy(true);
    setFieldNotice("");
    setFieldOutcome({ kind: "none" });
    if (!coordinateField(journal, "pending")) {
      fieldWriteLock.current = false;
      setFieldBusy(false);
      return;
    }
    try {
      const result = await client.updateTask(
        journal.storeGeneration,
        journal.frozenFields,
        journal.baseVersion,
        journal.operationId,
      );
      if (!coordinateField(journal, "current")) return;
      if (result.operationId !== journal.operationId)
        throw { code: "invalid_response", detail: "任务保存ACK操作身份未匹配" };
      if (!coordinateField(journal, "ack")) return;
      if (await syncTaskSnapshot(journal)) after?.();
    } catch (cause) {
      if (!coordinateField(journal, "current")) return;
      const problem = commandError(cause);
      if (["transport_error", "worker_unavailable", "invalid_response"].includes(problem.code)) {
        const unknown = { ...journal, editedFields: editedTaskRef.current, state: "result_unknown" as const };
        const message = "保存结果待确认；请使用原操作对账或重试。";
        saveJournal(fieldJournalKey(task.id), unknown);
        setFieldPending(unknown);
        setFieldNotice(message);
        setFieldOutcome({ kind: "unknown", message });
      } else {
        coordinateField(journal, "failed");
        saveJournal(fieldJournalKey(task.id), {
          ...journal,
          operationId: "",
          editedFields: editedTaskRef.current,
          state: "editing",
        });
        setFieldPending(null);
        fieldPendingRef.current = null;
        const message =
          problem.code === "version_conflict"
            ? "版本冲突：另一处已更新任务；当前本地编辑已保留。"
            : `保存失败：${problem.code}：${problem.detail}`;
        setFieldNotice(message);
        setFieldOutcome({ kind: "failed", message });
      }
    } finally {
      fieldWriteLock.current = false;
      setFieldBusy(false);
    }
  };
  const saveRebasedTaskFields = () => {
    const conflict = fieldConflictRef.current;
    if (!conflict) return;
    const latest = editedTaskRef.current;
    const rebased: FieldJournal = {
      ...conflict,
      operationId: newId(),
      baseVersion: taskVersionRef.current,
      frozenFields: latest,
      editedFields: latest,
      state: "saving",
    };
    setFieldConflict(null);
    fieldConflictRef.current = null;
    void saveTaskFields(undefined, rebased);
  };

  const syncReference = async (journal: ReferenceJournal, supplied?: ReferenceManagementSnapshot) => {
    try {
      const snapshot = supplied ?? (await client.getManagementSnapshot());
      const items =
        journal.kind === "project" ? snapshot.projects : journal.kind === "area" ? snapshot.areas : snapshot.taskTypes;
      if (!items.some((item) => item.id === journal.categoryId && !item.archived))
        throw { code: "sync_pending", detail: "权威快照尚未返回新分类" };
      applyManagementSnapshot(snapshot);
      setEditedTask((current) => ({
        ...current,
        [journal.kind === "project" ? "projectId" : journal.kind === "area" ? "areaId" : "taskTypeId"]:
          journal.categoryId,
      }));
      localStorage.removeItem(referenceJournalKey(task.id));
      setReferencePending(null);
      setFieldNotice("已新建并选中，任务尚未保存。");
      return true;
    } catch (cause) {
      const next = { ...journal, editedFields: editedTaskRef.current, state: "sync_pending" as const };
      saveJournal(referenceJournalKey(task.id), next);
      setReferencePending(next);
      const problem = commandError(cause);
      setFieldNotice(`已提交，分类同步待重试：${problem.code}`);
      return false;
    }
  };
  const reconcileReference = async (journal = referencePending) => {
    if (!journal) return;
    setFieldBusy(true);
    try {
      if (journal.state === "sync_pending") {
        await syncReference(journal);
        return;
      }
      const result = await client.reconcileReferenceCreate(
        journal.storeGeneration,
        journal.operationId,
        journal.kind,
        journal.categoryId,
        journal.name,
        journal.position,
        journal.collectionVersion,
      );
      if (result.status === "committed") await syncReference(journal, result.snapshot ?? undefined);
      else if (result.status === "not_found") setFieldNotice("权威层未找到分类创建操作，只能用原 operation 重试。");
      else {
        localStorage.removeItem(referenceJournalKey(task.id));
        setReferencePending(null);
        setFieldNotice("分类创建 operation 绑定冲突，零写入；名称与任务草稿已保留。");
      }
    } catch (cause) {
      const problem = commandError(cause);
      setFieldNotice(`分类对账失败：${problem.code}：${problem.detail}`);
    } finally {
      setFieldBusy(false);
    }
  };
  const createReference = async (kind: ReferenceKind, name: string, forced?: ReferenceJournal): Promise<boolean> => {
    if (referencePending && !forced) {
      setFieldNotice("请先完成上一个分类创建的对账/同步。");
      return false;
    }
    const snapshot = management ?? (await client.getManagementSnapshot());
    applyManagementSnapshot(snapshot);
    const items = kind === "project" ? snapshot.projects : kind === "area" ? snapshot.areas : snapshot.taskTypes;
    const journal: ReferenceJournal = forced ?? {
      storeGeneration,
      taskId: task.id,
      kind,
      categoryId: newId(),
      operationId: newId(),
      collectionVersion:
        kind === "project"
          ? snapshot.projectCollectionVersion
          : kind === "area"
            ? snapshot.areaCollectionVersion
            : snapshot.taskTypeCollectionVersion,
      position: items.filter((item) => !item.archived).length,
      name,
      normalizedName: name.trim().normalize("NFKC").toLocaleLowerCase(),
      editedFields: editedTaskRef.current,
      state: "saving",
    };
    saveJournal(referenceJournalKey(task.id), journal);
    setReferencePending(journal);
    setFieldNotice(`正在${referenceCopy[kind].create}…`);
    try {
      await client.createReference(
        journal.storeGeneration,
        journal.kind,
        journal.categoryId,
        journal.name,
        journal.position,
        journal.collectionVersion,
        journal.operationId,
      );
      return await syncReference(journal);
    } catch (cause) {
      const problem = commandError(cause);
      if (["transport_error", "worker_unavailable"].includes(problem.code)) {
        const unknown = { ...journal, state: "result_unknown" as const };
        saveJournal(referenceJournalKey(task.id), unknown);
        setReferencePending(unknown);
        setFieldNotice("分类创建结果待确认，必须使用原 operation 对账/重试。");
      } else {
        localStorage.removeItem(referenceJournalKey(task.id));
        setReferencePending(null);
        setFieldNotice(`新建失败：${problem.code}：${problem.detail}；任务草稿未改变。`);
      }
      return false;
    }
  };

  const finishTrash = async (journal: RecoveryJournalV1<TrashMoveBinding>, trashedVersion?: number | null) => {
    removeJournal(journal.operationId);
    setTrashPending(null);
    onTrashed?.({
      rootKind: "task",
      id: journal.binding.rootId,
      title: editedTaskRef.current.title.trim() || task.title,
      // The move bumps the version by one; the receipt path has no result, so derive it.
      trashedVersion: trashedVersion ?? journal.binding.objectVersion + 1,
    });
    await finishAndClose();
  };
  const handleTrashResult = async (journal: RecoveryJournalV1<TrashMoveBinding>, result: TrashCommandResult) => {
    if (result.outcome === "committed") {
      await finishTrash(journal, result.objectVersion);
      return;
    }
    if (result.outcome === "explicit_failed") {
      removeJournal(journal.operationId);
      setTrashPending(null);
      setActing(false);
      setTrashNotice(trashFailureText(result.errorCode));
      return;
    }
    const unknown = writeJournal(
      "trash.move.task",
      journal.operationId,
      journal.storeGeneration,
      journal.binding,
      "result_unknown",
    );
    setTrashPending(unknown);
    setTrashNotice("移入结果待确认；只能对账或使用原操作重试。");
  };
  const moveTaskToTrash = async (forced?: RecoveryJournalV1<TrashMoveBinding>) => {
    if (trashWriteLock.current) return;
    setDangerConfirm(null);
    trashWriteLock.current = true;
    setTrashBusy(true);
    setTrashNotice("");
    if (!forced) setActing(true);
    if (!forced && !(await flushBeforeActionRef.current().catch(() => false))) {
      autoSaveSuspended.current = false;
      trashWriteLock.current = false;
      setActing(false);
      setTrashBusy(false);
      return;
    }
    const binding: TrashMoveBinding = forced?.binding ?? {
      rootKind: "task",
      rootId: task.id,
      objectVersion: taskVersionRef.current,
    };
    const journal = forced ?? writeJournal("trash.move.task", newId(), storeGeneration, binding);
    setTrashPending(journal);
    try {
      await handleTrashResult(
        journal,
        await client.moveTaskToTrash(journal.storeGeneration, binding, journal.operationId),
      );
    } catch (cause) {
      const problem = commandError(cause);
      if (["transport_error", "worker_unavailable", "storage_unavailable"].includes(problem.code)) {
        const unknown = writeJournal(
          "trash.move.task",
          journal.operationId,
          journal.storeGeneration,
          binding,
          "result_unknown",
        );
        setTrashPending(unknown);
        setTrashNotice("移入结果待确认；只能对账或使用原操作重试。");
      } else {
        removeJournal(journal.operationId);
        setTrashPending(null);
        setActing(false);
        setTrashNotice(trashFailureText(problem.code));
      }
    } finally {
      autoSaveSuspended.current = false;
      trashWriteLock.current = false;
      setTrashBusy(false);
    }
  };
  const requestTaskTrash = () => {
    if (trashBusy || trashPending || trashWriteLock.current) return;
    if (fieldPending || referencePending) {
      setDangerConfirm(null);
      setTrashNotice("上一次保存还没完成，请稍后再试。");
      return;
    }
    setTrashNotice("");
    void moveTaskToTrash();
  };
  const reconcileTrash = async (journal = trashPending) => {
    if (!journal || trashWriteLock.current) return;
    trashWriteLock.current = true;
    setTrashBusy(true);
    try {
      const receipt = await client.getTrashOperation(journal.operationId);
      if (receipt?.outcome === "committed") await finishTrash(journal);
      else if (receipt?.outcome === "explicit_failed") {
        removeJournal(journal.operationId);
        setTrashPending(null);
        setActing(false);
        setTrashNotice("没能移入回收站，任务还在原处。");
      } else {
        setTrashPending(journal);
        setTrashNotice(
          receipt ? "原操作仍处于 prepared；可使用原操作重试。" : "权威层未找到原操作；可使用原操作重试。",
        );
      }
    } catch (cause) {
      const problem = commandError(cause);
      setTrashNotice(`对账失败：${problem.code}；原操作仍保留。`);
    } finally {
      trashWriteLock.current = false;
      setTrashBusy(false);
    }
  };

  useEffect(() => {
    void Promise.all([loadDetail(), client.getManagementSnapshot().then(applyManagementSnapshot)]).catch((cause) => {
      const problem = commandError(cause);
      setDetailNotice(`加载失败：${problem.code} · ${problem.detail}`);
    });
    const recoveredField = readJournal<FieldJournal>(fieldJournalKey(task.id));
    if (recoveredField?.storeGeneration === storeGeneration) {
      setEditedTask(recoveredField.editedFields);
      if (recoveredField.state === "editing") {
        if (recoveredField.baseVersion === task.version) setFieldNotice("已恢复上次未保存的任务字段");
        else {
          setFieldConflict(recoveredField);
          fieldConflictRef.current = recoveredField;
          setFieldNotice("检测到外部版本变化；已保留本地任务字段，请核对后保存");
        }
      } else {
        const message = "已恢复未决的任务字段保存，正在对账…";
        setFieldPending(recoveredField);
        fieldPendingRef.current = recoveredField;
        setFieldNotice(message);
        setFieldOutcome({ kind: "unknown", message });
        void reconcileField(recoveredField);
      }
    }
    const recoveredReference = readJournal<ReferenceJournal>(referenceJournalKey(task.id));
    if (recoveredReference?.storeGeneration === storeGeneration) {
      setEditedTask(recoveredReference.editedFields);
      setReferencePending(recoveredReference);
      referencePendingRef.current = recoveredReference;
      setFieldNotice("已恢复未决的分类创建，正在对账/同步…");
      void reconcileReference(recoveredReference);
    }
    const recoveredTrash = listJournals<TrashMoveBinding>("trash.move.task").find(
      (item) =>
        item.storeGeneration === storeGeneration && item.binding.rootKind === "task" && item.binding.rootId === task.id,
    );
    if (recoveredTrash) {
      setTrashPending(recoveredTrash);
      setTrashNotice("已恢复未决的移入回收站操作，正在对账…");
      void reconcileTrash(recoveredTrash);
    }
  }, [task.id, storeGeneration]);

  useEffect(() => {
    if (payload.notes) setNotesOpen(true);
  }, [payload.notes]);
  const persistDraftSnapshot = (snapshot: DetailPayload, revision: number) => {
    const run = async () => {
      if (!detail && !draftIdRef.current) return;
      const expected = draftVersionRef.current;
      await client.saveDraft(
        storeGeneration,
        task.id,
        detailBaseVersionRef.current,
        draftIdRef.current,
        expected,
        snapshot,
      );
      const next = (expected ?? 0) + 1;
      setDraftVersion(next);
      draftVersionRef.current = next;
      if (payloadRevision.current === revision && sameDetailPayload(payloadRef.current, snapshot)) {
        setDraftDirty(false);
        draftDirtyRef.current = false;
        setDetailNotice("修改已暂存，还没正式保存");
      }
    };
    const queued = draftWriteQueue.current.then(run, run);
    draftWriteQueue.current = queued.then(
      () => undefined,
      () => undefined,
    );
    return queued.then(() => draftVersionRef.current);
  };
  const persistDraft = async () => {
    if (!draftDirtyRef.current && draftVersionRef.current !== null) return draftVersionRef.current;
    const snapshot = payloadRef.current;
    const revision = payloadRevision.current;
    return persistDraftSnapshot(snapshot, revision);
  };
  const mutatePayload = (next: DetailPayload) => {
    payloadRevision.current += 1;
    leaveContentRevision.current += 1;
    payloadRef.current = next;
    setPayload(next);
    setDraftDirty(true);
    draftDirtyRef.current = true;
    notifyLeaveProtectionChanged(leaveProtectionId, leaveInstanceToken);
    setDetailNotice("有未提交草稿");
  };
  const safely = async (work: () => Promise<void>) => {
    setDetailBusy(true);
    setDetailNotice("");
    try {
      await work();
    } catch (cause) {
      setDetailNotice(`操作失败：${friendlyFailure(cause)}`);
    } finally {
      setDetailBusy(false);
    }
  };
  const setProgress = (status: "todo" | "in_progress") => {
    if (fieldConflictRef.current) {
      setFieldNotice("外部版本冲突尚未显式重基线，状态切换不会写入。");
      return;
    }
    const next = { ...editedTaskRef.current, status };
    setEditedTask(next);
    void saveTaskFields(undefined, {
      storeGeneration,
      operationId: newId(),
      taskId: task.id,
      baseVersion: taskVersion,
      frozenFields: next,
      editedFields: next,
      state: "saving",
    });
  };
  const lifecycle = (kind: "complete" | "archive", confirmed = false) => {
    if (fieldPending || referencePending) {
      setDangerConfirm(null);
      setFieldNotice("上一次保存还没完成，请稍后再试。");
      return;
    }
    if ((draftVersion !== null || draftDirty) && !confirmed) {
      setDangerConfirm(kind);
      return;
    }
    setDangerConfirm(null);
    setActing(true);
    void safely(async () => {
      try {
        if (!(await flushBeforeActionRef.current())) {
          setActing(false);
          return;
        }
        if (kind === "complete") await client.completeTask(storeGeneration, task.id, taskVersionRef.current);
        else await client.archiveTask(storeGeneration, task.id, taskVersionRef.current);
      } catch (cause) {
        setActing(false);
        throw cause;
      } finally {
        autoSaveSuspended.current = false;
      }
      await finishAndClose();
    });
  };
  const preserveLaterDetailEdits = async (submitted: DetailPayload) => {
    const latest = payloadRef.current;
    const revision = payloadRevision.current;
    const hasLater = !sameDetailPayload(latest, submitted);
    await loadDetail(hasLater ? latest : undefined, revision);
    while (draftDirtyRef.current) await persistDraft();
  };
  const saveDetail = () => {
    if (detailWriteLock.current) return;
    detailWriteLock.current = true;
    void safely(async () => {
      if (!detail) return;
      const currentPending = detailPendingRef.current;
      const operationId = currentPending?.operationId ?? newId();
      const operationPayload = currentPending?.payload ?? payloadRef.current;
      const operationBase = currentPending?.baseVersion ?? detailBaseVersionRef.current;
      const operationRevision = payloadRevision.current;
      const expected = currentPending
        ? draftVersionRef.current
        : await persistDraftSnapshot(operationPayload, operationRevision);
      if (expected === null) return;
      const nextPending = { operationId, baseVersion: operationBase, payload: operationPayload };
      setPending(nextPending);
      detailPendingRef.current = nextPending;
      try {
        const result = await client.saveDetail(
          storeGeneration,
          task.id,
          operationBase,
          draftIdRef.current,
          expected,
          operationId,
          operationPayload,
        );
        if (result.status === "committed") {
          setDetailNotice(`详情 v${result.detailVersion} 已保存`);
          setPending(null);
          detailPendingRef.current = null;
          await preserveLaterDetailEdits(operationPayload);
        } else if (result.status === "explicit_failed") {
          setDetailNotice("保存冲突：任务刚在别处被改过，没有覆盖；你的修改已暂存");
          setPending(null);
          detailPendingRef.current = null;
          await preserveLaterDetailEdits(operationPayload);
        } else setDetailNotice("保存结果未知，请先重新对账；不可创建新保存操作");
      } catch (cause) {
        const problem = commandError(cause);
        if (["transport_error", "worker_unavailable"].includes(problem.code))
          setDetailNotice("保存结果未知，请使用原操作重新对账或重试");
        else {
          // A definite rejection (not a storage hiccup): nothing was committed, so unfreeze the input.
          if (problem.code !== "storage_unavailable") {
            setPending(null);
            detailPendingRef.current = null;
          }
          throw cause;
        }
      }
    }).finally(() => {
      detailWriteLock.current = false;
    });
  };
  const reconcile = () => {
    const frozen = detailPendingRef.current;
    if (!frozen || detailWriteLock.current) return;
    detailWriteLock.current = true;
    void safely(async () => {
      const result = await client.reconcileDetail(
        task.id,
        frozen.baseVersion,
        draftIdRef.current,
        frozen.operationId,
        frozen.payload,
      );
      if (result.status === "committed") {
        setDetailNotice(`对账确认详情 v${result.detailVersion} 已保存`);
        setPending(null);
        detailPendingRef.current = null;
        await preserveLaterDetailEdits(frozen.payload);
      } else if (result.status === "explicit_failed") {
        setDetailNotice("对账确认保存失败；草稿仍保留");
        setPending(null);
        detailPendingRef.current = null;
        await preserveLaterDetailEdits(frozen.payload);
      } else if (result.status === "not_found") setDetailNotice("权威层确认未找到该操作；可使用原操作重试");
      else setDetailNotice("操作仍在 prepared 状态；可使用原操作重试");
    }).finally(() => {
      detailWriteLock.current = false;
    });
  };
  const rebase = () =>
    safely(async () => {
      if (!detail || draftVersion === null) return;
      await client.rebaseDraft(storeGeneration, draftId, draftVersion, detail.version);
      setDetailBaseVersion(detail.version);
      detailBaseVersionRef.current = detail.version;
      setDraftVersion(draftVersion + 1);
      draftVersionRef.current = draftVersion + 1;
      setPending(null);
      detailPendingRef.current = null;
      autoSaveFailedKey.current = null;
      setDetailNotice("已基于最新内容重新对齐，会自动再保存");
    });
  const discard = (confirmed = false) => {
    if (!fieldDirty && draftVersion === null && !draftDirty) return;
    if (!confirmed) {
      setDangerConfirm("discard");
      return;
    }
    setDangerConfirm(null);
    if (fieldDirty) {
      setEditedTask(baselineRef.current);
      localStorage.removeItem(fieldJournalKey(task.id));
      setFieldNotice("");
      setFieldOutcome({ kind: "none" });
    }
    if (draftVersion !== null)
      void safely(async () => {
        await client.discardDraft(storeGeneration, draftId, draftVersion);
        setPending(null);
        detailPendingRef.current = null;
        await loadDetail();
        setDetailNotice("已放弃修改");
      });
    else if (draftDirty && detail) {
      const saved = { notes: detail.notes, links: detail.links };
      payloadRevision.current += 1;
      payloadRef.current = saved;
      setPayload(saved);
      setDraftDirty(false);
      draftDirtyRef.current = false;
      setDetailNotice("");
    }
    leaveContentRevision.current += 1;
    notifyLeaveProtectionChanged(leaveProtectionId, leaveInstanceToken);
  };
  const copyDraft = () =>
    safely(async () => {
      if (!navigator.clipboard) throw { code: "clipboard_unavailable", detail: "当前环境不支持剪贴板" };
      await navigator.clipboard.writeText(JSON.stringify(payload, null, 2));
      setDetailNotice("草稿内容已复制");
    });
  const persistFieldRecovery = () => {
    const current = editedTaskRef.current;
    if (sameTaskFields(current, baselineRef.current)) return;
    const existing = fieldPendingRef.current ?? fieldConflictRef.current;
    saveJournal(
      fieldJournalKey(task.id),
      existing
        ? { ...existing, editedFields: current }
        : {
            storeGeneration,
            operationId: "",
            taskId: task.id,
            baseVersion: taskVersionRef.current,
            frozenFields: baselineRef.current,
            editedFields: current,
            state: "editing",
          },
    );
  };
  const flushForLeave = async () => {
    if (
      fieldWriteLock.current ||
      detailWriteLock.current ||
      fieldPendingRef.current ||
      referencePendingRef.current ||
      detailPendingRef.current
    )
      throw { code: "save_in_progress", detail: "仍有保存或对账未完成，请完成后重试离开" };
    persistFieldRecovery();
    while (draftDirtyRef.current) await persistDraft();
  };
  useEffect(() => {
    if (
      leaveFailure?.code === "save_in_progress" &&
      !fieldBusy &&
      !detailBusy &&
      !fieldWriteLock.current &&
      !detailWriteLock.current &&
      !fieldPendingRef.current &&
      !referencePendingRef.current &&
      !detailPendingRef.current
    )
      setLeaveFailure(null);
  }, [leaveFailure, fieldBusy, detailBusy, fieldPending, referencePending, pending]);
  const cancelLeave = () => {
    const request = leaveRequestRef.current;
    leaveAttempt.current += 1;
    leaveRequestRef.current = null;
    setLeaveRequest(null);
    setLeaveFailure((failure) => (failure?.code === "save_in_progress" ? null : failure));
    setLeaveBusy(false);
    if (request) cancelProtectedLeave(request.reason);
  };
  const attemptLeave = (request: { continueLeave: () => void; reason: LeaveReason }) => {
    leaveRequestRef.current = request;
    setLeaveRequest(request);
    if (leaveWriteLock.current) return;
    const attempt = ++leaveAttempt.current;
    const context = { taskId: task.id, storeGeneration };
    const current = () =>
      fieldContext.current.mounted &&
      fieldContext.current.taskId === context.taskId &&
      fieldContext.current.storeGeneration === context.storeGeneration &&
      leaveAttempt.current === attempt;
    leaveWriteLock.current = true;
    setLeaveFailure(null);
    setLeaveBusy(true);
    void flushForLeave()
      .then(() => {
        if (!current()) return;
        const latest = leaveRequestRef.current;
        leaveRequestRef.current = null;
        setLeaveRequest(null);
        setLeaveFailure(null);
        latest?.continueLeave();
      })
      .catch((cause) => {
        if (!current()) return;
        const problem = commandError(cause);
        setLeaveFailure({
          code: problem.code,
          message:
            problem.code === "save_in_progress"
              ? "保存或对账尚未完成，暂不能离开；请完成后重试（save_in_progress）。"
              : `草稿持久失败，已阻止离开：${problem.code}：${problem.detail}`,
        });
      })
      .finally(() => {
        leaveWriteLock.current = false;
        if (current()) setLeaveBusy(false);
      });
  };
  useEffect(
    () =>
      registerLeaveProtection({
        id: leaveProtectionId,
        instanceToken: leaveInstanceToken,
        shouldProtect: () =>
          !sameTaskFields(editedTaskRef.current, baselineRef.current) ||
          draftDirtyRef.current ||
          fieldWriteLock.current ||
          detailWriteLock.current ||
          Boolean(fieldPendingRef.current) ||
          Boolean(referencePendingRef.current) ||
          Boolean(detailPendingRef.current),
        revision: () => leaveContentRevision.current,
        request: (continueLeave, reason) => attemptLeave({ continueLeave, reason }),
      }),
    [task.id, storeGeneration],
  );
  const confirmLeave = () => {
    if (leaveRequest) attemptLeave(leaveRequest);
  };
  const close = () => {
    requestProtectedLeave(onClose, "close");
  };
  const detailUncommitted = draftDirty || draftVersion !== null;
  const detailRebaseNeeded = Boolean(detail && detailBaseVersion !== detail.version && !pending);
  const saveBusy = fieldBusy || detailBusy;
  const saveBlocked = Boolean(fieldPending || fieldConflict || referencePending || pending);
  const hasChanges = fieldDirty || detailUncommitted;
  const canSave =
    !saveBusy &&
    !saveBlocked &&
    hasChanges &&
    (!fieldDirty || fieldInputValid) &&
    (!detailUncommitted || Boolean(detail));
  const fieldProblem =
    fieldSaveMode === "failed" || fieldSaveMode === "pending"
      ? fieldStatusText
      : fieldConflict
        ? fieldNotice || "检测到外部版本变化，请核对后保存"
        : "";
  const detailProblem = pending
    ? detailNotice || "保存结果待确认；请核对原操作。"
    : /失败|冲突|未知/.test(detailNotice) || /^[a-z_]+：/.test(detailNotice)
      ? detailNotice
      : "";
  const saveMode: FieldSaveMode = saveBusy
    ? "saving"
    : fieldPending || pending
      ? "pending"
      : fieldProblem || detailProblem
        ? "failed"
        : hasChanges
          ? "dirty"
          : "clean";
  const saveStatusParts: Array<[string, string]> =
    saveMode === "saving"
      ? [["", "正在保存…"]]
      : saveMode === "pending" || saveMode === "failed"
        ? [
            fieldProblem
              ? ["任务信息：", fieldProblem]
              : fieldOutcome.kind === "success"
                ? ["", "任务信息已保存"]
                : null,
            detailProblem ? ["备注与链接：", detailProblem] : detailSuccess ? ["", "备注与链接已保存"] : null,
          ].filter((part): part is [string, string] => part !== null)
        : saveMode === "dirty"
          ? [["", fieldDirty ? fieldStatusText : "有未保存更改"]]
          : [["", fieldOutcome.kind === "success" ? fieldStatusText : detailSuccess ? "已保存" : "无更改"]];
  const autoSave = autoSaveDelayMs !== null;
  const autoSaveWaiting = autoSave && saveMode === "dirty" && canSave;
  const autoSaveStatus: Array<[string, string]> =
    saveMode === "saving" || autoSaveWaiting
      ? [["", "正在保存…"]]
      : saveMode === "dirty"
        ? [["", fieldDirty && !fieldInputValid ? "有必填项没填好，修改暂未保存" : fieldStatusText]]
        : saveMode === "clean"
          ? fieldOutcome.kind === "success" || detailSuccess
            ? [["", "已保存"]]
            : []
          : saveStatusParts;
  const visibleStatus = autoSave ? autoSaveStatus : saveStatusParts;
  const showSaveButton = !autoSave || (saveMode === "failed" && hasChanges && !saveBlocked);
  const saveLabel =
    saveMode === "saving"
      ? "正在保存…"
      : saveMode === "pending"
        ? "保存待确认"
        : saveMode === "failed" && hasChanges && !saveBlocked
          ? "重试保存"
          : "保存任务";
  const showDiscard = !autoSave && hasChanges && !saveBusy && !saveBlocked;
  const saveBarEmpty =
    autoSave &&
    visibleStatus.length === 0 &&
    !showSaveButton &&
    !saveBlocked &&
    !detailRebaseNeeded &&
    !leaveFailure &&
    !leaveRequest &&
    dangerConfirm !== "discard";
  const dangerConfirmNode = dangerConfirm ? (
    <DangerConfirm
      label="确认危险操作"
      title={
        dangerConfirm === "discard"
          ? "确认放弃未保存的修改？"
          : `确认${dangerConfirm === "complete" ? "完成" : "归档"}这条任务？`
      }
      detail={
        dangerConfirm === "discard" ? "任务信息和备注都会回到上次保存的版本。" : "备注里还没保存的修改会先保留下来。"
      }
      confirmLabel={
        dangerConfirm === "discard" ? "确认放弃修改" : `确认${dangerConfirm === "complete" ? "完成" : "归档"}`
      }
      busy={trashBusy || detailBusy}
      onCancel={() => setDangerConfirm(null)}
      onConfirm={() => {
        if (dangerConfirm === "discard") discard(true);
        else lifecycle(dangerConfirm, true);
      }}
    />
  ) : null;
  const saveAll = () => {
    if (!canSave) return;
    const saveNotes = detailUncommitted;
    if (fieldDirty) void saveTaskFields(saveNotes ? () => saveDetail() : undefined);
    else if (saveNotes) saveDetail();
  };
  const saveAllRef = useRef(saveAll);
  saveAllRef.current = saveAll;
  // A failed save is not retried automatically until the input changes (the retry button stays available).
  const autoSaveKey = JSON.stringify([editedTask, payload]);
  useEffect(() => {
    if (saveMode === "failed" || saveMode === "pending") autoSaveFailedKey.current = autoSaveKey;
    else if (saveMode === "clean") autoSaveFailedKey.current = null;
  }, [saveMode]);
  useEffect(() => {
    // Read the ref here (not during render): the effect above may have just recorded this input as failed.
    if (autoSaveDelayMs === null || !canSave || trashBusy || trashPending || autoSaveFailedKey.current === autoSaveKey)
      return;
    const timer = window.setTimeout(() => {
      if (!autoSaveSuspended.current) saveAllRef.current();
    }, autoSaveDelayMs);
    return () => window.clearTimeout(timer);
  }, [autoSaveDelayMs, canSave, autoSaveKey, saveMode, draftVersion, trashBusy, trashPending]);
  /** Before complete/archive/trash: wait for saves in flight, save edited fields, keep note edits as a draft. */
  const flushBeforeAction = async () => {
    autoSaveSuspended.current = true;
    for (let i = 0; (fieldWriteLock.current || detailWriteLock.current) && i < 300; i++)
      await new Promise((resolve) => setTimeout(resolve, 20));
    const unsettled = () =>
      fieldWriteLock.current ||
      detailWriteLock.current ||
      fieldPendingRef.current ||
      referencePendingRef.current ||
      detailPendingRef.current ||
      fieldConflictRef.current;
    if (unsettled()) {
      setFieldNotice("上一次保存还没完成，请稍后再试。");
      return false;
    }
    if (!sameTaskFields(editedTaskRef.current, baselineRef.current)) {
      if (!editedTaskRef.current.title.trim() || !validTimePlan(editedTaskRef.current.timePlan)) {
        setFieldNotice("有必填项没填好，先填好再操作。");
        return false;
      }
      await saveTaskFields();
      if (unsettled() || !sameTaskFields(editedTaskRef.current, baselineRef.current)) {
        setFieldNotice((current) => current || "任务信息还没保存好，请稍后再试。");
        return false;
      }
    }
    for (let attempt = 0; draftDirtyRef.current && attempt < 3; attempt++) await persistDraft();
    if (draftDirtyRef.current) {
      setDetailNotice("操作失败：备注没能暂存，请稍后再试");
      return false;
    }
    return true;
  };
  flushBeforeActionRef.current = flushBeforeAction;
  return (
    <aside className="detail-panel" aria-label={`${task.title} 详情面板`}>
      <div className="panel-header">
        <div className="panel-title">
          <input
            className="panel-title-input"
            aria-label="任务标题"
            value={editedTask.title}
            disabled={acting}
            onChange={(event) => editTaskFields({ ...editedTask, title: event.target.value })}
          />
        </div>
        <button type="button" aria-label="关闭任务详情" onClick={close}>
          ×
        </button>
      </div>
      <section className="panel-section" inert={acting || undefined}>
        {externalFeedback}
        <TaskFields
          value={editedTask}
          references={activeReferences}
          original={baseline}
          management={management}
          onChange={editTaskFields}
          displayStatus={
            editedTask.status === "in_progress" || editedTask.status === "todo" ? editedTask.status : baseline.status
          }
          onCreateReference={createReference}
          hideTitle
          onProgress={setProgress}
          progressDisabled={fieldBusy || Boolean(fieldPending) || Boolean(referencePending)}
          collapseEmptyNextAction
        />
      </section>
      <section className="panel-section" inert={acting || undefined}>
        {payload.notes || notesOpen ? (
          <label>
            备注
            <textarea
              aria-label="详情备注"
              rows={8}
              autoFocus={notesOpen && !payload.notes}
              value={payload.notes}
              onChange={(event) => mutatePayload({ ...payload, notes: event.target.value })}
            />
          </label>
        ) : (
          <button type="button" className="add-line" onClick={() => setNotesOpen(true)}>
            ＋ 备注
          </button>
        )}
        <div className="links-editor">
          {payload.links.map((link, index) => (
            <div className="link-row" key={link.id}>
              <input
                aria-label={`链接 ${index + 1} 名称`}
                placeholder="名称（可选）"
                value={link.label ?? ""}
                onChange={(event) =>
                  mutatePayload({
                    ...payload,
                    links: payload.links.map((item) =>
                      item.id === link.id ? { ...item, label: event.target.value || null } : item,
                    ),
                  })
                }
              />
              <input
                aria-label={`链接 ${index + 1} 地址`}
                placeholder="https://"
                value={link.url}
                onChange={(event) =>
                  mutatePayload({
                    ...payload,
                    links: payload.links.map((item) =>
                      item.id === link.id ? { ...item, url: event.target.value } : item,
                    ),
                  })
                }
              />
              <button
                type="button"
                aria-label={`移除链接 ${index + 1}`}
                onClick={() =>
                  mutatePayload({ ...payload, links: payload.links.filter((item) => item.id !== link.id) })
                }
              >
                移除
              </button>
            </div>
          ))}
        </div>
        <button
          type="button"
          className="add-line"
          onClick={() =>
            mutatePayload({ ...payload, links: [...payload.links, { id: newId(), label: null, url: "" }] })
          }
        >
          ＋ 链接
        </button>
      </section>
      <section className="panel-section detail-lifecycle">
        <div className="panel-actions compact">
          <button type="button" onClick={() => lifecycle("complete")} disabled={fieldBusy || detailBusy || acting}>
            完成
          </button>
          <button
            className="danger-action"
            type="button"
            onClick={requestTaskTrash}
            disabled={trashBusy || Boolean(trashPending)}
          >
            {trashBusy ? "正在移入…" : "移入回收站"}
          </button>
          {trashPending ? (
            <>
              <button type="button" onClick={() => void reconcileTrash()} disabled={trashBusy}>
                对账移入操作
              </button>
              <button type="button" onClick={() => void moveTaskToTrash(trashPending)} disabled={trashBusy}>
                使用原操作重试移入
              </button>
            </>
          ) : null}
        </div>
        {dangerConfirm !== "discard" ? dangerConfirmNode : null}
        {trashNotice ? (
          <p className="save-notice warning" role="status">
            {trashNotice}
          </p>
        ) : null}
      </section>
      <div className="detail-save-bar" role="group" aria-label="保存任务" hidden={saveBarEmpty}>
        <p
          id={`task-save-status-${task.id}`}
          className={`save-notice save-state-${saveMode} ${saveMode === "failed" || saveMode === "pending" ? "warning" : ""}`}
          role={saveMode === "failed" ? "alert" : "status"}
        >
          {visibleStatus.map(([label, text], index) => (
            <span key={index} className="save-status-part">
              {index ? <span aria-hidden="true">；</span> : null}
              {label ? <span>{label}</span> : null}
              {text}
            </span>
          ))}
        </p>
        <div className="panel-actions compact">
          {showSaveButton ? (
            <button
              className="primary-action field-save-button"
              data-save-state={saveMode}
              aria-describedby={`task-save-status-${task.id}`}
              type="button"
              onClick={saveAll}
              disabled={!canSave}
            >
              {saveLabel}
            </button>
          ) : null}
          {fieldConflict ? (
            <button type="button" onClick={saveRebasedTaskFields} disabled={fieldBusy || !fieldInputValid}>
              保留本地并基于最新版保存
            </button>
          ) : null}
          {fieldPending ? (
            <>
              <button type="button" onClick={() => void reconcileField()} disabled={fieldBusy}>
                重新对账
              </button>
              <button type="button" onClick={() => void saveTaskFields(undefined, fieldPending)} disabled={fieldBusy}>
                使用原操作重试
              </button>
            </>
          ) : null}
          {referencePending ? (
            <>
              <button type="button" onClick={() => void reconcileReference()} disabled={fieldBusy}>
                对账/同步分类
              </button>
              {referencePending.state !== "sync_pending" ? (
                <button
                  type="button"
                  onClick={() => void createReference(referencePending.kind, referencePending.name, referencePending)}
                  disabled={fieldBusy}
                >
                  使用原操作重试新建
                </button>
              ) : null}
            </>
          ) : null}
          {pending ? (
            <>
              <button type="button" onClick={reconcile} disabled={detailBusy}>
                重新对账
              </button>
              <button type="button" onClick={saveDetail} disabled={detailBusy}>
                使用原操作重试
              </button>
            </>
          ) : null}
          {detailRebaseNeeded ? (
            <>
              <button type="button" onClick={rebase} disabled={detailBusy}>
                保留草稿并基于最新版重试
              </button>
              <button type="button" onClick={copyDraft} disabled={detailBusy}>
                复制草稿
              </button>
            </>
          ) : null}
          {showDiscard ? (
            <button className="danger-action" type="button" onClick={() => discard()}>
              放弃修改
            </button>
          ) : null}
        </div>
        {dangerConfirm === "discard" ? dangerConfirmNode : null}
        {leaveFailure ? (
          <p className="save-notice warning" role="status">
            {leaveFailure.message}
          </p>
        ) : null}
        {leaveRequest ? (
          <div className="navigation-confirm" role="group" aria-label="离开前保存草稿">
            <strong>有未保存更改</strong>
            <span>离开前会暂存你的修改。</span>
            <button type="button" onClick={confirmLeave} disabled={leaveBusy}>
              {leaveBusy ? "正在保存…" : "保存草稿并离开"}
            </button>
            <button type="button" onClick={cancelLeave}>
              取消离开
            </button>
          </div>
        ) : null}
      </div>
    </aside>
  );
}

function LifecycleTabs({
  view,
  onChange,
  showArchived,
}: {
  view: "active" | LifecycleView;
  onChange: (view: "active" | LifecycleView) => void;
  showArchived: boolean;
}) {
  // 界面不再提供「归档」动作，但 AI 助手仍可能归档：有已归档任务（或正在看这一页）时才显示这个页签。
  const tabs = [
    { value: "active", label: "未完成" },
    { value: "completed", label: "已完成" },
    ...(showArchived || view === "archived" ? [{ value: "archived", label: "已归档" }] : []),
  ] as Array<{ value: "active" | LifecycleView; label: string }>;
  return (
    <nav className="lifecycle-tabs" role="tablist" aria-label="任务生命周期视图">
      {tabs.map((tab) => (
        <button
          type="button"
          role="tab"
          aria-selected={view === tab.value}
          key={tab.value}
          onClick={() => onChange(tab.value)}
        >
          {tab.label}
        </button>
      ))}
    </nav>
  );
}

function LifecyclePanel({
  view,
  tasks,
  loading,
  error,
  query,
  onQueryChange,
  restoringTaskId,
  confirmId,
  restoreError,
  references,
  onConfirm,
  onCancel,
  onRestore,
  onRetry,
  onOpen,
}: {
  view: LifecycleView;
  tasks: LifecycleTasks | null;
  loading: boolean;
  error: string;
  query: string;
  onQueryChange: (query: string) => void;
  restoringTaskId: string | null;
  confirmId: string | null;
  restoreError: { taskId: string; message: string } | null;
  references: ReferenceData;
  onConfirm: (taskId: string) => void;
  onCancel: () => void;
  onRestore: (task: PersistedTask) => void;
  onRetry: () => void;
  onOpen: (task: PersistedTask) => void;
}) {
  const label = view === "completed" ? "已完成" : "已归档";
  const list = tasks?.tasks ?? [];
  const total = tasks?.total ?? list.length;
  const board = useRef<HTMLElement | null>(null);
  useListMotion(board, list.map(({ task }) => task.id).join(","), { context: `${view}|${query.trim()}` });
  const searchBar = (
    <div className="lifecycle-toolbar">
      <input
        className="lifecycle-search"
        type="search"
        aria-label={`搜索${label}任务`}
        placeholder={`搜索${label}任务`}
        value={query}
        onChange={(event) => onQueryChange(event.target.value)}
      />
      <span className="lifecycle-total" aria-live="polite">
        {query.trim() ? `匹配 ${list.length} 项` : `共 ${total} 项`}
      </span>
    </div>
  );
  if (loading)
    return (
      <>
        {searchBar}
        <section className="state-panel loading-state" aria-live="polite">
          <strong>正在加载{label}任务…</strong>
        </section>
      </>
    );
  if (error)
    return (
      <>
        {searchBar}
        <section className="state-panel error-state" role="alert">
          <strong>无法加载{label}任务</strong>
          <p>{error}</p>
          <button type="button" onClick={onRetry}>
            重试加载
          </button>
        </section>
      </>
    );
  if (list.length === 0)
    return (
      <>
        {searchBar}
        <section className="state-panel empty-state">
          <strong>{query.trim() ? `没有匹配的${label}任务` : `还没有${label}任务`}</strong>
        </section>
      </>
    );
  return (
    <>
      {searchBar}
      <section className="task-board lifecycle-board" aria-live="polite" ref={board} data-motion-list="">
        <div className="column-headings" aria-hidden="true">
          <span>任务</span>
          <span>状态</span>
          <span>优先级</span>
          <span>类型</span>
          <span>时间计划</span>
          <span>{view === "completed" ? "完成于" : "归档于"}</span>
          <span />
        </div>
        {list.map(({ task, lifecycleAt }) => (
          <article
            className="task-item lifecycle-item"
            data-testid="lifecycle-row"
            data-task-id={task.id}
            data-motion-key={`task:${task.id}`}
            key={task.id}
          >
            <div className="task-row">
              <div className="task-main">
                <button
                  type="button"
                  className="lifecycle-title"
                  aria-label={`查看 ${task.title} 详情`}
                  onClick={() => onOpen(task)}
                >
                  {task.title}
                </button>
              </div>
              <span className={`status-text status-${task.status}`}>{statusLabels[task.status]}</span>
              <PriorityScale priority={task.priority} />
              <span className="task-context">{taskContext(task, references)}</span>
              <span className="due-date">{formatTimePlan(task)}</span>
              <span className="lifecycle-at">{lifecycleAt ? lifecycleAt.slice(0, 10) : "生命周期待修复"}</span>
              {confirmId === task.id ? (
                <span />
              ) : (
                <button
                  type="button"
                  className="restore-button"
                  aria-label={`恢复“${task.title}”为待办`}
                  onClick={() => onConfirm(task.id)}
                >
                  恢复为未完成
                </button>
              )}
            </div>
            {confirmId === task.id ? (
              <div className="restore-confirm" role="group" aria-label={`恢复“${task.title}”为待办`}>
                <span>
                  将《{task.title}》恢复为未完成？详情、草稿、分类、优先级、时间计划等都会保留，不会自动开始或设为当前。
                </span>
                {restoreError?.taskId === task.id ? (
                  <span className="restore-error" role="alert">
                    {restoreError.message}
                  </span>
                ) : null}
                <div className="restore-confirm-actions">
                  <button
                    type="button"
                    className="primary-action"
                    disabled={restoringTaskId === task.id}
                    onClick={() => onRestore(task)}
                  >
                    {restoringTaskId === task.id ? "正在恢复…" : "恢复为未完成"}
                  </button>
                  <button type="button" disabled={restoringTaskId === task.id} onClick={onCancel}>
                    取消
                  </button>
                </div>
              </div>
            ) : null}
          </article>
        ))}
      </section>
    </>
  );
}

function ReadonlyDetailPanel({
  task,
  detail,
  references,
  restoring,
  restoreFeedback,
  restoreError,
  onRestore,
  onClose,
  trashing = false,
  trashError = null,
  onTrash,
  trashRetry = false,
}: {
  task: PersistedTask;
  detail: TaskDetail;
  references: ReferenceData;
  restoring: boolean;
  restoreFeedback: React.ReactNode;
  restoreError: string | null;
  onRestore: () => void;
  onClose: () => void;
  trashing?: boolean;
  trashError?: string | null;
  onTrash?: () => void;
  /** 上次结果不明：按钮改成「使用原操作重试移入」。 */
  trashRetry?: boolean;
}) {
  const timePlanLabel =
    task.timePlan.kind === "dated" && task.timePlan.date
      ? task.timePlan.date
      : task.timePlan.kind === "short_term"
        ? "短期"
        : task.timePlan.kind === "long_term"
          ? "长期"
          : "无安排";
  return (
    <aside className="detail-panel" aria-label={`${task.title} 详情面板`}>
      <div className="panel-header">
        <div>
          <h2>{task.title}</h2>
        </div>
        <button type="button" aria-label="关闭任务详情" onClick={onClose}>
          ×
        </button>
      </div>
      <section className="panel-section">
        <div className="section-title">
          <h3>任务信息</h3>
          <span>{statusLabels[task.status]}</span>
        </div>
        <div className="form-grid">
          <label className="field-wide">
            标题<output className="readonly-field">{task.title}</output>
          </label>
          <label>
            状态<output className="readonly-field">{statusLabels[task.status]}</output>
          </label>
          <label>
            优先级<output className="readonly-field">{priorityLabels[task.priority]}</output>
          </label>
          <label>
            时间计划<output className="readonly-field">{timePlanLabel}</output>
          </label>
          <label>
            任务类型
            <output className="readonly-field">
              {referenceName(references.taskTypes, task.taskTypeId, "未分类型")}
            </output>
          </label>
          {task.nextAction ? (
            <label className="field-wide">
              下一步行动<output className="readonly-field">{task.nextAction}</output>
            </label>
          ) : null}
        </div>
      </section>
      <section className="panel-section">
        <div className="section-title">
          <h3>备注与链接</h3>
        </div>
        {detail.notes ? <p className="readonly-notes">{detail.notes}</p> : <p className="readonly-notes">暂无备注。</p>}
        {detail.links.length ? (
          <ul className="readonly-links">
            {detail.links.map((link) => (
              <li key={link.id}>
                <a href={link.url} target="_blank" rel="noreferrer">
                  {link.label ?? link.url}
                </a>
              </li>
            ))}
          </ul>
        ) : null}
        {detail.draft ? (
          <p className="inline-warning" role="status">
            此任务仍有未保存草稿；恢复为未完成后可继续编辑。
          </p>
        ) : null}
      </section>
      {restoreFeedback}
      {restoreError ? (
        <p className="save-notice warning" role="alert">
          {restoreError}
        </p>
      ) : null}
      {trashError ? (
        <p className="save-notice warning" role="alert">
          {trashError}
        </p>
      ) : null}
      <div className="panel-actions">
        <button className="primary-action" type="button" disabled={restoring || trashing} onClick={onRestore}>
          {restoring ? "正在恢复…" : "恢复为未完成"}
        </button>
        <button type="button" onClick={onClose}>
          关闭
        </button>
        {onTrash ? (
          <button className="danger-action" type="button" disabled={restoring || trashing} onClick={onTrash}>
            {trashing ? "正在移入…" : trashRetry ? "使用原操作重试移入" : "移入回收站"}
          </button>
        ) : null}
      </div>
    </aside>
  );
}

function friendlyFailure(cause: unknown) {
  const { code } = commandError(cause);
  if (code === "validation_failed") return "有内容格式不对（比如链接地址不完整），改好后会自动再保存";
  if (code === "version_conflict") return "任务刚在别处被改过，请核对后再保存";
  if (code === "storage_unavailable") return "本地存储暂时不可用，请稍后再试";
  if (code === "not_found") return "这条任务已经不在了";
  return "请再试一次";
}

function trashFailureText(code: string | null | undefined) {
  if (code === "version_conflict" || code === "resync_required") return "任务刚刚有变化，没有移入回收站，请再试一次。";
  if (code === "already_trashed") return "这条任务已经在回收站里了。";
  return "没能移入回收站，任务还在原处，请再试一次。";
}

/** 首页标题行右侧、「新建任务」左边的日期：「12 月 2 日 · 星期三」。 */
function todayText(now = new Date()) {
  return `${now.getMonth() + 1} 月 ${now.getDate()} 日 · 星期${"日一二三四五六"[now.getDay()]}`;
}

export function ConnectedHomePage({
  client = tauriWorkbenchClient,
  initialTaskId = null,
  openTarget,
  onTargetConsumed,
  autoSaveDelayMs = DEFAULT_AUTO_SAVE_DELAY_MS,
}: {
  client?: WorkbenchClient;
  initialTaskId?: string | null;
  openTarget?: IdeaNavigationRequest | null;
  onTargetConsumed?: (requestId: string) => void;
  autoSaveDelayMs?: number | null;
}) {
  const [primary, setPrimaryState] = useState<GroupMode>(() => {
    const saved = localStorage.getItem("home-primary");
    return saved === "task-type" || saved === "flat" ? saved : "flat";
  });
  const [sort, setSortState] = useState<SortDimension>(
    () => (localStorage.getItem("home-sort") as SortDimension | null) ?? "priority",
  );
  const [storeGeneration, setStoreGeneration] = useState("");
  const [references, setReferences] = useState<ReferenceData>(emptyReferences);
  const [groups, setGroups] = useState<Awaited<ReturnType<WorkbenchClient["queryHome"]>>["groups"]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState("");
  const [createOpen, setCreateOpen] = useState(false);
  const [selectedTask, setSelectedTaskState] = useState<PersistedTask | null>(null);
  const homeRequest = useRef(0);
  const homeFlight = useRef<Promise<void> | null>(null);
  const homeAgain = useRef(false);
  const homeIntent = useRef({ primary, sort });
  if (homeIntent.current.primary !== primary || homeIntent.current.sort !== sort) {
    ++homeRequest.current;
    if (homeFlight.current) homeAgain.current = true;
  }
  homeIntent.current = { primary, sort };
  const generationRef = useRef("");
  const homeBoundary = useRef(-1);
  const selectedTaskRef = useRef(selectedTask);
  selectedTaskRef.current = selectedTask;
  const ownField = useRef<{
    token: symbol;
    taskId: string;
    generation: string;
    pending: FieldJournal | null;
    acknowledged: boolean;
  } | null>(null);
  const attachFieldSession = (token: symbol, attached: boolean) => {
    if (!attached) {
      if (ownField.current?.token === token) ownField.current = null;
      return;
    }
    const selected = selectedTaskRef.current;
    if (selected)
      ownField.current = {
        token,
        taskId: selected.id,
        generation: generationRef.current,
        pending: null,
        acknowledged: false,
      };
  };
  const observeFieldOperation = ({ token, journal, phase, snapshot }: FieldCoordination): boolean => {
    const context = ownField.current;
    const selected = selectedTaskRef.current;
    if (
      !mounted.current ||
      !context ||
      context.token !== token ||
      context.taskId !== journal.taskId ||
      context.generation !== journal.storeGeneration ||
      generationRef.current !== journal.storeGeneration ||
      selected?.id !== journal.taskId
    )
      return false;
    if (phase === "pending") {
      context.pending = journal;
      context.acknowledged = false;
      return true;
    }
    const pending = context.pending;
    if (
      !pending ||
      pending.operationId !== journal.operationId ||
      pending.baseVersion !== journal.baseVersion ||
      !sameTaskFields(pending.frozenFields, journal.frozenFields)
    )
      return false;
    if (phase === "current") return true;
    if (phase === "ack") {
      context.acknowledged = true;
      return true;
    }
    const ownSnapshot =
      phase === "settled" &&
      context.acknowledged &&
      snapshot?.task.id === journal.taskId &&
      snapshot.version === journal.baseVersion + 1 &&
      sameAuthorityFields(snapshot.task, journal.frozenFields);
    context.pending = null;
    context.acknowledged = false;
    if (ownSnapshot && snapshot) {
      const accepted = { ...selected, ...snapshot.task, version: snapshot.version };
      selectedTaskRef.current = accepted;
      setSelectedTaskState(accepted);
      // Same detail key/instance: never remount or replace edited S1.
      setExternalOwner("");
      setExternalTask(null);
      setExternalNotice("");
    }
    return true;
  };
  const [feedbackEpoch, setFeedbackEpoch] = useState(0);
  const changeFeedbackContext = () => {
    setFeedbackEpoch((epoch) => epoch + 1);
    setExternalOwner("");
    setExternalTask(null);
    setExternalNotice("");
  };
  const setSelectedTask = (next: PersistedTask | null) => {
    if (next && selectedTaskRef.current?.id === next.id) return;
    ownField.current = null;
    selectedTaskRef.current = next;
    changeFeedbackContext();
    setSelectedTaskState(next);
  };
  const createOpenRef = useRef(createOpen);
  createOpenRef.current = createOpen;
  const [externalTask, setExternalTask] = useState<PersistedTask | null>(null);
  const [externalNotice, setExternalNotice] = useState("");
  const [externalOwner, setExternalOwner] = useState("");
  useEffect(() => {
    if (createOpen) changeFeedbackContext();
  }, [createOpen]);
  const [detailEpoch, setDetailEpoch] = useState(0);
  const [completionUndo, setCompletionUndo] = useState<CompletionUndo | null>(null);
  const completionCountdown = usePausableTimeout();
  const [slowCompletionUndo, setSlowCompletionUndo] = useState(false);
  const slowCompletionTimer = useRef<number | undefined>(undefined);
  const [completingTaskId, setCompletingTaskId] = useState<string | null>(null);
  const [completionError, setCompletionError] = useState<{ taskId: string; message: string } | null>(null);
  const [lifecycleView, setLifecycleView] = useState<"active" | LifecycleView>("active");
  const [lifecycleTasks, setLifecycleTasks] = useState<LifecycleTasks | null>(null);
  /** 有没有已归档任务：首页每次读到新数据时顺带问一次；问不到就照常显示页签。 */
  const [hasArchived, setHasArchived] = useState(true);
  const archivedProbe = useRef(0);
  useEffect(() => {
    if (!client.countArchivedTasks) return;
    const probe = ++archivedProbe.current;
    client
      .countArchivedTasks()
      .then((count) => {
        if (mounted.current && probe === archivedProbe.current) setHasArchived(count > 0);
      })
      .catch(() => {
        if (mounted.current && probe === archivedProbe.current) setHasArchived(true);
      });
  }, [client, groups]);
  const [lifecycleQuery, setLifecycleQuery] = useState("");
  const [lifecycleLoading, setLifecycleLoading] = useState(false);
  const [lifecycleError, setLifecycleError] = useState("");
  const [restoreConfirmId, setRestoreConfirmId] = useState<string | null>(null);
  const [restoreError, setRestoreError] = useState<{ taskId: string; message: string } | null>(null);
  const [filterValue, setFilterValue] = useState("all");
  const [taskSearch, setTaskSearch] = useState("");
  const consumedTargets = useRef(new Set<string>());
  const [targetNotice, setTargetNotice] = useState("");
  const [targetLoading, setTargetLoading] = useState(false);
  const [lifecycleDetail, setLifecycleDetail] = useState<{ task: PersistedTask; detail: TaskDetail } | null>(null);
  const [lifecycleTrash, setLifecycleTrash] = useState<{
    taskId: string;
    busy: boolean;
    error: string;
    /** 结果不明时保留原操作身份，重试沿用同一个 operationId。 */
    operationId?: string;
  } | null>(null);
  const lifecycleTrashLock = useRef(false);
  const lifecycleDetailRef = useRef(lifecycleDetail);
  lifecycleDetailRef.current = lifecycleDetail;
  const mounted = useRef(true);
  const lifecycleRequest = useRef(0);
  const lifecycleSearchTimer = useRef<number | null>(null);
  const lifecycleIntent = useRef<{ view: "active" | LifecycleView; query: string }>({ view: "active", query: "" });
  const detailRequest = useRef(0);
  const clearLifecycleSearch = () => {
    if (lifecycleSearchTimer.current !== null) window.clearTimeout(lifecycleSearchTimer.current);
    lifecycleSearchTimer.current = null;
  };
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      lifecycleRequest.current += 1;
      detailRequest.current += 1;
      homeRequest.current += 1;
      clearLifecycleSearch();
    };
  }, []);
  const setPrimary = (value: GroupMode) => {
    localStorage.setItem("home-primary", value);
    setPrimaryState(value);
  };
  const setSort = (value: SortDimension) => {
    localStorage.setItem("home-sort", value);
    setSortState(value);
  };
  const applyReferences = (incoming: ReferenceData) =>
    setReferences((current) => preferNewerReferenceData(current, incoming));
  const publishManagementSnapshot = (snapshot: ReferenceManagementSnapshot) =>
    applyReferences(referenceDataFromManagement(snapshot));
  const loadHome = () => {
    ++homeRequest.current;
    if (homeFlight.current) {
      homeAgain.current = true;
      return homeFlight.current;
    }
    const drain = async () => {
      do {
        homeAgain.current = false;
        const request = homeRequest.current;
        const intent = homeIntent.current;
        let value;
        try {
          value = await client.bootstrap(toGroupBy(intent.primary), toSortBy(intent.sort));
        } catch (cause) {
          if (!mounted.current || request !== homeRequest.current) continue;
          throw cause;
        }
        if (!mounted.current || request !== homeRequest.current) continue;
        const changedGeneration = Boolean(generationRef.current && generationRef.current !== value.storeGeneration);
        if (
          changedGeneration &&
          (selectedTaskRef.current || lifecycleDetailRef.current || createOpenRef.current || hasProtectedLeave())
        )
          throw new Error("数据存储已换代；当前输入与原操作已保留，请先处理编辑内容后重新打开页面。");
        if (!changedGeneration && value.home.readBoundary < homeBoundary.current) continue;
        const first = !generationRef.current;
        generationRef.current = value.storeGeneration;
        homeBoundary.current = value.home.readBoundary;
        setStoreGeneration(value.storeGeneration);
        if (changedGeneration) setReferences(value.references);
        else applyReferences(value.references);
        setGroups(value.home.groups);
        setError("");
        const tasks = value.home.groups.flatMap((group) => group.tasks);
        const selected = selectedTaskRef.current;
        if (selected) {
          const latest = tasks.find((task) => task.id === selected.id);
          if (
            !latest ||
            latest.version > selected.version ||
            (latest.version === selected.version && !sameAuthorityFields(taskInput(latest), taskInput(selected)))
          ) {
            setExternalOwner(`${selected.id}:${selected.version}`);
            setExternalTask(latest ?? null);
            const pendingOwn =
              ownField.current?.taskId === selected.id &&
              ownField.current.generation === value.storeGeneration &&
              ownField.current.pending;
            setExternalNotice(
              pendingOwn
                ? ""
                : latest
                  ? "任务在其他窗口已更新；本地输入和原版本已保留。"
                  : "任务已离开当前列表；当前详情和本地输入仍保留，请核对最新状态。",
            );
          } else if (
            latest &&
            latest.version === selected.version &&
            sameAuthorityFields(taskInput(latest), taskInput(selected))
          ) {
            setExternalOwner("");
            setExternalTask(null);
            setExternalNotice("");
          }
        } else if (first && !openTarget) {
          const recoveryTaskId = initialTaskId ?? pendingRecoveryTaskId();
          const recovered = tasks.find((task) => task.id === recoveryTaskId);
          if (recovered) setSelectedTask(recovered);
        }
      } while (homeAgain.current && mounted.current);
    };
    const pending = drain().finally(() => {
      if (homeFlight.current === pending) homeFlight.current = null;
    });
    homeFlight.current = pending;
    return pending;
  };
  const bootstrap = async () => {
    setLoading(true);
    setError("");
    try {
      await loadHome();
    } catch (cause) {
      if (mounted.current) {
        const problem = commandError(cause);
        setError(`${problem.code}：${problem.detail}`);
      }
    } finally {
      if (mounted.current) setLoading(false);
    }
  };
  useEffect(() => {
    bootstrap();
  }, []);
  useEffect(() => {
    if (!storeGeneration) return;
    loadHome().catch((cause) => {
      const problem = commandError(cause);
      setError(`${problem.code}：${problem.detail}`);
    });
  }, [primary, sort]);
  const activeTasks = useMemo(() => groups.flatMap((group) => group.tasks), [groups]);
  const inProgress = activeTasks.filter((task) => task.status === "in_progress").length;
  useEffect(() => {
    if (!openTarget || !storeGeneration || consumedTargets.current.has(openTarget.requestId)) return;
    consumedTargets.current.add(openTarget.requestId);
    onTargetConsumed?.(openTarget.requestId);
    const sequence = ++detailRequest.current;
    const current = () =>
      mounted.current && detailRequest.current === sequence && generationRef.current === openTarget.storeGeneration;
    if (openTarget.storeGeneration !== storeGeneration || openTarget.hint.route !== "tasks.detail") {
      setTargetNotice("数据存储或目标类别已变化，未打开原任务。");
      return;
    }
    setTargetLoading(true);
    setTargetNotice("正在核对原任务目标…");
    void (async () => {
      try {
        const authority = await client.bootstrap(toGroupBy(primary), toSortBy(sort));
        if (!current()) return;
        if (authority.storeGeneration !== openTarget.storeGeneration) throw new Error("数据存储已换代，未打开原任务。");
        let target = authority.home.groups
          .flatMap((group) => group.tasks)
          .find((task) => task.id === openTarget.hint.targetId);
        if (target)
          requestProtectedLeave(() => {
            if (current()) {
              changeFeedbackContext();
              setSelectedTask(target!);
              setLifecycleDetail(null);
              setTargetNotice("");
            }
          }, "switch-object");
        else {
          const completed = await client.queryTasksByLifecycle("completed", "");
          if (!current()) return;
          if (completed.storeGeneration && completed.storeGeneration !== openTarget.storeGeneration)
            throw new Error("数据存储已换代，未打开原任务。");
          target = completed.tasks.find((entry) => entry.task.id === openTarget.hint.targetId)?.task;
          if (!target || target.status !== "completed")
            throw new Error("原任务已归档、移入回收站或不存在；原转换关系仍保留。");
          const detail = await client.getTaskDetail(target.id);
          if (!current()) return;
          const next = await client.bootstrap(toGroupBy(primary), toSortBy(sort));
          if (!current()) return;
          if (next.storeGeneration !== openTarget.storeGeneration || detail.taskId !== target.id)
            throw new Error("原任务身份已变化，未打开详情。");
          const confirmed = target;
          requestProtectedLeave(() => {
            if (current()) {
              changeFeedbackContext();
              setSelectedTask(null);
              setLifecycleDetail({ task: confirmed, detail });
              setTargetNotice("");
            }
          }, "switch-object");
        }
      } catch (cause) {
        if (current()) {
          const problem = commandError(cause);
          setTargetNotice(`${problem.code}：${problem.detail}`);
        }
      } finally {
        if (current()) setTargetLoading(false);
      }
    })();
  }, [openTarget, storeGeneration, client, onTargetConsumed]);
  const filterDimension: PrimaryDimension = "task-type";
  const filterOptions = references.taskTypes;
  const filterDimensionLabel = "类型";
  const searchTerm = taskSearch.trim().toLocaleLowerCase();
  const matches = (task: PersistedTask) =>
    (filterValue === "all" || task.taskTypeId === filterValue) &&
    (!searchTerm || `${task.title}\n${task.nextAction ?? ""}`.toLocaleLowerCase().includes(searchTerm));
  const filteredTasks = activeTasks.filter(matches);
  const visibleGroups = groups
    .map((group) => ({ ...group, tasks: group.tasks.filter(matches) }))
    .filter((group) => group.tasks.length > 0);
  const flatTasks = useMemo(
    () => [...filteredTasks].sort((left, right) => comparePersistedTasks(left, right, sort)),
    [filteredTasks, sort],
  );
  // Completing, trashing or re-sorting moves rows; a new filter or search is a different list.
  const board = useRef<HTMLElement | null>(null);
  useListMotion(
    board,
    primary === "flat"
      ? flatTasks.map((task) => task.id).join(",")
      : visibleGroups.map((group) => `${group.key}:${group.tasks.map((task) => task.id).join(",")}`).join("|"),
    { linger: true, context: `${lifecycleView}|${primary}|${filterValue}|${searchTerm}` },
  );
  const maintenanceActive = error.startsWith("restore_busy：");
  const trashUndo = useTrashUndo({
    storeGeneration,
    // 等列表真的读回来再算「已撤销」；读失败交回撤销提示去说明。
    onRestored: async () => {
      await loadHome();
      const { view, query } = lifecycleIntent.current;
      if (view !== "active") await loadLifecycle(view, query, true, true);
    },
    restore: client.restoreTaskFromTrash
      ? (generation, root) =>
          client.restoreTaskFromTrash!(generation, {
            rootKind: "task",
            rootId: root.id,
            objectVersion: root.trashedVersion,
          })
      : undefined,
  });
  const completionOwner = useRef(0);
  /**
   * One bottom toast at a time. A call without `token` takes the toast over; an undo
   * passes its token so its late result is dropped if another toast took over meanwhile.
   */
  const showCompletionUndo = (value: CompletionUndo | null, token?: number) => {
    if (token !== undefined && token !== completionOwner.current) return;
    if (token === undefined) completionOwner.current += 1;
    // A new completion replaces a pending trash undo.
    if (value) trashUndo.hide();
    completionCountdown.clear();
    window.clearTimeout(slowCompletionTimer.current);
    setSlowCompletionUndo(false);
    setCompletionUndo(value);
    if (value?.state === "undoing")
      // A local undo usually lands at once; only a slow one says「正在撤销…」.
      slowCompletionTimer.current = window.setTimeout(() => {
        if (mounted.current) setSlowCompletionUndo(true);
      }, slowUndoMs);
    else if (value)
      completionCountdown.start(completionUndoMs, () => {
        if (mounted.current) setCompletionUndo((current) => (current === value ? null : current));
      });
  };
  useEffect(() => () => window.clearTimeout(slowCompletionTimer.current), []);
  const completeFromRow = async (task: PersistedTask) => {
    setCompletingTaskId(task.id);
    setCompletionError(null);
    try {
      await client.completeTask(storeGeneration, task.id, task.version);
      if (mounted.current) showCompletionUndo({ task, state: "ready" });
      await loadHome();
    } catch (cause) {
      const problem = commandError(cause);
      setCompletionError({ taskId: task.id, message: `${problem.code}：${problem.detail}` });
    } finally {
      setCompletingTaskId(null);
    }
  };
  const loadLifecycle = async (
    view: LifecycleView,
    query = lifecycleIntent.current.query,
    propagateError = false,
    quiet = false,
  ) => {
    const request = ++lifecycleRequest.current;
    const generation = generationRef.current;
    const isCurrent = () =>
      mounted.current &&
      request === lifecycleRequest.current &&
      generation === generationRef.current &&
      lifecycleIntent.current.view === view &&
      lifecycleIntent.current.query === query;
    if (!quiet) {
      setLifecycleLoading(true);
      setLifecycleError("");
    }
    try {
      const result = await client.queryTasksByLifecycle(view, query);
      if (isCurrent()) {
        if (result.storeGeneration && result.storeGeneration !== generation)
          throw new Error("数据存储已变化，请重试刷新。");
        setLifecycleTasks(result);
        setLifecycleError("");
      }
    } catch (cause) {
      if (isCurrent()) {
        if (!quiet) {
          const problem = commandError(cause);
          setLifecycleError(`${problem.code}：${problem.detail}`);
        }
        if (propagateError) throw cause;
      }
    } finally {
      if (isCurrent()) setLifecycleLoading(false);
    }
  };
  const backgroundRefresh = useBoundedRefresh(
    async (current) => {
      await loadHome();
      if (!current()) return;
      const { view, query } = lifecycleIntent.current;
      if (view !== "active") await loadLifecycle(view, query, true, true);
    },
    JSON.stringify([primary, sort, lifecycleView, lifecycleQuery]),
    Boolean(storeGeneration),
    false,
  );
  const refreshNotice = backgroundRefresh.error
    ? `自动刷新失败，已保留当前内容：${commandError(backgroundRefresh.error).detail}`
    : "";
  const currentExternalNotice =
    lifecycleView === "active" && selectedTask && externalOwner === `${selectedTask.id}:${selectedTask.version}`
      ? externalNotice
      : "";
  const externalFeedback =
    refreshNotice || currentExternalNotice ? (
      <section className="save-notice warning" role="status">
        <span>{refreshNotice || currentExternalNotice}</span>
        <div className="restore-confirm-actions">
          <button type="button" onClick={() => void backgroundRefresh.refresh().catch(() => undefined)}>
            重试刷新
          </button>
          {currentExternalNotice && externalTask ? (
            <button
              type="button"
              onClick={() =>
                requestProtectedLeave(() => {
                  changeFeedbackContext();
                  setSelectedTaskState(externalTask);
                  setDetailEpoch((value) => value + 1);
                  setExternalTask(null);
                  setExternalNotice("");
                }, "switch-object")
              }
            >
              查看最新任务详情
            </button>
          ) : null}
        </div>
      </section>
    ) : null;
  const onLifecycleSearch = (query: string) => {
    changeFeedbackContext();
    lifecycleIntent.current = { ...lifecycleIntent.current, query };
    lifecycleRequest.current += 1;
    setLifecycleQuery(query);
    setLifecycleTasks(null);
    setLifecycleLoading(true);
    setLifecycleError("");
    clearLifecycleSearch();
    lifecycleSearchTimer.current = window.setTimeout(() => {
      lifecycleSearchTimer.current = null;
      const { view } = lifecycleIntent.current;
      if (view !== "active") void loadLifecycle(view, query);
    }, 200);
  };
  const switchLifecycle = (view: "active" | LifecycleView) => {
    requestProtectedLeave(() => {
      if (!mounted.current) return;
      changeFeedbackContext();
      clearLifecycleSearch();
      lifecycleRequest.current += 1;
      detailRequest.current += 1;
      lifecycleIntent.current = { view, query: "" };
      setLifecycleView(view);
      setLifecycleQuery("");
      setLifecycleTasks(null);
      setLifecycleError("");
      setLifecycleLoading(false);
      setRestoreConfirmId(null);
      setRestoreError(null);
      setSelectedTask(null);
      setLifecycleDetail(null);
      if (view !== "active") void loadLifecycle(view, "");
    }, "navigate");
  };
  const openLifecycleDetail = async (task: PersistedTask) => {
    changeFeedbackContext();
    const request = ++detailRequest.current;
    try {
      const detail = await client.getTaskDetail(task.id);
      if (mounted.current && request === detailRequest.current) setLifecycleDetail({ task, detail });
    } catch (cause) {
      if (mounted.current && request === detailRequest.current) {
        const problem = commandError(cause);
        setRestoreError({ taskId: task.id, message: `无法读取详情：${problem.code}：${problem.detail}` });
      }
    }
  };
  const restoreRecovery = useTaskRestoreRecovery(
    client,
    storeGeneration,
    async (taskId, expectedGeneration) => {
      if (!mounted.current) throw new Error("restore_view_unmounted");
      const request = ++homeRequest.current;
      const value = await client.bootstrap(toGroupBy(primary), toSortBy(sort));
      if (!mounted.current || request !== homeRequest.current) throw new Error("restore_sync_superseded");
      // Compare the returned authority, not a React state update scheduled for a later render.
      if (value.storeGeneration !== expectedGeneration) throw new Error("store_generation_mismatch");
      setStoreGeneration(value.storeGeneration);
      applyReferences(value.references);
      setGroups(value.home.groups);
      const { view, query } = lifecycleIntent.current;
      if (view !== "active") await loadLifecycle(view, query, true);
      if (!mounted.current) throw new Error("restore_view_unmounted");
      setRestoreConfirmId(null);
      setLifecycleDetail((current) => (current?.task.id === taskId ? null : current));
    },
    () => switchLifecycle("active"),
    `${storeGeneration}:${lifecycleView}:${feedbackEpoch}`,
  );
  useEffect(() => {
    const settled = restoreRecovery.settled;
    if (settled?.taskVersion == null) return;
    const version = settled.taskVersion;
    const latest = [...activeTasks, ...(lifecycleTasks?.tasks.map((item) => item.task) ?? [])].find(
      (task) => task.id === settled.taskId && task.version > version,
    );
    if (latest) restoreRecovery.dismissSettled();
  }, [activeTasks, lifecycleTasks, restoreRecovery.settled, restoreRecovery.dismissSettled]);
  const restoringTaskId = restoreRecovery.restoringTaskId;
  const restoreFromRow = restoreRecovery.start;
  /**
   * 已完成/已归档的任务也能直接移入回收站。后端按版本号移动，重复点击只会得到「已在回收站/版本冲突」，
   * 所以这里不写恢复日志：结果不明时当场对账一次，仍不明就请她看一眼列表。
   */
  const trashLifecycleTask = async (target: PersistedTask, retryOperationId?: string) => {
    if (lifecycleTrashLock.current || !storeGeneration) return;
    lifecycleTrashLock.current = true;
    const operationId = retryOperationId ?? newId();
    setLifecycleTrash({ taskId: target.id, busy: true, error: "", operationId: retryOperationId });
    const binding: TrashMoveBinding = { rootKind: "task", rootId: target.id, objectVersion: target.version };
    const succeed = (trashedVersion: number | null | undefined) => {
      setLifecycleTrash(null);
      setLifecycleDetail((current) => (current?.task.id === target.id ? null : current));
      showCompletionUndo(null);
      trashUndo.show({
        rootKind: "task",
        id: target.id,
        title: target.title,
        trashedVersion: trashedVersion ?? target.version + 1,
      });
      const { view, query } = lifecycleIntent.current;
      if (view !== "active") void loadLifecycle(view, query, false, true);
    };
    const fail = (text: string) => setLifecycleTrash({ taskId: target.id, busy: false, error: text });
    try {
      let result: TrashCommandResult | null = null;
      try {
        result = await client.moveTaskToTrash(storeGeneration, binding, operationId);
      } catch (cause) {
        const problem = commandError(cause);
        if (!["transport_error", "worker_unavailable", "storage_unavailable"].includes(problem.code)) {
          fail(trashFailureText(problem.code));
          return;
        }
      }
      if (result?.outcome === "committed") return succeed(result.objectVersion);
      if (result?.outcome === "explicit_failed") return fail(trashFailureText(result.errorCode));
      const receipt = await client.getTrashOperation(operationId).catch(() => null);
      if (receipt?.outcome === "committed") return succeed(null);
      if (receipt?.outcome === "explicit_failed") return fail("没能移入回收站，任务还在原处。");
      setLifecycleTrash({
        taskId: target.id,
        busy: false,
        error: "还没确认是否已移入回收站。可以用原操作重试，不会重复移动。",
        operationId,
      });
      const { view, query } = lifecycleIntent.current;
      if (view !== "active") void loadLifecycle(view, query, false, true);
    } finally {
      lifecycleTrashLock.current = false;
    }
  };
  const undoCompletion = async (undo: CompletionUndo) => {
    if (undo.state === "undoing") return;
    const undoing: CompletionUndo = { ...undo, state: "undoing" };
    showCompletionUndo(undoing);
    const token = completionOwner.current;
    const generation = generationRef.current;
    try {
      // Restore only the exact completed version read back from authority; the
      // remembered pre-completion row is never a valid restore base.
      const completed = await client.queryTasksByLifecycle("completed", "");
      if (!mounted.current) return;
      if (completed.storeGeneration && completed.storeGeneration !== generation)
        throw new Error("数据存储已变化，未撤销。");
      const latest = completed.tasks.find((entry) => entry.task.id === undo.task.id)?.task;
      if (!latest || latest.status !== "completed") {
        showCompletionUndo({ ...undo, state: "failed", message: "任务已不在「已完成」列表，未撤销。" }, token);
        return;
      }
      showCompletionUndo(null, token);
      // The generic restore banner stays for failures; a synced undo is reported by the toast.
      if (
        (await restoreFromRow(latest, undo.task.status === "in_progress" ? "in_progress" : undefined)) &&
        mounted.current
      ) {
        restoreRecovery.dismissSettled();
        showCompletionUndo({ ...undo, state: "undone" }, token);
      }
    } catch (cause) {
      if (!mounted.current) return;
      const problem = commandError(cause);
      showCompletionUndo(
        {
          ...undo,
          state: "failed",
          message: `撤销失败：${problem.code}：${problem.detail}；可在「已完成」列表恢复。`,
        },
        token,
      );
    }
  };
  const completionToast = completionUndo ? (
    <div className="completion-toast" role="status" aria-label="任务完成提示" {...completionCountdown.hoverProps}>
      <span>
        {completionUndo.state === "failed" ? (
          completionUndo.message
        ) : completionUndo.state === "undoing" && slowCompletionUndo ? (
          "正在撤销…"
        ) : completionUndo.state === "undone" ? (
          <>
            <ToastTitle title={completionUndo.task.title} />
            已恢复为{completionUndo.task.status === "in_progress" ? "进行中" : "未开始"}
          </>
        ) : (
          <>
            已完成
            <ToastTitle title={completionUndo.task.title} />
          </>
        )}
      </span>
      {completionUndo.state === "undone" ? null : completionUndo.state === "failed" ? (
        <button type="button" onClick={() => showCompletionUndo(null)}>
          知道了
        </button>
      ) : (
        <button
          type="button"
          disabled={completionUndo.state === "undoing"}
          onClick={() => void undoCompletion(completionUndo)}
        >
          撤销
        </button>
      )}
    </div>
  ) : null;
  return (
    <main className="page-shell">
      <header className="hero home-hero">
        <div className="title-block">
          <h1>待办</h1>
          <div className="summary" aria-label="任务概览">
            <span>
              <strong>{activeTasks.length}</strong> 未完成
            </span>
            <i aria-hidden="true" />
            <span>
              <strong>{inProgress}</strong> 进行中
            </span>
          </div>
        </div>
        <p className="home-date">{todayText()}</p>
        {lifecycleView === "active" ? (
          <button className="new-task-button" type="button" onClick={() => setCreateOpen(true)}>
            新建任务
          </button>
        ) : null}
      </header>
      {!selectedTask && !lifecycleDetail ? externalFeedback : null}
      {!lifecycleDetail ? restoreRecovery.feedback : null}
      {restoreError ? (
        <p className="inline-error" role="alert">
          {restoreError.message}
        </p>
      ) : null}
      {targetNotice ? (
        <p role="status">
          {targetNotice}
          {targetLoading ? (
            <button
              type="button"
              onClick={() => {
                ++detailRequest.current;
                setTargetLoading(false);
                setTargetNotice("");
              }}
            >
              取消定位
            </button>
          ) : null}
        </p>
      ) : null}
      {lifecycleView === "active" ? (
        <section className="home-capture-row" aria-label="快速记录">
          {storeGeneration ? <QuickCapture storeGeneration={storeGeneration} onCommitted={loadHome} /> : null}
        </section>
      ) : null}
      <div className="home-nav-row">
        <LifecycleTabs view={lifecycleView} onChange={switchLifecycle} showArchived={hasArchived} />
        {lifecycleView === "active" && !(groups.length === 0 && !loading && !error && !maintenanceActive) ? (
          <section className="controls home-view-row" aria-label="任务视图设置">
            <input
              className="home-task-search"
              type="search"
              aria-label="搜索未完成任务"
              value={taskSearch}
              onChange={(event) => setTaskSearch(event.target.value)}
              placeholder="搜索标题或下一步行动"
            />
            <SegmentedControl label="视图" options={primaryOptions} value={primary} onChange={setPrimary} />
            <div className="control-group">
              <span className="control-label">类型</span>
              <select
                className="filter-select"
                aria-label={`按${filterDimensionLabel}筛选`}
                value={filterValue}
                onChange={(event) => setFilterValue(event.target.value)}
              >
                <option value="all">全部</option>
                {filterOptions.map((item) => (
                  <option key={item.id} value={item.id}>
                    {item.name}
                  </option>
                ))}
              </select>
            </div>
            <SegmentedControl label="排序" options={sortOptions} value={sort} onChange={setSort} />
          </section>
        ) : null}
      </div>
      {lifecycleView === "active" ? (
        <>
          {loading ? (
            <section className="state-panel loading-state" aria-live="polite">
              <strong>正在加载本地任务…</strong>
            </section>
          ) : maintenanceActive ? (
            <section className="state-panel" role="status">
              <strong>工作台维护中</strong>
              <p>本地业务数据已安全停写，维护结束后可重新加载。</p>
              <button type="button" onClick={bootstrap}>
                重新检查
              </button>
            </section>
          ) : error ? (
            <section className="state-panel error-state" role="alert">
              <strong>无法加载本地任务</strong>
              <p>{error}</p>
              <button type="button" onClick={bootstrap}>
                重试加载
              </button>
            </section>
          ) : groups.length === 0 ? (
            <section className="state-panel empty-state">
              <strong>还没有任务</strong>
              <p>在上面随手记一笔，或直接创建一条任务。</p>
              <button type="button" onClick={() => setCreateOpen(true)}>
                创建第一条任务
              </button>
            </section>
          ) : primary === "flat" ? (
            <section className="task-board" aria-live="polite" ref={board} data-motion-list="">
              {flatTasks.length === 0 ? (
                <section className="state-panel empty-state">
                  <strong>当前筛选下没有任务</strong>
                  <p>换一个{filterDimensionLabel}，或选回「全部」。</p>
                </section>
              ) : (
                <>
                  <div className="column-headings" aria-hidden="true">
                    <span>任务</span>
                    <span>状态</span>
                    <span>优先级</span>
                    <span>{contextHeading}</span>
                    <span>时间计划</span>
                    <span />
                  </div>
                  <div className="task-list">
                    {flatTasks.map((task) => (
                      <TaskRow
                        key={task.id}
                        task={task}
                        primary={primary}
                        references={references}
                        completing={completingTaskId === task.id}
                        completionError={completionError?.taskId === task.id ? completionError.message : null}
                        onComplete={() => void completeFromRow(task)}
                        onReload={() => void loadHome().then(() => setCompletionError(null))}
                        onOpen={() =>
                          requestProtectedLeave(() => {
                            setCreateOpen(false);
                            setSelectedTask(task);
                          }, "switch-object")
                        }
                      />
                    ))}
                  </div>
                </>
              )}
            </section>
          ) : (
            <section className="task-board" aria-live="polite" ref={board} data-motion-list="">
              {visibleGroups.length === 0 ? (
                <section className="state-panel empty-state">
                  <strong>当前筛选下没有任务</strong>
                  <p>换一个类型，或选回「全部」。</p>
                </section>
              ) : (
                visibleGroups.map((group) => {
                  const activeCount = group.tasks.filter((task) => task.status === "in_progress").length;
                  const todoCount = group.tasks.filter((task) => task.status === "todo").length;
                  return (
                    <section className="primary-group" key={group.key}>
                      <div className="group-content">
                        <div className="column-headings group-headings" data-motion-key={`group:${group.key}`}>
                          <h2 className="group-heading" title={`${activeCount} 进行中 · ${todoCount} 待办`}>
                            <span className="group-heading-name">
                              {group.label}
                              {group.archived ? " · 已归档项目" : ""}
                            </span>
                            <span className="group-heading-count">{group.tasks.length} 条</span>
                          </h2>
                          <span aria-hidden="true">状态</span>
                          <span aria-hidden="true">优先级</span>
                          <span aria-hidden="true">{contextHeading}</span>
                          <span aria-hidden="true">时间计划</span>
                          <span aria-hidden="true" />
                        </div>
                        <div className="task-list">
                          {group.tasks.map((task) => (
                            <TaskRow
                              key={task.id}
                              task={task}
                              primary={primary}
                              references={references}
                              completing={completingTaskId === task.id}
                              completionError={completionError?.taskId === task.id ? completionError.message : null}
                              onComplete={() => void completeFromRow(task)}
                              onReload={() => void loadHome().then(() => setCompletionError(null))}
                              onOpen={() =>
                                requestProtectedLeave(() => {
                                  setCreateOpen(false);
                                  setSelectedTask(task);
                                }, "switch-object")
                              }
                            />
                          ))}
                        </div>
                      </div>
                    </section>
                  );
                })
              )}
            </section>
          )}
        </>
      ) : (
        <LifecyclePanel
          view={lifecycleView}
          tasks={lifecycleTasks}
          loading={lifecycleLoading}
          error={lifecycleError}
          query={lifecycleQuery}
          onQueryChange={onLifecycleSearch}
          restoringTaskId={restoringTaskId}
          confirmId={restoreConfirmId}
          restoreError={restoreError}
          references={references}
          onConfirm={setRestoreConfirmId}
          onCancel={() => {
            setRestoreConfirmId(null);
            setRestoreError(null);
          }}
          onRestore={(task) => void restoreFromRow(task)}
          onRetry={() => void loadLifecycle(lifecycleView)}
          onOpen={(task) => void openLifecycleDetail(task)}
        />
      )}
      {createOpen ? (
        <CreateTaskPanel
          client={client}
          storeGeneration={storeGeneration}
          references={references}
          onSaved={loadHome}
          onClose={() => setCreateOpen(false)}
        />
      ) : null}
      {selectedTask ? (
        <DetailPanel
          externalFeedback={externalFeedback}
          key={`${selectedTask.id}:${detailEpoch}`}
          client={client}
          storeGeneration={storeGeneration}
          task={selectedTask}
          references={references}
          onRefresh={loadHome}
          onFieldSession={attachFieldSession}
          onFieldOperation={observeFieldOperation}
          onReferencesSnapshot={publishManagementSnapshot}
          onClose={() => {
            ++detailRequest.current;
            setSelectedTask(null);
          }}
          onTrashed={(root) => {
            showCompletionUndo(null);
            trashUndo.show(root);
          }}
          autoSaveDelayMs={autoSaveDelayMs}
        />
      ) : null}
      {lifecycleDetail ? (
        <ReadonlyDetailPanel
          restoreFeedback={
            <>
              {externalFeedback}
              {restoreRecovery.feedback}
            </>
          }
          task={lifecycleDetail.task}
          detail={lifecycleDetail.detail}
          references={references}
          restoring={restoringTaskId === lifecycleDetail.task.id}
          restoreError={restoreError?.taskId === lifecycleDetail.task.id ? restoreError.message : null}
          onRestore={() => void restoreFromRow(lifecycleDetail.task)}
          onClose={() => {
            detailRequest.current += 1;
            setLifecycleDetail(null);
            setLifecycleTrash((current) => (current?.operationId ? current : null));
          }}
          trashing={lifecycleTrash?.taskId === lifecycleDetail.task.id && lifecycleTrash.busy}
          trashError={lifecycleTrash?.taskId === lifecycleDetail.task.id ? lifecycleTrash.error || null : null}
          onTrash={() =>
            void trashLifecycleTask(
              lifecycleDetail.task,
              lifecycleTrash?.taskId === lifecycleDetail.task.id ? lifecycleTrash.operationId : undefined,
            )
          }
          trashRetry={lifecycleTrash?.taskId === lifecycleDetail.task.id && Boolean(lifecycleTrash.operationId)}
        />
      ) : null}
      {completionToast}
      {trashUndo.toast}
    </main>
  );
}
