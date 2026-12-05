import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";

const tauriEvents = vi.hoisted(() => ({
  invoke: vi.fn(),
  handlers: new Map<string, (event: { payload: unknown }) => void>(),
}));

vi.mock("@tauri-apps/api/core", () => ({ isTauri: () => true, invoke: tauriEvents.invoke }));
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async (event: string, handler: (event: { payload: unknown }) => void) => {
    tauriEvents.handlers.set(event, handler);
    return () => {
      tauriEvents.handlers.delete(event);
    };
  }),
}));
vi.mock("@tauri-apps/api/window", () => ({
  getCurrentWindow: () => ({
    label: "main",
    onCloseRequested: async () => () => {},
    requestUserAttention: async () => undefined,
  }),
  UserAttentionType: { Critical: 1, Informational: 2 },
}));

vi.mock("../../src/features/home/connected-home-page", () => ({ ConnectedHomePage: () => <main>任务页内容</main> }));
vi.mock("../../src/features/knowledge/knowledge-page", () => ({ KnowledgePage: () => <main>知识库页内容</main> }));
vi.mock("../../src/features/settings/settings-page", () => ({
  SettingsPage: ({ onOpenTaskTypes }: { onOpenTaskTypes: () => void }) => (
    <main>
      设置页内容<button onClick={onOpenTaskTypes}>管理任务类型</button>
    </main>
  ),
}));
vi.mock("../../src/features/management/management-page", () => ({
  ManagementPage: ({ kind }: { kind: string }) => <main>管理页内容 {kind}</main>,
}));
vi.mock("../../src/features/capture/ideas-page", () => ({ IdeasPage: () => <main>想法收件箱内容</main> }));
vi.mock("../../src/features/capture/capture-window-page", () => ({ CaptureWindowPage: () => <main>快速捕获窗</main> }));

import { App } from "../../src/app";

