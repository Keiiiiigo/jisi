import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import { ConnectedHomePage } from "../../src/features/home/connected-home-page";
import type { PersistedTask, TaskInput, WorkbenchClient } from "../../src/features/home/workbench-client";

/** 空备注在详情里收成「＋ 备注」；需要编辑备注时先展开。 */
async function findNotes() {
  await waitFor(() =>
    expect(screen.queryByRole("button", { name: "＋ 备注" }) ?? screen.queryByLabelText("详情备注")).toBeTruthy(),
  );
  const add = screen.queryByRole("button", { name: "＋ 备注" });
  if (add) fireEvent.click(add);
  return screen.getByLabelText("详情备注") as HTMLTextAreaElement;
}

const generation = "96000000-0000-4000-8000-000000000001";
const task: PersistedTask = {
  id: "96000000-0000-4000-8000-000000000002",
  title: "独立保存分域",
  status: "todo",
  priority: "normal",
  timePlan: { kind: "unscheduled", date: null },
  nextAction: null,
  projectId: null,
  areaId: null,
  taskTypeId: null,
  version: 1,
  repairFields: [],
  createdAt: "2026-10-11T00:00:00Z",
};
beforeEach(() => {
  localStorage.clear();
  vi.restoreAllMocks();
});
function fixture() {
  let current = task;
  const client = {
    bootstrap: vi.fn(async () => ({
      storeGeneration: generation,
      references: { projects: [], areas: [], taskTypes: [], readBoundary: 1 },
      home: {
        readBoundary: current.version,
        groups: [{ key: "system-no-project", label: "无项目", archived: false, tasks: [current] }],
      },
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
    getTaskDetail: vi.fn(async () => ({
      taskId: task.id,
      version: 0,
      notes: "",
      links: [],
      draft: null,
      readBoundary: 1,
    })),
    updateTask: vi.fn(async (_generation: string, input: TaskInput, base: number, operationId: string) => {
      current = { ...input, version: base + 1, repairFields: [], createdAt: task.createdAt };
      return { operationId, commitSeq: base + 1, replayed: false };
    }),
    getTaskWriteSnapshot: vi.fn(async () => ({ task: current, version: current.version })),
    saveDraft: vi.fn(async () => undefined),
    saveDetail: vi.fn(async (_generation, _id, _base, _draftId, _expected, operationId) => ({
      operationId,
      status: "committed",
      detailVersion: 1,
      commitSeq: 3,
      errorCode: null,
      reconcileAfter: null,
    })),
  } as unknown as WorkbenchClient;
  return client;
}
it("one save sends fields then notes; later notes stay dirty and only notes are resent", async () => {
  const client = fixture();
  let release!: () => void;
  vi.mocked(client.saveDetail).mockImplementation(
    (_generation, _id, _base, _draft, _expected, op) =>
      new Promise((resolve) => {
        release = () =>
          resolve({
            operationId: op,
            status: "committed",
            detailVersion: 1,
            commitSeq: 3,
            errorCode: null,
            reconcileAfter: null,
          });
      }),
  );
  render(<ConnectedHomePage client={client} />);
  fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
  await findNotes();
  fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "信息 S0" } });
  fireEvent.change(screen.getByLabelText("详情备注"), { target: { value: "备注 S0" } });
  fireEvent.click(screen.getByRole("button", { name: "保存任务" }));
  await waitFor(() => expect(client.saveDetail).toHaveBeenCalledTimes(1));
  expect(client.updateTask).toHaveBeenCalledTimes(1);
  fireEvent.change(screen.getByLabelText("详情备注"), { target: { value: "备注 S1" } });
  await act(async () => release());
  expect(screen.getByLabelText("任务标题")).toHaveValue("信息 S0");
  expect(screen.getByLabelText("详情备注")).toHaveValue("备注 S1");
  expect(vi.mocked(client.saveDetail).mock.calls[0][6]).toMatchObject({ notes: "备注 S0" });
  await waitFor(() => expect(screen.getByRole("button", { name: "保存任务" })).toBeEnabled());
  expect(screen.getByText("有未保存更改")).toBeVisible();
  fireEvent.click(screen.getByRole("button", { name: "保存任务" }));
  await waitFor(() => expect(client.saveDetail).toHaveBeenCalledTimes(2));
  expect(client.updateTask).toHaveBeenCalledTimes(1);
  expect(vi.mocked(client.saveDetail).mock.calls[1][6]).toMatchObject({ notes: "备注 S1" });
});
