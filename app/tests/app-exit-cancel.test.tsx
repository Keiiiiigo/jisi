import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

const native = vi.hoisted(() => ({
  invoke: vi.fn(),
  events: new Map<string, (event: { payload: unknown }) => void>(),
  label: "main",
  close: null as null | ((event: { preventDefault: () => void }) => void),
}));
vi.mock("@tauri-apps/api/core", () => ({ isTauri: () => true, invoke: native.invoke }));
vi.mock("@tauri-apps/api/event", () => ({
  listen: async (name: string, listener: (event: { payload: unknown }) => void) => {
    native.events.set(name, listener);
    return () => native.events.delete(name);
  },
}));
vi.mock("@tauri-apps/api/window", () => ({
  getCurrentWindow: () => ({
    label: native.label,
    onCloseRequested: async (callback: (event: { preventDefault: () => void }) => void) => {
      native.close = callback;
      return () => {
        native.close = null;
      };
    },
  }),
}));
vi.mock("../src/features/home/connected-home-page", () => ({
  ConnectedHomePage: () => <input aria-label="独立验收输入" />,
}));
vi.mock("../src/features/agent/agent-page", () => ({ AgentPage: () => null }));
vi.mock("../src/features/knowledge/knowledge-page", () => ({ KnowledgePage: () => null }));
vi.mock("../src/features/management/management-page", () => ({ ManagementPage: () => null }));
vi.mock("../src/features/capture/ideas-page", () => ({ IdeasPage: () => null }));
vi.mock("../src/features/capture/capture-settings-page", () => ({ CaptureSettingsPage: () => null }));
vi.mock("../src/features/capture/capture-window-page", () => ({
  CaptureWindowPage: () => <input aria-label="独立验收输入" />,
}));
vi.mock("../src/features/trash/trash-page", () => ({ TrashPage: () => null }));
vi.mock("../src/features/export/export-page", () => ({ ExportPage: () => null }));
vi.mock("../src/features/protection/protection-page", () => ({ ProtectionPage: () => null }));
import { App } from "../src/app";

const emit = (name: string, payload: unknown) => native.events.get(name)!({ payload });
const request = (revision: number) => ({ listenerToken: 301, requestRevision: revision, phase: "finalize" });
const beforeInput = () =>
  screen
    .getByLabelText("独立验收输入")
    .dispatchEvent(
      new InputEvent("beforeinput", { bubbles: true, cancelable: true, data: "新输入", inputType: "insertText" }),
    );

afterEach(() => {
  cleanup();
  native.invoke.mockReset();
  native.events.clear();
  native.label = "main";
  native.close = null;
  window.history.replaceState({}, "", "/");
});

