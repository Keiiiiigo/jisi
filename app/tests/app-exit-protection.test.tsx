import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { notifyLeaveProtectionChanged, registerLeaveProtection } from "../src/features/editing/leave-protection";

const bridge = vi.hoisted(() => ({
  invoke: vi.fn(
    async (command: string, _args?: unknown): Promise<unknown> =>
      command === "register_gui_exit_draft_flush_listener"
        ? 11
        : command === "begin_gui_exit_draft_flush_request"
          ? { listenerToken: 11, requestRevision: 7 }
          : undefined,
  ),
  listeners: new Map<string, (event: { payload?: unknown }) => void>(),
  closeRequested: null as null | ((event: { preventDefault: () => void }) => void),
  windowLabel: "main",
}));

vi.mock("@tauri-apps/api/core", () => ({ isTauri: () => true, invoke: bridge.invoke }));
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async (name: string, callback: (event: { payload?: unknown }) => void) => {
    bridge.listeners.set(name, callback);
    return () => bridge.listeners.delete(name);
  }),
}));
vi.mock("@tauri-apps/api/window", () => ({
  getCurrentWindow: () => ({
    label: bridge.windowLabel,
    onCloseRequested: async (callback: (event: { preventDefault: () => void }) => void) => {
      bridge.closeRequested = callback;
      return () => {
        bridge.closeRequested = null;
      };
    },
  }),
}));
vi.mock("../src/features/home/connected-home-page", () => ({ ConnectedHomePage: () => <main>tasks</main> }));
vi.mock("../src/features/agent/agent-page", () => ({ AgentPage: () => null }));
vi.mock("../src/features/knowledge/knowledge-page", () => ({ KnowledgePage: () => null }));
vi.mock("../src/features/management/management-page", () => ({ ManagementPage: () => null }));
vi.mock("../src/features/capture/ideas-page", () => ({ IdeasPage: () => null }));
vi.mock("../src/features/capture/capture-settings-page", () => ({ CaptureSettingsPage: () => null }));
vi.mock("../src/features/capture/capture-window-page", () => ({
  CaptureWindowPage: () => <main className="capture-window">capture input</main>,
}));
vi.mock("../src/features/trash/trash-page", () => ({ TrashPage: () => null }));
vi.mock("../src/features/export/export-page", () => ({ ExportPage: () => null }));
vi.mock("../src/features/protection/protection-page", () => ({ ProtectionPage: () => null }));

import { App } from "../src/app";

const acceptedConfirmation = () => ({ accepted: true, windowClose: null });

