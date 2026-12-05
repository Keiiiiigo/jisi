import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
const { invoke } = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke }));
import { QuickCapture } from "../../src/features/capture/quick-capture";
import { requestProtectedLeave } from "../../src/features/editing/leave-protection";
describe("durable quick capture", () => {
  beforeEach(() => invoke.mockReset());
  it("restores one draft and commits the frozen identity once", async () => {
    invoke.mockImplementation(async (command: string) =>
      command === "get_capture_draft"
        ? {
            captureId: "30000000-0000-4000-8000-000000000001",
            captureType: "idea",
            text: "恢复的想法",
            saveState: "editing",
            pendingOperationId: null,
            version: 2,
          }
        : command === "commit_capture"
          ? { targetId: "x" }
          : {},
    );
    render(<QuickCapture storeGeneration="40000000-0000-4000-8000-000000000001" />);
    expect(await screen.findByDisplayValue("恢复的想法")).toBeVisible();
    expect(screen.getByRole("button", { name: "想法" })).toHaveAttribute("aria-pressed", "true");
    fireEvent.submit(screen.getByRole("form", { name: "快速记录" }));
    await waitFor(() =>
      expect(invoke).toHaveBeenCalledWith(
        "commit_capture",
        expect.objectContaining({
          args: expect.objectContaining({
            captureId: "30000000-0000-4000-8000-000000000001",
            version: 2,
            captureType: "idea",
            text: "恢复的想法",
          }),
        }),
      ),
    );
    expect(await screen.findByText("想法已收进收件箱")).toBeVisible();
  });
  it("IME composing Enter does not submit", async () => {
    invoke.mockResolvedValue(null);
    render(<QuickCapture storeGeneration="g" />);
    const input = await screen.findByLabelText("快速记录内容");
    fireEvent.change(input, { target: { value: "输入中" } });
    fireEvent.keyDown(input, { key: "Enter", isComposing: true });
    expect(invoke.mock.calls.some(([name]) => name === "commit_capture")).toBe(false);
  });
});
describe("quick capture real controls", () => {
  beforeEach(() => invoke.mockReset());
  it("clicking the visible save button commits a task", async () => {
    invoke.mockImplementation(async (command: string) =>
      command === "get_capture_draft" ? null : command === "commit_capture" ? { targetId: "task" } : {},
    );
    render(<QuickCapture storeGeneration="g" />);
    fireEvent.change(await screen.findByLabelText("快速记录内容"), { target: { value: "点击保存任务" } });
    fireEvent.click(screen.getByRole("button", { name: "保存" }));
    await waitFor(() => expect(invoke.mock.calls.some(([name]) => name === "commit_capture")).toBe(true));
    expect(await screen.findByText("任务已创建")).toBeVisible();
  });
  it("Enter on the input commits the selected idea type", async () => {
    invoke.mockImplementation(async (command: string) =>
      command === "get_capture_draft" ? null : command === "commit_capture" ? { targetId: "idea" } : {},
    );
    render(<QuickCapture storeGeneration="g" />);
    fireEvent.click(await screen.findByRole("button", { name: "想法" }));
    const input = screen.getByLabelText("快速记录内容");
    fireEvent.change(input, { target: { value: "Enter 保存想法" } });
    fireEvent.keyDown(input, { key: "Enter", code: "Enter" });
    await waitFor(() =>
      expect(invoke).toHaveBeenCalledWith(
        "commit_capture",
        expect.objectContaining({ args: expect.objectContaining({ captureType: "idea", text: "Enter 保存想法" }) }),
      ),
    );
    expect(await screen.findByText("想法已收进收件箱")).toBeVisible();
  });
});

