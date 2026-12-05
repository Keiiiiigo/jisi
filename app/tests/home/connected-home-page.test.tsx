import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { ConnectedHomePage } from "../../src/features/home/connected-home-page";
import type {
  Bootstrap,
  DetailPayload,
  HomeQuery,
  OperationResult,
  PersistedTask,
  ReferenceManagementSnapshot,
  TaskDetail,
  TaskInput,
  WorkbenchClient,
} from "../../src/features/home/workbench-client";
import {
  preferNewerManagementSnapshot,
  preferNewerReferenceData,
  referenceDataFromManagement,
} from "../../src/features/home/workbench-client";
import "../../src/styles.css";
import { requestProtectedLeave } from "../../src/features/editing/leave-protection";

/** 空的下一步行动在详情里收成「＋ 下一步行动」；需要编辑时先展开。 */
function nextActionField() {
  const add = screen.queryByRole("button", { name: "＋ 下一步行动" });
  if (add) fireEvent.click(add);
  return screen.getByLabelText("下一步行动") as HTMLInputElement;
}

/** 空备注在详情里收成「＋ 备注」；需要编辑备注时先展开。 */
async function findNotes() {
  await waitFor(() =>
    expect(screen.queryByRole("button", { name: "＋ 备注" }) ?? screen.queryByLabelText("详情备注")).toBeTruthy(),
  );
  const add = screen.queryByRole("button", { name: "＋ 备注" });
  if (add) fireEvent.click(add);
  return screen.getByLabelText("详情备注") as HTMLTextAreaElement;
}

const area = { id: "10000000-0000-4000-8000-000000000001", name: "工作", sortOrder: 0, version: 1 };
const generation = "40000000-0000-4000-8000-000000000001";
const taskType = { id: "20000000-0000-4000-8000-000000000004", name: "产品开发", sortOrder: 3, version: 1 };
const task: PersistedTask = {
  id: "30000000-0000-4000-8000-000000000001",
  title: "真实持久任务",
  status: "todo",
  priority: "normal",
  timePlan: { kind: "unscheduled", date: null },
  nextAction: "编辑详情",
  projectId: null,
  areaId: area.id,
  taskTypeId: taskType.id,
  version: 1,
  repairFields: [],
  createdAt: "2026-08-30T00:00:00Z",
};
const detail: TaskDetail = { taskId: task.id, version: 0, notes: "", links: [], draft: null, readBoundary: 0 };
const committed: OperationResult = {
  operationId: "50000000-0000-4000-8000-000000000001",
  status: "committed",
  detailVersion: 1,
  commitSeq: 4,
  errorCode: null,
  reconcileAfter: null,
};

function home(tasks: PersistedTask[]): HomeQuery {
  return {
    readBoundary: 1,
    groups: tasks.length ? [{ key: "system-no-project", label: "无项目", archived: false, tasks }] : [],
  };
}
function fakeClient(initial: PersistedTask[] = [task]) {
  let tasks = [...initial];
  const trashedTasks: PersistedTask[] = [];
  let management: ReferenceManagementSnapshot = {
    storeGeneration: "40000000-0000-4000-8000-000000000001",
    projectCollectionVersion: 0,
    areaCollectionVersion: 1,
    taskTypeCollectionVersion: 1,
    projects: [],
    areas: [{ ...area, archived: false, taskCount: tasks.length }],
    taskTypes: [{ ...taskType, archived: false, taskCount: tasks.length }],
    readBoundary: 1,
  };
  const homeValue = (): HomeQuery => ({
    readBoundary: management.readBoundary,
    groups: Array.from(new Set(tasks.map((item) => item.projectId))).map((projectId) => ({
      key: projectId ?? "system-no-project",
      label: projectId ? (management.projects.find((item) => item.id === projectId)?.name ?? "项目待修复") : "无项目",
      archived: false,
      tasks: tasks.filter((item) => item.projectId === projectId),
    })),
  });
  const bootstrapValue = (): Bootstrap => ({
    storeGeneration: "40000000-0000-4000-8000-000000000001",
    references: { projects: [], areas: [area], taskTypes: [taskType], readBoundary: 0 },
    home: homeValue(),
  });
  const client: WorkbenchClient = {
    bootstrap: vi.fn(async () => bootstrapValue()),
    queryHome: vi.fn(async () => homeValue()),
    createTask: vi.fn(async (_generation, input: TaskInput) => {
      tasks = [...tasks, { ...input, repairFields: [], version: 1, createdAt: "2026-08-30T01:00:00Z" }];
    }),
    updateTask: vi.fn(async (_generation, input, version, operationId = crypto.randomUUID()) => {
      tasks = tasks.map((item) =>
        item.id === input.id ? { ...input, repairFields: [], version: version + 1, createdAt: item.createdAt } : item,
      );
      return { operationId, commitSeq: version + 1, replayed: false };
    }),
    getTaskWriteSnapshot: vi.fn(async (id) => {
      const found = tasks.find((item) => item.id === id);
      if (!found) throw { code: "not_found", detail: "task not found" };
      return {
        task: {
          id: found.id,
          title: found.title,
          status: found.status === "repair" ? "todo" : found.status,
          priority: found.priority === "repair" ? "normal" : found.priority,
          timePlan: found.timePlan,
          nextAction: found.nextAction,
          projectId: found.projectId,
          areaId: found.areaId,
          taskTypeId: found.taskTypeId,
        },
        version: found.version,
      };
    }),
    reconcileTaskFieldOperation: vi.fn(async (_generation, operationId, frozenFields, baseTaskVersion) => ({
      operationId,
      status: "committed" as const,
      commitSeq: baseTaskVersion + 1,
      snapshot: { task: frozenFields, version: baseTaskVersion + 1 },
    })),
    getManagementSnapshot: vi.fn(async () => management),
    createReference: vi.fn(async (_generation, kind, id, name, position, _version, operationId) => {
      const item = { id, name, sortOrder: position, version: 1, archived: false, taskCount: 0 };
      management =
        kind === "project"
          ? {
              ...management,
              projectCollectionVersion: management.projectCollectionVersion + 1,
              projects: [...management.projects, item],
              readBoundary: management.readBoundary + 1,
            }
          : kind === "area"
            ? {
                ...management,
                areaCollectionVersion: management.areaCollectionVersion + 1,
                areas: [...management.areas, item],
                readBoundary: management.readBoundary + 1,
              }
            : {
                ...management,
                taskTypeCollectionVersion: management.taskTypeCollectionVersion + 1,
                taskTypes: [...management.taskTypes, item],
                readBoundary: management.readBoundary + 1,
              };
      return { operationId, commitSeq: management.readBoundary, replayed: false };
    }),
    reconcileReferenceCreate: vi.fn(async (_generation, operationId) => ({
      operationId,
      status: "not_found" as const,
      commitSeq: null,
      snapshot: null,
    })),
    completeTask: vi.fn(async (_generation, id) => {
      tasks = tasks.filter((item) => item.id !== id);
    }),
    archiveTask: vi.fn(async (_generation, id) => {
      tasks = tasks.filter((item) => item.id !== id);
    }),
    queryTasksByLifecycle: vi.fn(async () => ({ readBoundary: management.readBoundary, total: 0, tasks: [] })),
    restoreTask: vi.fn(async (_generation, id, version, operationId) => ({
      operationId,
      commitSeq: version + 1,
      replayed: false,
    })),
    reconcileTaskRestoreOperation: vi.fn(async (_generation, operationId) => ({
      operationId,
      status: "not_found" as const,
      commitSeq: null,
      snapshot: null,
    })),
    moveTaskToTrash: vi.fn(async (_generation, binding, operationId) => {
      trashedTasks.push(...tasks.filter((item) => item.id === binding.rootId));
      tasks = tasks.filter((item) => item.id !== binding.rootId);
      return {
        operationId,
        outcome: "committed" as const,
        rootKind: binding.rootKind,
        rootId: binding.rootId,
        objectVersion: binding.objectVersion + 1,
        errorCode: null,
        replayed: false,
      };
    }),
    restoreTaskFromTrash: vi.fn(async (_generation, binding) => {
      const back = trashedTasks.find((item) => item.id === binding.rootId);
      if (back) tasks = [...tasks, { ...back, version: binding.objectVersion + 1 }];
      return {
        operationId: "70000000-0000-4000-8000-0000000000aa",
        outcome: back ? ("committed" as const) : ("explicit_failed" as const),
        rootKind: binding.rootKind,
        rootId: binding.rootId,
        objectVersion: back ? binding.objectVersion + 1 : null,
        errorCode: back ? null : "not_found",
        replayed: false,
      };
    }),
    getTrashOperation: vi.fn(async () => null),
    getTaskDetail: vi.fn(async () => detail),
    saveDraft: vi.fn(async () => undefined),
    discardDraft: vi.fn(async () => undefined),
    rebaseDraft: vi.fn(async () => undefined),
    saveDetail: vi.fn(async () => committed),
    reconcileDetail: vi.fn(async () => committed),
  };
  return client;
}

