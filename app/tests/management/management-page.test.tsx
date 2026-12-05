import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { Profiler, useLayoutEffect, useRef, useState } from "react";
import "../../src/styles.css";
import { ClassificationManagementPage } from "../../src/features/management/classification-management-page";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ManagementPage } from "../../src/features/management/management-page";
import type {
  ManagementClient,
  ManagementKind,
  ManagementSnapshot,
} from "../../src/features/management/management-client";
import { requestProtectedLeave } from "../../src/features/editing/leave-protection";
import { useManagementNameDraft } from "../../src/features/management/management-recovery";

const project = {
  id: "30000000-0000-4000-8000-000000000001",
  name: "工作台",
  sortOrder: 0,
  version: 2,
  archived: false,
  taskCount: 4,
};
const projectTarget = {
  id: "30000000-0000-4000-8000-000000000002",
  name: "后续",
  sortOrder: 1,
  version: 1,
  archived: false,
  taskCount: 1,
};
const archivedProject = {
  id: "30000000-0000-4000-8000-000000000003",
  name: "旧项目",
  sortOrder: null,
  version: 3,
  archived: true,
  taskCount: 2,
};
const area = {
  id: "10000000-0000-4000-8000-000000000001",
  name: "工作",
  sortOrder: 0,
  version: 1,
  archived: false,
  taskCount: 5,
};
const areaTarget = {
  id: "10000000-0000-4000-8000-000000000002",
  name: "生活",
  sortOrder: 1,
  version: 1,
  archived: false,
  taskCount: 3,
};
const taskType = {
  id: "20000000-0000-4000-8000-000000000001",
  name: "产品开发",
  sortOrder: 0,
  version: 1,
  archived: false,
  taskCount: 2,
};

const snapshot: ManagementSnapshot = {
  storeGeneration: "40000000-0000-4000-8000-000000000001",
  projectCollectionVersion: 5,
  areaCollectionVersion: 2,
  taskTypeCollectionVersion: 6,
  projects: [project, projectTarget, archivedProject],
  areas: [area, areaTarget],
  taskTypes: [taskType],
  readBoundary: 12,
};

function client(): ManagementClient {
  return {
    snapshot: vi.fn(async () => snapshot),
    createProject: vi.fn(async () => undefined),
    renameProject: vi.fn(async () => undefined),
    reorderProjects: vi.fn(async () => undefined),
    archiveProject: vi.fn(async () => undefined),
    restoreProject: vi.fn(async () => undefined),
    retireProject: vi.fn(async () => undefined),
    createCategory: vi.fn(async () => undefined),
    renameCategory: vi.fn(async () => undefined),
    reorderCategories: vi.fn(async () => undefined),
    mergeCategory: vi.fn(async () => undefined),
    retireCategory: vi.fn(async () => undefined),
  };
}

afterEach(() => vi.restoreAllMocks());
beforeEach(() => localStorage.clear());
function openAdvancedManagement() {
  for (const summary of screen.queryAllByText("合并或删除", { selector: "summary" })) {
    const section = summary.closest("details")!;
    if (!section.open) fireEvent.click(summary);
    expect(section.open).toBe(true);
  }
}

function Classification({ api }: { api: ManagementClient }) {
  const [kind, setKind] = useState<ManagementKind>("task_type");
  return <ClassificationManagementPage showProjects kind={kind} onKindChange={setKind} client={api} />;
}

