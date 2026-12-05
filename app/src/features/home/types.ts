export type TaskStatus = "todo" | "in-progress" | "completed" | "archived";
export type TaskPriority = "urgent" | "high" | "normal" | "low" | null;
export type PrimaryDimension = "project" | "area" | "task-type";
export type SortDimension = "priority" | "due-date";

export interface OrderedLabel {
  id: string;
  name: string;
  order: number;
}
export interface HomeTask {
  id: string;
  title: string;
  status: TaskStatus;
  priority: TaskPriority;
  dueDate: string | null;
  nextAction?: string | null;
  version?: number;
  repairFields?: string[];
  createdAt: string;
  project: OrderedLabel | null;
  area: OrderedLabel | null;
  taskType: OrderedLabel | null;
}
export interface TaskGroup {
  key: string;
  label: string;
  tasks: HomeTask[];
}
