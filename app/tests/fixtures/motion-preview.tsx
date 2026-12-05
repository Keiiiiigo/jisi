/**
 * Browser-only harness for checking motion: the real home page with the motion runtime
 * installed and an in-memory client. `?n=500` sets how many tasks to generate.
 * Open via `npm run dev:web` → /tests/fixtures/motion-preview.html?n=500
 */
import { createRoot } from "react-dom/client";
import { ConnectedHomePage } from "../../src/features/home/connected-home-page";
import type {
  HomeQuery,
  PersistedTask,
  ReferenceData,
  SortBy,
  WorkbenchClient,
} from "../../src/features/home/workbench-client";
import { installMotion, installWindowFocusState } from "../../src/lib/motion/runtime";
import "../../src/styles.css";

const count = Number(new URLSearchParams(location.search).get("n") ?? 60);
const taskTypes = ["写作", "开发", "学习", "生活"].map((name, index) => ({
  id: `type-${index}`,
  name,
  sortOrder: index,
  version: 1,
}));
const references: ReferenceData = { projects: [], areas: [], taskTypes, readBoundary: 0 };
const priorities = ["urgent", "high", "normal", "low"] as const;
const tasks = new Map<string, PersistedTask>();
for (let index = 0; index < count; index += 1) {
  const id = `task-${index}`;
  tasks.set(id, {
    id,
    title: `第 ${index + 1} 条任务：整理动效验收清单`,
    status: index % 5 === 0 ? "in_progress" : "todo",
    priority: priorities[index % 4],
    timePlan:
      index % 3
        ? { kind: "dated", date: `2026-12-${String((index % 27) + 1).padStart(2, "0")}` }
        : { kind: "unscheduled", date: null },
    nextAction: null,
    projectId: null,
    areaId: null,
    taskTypeId: taskTypes[index % taskTypes.length].id,
    version: 1,
    repairFields: [],
    createdAt: "2026-11-29T00:00:00Z",
  });
}
const rank = { urgent: 0, high: 1, normal: 2, low: 3, repair: 4 } as const;
function query(_groupBy: unknown, sortBy: SortBy): HomeQuery {
  const sorted = [...tasks.values()].sort((left, right) =>
    sortBy === "priority"
      ? rank[left.priority] - rank[right.priority] || left.id.localeCompare(right.id)
      : (left.timePlan.date ?? "9").localeCompare(right.timePlan.date ?? "9"),
  );
  return {
    readBoundary: 0,
    groups: taskTypes.map((type) => ({
      key: type.id,
      label: type.name,
      archived: false,
      tasks: sorted.filter((task) => task.taskTypeId === type.id),
    })),
  };
}
const wait = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));
const unavailable = async () => {
  throw { code: "preview_read_only", detail: "动效预览不提供这项写入" };
};
const completed: PersistedTask[] = [];
const client: WorkbenchClient = {
  bootstrap: async (groupBy, sortBy) => ({ storeGeneration: "motion", references, home: query(groupBy, sortBy) }),
  queryHome: async (groupBy, sortBy) => query(groupBy, sortBy),
  createTask: unavailable,
  updateTask: unavailable,
  completeTask: async (_generation, taskId) => {
    await wait(30);
    const task = tasks.get(taskId);
    if (task) completed.push({ ...task, status: "completed", version: task.version + 1 });
    tasks.delete(taskId);
  },
  archiveTask: unavailable,
  queryTasksByLifecycle: async () => ({
    readBoundary: 0,
    total: completed.length,
    tasks: completed.map((task) => ({ task, lifecycleAt: "2026-11-29" })),
  }),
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

installWindowFocusState();
installMotion();
createRoot(document.getElementById("root")!).render(<ConnectedHomePage client={client} />);