describe("分类管理页内切换", () => {
  it("高级整理折叠不派发且名称输入和普通操作常驻", async () => {
    const api = client();
    render(<ManagementPage kind="project" client={api} />);
    const input = await screen.findByLabelText("重命名 工作台");
    fireEvent.change(input, { target: { value: "保留名称输入" } });
    const row = input.closest("article")!;
    const advanced = row.querySelector("details")!;
    expect(advanced).not.toBeNull();
    expect(advanced.open).toBe(false);
    const summary = advanced.querySelector("summary")!;
    expect(advanced).toHaveClass("management-advanced");
    expect(getComputedStyle(advanced).gridColumn).toBe("1 / -1");
    expect(parseFloat(getComputedStyle(advanced).minWidth)).toBe(0);
    expect(summary).toHaveTextContent("合并或删除");
    expect(parseFloat(getComputedStyle(summary).minHeight)).toBeGreaterThanOrEqual(44);
    expect(parseFloat(getComputedStyle(summary).minWidth)).toBeGreaterThanOrEqual(44);
    fireEvent.click(summary);
    expect(advanced.open).toBe(true);
    fireEvent.click(summary);
    expect(advanced.open).toBe(false);
    expect(input).toHaveValue("保留名称输入");
    expect(row.querySelector(".management-actions")?.closest("details")).toBeNull();
    expect(api.retireProject).not.toHaveBeenCalled();
    expect(api.renameProject).not.toHaveBeenCalled();
  });
  it("隐藏项目的坏名称恢复出口仍可见且不绕过原保护", async () => {
    const key = `workbench:management-name:${snapshot.storeGeneration}:project:new`;
    localStorage.setItem(key, "{broken retained");
    const api = client();
    render(<Classification api={api} />);
    await screen.findByRole("heading", { name: "任务类型管理" });
    const recovery = await screen.findByRole("button", { name: "保留项目异常名称记录并恢复" });
    expect(recovery).toBeVisible();
    expect(localStorage.getItem(key)).toBe("{broken retained");
    fireEvent.click(recovery);
    fireEvent.click(screen.getByRole("tab", { name: "项目" }));
    expect(screen.getByRole("tab", { name: "项目" })).toHaveAttribute("aria-selected", "true");
    expect(api.createProject).not.toHaveBeenCalled();
    expect(
      Object.keys(localStorage).some(
        (entry) => entry.startsWith(`${key}:invalid:`) && localStorage.getItem(entry) === "{broken retained",
      ),
    ).toBe(true);
  });
  it("想法项目导航按真实ID定位已归档行，不恢复或改名", async () => {
    const api = client();
    const consumed = vi.fn();
    render(
      <ClassificationManagementPage
        showProjects
        kind="project"
        onKindChange={vi.fn()}
        client={api}
        openTarget={{
          requestId: "navigate-1",
          storeGeneration: snapshot.storeGeneration,
          hint: { route: "projects.management", targetId: archivedProject.id },
        }}
        onTargetConsumed={consumed}
      />,
    );
    const notice = await screen.findByRole("status");
    expect(notice).toHaveTextContent("已定位项目：旧项目 · 已归档");
    const row = document.querySelector(`[data-reference-id="${archivedProject.id}"]`);
    expect(row).toHaveAttribute("aria-current", "true");
    expect(row).toHaveFocus();
    expect(consumed).toHaveBeenCalledExactlyOnceWith("navigate-1");
    expect(api.restoreProject).not.toHaveBeenCalled();
    expect(api.renameProject).not.toHaveBeenCalled();
  });
  it("实际匹配局部页签样式，选中态随切换移动且命中尺寸至少44", async () => {
    render(<Classification api={client()} />);
    await screen.findByRole("heading", { name: "任务类型管理" });
    const selected = screen.getByRole("tab", { name: "任务类型" });
    const projectTab = screen.getByRole("tab", { name: "项目" });
    expect(selected.closest(".classification-tabs")).not.toBeNull();
    for (const tab of screen.getAllByRole("tab")) {
      expect(parseFloat(getComputedStyle(tab).minHeight)).toBeGreaterThanOrEqual(44);
      expect(parseFloat(getComputedStyle(tab).minWidth)).toBeGreaterThanOrEqual(44);
    }
    const active = getComputedStyle(selected);
    const inactive = getComputedStyle(projectTab);
    expect(active.backgroundColor).not.toBe(inactive.backgroundColor);
    expect(active.color).not.toBe(inactive.color);
    expect(active.borderTopColor).not.toBe(inactive.borderTopColor);
    fireEvent.click(projectTab);
    expect(projectTab).toHaveAttribute("aria-selected", "true");
    expect(selected).toHaveAttribute("aria-selected", "false");
    expect(getComputedStyle(projectTab).backgroundColor).toBe(active.backgroundColor);
    expect(getComputedStyle(selected).backgroundColor).toBe(inactive.backgroundColor);
    const rules = Array.from(document.styleSheets).flatMap((sheet) => Array.from(sheet.cssRules));
    expect(rules.some((rule) => rule.cssText.includes(".classification-tabs button:focus-visible"))).toBe(true);
    expect(rules.some((rule) => rule.cssText.includes(".classification-tabs button:disabled"))).toBe(true);
  });
  it("三类独立保留新建和重命名输入，不把旧名称提交到新类别", async () => {
    const api = client();
    render(<Classification api={api} />);
    await screen.findByRole("heading", { name: "任务类型管理" });
    fireEvent.change(screen.getByPlaceholderText("输入任务类型名称"), { target: { value: "类型草稿" } });
    fireEvent.change(screen.getByRole("textbox", { name: "重命名 产品开发" }), { target: { value: "类型重命名" } });
    fireEvent.click(screen.getByRole("tab", { name: "项目" }));
    expect(screen.getByPlaceholderText("输入项目名称")).toHaveValue("");
    fireEvent.change(screen.getByPlaceholderText("输入项目名称"), { target: { value: "项目草稿" } });
    expect(screen.queryByRole("tab", { name: "领域" })).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("tab", { name: "任务类型" }));
    expect(screen.getByPlaceholderText("输入任务类型名称")).toHaveValue("类型草稿");
    expect(screen.getByRole("textbox", { name: "重命名 产品开发" })).toHaveValue("类型重命名");
    fireEvent.click(screen.getByRole("button", { name: "新建" }));
    await waitFor(() =>
      expect(api.createCategory).toHaveBeenCalledWith(
        snapshot,
        "task_type",
        expect.any(String),
        "类型草稿",
        1,
        expect.stringMatching(/^[0-9a-f-]{36}$/),
      ),
    );
    expect(api.createProject).not.toHaveBeenCalled();
    await waitFor(() => expect(screen.getByRole("tab", { name: "项目" })).toBeEnabled());
    fireEvent.click(screen.getByRole("tab", { name: "项目" }));
    expect(screen.getByPlaceholderText("输入项目名称")).toHaveValue("项目草稿");
  });

  it("保存及迁移确认不允许换类别，取消确认不执行迁移", async () => {
    const api = client();
    let finish!: () => void;
    vi.mocked(api.createCategory).mockImplementation(
      () =>
        new Promise<void>((resolve) => {
          finish = resolve;
        }),
    );
    render(<Classification api={api} />);
    await screen.findByRole("heading", { name: "任务类型管理" });
    fireEvent.change(screen.getByPlaceholderText("输入任务类型名称"), { target: { value: "新类型" } });
    fireEvent.click(screen.getByRole("button", { name: "新建" }));
    expect(screen.getByRole("tab", { name: "项目" })).toBeDisabled();
    fireEvent.click(screen.getByRole("tab", { name: "项目" }));
    expect(screen.getByRole("heading", { name: "任务类型管理" })).toBeVisible();
    finish();
    await waitFor(() => expect(screen.getByRole("tab", { name: "项目" })).toBeEnabled());
    openAdvancedManagement();
    fireEvent.click(screen.getAllByRole("button", { name: /迁移到未分类型并退出/ })[0]);
    expect(screen.getByRole("tab", { name: "项目" })).toBeDisabled();
    fireEvent.click(screen.getByRole("button", { name: "取消" }));
    await waitFor(() => expect(screen.getByRole("tab", { name: "项目" })).toBeEnabled());
    expect(api.retireCategory).not.toHaveBeenCalled();
    expect(api.createCategory).toHaveBeenCalledTimes(1);
  });
});

