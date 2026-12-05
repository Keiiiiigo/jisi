import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import { ConnectedHomePage } from "../../src/features/home/connected-home-page";
import type { PersistedTask, TaskInput, WorkbenchClient } from "../../src/features/home/workbench-client";

const generation = "40000000-0000-4000-8000-000000000001";
const task: PersistedTask = {
  id: "30000000-0000-4000-8000-000000000001",
  title: "独立键序任务",
  status: "todo",
  priority: "normal",
  timePlan: { kind: "unscheduled", date: null },
  nextAction: null,
  projectId: null,
  areaId: null,
  taskTypeId: null,
  version: 1,
  repairFields: [],
  createdAt: "2026-08-30T00:00:00Z",
};
const journalKey = `workbench:task-field-recovery:${task.id}`;
beforeEach(() => {
  localStorage.clear();
  vi.restoreAllMocks();
  vi.unstubAllEnvs();
});

it("S0提交后重排snapshot保留S1，再改回S0必须clean且清journal而不重复写", async () => {
  let current = task;
  let release!: () => void;
  const client = {
    bootstrap: vi.fn(async () => ({
      storeGeneration: generation,
      references: { projects: [], areas: [], taskTypes: [], readBoundary: 1 },
      home: {
        readBoundary: current.version,
        groups: [{ key: "system-no-project", label: "无项目", archived: false, tasks: [current] }],
      },
    })),
    getTaskDetail: vi.fn(async () => ({
      taskId: task.id,
      version: 0,
      notes: "",
      links: [],
      draft: null,
      readBoundary: 1,
    })),
    getManagementSnapshot: vi.fn(async () => ({
      storeGeneration: generation,
      projectCollectionVersion: 0,
      areaCollectionVersion: 0,
      taskTypeCollectionVersion: 0,
      projects: [],
      areas: [],
      taskTypes: [],
      readBoundary: 1,
    })),
    updateTask: vi.fn(
      (_generation: string, fields: TaskInput, base: number, operationId: string) =>
        new Promise((resolve) => {
          release = () => {
            current = { ...fields, version: base + 1, repairFields: [], createdAt: task.createdAt };
            resolve({ operationId, commitSeq: base + 1, replayed: false });
          };
        }),
    ),
    getTaskWriteSnapshot: vi.fn(async () => ({
      version: 2,
      task: {
        taskTypeId: null,
        areaId: null,
        projectId: null,
        nextAction: null,
        timePlan: { date: null, kind: "unscheduled" as const },
        priority: "normal" as const,
        status: "todo" as const,
        title: "S0",
        id: task.id,
      },
    })),
  } as unknown as WorkbenchClient;
  render(<ConnectedHomePage client={client} />);
  fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
  fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "S0" } });
  fireEvent.click(screen.getByRole("button", { name: "保存任务" }));
  await waitFor(() => expect(client.updateTask).toHaveBeenCalledTimes(1));
  fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "S1" } });
  release();
  expect(screen.getByLabelText("任务标题")).toHaveValue("S1");
  await waitFor(() =>
    expect(JSON.parse(localStorage.getItem(journalKey)!)).toMatchObject({
      state: "editing",
      baseVersion: 2,
      editedFields: { title: "S1" },
    }),
  );
  fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "S0" } });
  await waitFor(() => {
    expect(screen.getByRole("button", { name: "保存任务" })).toBeDisabled();
    expect(screen.getByText("无更改")).toBeVisible();
    expect(localStorage.getItem(journalKey)).toBeNull();
  });
  expect(client.updateTask).toHaveBeenCalledTimes(1);
});
