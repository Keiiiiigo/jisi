import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, expect, it, vi } from "vitest";
import { ConnectedHomePage } from "../../src/features/home/connected-home-page";
import type { PersistedTask, WorkbenchClient } from "../../src/features/home/workbench-client";

/** 空备注在详情里收成「＋ 备注」；需要编辑备注时先展开。 */
async function findNotes() {
  await waitFor(() =>
    expect(screen.queryByRole("button", { name: "＋ 备注" }) ?? screen.queryByLabelText("详情备注")).toBeTruthy(),
  );
  const add = screen.queryByRole("button", { name: "＋ 备注" });
  if (add) fireEvent.click(add);
  return screen.getByLabelText("详情备注") as HTMLTextAreaElement;
}

const task: PersistedTask = {
  id: "30000000-0000-4000-8000-000000000001",
  title: "独立离开任务",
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
const generation = "40000000-0000-4000-8000-000000000001";
function fixture() {
  return {
    bootstrap: vi.fn(async () => ({
      storeGeneration: generation,
      references: { projects: [], areas: [], taskTypes: [], readBoundary: 1 },
      home: {
        readBoundary: 1,
        groups: [{ key: "system-no-project", label: "无项目", archived: false, tasks: [task] }],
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
    saveDraft: vi.fn(async () => undefined),
  } as unknown as WorkbenchClient;
}
beforeEach(() => {
  localStorage.clear();
  vi.restoreAllMocks();
});
it.each(["success", "failure"])("取消A后建立B，A的%s不得批准B或污染B反馈", async (outcome) => {
  const client = fixture();
  let finish!: () => void;
  vi.mocked(client.saveDraft).mockImplementationOnce(
    () =>
      new Promise((resolve, reject) => {
        finish = () =>
          outcome === "success" ? resolve(undefined) : reject({ code: "storage_unavailable", detail: "独立旧A错误" });
      }),
  );
  render(<ConnectedHomePage client={client} />);
  fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
  fireEvent.change(await findNotes(), { target: { value: "独立未提交备注" } });
  fireEvent.click(screen.getByRole("button", { name: "关闭任务详情" }));
  await waitFor(() => expect(client.saveDraft).toHaveBeenCalledTimes(1));
  fireEvent.click(screen.getByRole("button", { name: "取消离开" }));
  fireEvent.click(screen.getByRole("button", { name: "关闭任务详情" }));
  expect(screen.getByRole("group", { name: "离开前保存草稿" })).toBeVisible();
  await act(async () => {
    finish();
  });
  expect(screen.getByLabelText("详情备注")).toHaveValue("独立未提交备注");
  expect(screen.getByRole("group", { name: "离开前保存草稿" })).toBeVisible();
  expect(screen.queryByText(/独立旧A错误/)).not.toBeInTheDocument();
  expect(client.saveDraft).toHaveBeenCalledTimes(1);
  expect(screen.getByRole("button", { name: "保存草稿并离开" })).toBeEnabled();
  fireEvent.click(screen.getByRole("button", { name: "保存草稿并离开" }));
  await waitFor(() => expect(screen.queryByLabelText("详情备注")).not.toBeInTheDocument());
});
it.each(["ack", "unknown"])("%s期间离开反馈不得进入长期错误，原写1且S1保留", async (mode) => {
  const client = fixture();
  let finish!: () => void;
  const fields = {
    id: task.id,
    title: "独立S0",
    status: "todo" as const,
    priority: "normal" as const,
    timePlan: task.timePlan,
    nextAction: null,
    projectId: null,
    areaId: null,
    taskTypeId: null,
  };
  client.updateTask = vi.fn(
    (_generation, _fields, _base, operationId) =>
      new Promise<Awaited<ReturnType<WorkbenchClient["updateTask"]>>>((resolve, reject) => {
        finish = () =>
          mode === "ack"
            ? resolve({ operationId: operationId!, commitSeq: 2, replayed: false })
            : reject({ code: "transport_error", detail: "independent lost ACK" });
      }),
  );
  client.getTaskWriteSnapshot = vi.fn(async () => ({ task: fields, version: 2 }));
  client.reconcileTaskFieldOperation = vi.fn(async (_generation, operationId) => ({
    operationId,
    status: "committed" as const,
    commitSeq: 2,
    snapshot: { task: fields, version: 2 },
  }));
  render(<ConnectedHomePage client={client} />);
  fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
  fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "独立S0" } });
  fireEvent.click(screen.getByRole("button", { name: "保存任务" }));
  await waitFor(() => expect(client.updateTask).toHaveBeenCalledTimes(1));
  const originalOp = vi.mocked(client.updateTask).mock.calls[0][3];
  fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "独立S1" } });
  fireEvent.click(screen.getByRole("button", { name: "关闭任务详情" }));
  await screen.findByText(/save_in_progress/);
  expect(screen.queryByText(/草稿持久失败/)).not.toBeInTheDocument();
  if (mode === "ack") fireEvent.click(screen.getByRole("button", { name: "取消离开" }));
  await act(async () => {
    finish();
  });
  if (mode === "unknown") {
    await screen.findByText("保存结果待确认；请使用原操作对账或重试。");
    expect(screen.getByText(/save_in_progress/)).toBeVisible();
    fireEvent.click(screen.getByRole("button", { name: "重新对账" }));
    await waitFor(() => expect(client.reconcileTaskFieldOperation).toHaveBeenCalledTimes(1));
    expect(vi.mocked(client.reconcileTaskFieldOperation).mock.calls[0][1]).toBe(originalOp);
  }
  await waitFor(() => expect(screen.queryByText(/save_in_progress/)).not.toBeInTheDocument());
  expect(screen.getByLabelText("任务标题")).toHaveValue("独立S1");
  expect(client.updateTask).toHaveBeenCalledTimes(1);
  expect(screen.queryByText(/草稿持久失败/)).not.toBeInTheDocument();
});

it("真实storage失败取消后仍有错误证据且不批准离开", async () => {
  const client = fixture();
  vi.mocked(client.saveDraft).mockRejectedValueOnce({ code: "storage_unavailable", detail: "独立真实磁盘拒绝" });
  render(<ConnectedHomePage client={client} />);
  fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
  fireEvent.change(await findNotes(), { target: { value: "独立磁盘失败备注" } });
  fireEvent.click(screen.getByRole("button", { name: "关闭任务详情" }));
  await screen.findByText(/草稿持久失败.*独立真实磁盘拒绝/);
  fireEvent.click(screen.getByRole("button", { name: "取消离开" }));
  expect(screen.getByText(/草稿持久失败.*独立真实磁盘拒绝/)).toBeVisible();
  expect(screen.getByLabelText("详情备注")).toHaveValue("独立磁盘失败备注");
  expect(client.saveDraft).toHaveBeenCalledTimes(1);
});
