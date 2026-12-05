import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { CaptureSettingsPage } from "../../src/features/capture/capture-settings-page";
import { captureClient } from "../../src/features/capture/capture-client";
import { tauriWorkbenchClient } from "../../src/features/home/workbench-client";

describe("快速记录可见打开入口", () => {
  beforeEach(() => {
    localStorage.clear();
    vi.restoreAllMocks();
    vi.spyOn(captureClient, "shortcut").mockResolvedValue({
      enabled: false,
      accelerator: null,
      version: 1,
      runtimeState: "disabled",
      runtimeError: null,
    });
    vi.spyOn(tauriWorkbenchClient, "bootstrap").mockResolvedValue({
      storeGeneration: "40000000-0000-4000-8000-000000000001",
      references: { projects: [], areas: [], taskTypes: [], readBoundary: 1 },
      home: { groups: [], readBoundary: 1 },
    });
  });

  const ready = async () => {
    const toggle = await screen.findByRole("switch", { name: "启用全局快捷键" });
    await waitFor(() => expect(toggle).toBeEnabled());
    return toggle;
  };

  it("没设过时预选 ⌃⌥N；打开开关就用它注册，不先进入录入", async () => {
    const update = vi.spyOn(captureClient, "updateShortcut").mockResolvedValue(undefined as never);
    render(<CaptureSettingsPage embedded />);
    const toggle = await ready();
    expect(screen.getByRole("heading", { name: /全局快捷键/ })).toHaveTextContent("⌃⌥N");
    expect(toggle).not.toBeChecked();
    expect(screen.queryByRole("button", { name: "打开快速记录" })).not.toBeInTheDocument();
    fireEvent.click(toggle);
    await waitFor(() => expect(update).toHaveBeenCalledTimes(1));
    expect(update.mock.calls[0][2]).toBe(true);
    expect(update.mock.calls[0][3]).toBe("Control+Option+KeyN");
    expect(screen.queryByRole("button", { name: "正在录入快捷键" })).not.toBeInTheDocument();
    expect(screen.queryByRole("status")).not.toBeInTheDocument();
  });

  it("点「更改」后按下组合即生效，显示为 Mac 符号，成功不留提示", async () => {
    const update = vi
      .spyOn(captureClient, "updateShortcut")
      .mockImplementation(async (_store, _policy, enabled, accelerator) => {
        vi.mocked(captureClient.shortcut).mockResolvedValue({
          enabled,
          accelerator,
          version: 2,
          runtimeState: "registered",
          runtimeError: null,
        } as never);
        return undefined as never;
      });
    render(<CaptureSettingsPage embedded />);
    await ready();
    fireEvent.click(screen.getByRole("button", { name: "更改快捷键" }));
    const recorder = screen.getByRole("button", { name: "正在录入快捷键" });
    fireEvent.keyDown(recorder, { key: "i", code: "KeyI", metaKey: true, shiftKey: true });
    await waitFor(() => expect(update).toHaveBeenCalledTimes(1));
    expect(update.mock.calls[0][2]).toBe(true);
    expect(update.mock.calls[0][3]).toBe("Shift+Command+KeyI");
    expect(screen.getByRole("heading", { name: /全局快捷键/ })).toHaveTextContent("⇧⌘I");
    expect(screen.queryByRole("status")).not.toBeInTheDocument();
  });

  it("只按 Shift 加字母不会被录入，并提示需要 ⌘、⌥ 或 ⌃", async () => {
    const update = vi.spyOn(captureClient, "updateShortcut").mockResolvedValue(undefined as never);
    render(<CaptureSettingsPage embedded />);
    await ready();
    fireEvent.click(screen.getByRole("button", { name: "更改快捷键" }));
    fireEvent.keyDown(screen.getByRole("button", { name: "正在录入快捷键" }), {
      key: "I",
      code: "KeyI",
      shiftKey: true,
    });
    expect(await screen.findByRole("status")).toHaveTextContent("请至少按住 ⌘、⌥ 或 ⌃ 中的一个");
    expect(update).not.toHaveBeenCalled();
  });

  it("录入时按 Esc 退出录入，开关不变，什么都不写", async () => {
    const update = vi.spyOn(captureClient, "updateShortcut").mockResolvedValue(undefined as never);
    render(<CaptureSettingsPage embedded />);
    const toggle = await ready();
    fireEvent.click(screen.getByRole("button", { name: "更改快捷键" }));
    fireEvent.keyDown(screen.getByRole("button", { name: "正在录入快捷键" }), { key: "Escape", code: "Escape" });
    expect(screen.getByRole("button", { name: "更改快捷键" })).toBeVisible();
    expect(toggle).not.toBeChecked();
    expect(update).not.toHaveBeenCalled();
  });

  it("预选组合被占用时说明原因，并直接进入录入让她换一个", async () => {
    vi.spyOn(captureClient, "updateShortcut").mockRejectedValue({ code: "shortcut_conflict", detail: "taken" });
    render(<CaptureSettingsPage embedded />);
    fireEvent.click(await ready());
    expect(await screen.findByRole("status")).toHaveTextContent("这个组合已被其他应用占用");
    expect(await screen.findByRole("button", { name: "正在录入快捷键" })).toHaveFocus();
  });

  it("失败回包来得晚、她已经在别处输入时，不抢焦点进入录入", async () => {
    let reject!: (reason: unknown) => void;
    vi.spyOn(captureClient, "updateShortcut").mockImplementation(
      () => new Promise((_resolve, fail) => (reject = fail)),
    );
    render(
      <>
        <CaptureSettingsPage embedded />
        <input aria-label="别处的输入框" />
      </>,
    );
    fireEvent.click(await ready());
    await waitFor(() => expect(captureClient.updateShortcut).toHaveBeenCalled());
    const elsewhere = screen.getByLabelText("别处的输入框");
    elsewhere.focus();
    reject({ code: "shortcut_conflict", detail: "taken" });
    expect(await screen.findByRole("status")).toHaveTextContent("这个组合已被其他应用占用");
    expect(screen.queryByRole("button", { name: "正在录入快捷键" })).not.toBeInTheDocument();
    expect(elsewhere).toHaveFocus();
  });
});
