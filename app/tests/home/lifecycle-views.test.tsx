import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
const { invoke } = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke }));
import { ConnectedHomePage } from "../../src/features/home/connected-home-page";
import type {
  Bootstrap,
  HomeQuery,
  LifecycleTasks,
  PersistedTask,
  ReferenceData,
  TaskInput,
  WorkbenchClient,
} from "../../src/features/home/workbench-client";
import { listJournals, writeJournal } from "../../src/features/capture/recovery-journal";

beforeEach(() => {
  localStorage.clear();
  invoke.mockReset();
  invoke.mockResolvedValue(null);
});
afterEach(() => vi.restoreAllMocks());

const references: ReferenceData = { projects: [], areas: [], taskTypes: [], readBoundary: 0 };
const active: PersistedTask = {
  id: "10000000-0000-4000-8000-000000000001",
  title: "进行中的任务",
  status: "in_progress",
  priority: "high",
  timePlan: { kind: "unscheduled", date: null },
  nextAction: null,
  projectId: null,
  areaId: null,
  taskTypeId: null,
  version: 1,
  repairFields: [],
  createdAt: "2026-08-30T00:00:00Z",
};
const completed: PersistedTask = {
  id: "20000000-0000-4000-8000-000000000001",
  title: "已完成的任务",
  status: "completed",
  priority: "normal",
  timePlan: { kind: "dated", date: "2026-08-28" },
  nextAction: null,
  projectId: null,
  areaId: null,
  taskTypeId: null,
  version: 1,
  repairFields: [],
  createdAt: "2026-08-30T00:00:00Z",
};
const archived: PersistedTask = {
  id: "30000000-0000-4000-8000-000000000001",
  title: "已归档的任务",
  status: "archived",
  priority: "low",
  timePlan: { kind: "unscheduled", date: null },
  nextAction: null,
  projectId: null,
  areaId: null,
  taskTypeId: null,
  version: 1,
  repairFields: [],
  createdAt: "2026-08-30T00:00:00Z",
};

function makeClient() {
  const home: HomeQuery = {
    readBoundary: 1,
    groups: [{ key: "system-no-project", label: "无项目", archived: false, tasks: [active] }],
  };
  const completedView = (): LifecycleTasks => ({
    readBoundary: 1,
    total: 1,
    tasks: [{ task: completed, lifecycleAt: "2026-08-28T10:00:00Z" }],
  });
  const archivedView = (): LifecycleTasks => ({
    readBoundary: 1,
    total: 1,
    tasks: [{ task: archived, lifecycleAt: "2026-08-29T10:00:00Z" }],
  });
  const queryTasksByLifecycle = vi.fn(async (view: "completed" | "archived") =>
    view === "completed" ? completedView() : archivedView(),
  );
  const restoreTask = vi.fn(async (_generation: string, _taskId: string, _version: number, operationId: string) => ({
    operationId,
    commitSeq: 2,
    replayed: false,
  }));
  const unavailable = vi.fn(async () => {
    throw { code: "unavailable", detail: "fixture" };
  });
  const client: WorkbenchClient = {
    bootstrap: vi.fn(
      async (): Promise<Bootstrap> => ({ storeGeneration: "40000000-0000-4000-8000-000000000001", references, home }),
    ),
    queryHome: vi.fn(async () => home),
    createTask: unavailable,
    updateTask: vi.fn(async () => ({ operationId: "1", commitSeq: 1, replayed: false })),
    getTaskWriteSnapshot: vi.fn(async (id) => ({
      task: { ...(id === completed.id ? completed : archived), status: "todo" } as TaskInput,
      version: 2,
    })),
    reconcileTaskFieldOperation: vi.fn(async () => ({
      operationId: "1",
      status: "committed" as const,
      commitSeq: 1,
      snapshot: null,
    })),
    getManagementSnapshot: vi.fn(async () => ({
      storeGeneration: "1",
      projectCollectionVersion: 0,
      areaCollectionVersion: 0,
      taskTypeCollectionVersion: 0,
      projects: [],
      areas: [],
      taskTypes: [],
      readBoundary: 0,
    })),
    createReference: unavailable,
    reconcileReferenceCreate: unavailable,
    completeTask: vi.fn(async () => undefined),
    archiveTask: vi.fn(async () => undefined),
    queryTasksByLifecycle,
    restoreTask,
    reconcileTaskRestoreOperation: vi.fn(async (_generation, operationId) => ({
      operationId,
      status: "not_found" as const,
      commitSeq: null,
      snapshot: null,
    })),
    moveTaskToTrash: vi.fn(async () => ({
      operationId: "1",
      outcome: "committed" as const,
      rootKind: "task" as const,
      rootId: "1",
      objectVersion: 1,
      errorCode: null,
      replayed: false,
    })),
    getTrashOperation: vi.fn(async () => null),
    getTaskDetail: vi.fn(async () => ({ taskId: "1", version: 0, notes: "", links: [], draft: null, readBoundary: 0 })),
    saveDraft: vi.fn(async () => undefined),
    discardDraft: vi.fn(async () => undefined),
    rebaseDraft: vi.fn(async () => undefined),
    saveDetail: vi.fn(async () => ({
      operationId: "1",
      status: "committed" as const,
      detailVersion: 1,
      commitSeq: 1,
      errorCode: null,
      reconcileAfter: null,
    })),
    reconcileDetail: vi.fn(async () => ({
      operationId: "1",
      status: "committed" as const,
      detailVersion: 1,
      commitSeq: 1,
      errorCode: null,
      reconcileAfter: null,
    })),
  };
  return { client, queryTasksByLifecycle, restoreTask };
}

