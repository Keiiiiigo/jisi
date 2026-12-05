import { createRoot } from "react-dom/client";
import { ConnectedHomePage } from "../../src/features/home/connected-home-page";
import { groupTasks } from "../../src/features/home/group-tasks";
import { sampleTasks } from "../../src/features/home/sample-tasks";
import type {
  GroupBy,
  HomeQuery,
  PersistedTask,
  ReferenceData,
  SortBy,
  WorkbenchClient,
} from "../../src/features/home/workbench-client";
import "../../src/styles.css";

const references: ReferenceData = {
  projects: [
    ...new Map(sampleTasks.flatMap((task) => (task.project ? [[task.project.id, task.project]] : []))).values(),
  ].map((item) => ({ id: item.id, name: item.name, sortOrder: item.order, version: 1 })),
  areas: [...new Map(sampleTasks.flatMap((task) => (task.area ? [[task.area.id, task.area]] : []))).values()].map(
    (item) => ({ id: item.id, name: item.name, sortOrder: item.order, version: 1 }),
  ),
  taskTypes: [
    ...new Map(sampleTasks.flatMap((task) => (task.taskType ? [[task.taskType.id, task.taskType]] : []))).values(),
  ].map((item) => ({ id: item.id, name: item.name, sortOrder: item.order, version: 1 })),
  readBoundary: 0,
};
const persisted = new Map(
  sampleTasks
    .filter((task) => task.status !== "completed" && task.status !== "archived")
    .map((task) => [
      task.id,
      {
        id: task.id,
        title: task.title,
        status: task.status === "in-progress" ? "in_progress" : "todo",
        priority: task.priority ?? "repair",
        timePlan: task.dueDate ? { kind: "dated", date: task.dueDate } : { kind: "unscheduled", date: null },
        nextAction: null,
        projectId: task.project?.id ?? null,
        areaId: task.area?.id ?? null,
        taskTypeId: task.taskType?.id ?? null,
        version: 1,
        repairFields: [],
        createdAt: task.createdAt,
      } satisfies PersistedTask,
    ]),
);
function query(groupBy: GroupBy, sortBy: SortBy): HomeQuery {
  const primary = groupBy === "task_type" ? "task-type" : groupBy;
  const sort = sortBy === "time_plan" ? "due-date" : "priority";
  return {
    readBoundary: 0,
    groups: groupTasks(sampleTasks, primary, sort).map((group) => ({
      key: group.key,
      label: group.label,
      archived: false,
      tasks: group.tasks.map((task) => persisted.get(task.id)!),
    })),
  };
}
const unavailable = async () => {
  throw { code: "preview_read_only", detail: "截图 fixture 不提供写入" };
};
const client: WorkbenchClient = {
  bootstrap: async (groupBy, sortBy) => ({ storeGeneration: "preview", references, home: query(groupBy, sortBy) }),
  queryHome: async (groupBy, sortBy) => query(groupBy, sortBy),
  createTask: unavailable,
  updateTask: unavailable,
  completeTask: unavailable,
  archiveTask: unavailable,
  queryTasksByLifecycle: unavailable,
  restoreTask: unavailable,
  reconcileTaskRestoreOperation: unavailable,
  moveTaskToTrash: unavailable,
  getTrashOperation: unavailable,
  getTaskWriteSnapshot: unavailable,
  reconcileTaskFieldOperation: unavailable,
  getManagementSnapshot: unavailable,
  createReference: unavailable,
  reconcileReferenceCreate: unavailable,
  getTaskDetail: unavailable,
  saveDraft: unavailable,
  discardDraft: unavailable,
  rebaseDraft: unavailable,
  saveDetail: unavailable,
  reconcileDetail: unavailable,
};
createRoot(document.getElementById("root")!).render(<ConnectedHomePage client={client} />);