describe("native exit draft handshake", () => {
  let unregister = () => {};
  beforeEach(() => {
    bridge.windowLabel = "main";
    window.history.replaceState({}, "", "/");
    bridge.invoke.mockImplementation(async (command: string, args?: unknown) =>
      command === "register_gui_exit_draft_flush_listener"
        ? 11
        : command === "begin_gui_exit_draft_flush_request"
          ? { listenerToken: 11, requestRevision: 7 }
          : command === "cancel_gui_exit_draft_flush"
            ? { cancelled: true, requestRevisions: [(args as { requestRevision: number }).requestRevision] }
            : command === "confirm_gui_exit_after_draft_flush"
              ? acceptedConfirmation()
              : true,
    );
  });
  afterEach(() => {
    unregister();
    bridge.invoke.mockClear();
    bridge.listeners.clear();
    bridge.closeRequested = null;
  });

  it("capture 窗口也在分支渲染前注册原生关闭保护", async () => {
    bridge.windowLabel = "capture";
    window.history.replaceState({}, "", "/?window=capture");
    render(<App />);
    await waitFor(() =>
      expect(bridge.invoke).toHaveBeenCalledWith("register_gui_exit_draft_flush_listener", { windowLabel: "capture" }),
    );
    await waitFor(() => expect(bridge.closeRequested).not.toBeNull());
    const preventDefault = vi.fn();
    bridge.closeRequested!({ preventDefault });
    expect(preventDefault).toHaveBeenCalledTimes(1);
  });

  it("另一窗口取消退出后捕获窗提示留在内容流中，不遮挡记录表单", async () => {
    bridge.windowLabel = "capture";
    window.history.replaceState({}, "", "/?window=capture");
    render(<App />);
    await waitFor(() => expect(bridge.listeners.has("gui-exit-draft-flush-requested")).toBe(true));
    await act(async () =>
      bridge.listeners.get("gui-exit-draft-flush-requested")!({
        payload: { listenerToken: 11, requestRevision: 12, phase: "flush" },
      }),
    );
    await act(async () => bridge.listeners.get("gui-exit-draft-flush-invalidated")!({ payload: [12] }));
    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("退出请求已失效");
    expect(alert).toHaveClass("capture-exit-feedback");
    expect(alert.nextElementSibling).toHaveClass("capture-window");
    expect(screen.getByRole("button", { name: "重试退出保护" })).toBeEnabled();
  });

  it("窗口关闭先阻止原生退出，再由前端确认命令续行", async () => {
    render(<App />);
    await waitFor(() => expect(bridge.closeRequested).not.toBeNull());
    await waitFor(() =>
      expect(bridge.invoke).toHaveBeenCalledWith("register_gui_exit_draft_flush_listener", { windowLabel: "main" }),
    );
    const preventDefault = vi.fn();
    bridge.closeRequested!({ preventDefault });
    expect(preventDefault).toHaveBeenCalledTimes(1);
    await waitFor(() =>
      expect(bridge.invoke).toHaveBeenCalledWith("confirm_gui_exit_after_draft_flush", {
        listenerToken: 11,
        requestRevision: 7,
      }),
    );
  });

  it("菜单退出事件有 dirty guard 时不会提前确认退出", async () => {
    const request = vi.fn();
    unregister = registerLeaveProtection({ id: "exit-test", shouldProtect: () => true, request });
    render(<App />);
    await waitFor(() => expect(bridge.listeners.has("gui-exit-draft-flush-requested")).toBe(true));
    bridge.listeners.get("gui-exit-draft-flush-requested")!({ payload: { listenerToken: 11, requestRevision: 8 } });
    expect(request).toHaveBeenCalledWith(expect.any(Function), "exit");
    expect(bridge.invoke).not.toHaveBeenCalledWith("confirm_gui_exit_after_draft_flush", expect.anything());
    request.mock.calls[0][0]();
    expect(bridge.invoke).toHaveBeenCalledWith("confirm_gui_exit_after_draft_flush", {
      listenerToken: 11,
      requestRevision: 8,
    });
  });

  it("取消原生离开会释放 Rust pending gate", async () => {
    render(<App />);
    await waitFor(() =>
      expect(bridge.invoke).toHaveBeenCalledWith("register_gui_exit_draft_flush_listener", { windowLabel: "main" }),
    );
    bridge.listeners.get("gui-exit-draft-flush-requested")!({ payload: { listenerToken: 11, requestRevision: 9 } });
    window.dispatchEvent(new Event("jisi:native-exit-draft-flush-cancelled"));
    expect(bridge.invoke).toHaveBeenCalledWith("cancel_gui_exit_draft_flush", {
      listenerToken: 11,
      requestRevision: 9,
    });
  });

  it("旧 listener token 的退出事件不能触发确认", async () => {
    const request = vi.fn();
    unregister = registerLeaveProtection({ id: "exit-test", shouldProtect: () => true, request });
    render(<App />);
    await waitFor(() => expect(bridge.listeners.has("gui-exit-draft-flush-requested")).toBe(true));
    bridge.listeners.get("gui-exit-draft-flush-requested")!({ payload: { listenerToken: 10, requestRevision: 99 } });
    expect(request).not.toHaveBeenCalled();
  });

  it("注册应答窗口到达的退出请求会在 token 确认后精确消费", async () => {
    let resolveRegistration!: (token: number) => void;
    bridge.invoke.mockImplementation(async (command: string) =>
      command === "register_gui_exit_draft_flush_listener"
        ? new Promise<number>((resolve) => {
            resolveRegistration = resolve;
          })
        : command === "confirm_gui_exit_after_draft_flush"
          ? acceptedConfirmation()
          : undefined,
    );
    const request = vi.fn();
    unregister = registerLeaveProtection({ id: "exit-test", shouldProtect: () => true, request });
    render(<App />);
    await waitFor(() => expect(bridge.listeners.has("gui-exit-draft-flush-requested")).toBe(true));
    bridge.listeners.get("gui-exit-draft-flush-requested")!({ payload: { listenerToken: 11, requestRevision: 10 } });
    expect(request).not.toHaveBeenCalled();
    resolveRegistration(11);
    await waitFor(() => expect(request).toHaveBeenCalledWith(expect.any(Function), "exit"));
  });

  it("registration reply pending 时原生窗口关闭必须立即阻止并在 ready 后建立精确 request", async () => {
    let resolveRegistration!: (token: number) => void;
    bridge.invoke.mockImplementation(async (command: string) =>
      command === "register_gui_exit_draft_flush_listener"
        ? new Promise<number>((resolve) => {
            resolveRegistration = resolve;
          })
        : command === "begin_gui_exit_draft_flush_request"
          ? { listenerToken: 11, requestRevision: 12 }
          : command === "confirm_gui_exit_after_draft_flush"
            ? acceptedConfirmation()
            : undefined,
    );
    const request = vi.fn();
    unregister = registerLeaveProtection({ id: "exit-test", shouldProtect: () => true, request });
    render(<App />);
    await waitFor(() => expect(bridge.closeRequested).not.toBeNull());
    const preventDefault = vi.fn();
    bridge.closeRequested!({ preventDefault });
    expect(preventDefault).toHaveBeenCalledTimes(1);
    expect(bridge.invoke).not.toHaveBeenCalledWith("begin_gui_exit_draft_flush_request", expect.anything());
    resolveRegistration(11);
    await waitFor(() =>
      expect(bridge.invoke).toHaveBeenCalledWith("begin_gui_exit_draft_flush_request", { listenerToken: 11 }),
    );
    await waitFor(() => expect(request).toHaveBeenCalledWith(expect.any(Function), "close"));
  });

  it("register 失败会留页并从同一关闭意图安全重试", async () => {
    let registrationAttempts = 0;
    bridge.invoke.mockImplementation(async (command: string) => {
      if (command === "register_gui_exit_draft_flush_listener") {
        registrationAttempts += 1;
        if (registrationAttempts === 1) throw new Error("register refused");
        return 11;
      }
      if (command === "begin_gui_exit_draft_flush_request") return { listenerToken: 11, requestRevision: 21 };
      if (command === "confirm_gui_exit_after_draft_flush") return acceptedConfirmation();
      return true;
    });
    const request = vi.fn();
    unregister = registerLeaveProtection({ id: "exit-test", shouldProtect: () => true, request });
    render(<App />);
    await waitFor(() => expect(bridge.closeRequested).not.toBeNull());
    const preventDefault = vi.fn();
    bridge.closeRequested!({ preventDefault });
    expect(preventDefault).toHaveBeenCalledTimes(1);
    fireEvent.click(await screen.findByRole("button", { name: "重试退出保护" }));
    await waitFor(() => expect(registrationAttempts).toBe(2));
    await waitFor(() => expect(request).toHaveBeenCalledTimes(1));
  });

  it("begin request 失败会留页且重试不产生重复 flush", async () => {
    let beginAttempts = 0;
    bridge.invoke.mockImplementation(async (command: string) => {
      if (command === "register_gui_exit_draft_flush_listener") return 11;
      if (command === "begin_gui_exit_draft_flush_request") {
        beginAttempts += 1;
        if (beginAttempts === 1) throw new Error("begin refused");
        return { listenerToken: 11, requestRevision: 22 };
      }
      if (command === "confirm_gui_exit_after_draft_flush") return acceptedConfirmation();
      return true;
    });
    const request = vi.fn();
    unregister = registerLeaveProtection({ id: "exit-test", shouldProtect: () => true, request });
    render(<App />);
    await waitFor(() =>
      expect(bridge.invoke).toHaveBeenCalledWith("register_gui_exit_draft_flush_listener", { windowLabel: "main" }),
    );
    const preventDefault = vi.fn();
    bridge.closeRequested!({ preventDefault });
    fireEvent.click(await screen.findByRole("button", { name: "重试退出保护" }));
    await waitFor(() => expect(beginAttempts).toBe(2));
    await waitFor(() => expect(request).toHaveBeenCalledTimes(1));
    expect(preventDefault).toHaveBeenCalledTimes(1);
  });

  it("重复 close 与菜单退出交错只保留一个 active request", async () => {
    let resolveBegin!: (request: unknown) => void;
    bridge.invoke.mockImplementation(async (command: string) => {
      if (command === "register_gui_exit_draft_flush_listener") return 11;
      if (command === "begin_gui_exit_draft_flush_request")
        return new Promise((resolve) => {
          resolveBegin = resolve;
        });
      if (command === "confirm_gui_exit_after_draft_flush") return acceptedConfirmation();
      return true;
    });
    const request = vi.fn();
    unregister = registerLeaveProtection({ id: "exit-test", shouldProtect: () => true, request });
    render(<App />);
    await waitFor(() =>
      expect(bridge.invoke).toHaveBeenCalledWith("register_gui_exit_draft_flush_listener", { windowLabel: "main" }),
    );
    const firstPrevent = vi.fn();
    const secondPrevent = vi.fn();
    bridge.closeRequested!({ preventDefault: firstPrevent });
    bridge.closeRequested!({ preventDefault: secondPrevent });
    expect(
      vi.mocked(bridge.invoke).mock.calls.filter(([command]) => command === "begin_gui_exit_draft_flush_request"),
    ).toHaveLength(1);
    bridge.listeners.get("gui-exit-draft-flush-requested")!({ payload: { listenerToken: 11, requestRevision: 23 } });
    expect(request).toHaveBeenCalledTimes(1);
    resolveBegin(null);
    await Promise.resolve();
    request.mock.calls[0][0]();
    await waitFor(() =>
      expect(
        vi.mocked(bridge.invoke).mock.calls.filter(([command]) => command === "confirm_gui_exit_after_draft_flush"),
      ).toHaveLength(1),
    );
    expect(firstPrevent).toHaveBeenCalledTimes(1);
    expect(secondPrevent).toHaveBeenCalledTimes(1);
  });

  it("取消后旧 reply 不放行，再次 close 建立新 revision", async () => {
    bridge.invoke.mockImplementation(async (command: string, args?: unknown) =>
      command === "register_gui_exit_draft_flush_listener"
        ? 11
        : command === "begin_gui_exit_draft_flush_request"
          ? { listenerToken: 11, requestRevision: 25 }
          : command === "cancel_gui_exit_draft_flush"
            ? { cancelled: true, requestRevisions: [(args as { requestRevision: number }).requestRevision] }
            : command === "confirm_gui_exit_after_draft_flush"
              ? acceptedConfirmation()
              : true,
    );
    const request = vi.fn();
    unregister = registerLeaveProtection({ id: "exit-test", shouldProtect: () => true, request });
    render(<App />);
    await waitFor(() =>
      expect(bridge.invoke).toHaveBeenCalledWith("register_gui_exit_draft_flush_listener", { windowLabel: "main" }),
    );
    bridge.listeners.get("gui-exit-draft-flush-requested")!({ payload: { listenerToken: 11, requestRevision: 24 } });
    window.dispatchEvent(new Event("jisi:native-exit-draft-flush-cancelled"));
    request.mock.calls[0][0]();
    expect(bridge.invoke).not.toHaveBeenCalledWith("confirm_gui_exit_after_draft_flush", {
      listenerToken: 11,
      requestRevision: 24,
    });
    await waitFor(() => expect(screen.queryByRole("status")).not.toBeInTheDocument());
    bridge.closeRequested!({ preventDefault: vi.fn() });
    await waitFor(() => expect(request).toHaveBeenCalledTimes(2));
    expect(bridge.invoke).toHaveBeenCalledWith("begin_gui_exit_draft_flush_request", { listenerToken: 11 });
  });

  it("一窗 flush ACK 后取消待确认，另一窗推进 finalize 也不能再 ACK", async () => {
    let resolveCancel!: (value: unknown) => void;
    bridge.invoke.mockImplementation(async (command: string) => {
      if (command === "register_gui_exit_draft_flush_listener") return 11;
      if (command === "confirm_gui_exit_after_draft_flush") return acceptedConfirmation();
      if (command === "cancel_gui_exit_draft_flush")
        return new Promise((resolve) => {
          resolveCancel = resolve;
        });
      return undefined;
    });
    const token = {};
    let revision = 1;
    const approvals: Array<() => void> = [];
    unregister = registerLeaveProtection({
      id: "real-owner",
      instanceToken: token,
      revision: () => revision,
      shouldProtect: () => true,
      request: (approve) => approvals.push(approve),
    });
    render(<App />);
    await waitFor(() => expect(bridge.listeners.has("gui-exit-draft-flush-requested")).toBe(true));

    bridge.listeners.get("gui-exit-draft-flush-requested")!({
      payload: { listenerToken: 11, requestRevision: 30, phase: "flush" },
    });
    approvals[0]();
    await waitFor(() =>
      expect(bridge.invoke).toHaveBeenCalledWith("confirm_gui_exit_after_draft_flush", {
        listenerToken: 11,
        requestRevision: 30,
        phase: "flush",
      }),
    );

    revision = 2;
    notifyLeaveProtectionChanged("real-owner", token);
    expect(bridge.invoke).toHaveBeenCalledWith("cancel_gui_exit_draft_flush", {
      listenerToken: 11,
      requestRevision: 30,
      phase: "flush",
    });

    // The other window advances to finalize, but cancellation retains the
    // original identity and must not ACK the next phase while its result is unknown.
    bridge.listeners.get("gui-exit-draft-flush-requested")!({
      payload: { listenerToken: 11, requestRevision: 31, phase: "finalize" },
    });
    expect(approvals).toHaveLength(1);
    expect(bridge.invoke).not.toHaveBeenCalledWith("confirm_gui_exit_after_draft_flush", {
      listenerToken: 11,
      requestRevision: 31,
      phase: "finalize",
    });

    await act(async () => resolveCancel({ cancelled: true, requestRevisions: [30, 31] }));
    bridge.listeners.get("gui-exit-draft-flush-invalidated")!({ payload: [30, 31] });
    approvals[0]();
    bridge.listeners.get("gui-exit-draft-flush-requested")!({
      payload: { listenerToken: 11, requestRevision: 31, phase: "finalize" },
    });
    expect(bridge.invoke).not.toHaveBeenCalledWith("confirm_gui_exit_after_draft_flush", {
      listenerToken: 11,
      requestRevision: 31,
      phase: "finalize",
    });
  });

  it("finalize 准备阶段阻止普通交互但保留应用内取消出口", async () => {
    let resolveFinalize!: (result: ReturnType<typeof acceptedConfirmation>) => void;
    bridge.invoke.mockImplementation(async (command: string) => {
      if (command === "register_gui_exit_draft_flush_listener") return 11;
      if (command === "confirm_gui_exit_after_draft_flush")
        return new Promise<ReturnType<typeof acceptedConfirmation>>((resolve) => {
          resolveFinalize = resolve;
        });
      if (command === "cancel_gui_exit_draft_flush") return { cancelled: true, requestRevisions: [32] };
      return true;
    });
    render(<App />);
    await waitFor(() => expect(bridge.listeners.has("gui-exit-draft-flush-requested")).toBe(true));

    bridge.listeners.get("gui-exit-draft-flush-requested")!({
      payload: { listenerToken: 11, requestRevision: 32, phase: "finalize" },
    });
    expect(await screen.findByRole("status")).toHaveTextContent("输入暂时锁定");

    fireEvent.click(screen.getByRole("button", { name: "设置" }));
    expect(screen.getByRole("button", { name: "待办" })).toHaveAttribute("aria-current", "page");

    fireEvent.click(screen.getByRole("button", { name: "取消退出" }));
    expect(bridge.invoke).toHaveBeenCalledWith("cancel_gui_exit_draft_flush", {
      listenerToken: 11,
      requestRevision: 32,
      phase: "finalize",
    });
    await waitFor(() => expect(screen.queryByRole("status")).not.toBeInTheDocument());
    resolveFinalize(acceptedConfirmation());
  });

  it("cleanup 后 late register reply 只注销旧 token 且不处理事件", async () => {
    let resolveRegistration!: (token: number) => void;
    bridge.invoke.mockImplementation(async (command: string) =>
      command === "register_gui_exit_draft_flush_listener"
        ? new Promise<number>((resolve) => {
            resolveRegistration = resolve;
          })
        : command === "confirm_gui_exit_after_draft_flush"
          ? acceptedConfirmation()
          : true,
    );
    const request = vi.fn();
    unregister = registerLeaveProtection({ id: "exit-test", shouldProtect: () => true, request });
    const view = render(<App />);
    await waitFor(() => expect(bridge.listeners.has("gui-exit-draft-flush-requested")).toBe(true));
    view.unmount();
    resolveRegistration(11);
    await waitFor(() =>
      expect(bridge.invoke).toHaveBeenCalledWith("unregister_gui_exit_draft_flush_listener", { listenerToken: 11 }),
    );
    expect(request).not.toHaveBeenCalled();
    expect(bridge.closeRequested).toBeNull();
  });

  it("取消未送达时保持编辑锁且只能用原请求重试取消", async () => {
    let attempts = 0;
    bridge.invoke.mockImplementation(async (command: string) => {
      if (command === "register_gui_exit_draft_flush_listener") return 11;
      if (command === "confirm_gui_exit_after_draft_flush") return acceptedConfirmation();
      if (command === "cancel_gui_exit_draft_flush") return { cancelled: ++attempts > 1, requestRevisions: [80] };
      return undefined;
    });
    render(<App />);
    await waitFor(() =>
      expect(bridge.invoke).toHaveBeenCalledWith("register_gui_exit_draft_flush_listener", { windowLabel: "main" }),
    );
    const request = { listenerToken: 11, requestRevision: 80, phase: "finalize" };
    bridge.listeners.get("gui-exit-draft-flush-requested")!({ payload: request });
    fireEvent.click(await screen.findByRole("button", { name: "取消退出" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("取消");
    expect(screen.getByRole("status")).toHaveTextContent("输入暂时锁定");
    fireEvent.click(screen.getByRole("button", { name: "设置" }));
    expect(screen.getByRole("button", { name: "待办" })).toHaveAttribute("aria-current", "page");
    fireEvent.click(screen.getByRole("button", { name: "重试取消退出" }));
    await waitFor(() => expect(screen.queryByRole("status")).not.toBeInTheDocument());
    expect(
      bridge.invoke.mock.calls.filter(([command]) => command === "cancel_gui_exit_draft_flush").map(([, args]) => args),
    ).toEqual([request, request]);
    expect(
      bridge.invoke.mock.calls.filter(([command]) => command === "confirm_gui_exit_after_draft_flush"),
    ).toHaveLength(1);
  });

  it.each(["flush", "finalize"] as const)("%s 取消已执行但 ACK 丢失，原请求幂等重试后解除锁", async (phase) => {
    const request = { listenerToken: 11, requestRevision: 90, phase };
    let nativePending = true;
    let attempts = 0;
    let simulatedNativeExit = 0;
    bridge.invoke.mockImplementation(async (command: string) => {
      if (command === "register_gui_exit_draft_flush_listener") return 11;
      if (command === "confirm_gui_exit_after_draft_flush") return acceptedConfirmation();
      if (command === "cancel_gui_exit_draft_flush") {
        nativePending = false;
        if (++attempts === 1) throw new Error("ACK lost");
        // The native tombstone includes every emitted revision in this family,
        // including the delayed finalize event delivered below.
        return { cancelled: true, requestRevisions: [90, 91] };
      }
      return undefined;
    });
    render(<App />);
    await waitFor(() =>
      expect(bridge.invoke).toHaveBeenCalledWith("register_gui_exit_draft_flush_listener", { windowLabel: "main" }),
    );
    await act(async () => bridge.listeners.get("gui-exit-draft-flush-requested")!({ payload: request }));
    await act(async () => window.dispatchEvent(new Event("jisi:native-exit-draft-flush-cancelled")));
    expect(screen.getByRole("alert")).toHaveTextContent("结果待确认");
    for (const type of ["beforeinput", "change", "paste", "drop", "keydown"]) {
      expect(document.dispatchEvent(new Event(type, { bubbles: true, cancelable: true }))).toBe(false);
    }
    bridge.closeRequested!({ preventDefault: vi.fn() });
    bridge.listeners.get("gui-exit-draft-flush-requested")!({
      payload: { ...request, requestRevision: 91, phase: "finalize" },
    });
    if (nativePending) simulatedNativeExit += 1; // The other window's final ACK.
    expect(simulatedNativeExit).toBe(0);
    expect(bridge.invoke).not.toHaveBeenCalledWith("begin_gui_exit_draft_flush_request", expect.anything());
    fireEvent.keyDown(screen.getByRole("button", { name: "取消退出" }), { key: "Escape" });
    await waitFor(() => expect(screen.queryByRole("status")).not.toBeInTheDocument());
    expect(
      bridge.invoke.mock.calls.filter(([command]) => command === "cancel_gui_exit_draft_flush").map(([, args]) => args),
    ).toEqual([request, request]);
    expect(
      bridge.invoke.mock.calls.filter(([command]) => command === "confirm_gui_exit_after_draft_flush"),
    ).toHaveLength(1);
  });

  it("取消 IPC 无应答时 Esc 可原身份重试，迟到旧回执/事件不能解锁新请求", async () => {
    let resolveOldCancel!: (value: unknown) => void;
    let cancelAttempts = 0;
    bridge.invoke.mockImplementation(async (command: string) => {
      if (command === "register_gui_exit_draft_flush_listener") return 11;
      if (command === "confirm_gui_exit_after_draft_flush") return acceptedConfirmation();
      if (command === "cancel_gui_exit_draft_flush") {
        if (++cancelAttempts === 1)
          return new Promise((resolve) => {
            resolveOldCancel = resolve;
          });
        return { cancelled: true, requestRevisions: [100] };
      }
      return undefined;
    });
    render(<App />);
    await waitFor(() =>
      expect(bridge.invoke).toHaveBeenCalledWith("register_gui_exit_draft_flush_listener", { windowLabel: "main" }),
    );
    await act(async () =>
      bridge.listeners.get("gui-exit-draft-flush-requested")!({
        payload: { listenerToken: 11, requestRevision: 100, phase: "finalize" },
      }),
    );
    fireEvent.click(screen.getByRole("button", { name: "取消退出" }));
    expect(screen.getByRole("status")).toHaveTextContent("输入暂时锁定");
    fireEvent.keyDown(document, { key: "Escape" });
    await waitFor(() => expect(screen.queryByRole("status")).not.toBeInTheDocument());
    await act(async () =>
      bridge.listeners.get("gui-exit-draft-flush-requested")!({
        payload: { listenerToken: 11, requestRevision: 101, phase: "finalize" },
      }),
    );
    await act(async () => {
      resolveOldCancel({ cancelled: true, requestRevisions: [100] });
      bridge.listeners.get("gui-exit-draft-flush-invalidated")!({ payload: [100] });
    });
    expect(screen.getByRole("status")).toHaveTextContent("输入暂时锁定");
    fireEvent.click(screen.getByRole("button", { name: "设置" }));
    expect(screen.getByRole("button", { name: "待办" })).toHaveAttribute("aria-current", "page");
  });

  it("最后 ACK 已过原生门时不虚构取消成功，拒绝新输入和新 request", async () => {
    let simulatedNativeExit = 0;
    bridge.invoke.mockImplementation(async (command: string) => {
      if (command === "register_gui_exit_draft_flush_listener") return 11;
      if (command === "confirm_gui_exit_after_draft_flush") {
        simulatedNativeExit += 1;
        return acceptedConfirmation();
      }
      if (command === "cancel_gui_exit_draft_flush") return { cancelled: false, requestRevisions: [] };
      return undefined;
    });
    render(<App />);
    await waitFor(() =>
      expect(bridge.invoke).toHaveBeenCalledWith("register_gui_exit_draft_flush_listener", { windowLabel: "main" }),
    );
    await act(async () =>
      bridge.listeners.get("gui-exit-draft-flush-requested")!({
        payload: { listenerToken: 11, requestRevision: 110, phase: "finalize" },
      }),
    );
    fireEvent.keyDown(document, { key: "Escape" });
    expect(await screen.findByRole("alert")).toHaveTextContent("可能已通过最终确认");
    expect(screen.getByRole("status")).toHaveTextContent("输入暂时锁定");
    expect(document.dispatchEvent(new Event("beforeinput", { cancelable: true }))).toBe(false);
    bridge.closeRequested!({ preventDefault: vi.fn() });
    expect(bridge.invoke).not.toHaveBeenCalledWith("begin_gui_exit_draft_flush_request", expect.anything());
    expect(simulatedNativeExit).toBe(1); // Cancellation cannot undo a completed native gate.
  });

  it("capture hidden 终态退休旧请求，重开编辑不再取消已完成 hide", async () => {
    const request = { listenerToken: 11, requestRevision: 130, phase: "flush" };
    bridge.windowLabel = "capture";
    bridge.invoke.mockImplementation(async (command: string) => {
      if (command === "register_gui_exit_draft_flush_listener") return 11;
      if (command === "begin_gui_exit_draft_flush_request") return request;
      if (command === "confirm_gui_exit_after_draft_flush")
        return { accepted: true, windowClose: { request, outcome: "hidden" } };
      if (command === "cancel_gui_exit_draft_flush") return { cancelled: false, requestRevisions: [] };
    });
    render(<App />);
    await waitFor(() => expect(bridge.closeRequested).not.toBeNull());
    await act(async () => bridge.closeRequested!({ preventDefault: vi.fn() }));
    await act(async () => window.dispatchEvent(new Event("jisi:leave-protection-content-changed")));
    expect(bridge.invoke).not.toHaveBeenCalledWith("cancel_gui_exit_draft_flush", expect.anything());
    expect(document.dispatchEvent(new Event("beforeinput", { cancelable: true }))).toBe(true);
  });

  it.each(["hidden", "hide_failed"])("capture ACK 丢失后原取消路径读 %s 权威终态解除旧锁", async (outcome) => {
    const request = { listenerToken: 11, requestRevision: 140, phase: "flush" };
    bridge.windowLabel = "capture";
    bridge.invoke.mockImplementation(async (command: string) => {
      if (command === "register_gui_exit_draft_flush_listener") return 11;
      if (command === "confirm_gui_exit_after_draft_flush") throw new Error("ACK lost");
      if (command === "cancel_gui_exit_draft_flush")
        return {
          cancelled: false,
          requestRevisions: [],
          windowClose: { request, outcome, message: outcome === "hide_failed" ? "synthetic hide failure" : null },
        };
    });
    render(<App />);
    await waitFor(() =>
      expect(bridge.invoke).toHaveBeenCalledWith("register_gui_exit_draft_flush_listener", { windowLabel: "capture" }),
    );
    await act(async () => bridge.listeners.get("gui-exit-draft-flush-requested")!({ payload: request }));
    await act(async () => window.dispatchEvent(new Event("jisi:leave-protection-content-changed")));
    expect(screen.queryByRole("status")).not.toBeInTheDocument();
    expect(document.dispatchEvent(new Event("beforeinput", { cancelable: true }))).toBe(true);
    if (outcome === "hide_failed") expect(screen.getByRole("alert")).toHaveTextContent("隐藏失败");
    else expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });

  it("新 app flush 先于旧 hide receipt 到达时不丢请求，必须重新保护当前输入", async () => {
    const old = { listenerToken: 11, requestRevision: 150, phase: "flush" };
    const next = { listenerToken: 11, requestRevision: 151, phase: "flush" };
    let resolveOld!: (value: unknown) => void;
    bridge.windowLabel = "capture";
    bridge.invoke.mockImplementation(async (command: string, args?: unknown) => {
      if (command === "register_gui_exit_draft_flush_listener") return 11;
      if (command === "confirm_gui_exit_after_draft_flush")
        return (args as typeof old).requestRevision === 150
          ? new Promise((resolve) => {
              resolveOld = resolve;
            })
          : acceptedConfirmation();
    });
    render(<App />);
    await waitFor(() =>
      expect(bridge.invoke).toHaveBeenCalledWith("register_gui_exit_draft_flush_listener", { windowLabel: "capture" }),
    );
    await act(async () => bridge.listeners.get("gui-exit-draft-flush-requested")!({ payload: old }));
    const guard = vi.fn();
    unregister = registerLeaveProtection({ id: "deferred-capture", shouldProtect: () => true, request: guard });
    await act(async () => bridge.listeners.get("gui-exit-draft-flush-requested")!({ payload: next }));
    expect(guard).not.toHaveBeenCalled();
    await act(async () => resolveOld({ accepted: true, windowClose: { request: old, outcome: "hidden" } }));
    expect(guard).toHaveBeenCalledTimes(1);
    expect(bridge.invoke).not.toHaveBeenCalledWith("confirm_gui_exit_after_draft_flush", next);
    await act(async () => guard.mock.calls[0][0]());
    expect(bridge.invoke).toHaveBeenCalledWith("confirm_gui_exit_after_draft_flush", next);
  });

  it.each(["latest", "invalidated", "unmounted"] as const)("deferred 新请求只处理最新有效代际：%s", async (mode) => {
    const old = { listenerToken: 11, requestRevision: 160, phase: "flush" };
    const candidate = { listenerToken: 11, requestRevision: 162, phase: "flush" };
    let resolveOld!: (value: unknown) => void;
    bridge.invoke.mockImplementation(async (command: string, args?: unknown) => {
      if (command === "register_gui_exit_draft_flush_listener") return 11;
      if (command === "confirm_gui_exit_after_draft_flush")
        return (args as typeof old).requestRevision === 160
          ? new Promise((resolve) => {
              resolveOld = resolve;
            })
          : acceptedConfirmation();
    });
    const view = render(<App />);
    await waitFor(() =>
      expect(bridge.invoke).toHaveBeenCalledWith("register_gui_exit_draft_flush_listener", { windowLabel: "main" }),
    );
    await act(async () => bridge.listeners.get("gui-exit-draft-flush-requested")!({ payload: old }));
    await act(async () => {
      bridge.listeners.get("gui-exit-draft-flush-requested")!({ payload: candidate });
      bridge.listeners.get("gui-exit-draft-flush-requested")!({ payload: { ...candidate, requestRevision: 161 } });
      bridge.listeners.get("gui-exit-draft-flush-requested")!({
        payload: { ...candidate, listenerToken: 10, requestRevision: 170 },
      });
      if (mode === "invalidated") bridge.listeners.get("gui-exit-draft-flush-invalidated")!({ payload: [162] });
    });
    if (mode === "unmounted") view.unmount();
    await act(async () => resolveOld({ accepted: true, windowClose: { request: old, outcome: "hidden" } }));
    expect(bridge.invoke).not.toHaveBeenCalledWith("confirm_gui_exit_after_draft_flush", {
      ...candidate,
      requestRevision: 161,
    });
    if (mode === "latest") expect(bridge.invoke).toHaveBeenCalledWith("confirm_gui_exit_after_draft_flush", candidate);
    else expect(bridge.invoke).not.toHaveBeenCalledWith("confirm_gui_exit_after_draft_flush", candidate);
  });

  it.each(["flush", "finalize"] as const)("原生拒绝 %s 确认后仍用原请求取消，权威回执前不解除锁", async (phase) => {
    const request = { listenerToken: 11, requestRevision: 180, phase };
    let resolveCancel!: (value: unknown) => void;
    bridge.invoke.mockImplementation(async (command: string) => {
      if (command === "register_gui_exit_draft_flush_listener") return 11;
      if (command === "confirm_gui_exit_after_draft_flush") return { accepted: false, windowClose: null };
      if (command === "cancel_gui_exit_draft_flush")
        return new Promise((resolve) => {
          resolveCancel = resolve;
        });
    });
    render(<App />);
    await waitFor(() =>
      expect(bridge.invoke).toHaveBeenCalledWith("register_gui_exit_draft_flush_listener", { windowLabel: "main" }),
    );
    await act(async () => bridge.listeners.get("gui-exit-draft-flush-requested")!({ payload: request }));
    expect(bridge.invoke).toHaveBeenCalledWith("cancel_gui_exit_draft_flush", request);
    expect(document.dispatchEvent(new Event("beforeinput", { cancelable: true }))).toBe(false);
    expect(screen.getByRole("status")).toHaveTextContent("正在确认取消退出");
    await act(async () => resolveCancel({ cancelled: true, requestRevisions: [180], windowClose: null }));
    expect(document.dispatchEvent(new Event("beforeinput", { cancelable: true }))).toBe(true);
    expect(screen.queryByRole("status")).not.toBeInTheDocument();
  });

  it("取消命令未送达且另一窗最后 ACK 到达前，不能接收未保护的新输入", async () => {
    let nativePending = true;
    let simulatedNativeExit = 0;
    let newInputs = 0;
    bridge.invoke.mockImplementation(async (command: string) => {
      if (command === "register_gui_exit_draft_flush_listener") return 11;
      if (command === "confirm_gui_exit_after_draft_flush") return acceptedConfirmation();
      if (command === "cancel_gui_exit_draft_flush") throw new Error("not delivered");
      return undefined;
    });
    render(<App />);
    await waitFor(() =>
      expect(bridge.invoke).toHaveBeenCalledWith("register_gui_exit_draft_flush_listener", { windowLabel: "main" }),
    );
    await act(async () =>
      bridge.listeners.get("gui-exit-draft-flush-requested")!({
        payload: { listenerToken: 11, requestRevision: 120, phase: "finalize" },
      }),
    );
    fireEvent.click(screen.getByRole("button", { name: "取消退出" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("取消退出结果待确认");
    if (document.dispatchEvent(new Event("beforeinput", { cancelable: true }))) newInputs += 1;
    if (nativePending) {
      nativePending = false;
      simulatedNativeExit += 1;
    }
    expect(simulatedNativeExit).toBe(1);
    expect(newInputs).toBe(0);
    expect(screen.getByRole("status")).toHaveTextContent("输入暂时锁定");
    expect(
      bridge.invoke.mock.calls.filter(([command]) => command === "confirm_gui_exit_after_draft_flush"),
    ).toHaveLength(1);
  });
});
