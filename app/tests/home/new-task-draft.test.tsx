import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, afterEach, expect, it, vi } from "vitest";
import { ConnectedHomePage } from "../../src/features/home/connected-home-page";
import { tauriWorkbenchClient, type TaskInput, type PersistedTask } from "../../src/features/home/workbench-client";
import { requestProtectedLeave } from "../../src/features/editing/leave-protection";

/** 空的下一步行动在详情里收成「＋ 下一步行动」；需要编辑时先展开。 */
function nextActionField() {
  const add = screen.queryByRole("button", { name: "＋ 下一步行动" });
  if (add) fireEvent.click(add);
  return screen.getByLabelText("下一步行动") as HTMLInputElement;
}

const generation = "81000000-0000-4000-8000-000000000001";
const key = `workbench:new-task-draft:${generation}`;
function api() {
  const rows: PersistedTask[] = [];
  const home = () => ({
    readBoundary: rows.length,
    groups: rows.length ? [{ key: "none", label: "无项目", archived: false, tasks: [...rows] }] : [],
  });
  const client = {
    ...tauriWorkbenchClient,
    bootstrap: vi.fn(async () => ({
      storeGeneration: generation,
      references: { projects: [], areas: [], taskTypes: [], readBoundary: 0 },
      home: home(),
    })),
    queryHome: vi.fn(async () => home()),
    createTask: vi.fn(async (_g: string, input: TaskInput, _op?: string) => {
      rows.push({ ...input, repairFields: [], version: 1, createdAt: "2026-10-11T00:00:00Z" });
    }),
    getTaskWriteSnapshot: vi.fn(async (id: string) => {
      const row = rows.find((r) => r.id === id);
      if (!row) throw { code: "not_found", detail: "missing" };
      return {
        task: {
          id: row.id,
          title: row.title,
          status: "todo" as const,
          priority: "normal" as const,
          timePlan: row.timePlan,
          nextAction: row.nextAction,
          projectId: row.projectId,
          areaId: row.areaId,
          taskTypeId: row.taskTypeId,
        },
        version: row.version,
      };
    }),
    saveDraft: vi.fn(async () => undefined),
    queryTasksByLifecycle: vi.fn(async () => ({ readBoundary: 0, total: 0, tasks: [] })),
  };
  return { client, rows };
}
async function open(client: ReturnType<typeof api>["client"]) {
  const view = render(<ConnectedHomePage client={client} />);
  fireEvent.click(await screen.findByRole("button", { name: "创建第一条任务" }));
  return view;
}
beforeEach(() => localStorage.clear());
afterEach(() => vi.restoreAllMocks());

it("new-task X and remount preserve local identity and fields with zero database creation", async () => {
  const h = api();
  const view = await open(h.client);
  fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "review-unsubmitted" } });
  fireEvent.change(nextActionField(), { target: { value: "review-next" } });
  const before = JSON.parse(localStorage.getItem(key)!);
  expect(before.task.title).toBe("review-unsubmitted");
  fireEvent.click(screen.getByRole("button", { name: "关闭新建任务" }));
  expect(screen.queryByLabelText("新建任务面板")).not.toBeInTheDocument();
  view.unmount();
  await open(h.client);
  expect(screen.getByLabelText("任务标题")).toHaveValue("review-unsubmitted");
  expect(nextActionField()).toHaveValue("review-next");
  expect(JSON.parse(localStorage.getItem(key)!).task.id).toBe(before.task.id);
  expect(h.rows).toEqual([]);
  expect(h.client.createTask).not.toHaveBeenCalled();
  expect(h.client.saveDraft).not.toHaveBeenCalled();
});

it("storage refusal blocks create and leave, then recovered storage permits a new leave request", async () => {
  const h = api();
  await open(h.client);
  const storage = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
    throw new DOMException("review-quota", "QuotaExceededError");
  });
  fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "review-quota-input" } });
  fireEvent.click(screen.getByRole("button", { name: "创建任务" }));
  const leave = vi.fn();
  await act(async () => {
    requestProtectedLeave(leave, "navigate");
  });
  expect(leave).not.toHaveBeenCalled();
  expect(h.client.createTask).not.toHaveBeenCalled();
  expect(screen.getByLabelText("任务标题")).toHaveValue("review-quota-input");
  storage.mockRestore();
  await act(async () => {
    requestProtectedLeave(leave, "navigate");
  });
  expect(leave).toHaveBeenCalledTimes(1);
  expect(h.rows).toEqual([]);
});

it("unknown can leave durably and remount without dispatch; retry keeps original operation and S0 despite S1", async () => {
  const h = api();
  h.client.createTask.mockRejectedValueOnce({ code: "result_unknown", detail: "review-ack-lost" });
  const view = await open(h.client);
  fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "review-S0" } });
  const button = screen.getByRole("button", { name: "创建任务" });
  fireEvent.click(button);
  fireEvent.click(button);
  await screen.findByRole("button", { name: "核对并重试原请求" });
  expect(h.client.createTask).toHaveBeenCalledTimes(1);
  const first = structuredClone(h.client.createTask.mock.calls[0]);
  fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "review-S1" } });
  const leave = vi.fn();
  await act(async () => {
    requestProtectedLeave(leave, "navigate");
  });
  expect(leave).toHaveBeenCalledTimes(1);
  const durable = JSON.parse(localStorage.getItem(key)!);
  expect(durable.pending.task.title).toBe("review-S0");
  expect(durable.task.title).toBe("review-S1");
  expect(durable.pending.operationId).toBe(first[2]);
  view.unmount();
  await open(h.client);
  expect(h.client.createTask).toHaveBeenCalledTimes(1);
  expect(screen.getByLabelText("任务标题")).toHaveValue("review-S1");
  fireEvent.click(screen.getByRole("button", { name: "核对并重试原请求" }));
  await waitFor(() => expect(h.client.createTask).toHaveBeenCalledTimes(2));
  expect(h.client.createTask.mock.calls[1]).toEqual(first);
  await screen.findByRole("button", { name: "保存任务" });
  expect(screen.getByLabelText("任务标题")).toHaveValue("review-S1");
  expect(h.rows).toHaveLength(1);
  expect(h.rows[0].title).toBe("review-S0");
});