describe("项目/领域/任务类型真实管理页", () => {
  it("新key首次可编辑commit立即输入不写旧generation，kind各自隔离", () => {
    function ImmediateInput({ generation, kind }: { generation: string; kind: ManagementKind }) {
      const draft = useManagementNameDraft(generation, kind, "new", "", null);
      const input = useRef<HTMLInputElement>(null);
      useLayoutEffect(() => {
        if (generation) fireEvent.change(input.current!, { target: { value: `first-${kind}` } });
      }, [generation, kind]);
      return (
        <input
          ref={input}
          aria-label="first editable input"
          value={draft.name}
          onChange={(event) => draft.edit(event.target.value)}
        />
      );
    }
    const view = render(<ImmediateInput generation="" kind="project" />);
    view.rerender(<ImmediateInput generation={snapshot.storeGeneration} kind="project" />);
    const projectKey = `workbench:management-name:${snapshot.storeGeneration}:project:new`;
    expect(JSON.parse(localStorage.getItem(projectKey)!)).toEqual(
      expect.objectContaining({
        generation: snapshot.storeGeneration,
        kind: "project",
        name: "first-project",
        revision: 1,
      }),
    );
    view.rerender(<ImmediateInput generation={snapshot.storeGeneration} kind="area" />);
    expect(JSON.parse(localStorage.getItem(`workbench:management-name:${snapshot.storeGeneration}:area:new`)!)).toEqual(
      expect.objectContaining({ generation: snapshot.storeGeneration, kind: "area", name: "first-area", revision: 1 }),
    );
    expect(JSON.parse(localStorage.getItem(projectKey)!).name).toBe("first-project");
  });
  it("重命名ACK刷新不清未耐久S1，存储恢复后仍能安全离开", async () => {
    const api = client();
    let release!: () => void;
    vi.mocked(api.renameProject).mockImplementation(
      () =>
        new Promise<void>((resolve) => {
          release = resolve;
        }),
    );
    vi.mocked(api.snapshot)
      .mockResolvedValueOnce(snapshot)
      .mockResolvedValue({
        ...snapshot,
        projects: [{ ...project, name: "S0", version: 3 }, projectTarget, archivedProject],
        readBoundary: 13,
      });
    render(<ManagementPage kind="project" client={api} />);
    await screen.findByRole("heading", { name: "项目管理" });
    fireEvent.change(screen.getByRole("textbox", { name: "重命名 工作台" }), { target: { value: "S0" } });
    fireEvent.keyDown(screen.getByRole("textbox", { name: "重命名 工作台" }), { key: "Enter" });
    const original = Storage.prototype.setItem;
    const storage = vi.spyOn(Storage.prototype, "setItem").mockImplementation(function (this: Storage, key, value) {
      if (key.includes("management-name")) throw new DOMException("full", "QuotaExceededError");
      return original.call(this, key, value);
    });
    fireEvent.change(screen.getByRole("textbox", { name: "重命名 工作台" }), { target: { value: "S1" } });
    await act(async () => release());
    expect(await screen.findByRole("textbox", { name: "重命名 S0" })).toHaveValue("S1");
    expect(screen.getByRole("alert")).toHaveTextContent("未安全保留");
    const leave = vi.fn();
    act(() => requestProtectedLeave(leave, "navigate"));
    expect(leave).not.toHaveBeenCalled();
    storage.mockRestore();
    act(() => requestProtectedLeave(leave, "navigate"));
    await waitFor(() => expect(leave).toHaveBeenCalledTimes(1));
    expect(api.renameProject).toHaveBeenCalledTimes(1);
  });
  it("unknown只重放同一固定创建参数，双击不派发第二操作", async () => {
    const api = client();
    vi.mocked(api.createProject).mockRejectedValueOnce({ code: "result_unknown", detail: "lost ack" });
    render(<ManagementPage kind="project" client={api} />);
    await screen.findByRole("heading", { name: "项目管理" });
    fireEvent.change(screen.getByPlaceholderText("输入项目名称"), { target: { value: "S0" } });
    const create = screen.getByRole("button", { name: "新建" });
    fireEvent.click(create);
    fireEvent.click(create);
    const retry = await screen.findByRole("button", { name: "核对并重试原分类请求" });
    const first = vi.mocked(api.createProject).mock.calls[0];
    expect(api.createProject).toHaveBeenCalledTimes(1);
    fireEvent.change(screen.getByPlaceholderText("输入项目名称"), { target: { value: "S1" } });
    fireEvent.click(retry);
    await waitFor(() => expect(api.createProject).toHaveBeenCalledTimes(2));
    expect(vi.mocked(api.createProject).mock.calls[1]).toEqual(first);
    await waitFor(() => expect(screen.getByRole("button", { name: "新建" })).toBeEnabled());
    expect(screen.getByPlaceholderText("输入项目名称")).toHaveValue("S1");
  });
  it("ACK后刷新失败只同步，不把已创建操作重新派发", async () => {
    const api = client();
    vi.mocked(api.snapshot)
      .mockResolvedValueOnce(snapshot)
      .mockRejectedValueOnce(new Error("offline"))
      .mockResolvedValue(snapshot);
    render(<ManagementPage kind="project" client={api} />);
    await screen.findByRole("heading", { name: "项目管理" });
    fireEvent.change(screen.getByPlaceholderText("输入项目名称"), { target: { value: "已写入" } });
    fireEvent.click(screen.getByRole("button", { name: "新建" }));
    fireEvent.click(await screen.findByRole("button", { name: "重新同步已提交分类" }));
    await waitFor(() => expect(screen.queryByRole("button", { name: "重新同步已提交分类" })).not.toBeInTheDocument());
    expect(api.createProject).toHaveBeenCalledTimes(1);
  });
  it("坏原操作绑定原文保留且零派发", async () => {
    const api = client();
    const key = `workbench:management-operation:${snapshot.storeGeneration}:project`;
    const raw = JSON.stringify({
      version: 1,
      operationId: "not-uuid",
      state: "pending",
      label: "bad",
      mutation: { action: "create", kind: "project", snapshot, id: project.id, name: "bad", position: 0 },
    });
    localStorage.setItem(key, raw);
    render(<ManagementPage kind="project" client={api} />);
    await screen.findByRole("alert");
    fireEvent.change(screen.getByPlaceholderText("输入项目名称"), { target: { value: "保留" } });
    fireEvent.click(screen.getByRole("button", { name: "新建" }));
    expect(api.createProject).not.toHaveBeenCalled();
    expect(localStorage.getItem(key)).toBe(raw);
  });
  it("旧管理实例ACK不覆盖新实例名称及原操作记录", async () => {
    const api = client();
    let release!: () => void;
    vi.mocked(api.createProject).mockImplementation(
      () =>
        new Promise<void>((resolve) => {
          release = resolve;
        }),
    );
    const view = render(<ManagementPage kind="project" client={api} />);
    await screen.findByRole("heading", { name: "项目管理" });
    fireEvent.change(screen.getByPlaceholderText("输入项目名称"), { target: { value: "旧S0" } });
    fireEvent.click(screen.getByRole("button", { name: "新建" }));
    view.unmount();
    const firstEditable: { retry: boolean; createDisabled: boolean }[] = [];
    render(
      <Profiler
        id="pending-first-commit"
        onRender={() => {
          if (document.querySelector('input[placeholder="输入项目名称"]')) {
            const buttons = Array.from(document.querySelectorAll("button"));
            firstEditable.push({
              retry: buttons.some((button) => button.textContent === "核对并重试原分类请求"),
              createDisabled: buttons.find((button) => button.textContent === "新建")?.disabled === true,
            });
          }
        }}
      >
        <ManagementPage kind="project" client={api} />
      </Profiler>,
    );
    await screen.findByRole("heading", { name: "项目管理" });
    expect(firstEditable[0]).toEqual({ retry: true, createDisabled: true });
    fireEvent.change(screen.getByPlaceholderText("输入项目名称"), { target: { value: "新实例S1" } });
    const key = `workbench:management-name:${snapshot.storeGeneration}:project:new`;
    const pendingKey = `workbench:management-operation:${snapshot.storeGeneration}:project`;
    const raw = localStorage.getItem(key),
      pending = localStorage.getItem(pendingKey);
    await act(async () => release());
    expect(screen.getByPlaceholderText("输入项目名称")).toHaveValue("新实例S1");
    expect(localStorage.getItem(key)).toBe(raw);
    expect(localStorage.getItem(pendingKey)).toBe(pending);
    expect(api.createProject).toHaveBeenCalledTimes(1);
  });
  it("新建和重命名名称按generation/kind/object耐久恢复，未提交不写权威", async () => {
    const api = client();
    const view = render(<ManagementPage kind="project" client={api} />);
    await screen.findByRole("heading", { name: "项目管理" });
    fireEvent.change(screen.getByPlaceholderText("输入项目名称"), { target: { value: "未提交项目" } });
    fireEvent.change(screen.getByRole("textbox", { name: "重命名 工作台" }), { target: { value: "未提交重命名" } });
    expect(
      JSON.parse(localStorage.getItem(`workbench:management-name:${snapshot.storeGeneration}:project:new`)!),
    ).toEqual(expect.objectContaining({ name: "未提交项目" }));
    view.unmount();
    const second = render(<ManagementPage kind="project" client={api} />);
    await screen.findByRole("heading", { name: "项目管理" });
    await waitFor(() => expect(screen.getByPlaceholderText("输入项目名称")).toHaveValue("未提交项目"));
    await waitFor(() => expect(screen.getByRole("textbox", { name: "重命名 工作台" })).toHaveValue("未提交重命名"));
    second.unmount();
    render(<ManagementPage kind="area" client={api} />);
    await screen.findByRole("heading", { name: "领域管理" });
    expect(screen.getByPlaceholderText("输入领域名称")).toHaveValue("");
    expect(api.createProject).not.toHaveBeenCalled();
    expect(api.renameProject).not.toHaveBeenCalled();
  });
  it("改名后点开别处就保存，按 Esc 还原；没有单独的保存名称按钮", async () => {
    const api = client();
    render(<ManagementPage kind="project" client={api} />);
    await screen.findByRole("heading", { name: "项目管理" });
    expect(screen.queryByRole("button", { name: "保存名称" })).not.toBeInTheDocument();
    const input = screen.getByRole("textbox", { name: "重命名 工作台" });
    // Enter while the input method is still composing (keyCode 229) only picks a candidate.
    fireEvent.change(input, { target: { value: "gongzuo" } });
    fireEvent.keyDown(input, { key: "Enter", keyCode: 229 });
    expect(api.renameProject).not.toHaveBeenCalled();
    fireEvent.change(input, { target: { value: "撤回的名字" } });
    fireEvent.keyDown(input, { key: "Escape" });
    expect(input).toHaveValue("工作台");
    fireEvent.change(input, { target: { value: "新名字" } });
    fireEvent.blur(input);
    await waitFor(() => expect(api.renameProject).toHaveBeenCalledTimes(1));
    expect(vi.mocked(api.renameProject).mock.calls[0][2]).toBe("新名字");
  });

  it("项目页显示全状态影响数并调用新建、排序、归档、恢复和显式目标退出", async () => {
    const api = client();
    render(<ManagementPage kind="project" client={api} />);
    expect(await screen.findByRole("heading", { name: "项目管理" })).toBeVisible();
    expect(screen.getByText("4 条任务")).toBeVisible();
    expect(screen.getByText("2 条任务 · 已归档")).toBeVisible();

    fireEvent.change(screen.getByPlaceholderText("输入项目名称"), { target: { value: "新项目" } });
    fireEvent.click(screen.getByRole("button", { name: "新建" }));
    await waitFor(() =>
      expect(api.createProject).toHaveBeenCalledWith(
        snapshot,
        expect.any(String),
        "新项目",
        2,
        expect.stringMatching(/^[0-9a-f-]{36}$/),
      ),
    );
    await waitFor(() => expect(screen.getByRole("button", { name: "下移 工作台" })).toBeEnabled());

    fireEvent.click(screen.getByRole("button", { name: "下移 工作台" }));
    await waitFor(() => expect(api.reorderProjects).toHaveBeenCalledWith(snapshot, [projectTarget.id, project.id]));
    await waitFor(() => expect(screen.getAllByRole("button", { name: "归档" })[0]).toBeEnabled());
    fireEvent.click(screen.getAllByRole("button", { name: "归档" })[0]);
    await waitFor(() => expect(api.archiveProject).toHaveBeenCalledWith(snapshot, project));
    await waitFor(() => expect(screen.getByRole("button", { name: "恢复" })).toBeEnabled());
    fireEvent.click(screen.getByRole("button", { name: "恢复" }));
    await waitFor(() => expect(api.restoreProject).toHaveBeenCalledWith(snapshot, archivedProject));

    openAdvancedManagement();
    fireEvent.change(screen.getByRole("combobox", { name: "工作台 迁移目标" }), {
      target: { value: projectTarget.id },
    });
    openAdvancedManagement();
    await waitFor(() => expect(screen.getAllByRole("button", { name: "迁移并退出" })[0]).toBeEnabled());
    openAdvancedManagement();
    fireEvent.click(screen.getAllByRole("button", { name: "迁移并退出" })[0]);
    expect(api.retireProject).not.toHaveBeenCalled();
    expect(screen.getByRole("group", { name: "确认管理迁移" })).toHaveTextContent("目标：后续");
    expect(screen.getByRole("group", { name: "确认管理迁移" })).toHaveTextContent(
      "4 条任务（包含待办、进行中、已完成、已归档）",
    );
    const confirm = screen.getByRole("button", { name: "确认迁移并退出" });
    fireEvent.click(confirm);
    fireEvent.click(confirm);
    await waitFor(() => expect(api.retireProject).toHaveBeenCalledWith(snapshot, project, projectTarget));
    expect(api.retireProject).toHaveBeenCalledTimes(1);
  });

  it("领域合并与迁移到未分类都要求显式确认，取消不派发命令", async () => {
    const api = client();
    render(<ManagementPage kind="area" client={api} />);
    expect(await screen.findByRole("heading", { name: "领域管理" })).toBeVisible();
    openAdvancedManagement();
    fireEvent.change(screen.getByRole("combobox", { name: "工作 迁移目标" }), { target: { value: areaTarget.id } });
    openAdvancedManagement();
    fireEvent.click(screen.getAllByRole("button", { name: "显式合并" })[0]);
    expect(api.mergeCategory).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "取消" }));

    openAdvancedManagement();
    fireEvent.click(screen.getAllByRole("button", { name: "显式合并" })[0]);
    const confirmMerge = screen.getByRole("button", { name: "确认合并" });
    fireEvent.click(confirmMerge);
    fireEvent.click(confirmMerge);
    await waitFor(() => expect(api.mergeCategory).toHaveBeenCalledWith(snapshot, "area", area, areaTarget));
    expect(api.mergeCategory).toHaveBeenCalledTimes(1);
    openAdvancedManagement();
    fireEvent.click(screen.getAllByRole("button", { name: "迁移到未分领域并退出" })[0]);
    fireEvent.click(screen.getByRole("button", { name: "确认迁移并退出" }));
    await waitFor(() => expect(api.retireCategory).toHaveBeenCalledWith(snapshot, "area", area));
  });

  it("命令冲突显示零部分变化出口", async () => {
    const api = client();
    vi.mocked(api.renameCategory)
      .mockRejectedValueOnce({ code: "collection_conflict", detail: "areas collection version is 3" })
      .mockResolvedValue(undefined);
    render(<ManagementPage kind="area" client={api} />);
    await screen.findByRole("heading", { name: "领域管理" });
    fireEvent.change(screen.getByRole("textbox", { name: "重命名 工作" }), { target: { value: "工作事务" } });
    fireEvent.keyDown(screen.getByRole("textbox", { name: "重命名 工作" }), { key: "Enter" });
    expect(await screen.findByRole("alert")).toHaveTextContent("collection_conflict");
    expect(screen.getByRole("alert")).toHaveTextContent("名称与原请求已保留");
    expect(screen.getByRole("textbox", { name: "重命名 工作" })).toHaveValue("工作事务");
    const first = vi.mocked(api.renameCategory).mock.calls[0];
    fireEvent.click(screen.getByRole("button", { name: "纠正明确失败的分类请求" }));
    await screen.findByText(/已核最新版本/);
    fireEvent.change(screen.getByRole("textbox", { name: "重命名 工作" }), { target: { value: "已纠正" } });
    fireEvent.keyDown(screen.getByRole("textbox", { name: "重命名 工作" }), { key: "Enter" });
    await waitFor(() => expect(api.renameCategory).toHaveBeenCalledTimes(2));
    const second = vi.mocked(api.renameCategory).mock.calls[1];
    expect(second[2].id).toBe(first[2].id);
    expect(second[3]).toBe("已纠正");
    expect(second[4]).not.toBe(first[4]);
  });
});
