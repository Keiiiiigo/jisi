import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import type { ComponentProps } from "react";
import { beforeEach, describe, expect, it, vi } from "vitest";

import { QuickCapture } from "../../src/features/capture/quick-capture";
import type { CaptureDraft, CaptureLeaseRequest } from "../../src/features/capture/capture-client";
import { requestProtectedLeave } from "../../src/features/editing/leave-protection";

type Client = NonNullable<ComponentProps<typeof QuickCapture>["client"]>;

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((done) => {
    resolve = done;
  });
  return { promise, resolve };
}

const lease = async (request: CaptureLeaseRequest) => ({
  acquired: true,
  leaseId: request.leaseId,
  leaseVersion: 1,
  expiresInMs: 30_000,
});

describe("G1b-1 R3 authority-baseline leave matrix", () => {
  beforeEach(() => localStorage.clear());

  it("waits for the initial authority read and the local revision CAS before leaving", async () => {
    const initial = deferred<CaptureDraft | null>();
    const localSave = deferred<void>();
    const saveDraft = vi.fn(
      async (
        _generation: string,
        _captureId: string,
        _version: number | null,
        _type: "task" | "idea" | null,
        text: string,
      ) => {
        if (text === "加载期间的新输入") await localSave.promise;
      },
    );
    const client: Client = {
      getDraft: vi.fn(() => initial.promise),
      getPending: vi.fn(async () => null),
      saveDraft,
      commit: vi.fn(async () => ({ targetId: "unused" })),
      uploadIdeaImage: vi.fn(),
      operation: vi.fn(async () => null),
      acquireSlot: vi.fn(lease),
      renewSlot: vi.fn(lease),
      releaseSlot: vi.fn(async () => true),
    };

    render(<QuickCapture storeGeneration="generation" client={client} />);
    fireEvent.change(screen.getByLabelText("快速记录内容"), { target: { value: "加载期间的新输入" } });
    const continueLeave = vi.fn();
    expect(requestProtectedLeave(continueLeave, "close")).toBe(true);

    initial.resolve({
      captureId: "existing-capture",
      captureType: "task",
      text: "旧权威草稿",
      saveState: "editing",
      pendingOperationId: null,
      version: 7,
    });
    await waitFor(() =>
      expect(saveDraft).toHaveBeenCalledWith("generation", "existing-capture", 7, "task", "加载期间的新输入"),
    );
    expect(continueLeave).not.toHaveBeenCalled();
    localSave.resolve();
    await waitFor(() => expect(continueLeave).toHaveBeenCalledTimes(1));
    expect(screen.getByLabelText("快速记录内容")).toHaveValue("加载期间的新输入");
  });

  it("keeps a loading-time type choice when restoring an old image descriptor", async () => {
    const initial = deferred<CaptureDraft | null>();
    const descriptor = {
      assetDigest: "a".repeat(64),
      objectKey: `${"a".repeat(64)}.png`,
      mimeType: "image/png" as const,
      byteLength: 3,
      width: 10,
      height: 10,
    };
    localStorage.setItem(
      "jisi.capture.image.v1.generation.default",
      JSON.stringify({ version: 1, storeGeneration: "generation", captureId: "existing-capture", descriptor }),
    );
    const client: Client = {
      getDraft: vi.fn(() => initial.promise),
      getPending: vi.fn(async () => null),
      saveDraft: vi.fn(async () => undefined),
      commit: vi.fn(async () => ({ targetId: "unused" })),
      uploadIdeaImage: vi.fn(),
      operation: vi.fn(async () => null),
      acquireSlot: vi.fn(lease),
      renewSlot: vi.fn(lease),
      releaseSlot: vi.fn(async () => true),
    };
    render(<QuickCapture storeGeneration="generation" client={client} />);
    fireEvent.click(screen.getByRole("button", { name: "任务" }));
    initial.resolve({
      captureId: "existing-capture",
      captureType: "idea",
      text: "旧权威草稿",
      saveState: "editing",
      pendingOperationId: null,
      version: 4,
    });
    await screen.findByRole("img", { name: "待提交截图预览不可用" });
    expect(screen.getByRole("button", { name: "任务" })).toHaveAttribute("aria-pressed", "true");
    fireEvent.click(screen.getByRole("button", { name: "保存" }));
    expect(await screen.findByText(/旧待提交截图与当前任务类型冲突/)).toBeVisible();
    expect(client.commit).not.toHaveBeenCalled();
  });

  it("waits for a dispatched commit and persists an in-flight S1 before leaving once", async () => {
    const committed = deferred<{ targetId: string }>();
    let current: CaptureDraft | null = null;
    let nextCaptureId = "";
    const saveDraft = vi.fn(
      async (
        _generation: string,
        captureId: string,
        expectedVersion: number | null,
        captureType: "task" | "idea" | null,
        text: string,
      ) => {
        current = {
          captureId,
          captureType,
          text,
          saveState: "editing",
          pendingOperationId: null,
          version: (expectedVersion ?? 0) + 1,
        };
      },
    );
    const commit = vi.fn(
      async (
        _generation: string,
        _draft: CaptureDraft,
        binding?: { operationId: string; targetId: string; nextCaptureId: string },
      ) => {
        nextCaptureId = binding?.nextCaptureId ?? "";
        return committed.promise;
      },
    );
    const client: Client = {
      getDraft: vi.fn(async () => current),
      getPending: vi.fn(async () => null),
      saveDraft,
      commit,
      uploadIdeaImage: vi.fn(),
      operation: vi.fn(async () => null),
      acquireSlot: vi.fn(lease),
      renewSlot: vi.fn(lease),
      releaseSlot: vi.fn(async () => true),
    };

    render(<QuickCapture storeGeneration="generation" client={client} />);
    const input = await screen.findByLabelText("快速记录内容");
    fireEvent.change(input, { target: { value: "冻结 S0" } });
    fireEvent.click(screen.getByRole("button", { name: "保存" }));
    await waitFor(() => expect(commit).toHaveBeenCalledTimes(1));

    const continueLeave = vi.fn();
    expect(requestProtectedLeave(continueLeave, "close")).toBe(true);
    fireEvent.change(input, { target: { value: "提交期间 S1" } });
    await waitFor(() => expect(saveDraft.mock.calls.some((call) => call[4] === "提交期间 S1")).toBe(true));
    expect(continueLeave).not.toHaveBeenCalled();

    current = {
      captureId: nextCaptureId,
      captureType: "task",
      text: "提交期间 S1",
      saveState: "editing",
      pendingOperationId: null,
      version: 1,
    };
    committed.resolve({ targetId: "one-target" });
    await waitFor(() => expect(continueLeave).toHaveBeenCalledTimes(1));
    expect(commit).toHaveBeenCalledTimes(1);
    expect(input).toHaveValue("提交期间 S1");
  });
});