describe("quick capture screenshot paste", () => {
  beforeEach(() => {
    invoke.mockReset();
    localStorage.clear();
    vi.stubGlobal("createImageBitmap", vi.fn().mockResolvedValue({ width: 640, height: 480, close: vi.fn() }));
    vi.spyOn(URL, "createObjectURL").mockReturnValue("blob:quick-capture");
    vi.spyOn(URL, "revokeObjectURL").mockImplementation(() => {});
  });
  afterEach(() => {
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
  });
  it("pastes an image-only idea and binds the uploaded descriptor to the reliable commit", async () => {
    const uploaded = {
      assetDigest: "a".repeat(64),
      objectKey: `${"a".repeat(64)}.png`,
      mimeType: "image/png",
      byteLength: 12,
      width: 640,
      height: 480,
    };
    invoke.mockImplementation(async (command: string) =>
      command === "get_capture_draft"
        ? null
        : command === "upload_idea_image_v1"
          ? uploaded
          : command === "commit_capture"
            ? { targetId: "idea" }
            : command === "acquire_capture_slot"
              ? { acquired: true }
              : {},
    );
    const file = new File([new Uint8Array([137, 80, 78, 71, 13, 10, 26, 10, 1, 2, 3, 4])], "shot.png", {
      type: "image/png",
    });
    Object.defineProperty(file, "arrayBuffer", {
      value: async () => new Uint8Array([137, 80, 78, 71, 13, 10, 26, 10, 1, 2, 3, 4]).buffer,
    });
    render(<QuickCapture storeGeneration="g" />);
    const input = await screen.findByLabelText("快速记录内容");
    fireEvent.paste(input, { clipboardData: { items: [{ kind: "file", type: "image/png", getAsFile: () => file }] } });
    expect(await screen.findByAltText("待保存截图")).toBeVisible();
    expect(screen.getByRole("button", { name: "想法" })).toHaveAttribute("aria-pressed", "true");
    fireEvent.click(screen.getByRole("button", { name: "保存" }));
    await waitFor(() =>
      expect(invoke).toHaveBeenCalledWith(
        "upload_idea_image_v1",
        expect.objectContaining({
          request: expect.objectContaining({ mimeType: "image/png", width: 640, height: 480 }),
        }),
      ),
    );
    await waitFor(() =>
      expect(invoke).toHaveBeenCalledWith(
        "commit_capture",
        expect.objectContaining({
          args: expect.objectContaining({
            captureType: "idea",
            image: uploaded,
            attachmentId: expect.any(String),
            text: expect.stringMatching(/^截图 /),
          }),
        }),
      ),
    );
    expect(await screen.findByText("想法已收进收件箱")).toBeVisible();
  });
});

describe("v1.1 capture executable oracles", () => {
  beforeEach(() => {
    invoke.mockReset();
    localStorage.clear();
    vi.useRealTimers();
  });
  afterEach(() => vi.restoreAllMocks());
  it("C01 journal write failure dispatches zero commit, releases the preparatory lease and preserves input", async () => {
    invoke.mockImplementation(async (command: string) =>
      command === "get_capture_draft" ? null : command === "acquire_capture_slot" ? { acquired: true } : {},
    );
    vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new Error("quota");
    });
    render(<QuickCapture storeGeneration="g" />);
    const input = await screen.findByLabelText("快速记录内容");
    fireEvent.change(input, { target: { value: "不能丢的正文" } });
    fireEvent.click(screen.getByRole("button", { name: "保存" }));
    await waitFor(() => expect(screen.getByRole("status")).toHaveTextContent("尚未提交：quota；输入仍保留，可重试"));
    expect(invoke.mock.calls.some(([name]) => name === "commit_capture")).toBe(false);
    expect(invoke.mock.calls.some(([name]) => name === "release_capture_slot")).toBe(true);
    expect(input).toHaveValue("不能丢的正文");
  });
  it("C07 committed result with refresh failure never dispatches a second commit", async () => {
    invoke.mockImplementation(async (command: string) =>
      command === "get_capture_draft"
        ? null
        : command === "acquire_capture_slot"
          ? { acquired: true }
          : command === "commit_capture"
            ? { targetId: "task" }
            : {},
    );
    render(<QuickCapture storeGeneration="g" onCommitted={() => Promise.reject(new Error("refresh"))} />);
    fireEvent.change(await screen.findByLabelText("快速记录内容"), { target: { value: "已提交但刷新失败" } });
    fireEvent.click(screen.getByRole("button", { name: "保存" }));
    expect(await screen.findByText("已提交，列表同步待重试")).toBeVisible();
    expect(invoke.mock.calls.filter(([name]) => name === "commit_capture")).toHaveLength(1);
  });
  it("C08 E02 result_unknown keeps metadata-only journal and renews without release", async () => {
    let renew: (() => void) | undefined;
    vi.spyOn(window, "setInterval").mockImplementation((handler) => {
      renew = handler as () => void;
      return 1;
    });
    invoke.mockImplementation(async (command: string) =>
      command === "get_capture_draft"
        ? null
        : command === "acquire_capture_slot"
          ? { acquired: true }
          : command === "commit_capture"
            ? Promise.reject({ code: "storage_unavailable", detail: "unknown" })
            : {},
    );
    render(<QuickCapture storeGeneration="g" />);
    const input = await screen.findByLabelText("快速记录内容");
    fireEvent.change(input, { target: { value: "敏感正文不得进journal" } });
    fireEvent.click(screen.getByRole("button", { name: "保存" }));
    await waitFor(() => expect(screen.getByRole("status")).toHaveTextContent("持续续租"));
    const stored = Array.from({ length: localStorage.length }, (_, i) =>
      localStorage.getItem(localStorage.key(i)!),
    ).join("");
    expect(stored).not.toContain("敏感正文不得进journal");
    expect(invoke.mock.calls.some(([name]) => name === "release_capture_slot")).toBe(false);
    renew?.();
    await waitFor(() => expect(invoke.mock.calls.some(([name]) => name === "renew_capture_slot")).toBe(true));
  });
});