describe("可扩展应用壳", () => {
  const mockRuntimeInvoke = (bootstrap: { error: string | null; revision: number }, agentSnapshot: unknown = true) => {
    tauriEvents.invoke.mockImplementation(async (command: string) => {
      if (command === "register_gui_exit_draft_flush_listener") return 11;
      if (command === "begin_gui_exit_draft_flush_request") return { listenerToken: 11, requestRevision: 1 };
      if (command === "gui_business_bootstrap_status") return bootstrap;
      if (command === "agent_control_snapshot") return agentSnapshot;
      return true;
    });
  };

  beforeEach(() => {
    tauriEvents.handlers.clear();
    tauriEvents.invoke.mockReset();
    mockRuntimeInvoke({ error: null, revision: 0 });
  });

  it("侧栏只有 5 个入口：上面三个功能，下面回收站和设置；没有分组小标题和身份卡", () => {
    const { container } = render(<App />);
    const nav = screen.getByRole("navigation", { name: "工作台主导航" });
    const labels = [...nav.querySelectorAll("button")].map((button) => button.getAttribute("title"));
    expect(labels).toEqual(["待办", "想法收件箱", "知识库", "回收站", "设置"]);
    expect(nav.querySelectorAll(".navigation-group p")).toHaveLength(0);
    expect(container.querySelector(".brand-mark")).toBeNull();
    expect(container.querySelector(".brand-name")).toHaveTextContent("我的工作台");
    for (const old of ["全部任务", "分类管理", "快速记录", "备份与恢复", "数据与导出", "Agent 管理"])
      expect(screen.queryByRole("button", { name: old })).not.toBeInTheDocument();
  });

  it("切换页面同步当前态；任务类型管理从设置进入，期间侧栏仍高亮设置", () => {
    render(<App />);
    const tasks = screen.getByRole("button", { name: "待办" });
    const ideas = screen.getByRole("button", { name: "想法收件箱" });
    const knowledge = screen.getByRole("button", { name: "知识库" });
    const settings = screen.getByRole("button", { name: "设置" });
    expect(tasks).toHaveAttribute("aria-current", "page");
    fireEvent.click(ideas);
    expect(screen.getByText("想法收件箱内容")).toBeVisible();
    expect(ideas).toHaveAttribute("aria-current", "page");
    fireEvent.click(knowledge);
    expect(screen.getByText("知识库页内容")).toBeVisible();
    fireEvent.click(settings);
    expect(screen.getByText("设置页内容")).toBeVisible();
    expect(settings).toHaveAttribute("aria-current", "page");
    fireEvent.click(screen.getByRole("button", { name: "管理任务类型" }));
    expect(screen.getByText("管理页内容 task_type")).toBeVisible();
    expect(screen.queryByRole("tab", { name: "项目" })).not.toBeInTheDocument();
    expect(settings).toHaveAttribute("aria-current", "page");
    fireEvent.click(settings);
    expect(screen.getByText("设置页内容")).toBeVisible();
  });

  it("有 AI 助手在等允许连接时，设置旁亮红点并弹出提示；点允许后消失", async () => {
    let pending = [
      {
        requestId: "11111111-1111-4111-8111-111111111111",
        clientId: "claude-code",
        clientName: "claude-code",
        displayName: "Claude Code",
        clientVersion: "2.1.0",
        kind: "first",
        requestedAtMs: Date.now(),
        pid: 42,
        launcher: "/Users/x/.local/bin/claude",
      },
    ];
    tauriEvents.invoke.mockImplementation(async (command: string, args?: { args?: unknown }) => {
      if (command === "register_gui_exit_draft_flush_listener") return 11;
      if (command === "begin_gui_exit_draft_flush_request") return { listenerToken: 11, requestRevision: 1 };
      if (command === "gui_business_bootstrap_status") return { error: null, revision: 0 };
      if (command === "list_agent_pairing_requests") return pending;
      if (command === "approve_agent_pairing") {
        expect(args?.args).toEqual({ requestId: "11111111-1111-4111-8111-111111111111", access: "readWrite" });
        pending = [];
        return null;
      }
      return true;
    });
    render(<App />);
    expect(await screen.findByRole("button", { name: "设置（有 AI 助手在等你允许连接）" })).toBeVisible();
    const prompt = screen.getByRole("alertdialog", { name: "Claude Code 想连接工作台" });
    expect(prompt).toHaveTextContent("由 claude 启动");
    fireEvent.click(screen.getByRole("button", { name: "允许读取和修改" }));
    await waitFor(() => expect(screen.queryByRole("alertdialog")).not.toBeInTheDocument());
    expect(screen.getByRole("button", { name: "设置" })).toBeVisible();
  });

  it("没有等待中的请求时不亮红点、不弹提示", async () => {
    tauriEvents.invoke.mockImplementation(async (command: string) => {
      if (command === "gui_business_bootstrap_status") return { error: null, revision: 0 };
      if (command === "list_agent_pairing_requests") return [];
      return true;
    });
    render(<App />);
    await waitFor(() => expect(tauriEvents.invoke).toHaveBeenCalledWith("list_agent_pairing_requests"));
    await act(async () => {
      await Promise.resolve();
    });
    expect(screen.getByRole("button", { name: "设置" })).toBeVisible();
    expect(screen.queryByRole("alertdialog")).not.toBeInTheDocument();
  });

  it("折叠控制真实改变壳状态且入口保留可访问名称", () => {
    const { container } = render(<App />);
    const shell = container.querySelector(".app-shell");
    const collapse = screen.getByRole("button", { name: "折叠侧栏" });

    expect(shell).toHaveAttribute("data-sidebar-collapsed", "false");
    expect(collapse).toHaveAttribute("aria-expanded", "true");
    fireEvent.click(collapse);
    expect(shell).toHaveAttribute("data-sidebar-collapsed", "true");
    expect(screen.getByRole("button", { name: "展开侧栏" })).toHaveAttribute("aria-expanded", "false");
    for (const name of ["待办", "想法收件箱", "知识库", "回收站", "设置"])
      expect(screen.getByRole("button", { name })).toHaveAttribute("title", name);
  });

  it("安全关闭失败时保留窗口并显示稳定可见错误出口", async () => {
    render(<App />);
    await act(async () => {
      await Promise.resolve();
    });
    act(() => {
      tauriEvents.handlers.get("business-runtime-shutdown-failed")?.({ payload: "工作台未能安全关闭：业务写入已停止" });
    });
    expect(screen.getByRole("alert")).toHaveTextContent("工作台未能安全关闭");
    fireEvent.click(screen.getByRole("button", { name: "知道了" }));
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });

  it("bootstrap 错误可被晚订阅者读回", async () => {
    mockRuntimeInvoke({ error: "shortcut_runtime_unavailable", revision: 3 });
    render(<App />);

    expect(await screen.findByRole("alert")).toHaveTextContent("shortcut_runtime_unavailable");
    expect(tauriEvents.invoke).toHaveBeenCalledWith("gui_business_bootstrap_status");
  });

  it("bootstrap 失败事件稳定显示且成功重试清除，旧事件不能覆盖", async () => {
    render(<App />);
    await waitFor(() => expect(tauriEvents.handlers.has("business-runtime-bootstrap-feedback")).toBe(true));
    const publish = (error: string | null, revision: number) =>
      act(() => {
        tauriEvents.handlers.get("business-runtime-bootstrap-feedback")?.({ payload: { error, revision } });
      });

    publish("shortcut_runtime_unavailable", 4);
    expect(screen.getByRole("alert")).toHaveTextContent("工作台会自动重试");
    publish(null, 5);
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    publish("stale_error", 3);
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });

  it("bootstrap 与安全关闭错误同时存在时独立可见", async () => {
    mockRuntimeInvoke({ error: "shortcut_runtime_unavailable", revision: 1 });
    render(<App />);
    await screen.findByText(/shortcut_runtime_unavailable/);
    act(() => {
      tauriEvents.handlers.get("business-runtime-shutdown-failed")?.({ payload: "安全关闭失败" });
    });

    const alerts = screen.getAllByRole("alert");
    expect(alerts).toHaveLength(2);
    expect(alerts[0]).toHaveTextContent("shortcut_runtime_unavailable");
    expect(alerts[1]).toHaveTextContent("安全关闭失败");
    expect(alerts[0].parentElement).toHaveClass("runtime-error-stack");
    expect(alerts[1].parentElement).toBe(alerts[0].parentElement);
  });
});
