import { fireEvent, render, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { registerLeaveProtection } from "../../src/features/editing/leave-protection";

const bridge = vi.hoisted(() => ({ hide: vi.fn() }));
vi.mock("@tauri-apps/api/window", () => ({ getCurrentWindow: () => ({ label: "capture", hide: bridge.hide }) }));
vi.mock("../../src/features/home/workbench-client", () => ({
  tauriWorkbenchClient: { bootstrap: vi.fn(async () => ({ storeGeneration: "g" })) },
}));
vi.mock("../../src/features/capture/quick-capture", () => ({ QuickCapture: () => <form aria-label="快速记录" /> }));
import { CaptureWindowPage } from "../../src/features/capture/capture-window-page";

describe("capture window leave protection", () => {
  let unregister = () => {};
  beforeEach(() => bridge.hide.mockReset());
  afterEach(() => unregister());

  it("Escape 等待当前窗口所有草稿 owner 批准后才隐藏", async () => {
    const request = vi.fn();
    unregister = registerLeaveProtection({ id: "capture-owner", shouldProtect: () => true, request });
    render(<CaptureWindowPage />);
    fireEvent.keyDown(window, { key: "Escape" });
    expect(bridge.hide).not.toHaveBeenCalled();
    expect(request).toHaveBeenCalledWith(expect.any(Function), "close");
    request.mock.calls[0][0]();
    await waitFor(() => expect(bridge.hide).toHaveBeenCalledTimes(1));
  });
});