describe("G1b quick capture reliability", () => {
  beforeEach(() => {
    invoke.mockReset();
    localStorage.clear();
    vi.useRealTimers();
  });
  afterEach(() => vi.restoreAllMocks());
  it("same tick Enter 与点击只派发一个 commit", async () => {
    let resolveCommit!: (value: unknown) => void;
    let current: any = null;
    invoke.mockImplementation(async (command: string, args: any) => {
      if (command === "get_capture_draft") return current;
      if (command === "save_capture_draft") {
        current = {
          captureId: args.args.captureId,
          captureType: args.args.captureType,
          text: args.args.text,
          saveState: "editing",
          pendingOperationId: null,
          version: (current?.version ?? 0) + 1,
        };
        return {};
      }
      if (command === "acquire_capture_slot") return { acquired: true };
      if (command === "commit_capture")
        return new Promise((resolve) => {
          resolveCommit = resolve;
        });
      return {};
    });
    render(<QuickCapture storeGeneration="g" />);
    const input = await screen.findByLabelText("快速记录内容");
    fireEvent.change(input, { target: { value: "同tick只写一次" } });
    const button = screen.getByRole("button", { name: "保存" });
    fireEvent.click(button);
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() => expect(invoke.mock.calls.filter(([name]) => name === "commit_capture")).toHaveLength(1));
    current = null;
    resolveCommit({ targetId: "x" });
    await screen.findByText("任务已创建");
  });
  it("提交中的 S1 输入不被旧回包清空并轮换到 nextCaptureId", async () => {
    let resolveCommit!: (value: unknown) => void;
    let current: any = null;
    let nextId = "";
    invoke.mockImplementation(async (command: string, args: any) => {
      if (command === "get_capture_draft") return current;
      if (command === "save_capture_draft") {
        current = {
          captureId: args.args.captureId,
          captureType: args.args.captureType,
          text: args.args.text,
          saveState: current?.saveState ?? "editing",
          pendingOperationId: current?.pendingOperationId ?? null,
          version: (current?.version ?? 0) + 1,
        };
        return {};
      }
      if (command === "acquire_capture_slot") return { acquired: true };
      if (command === "commit_capture") {
        nextId = args.args.nextCaptureId;
        current = { ...current, saveState: "pending", pendingOperationId: args.args.context.operationId };
        return new Promise((resolve) => {
          resolveCommit = resolve;
        });
      }
      return {};
    });
    render(<QuickCapture storeGeneration="g" />);
    const input = await screen.findByLabelText("快速记录内容");
    fireEvent.change(input, { target: { value: "S0" } });
    fireEvent.click(screen.getByRole("button", { name: "保存" }));
    await waitFor(() => expect(invoke.mock.calls.some(([name]) => name === "commit_capture")).toBe(true));
    fireEvent.change(input, { target: { value: "S1仍保留" } });
    await waitFor(() => expect(invoke.mock.calls.filter(([name]) => name === "save_capture_draft")).toHaveLength(2), {
      timeout: 1200,
    });
    current = {
      captureId: nextId,
      captureType: "task",
      text: "S1仍保留",
      saveState: "editing",
      pendingOperationId: null,
      version: 1,
    };
    resolveCommit({ targetId: "x" });
    await waitFor(() => expect(input).toHaveValue("S1仍保留"));
    expect(invoke.mock.calls.filter(([name]) => name === "commit_capture")).toHaveLength(1);
  });
  it("提交中的新截图不被旧 ACK 清除并绑定轮换后的草稿", async () => {
    vi.stubGlobal("createImageBitmap", vi.fn().mockResolvedValue({ width: 10, height: 10, close: vi.fn() }));
    vi.spyOn(URL, "createObjectURL").mockReturnValue("blob:later-image");
    vi.spyOn(URL, "revokeObjectURL").mockImplementation(() => {});
    const first = {
      assetDigest: "a".repeat(64),
      objectKey: `${"a".repeat(64)}.png`,
      mimeType: "image/png",
      byteLength: 3,
      width: 10,
      height: 10,
    };
    const second = { ...first, assetDigest: "b".repeat(64), objectKey: `${"b".repeat(64)}.png` };
    let uploadCount = 0;
    let resolveCommit!: (value: unknown) => void;
    let current: any = null;
    let nextId = "";
    invoke.mockImplementation(async (command: string, args: any) => {
      if (command === "get_capture_draft") return current;
      if (command === "save_capture_draft") {
        current = {
          captureId: args.args.captureId,
          captureType: args.args.captureType,
          text: args.args.text,
          saveState: "editing",
          pendingOperationId: null,
          version: (current?.version ?? 0) + 1,
        };
        return {};
      }
      if (command === "upload_idea_image_v1") return ++uploadCount === 1 ? first : second;
      if (command === "acquire_capture_slot") return { acquired: true };
      if (command === "commit_capture") {
        nextId = args.args.nextCaptureId;
        return new Promise((resolve) => {
          resolveCommit = resolve;
        });
      }
      return {};
    });
    const file = () => {
      const value = new File([new Uint8Array([1, 2, 3])], "x.png", { type: "image/png" });
      Object.defineProperty(value, "arrayBuffer", { value: async () => new Uint8Array([1, 2, 3]).buffer });
      return value;
    };
    render(<QuickCapture storeGeneration="g" />);
    const input = await screen.findByLabelText("快速记录内容");
    fireEvent.change(input, { target: { value: "带图S0" } });
    fireEvent.paste(input, { clipboardData: { items: [{ kind: "file", type: "image/png", getAsFile: file }] } });
    await screen.findByText("截图已保存到本机待提交区");
    fireEvent.click(screen.getByRole("button", { name: "保存" }));
    await waitFor(() => expect(invoke.mock.calls.some(([name]) => name === "commit_capture")).toBe(true));
    fireEvent.paste(input, { clipboardData: { items: [{ kind: "file", type: "image/png", getAsFile: file }] } });
    await waitFor(() => expect(uploadCount).toBe(2));
    current = {
      captureId: nextId,
      captureType: "idea",
      text: "带图S0",
      saveState: "editing",
      pendingOperationId: null,
      version: 1,
    };
    resolveCommit({ targetId: "x" });
    await waitFor(() => expect(localStorage.getItem("jisi.capture.image.v1.g.default")).toContain(second.assetDigest));
    expect(screen.getByAltText("待保存截图")).toBeVisible();
  });
  it("prepared+S1 重启从权威 pending 读取 S0 并沿原 binding 恢复", async () => {
    const captureId = "30000000-0000-4000-8000-000000000011",
      operationId = "30000000-0000-4000-8000-000000000012",
      targetId = "30000000-0000-4000-8000-000000000013",
      nextId = "30000000-0000-4000-8000-000000000014";
    const bytes = new TextEncoder().encode(JSON.stringify({ type: "task", text: "冻结S0" }));
    const digest = Array.from(new Uint8Array(await crypto.subtle.digest("SHA-256", bytes)), (x) =>
      x.toString(16).padStart(2, "0"),
    ).join("");
    localStorage.setItem(
      `jisi.recovery.v1.${operationId}`,
      JSON.stringify({
        version: 1,
        journalRevision: 1,
        operationId,
        storeGeneration: "g",
        capability: "capture.commit",
        binding: {
          captureId,
          version: 1,
          captureType: "task",
          payloadHash: digest,
          targetId,
          nextCaptureId: nextId,
          image: null,
          attachmentId: null,
        },
        state: "prepared",
        updatedAt: new Date().toISOString(),
      }),
    );
    let current: any = {
      captureId,
      captureType: "idea",
      text: "续写S1",
      saveState: "pending",
      pendingOperationId: operationId,
      version: 2,
    };
    invoke.mockImplementation(async (command: string, args: any) => {
      if (command === "get_capture_draft") return current;
      if (command === "get_business_operation") return { outcome: "prepared" };
      if (command === "get_capture_pending_v1")
        return {
          storeGeneration: "g",
          captureId,
          operationId,
          captureType: "task",
          text: "冻结S0",
          payloadHash: digest,
          currentDraftVersion: 2,
        };
      if (command === "acquire_capture_slot") return { acquired: true };
      if (command === "commit_capture") {
        expect(args.args).toEqual(
          expect.objectContaining({
            captureId,
            version: 1,
            captureType: "task",
            text: "冻结S0",
            targetId,
            nextCaptureId: nextId,
            context: expect.objectContaining({ operationId }),
          }),
        );
        current = {
          captureId: nextId,
          captureType: "idea",
          text: "续写S1",
          saveState: "editing",
          pendingOperationId: null,
          version: 1,
        };
        return { targetId };
      }
      return {};
    });
    render(<QuickCapture storeGeneration="g" />);
    expect(await screen.findByDisplayValue("续写S1")).toBeVisible();
    await waitFor(() => expect(invoke.mock.calls.filter(([name]) => name === "commit_capture")).toHaveLength(1));
    expect(localStorage.getItem(`jisi.recovery.v1.${operationId}`)).toBeNull();
    expect(screen.getByLabelText("快速记录内容")).toHaveValue("续写S1");
  });
  it("lease loser 零 commit 且本地输入保留", async () => {
    invoke.mockImplementation(async (command: string) =>
      command === "get_capture_draft" ? null : command === "acquire_capture_slot" ? { acquired: false } : {},
    );
    render(<QuickCapture storeGeneration="g" />);
    const input = await screen.findByLabelText("快速记录内容");
    fireEvent.change(input, { target: { value: "输家也不能丢" } });
    fireEvent.click(screen.getByRole("button", { name: "保存" }));
    expect(await screen.findByText(/另一个快速记录窗口正在提交/)).toBeVisible();
    expect(input).toHaveValue("输家也不能丢");
    expect(invoke.mock.calls.some(([name]) => name === "commit_capture")).toBe(false);
  });
  it("图片上传失败参加统一离开保护，显式移除后文字仍在", async () => {
    vi.stubGlobal("createImageBitmap", vi.fn().mockResolvedValue({ width: 10, height: 10, close: vi.fn() }));
    invoke.mockImplementation(async (command: string) =>
      command === "get_capture_draft"
        ? null
        : command === "upload_idea_image_v1"
          ? Promise.reject({ code: "storage_unavailable", detail: "附件失败" })
          : {},
    );
    const bytes = new Uint8Array([1, 2, 3]);
    const file = new File([bytes], "x.png", { type: "image/png" });
    Object.defineProperty(file, "arrayBuffer", { value: async () => bytes.buffer });
    render(<QuickCapture storeGeneration="g" compact />);
    const input = await screen.findByLabelText("快速记录内容");
    fireEvent.change(input, { target: { value: "文字保留" } });
    fireEvent.paste(input, { clipboardData: { items: [{ kind: "file", type: "image/png", getAsFile: () => file }] } });
    expect(await screen.findByRole("button", { name: "重试截图" })).toBeVisible();
    const leave = vi.fn();
    expect(requestProtectedLeave(leave, "close")).toBe(true);
    await waitFor(() => expect(leave).not.toHaveBeenCalled());
    fireEvent.click(screen.getByRole("button", { name: "移除截图" }));
    expect(input).toHaveValue("文字保留");
  });
  it("共享草稿读回之前输入框只读，读回后显示原草稿和原类型，不会被新页面的默认类型覆盖", async () => {
    let resolveDraft!: (value: unknown) => void;
    const lease = (value: { leaseId: string }) =>
      Promise.resolve({ acquired: true, leaseId: value.leaseId, leaseVersion: 1, expiresInMs: 30_000 });
    const client = {
      getDraft: vi.fn(() => new Promise((resolve) => (resolveDraft = resolve))),
      getPending: vi.fn(async () => null),
      saveDraft: vi.fn(async () => undefined),
      commit: vi.fn(async () => ({ targetId: "target" })),
      uploadIdeaImage: vi.fn(),
      operation: vi.fn(async () => null),
      acquireSlot: vi.fn(lease),
      renewSlot: vi.fn(lease),
      releaseSlot: vi.fn(async () => true),
    };
    render(<QuickCapture storeGeneration="g" client={client as never} defaultKind="idea" />);
    const input = screen.getByLabelText("快速记录内容");
    expect(input).toHaveAttribute("readonly");
    await act(async () =>
      resolveDraft({
        captureId: "home",
        captureType: "task",
        text: "首页写了一半",
        saveState: "editing",
        pendingOperationId: null,
        version: 2,
      }),
    );
    await waitFor(() => expect(input).not.toHaveAttribute("readonly"));
    expect(input).toHaveValue("首页写了一半");
    expect(screen.getByRole("button", { name: "任务" })).toHaveAttribute("aria-pressed", "true");
    expect(client.saveDraft).not.toHaveBeenCalled();
  });

  it("草稿读回期间粘贴的文字不被吞掉，读回后接在草稿后面", async () => {
    let resolveDraft!: (value: unknown) => void;
    const lease = (value: { leaseId: string }) =>
      Promise.resolve({ acquired: true, leaseId: value.leaseId, leaseVersion: 1, expiresInMs: 30_000 });
    const client = {
      getDraft: vi.fn(() => new Promise((resolve) => (resolveDraft = resolve))),
      getPending: vi.fn(async () => null),
      saveDraft: vi.fn(async () => undefined),
      commit: vi.fn(async () => ({ targetId: "target" })),
      uploadIdeaImage: vi.fn(),
      operation: vi.fn(async () => null),
      acquireSlot: vi.fn(lease),
      renewSlot: vi.fn(lease),
      releaseSlot: vi.fn(async () => true),
    };
    render(<QuickCapture storeGeneration="g" client={client as never} />);
    const input = screen.getByLabelText("快速记录内容");
    fireEvent.paste(input, { clipboardData: { items: [], getData: () => "粘贴的内容" } });
    await act(async () =>
      resolveDraft({
        captureId: "home",
        captureType: "task",
        text: "原草稿",
        saveState: "editing",
        pendingOperationId: null,
        version: 2,
      }),
    );
    await waitFor(() => expect(input).toHaveValue("原草稿粘贴的内容"));
    await waitFor(() => expect(client.saveDraft).toHaveBeenCalledWith("g", "home", 2, "task", "原草稿粘贴的内容"));
  });

  it("首次读取失败保留输入，重试先取得旧基线再沿旧 captureId CAS", async () => {
    let rejectInitial!: (reason: unknown) => void;
    const initial = new Promise<null>((_, reject) => {
      rejectInitial = reject;
    });
    let reads = 0;
    const saveDraft = vi.fn(async () => undefined);
    const lease = (value: { leaseId: string }) =>
      Promise.resolve({ acquired: true, leaseId: value.leaseId, leaseVersion: 1, expiresInMs: 30_000 });
    const client = {
      getDraft: vi.fn(async () => {
        reads += 1;
        if (reads === 1) return initial;
        return {
          captureId: "baseline",
          captureType: "task" as const,
          text: "旧草稿",
          saveState: "editing",
          pendingOperationId: null,
          version: 4,
        };
      }),
      getPending: vi.fn(async () => null),
      saveDraft,
      commit: vi.fn(async () => ({ targetId: "target" })),
      uploadIdeaImage: vi.fn(),
      operation: vi.fn(async () => null),
      acquireSlot: vi.fn(lease),
      renewSlot: vi.fn(lease),
      releaseSlot: vi.fn(async () => true),
    };
    render(<QuickCapture storeGeneration="g" client={client} />);
    const input = screen.getByLabelText("快速记录内容");
    fireEvent.change(input, { target: { value: "加载失败也不能丢" } });
    rejectInitial({ code: "storage_unavailable", detail: "read failed" });
    expect(await screen.findByText(/权威草稿读取失败|草稿或待对账记录暂时不可用/)).toBeVisible();
    expect(input).toHaveValue("加载失败也不能丢");
    expect(saveDraft).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "保存" }));
    await waitFor(() => expect(saveDraft).toHaveBeenCalledWith("g", "baseline", 4, "task", "加载失败也不能丢"));
    expect(client.commit).toHaveBeenCalledTimes(1);
  });
  it("committed 后同步失败保留 sync_pending，重开沿原 operation 收据收口且零重复 commit", async () => {
    let reads = 0;
    let current: any = null;
    const operationIdRef = { value: "" };
    const lease = (value: { leaseId: string }) =>
      Promise.resolve({ acquired: true, leaseId: value.leaseId, leaseVersion: 1, expiresInMs: 30_000 });
    const client = {
      getDraft: vi.fn(async () => {
        reads += 1;
        if (reads === 2) throw { code: "storage_unavailable", detail: "sync failed" };
        return current;
      }),
      getPending: vi.fn(async () => null),
      saveDraft: vi.fn(
        async (
          _g: string,
          captureId: string,
          _version: number | null,
          captureType: "task" | "idea" | null,
          text: string,
        ) => {
          current = { captureId, captureType, text, saveState: "editing", pendingOperationId: null, version: 1 };
        },
      ),
      commit: vi.fn(async (...args: unknown[]) => {
        const binding = args[2] as { operationId: string };
        operationIdRef.value = binding.operationId;
        current = null;
        return { targetId: "target" };
      }),
      uploadIdeaImage: vi.fn(),
      operation: vi.fn(async (operationId: string) =>
        operationId === operationIdRef.value
          ? { operationId, outcome: "committed" as const, commitSeq: 1, errorCode: null, resultCanonical: null }
          : null,
      ),
      acquireSlot: vi.fn(lease),
      renewSlot: vi.fn(lease),
      releaseSlot: vi.fn(async () => true),
    };
    const first = render(<QuickCapture storeGeneration="g" client={client} />);
    const input = await screen.findByLabelText("快速记录内容");
    fireEvent.change(input, { target: { value: "已提交一次" } });
    fireEvent.click(screen.getByRole("button", { name: "保存" }));
    expect(await screen.findByText(/主记录已提交，草稿同步待恢复/)).toBeVisible();
    const raw = localStorage.getItem(`jisi.recovery.v1.${operationIdRef.value}`);
    expect(raw).toContain('"state":"sync_pending"');
    expect(raw).not.toContain("已提交一次");
    first.unmount();
    render(<QuickCapture storeGeneration="g" client={client} />);
    await waitFor(() => expect(localStorage.getItem(`jisi.recovery.v1.${operationIdRef.value}`)).toBeNull());
    expect(client.commit).toHaveBeenCalledTimes(1);
    expect(client.operation).toHaveBeenCalledWith(operationIdRef.value);
  });
  it("committed 后 lease release 失败仍显示已提交且不产生第二次 commit", async () => {
    let current: any = null;
    const lease = (value: { leaseId: string }) =>
      Promise.resolve({ acquired: true, leaseId: value.leaseId, leaseVersion: 1, expiresInMs: 30_000 });
    const client = {
      getDraft: vi.fn(async () => current),
      getPending: vi.fn(async () => null),
      saveDraft: vi.fn(
        async (
          _g: string,
          captureId: string,
          _version: number | null,
          captureType: "task" | "idea" | null,
          text: string,
        ) => {
          current = { captureId, captureType, text, saveState: "editing", pendingOperationId: null, version: 1 };
        },
      ),
      commit: vi.fn(async () => {
        current = null;
        return { targetId: "target" };
      }),
      uploadIdeaImage: vi.fn(),
      operation: vi.fn(async () => null),
      acquireSlot: vi.fn(lease),
      renewSlot: vi.fn(lease),
      releaseSlot: vi.fn(async () => {
        throw { code: "storage_unavailable", detail: "release failed" };
      }),
    };
    render(<QuickCapture storeGeneration="g" client={client} />);
    fireEvent.change(await screen.findByLabelText("快速记录内容"), { target: { value: "只提交一次" } });
    fireEvent.click(screen.getByRole("button", { name: "保存" }));
    expect(await screen.findByText(/主记录已提交；临时提交锁清理未确认/)).toBeVisible();
    expect(client.commit).toHaveBeenCalledTimes(1);
    expect(localStorage.length).toBe(0);
  });
});