describe("任务生命周期三视图", () => {
  it("恢复成功后后台读到同任务新生命周期版本即撤下已过期成功条", async () => {
    const { client } = makeClient();
    render(<ConnectedHomePage client={client} />);
    await screen.findByText(active.title);
    fireEvent.click(screen.getByRole("tab", { name: "已完成" }));
    fireEvent.click(await screen.findByRole("button", { name: `查看 ${completed.title} 详情` }));
    fireEvent.click(await screen.findByRole("button", { name: "恢复为未完成" }));
    await screen.findByText(/任务恢复已提交并同步/);
    vi.mocked(client.queryTasksByLifecycle).mockResolvedValue({
      readBoundary: 3,
      total: 1,
      tasks: [{ task: { ...completed, version: 3 }, lifecycleAt: "2026-09-27T01:00:00Z" }],
    });
    fireEvent.focus(window);
    await waitFor(() => expect(screen.queryByText(/任务恢复已提交并同步/)).not.toBeInTheDocument());
    expect(listJournals("task.restore")).toHaveLength(0);
  });

  it("切到新视图后迟到的恢复成功不能在新上下文冒出旧成功条", async () => {
    const { client } = makeClient();
    let release!: () => void;
    vi.mocked(client.restoreTask).mockImplementation(async (_generation, _taskId, _version, operationId) => {
      await new Promise<void>((resolve) => {
        release = resolve;
      });
      return { operationId, commitSeq: 2, replayed: false };
    });
    render(<ConnectedHomePage client={client} />);
    await screen.findByText(active.title);
    fireEvent.click(screen.getByRole("tab", { name: "已完成" }));
    fireEvent.click(await screen.findByRole("button", { name: `查看 ${completed.title} 详情` }));
    fireEvent.click(await screen.findByRole("button", { name: "恢复为未完成" }));
    await waitFor(() => expect(client.restoreTask).toHaveBeenCalledTimes(1));
    fireEvent.click(screen.getByRole("tab", { name: "已归档" }));
    await screen.findByText(archived.title);
    await act(async () => release());
    await waitFor(() => expect(listJournals("task.restore")).toHaveLength(0));
    expect(screen.queryByText(/任务恢复已提交并同步/)).not.toBeInTheDocument();
  });

  it("unknown 恢复切换视图并打开其他详情仍保留原操作和可达对账出口", async () => {
    const { client } = makeClient();
    vi.mocked(client.restoreTask).mockRejectedValue({ code: "transport_error", detail: "合成未知回执" });
    render(<ConnectedHomePage client={client} />);
    await screen.findByText(active.title);
    fireEvent.click(screen.getByRole("tab", { name: "已完成" }));
    fireEvent.click(await screen.findByRole("button", { name: `查看 ${completed.title} 详情` }));
    fireEvent.click(await screen.findByRole("button", { name: "恢复为未完成" }));
    await screen.findByText(/恢复结果待确认/);
    const original = listJournals("task.restore")[0];
    fireEvent.click(screen.getByRole("button", { name: "关闭任务详情" }));
    fireEvent.click(screen.getByRole("tab", { name: "已归档" }));
    fireEvent.click(await screen.findByRole("button", { name: `查看 ${archived.title} 详情` }));
    const panel = await screen.findByLabelText(`${archived.title} 详情面板`);
    fireEvent.click(within(panel).getByRole("button", { name: "对账恢复操作" }));
    await waitFor(() =>
      expect(client.reconcileTaskRestoreOperation).toHaveBeenCalledWith(
        original.storeGeneration,
        original.operationId,
        completed.id,
        completed.version,
      ),
    );
    expect(listJournals("task.restore")[0].operationId).toBe(original.operationId);
    expect(client.restoreTask).toHaveBeenCalledTimes(1);
  });

  it("恢复成功后再完成并打开新版本详情，不沿用旧恢复成功与离开列表提示", async () => {
    const { client } = makeClient();
    let current = { ...archived };
    vi.mocked(client.bootstrap).mockImplementation(async () => ({
      storeGeneration: "40000000-0000-4000-8000-000000000001",
      references,
      home: {
        readBoundary: current.version,
        groups:
          current.status === "todo"
            ? [{ key: "system-no-project", label: "无项目", archived: false, tasks: [current] }]
            : [],
      },
    }));
    vi.mocked(client.queryTasksByLifecycle).mockImplementation(async (view) => ({
      readBoundary: current.version,
      total: current.status === view ? 1 : 0,
      tasks: current.status === view ? [{ task: current, lifecycleAt: "2026-09-27T00:00:00Z" }] : [],
    }));
    vi.mocked(client.restoreTask).mockImplementation(async (_generation, _id, _version, operationId) => {
      current = { ...current, status: "todo", version: current.version + 1 };
      return { operationId, commitSeq: current.version, replayed: false };
    });
    vi.mocked(client.getTaskWriteSnapshot).mockImplementation(async () => ({
      task: current as TaskInput,
      version: current.version,
    }));
    vi.mocked(client.completeTask).mockImplementation(async () => {
      current = { ...current, status: "completed", version: current.version + 1 };
    });
    render(<ConnectedHomePage client={client} />);
    await screen.findByText("还没有任务");
    fireEvent.click(screen.getByRole("tab", { name: "已归档" }));
    fireEvent.click(await screen.findByRole("button", { name: `查看 ${archived.title} 详情` }));
    fireEvent.click(await screen.findByRole("button", { name: "恢复为未完成" }));
    expect(await screen.findByText(/任务恢复已提交并同步/)).toBeVisible();
    fireEvent.click(screen.getByRole("button", { name: "查看已恢复任务" }));
    fireEvent.click(await screen.findByRole("button", { name: `打开 ${archived.title} 详情` }));
    fireEvent.click(await screen.findByRole("button", { name: "完成" }));
    await waitFor(() => expect(client.completeTask).toHaveBeenCalledTimes(1));
    await waitFor(() => expect(screen.queryByLabelText("任务标题")).not.toBeInTheDocument());
    fireEvent.click(screen.getByRole("tab", { name: "已完成" }));
    fireEvent.click(await screen.findByRole("button", { name: `查看 ${archived.title} 详情` }));
    expect(await screen.findByText("已完成", { selector: ".section-title span" })).toBeVisible();
    expect(screen.queryByText(/版本 v/)).not.toBeInTheDocument();
    expect(screen.queryByText(/任务恢复已提交并同步/)).not.toBeInTheDocument();
    expect(screen.queryByText(/任务已离开当前列表/)).not.toBeInTheDocument();
  });

  it.each(["已完成", "已归档"])("%s 后台刷新保留搜索条件，失败保留列表并允许重试", async (label) => {
    const { client } = makeClient();
    render(<ConnectedHomePage client={client} />);
    await screen.findByText(active.title);
    fireEvent.click(screen.getByRole("tab", { name: label }));
    const original = label === "已完成" ? completed : archived;
    await screen.findByText(original.title);
    vi.mocked(client.queryTasksByLifecycle).mockRejectedValueOnce(new Error("合成读取失败"));
    fireEvent.focus(window);
    expect(await screen.findByRole("button", { name: "重试刷新" })).toBeVisible();
    expect(screen.getByText(original.title)).toBeVisible();
    vi.mocked(client.queryTasksByLifecycle).mockResolvedValue({
      storeGeneration: "40000000-0000-4000-8000-000000000001",
      readBoundary: 2,
      total: 1,
      tasks: [{ task: { ...original, title: "外部终态更新", version: 2 }, lifecycleAt: "2026-09-27T00:00:00Z" }],
    });
    fireEvent.click(screen.getByRole("button", { name: "重试刷新" }));
    expect(await screen.findByText("外部终态更新")).toBeVisible();
  });

  it("250ms 内切视图先持久化快速记录，写入期间继续输入也保留", async () => {
    let release!: () => void;
    invoke.mockImplementation(async (command: string) => {
      if (command === "save_capture_draft")
        await new Promise<void>((resolve) => {
          release = resolve;
        });
      return null;
    });
    const { client } = makeClient();
    render(<ConnectedHomePage client={client} />);
    const input = await screen.findByLabelText("快速记录内容");
    fireEvent.change(input, { target: { value: "输入S0" } });
    fireEvent.click(screen.getByRole("tab", { name: "已完成" }));
    await waitFor(() =>
      expect(invoke).toHaveBeenCalledWith(
        "save_capture_draft",
        expect.objectContaining({ args: expect.objectContaining({ text: "输入S0" }) }),
      ),
    );
    expect(screen.getByRole("tab", { name: "未完成" })).toHaveAttribute("aria-selected", "true");
    fireEvent.change(input, { target: { value: "最新S1" } });
    await act(async () => release());
    await waitFor(() =>
      expect(invoke).toHaveBeenCalledWith(
        "save_capture_draft",
        expect.objectContaining({ args: expect.objectContaining({ text: "最新S1" }) }),
      ),
    );
    expect(input).toHaveValue("最新S1");
    await act(async () => release());
    await screen.findByText("已完成的任务");
  });

  it("快速记录草稿失败留在原视图并保留输入", async () => {
    invoke.mockImplementation(async (command: string) => {
      if (command === "save_capture_draft") throw { code: "storage_unavailable", detail: "synthetic" };
      return null;
    });
    const { client } = makeClient();
    render(<ConnectedHomePage client={client} />);
    const input = await screen.findByLabelText("快速记录内容");
    fireEvent.change(input, { target: { value: "失败不可丢" } });
    fireEvent.click(screen.getByRole("tab", { name: "已完成" }));
    await screen.findByText(/已阻止离开/);
    expect(input).toHaveValue("失败不可丢");
    expect(screen.getByRole("tab", { name: "未完成" })).toHaveAttribute("aria-selected", "true");
    expect(client.queryTasksByLifecycle).not.toHaveBeenCalled();
  });

  it("旧请求错误和 finally 不清除新查询 loading", async () => {
    const { client } = makeClient();
    let rejectOld!: (value: unknown) => void;
    let finishNew!: (value: LifecycleTasks) => void;
    vi.mocked(client.queryTasksByLifecycle)
      .mockImplementationOnce(
        () =>
          new Promise((_resolve, reject) => {
            rejectOld = reject;
          }),
      )
      .mockImplementationOnce(
        () =>
          new Promise((resolve) => {
            finishNew = resolve;
          }),
      );
    render(<ConnectedHomePage client={client} />);
    await screen.findByText("进行中的任务");
    fireEvent.click(screen.getByRole("tab", { name: "已完成" }));
    fireEvent.click(screen.getByRole("tab", { name: "已归档" }));
    await act(async () => rejectOld({ code: "old_error", detail: "stale" }));
    expect(screen.queryByText(/old_error/)).not.toBeInTheDocument();
    expect(screen.getByText(/正在加载/)).toBeVisible();
    await act(async () => finishNew({ readBoundary: 1, total: 1, tasks: [{ task: archived, lifecycleAt: null }] }));
    expect(screen.getByText("已归档的任务")).toBeVisible();
  });

  it("卸载会取消尚未派发的搜索timer", async () => {
    const { client, queryTasksByLifecycle } = makeClient();
    const page = render(<ConnectedHomePage client={client} />);
    await screen.findByText("进行中的任务");
    fireEvent.click(screen.getByRole("tab", { name: "已完成" }));
    await screen.findByText("已完成的任务");
    fireEvent.change(screen.getByLabelText("搜索已完成任务"), { target: { value: "不应派发" } });
    page.unmount();
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 250));
    });
    expect(queryTasksByLifecycle).toHaveBeenCalledTimes(1);
  });
  it("旧视图迟到响应不能覆盖最新视图", async () => {
    const { client } = makeClient();
    let finish!: (value: LifecycleTasks) => void;
    vi.mocked(client.queryTasksByLifecycle).mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          finish = resolve;
        }),
    );
    render(<ConnectedHomePage client={client} />);
    await screen.findByText("进行中的任务");
    fireEvent.click(screen.getByRole("tab", { name: "已完成" }));
    fireEvent.click(screen.getByRole("tab", { name: "已归档" }));
    await screen.findByText("已归档的任务");
    await act(async () => finish({ readBoundary: 1, total: 1, tasks: [{ task: completed, lifecycleAt: null }] }));
    expect(screen.getByText("已归档的任务")).toBeVisible();
    expect(screen.queryByText("已完成的任务")).not.toBeInTheDocument();
  });

  it("切视图取消旧搜索定时器", async () => {
    const { client, queryTasksByLifecycle } = makeClient();
    render(<ConnectedHomePage client={client} />);
    await screen.findByText("进行中的任务");
    fireEvent.click(screen.getByRole("tab", { name: "已完成" }));
    await screen.findByText("已完成的任务");
    fireEvent.change(screen.getByLabelText("搜索已完成任务"), { target: { value: "旧搜索" } });
    fireEvent.click(screen.getByRole("tab", { name: "已归档" }));
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 250));
    });
    expect(queryTasksByLifecycle).not.toHaveBeenCalledWith("completed", "旧搜索");
    expect(screen.getByText("已归档的任务")).toBeVisible();
  });

  it("恢复 lost ACK 保留可达待确认提示与稳定 operation", async () => {
    const { client, restoreTask } = makeClient();
    restoreTask.mockRejectedValue({ code: "transport_error", detail: "lost ACK" });
    render(<ConnectedHomePage client={client} />);
    await screen.findByText("进行中的任务");
    fireEvent.click(screen.getByRole("tab", { name: "已完成" }));
    await screen.findByText("已完成的任务");
    fireEvent.click(screen.getByRole("button", { name: "恢复“已完成的任务”为待办" }));
    fireEvent.click(screen.getByRole("button", { name: "恢复为未完成" }));
    expect(await screen.findByText(/恢复结果待确认/)).toBeVisible();
    expect(screen.getByRole("button", { name: "对账恢复操作" })).toBeVisible();
    expect(restoreTask.mock.calls[0]).toHaveLength(4);
  });
  it("渲染三个视图 tab 且默认未完成", async () => {
    const { client } = makeClient();
    render(<ConnectedHomePage client={client} />);
    expect(screen.getByRole("tab", { name: "未完成" })).toHaveAttribute("aria-selected", "true");
    expect(screen.getByRole("tab", { name: "已完成" })).toBeInTheDocument();
    expect(screen.getByRole("tab", { name: "已归档" })).toBeInTheDocument();
    await waitFor(() => expect(screen.getByText("进行中的任务")).toBeInTheDocument());
  });

  it("切换到已完成会查询终态集合并显示任务", async () => {
    const { client, queryTasksByLifecycle } = makeClient();
    render(<ConnectedHomePage client={client} />);
    await waitFor(() => expect(screen.getByText("进行中的任务")).toBeInTheDocument());
    fireEvent.click(screen.getByRole("tab", { name: "已完成" }));
    await waitFor(() => expect(screen.getByText("已完成的任务")).toBeInTheDocument());
    expect(queryTasksByLifecycle).toHaveBeenCalledWith("completed", "");
  });

  it("已归档视图显示归档任务且恢复前需确认", async () => {
    const { client, restoreTask } = makeClient();
    render(<ConnectedHomePage client={client} />);
    await waitFor(() => expect(screen.getByText("进行中的任务")).toBeInTheDocument());
    fireEvent.click(screen.getByRole("tab", { name: "已归档" }));
    await waitFor(() => expect(screen.getByText("已归档的任务")).toBeInTheDocument());
    fireEvent.click(screen.getByRole("button", { name: "恢复“已归档的任务”为待办" }));
    expect(screen.getByText(/恢复为未完成？/)).toBeInTheDocument();
    expect(restoreTask).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "恢复为未完成" }));
    await waitFor(() => expect(restoreTask).toHaveBeenCalled());
  });

  it("终态搜索输入后按查询词调用", async () => {
    const { client, queryTasksByLifecycle } = makeClient();
    render(<ConnectedHomePage client={client} />);
    await waitFor(() => expect(screen.getByText("进行中的任务")).toBeInTheDocument());
    fireEvent.click(screen.getByRole("tab", { name: "已完成" }));
    await waitFor(() => expect(screen.getByText("已完成的任务")).toBeInTheDocument());
    fireEvent.change(screen.getByLabelText("搜索已完成任务"), { target: { value: "完成" } });
    await waitFor(() => expect(queryTasksByLifecycle).toHaveBeenCalledWith("completed", "完成"));
  });

  it("点击终态任务标题打开只读详情", async () => {
    const { client } = makeClient();
    render(<ConnectedHomePage client={client} />);
    await waitFor(() => expect(screen.getByText("进行中的任务")).toBeInTheDocument());
    fireEvent.click(screen.getByRole("tab", { name: "已完成" }));
    await waitFor(() => expect(screen.getByText("已完成的任务")).toBeInTheDocument());
    fireEvent.click(screen.getByRole("button", { name: "查看 已完成的任务 详情" }));
    expect(await screen.findByText("任务信息")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "恢复为未完成" })).toBeInTheDocument();
  });

  it("已完成的任务能直接移入回收站：按当前版本移动，关掉详情，底部给撤销", async () => {
    const { client } = makeClient();
    render(<ConnectedHomePage client={client} />);
    await waitFor(() => expect(screen.getByText("进行中的任务")).toBeInTheDocument());
    fireEvent.click(screen.getByRole("tab", { name: "已完成" }));
    fireEvent.click(await screen.findByRole("button", { name: "查看 已完成的任务 详情" }));
    fireEvent.click(await screen.findByRole("button", { name: "移入回收站" }));
    await waitFor(() =>
      expect(client.moveTaskToTrash).toHaveBeenCalledWith(
        expect.any(String),
        { rootKind: "task", rootId: completed.id, objectVersion: completed.version },
        expect.any(String),
      ),
    );
    expect(await screen.findByRole("status", { name: "回收站提示" })).toHaveTextContent("已移入回收站");
    expect(screen.queryByRole("button", { name: "恢复为未完成" })).not.toBeInTheDocument();
  });

  it("已完成任务移入回收站结果不明时保留原操作，重试沿用同一个 operationId", async () => {
    const { client } = makeClient();
    vi.mocked(client.moveTaskToTrash).mockRejectedValueOnce({ code: "transport_error", detail: "lost" });
    vi.mocked(client.getTrashOperation).mockResolvedValueOnce(null);
    render(<ConnectedHomePage client={client} />);
    await waitFor(() => expect(screen.getByText("进行中的任务")).toBeInTheDocument());
    fireEvent.click(screen.getByRole("tab", { name: "已完成" }));
    fireEvent.click(await screen.findByRole("button", { name: "查看 已完成的任务 详情" }));
    fireEvent.click(await screen.findByRole("button", { name: "移入回收站" }));
    expect(await screen.findByText(/还没确认是否已移入回收站/)).toBeVisible();
    fireEvent.click(screen.getByRole("button", { name: "使用原操作重试移入" }));
    await waitFor(() => expect(client.moveTaskToTrash).toHaveBeenCalledTimes(2));
    const ids = vi.mocked(client.moveTaskToTrash).mock.calls.map((call) => call[2]);
    expect(ids[1]).toBe(ids[0]);
  });

  it("已完成任务移入回收站明确失败时留在详情里说明原因", async () => {
    const { client } = makeClient();
    vi.mocked(client.moveTaskToTrash).mockResolvedValueOnce({
      operationId: "1",
      outcome: "explicit_failed",
      rootKind: "task",
      rootId: completed.id,
      objectVersion: null,
      errorCode: "version_conflict",
      replayed: false,
    } as never);
    render(<ConnectedHomePage client={client} />);
    await waitFor(() => expect(screen.getByText("进行中的任务")).toBeInTheDocument());
    fireEvent.click(screen.getByRole("tab", { name: "已完成" }));
    fireEvent.click(await screen.findByRole("button", { name: "查看 已完成的任务 详情" }));
    fireEvent.click(await screen.findByRole("button", { name: "移入回收站" }));
    expect(await screen.findByText("任务刚刚有变化，没有移入回收站，请再试一次。")).toBeVisible();
    expect(screen.getByRole("button", { name: "恢复为未完成" })).toBeVisible();
  });
});

