import type { HomeTask, PrimaryDimension, SortDimension, TaskGroup, TaskPriority } from "./types";

interface Bucket {
  key: string;
  label: string;
  order: number;
  isSystem: boolean;
}
const priorityOrder: Record<Exclude<TaskPriority, null>, number> = { urgent: 0, high: 1, normal: 2, low: 3 };

function primaryBucket(task: HomeTask, dimension: PrimaryDimension): Bucket {
  if (dimension === "project") {
    return task.project
      ? { key: task.project.id, label: task.project.name, order: task.project.order, isSystem: false }
      : { key: "system-no-project", label: "无项目", order: Number.MAX_SAFE_INTEGER, isSystem: true };
  }
  const value = dimension === "area" ? task.area : task.taskType;
  const missingLabel = dimension === "area" ? "未分领域" : "未分类型";
  return value
    ? { key: value.id, label: value.name, order: value.order, isSystem: false }
    : { key: `system-${dimension}`, label: missingLabel, order: Number.MAX_SAFE_INTEGER, isSystem: true };
}

function comparePrimary(left: Bucket, right: Bucket, dimension: PrimaryDimension): number {
  if (left.isSystem !== right.isSystem) return left.isSystem ? 1 : -1;
  return left.order - right.order || left.label.localeCompare(right.label, "zh-CN");
}

function validDateValue(value: string | null): number | null {
  if (!value || !/^\d{4}-\d{2}-\d{2}$/.test(value)) return null;
  const [year, month, day] = value.split("-").map(Number);
  const date = new Date(Date.UTC(year, month - 1, day));
  return date.getUTCFullYear() === year && date.getUTCMonth() === month - 1 && date.getUTCDate() === day
    ? date.getTime()
    : null;
}

function dateRank(task: HomeTask): [number, number] {
  if (task.dueDate === null) return [1, 0];
  const value = validDateValue(task.dueDate);
  return value === null ? [2, 0] : [0, value];
}

function priorityRank(priority: TaskPriority): number {
  return priority === null ? 4 : priorityOrder[priority];
}

function compareCreatedAndId(left: HomeTask, right: HomeTask): number {
  return left.createdAt.localeCompare(right.createdAt) || left.id.localeCompare(right.id);
}

export function compareTasks(left: HomeTask, right: HomeTask, sort: SortDimension): number {
  const leftDate = dateRank(left);
  const rightDate = dateRank(right);
  if (sort === "priority") {
    return (
      priorityRank(left.priority) - priorityRank(right.priority) ||
      leftDate[0] - rightDate[0] ||
      leftDate[1] - rightDate[1] ||
      compareCreatedAndId(left, right)
    );
  }
  return (
    leftDate[0] - rightDate[0] ||
    leftDate[1] - rightDate[1] ||
    priorityRank(left.priority) - priorityRank(right.priority) ||
    compareCreatedAndId(left, right)
  );
}

export function unfinishedUniqueTasks(tasks: readonly HomeTask[]): HomeTask[] {
  const seen = new Set<string>();
  return tasks.filter((task) => {
    if (task.status === "completed" || task.status === "archived" || seen.has(task.id)) return false;
    seen.add(task.id);
    return true;
  });
}

export function groupTasks(tasks: readonly HomeTask[], primary: PrimaryDimension, sort: SortDimension): TaskGroup[] {
  const primaryMap = new Map<string, { bucket: Bucket; tasks: HomeTask[] }>();
  for (const task of unfinishedUniqueTasks(tasks)) {
    const bucket = primaryBucket(task, primary);
    const entry = primaryMap.get(bucket.key) ?? { bucket, tasks: [] };
    entry.tasks.push(task);
    primaryMap.set(bucket.key, entry);
  }
  return [...primaryMap.values()]
    .sort((a, b) => comparePrimary(a.bucket, b.bucket, primary))
    .map(({ bucket, tasks: groupedTasks }) => ({
      key: bucket.key,
      label: bucket.label,
      tasks: [...groupedTasks].sort((left, right) => compareTasks(left, right, sort)),
    }));
}
