import { validateTaskWriteSnapshot, type TaskInput } from "./workbench-client";

export interface NewTaskDraft {
  version: 1;
  generation: string;
  revision: number;
  task: TaskInput;
  created: { task: TaskInput; version: number } | null;
  pending: {
    operationId: string;
    task: TaskInput;
    revision: number;
    baseVersion: number | null;
    state: "pending" | "sync_pending" | "explicit_failed" | "conflict";
  } | null;
}
export const newTaskDraftKey = (generation: string) => `workbench:new-task-draft:${generation}`;
const uuid = (value: unknown) =>
  typeof value === "string" && /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(value);
const validTask = (value: unknown) => {
  const task = validateTaskWriteSnapshot({ task: value, version: 1 }).task;
  if (!uuid(task.id)) throw new Error("invalid task identity");
  return task;
};
export function readNewTaskDraft(raw: string, generation: string): NewTaskDraft {
  const value: NewTaskDraft = JSON.parse(raw);
  if (
    !value ||
    value.version !== 1 ||
    value.generation !== generation ||
    !Number.isSafeInteger(value.revision) ||
    value.revision < 0 ||
    !Object.hasOwn(value, "created") ||
    !Object.hasOwn(value, "pending") ||
    Object.keys(value).some((key) => !["version", "generation", "revision", "task", "created", "pending"].includes(key))
  )
    throw new Error("invalid draft binding");
  validTask(value.task);
  if (
    (value.created !== null && (typeof value.created !== "object" || Array.isArray(value.created))) ||
    (value.pending !== null && (typeof value.pending !== "object" || Array.isArray(value.pending)))
  )
    throw new Error("invalid draft recovery state");
  if (value.created) {
    validTask(value.created.task);
    if (
      value.created.task.id !== value.task.id ||
      !Number.isSafeInteger(value.created.version) ||
      value.created.version < 1
    )
      throw new Error("invalid created binding");
  }
  if (value.pending) {
    if (
      Object.keys(value.pending).some(
        (key) => !["operationId", "task", "revision", "baseVersion", "state"].includes(key),
      )
    )
      throw new Error("invalid pending fields");
    validTask(value.pending.task);
    if (
      !uuid(value.pending.operationId) ||
      value.pending.task.id !== value.task.id ||
      !Number.isSafeInteger(value.pending.revision) ||
      value.pending.revision > value.revision ||
      value.pending.revision < 0 ||
      !["pending", "sync_pending", "explicit_failed", "conflict"].includes(value.pending.state) ||
      (value.pending.baseVersion !== null &&
        (!Number.isSafeInteger(value.pending.baseVersion) || value.pending.baseVersion < 1))
    )
      throw new Error("invalid pending binding");
  }
  return value;
}