const generation = "40000000-0000-4000-8000-000000000001";
const operation = "50000000-0000-4000-8000-000000000001";
function seedRestore(state: "prepared" | "sync_pending" = "prepared", storeGeneration = generation) {
  return writeJournal("task.restore", operation, storeGeneration, { taskId: completed.id, baseVersion: 1 }, state);
}

describe("恢复 operation 的持久身份", () => {
  it("只读详情内可见unknown和对账，关闭后出口仍在首页", async () => {
    const { client, restoreTask } = makeClient();
    restoreTask.mockRejectedValue({ code: "transport_error", detail: "lost ACK" });
    render(<ConnectedHomePage client={client} />);
    await screen.findByText("进行中的任务");
    fireEvent.click(screen.getByRole("tab", { name: "已完成" }));
    await screen.findByText("已完成的任务");
    fireEvent.click(screen.getByRole("button", { name: "查看 已完成的任务 详情" }));
    const panel = await screen.findByRole("complementary", { name: "已完成的任务 详情面板" });
    fireEvent.click(within(panel).getByRole("button", { name: "恢复为未完成" }));
    await within(panel).findByText(/恢复结果待确认/);
    expect(within(panel).getByRole("button", { name: "对账恢复操作" })).toBeVisible();
    expect(screen.getAllByLabelText("任务恢复状态")).toHaveLength(1);
    fireEvent.click(within(panel).getByRole("button", { name: "关闭任务详情" }));
    expect(screen.getByRole("button", { name: "对账恢复操作" })).toBeVisible();
  });

  it("CAS后journal存储失败仍显示明确失败而不抛出未处理异常", async () => {
    const { client, restoreTask } = makeClient();
    restoreTask.mockImplementation(async () => {
      vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
        throw new Error("synthetic quota");
      });
      throw { code: "version_conflict", detail: "CAS" };
    });
    render(<ConnectedHomePage client={client} />);
    await screen.findByText("进行中的任务");
    fireEvent.click(screen.getByRole("tab", { name: "已完成" }));
    await screen.findByText("已完成的任务");
    fireEvent.click(screen.getByRole("button", { name: "恢复“已完成的任务”为待办" }));
    fireEvent.click(screen.getByRole("button", { name: "恢复为未完成" }));
    await screen.findByText(/恢复失败：version_conflict/);
    expect(screen.getByRole("button", { name: "查看最新任务并结束本次恢复" })).toBeVisible();
    expect(restoreTask).toHaveBeenCalledTimes(1);
    expect(listJournals("task.restore")).toHaveLength(1);
  });
  it("派发前journal写入失败零恢复命令", async () => {
    const { client, restoreTask } = makeClient();
    render(<ConnectedHomePage client={client} />);
    await screen.findByText("进行中的任务");
    fireEvent.click(screen.getByRole("tab", { name: "已完成" }));
    await screen.findByText("已完成的任务");
    vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new Error("synthetic quota");
    });
    fireEvent.click(screen.getByRole("button", { name: "恢复“已完成的任务”为待办" }));
    fireEvent.click(screen.getByRole("button", { name: "恢复为未完成" }));
    await screen.findByText(/恢复尚未派发/);
    expect(restoreTask).not.toHaveBeenCalled();
  });

  it("列表同步失败不抹掉已提交事实，重试仅做读取", async () => {
    const { client, restoreTask } = makeClient();
    render(<ConnectedHomePage client={client} />);
    await screen.findByText("进行中的任务");
    fireEvent.click(screen.getByRole("tab", { name: "已完成" }));
    await screen.findByText("已完成的任务");
    vi.mocked(client.queryTasksByLifecycle).mockRejectedValueOnce({
      code: "storage_unavailable",
      detail: "list read failed",
    });
    fireEvent.click(screen.getByRole("button", { name: "恢复“已完成的任务”为待办" }));
    fireEvent.click(screen.getByRole("button", { name: "恢复为未完成" }));
    await screen.findByText(/恢复已提交，最新任务同步失败/);
    const identity = restoreTask.mock.calls[0][3];
    expect(listJournals("task.restore")[0]).toMatchObject({ operationId: identity, state: "sync_pending" });
    fireEvent.click(screen.getByRole("button", { name: "重试恢复同步" }));
    await screen.findByText(/任务恢复已提交并同步/);
    expect(restoreTask).toHaveBeenCalledTimes(1);
  });

  it("快照读取后 bootstrap 换代不得凭 React 旧状态清除journal", async () => {
    seedRestore("sync_pending");
    const { client, restoreTask } = makeClient();
    const initial = await client.bootstrap("project", "priority");
    vi.mocked(client.bootstrap)
      .mockResolvedValueOnce(initial)
      .mockResolvedValue({ ...initial, storeGeneration: "new-generation" });
    render(<ConnectedHomePage client={client} />);
    await screen.findByText(/恢复已提交，最新任务同步失败/);
    expect(client.getTaskWriteSnapshot).toHaveBeenCalled();
    expect(listJournals("task.restore")[0].operationId).toBe(operation);
    expect(restoreTask).not.toHaveBeenCalled();
  });
  it("重挂 committed 只同步，零恢复写入", async () => {
    seedRestore();
    const { client, restoreTask } = makeClient();
    vi.mocked(client.reconcileTaskRestoreOperation).mockResolvedValue({
      operationId: operation,
      status: "committed",
      commitSeq: 2,
      snapshot: null,
    });
    render(<ConnectedHomePage client={client} />);
    await screen.findByText(/任务恢复已提交并同步/);
    expect(client.reconcileTaskRestoreOperation).toHaveBeenCalledWith(generation, operation, completed.id, 1);
    expect(restoreTask).not.toHaveBeenCalled();
    expect(listJournals("task.restore")).toHaveLength(0);
  });

  it("not_found 先对账，仅显式同操作原base重放，双击仅一次", async () => {
    seedRestore();
    const { client, restoreTask } = makeClient();
    render(<ConnectedHomePage client={client} />);
    const retry = await screen.findByRole("button", { name: "使用原操作重试恢复" });
    expect(restoreTask).not.toHaveBeenCalled();
    fireEvent.click(retry);
    fireEvent.click(retry);
    await screen.findByText(/任务恢复已提交并同步/);
    expect(restoreTask).toHaveBeenCalledTimes(1);
    expect(restoreTask).toHaveBeenCalledWith(generation, completed.id, 1, operation);
    expect(client.reconcileTaskRestoreOperation).toHaveBeenCalledTimes(2);
  });

  it("带进行中目标的恢复记录重挂后，对账与原操作重放都沿用同一目标", async () => {
    writeJournal(
      "task.restore",
      operation,
      generation,
      { taskId: completed.id, baseVersion: 1, restoreStatus: "in_progress" },
      "prepared",
    );
    const { client, restoreTask } = makeClient();
    render(<ConnectedHomePage client={client} />);
    const retry = await screen.findByRole("button", { name: "使用原操作重试恢复" });
    expect(client.reconcileTaskRestoreOperation).toHaveBeenCalledWith(
      generation,
      operation,
      completed.id,
      1,
      "in_progress",
    );
    fireEvent.click(retry);
    await screen.findByText(/任务恢复已提交并同步/);
    expect(restoreTask).toHaveBeenCalledWith(generation, completed.id, 1, operation, "in_progress");
  });

  it("strict operation conflict 零写，可显式刷新后结束失败操作", async () => {
    seedRestore();
    const { client, restoreTask } = makeClient();
    vi.mocked(client.reconcileTaskRestoreOperation).mockResolvedValue({
      operationId: operation,
      status: "operation_conflict",
      commitSeq: null,
      snapshot: null,
    });
    render(<ConnectedHomePage client={client} />);
    await screen.findByText(/恢复操作身份冲突/);
    expect(screen.queryByRole("button", { name: "使用原操作重试恢复" })).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "查看最新任务并结束本次恢复" }));
    await screen.findByText(/已刷新最新任务并结束/);
    expect(restoreTask).not.toHaveBeenCalled();
    expect(listJournals("task.restore")).toHaveLength(0);
  });

  it("committed 快照读取失败保留 sync_pending，重试零写", async () => {
    seedRestore("sync_pending");
    const { client, restoreTask } = makeClient();
    vi.mocked(client.getTaskWriteSnapshot).mockRejectedValueOnce({
      code: "storage_unavailable",
      detail: "read failed",
    });
    render(<ConnectedHomePage client={client} />);
    await screen.findByText(/恢复已提交，最新任务同步失败/);
    expect(listJournals("task.restore")[0].state).toBe("sync_pending");
    fireEvent.click(screen.getByRole("button", { name: "重试恢复同步" }));
    await screen.findByText(/任务恢复已提交并同步/);
    expect(restoreTask).not.toHaveBeenCalled();
  });

  it("旧 generation 的 sync_pending 不得读新库或清除旧身份", async () => {
    seedRestore("sync_pending", "old-generation");
    const { client, restoreTask } = makeClient();
    render(<ConnectedHomePage client={client} />);
    await screen.findByText(/恢复已提交，最新任务同步失败/);
    expect(client.getTaskWriteSnapshot).not.toHaveBeenCalled();
    expect(restoreTask).not.toHaveBeenCalled();
    expect(listJournals("task.restore")[0].operationId).toBe(operation);
  });

  it("CAS 明确失败有可结束出口，不永久锁住其他恢复", async () => {
    const { client, restoreTask } = makeClient();
    restoreTask.mockRejectedValueOnce({ code: "version_conflict", detail: "CAS" });
    render(<ConnectedHomePage client={client} />);
    await screen.findByText("进行中的任务");
    fireEvent.click(screen.getByRole("tab", { name: "已完成" }));
    await screen.findByText("已完成的任务");
    fireEvent.click(screen.getByRole("button", { name: "恢复“已完成的任务”为待办" }));
    fireEvent.click(screen.getByRole("button", { name: "恢复为未完成" }));
    await screen.findByText(/恢复失败：version_conflict/);
    fireEvent.click(screen.getByRole("button", { name: "查看最新任务并结束本次恢复" }));
    await screen.findByText(/已刷新最新任务并结束/);
    fireEvent.click(screen.getByRole("tab", { name: "已归档" }));
    await screen.findByText("已归档的任务");
    fireEvent.click(screen.getByRole("button", { name: "恢复“已归档的任务”为待办" }));
    fireEvent.click(screen.getByRole("button", { name: "恢复为未完成" }));
    await screen.findByText(/任务恢复已提交并同步/);
    expect(restoreTask).toHaveBeenCalledTimes(2);
    expect(restoreTask.mock.calls[0][3]).not.toBe(restoreTask.mock.calls[1][3]);
  });
});