describe("ConnectedHomePage", () => {
  beforeEach(() => {
    localStorage.clear();
    vi.restoreAllMocks();
    vi.unstubAllEnvs();
  });

  it("首页顶部三层布局且视图切换保留快速记录输入", async () => {
    render(<ConnectedHomePage client={fakeClient()} />);
    const input = await screen.findByRole("textbox", { name: "快速记录内容" });
    const first = screen.getByRole("region", { name: "快速记录" });
    const second = screen.getByRole("region", { name: "任务视图设置" });
    expect(first).toContainElement(input);
    expect(first).not.toContainElement(screen.getByRole("button", { name: "新建任务" }));
    expect(screen.getByRole("heading", { level: 1, name: "待办" }).closest("header")).toContainElement(
      screen.getByRole("button", { name: "新建任务" }),
    );
    expect(screen.getByRole("tablist", { name: "任务生命周期视图" }).parentElement).toContainElement(second);
    expect(screen.queryByText("JISI · WORKBENCH")).not.toBeInTheDocument();
    expect(second).toContainElement(screen.getByRole("searchbox", { name: "搜索未完成任务" }));
    expect(screen.queryByText("搜索未完成任务", { selector: "label" })).not.toBeInTheDocument();
    fireEvent.change(input, { target: { value: "窄屏长输入仍保留".repeat(12) } });
    fireEvent.click(screen.getByRole("button", { name: "按类型" }));
    fireEvent.click(screen.getByRole("button", { name: "列表" }));
    expect(input).toHaveValue("窄屏长输入仍保留".repeat(12));
    expect(input.closest("form")).not.toHaveClass("compact");
    expect(getComputedStyle(input).minHeight).toBe("44px");
    expect(getComputedStyle(screen.getByRole("button", { name: "列表" })).minHeight).toBe("44px");
    const filterStyle = getComputedStyle(screen.getByRole("combobox", { name: "按类型筛选" }));
    expect(filterStyle.height).toBe("44px");
    expect(filterStyle.boxSizing).toBe("border-box");
    expect(filterStyle.appearance).toBe("none");
    const filterRule = Array.from(document.styleSheets)
      .flatMap((sheet) => Array.from(sheet.cssRules))
      .find(
        (rule) => rule instanceof CSSStyleRule && rule.selectorText === ".home-view-row .filter-select",
      ) as CSSStyleRule;
    expect(filterRule.style.getPropertyValue("background-image")).toContain('url("data:image/svg+xml,');
    expect(filterRule.style.getPropertyValue("background-size")).toBe("10px 6px");
    expect(filterRule.style.getPropertyValue("background-repeat")).toBe("no-repeat");
    const toolbarControls = [
      input,
      screen.getByRole("searchbox", { name: "搜索未完成任务" }),
      screen.getByRole("combobox", { name: "按类型筛选" }),
      ...Array.from(first.querySelectorAll("button")),
      ...Array.from(second.querySelectorAll("button")),
    ];
    for (const control of toolbarControls) {
      const style = getComputedStyle(control);
      expect(style.height, control.getAttribute("aria-label") ?? control.tagName).toBe("44px");
      expect(
        Math.max(Number.parseFloat(style.width) || 0, Number.parseFloat(style.minWidth) || 0),
      ).toBeGreaterThanOrEqual(44);
    }
    expect(getComputedStyle(screen.getByRole("button", { name: "新建任务" })).minHeight).toBe("44px");
  });

  it("类型筛选在列表和按类型两种视图都可用，切换视图时工具栏控件不增不减且筛选保留", async () => {
    const other = { ...task, id: "30000000-0000-4000-8000-0000000000f2", title: "另一类型任务", taskTypeId: null };
    const client = fakeClient([task, other]);
    render(<ConnectedHomePage client={client} />);
    await screen.findByRole("heading", { name: task.title, level: 3 });
    const filter = screen.getByLabelText("按类型筛选") as HTMLSelectElement;
    const toolbar = filter.closest(".control-group")!.parentElement!;
    const before = toolbar.children.length;
    fireEvent.change(filter, { target: { value: task.taskTypeId } });
    expect(screen.queryByRole("heading", { name: other.title, level: 3 })).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "按类型" }));
    expect(toolbar.children.length).toBe(before);
    expect(screen.getByLabelText("按类型筛选")).toBeEnabled();
    expect(screen.getByLabelText("按类型筛选")).toHaveValue(task.taskTypeId);
    expect(screen.getByRole("heading", { name: task.title, level: 3 })).toBeVisible();
    expect(screen.queryByRole("heading", { name: other.title, level: 3 })).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "列表" }));
    expect(toolbar.children.length).toBe(before);
  });

  it("按类型视图把组名和条数放进表头第一格，不另占一行", async () => {
    const client = fakeClient();
    render(<ConnectedHomePage client={client} />);
    await screen.findByRole("heading", { name: task.title, level: 3 });
    fireEvent.click(screen.getByRole("button", { name: "按类型" }));
    const heading = await screen.findByRole("heading", { level: 2, name: /1 条$/ });
    expect(heading.closest(".column-headings")).not.toBeNull();
    expect(heading.closest(".column-headings")!.nextElementSibling).toHaveClass("task-list");
    expect(document.querySelector(".group-summary")).toBeNull();
  });

  it("点任务标题或标题所在区域打开详情，点完成圆圈只完成不打开详情", async () => {
    const client = fakeClient();
    render(<ConnectedHomePage client={client} />);
    const title = await screen.findByRole("heading", { name: task.title, level: 3 });
    fireEvent.click(title);
    expect(await findNotes()).toBeVisible();
    fireEvent.click(screen.getByRole("button", { name: "关闭任务详情" }));
    await waitFor(() => expect(screen.queryByLabelText("详情备注")).not.toBeInTheDocument());
    fireEvent.click(title.parentElement!);
    expect(await findNotes()).toBeVisible();
    fireEvent.click(screen.getByRole("button", { name: "关闭任务详情" }));
    await waitFor(() => expect(screen.queryByLabelText("详情备注")).not.toBeInTheDocument());
    fireEvent.click(screen.getByRole("button", { name: `完成“${task.title}”` }));
    await waitFor(() => expect(client.completeTask).toHaveBeenCalledTimes(1));
    expect(screen.queryByLabelText("详情备注")).not.toBeInTheDocument();
  });

  describe("自动保存", () => {
    it("改标题和备注后不用点按钮也会保存；没有保存和放弃按钮；完成后显示已保存", async () => {
      const client = fakeClient();
      render(<ConnectedHomePage client={client} autoSaveDelayMs={20} />);
      fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
      await findNotes();
      expect(document.querySelector(".detail-save-bar")).toHaveAttribute("hidden");
      fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "自动保存的标题" } });
      fireEvent.change(screen.getByLabelText("详情备注"), { target: { value: "自动保存的备注" } });
      await waitFor(() => expect(client.saveDetail).toHaveBeenCalledTimes(1));
      expect(client.updateTask).toHaveBeenCalledTimes(1);
      expect(vi.mocked(client.updateTask).mock.calls[0][1]).toMatchObject({ title: "自动保存的标题" });
      expect(screen.queryByRole("button", { name: "保存任务" })).not.toBeInTheDocument();
      expect(screen.queryByRole("button", { name: "放弃修改" })).not.toBeInTheDocument();
      await waitFor(() => expect(document.getElementById(`task-save-status-${task.id}`)).toHaveTextContent("已保存"));
    });

    it("保存被拒后不自动反复重试，留出重试按钮；改了内容才再自动保存", async () => {
      const client = fakeClient();
      vi.mocked(client.saveDetail).mockRejectedValue({ code: "validation_failed", detail: "bad link" });
      render(<ConnectedHomePage client={client} autoSaveDelayMs={20} />);
      fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
      fireEvent.change(await findNotes(), { target: { value: "会被拒绝" } });
      await waitFor(() => expect(client.saveDetail).toHaveBeenCalledTimes(1));
      await new Promise((resolve) => setTimeout(resolve, 150));
      expect(client.saveDetail).toHaveBeenCalledTimes(1);
      expect(screen.getByRole("button", { name: "重试保存" })).toBeVisible();
      fireEvent.change(screen.getByLabelText("详情备注"), { target: { value: "改过之后" } });
      await waitFor(() => expect(client.saveDetail).toHaveBeenCalledTimes(2));
    });

    it("标题清空时不保存，并说明原因", async () => {
      const client = fakeClient();
      render(<ConnectedHomePage client={client} autoSaveDelayMs={20} />);
      fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
      await findNotes();
      fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "   " } });
      expect(await screen.findByText("有必填项没填好，修改暂未保存")).toBeVisible();
      await new Promise((resolve) => setTimeout(resolve, 80));
      expect(client.updateTask).not.toHaveBeenCalled();
    });
  });

  it("一次保存依次提交任务信息与备注，只改一部分只提交那一部分", async () => {
    const client = fakeClient();
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
    await findNotes();
    expect(screen.getByRole("button", { name: "保存任务" })).toBeDisabled();
    expect(screen.queryByRole("button", { name: "保存草稿" })).not.toBeInTheDocument();
    expect(screen.queryByText(/须单独保存/)).not.toBeInTheDocument();
    fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "一次保存两部分" } });
    fireEvent.change(screen.getByLabelText("详情备注"), { target: { value: "同时保存的备注" } });
    fireEvent.click(screen.getByRole("button", { name: "保存任务" }));
    await waitFor(() => expect(client.saveDetail).toHaveBeenCalledTimes(1));
    expect(client.updateTask).toHaveBeenCalledTimes(1);
    expect(vi.mocked(client.updateTask).mock.invocationCallOrder[0]).toBeLessThan(
      vi.mocked(client.saveDetail).mock.invocationCallOrder[0],
    );
    expect(vi.mocked(client.saveDetail).mock.calls[0][6]).toMatchObject({ notes: "同时保存的备注" });
    await waitFor(() => expect(screen.getByRole("button", { name: "保存任务" })).toBeDisabled());
    fireEvent.change(screen.getByLabelText("详情备注"), { target: { value: "只改备注" } });
    expect(screen.getByText("有未保存更改")).toBeVisible();
    fireEvent.click(screen.getByRole("button", { name: "保存任务" }));
    await waitFor(() => expect(client.saveDetail).toHaveBeenCalledTimes(2));
    expect(client.updateTask).toHaveBeenCalledTimes(1);
  });

  it("任务信息成功但备注失败时写明哪部分未保存，再次保存只补交备注", async () => {
    const client = fakeClient();
    render(<ConnectedHomePage client={client} />);
    vi.mocked(client.saveDetail).mockRejectedValueOnce({ code: "storage_unavailable", detail: "磁盘忙" });
    fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
    await findNotes();
    fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "部分成功" } });
    fireEvent.change(screen.getByLabelText("详情备注"), { target: { value: "这次备注会失败" } });
    fireEvent.click(screen.getByRole("button", { name: "保存任务" }));
    expect(await screen.findByText("任务信息已保存")).toBeVisible();
    expect(screen.getByText(/本地存储暂时不可用/)).toBeVisible();
    expect(screen.getByLabelText("详情备注")).toHaveValue("这次备注会失败");
    expect(screen.getByRole("button", { name: "保存待确认" })).toBeDisabled();
    fireEvent.click(screen.getByRole("button", { name: "使用原操作重试" }));
    await waitFor(() => expect(client.saveDetail).toHaveBeenCalledTimes(2));
    expect(vi.mocked(client.saveDetail).mock.calls[1][5]).toBe(vi.mocked(client.saveDetail).mock.calls[0][5]);
    expect(client.updateTask).toHaveBeenCalledTimes(1);
  });

  it("放弃修改同时还原任务信息与未提交备注", async () => {
    const client = fakeClient();
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
    await findNotes();
    const originalTitle = (screen.getByLabelText("任务标题") as HTMLInputElement).value;
    const originalNotes = (screen.getByLabelText("详情备注") as HTMLTextAreaElement).value;
    expect(screen.queryByRole("button", { name: "放弃修改" })).not.toBeInTheDocument();
    fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "不想要的标题" } });
    fireEvent.change(screen.getByLabelText("详情备注"), { target: { value: "不想要的备注" } });
    fireEvent.click(screen.getByRole("button", { name: "放弃修改" }));
    fireEvent.click(screen.getByRole("button", { name: "确认放弃修改" }));
    expect(screen.getByLabelText("任务标题")).toHaveValue(originalTitle);
    expect(screen.getByLabelText("详情备注")).toHaveValue(originalNotes);
    expect(screen.getByRole("button", { name: "保存任务" })).toBeDisabled();
    expect(client.updateTask).not.toHaveBeenCalled();
    expect(client.saveDetail).not.toHaveBeenCalled();
  });

  it("未完成搜索匹配标题和下一步且不改变概览或卸载正在编辑的详情", async () => {
    const other = {
      ...task,
      id: "30000000-0000-4000-8000-000000000002",
      title: "另一任务",
      nextAction: "WRITE proposal",
      taskTypeId: null,
    };
    const client = fakeClient([task, other]);
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
    expect(screen.queryByLabelText("任务搜索匹配")).not.toBeInTheDocument();
    expect(screen.queryByText(/^匹配 \d+ 条$/)).not.toBeInTheDocument();
    fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "本地未提交" } });
    fireEvent.change(screen.getByRole("searchbox", { name: "搜索未完成任务" }), { target: { value: "proposal" } });
    expect(screen.queryByRole("button", { name: `打开 ${task.title} 详情` })).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "打开 另一任务 详情" })).toBeVisible();
    expect(screen.getByLabelText("任务概览")).toHaveTextContent("2 未完成");
    expect(screen.queryByLabelText("任务搜索匹配")).not.toBeInTheDocument();
    expect(screen.queryByText(/^匹配 \d+ 条$/)).not.toBeInTheDocument();
    expect(screen.getByLabelText("任务标题")).toHaveValue("本地未提交");
    expect(client.updateTask).not.toHaveBeenCalled();
    fireEvent.change(screen.getByLabelText("按类型筛选"), { target: { value: taskType.id } });
    expect(screen.queryByRole("button", { name: "打开 另一任务 详情" })).not.toBeInTheDocument();
    expect(screen.queryByLabelText("任务搜索匹配")).not.toBeInTheDocument();
    expect(screen.queryByText(/^匹配 \d+ 条$/)).not.toBeInTheDocument();
    expect(screen.getByLabelText("任务概览")).toHaveTextContent("2 未完成");
    expect(screen.getByLabelText("任务标题")).toHaveValue("本地未提交");
    expect(client.updateTask).not.toHaveBeenCalled();
  });

  it("全新任务默认未分类型，类型下拉框下面不再有说明文字", async () => {
    render(<ConnectedHomePage client={fakeClient()} />);
    fireEvent.click(await screen.findByRole("button", { name: "新建任务" }));
    expect(screen.getByLabelText("任务类型")).toHaveValue("");
    expect(screen.queryByText("这项任务暂不指定工作类型，以后可以再选择。")).not.toBeInTheDocument();
    fireEvent.change(screen.getByLabelText("任务类型"), { target: { value: taskType.id } });
    expect(screen.getByLabelText("任务类型")).toHaveValue(taskType.id);
    expect(screen.queryByText("任务类型用于区分工作方式，可随时调整。")).not.toBeInTheDocument();
  });

  it("没有已归档任务时不显示「已归档」页签；有了才出现", async () => {
    const client = { ...fakeClient(), countArchivedTasks: vi.fn(async () => 0) };
    const view = render(<ConnectedHomePage client={client} />);
    expect(await screen.findByRole("tab", { name: "已完成" })).toBeVisible();
    await waitFor(() => expect(client.countArchivedTasks).toHaveBeenCalled());
    await waitFor(() => expect(screen.queryByRole("tab", { name: "已归档" })).not.toBeInTheDocument());
    view.unmount();

    const withArchived = { ...fakeClient(), countArchivedTasks: vi.fn(async () => 2) };
    render(<ConnectedHomePage client={withArchived} />);
    expect(await screen.findByRole("tab", { name: "已归档" })).toBeVisible();
  });

  it("问不到已归档数量时照常显示「已归档」页签，免得归档的任务找不回来", async () => {
    const client = {
      ...fakeClient(),
      countArchivedTasks: vi.fn(async () => {
        throw { code: "storage_unavailable", detail: "busy" };
      }),
    };
    render(<ConnectedHomePage client={client} />);
    await waitFor(() => expect(client.countArchivedTasks).toHaveBeenCalled());
    expect(screen.getByRole("tab", { name: "已归档" })).toBeVisible();
  });

  it("转换后的已完成任务真实进入只读详情，关闭后同intent不重开", async () => {
    const client = fakeClient([]);
    const completed = { ...task, status: "completed" as const };
    vi.mocked(client.queryTasksByLifecycle).mockResolvedValue({
      storeGeneration: generation,
      readBoundary: 1,
      total: 1,
      tasks: [{ task: completed, lifecycleAt: "2026-10-11T00:00:00Z" }],
    });
    const intent = {
      requestId: "completed-target",
      storeGeneration: generation,
      hint: { route: "tasks.detail" as const, targetId: task.id },
    };
    const consumed = vi.fn();
    const view = render(<ConnectedHomePage client={client} openTarget={intent} onTargetConsumed={consumed} />);
    expect(await screen.findByRole("complementary", { name: `${task.title} 详情面板` })).toBeVisible();
    expect(client.queryTasksByLifecycle).toHaveBeenCalledWith("completed", "");
    expect(consumed).toHaveBeenCalledExactlyOnceWith("completed-target");
    fireEvent.click(screen.getByRole("button", { name: "关闭任务详情" }));
    view.rerender(<ConnectedHomePage client={client} openTarget={intent} onTargetConsumed={consumed} />);
    expect(screen.queryByRole("complementary", { name: `${task.title} 详情面板` })).not.toBeInTheDocument();
    expect(client.restoreTask).not.toHaveBeenCalled();
    expect(client.createTask).not.toHaveBeenCalled();
  });

  it("自身ACK后的刷新不将v1到v2成功误报为其他窗口更新", async () => {
    const client = fakeClient();
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
    fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "自身保存" } });
    fireEvent.click(screen.getByRole("button", { name: "保存任务" }));
    await screen.findByText(/已保存 · 任务 v2 · 本机确认/);
    await waitFor(() => expect(screen.getByRole("button", { name: "打开 自身保存 详情" })).toBeVisible());
    expect(screen.queryByText("任务在其他窗口已更新；本地输入和原版本已保留。")).not.toBeInTheDocument();
    expect(screen.getByRole("complementary", { name: "自身保存 详情面板" })).toBeVisible();
  });

  it("同值权威字段JSON键序不同仍精确认可自身ACK", async () => {
    const client = fakeClient();
    const fields = {
      ...taskInputForTest(task),
      title: "键序不同",
      timePlan: { date: null, kind: "unscheduled" as const },
    };
    const reordered: TaskInput = {
      taskTypeId: fields.taskTypeId,
      areaId: fields.areaId,
      projectId: fields.projectId,
      nextAction: fields.nextAction,
      timePlan: fields.timePlan,
      priority: fields.priority,
      status: fields.status,
      title: fields.title,
      id: fields.id,
    };
    vi.mocked(client.getTaskWriteSnapshot).mockResolvedValueOnce({ task: reordered, version: 2 });
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
    fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "键序不同" } });
    fireEvent.click(screen.getByRole("button", { name: "保存任务" }));
    await screen.findByText(/已保存 · 任务 v2 · 本机确认/);
    expect(screen.queryByText("已提交，但权威任务另有变化；本地输入已保留，请核对最新版本。")).not.toBeInTheDocument();
  });

  it("刷新先于ACK保留S1，准确确认后第二次保存CAS使用v2", async () => {
    const client = fakeClient();
    const original = vi.mocked(client.updateTask).getMockImplementation()!;
    let release!: () => void;
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    vi.mocked(client.updateTask).mockImplementationOnce(async (...args) => {
      const result = await original(...args);
      await gate;
      return result;
    });
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
    fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "S0" } });
    fireEvent.click(screen.getByRole("button", { name: "保存任务" }));
    await waitFor(() => expect(client.updateTask).toHaveBeenCalledTimes(1));
    vi.mocked(client.bootstrap).mockResolvedValue({
      storeGeneration: generation,
      references: { projects: [], areas: [area], taskTypes: [taskType], readBoundary: 2 },
      home: { ...home([{ ...task, title: "S0", version: 2 }]), readBoundary: 2 },
    });
    vi.mocked(client.getTaskWriteSnapshot).mockResolvedValueOnce({
      task: { ...taskInputForTest(task), title: "S0" },
      version: 2,
    });
    fireEvent.focus(window);
    await waitFor(() => expect(screen.getByRole("button", { name: "打开 S0 详情" })).toBeVisible());
    expect(screen.queryByText("任务在其他窗口已更新；本地输入和原版本已保留。")).not.toBeInTheDocument();
    fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "S1" } });
    release();
    await screen.findByRole("button", { name: "保存任务" });
    expect(screen.getByLabelText("任务标题")).toHaveValue("S1");
    fireEvent.click(screen.getByRole("button", { name: "保存任务" }));
    await waitFor(() => expect(client.updateTask).toHaveBeenCalledTimes(2));
    expect(vi.mocked(client.updateTask).mock.calls[1][2]).toBe(2);
  });

  it("合法trim/null规范化确认自身写，不匹配或更高版本仍保留冲突", async () => {
    const client = fakeClient();
    vi.mocked(client.bootstrap).mockResolvedValue({
      storeGeneration: generation,
      references: { projects: [], areas: [area], taskTypes: [taskType], readBoundary: 2 },
      home: { ...home([{ ...task, title: "trim", nextAction: null, version: 2 }]), readBoundary: 2 },
    });
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: "打开 trim 详情" }));
    // Start from current v2 so the authority confirms exactly v3.
    fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "\u0085  trim  \u0085" } });
    fireEvent.change(nextActionField(), { target: { value: " \u0085  " } });
    vi.mocked(client.getTaskWriteSnapshot).mockResolvedValueOnce({
      task: { ...taskInputForTest(task), title: "trim", nextAction: null },
      version: 3,
    });
    vi.mocked(client.bootstrap).mockResolvedValue({
      storeGeneration: generation,
      references: { projects: [], areas: [area], taskTypes: [taskType], readBoundary: 3 },
      home: { ...home([{ ...task, title: "trim", nextAction: null, version: 3 }]), readBoundary: 3 },
    });
    fireEvent.click(screen.getByRole("button", { name: "保存任务" }));
    await screen.findByText(/已保存 · 任务 v3/);
    expect(screen.getByLabelText("任务标题")).toHaveValue("trim");
    expect(screen.queryByText("任务在其他窗口已更新；本地输入和原版本已保留。")).not.toBeInTheDocument();
    vi.mocked(client.bootstrap).mockResolvedValue({
      storeGeneration: generation,
      references: { projects: [], areas: [area], taskTypes: [taskType], readBoundary: 4 },
      home: { ...home([{ ...task, title: "外部v4", version: 4 }]), readBoundary: 4 },
    });
    fireEvent.focus(window);
    await screen.findByText("任务在其他窗口已更新；本地输入和原版本已保留。");
    expect(screen.getByLabelText("任务标题")).toHaveValue("trim");
  });

  it.each([5, 6])("ACK后权威v%s不匹配不吞外写，CAS拒绝仍保留输入", async (version) => {
    const initial = { ...task, version: 4 };
    const client = fakeClient([initial]);
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
    fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "本窗S0" } });
    vi.mocked(client.getTaskWriteSnapshot).mockResolvedValueOnce({
      task: { ...taskInputForTest(task), title: "外部写" },
      version,
    });
    vi.mocked(client.bootstrap).mockResolvedValue({
      storeGeneration: generation,
      references: { projects: [], areas: [area], taskTypes: [taskType], readBoundary: version },
      home: { ...home([{ ...task, title: "外部写", version }]), readBoundary: version },
    });
    fireEvent.click(screen.getByRole("button", { name: "保存任务" }));
    await screen.findByText("已提交，但权威任务另有变化；本地输入已保留，请核对最新版本。");
    await screen.findByText("任务在其他窗口已更新；本地输入和原版本已保留。");
    expect(screen.getByLabelText("任务标题")).toHaveValue("本窗S0");
    expect(screen.queryByText(/已保存 · 任务 v/)).not.toBeInTheDocument();
    vi.mocked(client.updateTask).mockRejectedValueOnce({ code: "version_conflict", detail: "external wins CAS" });
    fireEvent.click(screen.getByRole("button", { name: "保留本地并基于最新版保存" }));
    await screen.findByText("版本冲突：另一处已更新任务；当前本地编辑已保留。");
    expect(screen.getByLabelText("任务标题")).toHaveValue("本窗S0");
  });

  it.each(["snapshot_failure", "wrong_ack", "lost_ack"])("%s只原ID对账，pending刷新不假外写且不重写", async (mode) => {
    const client = fakeClient();
    const original = vi.mocked(client.updateTask).getMockImplementation()!;
    if (mode !== "snapshot_failure")
      vi.mocked(client.updateTask).mockImplementationOnce(async (...args) => {
        const result = await original(...args);
        if (mode === "lost_ack") throw { code: "transport_error", detail: "lost ack" };
        return { ...result, operationId: "foreign-operation" };
      });
    else
      vi.mocked(client.getTaskWriteSnapshot).mockRejectedValueOnce({
        code: "storage_unavailable",
        detail: "snapshot unavailable",
      });
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
    fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "原ID" } });
    fireEvent.click(screen.getByRole("button", { name: "保存任务" }));
    await screen.findByRole("button", { name: "保存待确认" });
    const originalId = vi.mocked(client.updateTask).mock.calls[0][3];
    fireEvent.focus(window);
    await waitFor(() => expect(screen.getByRole("button", { name: "打开 原ID 详情" })).toBeVisible());
    expect(screen.queryByText("任务在其他窗口已更新；本地输入和原版本已保留。")).not.toBeInTheDocument();
    expect(screen.queryByText(/已保存 · 任务 v/)).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "重新对账" }));
    await screen.findByText(/对账确认已保存 · 任务 v2/);
    expect(client.reconcileTaskFieldOperation).toHaveBeenCalledWith(
      generation,
      originalId,
      expect.objectContaining({ title: "原ID" }),
      1,
    );
    expect(client.updateTask).toHaveBeenCalledTimes(1);
    expect(screen.queryByText("任务在其他窗口已更新；本地输入和原版本已保留。")).not.toBeInTheDocument();
  });

  it.each(["success", "failure"])("旧instance %s回包不写新任务基线/横幅/恢复记录", async (outcome) => {
    const old = fakeClient();
    let release!: () => void;
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    vi.mocked(old.updateTask).mockImplementationOnce(async (_g, _t, _v, operationId) => {
      await gate;
      if (outcome === "failure") throw { code: "transport_error", detail: "old failure" };
      return { operationId: operationId!, commitSeq: 2, replayed: false };
    });
    const view = render(<ConnectedHomePage client={old} />);
    fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
    fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "old" } });
    fireEvent.click(screen.getByRole("button", { name: "保存任务" }));
    await waitFor(() => expect(old.updateTask).toHaveBeenCalledTimes(1));
    view.unmount();
    const second = { ...task, id: "30000000-0000-4000-8000-000000000099", title: "new task" };
    const next = fakeClient([second]);
    const newerGeneration = "40000000-0000-4000-8000-000000000099";
    const boot = vi.mocked(next.bootstrap).getMockImplementation()!;
    vi.mocked(next.bootstrap).mockImplementation(async (...args) => ({
      ...(await boot(...args)),
      storeGeneration: newerGeneration,
    }));
    render(<ConnectedHomePage client={next} />);
    fireEvent.click(await screen.findByRole("button", { name: "打开 new task 详情" }));
    fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "new S1" } });
    const before = Object.entries(localStorage).sort();
    await act(async () => {
      release();
      await gate;
    });
    expect(screen.getByLabelText("任务标题")).toHaveValue("new S1");
    expect(Object.entries(localStorage).sort()).toEqual(before);
    expect(old.getTaskWriteSnapshot).not.toHaveBeenCalled();
    expect(next.updateTask).not.toHaveBeenCalled();
    expect(screen.queryByText("任务在其他窗口已更新；本地输入和原版本已保留。")).not.toBeInTheDocument();
  });

  it.each(["success", "failure"])("旧慢snapshot %s不污染同task新generation实例", async (outcome) => {
    const old = fakeClient();
    let release!: () => void;
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    vi.mocked(old.getTaskWriteSnapshot).mockImplementationOnce(async () => {
      await gate;
      if (outcome === "failure") throw { code: "storage_unavailable", detail: "old snapshot" };
      return { task: { ...taskInputForTest(task), title: "old" }, version: 2 };
    });
    const view = render(<ConnectedHomePage client={old} />);
    fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
    fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "old" } });
    fireEvent.click(screen.getByRole("button", { name: "保存任务" }));
    await waitFor(() => expect(old.getTaskWriteSnapshot).toHaveBeenCalledTimes(1));
    view.unmount();
    const next = fakeClient([{ ...task, title: "new generation", version: 7 }]);
    const boot = vi.mocked(next.bootstrap).getMockImplementation()!;
    vi.mocked(next.bootstrap).mockImplementation(async (...args) => ({
      ...(await boot(...args)),
      storeGeneration: "40000000-0000-4000-8000-000000000099",
    }));
    render(<ConnectedHomePage client={next} />);
    fireEvent.click(await screen.findByRole("button", { name: "打开 new generation 详情" }));
    fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "fresh S1" } });
    const before = Object.entries(localStorage).sort();
    await act(async () => {
      release();
      await gate;
    });
    expect(screen.getByLabelText("任务标题")).toHaveValue("fresh S1");
    expect(Object.entries(localStorage).sort()).toEqual(before);
    expect(screen.queryByText(/已保存 · 任务 v2|版本同步待重试/)).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "保存任务" }));
    await waitFor(() => expect(next.updateTask).toHaveBeenCalledTimes(1));
    expect(vi.mocked(next.updateTask).mock.calls[0][2]).toBe(7);
  });

  it("外部刷新更新列表但不推进 dirty 详情的本地输入与原版本", async () => {
    const client = fakeClient();
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
    fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "本地未保存" } });
    vi.mocked(client.bootstrap).mockResolvedValue({
      storeGeneration: generation,
      references: { projects: [], areas: [area], taskTypes: [taskType], readBoundary: 2 },
      home: { ...home([{ ...task, title: "外部新版", version: 2 }]), readBoundary: 2 },
    });
    fireEvent.focus(window);
    expect(await screen.findByText("任务在其他窗口已更新；本地输入和原版本已保留。")).toBeVisible();
    expect(screen.getByLabelText("任务标题")).toHaveValue("本地未保存");
    expect(screen.getByRole("button", { name: "打开 外部新版 详情" })).toBeVisible();
    expect(client.updateTask).not.toHaveBeenCalled();
  });

  it("后台读取失败保留最后列表，显式重试可恢复", async () => {
    const client = fakeClient();
    render(<ConnectedHomePage client={client} />);
    await screen.findByRole("button", { name: `打开 ${task.title} 详情` });
    await act(async () => {});
    vi.mocked(client.bootstrap).mockRejectedValueOnce(new Error("合成暂时离线"));
    fireEvent.focus(window);
    expect(await screen.findByRole("button", { name: "重试刷新" })).toBeVisible();
    expect(screen.getByRole("button", { name: `打开 ${task.title} 详情` })).toBeVisible();
    fireEvent.click(screen.getByRole("button", { name: "重试刷新" }));
    await waitFor(() => expect(screen.queryByRole("button", { name: "重试刷新" })).not.toBeInTheDocument());
  });

  it("任务点「移入回收站」直接用稳定版本移入，双击仅一次写入，底部给撤销", async () => {
    const client = fakeClient();
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
    const move = await screen.findByRole("button", { name: "移入回收站" });
    fireEvent.click(move);
    fireEvent.click(move);
    expect(screen.queryByRole("group", { name: "确认危险操作" })).not.toBeInTheDocument();
    await waitFor(() => expect(client.moveTaskToTrash).toHaveBeenCalledTimes(1));
    expect(client.moveTaskToTrash).toHaveBeenCalledWith(
      generation,
      { rootKind: "task", rootId: task.id, objectVersion: task.version },
      expect.any(String),
    );
    await waitFor(() =>
      expect(screen.queryByRole("button", { name: `打开 ${task.title} 详情` })).not.toBeInTheDocument(),
    );
    expect(screen.getByRole("status", { name: "回收站提示" })).toHaveTextContent(`「${task.title}」已移入回收站`);
  });

  it("移入后点「撤销」按移入后的版本恢复，任务回到列表", async () => {
    const client = fakeClient();
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
    fireEvent.click(await screen.findByRole("button", { name: "移入回收站" }));
    const toast = await screen.findByRole("status", { name: "回收站提示" });
    fireEvent.click(within(toast).getByRole("button", { name: "撤销" }));
    await waitFor(() =>
      expect(client.restoreTaskFromTrash).toHaveBeenCalledWith(generation, {
        rootKind: "task",
        rootId: task.id,
        objectVersion: task.version + 1,
      }),
    );
    await waitFor(() =>
      expect(screen.getByRole("status", { name: "回收站提示" })).toHaveTextContent(`已恢复「${task.title}」`),
    );
    expect(await screen.findByRole("button", { name: `打开 ${task.title} 详情` })).toBeVisible();
  });

  it("撤销被拒绝时提示去回收站恢复，不显示成功", async () => {
    const client = fakeClient();
    vi.mocked(client.restoreTaskFromTrash!).mockResolvedValueOnce({
      operationId: "70000000-0000-4000-8000-0000000000ab",
      outcome: "explicit_failed",
      rootKind: "task",
      rootId: task.id,
      objectVersion: null,
      errorCode: "version_conflict",
      replayed: false,
    });
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
    fireEvent.click(await screen.findByRole("button", { name: "移入回收站" }));
    fireEvent.click(
      within(await screen.findByRole("status", { name: "回收站提示" })).getByRole("button", { name: "撤销" }),
    );
    await waitFor(() =>
      expect(screen.getByRole("status", { name: "回收站提示" })).toHaveTextContent(
        `没能撤销「${task.title}」，可以到回收站里恢复`,
      ),
    );
    expect(screen.queryByText(/已恢复/)).not.toBeInTheDocument();
  });

  it("底部同一时间只有一条提示：完成另一条任务会收起回收站提示", async () => {
    const other = { ...task, id: "10000000-0000-4000-8000-0000000000b2", title: "另一条任务" };
    const client = fakeClient([task, other]);
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
    fireEvent.click(await screen.findByRole("button", { name: "移入回收站" }));
    expect(await screen.findByRole("status", { name: "回收站提示" })).toBeVisible();
    fireEvent.click(await screen.findByRole("button", { name: `完成“${other.title}”` }));
    expect(await screen.findByRole("status", { name: "任务完成提示" })).toBeVisible();
    expect(screen.queryByRole("status", { name: "回收站提示" })).not.toBeInTheDocument();
  });

  it("回收站撤销进行中完成另一条任务：只剩完成提示，迟到的撤销结果不再弹回", async () => {
    const other = { ...task, id: "10000000-0000-4000-8000-0000000000b3", title: "第三条任务" };
    const client = fakeClient([task, other]);
    let finishRestore!: (value: { outcome: string }) => void;
    vi.mocked(client.restoreTaskFromTrash!).mockImplementationOnce(
      () => new Promise((resolve) => (finishRestore = resolve as typeof finishRestore)),
    );
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
    fireEvent.click(await screen.findByRole("button", { name: "移入回收站" }));
    fireEvent.click(
      within(await screen.findByRole("status", { name: "回收站提示" })).getByRole("button", { name: "撤销" }),
    );
    fireEvent.click(await screen.findByRole("button", { name: `完成“${other.title}”` }));
    expect(await screen.findByRole("status", { name: "任务完成提示" })).toBeVisible();
    expect(screen.queryByRole("status", { name: "回收站提示" })).not.toBeInTheDocument();
    await act(async () => finishRestore({ outcome: "committed" }));
    expect(screen.getByRole("status", { name: "任务完成提示" })).toBeVisible();
    expect(screen.queryByRole("status", { name: "回收站提示" })).not.toBeInTheDocument();
  });

  it("任务移入失败保留当前详情，unknown 只允许原 operation 对账或重试", async () => {
    const client = fakeClient();
    vi.mocked(client.moveTaskToTrash).mockResolvedValueOnce({
      operationId: "70000000-0000-4000-8000-000000000001",
      outcome: "result_unknown",
      rootKind: "task",
      rootId: task.id,
      objectVersion: null,
      errorCode: null,
      replayed: false,
    });
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
    fireEvent.click(await screen.findByRole("button", { name: "移入回收站" }));
    expect(await screen.findByText(/移入结果待确认/)).toBeVisible();
    expect(screen.queryByRole("status", { name: "回收站提示" })).not.toBeInTheDocument();
    const journal = JSON.parse(
      Array.from({ length: localStorage.length }, (_, index) => localStorage.key(index))
        .map((key) => key && localStorage.getItem(key))
        .find((value) => value?.includes("trash.move.task"))!,
    );
    fireEvent.click(screen.getByRole("button", { name: "对账移入操作" }));
    await waitFor(() => expect(client.getTrashOperation).toHaveBeenCalledWith(journal.operationId));
    fireEvent.click(screen.getByRole("button", { name: "使用原操作重试移入" }));
    await waitFor(() => expect(client.moveTaskToTrash).toHaveBeenCalledTimes(2));
    expect(vi.mocked(client.moveTaskToTrash).mock.calls[1][2]).toBe(journal.operationId);
  });

  it("字段刚改过时先保存再移入回收站", async () => {
    const client = fakeClient();
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
    fireEvent.change(await screen.findByLabelText("任务标题"), { target: { value: "未保存更改" } });
    fireEvent.click(screen.getByRole("button", { name: "移入回收站" }));
    await waitFor(() => expect(client.moveTaskToTrash).toHaveBeenCalledTimes(1));
    expect(vi.mocked(client.updateTask).mock.calls[0][1]).toMatchObject({ title: "未保存更改" });
    expect(vi.mocked(client.updateTask).mock.invocationCallOrder[0]).toBeLessThan(
      vi.mocked(client.moveTaskToTrash).mock.invocationCallOrder[0],
    );
  });

  it("任务详情有草稿时完成要二次确认，取消零写且双击只派发一次；详情里不再有归档", async () => {
    const client = fakeClient();
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
    expect(screen.queryByRole("button", { name: "归档" })).not.toBeInTheDocument();
    fireEvent.change(await findNotes(), { target: { value: "待保留草稿" } });
    fireEvent.click(screen.getByRole("button", { name: "完成" }));
    expect(client.completeTask).not.toHaveBeenCalled();
    expect(screen.getByRole("group", { name: "确认危险操作" })).toHaveTextContent("还没保存的修改会先保留下来");
    fireEvent.click(screen.getByRole("button", { name: "取消" }));
    expect(client.completeTask).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "完成" }));
    const confirm = screen.getByRole("button", { name: "确认完成" });
    fireEvent.click(confirm);
    fireEvent.click(confirm);
    await waitFor(() => expect(client.completeTask).toHaveBeenCalledTimes(1));
    expect(vi.mocked(client.saveDraft).mock.calls.at(-1)).toEqual(
      expect.arrayContaining([expect.objectContaining({ notes: "待保留草稿" })]),
    );
  });

  it("任务详情草稿丢弃失败保留编辑内容，重新确认双击只派发一次", async () => {
    const client = fakeClient();
    vi.mocked(client.discardDraft).mockRejectedValueOnce({ code: "storage_unavailable", detail: "写入失败" });
    vi.mocked(client.getTaskDetail).mockResolvedValue({
      ...detail,
      draft: {
        draftId: "70000000-0000-4000-8000-0000000000d1",
        taskId: task.id,
        baseVersion: 0,
        payload: { notes: "不能丢的草稿", links: [] },
        pendingOperationId: null,
        pendingPayload: null,
        state: "editing",
        version: 1,
      },
    });
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
    const notes = await findNotes();
    await waitFor(() => expect(notes).toHaveValue("不能丢的草稿"));
    fireEvent.click(screen.getByRole("button", { name: "放弃修改" }));
    expect(client.discardDraft).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "确认放弃修改" }));
    expect(await screen.findByText(/本地存储暂时不可用/)).toBeVisible();
    expect(notes).toHaveValue("不能丢的草稿");
    fireEvent.click(screen.getByRole("button", { name: "放弃修改" }));
    const confirm = screen.getByRole("button", { name: "确认放弃修改" });
    fireEvent.click(confirm);
    fireEvent.click(confirm);
    await waitFor(() => expect(client.discardDraft).toHaveBeenCalledTimes(2));
  });

  it("重启后自动打开任务并对账未决的移入操作", async () => {
    const operationId = "70000000-0000-4000-8000-000000000002";
    localStorage.setItem(
      `jisi.recovery.v1.${operationId}`,
      JSON.stringify({
        version: 1,
        journalRevision: 1,
        operationId,
        storeGeneration: generation,
        capability: "trash.move.task",
        binding: { rootKind: "task", rootId: task.id, objectVersion: task.version },
        state: "result_unknown",
        updatedAt: "2026-09-04T00:00:00Z",
      }),
    );
    const client = fakeClient();
    vi.mocked(client.getTrashOperation).mockResolvedValue({
      operationId,
      outcome: "prepared",
      commitSeq: null,
      errorCode: null,
      resultCanonical: null,
    });
    render(<ConnectedHomePage client={client} />);
    expect(await screen.findByRole("button", { name: "使用原操作重试移入" })).toBeVisible();
    expect(client.getTrashOperation).toHaveBeenCalledWith(operationId);
  });

  it("展示真实空库且不混入样例或假入口", async () => {
    render(<ConnectedHomePage client={fakeClient([])} />);
    expect(await screen.findByText("还没有任务")).toBeVisible();
    expect(screen.getByText("在上面随手记一笔，或直接创建一条任务。")).toBeVisible();
    // Search, view, filter and sort mean nothing with zero tasks.
    expect(screen.queryByRole("region", { name: "任务视图设置" })).not.toBeInTheDocument();
    expect(screen.queryByText("完成首页信息架构调整")).not.toBeInTheDocument();
    expect(screen.queryByText("快速记录")).not.toBeInTheDocument();
    expect(screen.queryByText("知识库")).not.toBeInTheDocument();
    expect(screen.queryByText("Obsidian")).not.toBeInTheDocument();
  });

  it("maintenance admission 关闭时显示安全停写页而不是通用故障", async () => {
    const client = fakeClient();
    vi.mocked(client.bootstrap).mockRejectedValue({ code: "restore_busy", detail: "maintenance active" });
    render(<ConnectedHomePage client={client} />);
    expect(await screen.findByText("工作台维护中")).toBeVisible();
    expect(screen.getByText("本地业务数据已安全停写，维护结束后可重新加载。")).toBeVisible();
    expect(screen.getByRole("button", { name: "重新检查" })).toBeVisible();
    expect(screen.queryByText("无法加载本地任务")).not.toBeInTheDocument();
  });

  it("新建任务成功后才进入权威首页", async () => {
    const client = fakeClient([]);
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: "创建第一条任务" }));
    fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "新建真任务" } });
    fireEvent.click(screen.getByRole("button", { name: "创建任务" }));
    expect(await screen.findByText("新建真任务")).toBeVisible();
    expect(client.createTask).toHaveBeenCalledTimes(1);
  });

  it("新建任务取消与重挂恢复未提交全字段，不自动创建任务", async () => {
    const client = fakeClient([]);
    const view = render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: "创建第一条任务" }));
    fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "尚未创建的本地草稿" } });
    fireEvent.change(nextActionField(), { target: { value: "保留下一步" } });
    fireEvent.click(screen.getByRole("button", { name: "取消" }));
    view.unmount();
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: "创建第一条任务" }));
    expect(screen.getByLabelText("任务标题")).toHaveValue("尚未创建的本地草稿");
    expect(nextActionField()).toHaveValue("保留下一步");
    expect(client.createTask).not.toHaveBeenCalled();
    expect(client.saveDraft).not.toHaveBeenCalled();
  });

  it("新任务草稿quota失败零派发且输入保留", async () => {
    const client = fakeClient([]);
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: "创建第一条任务" }));
    const storage = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new DOMException("full", "QuotaExceededError");
    });
    fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "不能丢的输入" } });
    fireEvent.click(screen.getByRole("button", { name: "创建任务" }));
    expect(client.createTask).not.toHaveBeenCalled();
    expect(screen.getByLabelText("任务标题")).toHaveValue("不能丢的输入");
    expect(screen.getByRole("alert")).toHaveTextContent("草稿");
    storage.mockRestore();
    fireEvent.click(screen.getByRole("button", { name: "取消" }));
    await waitFor(() => expect(screen.queryByLabelText("新建任务面板")).not.toBeInTheDocument());
    fireEvent.click(screen.getByRole("button", { name: "创建第一条任务" }));
    expect(screen.getByLabelText("任务标题")).toHaveValue("不能丢的输入");
    expect(client.createTask).not.toHaveBeenCalled();
  });
  it("非法新任务journal原文保留且不派发", async () => {
    const client = fakeClient([]);
    const key = `workbench:new-task-draft:${generation}`;
    const raw = '{"version":1,"pending":false}';
    localStorage.setItem(key, raw);
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: "创建第一条任务" }));
    fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "不能绕过坏记录" } });
    fireEvent.click(screen.getByRole("button", { name: "创建任务" }));
    expect(client.createTask).not.toHaveBeenCalled();
    expect(localStorage.getItem(key)).toBe(raw);
    expect(screen.getByRole("alert")).toHaveTextContent("异常");
  });

  it("空标题但优先级已改且quota失败也阻止离开", async () => {
    const client = fakeClient([]);
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: "创建第一条任务" }));
    vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new DOMException("full", "QuotaExceededError");
    });
    fireEvent.change(screen.getByLabelText("任务优先级"), { target: { value: "high" } });
    const leave = vi.fn();
    act(() => requestProtectedLeave(leave, "navigate"));
    await act(async () => {
      await Promise.resolve();
    });
    expect(leave).not.toHaveBeenCalled();
    expect(screen.getByLabelText("任务优先级")).toHaveValue("high");
  });

  it("新任务明确校验拒绝后可同ID纠正，不永久重放原失败请求", async () => {
    const client = fakeClient([]);
    const original = vi.mocked(client.createTask).getMockImplementation()!;
    vi.mocked(client.createTask)
      .mockRejectedValueOnce({ code: "validation_failed", detail: "bad title" })
      .mockImplementation(original);
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: "创建第一条任务" }));
    fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "旧失败名称" } });
    fireEvent.click(screen.getByRole("button", { name: "创建任务" }));
    const correct = await screen.findByRole("button", { name: "纠正明确失败的请求" });
    fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "纠正名称" } });
    fireEvent.click(correct);
    fireEvent.click(await screen.findByRole("button", { name: "创建任务" }));
    await waitFor(() => expect(client.createTask).toHaveBeenCalledTimes(2));
    const calls = vi.mocked(client.createTask).mock.calls;
    expect(calls[1][1]).toEqual(expect.objectContaining({ id: calls[0][1].id, title: "纠正名称" }));
    expect(calls[1][2]).not.toBe(calls[0][2]);
  });

  it("创建S0在途S1仍属于同任务，ACK后继续编辑而非创建第二条", async () => {
    const client = fakeClient([]);
    const original = vi.mocked(client.createTask).getMockImplementation()!;
    let release!: () => void;
    vi.mocked(client.createTask).mockImplementation(async (generation, input, operationId) => {
      await new Promise<void>((resolve) => {
        release = resolve;
      });
      return original(generation, input, operationId);
    });
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: "创建第一条任务" }));
    fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "创建S0" } });
    fireEvent.click(screen.getByRole("button", { name: "创建任务" }));
    fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "同任务S1" } });
    await act(async () => release());
    await waitFor(() => expect(screen.getByLabelText("任务标题")).toHaveValue("同任务S1"));
    expect(await screen.findByRole("button", { name: "保存任务" })).toBeVisible();
    expect(client.createTask).toHaveBeenCalledTimes(1);
    const createdId = vi.mocked(client.createTask).mock.calls[0][1].id;
    fireEvent.click(screen.getByRole("button", { name: "保存任务" }));
    await waitFor(() =>
      expect(client.updateTask).toHaveBeenCalledWith(
        expect.any(String),
        expect.objectContaining({ id: createdId, title: "同任务S1" }),
        1,
        expect.any(String),
      ),
    );
    expect(client.createTask).toHaveBeenCalledTimes(1);
  });

  it("新任务unknown原请求重试保持ID/op和S1，双击零第二操作", async () => {
    const client = fakeClient([]);
    const original = vi.mocked(client.createTask).getMockImplementation()!;
    vi.mocked(client.createTask)
      .mockRejectedValueOnce({ code: "result_unknown", detail: "lost" })
      .mockImplementation(original);
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: "创建第一条任务" }));
    fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "S0" } });
    const create = screen.getByRole("button", { name: "创建任务" });
    fireEvent.click(create);
    fireEvent.click(create);
    const retry = await screen.findByRole("button", { name: "核对并重试原请求" });
    expect(client.createTask).toHaveBeenCalledTimes(1);
    const first = vi.mocked(client.createTask).mock.calls[0];
    fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "S1" } });
    fireEvent.click(retry);
    await screen.findByRole("button", { name: "保存任务" });
    expect(vi.mocked(client.createTask).mock.calls[1]).toEqual(first);
    expect(screen.getByLabelText("任务标题")).toHaveValue("S1");
  });
  it("创建ACK后snapshot失败只重新同步，不二次create", async () => {
    const client = fakeClient([]);
    const original = vi.mocked(client.getTaskWriteSnapshot).getMockImplementation()!;
    vi.mocked(client.getTaskWriteSnapshot)
      .mockRejectedValueOnce(new Error("snapshot offline"))
      .mockImplementation(original);
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: "创建第一条任务" }));
    fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "已创建" } });
    fireEvent.click(screen.getByRole("button", { name: "创建任务" }));
    fireEvent.click(await screen.findByRole("button", { name: "重新同步已提交任务" }));
    await screen.findByText("已创建");
    expect(client.createTask).toHaveBeenCalledTimes(1);
    expect(localStorage.getItem(`workbench:new-task-draft:${generation}`)).toBeNull();
  });
  it("已创建同ID权威版本更高可核对后继续编辑，不另建任务", async () => {
    const client = fakeClient([]);
    const original = vi.mocked(client.getTaskWriteSnapshot).getMockImplementation()!;
    vi.mocked(client.getTaskWriteSnapshot).mockImplementation(async (id) => ({ ...(await original(id)), version: 6 }));
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: "创建第一条任务" }));
    fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "S0" } });
    fireEvent.click(screen.getByRole("button", { name: "创建任务" }));
    fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "S1" } });
    fireEvent.click(await screen.findByRole("button", { name: "核对最新版本后继续编辑" }));
    fireEvent.click(await screen.findByRole("button", { name: "保存任务" }));
    await waitFor(() => expect(client.updateTask).toHaveBeenCalledTimes(1));
    const id = vi.mocked(client.createTask).mock.calls[0][1].id;
    expect(client.updateTask).toHaveBeenCalledWith(
      generation,
      expect.objectContaining({ id, title: "S1" }),
      6,
      expect.any(String),
    );
    expect(client.createTask).toHaveBeenCalledTimes(1);
  });
  it("旧创建实例ACK不能覆盖重挂后的输入和journal", async () => {
    const client = fakeClient([]);
    const original = vi.mocked(client.createTask).getMockImplementation()!;
    let release!: () => void;
    vi.mocked(client.createTask).mockImplementation(async (...args) => {
      await new Promise<void>((resolve) => {
        release = resolve;
      });
      return original(...args);
    });
    const view = render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: "创建第一条任务" }));
    fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "旧S0" } });
    fireEvent.click(screen.getByRole("button", { name: "创建任务" }));
    view.unmount();
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: "创建第一条任务" }));
    fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "新实例S1" } });
    const raw = localStorage.getItem(`workbench:new-task-draft:${generation}`);
    await act(async () => release());
    expect(screen.getByLabelText("任务标题")).toHaveValue("新实例S1");
    expect(localStorage.getItem(`workbench:new-task-draft:${generation}`)).toBe(raw);
    expect(client.createTask).toHaveBeenCalledTimes(1);
  });
  it("新任务默认无安排，具体日期必填且切换会明确提示移除日期", async () => {
    const client = fakeClient([]);
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: "创建第一条任务" }));
    expect(screen.getByLabelText("任务时间计划")).toHaveValue("unscheduled");
    expect(screen.queryByLabelText("任务具体日期")).not.toBeInTheDocument();

    fireEvent.change(screen.getByLabelText("任务时间计划"), { target: { value: "dated" } });
    expect(screen.getByLabelText("任务具体日期")).toBeRequired();
    expect(screen.getByRole("button", { name: "创建任务" })).toBeDisabled();
    fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "短期任务" } });
    fireEvent.change(screen.getByLabelText("任务具体日期"), { target: { value: "2026-08-31" } });
    expect(screen.getByRole("button", { name: "创建任务" })).toBeEnabled();

    fireEvent.change(screen.getByLabelText("任务时间计划"), { target: { value: "short_term" } });
    expect(screen.queryByLabelText("任务具体日期")).not.toBeInTheDocument();
    expect(screen.getByText("保存将移除原具体日期。")).toBeVisible();
    fireEvent.click(screen.getByRole("button", { name: "创建任务" }));
    await waitFor(() =>
      expect(client.createTask).toHaveBeenCalledWith(
        expect.any(String),
        expect.objectContaining({ timePlan: { kind: "short_term", date: null } }),
        expect.any(String),
      ),
    );
  });

  it("首页展示四态时间计划且时间计划排序走单次原子 bootstrap", async () => {
    const tasks: PersistedTask[] = [
      { ...task, id: `${task.id.slice(0, -1)}2`, title: "日期任务", timePlan: { kind: "dated", date: "2099-12-31" } },
      { ...task, id: `${task.id.slice(0, -1)}3`, title: "短期任务", timePlan: { kind: "short_term", date: null } },
      { ...task, id: `${task.id.slice(0, -1)}4`, title: "长期任务", timePlan: { kind: "long_term", date: null } },
      { ...task, id: `${task.id.slice(0, -1)}5`, title: "无安排任务", timePlan: { kind: "unscheduled", date: null } },
    ];
    const client = fakeClient(tasks);
    render(<ConnectedHomePage client={client} />);
    expect(await screen.findByText("12/31")).toBeVisible();
    expect(screen.getByText("短期")).toBeVisible();
    expect(screen.getByText("长期")).toBeVisible();
    expect(screen.getByText("无安排")).toBeVisible();
    fireEvent.click(screen.getByRole("button", { name: "时间计划" }));
    await waitFor(() => expect(client.bootstrap).toHaveBeenCalledWith("project", "time_plan"));
  });

  it("视图切换均重新读取原子权威快照", async () => {
    const client = fakeClient();
    render(<ConnectedHomePage client={client} />);
    await screen.findByText(task.title);
    for (const label of ["按类型", "列表", "时间计划", "优先级"])
      fireEvent.click(screen.getByRole("button", { name: label }));
    await waitFor(() => expect(client.bootstrap).toHaveBeenCalledWith("project", "priority"));
    expect(new Set(screen.getAllByTestId("task-row").map((row) => row.dataset.taskId))).toEqual(new Set([task.id]));
  });

  it("类型与待办连续切换串行执行且最后选择胜出", async () => {
    const client = fakeClient();
    const baseBootstrap = vi.mocked(client.bootstrap).getMockImplementation()!;
    let active = 0;
    let maximum = 0;
    vi.mocked(client.bootstrap).mockImplementation(async (...args) => {
      active += 1;
      maximum = Math.max(maximum, active);
      await new Promise((resolve) => window.setTimeout(resolve, 10));
      try {
        return await baseBootstrap(...args);
      } finally {
        active -= 1;
      }
    });
    render(<ConnectedHomePage client={client} />);
    await screen.findByText(task.title);

    fireEvent.click(screen.getByRole("button", { name: "按类型" }));
    fireEvent.click(screen.getByRole("button", { name: "列表" }));
    fireEvent.click(screen.getByRole("button", { name: "按类型" }));

    await waitFor(() => expect(screen.getByRole("button", { name: "按类型" })).toHaveAttribute("aria-pressed", "true"));
    await waitFor(() => expect(active).toBe(0));
    const requestedGroups = vi.mocked(client.bootstrap).mock.calls.map(([groupBy]) => groupBy);
    expect(requestedGroups).toContain("task_type");
    expect(requestedGroups).toContain("project");
    expect(maximum).toBe(1);
    expect(screen.getAllByTestId("task-row")).toHaveLength(1);
    expect(screen.queryByText(/待修复/)).not.toBeInTheDocument();
  });

  it("写入失败时不乐观移除任务", async () => {
    const client = fakeClient();
    vi.mocked(client.completeTask).mockRejectedValueOnce({ code: "storage_unavailable", detail: "disk busy" });
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
    fireEvent.click(await screen.findByRole("button", { name: "完成" }));
    expect(await screen.findByText(/本地存储暂时不可用/)).toBeVisible();
    expect(screen.getAllByText(task.title)[0]).toBeVisible();
  });

  it("详情关闭控件至少44px且不受header flex收缩", async () => {
    const client = fakeClient();
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
    const close = await screen.findByRole("button", { name: "关闭任务详情" });
    const style = getComputedStyle(close);
    expect(style.width).toBe("44px");
    expect(style.height).toBe("44px");
    expect(style.minWidth).toBe("44px");
    expect(style.minHeight).toBe("44px");
    expect(style.flexShrink).toBe("0");
    expect(close.parentElement).toHaveClass("panel-header");
    const taskTypeSelect = screen.getByRole("combobox", { name: "任务类型" });
    const selectStyle = getComputedStyle(taskTypeSelect);
    expect(selectStyle.height).toBe("44px");
    expect(selectStyle.minHeight).toBe("44px");
    expect(selectStyle.appearance).toBe("none");
    // jsdom mis-ranks the earlier mixed selector list's background shorthand;
    // keep geometry/appearance computed, and inspect the exact arrow rule.
    const selectRule = Array.from(document.styleSheets)
      .flatMap((sheet) => Array.from(sheet.cssRules))
      .find((rule) => rule instanceof CSSStyleRule && rule.selectorText === ".form-grid select") as
      | CSSStyleRule
      | undefined;
    expect(selectRule).toBeDefined();
    expect(selectRule!.style.getPropertyValue("background-image")).toContain('url("data:image/svg+xml,');
    expect(selectRule!.style.getPropertyValue("background-size")).toBe("10px 6px");
    expect(selectRule!.style.getPropertyValue("background-repeat")).toBe("no-repeat");
    expect(taskTypeSelect.tagName).toBe("SELECT");
  });

  it("点击完成圆圈直接调用权威命令并显示撤销提示", async () => {
    const client = fakeClient();
    render(<ConnectedHomePage client={client} />);
    const complete = await screen.findByRole("button", { name: `完成“${task.title}”` });
    expect(complete).toHaveAttribute("type", "button");
    expect(getComputedStyle(complete).width).toBe("44px");
    expect(getComputedStyle(complete).height).toBe("44px");
    fireEvent.click(complete);
    await waitFor(() => expect(client.completeTask).toHaveBeenCalledWith(expect.any(String), task.id, task.version));
    expect(await screen.findByText("还没有任务")).toBeVisible();
    const toast = screen.getByRole("status", { name: "任务完成提示" });
    expect(toast).toHaveTextContent(`已完成「${task.title}」`);
    expect(screen.getByRole("button", { name: "撤销" })).toBeEnabled();
    expect(screen.queryByRole("button", { name: "确认完成" })).not.toBeInTheDocument();
  });

  it("完成圆圈默认空心，✓ 不常显，进行中不用绿色圈", async () => {
    const active = { ...task, status: "in_progress" as const };
    render(<ConnectedHomePage client={fakeClient([active])} />);
    const complete = await screen.findByRole("button", { name: `完成“${active.title}”` });
    expect(getComputedStyle(complete.querySelector("span")!).opacity).toBe("0");
    const ringRules = Array.from(document.styleSheets)
      .flatMap((sheet) => Array.from(sheet.cssRules))
      .filter((rule) => rule instanceof CSSStyleRule && /completion-in[-_]progress/.test(rule.selectorText));
    expect(ringRules).toHaveLength(0);
  });

  it("撤销按原 ID 读回已完成权威版本后沿恢复命令恢复为待办", async () => {
    const client = fakeClient();
    const completed = { ...task, status: "completed" as const, version: task.version + 1 };
    vi.mocked(client.queryTasksByLifecycle).mockResolvedValue({
      readBoundary: 1,
      total: 1,
      tasks: [{ task: completed, lifecycleAt: "2026-10-14T00:00:00Z" }],
    });
    const restoredVersion = completed.version + 1;
    vi.mocked(client.getTaskWriteSnapshot).mockResolvedValue({
      task: {
        id: task.id,
        title: task.title,
        status: "todo",
        priority: "normal",
        timePlan: task.timePlan,
        nextAction: task.nextAction,
        projectId: task.projectId,
        areaId: task.areaId,
        taskTypeId: task.taskTypeId,
      },
      version: restoredVersion,
    });
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: `完成“${task.title}”` }));
    fireEvent.click(await screen.findByRole("button", { name: "撤销" }));
    await waitFor(() =>
      expect(client.restoreTask).toHaveBeenCalledWith(
        expect.any(String),
        task.id,
        completed.version,
        expect.any(String),
      ),
    );
    expect(client.queryTasksByLifecycle).toHaveBeenCalledWith("completed", "");
    await waitFor(() =>
      expect(screen.getByRole("status", { name: "任务完成提示" })).toHaveTextContent(`「${task.title}」已恢复为未开始`),
    );
    expect(screen.queryByText("任务恢复已提交并同步，可在未完成视图查看已恢复任务。")).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "撤销" })).not.toBeInTheDocument();
  });

  it("撤销时任务已不在已完成列表则零写入并提示", async () => {
    const client = fakeClient();
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: `完成“${task.title}”` }));
    fireEvent.click(await screen.findByRole("button", { name: "撤销" }));
    expect(await screen.findByText("任务已不在「已完成」列表，未撤销。")).toBeVisible();
    expect(client.restoreTask).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "知道了" }));
    expect(screen.queryByRole("status", { name: "任务完成提示" })).not.toBeInTheDocument();
  });

  it("撤销提示约 6 秒后自动消失", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      const client = fakeClient();
      render(<ConnectedHomePage client={client} />);
      fireEvent.click(await screen.findByRole("button", { name: `完成“${task.title}”` }));
      expect(await screen.findByRole("status", { name: "任务完成提示" })).toBeVisible();
      await act(async () => {
        vi.advanceTimersByTime(6100);
      });
      expect(screen.queryByRole("status", { name: "任务完成提示" })).not.toBeInTheDocument();
    } finally {
      vi.useRealTimers();
    }
  });

  it("行内完成失败保留原行与可理解错误，可重试", async () => {
    const client = fakeClient();
    vi.mocked(client.completeTask).mockRejectedValueOnce({ code: "version_conflict", detail: "任务已被更新" });
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: `完成“${task.title}”` }));
    expect(await screen.findByRole("alert")).toHaveTextContent("version_conflict：任务已被更新");
    expect(screen.getByTestId("task-row")).toHaveAttribute("data-task-id", task.id);
    expect(screen.queryByRole("status", { name: "任务完成提示" })).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "刷新任务" })).toBeVisible();
    fireEvent.click(screen.getByRole("button", { name: "重试完成" }));
    await waitFor(() => expect(client.completeTask).toHaveBeenCalledTimes(2));
    expect(await screen.findByText("还没有任务")).toBeVisible();
  });

  it("进行中任务完成后撤销，按原 operation 恢复为进行中", async () => {
    const active = { ...task, status: "in_progress" as const, version: 2 };
    const client = fakeClient([active]);
    const completed = { ...active, status: "completed" as const, version: 3 };
    vi.mocked(client.queryTasksByLifecycle).mockResolvedValue({
      readBoundary: 1,
      total: 1,
      tasks: [{ task: completed, lifecycleAt: "2026-10-14T00:00:00Z" }],
    });
    vi.mocked(client.getTaskWriteSnapshot).mockResolvedValue({
      task: {
        id: active.id,
        title: active.title,
        status: "in_progress",
        priority: "normal",
        timePlan: active.timePlan,
        nextAction: active.nextAction,
        projectId: active.projectId,
        areaId: active.areaId,
        taskTypeId: active.taskTypeId,
      },
      version: 4,
    });
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: `完成“${active.title}”` }));
    await waitFor(() =>
      expect(client.completeTask).toHaveBeenCalledWith(expect.any(String), active.id, active.version),
    );
    const toast = await screen.findByRole("status", { name: "任务完成提示" });
    expect(toast).toHaveTextContent(`已完成「${active.title}」`);
    expect(toast).not.toHaveTextContent("待办");
    fireEvent.click(screen.getByRole("button", { name: "撤销" }));
    await waitFor(() =>
      expect(client.restoreTask).toHaveBeenCalledWith(
        expect.any(String),
        active.id,
        completed.version,
        expect.any(String),
        "in_progress",
      ),
    );
    await waitFor(() =>
      expect(screen.getByRole("status", { name: "任务完成提示" })).toHaveTextContent(
        `「${active.title}」已恢复为进行中`,
      ),
    );
  });

  it("任务字段从 clean 到 dirty，改回权威基线后恢复 clean", async () => {
    const client = fakeClient();
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));

    const clean = await screen.findByRole("button", { name: "保存任务" });
    expect(clean).toBeDisabled();
    expect(clean).toHaveAttribute("data-save-state", "clean");
    expect(getComputedStyle(clean).minHeight).toBe("46px");
    expect(screen.getByText("无更改")).toBeVisible();

    fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "待保存标题" } });
    const dirty = screen.getByRole("button", { name: "保存任务" });
    expect(dirty).toBeEnabled();
    expect(dirty).toHaveAttribute("data-save-state", "dirty");
    expect(getComputedStyle(dirty).minHeight).toBe("46px");
    expect(screen.getByText("有未保存更改")).toBeVisible();

    fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: task.title } });
    expect(screen.getByRole("button", { name: "保存任务" })).toBeDisabled();
    expect(screen.getByText("无更改")).toBeVisible();
  });

  it("保存成功显示版本与本机确认，后续编辑立即覆盖陈旧成功提示", async () => {
    const client = fakeClient();
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
    fireEvent.change(await screen.findByLabelText("任务标题"), { target: { value: "已保存标题" } });
    fireEvent.click(screen.getByRole("button", { name: "保存任务" }));

    expect(await screen.findByText(/已保存 · 任务 v2 · 本机确认 \d{2}:\d{2}:\d{2}/)).toBeVisible();
    expect(screen.getByRole("button", { name: "保存任务" })).toHaveAttribute("data-save-state", "clean");

    fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "保存后再次编辑" } });
    expect(screen.getByRole("button", { name: "保存任务" })).toHaveAttribute("data-save-state", "dirty");
    expect(screen.queryByText(/已保存 · 任务 v2 · 本机确认/)).not.toBeInTheDocument();
    expect(screen.getByText("有未保存更改")).toBeVisible();
  });

  it("同步 ref 锁阻止同 tick 双击，in-flight 编辑保留为 dirty", async () => {
    const client = fakeClient();
    let release!: () => void;
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    vi.mocked(client.updateTask).mockImplementationOnce(
      async (_generation, _input, _version, operationId = crypto.randomUUID()) => {
        await gate;
        return { operationId, commitSeq: 2, replayed: false };
      },
    );
    vi.mocked(client.getTaskWriteSnapshot).mockResolvedValueOnce({
      task: { ...taskInputForTest(task), title: "提交中的 S0" },
      version: 2,
    });
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
    fireEvent.change(await screen.findByLabelText("任务标题"), { target: { value: "提交中的 S0" } });
    const save = screen.getByRole("button", { name: "保存任务" });

    fireEvent.click(save);
    fireEvent.click(save);
    await waitFor(() => expect(client.updateTask).toHaveBeenCalledTimes(1));
    expect(screen.getByRole("button", { name: "正在保存…" })).toBeDisabled();

    fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "请求期间 S1" } });
    release();
    expect(await screen.findByRole("button", { name: "保存任务" })).toHaveAttribute("data-save-state", "dirty");
    expect(screen.getByText("有未保存更改")).toBeVisible();
    expect(screen.queryByText(/任务 v2 · 本机确认/)).not.toBeInTheDocument();
    expect(client.updateTask).toHaveBeenCalledTimes(1);
  });

  it("任务详情状态直接在「未开始 / 进行中」之间切换，保存别的字段不改状态", async () => {
    const client = fakeClient();
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
    const status = await screen.findByRole("radiogroup", { name: "任务状态" });
    expect(within(status).getByRole("radio", { name: "未开始" })).toHaveAttribute("aria-checked", "true");
    expect(screen.queryByRole("button", { name: "开始" })).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "暂停" })).not.toBeInTheDocument();

    fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "只改标题" } });
    fireEvent.click(screen.getByRole("button", { name: "保存任务" }));
    await waitFor(() => expect(client.updateTask).toHaveBeenCalledTimes(1));
    expect(vi.mocked(client.updateTask).mock.calls[0][1]).toMatchObject({ title: "只改标题", status: "todo" });

    fireEvent.click(within(status).getByRole("radio", { name: "进行中" }));
    await waitFor(() => expect(client.updateTask).toHaveBeenCalledTimes(2));
    expect(vi.mocked(client.updateTask).mock.calls[1][1]).toMatchObject({ status: "in_progress" });
    await waitFor(() =>
      expect(within(status).getByRole("radio", { name: "进行中" })).toHaveAttribute("aria-checked", "true"),
    );

    fireEvent.click(within(status).getByRole("radio", { name: "未开始" }));
    await waitFor(() => expect(client.updateTask).toHaveBeenCalledTimes(3));
    expect(vi.mocked(client.updateTask).mock.calls[2][1]).toMatchObject({ status: "todo" });
  });

  it("详情里标题只出现在头部；下一步行动、备注、链接没内容时收成「＋」行，点了才展开", async () => {
    render(<ConnectedHomePage client={fakeClient()} />);
    fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
    const panel = await screen.findByRole("complementary", { name: `${task.title} 详情面板` });
    expect(within(panel).getAllByLabelText("任务标题")).toHaveLength(1);
    expect(within(panel).queryByText("任务信息")).not.toBeInTheDocument();
    expect(await within(panel).findByRole("button", { name: "＋ 备注" })).toBeVisible();
    expect(within(panel).getByRole("button", { name: "＋ 链接" })).toBeVisible();
    expect(within(panel).queryByLabelText("详情备注")).not.toBeInTheDocument();
    if (!task.nextAction) {
      fireEvent.click(within(panel).getByRole("button", { name: "＋ 下一步行动" }));
      expect(within(panel).getByLabelText("下一步行动")).toHaveFocus();
    }
    fireEvent.click(within(panel).getByRole("button", { name: "＋ 备注" }));
    expect(within(panel).getByLabelText("详情备注")).toHaveFocus();
  });

  it("清空已有的备注时输入框不会中途消失", async () => {
    render(<ConnectedHomePage client={fakeClient()} />);
    fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
    const notes = await findNotes();
    fireEvent.change(notes, { target: { value: "写了点东西" } });
    fireEvent.change(notes, { target: { value: "" } });
    expect(screen.getByLabelText("详情备注")).toBe(notes);
    expect(screen.queryByRole("button", { name: "＋ 备注" })).not.toBeInTheDocument();
  });

  it("完成调用专用生命周期动作", async () => {
    const completeClient = fakeClient();
    render(<ConnectedHomePage client={completeClient} />);
    fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
    fireEvent.click(await screen.findByRole("button", { name: "完成" }));
    await waitFor(() =>
      expect(completeClient.completeTask).toHaveBeenCalledWith(expect.any(String), task.id, task.version),
    );
    expect(completeClient.archiveTask).not.toHaveBeenCalled();
  });

  it("关闭详情只持久草稿，不提交成功版本", async () => {
    const client = fakeClient();
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
    const notes = await findNotes();
    fireEvent.change(notes, { target: { value: "关闭前持久的草稿" } });
    fireEvent.click(screen.getByRole("button", { name: "关闭任务详情" }));
    await waitFor(() => expect(client.saveDraft).toHaveBeenCalledTimes(1));
    expect(client.saveDetail).not.toHaveBeenCalled();
  });

  it("显式保存详情经草稿与固定 operation 提交", async () => {
    const client = fakeClient();
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
    fireEvent.change(await findNotes(), { target: { value: "显式保存的详情" } });
    fireEvent.click(screen.getByRole("button", { name: "保存任务" }));
    await waitFor(() => expect(client.saveDetail).toHaveBeenCalledTimes(1));
    expect(client.saveDraft).toHaveBeenCalledTimes(1);
  });

  it("unknown 只暴露原操作重试和对账出口", async () => {
    const client = fakeClient();
    vi.mocked(client.saveDetail).mockResolvedValueOnce({
      ...committed,
      status: "result_unknown",
      detailVersion: null,
      commitSeq: null,
      reconcileAfter: "GetOperationResultV1",
    });
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
    fireEvent.change(await findNotes(), { target: { value: "unknown 草稿" } });
    fireEvent.click(screen.getByRole("button", { name: "保存任务" }));
    expect(await screen.findByRole("button", { name: "重新对账" })).toBeVisible();
    expect(screen.getByRole("button", { name: "使用原操作重试" })).toBeVisible();
    fireEvent.click(screen.getByRole("button", { name: "重新对账" }));
    await waitFor(() => expect(client.reconcileDetail).toHaveBeenCalledTimes(1));
  });

  it("任务字段连续保存每次使用最新权威版本", async () => {
    const client = fakeClient();
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
    fireEvent.change(await screen.findByLabelText("任务标题"), { target: { value: "第一次保存" } });
    fireEvent.click(screen.getByRole("button", { name: "保存任务" }));
    expect(await screen.findByText(/任务 v2 · 本机确认/)).toBeVisible();
    fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "第二次保存" } });
    fireEvent.click(screen.getByRole("button", { name: "保存任务" }));
    expect(await screen.findByText(/任务 v3 · 本机确认/)).toBeVisible();
    expect(vi.mocked(client.updateTask).mock.calls.map((call) => call[2])).toEqual([1, 2]);
    expect(vi.mocked(client.updateTask).mock.calls[0][3]).not.toBe(vi.mocked(client.updateTask).mock.calls[1][3]);
  });

  it("旧 snake_case 或畸形权威快照不会白屏并保留可恢复同步状态", async () => {
    const client = fakeClient();
    vi.mocked(client.getTaskWriteSnapshot).mockResolvedValueOnce({
      task: {
        id: task.id,
        title: "已提交但旧形状",
        status: "todo",
        priority: "normal",
        time_plan: { kind: "unscheduled", date: null },
        next_action: null,
        project_id: null,
        area_id: area.id,
        task_type_id: taskType.id,
      },
      version: 2,
    } as never);
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
    fireEvent.change(await screen.findByLabelText("任务标题"), { target: { value: "待安全同步" } });
    fireEvent.click(screen.getByRole("button", { name: "保存任务" }));

    expect(await screen.findByText("已提交，版本同步待重试：invalid_response")).toBeVisible();
    expect(screen.getByRole("complementary", { name: `${task.title} 详情面板` })).toBeVisible();
    expect(screen.getByLabelText("任务标题")).toHaveValue("待安全同步");
    expect(JSON.parse(localStorage.getItem(`workbench:task-field-recovery:${task.id}`)!).state).toBe("sync_pending");
  });

  it("请求期间继续编辑不被已提交快照覆盖", async () => {
    const client = fakeClient();
    let release!: () => void;
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    vi.mocked(client.updateTask).mockImplementationOnce(
      async (_generation, _input, _version, operationId = crypto.randomUUID()) => {
        await gate;
        return { operationId, commitSeq: 2, replayed: false };
      },
    );
    vi.mocked(client.getTaskWriteSnapshot).mockResolvedValueOnce({
      task: { ...taskInputForTest(task), title: "已提交 S0" },
      version: 2,
    });
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
    fireEvent.change(await screen.findByLabelText("任务标题"), { target: { value: "已提交 S0" } });
    fireEvent.click(screen.getByRole("button", { name: "保存任务" }));
    await waitFor(() => expect(client.updateTask).toHaveBeenCalledTimes(1));
    fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "请求期间 S1" } });
    release();
    expect(await screen.findByText("有未保存更改")).toBeVisible();
    expect(screen.getByLabelText("任务标题")).toHaveValue("请求期间 S1");
  });

  it("未知结果持久原 operation 并且只用原操作重试", async () => {
    const client = fakeClient();
    vi.mocked(client.updateTask).mockRejectedValueOnce({ code: "transport_error", detail: "lost ack" });
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
    fireEvent.change(await screen.findByLabelText("任务标题"), { target: { value: "unknown 字段" } });
    fireEvent.click(screen.getByRole("button", { name: "保存任务" }));
    expect(await screen.findByText(/保存结果待确认/)).toBeVisible();
    expect(screen.getByRole("button", { name: "保存待确认" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "保存待确认" })).toHaveAttribute("data-save-state", "pending");
    const journal = JSON.parse(localStorage.getItem(`workbench:task-field-recovery:${task.id}`)!);
    fireEvent.click(
      screen.getAllByRole("button", { name: "使用原操作重试" }).find((button) => !button.hasAttribute("disabled"))!,
    );
    await waitFor(() => expect(client.updateTask).toHaveBeenCalledTimes(2));
    expect(vi.mocked(client.updateTask).mock.calls[0][3]).toBe(journal.operationId);
    expect(vi.mocked(client.updateTask).mock.calls[1][3]).toBe(journal.operationId);
  });

  it("重启后自动打开带未决 journal 的任务并先对账", async () => {
    const client = fakeClient();
    const frozenFields = { ...taskInputForTest(task), title: "重启前待确认" };
    localStorage.setItem(
      `workbench:task-field-recovery:${task.id}`,
      JSON.stringify({
        storeGeneration: "40000000-0000-4000-8000-000000000001",
        operationId: "60000000-0000-4000-8000-000000000001",
        taskId: task.id,
        baseVersion: 1,
        frozenFields,
        editedFields: frozenFields,
        state: "result_unknown",
      }),
    );

    render(<ConnectedHomePage client={client} />);

    expect(await screen.findByRole("complementary", { name: `${task.title} 详情面板` })).toBeVisible();
    await waitFor(() =>
      expect(client.reconcileTaskFieldOperation).toHaveBeenCalledWith(
        "40000000-0000-4000-8000-000000000001",
        "60000000-0000-4000-8000-000000000001",
        frozenFields,
        1,
      ),
    );
  });

  it("任务类型就地新建并保存后首页立即共用权威名称", async () => {
    const client = fakeClient();
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
    expect(screen.getByRole("option", { name: "未分类型（可稍后选择）" })).toBeVisible();
    expect(screen.queryByRole("button", { name: "新建任务类型" })).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "管理全部任务类型" })).not.toBeInTheDocument();
    const before = (screen.getByLabelText("任务类型") as HTMLSelectElement).value;
    fireEvent.change(screen.getByLabelText("任务类型"), { target: { value: "__create_reference__" } });
    // 「＋ 新建任务类型…」只是入口，下拉框保持原值。
    expect(screen.getByLabelText("任务类型")).toHaveValue(before);
    fireEvent.change(screen.getByLabelText("新建任务类型名称"), { target: { value: "就地类型" } });
    fireEvent.click(screen.getByRole("button", { name: "确认新建" }));
    await waitFor(() => expect(screen.getByLabelText("任务类型")).toHaveDisplayValue("就地类型"));
    expect(client.updateTask).not.toHaveBeenCalled();

    fireEvent.click(screen.getByRole("button", { name: "保存任务" }));
    expect(await screen.findByText(/任务 v2 · 本机确认/)).toBeVisible();
    fireEvent.click(screen.getByRole("button", { name: "关闭任务详情" }));
    const contexts = await screen.findAllByText("就地类型");
    expect(contexts.some((element) => element.className === "task-context")).toBe(true);
    expect(screen.queryByText(/待修复/)).not.toBeInTheDocument();
  });

  it("引用与管理快照只接受单调不旧于当前 readBoundary 的响应", () => {
    const oldManagement: ReferenceManagementSnapshot = {
      storeGeneration: "g",
      projectCollectionVersion: 1,
      areaCollectionVersion: 1,
      taskTypeCollectionVersion: 1,
      projects: [],
      areas: [],
      taskTypes: [],
      readBoundary: 4,
    };
    const newManagement: ReferenceManagementSnapshot = {
      ...oldManagement,
      areas: [{ id: area.id, name: "最新版领域", sortOrder: 0, version: 2, archived: false, taskCount: 1 }],
      readBoundary: 5,
    };
    const currentReferences = referenceDataFromManagement(newManagement);
    const staleReferences = referenceDataFromManagement(oldManagement);

    expect(preferNewerManagementSnapshot(newManagement, oldManagement)).toBe(newManagement);
    expect(preferNewerReferenceData(currentReferences, staleReferences)).toBe(currentReferences);
  });

  it("原归档项目只作为当前任务 grandfather 可保留", async () => {
    const archivedProject = {
      id: "70000000-0000-4000-8000-000000000001",
      name: "原项目",
      sortOrder: null,
      version: 2,
      archived: true,
      taskCount: 1,
    };
    const bound = { ...task, projectId: archivedProject.id };
    const client = fakeClient([bound]);
    vi.mocked(client.getManagementSnapshot).mockResolvedValue({
      storeGeneration: "40000000-0000-4000-8000-000000000001",
      projectCollectionVersion: 2,
      areaCollectionVersion: 1,
      taskTypeCollectionVersion: 1,
      projects: [archivedProject],
      areas: [{ ...area, archived: false, taskCount: 1 }],
      taskTypes: [{ ...taskType, archived: false, taskCount: 1 }],
      readBoundary: 2,
    });
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: `打开 ${bound.title} 详情` }));
    fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "仅改标题" } });
    await waitFor(() => expect(screen.getByRole("button", { name: "保存任务" })).toBeEnabled());
    fireEvent.click(screen.getByRole("button", { name: "保存任务" }));
    await waitFor(() =>
      expect(client.updateTask).toHaveBeenCalledWith(
        expect.any(String),
        expect.objectContaining({ projectId: archivedProject.id }),
        1,
        expect.any(String),
      ),
    );
  });

  it("详情保存中继续输入会把 S1 作为新草稿保留而不重复提交", async () => {
    const client = fakeClient();
    let release!: () => void;
    vi.mocked(client.saveDraft).mockImplementationOnce(
      () =>
        new Promise<void>((resolve) => {
          release = resolve;
        }),
    );
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
    const notes = await findNotes();
    fireEvent.change(notes, { target: { value: "提交快照 S0" } });
    fireEvent.click(screen.getByRole("button", { name: "保存任务" }));
    await waitFor(() => expect(client.saveDraft).toHaveBeenCalledTimes(1));
    fireEvent.change(notes, { target: { value: "保存期间继续输入 S1" } });
    release();
    await waitFor(() => expect(client.saveDetail).toHaveBeenCalledTimes(1));
    await waitFor(() => expect(client.saveDraft).toHaveBeenCalledTimes(2));
    expect(client.saveDetail).toHaveBeenCalledWith(
      expect.any(String),
      task.id,
      0,
      expect.any(String),
      1,
      expect.any(String),
      { notes: "提交快照 S0", links: [] },
    );
    expect(vi.mocked(client.saveDraft).mock.calls[1][5]).toEqual({ notes: "保存期间继续输入 S1", links: [] });
    expect(notes).toHaveValue("保存期间继续输入 S1");
  });

  it("详情 save invoke 未决时禁止关闭并保留原 operation", async () => {
    const client = fakeClient();
    let rejectSave!: () => void;
    vi.mocked(client.saveDetail).mockImplementationOnce(
      () =>
        new Promise((_resolve, reject) => {
          rejectSave = () => reject({ code: "transport_error", detail: "lost ack" });
        }),
    );
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
    fireEvent.change(await findNotes(), { target: { value: "已权威持久的 S0" } });
    fireEvent.click(screen.getByRole("button", { name: "保存任务" }));
    await waitFor(() => expect(client.saveDetail).toHaveBeenCalledTimes(1));
    const operationId = vi.mocked(client.saveDetail).mock.calls[0][5];
    fireEvent.click(screen.getByRole("button", { name: "关闭任务详情" }));
    expect(screen.getByLabelText("详情备注")).toBeVisible();
    rejectSave();
    expect(await screen.findByRole("button", { name: "重新对账" })).toBeVisible();
    fireEvent.click(screen.getByRole("button", { name: "使用原操作重试" }));
    await waitFor(() => expect(client.saveDetail).toHaveBeenCalledTimes(2));
    expect(vi.mocked(client.saveDetail).mock.calls[1][5]).toBe(operationId);
  });

  it("任务字段 S0 成功后仍为 S1 保留可重启恢复 journal", async () => {
    const client = fakeClient();
    let release!: () => void;
    vi.mocked(client.updateTask).mockImplementationOnce(
      (_generation, _input, _version, operationId = crypto.randomUUID()) =>
        new Promise((resolve) => {
          release = () => resolve({ operationId, commitSeq: 2, replayed: false });
        }),
    );
    vi.mocked(client.getTaskWriteSnapshot).mockResolvedValueOnce({
      task: { ...taskInputForTest(task), title: "字段 S0" },
      version: 2,
    });
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
    fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "字段 S0" } });
    fireEvent.click(screen.getByRole("button", { name: "保存任务" }));
    await waitFor(() => expect(client.updateTask).toHaveBeenCalledTimes(1));
    fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "字段 S1" } });
    release();
    await waitFor(() =>
      expect(JSON.parse(localStorage.getItem(`workbench:task-field-recovery:${task.id}`)!)).toMatchObject({
        state: "editing",
        baseVersion: 2,
        editedFields: { title: "字段 S1" },
      }),
    );
    expect(screen.getByText("有未保存更改")).toBeVisible();
  });

  it("取消离开后字段ACK只推进S0且不残留临时save_in_progress", async () => {
    const client = fakeClient();
    const original = vi.mocked(client.updateTask).getMockImplementation()!;
    let release!: () => void;
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    vi.mocked(client.updateTask).mockImplementationOnce(async (...args) => {
      const result = await original(...args);
      await gate;
      return result;
    });
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
    fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "离开保存S0" } });
    fireEvent.click(screen.getByRole("button", { name: "保存任务" }));
    await waitFor(() => expect(client.updateTask).toHaveBeenCalledTimes(1));
    fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "离开保存S1" } });
    fireEvent.click(screen.getByRole("button", { name: "关闭任务详情" }));
    await screen.findByText(/save_in_progress/);
    fireEvent.click(screen.getByRole("button", { name: "取消离开" }));
    release();
    await screen.findByRole("button", { name: "保存任务" });
    expect(screen.getByLabelText("任务标题")).toHaveValue("离开保存S1");
    expect(client.updateTask).toHaveBeenCalledTimes(1);
    expect(screen.queryByText(/save_in_progress/)).not.toBeInTheDocument();
    expect(JSON.parse(localStorage.getItem(`workbench:task-field-recovery:${task.id}`)!)).toMatchObject({
      state: "editing",
      baseVersion: 2,
      editedFields: { title: "离开保存S1" },
    });
  });

  it("离开取消使旧草稿失败回包失效但不取消实际持久请求", async () => {
    const client = fakeClient();
    let rejectDraft!: () => void;
    vi.mocked(client.saveDraft).mockImplementationOnce(
      () =>
        new Promise((_resolve, reject) => {
          rejectDraft = () => reject({ code: "storage_unavailable", detail: "old leave failure" });
        }),
    );
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
    fireEvent.change(await findNotes(), { target: { value: "保留取消输入" } });
    fireEvent.click(screen.getByRole("button", { name: "关闭任务详情" }));
    await waitFor(() => expect(client.saveDraft).toHaveBeenCalledTimes(1));
    const cancel = screen.getByRole("button", { name: "取消离开" });
    expect(cancel).toBeEnabled();
    fireEvent.click(cancel);
    await act(async () => {
      rejectDraft();
    });
    expect(screen.queryByRole("group", { name: "离开前保存草稿" })).not.toBeInTheDocument();
    expect(screen.queryByText(/old leave failure/)).not.toBeInTheDocument();
    expect(screen.getByLabelText("详情备注")).toHaveValue("保留取消输入");
    expect(client.saveDraft).toHaveBeenCalledTimes(1);
  });

  it("在途完成只清暂时离开反馈仍需显式重试离开", async () => {
    const client = fakeClient();
    const original = vi.mocked(client.updateTask).getMockImplementation()!;
    let release!: () => void;
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    vi.mocked(client.updateTask).mockImplementationOnce(async (...args) => {
      const result = await original(...args);
      await gate;
      return result;
    });
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
    fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "离开完成S0" } });
    fireEvent.click(screen.getByRole("button", { name: "保存任务" }));
    await waitFor(() => expect(client.updateTask).toHaveBeenCalledTimes(1));
    fireEvent.click(screen.getByRole("button", { name: "关闭任务详情" }));
    await screen.findByText(/save_in_progress/);
    release();
    await screen.findByText(/已保存 · 任务 v2/);
    await waitFor(() => expect(screen.queryByText(/save_in_progress/)).not.toBeInTheDocument());
    expect(screen.getByLabelText("任务标题")).toHaveValue("离开完成S0");
    expect(screen.getByRole("group", { name: "离开前保存草稿" })).toBeVisible();
    fireEvent.click(screen.getByRole("button", { name: "保存草稿并离开" }));
    await waitFor(() => expect(screen.queryByLabelText("任务标题")).not.toBeInTheDocument());
    expect(client.updateTask).toHaveBeenCalledTimes(1);
  });

  it("ACK后快照未决仍保留离开阻止反馈直到原操作同步完成", async () => {
    const client = fakeClient();
    let releaseSnapshot!: () => void;
    vi.mocked(client.getTaskWriteSnapshot).mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          releaseSnapshot = () => resolve({ task: { ...taskInputForTest(task), title: "慢快照S0" }, version: 2 });
        }),
    );
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
    fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "慢快照S0" } });
    fireEvent.click(screen.getByRole("button", { name: "保存任务" }));
    await waitFor(() => expect(client.getTaskWriteSnapshot).toHaveBeenCalledTimes(1));
    fireEvent.click(screen.getByRole("button", { name: "关闭任务详情" }));
    expect(await screen.findByText(/save_in_progress/)).toBeVisible();
    expect(screen.getByRole("button", { name: "正在保存…" })).toBeDisabled();
    releaseSnapshot();
    await screen.findByText(/已保存 · 任务 v2/);
    await waitFor(() => expect(screen.queryByText(/save_in_progress/)).not.toBeInTheDocument());
    expect(screen.getByRole("group", { name: "离开前保存草稿" })).toBeVisible();
    expect(client.updateTask).toHaveBeenCalledTimes(1);
  });

  it("unknown保持暂时离开阻止与原ID对账而不重发写入", async () => {
    const client = fakeClient();
    let rejectSave!: () => void;
    vi.mocked(client.updateTask).mockImplementationOnce(
      () =>
        new Promise((_resolve, reject) => {
          rejectSave = () => reject({ code: "transport_error", detail: "lost ACK" });
        }),
    );
    vi.mocked(client.getTaskWriteSnapshot).mockResolvedValueOnce({
      task: { ...taskInputForTest(task), title: "未知S0" },
      version: 2,
    });
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
    fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "未知S0" } });
    fireEvent.click(screen.getByRole("button", { name: "保存任务" }));
    await waitFor(() => expect(client.updateTask).toHaveBeenCalledTimes(1));
    const operationId = vi.mocked(client.updateTask).mock.calls[0][3];
    fireEvent.click(screen.getByRole("button", { name: "关闭任务详情" }));
    await screen.findByText(/save_in_progress/);
    rejectSave();
    await screen.findByText("保存结果待确认；请使用原操作对账或重试。");
    expect(screen.getByText(/save_in_progress/)).toBeVisible();
    fireEvent.click(screen.getByRole("button", { name: "重新对账" }));
    await screen.findByText(/对账确认已保存/);
    expect(vi.mocked(client.reconcileTaskFieldOperation).mock.calls[0][1]).toBe(operationId);
    await waitFor(() => expect(screen.queryByText(/save_in_progress/)).not.toBeInTheDocument());
    expect(client.updateTask).toHaveBeenCalledTimes(1);
    expect(screen.getByLabelText("任务标题")).toHaveValue("未知S0");
  });

  it("取消后旧flush失败不得污染重新打开的其他任务", async () => {
    const client = fakeClient();
    let rejectDraft!: () => void;
    vi.mocked(client.saveDraft).mockImplementationOnce(
      () =>
        new Promise((_resolve, reject) => {
          rejectDraft = () => reject({ code: "storage_unavailable", detail: "old context leave" });
        }),
    );
    const view = render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
    fireEvent.change(await findNotes(), { target: { value: "旧任务未提交" } });
    fireEvent.click(screen.getByRole("button", { name: "关闭任务详情" }));
    await waitFor(() => expect(client.saveDraft).toHaveBeenCalledTimes(1));
    fireEvent.click(screen.getByRole("button", { name: "取消离开" }));
    view.unmount();
    const other = { ...task, id: "30000000-0000-4000-8000-000000000002", title: "新任务" };
    render(<ConnectedHomePage client={fakeClient([other])} />);
    fireEvent.click(await screen.findByRole("button", { name: "打开 新任务 详情" }));
    await findNotes();
    await act(async () => {
      rejectDraft();
    });
    expect(screen.getByLabelText("任务标题")).toHaveValue("新任务");
    expect(screen.queryByText(/old context leave/)).not.toBeInTheDocument();
    expect(screen.queryByRole("group", { name: "离开前保存草稿" })).not.toBeInTheDocument();
    expect(client.saveDraft).toHaveBeenCalledTimes(1);
  });

  it("取消离开后一次保存带上失败原稿，且不静默清除真实草稿持久失败", async () => {
    const client = fakeClient();
    vi.mocked(client.saveDraft).mockRejectedValueOnce({
      code: "storage_unavailable",
      detail: "real leave persistence failure",
    });
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
    fireEvent.change(await findNotes(), { target: { value: "真实失败原稿" } });
    fireEvent.click(screen.getByRole("button", { name: "关闭任务详情" }));
    await screen.findByText(/real leave persistence failure/);
    fireEvent.click(screen.getByRole("button", { name: "取消离开" }));
    fireEvent.change(screen.getByLabelText("任务标题"), { target: { value: "字段成功不清草稿失败" } });
    fireEvent.click(screen.getByRole("button", { name: "保存任务" }));
    await waitFor(() => expect(client.saveDetail).toHaveBeenCalledTimes(1));
    expect(vi.mocked(client.saveDetail).mock.calls[0][6]).toMatchObject({ notes: "真实失败原稿" });
    expect(client.updateTask).toHaveBeenCalledTimes(1);
    expect(client.saveDraft).toHaveBeenCalledTimes(2);
    expect(screen.getByText(/real leave persistence failure/)).toBeVisible();
  });

  it("离开时草稿持久失败会阻止关闭并允许原文重试", async () => {
    const client = fakeClient();
    vi.mocked(client.saveDraft).mockRejectedValueOnce({ code: "storage_unavailable", detail: "fixture full" });
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
    const notes = await findNotes();
    fireEvent.change(notes, { target: { value: "不能丢的离开草稿" } });
    fireEvent.click(screen.getByRole("button", { name: "关闭任务详情" }));
    expect(await screen.findByText(/草稿持久失败，已阻止离开/)).toBeVisible();
    expect(notes).toHaveValue("不能丢的离开草稿");
    fireEvent.click(screen.getByRole("button", { name: "保存草稿并离开" }));
    await waitFor(() => expect(screen.queryByLabelText("详情备注")).not.toBeInTheDocument());
    expect(client.saveDraft).toHaveBeenCalledTimes(2);
  });

  it("重启恢复旧基线任务字段时保留本地内容并明确外部版本冲突", async () => {
    const external = { ...task, title: "Agent 外部已更新", version: 2 };
    const edited = { ...taskInputForTest(task), title: "重启前本地未保存" };
    localStorage.setItem(
      `workbench:task-field-recovery:${task.id}`,
      JSON.stringify({
        storeGeneration: generation,
        operationId: "",
        taskId: task.id,
        baseVersion: 1,
        frozenFields: taskInputForTest(task),
        editedFields: edited,
        state: "editing",
      }),
    );
    render(<ConnectedHomePage client={fakeClient([external])} />);
    expect(await screen.findByText("检测到外部版本变化；已保留本地任务字段，请核对后保存")).toBeVisible();
    expect(screen.getByLabelText("任务标题")).toHaveValue("重启前本地未保存");
    // 头部标题就是可编辑的本地内容；外部新标题仍在列表里看得到。
    expect(screen.getAllByText("Agent 外部已更新")).toHaveLength(1);
  });

  it("恢复旧 base 后普通保存零写，只能显式重基线后提交", async () => {
    const external = { ...task, title: "Agent 外部已更新", version: 2 };
    const edited = { ...taskInputForTest(task), title: "重启前本地未保存" };
    localStorage.setItem(
      `workbench:task-field-recovery:${task.id}`,
      JSON.stringify({
        storeGeneration: generation,
        operationId: "",
        taskId: task.id,
        baseVersion: 1,
        frozenFields: taskInputForTest(task),
        editedFields: edited,
        state: "editing",
      }),
    );
    const client = fakeClient([external]);
    render(<ConnectedHomePage client={client} />);
    expect(await screen.findByText(/检测到外部版本变化/)).toBeVisible();
    fireEvent.click(screen.getByRole("button", { name: "保存任务" }));
    expect(client.updateTask).not.toHaveBeenCalled();
    expect(JSON.parse(localStorage.getItem(`workbench:task-field-recovery:${task.id}`)!)).toMatchObject({
      baseVersion: 1,
      editedFields: { title: "重启前本地未保存" },
    });
    fireEvent.click(screen.getByRole("button", { name: "保留本地并基于最新版保存" }));
    await waitFor(() => expect(client.updateTask).toHaveBeenCalledTimes(1));
    expect(vi.mocked(client.updateTask).mock.calls[0][2]).toBe(2);
  });

  it("恢复旧 base 冲突时切换状态也不得绕过重基线写入", async () => {
    const external = { ...task, title: "Agent 外部已更新", version: 2 };
    const edited = { ...taskInputForTest(task), title: "重启前本地未保存" };
    localStorage.setItem(
      `workbench:task-field-recovery:${task.id}`,
      JSON.stringify({
        storeGeneration: generation,
        operationId: "",
        taskId: task.id,
        baseVersion: 1,
        frozenFields: taskInputForTest(task),
        editedFields: edited,
        state: "editing",
      }),
    );
    const client = fakeClient([external]);
    render(<ConnectedHomePage client={client} />);
    expect(await screen.findByText(/检测到外部版本变化/)).toBeVisible();
    fireEvent.click(screen.getByRole("radio", { name: "进行中" }));
    expect(client.updateTask).not.toHaveBeenCalled();
    expect(JSON.parse(localStorage.getItem(`workbench:task-field-recovery:${task.id}`)!)).toMatchObject({
      baseVersion: 1,
      editedFields: { title: "重启前本地未保存" },
    });
  });

  it("详情 committed 回读等待期间的 S2 保持为 durable draft", async () => {
    const client = fakeClient();
    let releaseSave!: () => void;
    let releaseReadback!: () => void;
    vi.mocked(client.saveDetail).mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          releaseSave = () => resolve(committed);
        }),
    );
    vi.mocked(client.getTaskDetail)
      .mockResolvedValueOnce(detail)
      .mockImplementationOnce(
        () =>
          new Promise((resolve) => {
            releaseReadback = () => resolve({ ...detail, version: 1, notes: "提交快照 S0" });
          }),
      );
    render(<ConnectedHomePage client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: `打开 ${task.title} 详情` }));
    const notes = await findNotes();
    fireEvent.change(notes, { target: { value: "提交快照 S0" } });
    fireEvent.click(screen.getByRole("button", { name: "保存任务" }));
    await waitFor(() => expect(client.saveDetail).toHaveBeenCalledTimes(1));
    fireEvent.change(notes, { target: { value: "保存期间输入 S1" } });
    releaseSave();
    await waitFor(() => expect(client.getTaskDetail).toHaveBeenCalledTimes(2));
    fireEvent.change(notes, { target: { value: "回读等待期间输入 S2" } });
    releaseReadback();
    await waitFor(() => expect(notes).toHaveValue("回读等待期间输入 S2"));
    await waitFor(() =>
      expect(vi.mocked(client.saveDraft).mock.calls.some((call) => call[5].notes === "回读等待期间输入 S2")).toBe(true),
    );
  });
});

function taskInputForTest(value: PersistedTask): TaskInput {
  return {
    id: value.id,
    title: value.title,
    status: value.status === "repair" ? "todo" : value.status,
    priority: value.priority === "repair" ? "normal" : value.priority,
    timePlan: value.timePlan,
    nextAction: value.nextAction,
    projectId: value.projectId,
    areaId: value.areaId,
    taskTypeId: value.taskTypeId,
  };
}