describe("native cancellation review — synthetic bridge only", () => {
  it.each(["not-delivered", "ack-lost"] as const)(
    "%s: last peer ACK cannot discard newly accepted input; retry never confirms",
    async (failure) => {
      let pending = true;
      let cancels = 0;
      let exitCount = 0;
      let acceptedInputs = 0;
      native.invoke.mockImplementation(async (command: string) => {
        if (command === "register_gui_exit_draft_flush_listener") return 301;
        if (command === "gui_business_bootstrap_status") return { error: null, revision: 0 };
        if (command === "confirm_gui_exit_after_draft_flush") return { accepted: true, windowClose: null };
        if (command === "cancel_gui_exit_draft_flush") {
          cancels += 1;
          if (failure === "ack-lost" || cancels > 1) pending = false;
          if (cancels === 1) throw new Error(failure);
          return { cancelled: true, requestRevisions: [400] };
        }
      });
      render(<App />);
      await waitFor(() =>
        expect(native.invoke).toHaveBeenCalledWith("register_gui_exit_draft_flush_listener", { windowLabel: "main" }),
      );
      await act(async () => emit("gui-exit-draft-flush-requested", request(400)));
      fireEvent.keyDown(screen.getByLabelText("独立验收输入"), { key: "Escape" });
      expect(await screen.findByRole("alert")).toHaveTextContent("取消退出结果待确认");
      if (beforeInput()) acceptedInputs += 1;
      if (pending) exitCount += 1;
      expect(acceptedInputs).toBe(0);
      expect(exitCount).toBe(failure === "not-delivered" ? 1 : 0);
      fireEvent.click(screen.getByRole("button", { name: "重试取消退出" }));
      await waitFor(() => expect(screen.queryByRole("status")).not.toBeInTheDocument());
      expect(beforeInput()).toBe(true);
      expect(
        native.invoke.mock.calls.filter(([command]) => command === "confirm_gui_exit_after_draft_flush"),
      ).toHaveLength(1);
      expect(
        native.invoke.mock.calls
          .filter(([command]) => command === "cancel_gui_exit_draft_flush")
          .map(([, args]) => args),
      ).toEqual([request(400), request(400)]);
    },
  );

  it("old successful receipt and invalidation cannot unlock a newer cancelling family", async () => {
    const cancellations: Array<(value: unknown) => void> = [];
    native.invoke.mockImplementation(async (command: string) => {
      if (command === "register_gui_exit_draft_flush_listener") return 301;
      if (command === "gui_business_bootstrap_status") return { error: null, revision: 0 };
      if (command === "confirm_gui_exit_after_draft_flush") return { accepted: true, windowClose: null };
      if (command === "cancel_gui_exit_draft_flush") return new Promise((resolve) => cancellations.push(resolve));
    });
    render(<App />);
    await waitFor(() =>
      expect(native.invoke).toHaveBeenCalledWith("register_gui_exit_draft_flush_listener", { windowLabel: "main" }),
    );
    await act(async () => emit("gui-exit-draft-flush-requested", request(500)));
    fireEvent.click(screen.getByRole("button", { name: "取消退出" }));
    await act(async () => emit("gui-exit-draft-flush-invalidated", [499, 500]));
    expect(beforeInput()).toBe(true);
    await act(async () => emit("gui-exit-draft-flush-requested", request(502)));
    fireEvent.click(screen.getByRole("button", { name: "取消退出" }));
    await act(async () => {
      cancellations[0]({ cancelled: true, requestRevisions: [499, 500] });
      emit("gui-exit-draft-flush-invalidated", [499, 500]);
      emit("gui-exit-draft-flush-requested", request(500));
    });
    expect(beforeInput()).toBe(false);
    expect(screen.getByRole("status")).toHaveTextContent("正在确认取消退出");
    expect(
      native.invoke.mock.calls.filter(([command]) => command === "confirm_gui_exit_after_draft_flush"),
    ).toHaveLength(2);
    await act(async () => cancellations[1]({ cancelled: true, requestRevisions: [501, 502] }));
    expect(beforeInput()).toBe(true);
    expect(screen.queryByRole("status")).not.toBeInTheDocument();
  });
});

describe("capture close terminal review — production App, synthetic bridge", () => {
  const old = { listenerToken: 301, requestRevision: 600, phase: "flush" };
  const flush = { listenerToken: 301, requestRevision: 601, phase: "flush" };
  const terminal = (outcome: "hidden" | "hide_failed" = "hidden") => ({
    request: old,
    outcome,
    message: outcome === "hide_failed" ? "isolated hide failure" : null,
  });
  const base = (command: string) => {
    if (command === "register_gui_exit_draft_flush_listener") return 301;
    if (command === "gui_business_bootstrap_status") return { error: null, revision: 0 };
    if (command === "begin_gui_exit_draft_flush_request") return old;
    return undefined;
  };
  const mountCapture = async () => {
    native.label = "capture";
    window.history.replaceState({}, "", "/?window=capture");
    render(<App />);
    await waitFor(() =>
      expect(native.invoke).toHaveBeenCalledWith("register_gui_exit_draft_flush_listener", { windowLabel: "capture" }),
    );
    await act(async () => native.close!({ preventDefault: vi.fn() }));
  };

  it("new app flush delivered before old hide receipt is drained; old cancellation receipt cannot unlock new finalize", async () => {
    let confirmOld!: (value: unknown) => void;
    let cancelOld!: (value: unknown) => void;
    native.invoke.mockImplementation(async (command: string, args: { requestRevision?: number }) => {
      if (command === "confirm_gui_exit_after_draft_flush")
        return args.requestRevision === 600
          ? new Promise((resolve) => {
              confirmOld = resolve;
            })
          : { accepted: true, windowClose: null };
      if (command === "cancel_gui_exit_draft_flush")
        return new Promise((resolve) => {
          cancelOld = resolve;
        });
      return base(command);
    });
    await mountCapture();
    await act(async () => window.dispatchEvent(new Event("jisi:leave-protection-content-changed")));
    expect(beforeInput()).toBe(false);
    await act(async () => emit("gui-exit-draft-flush-requested", flush));
    expect(native.invoke.mock.calls.filter(([name]) => name === "confirm_gui_exit_after_draft_flush")).toHaveLength(1);
    await act(async () => confirmOld({ accepted: true, windowClose: terminal() }));
    expect(native.invoke).toHaveBeenCalledWith("confirm_gui_exit_after_draft_flush", flush);
    await act(async () => emit("gui-exit-draft-flush-requested", request(602)));
    expect(beforeInput()).toBe(false);
    await act(async () => cancelOld({ cancelled: false, requestRevisions: [], windowClose: terminal() }));
    expect(beforeInput()).toBe(false);
    expect(screen.getByRole("status")).toHaveTextContent("正在完成最终退出确认");
    expect(native.invoke.mock.calls.filter(([name]) => name === "confirm_gui_exit_after_draft_flush")).toHaveLength(3);
  });

  it.each(["hidden", "hide_failed"] as const)(
    "lost confirm ACK resolves via exact original cancel %s, and a new close remains reachable",
    async (outcome) => {
      let begins = 0;
      native.invoke.mockImplementation(async (command: string, args: { requestRevision?: number }) => {
        if (command === "begin_gui_exit_draft_flush_request") return ++begins === 1 ? old : flush;
        if (command === "confirm_gui_exit_after_draft_flush") {
          if (args.requestRevision === 600) throw new Error("ACK lost after native terminal");
          return { accepted: true, windowClose: null };
        }
        if (command === "cancel_gui_exit_draft_flush")
          return { cancelled: false, requestRevisions: [], windowClose: terminal(outcome) };
        return base(command);
      });
      await mountCapture();
      await screen.findByRole("alert");
      await act(async () => window.dispatchEvent(new Event("jisi:leave-protection-content-changed")));
      expect(native.invoke).toHaveBeenCalledWith("cancel_gui_exit_draft_flush", old);
      expect(beforeInput()).toBe(true);
      if (outcome === "hide_failed") expect(screen.getByRole("alert")).toHaveTextContent("窗口隐藏失败");
      else expect(screen.queryByRole("alert")).not.toBeInTheDocument();
      const cancelCount = native.invoke.mock.calls.filter(([name]) => name === "cancel_gui_exit_draft_flush").length;
      await act(async () => window.dispatchEvent(new Event("jisi:leave-protection-content-changed")));
      expect(native.invoke.mock.calls.filter(([name]) => name === "cancel_gui_exit_draft_flush")).toHaveLength(
        cancelCount,
      );
      await act(async () => native.close!({ preventDefault: vi.fn() }));
      expect(native.invoke).toHaveBeenCalledWith("confirm_gui_exit_after_draft_flush", flush);
    },
  );

  it("a rejected confirmation is not accepted and a mismatched terminal cannot clear cancellation", async () => {
    native.invoke.mockImplementation(async (command: string) => {
      if (command === "confirm_gui_exit_after_draft_flush") return { accepted: false, windowClose: null };
      if (command === "cancel_gui_exit_draft_flush")
        return {
          cancelled: false,
          requestRevisions: [],
          windowClose: { ...terminal(), request: { ...old, listenerToken: 999 } },
        };
      return base(command);
    });
    await mountCapture();
    expect(native.invoke).toHaveBeenCalledWith("cancel_gui_exit_draft_flush", old);
    expect(beforeInput()).toBe(false);
    expect(screen.getByRole("alert")).toHaveTextContent("尚未确认取消退出");
  });
});
