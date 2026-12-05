import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ConnectedHomePage } from "../../src/features/home/connected-home-page";
import {
  tauriWorkbenchClient,
  type LifecycleTasks,
  type PersistedTask,
  type WorkbenchClient,
} from "../../src/features/home/workbench-client";
import type { CaptureDraft } from "../../src/features/capture/capture-client";
const bridge = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: bridge.invoke }));
const task: PersistedTask = {
  id: "03000000-0000-4000-8000-000000000001",
  title: "独立合成任务",
  status: "completed",
  priority: "normal",
  timePlan: { kind: "unscheduled", date: null },
  nextAction: null,
  projectId: null,
  areaId: null,
  taskTypeId: null,
  version: 1,
  repairFields: [],
  createdAt: "2026-09-22T00:00:00Z",
};
const result = (title: string): LifecycleTasks => ({
  readBoundary: 1,
  total: 1,
  tasks: [{ task: { ...task, title }, lifecycleAt: null }],
});
function clientFixture(): WorkbenchClient {
  return {
    ...tauriWorkbenchClient,
    bootstrap: vi.fn(async () => ({
      storeGeneration: "generation",
      references: { projects: [], areas: [], taskTypes: [], readBoundary: 1 },
      home: { readBoundary: 1, groups: [] },
    })),
    queryTasksByLifecycle: vi.fn(async () => result("默认终态任务")),
  };
}
beforeEach(() => {
  localStorage.clear();
  bridge.invoke.mockReset();
  bridge.invoke.mockResolvedValue(null);
});
afterEach(() => cleanup());

describe("lifecycle review — production components with synthetic authority", () => {
  it("immediate tab switch persists capture and remount reads exactly that durable draft without committing a task", async () => {
    let durable: CaptureDraft | null = null;
    bridge.invoke.mockImplementation(
      async (
        command: string,
        input: {
          args: { captureId: string; captureType: "task" | "idea"; text: string; expectedVersion: number | null };
        },
      ) => {
        if (command === "get_capture_draft") return durable;
        if (command === "save_capture_draft") {
          const { captureId, captureType, text, expectedVersion } = input.args;
          durable = {
            captureId,
            captureType,
            text,
            version: (expectedVersion ?? 0) + 1,
            saveState: "editing",
            pendingOperationId: null,
          };
          return null;
        }
        throw new Error(`unexpected write: ${command}`);
      },
    );
    render(<ConnectedHomePage client={clientFixture()} />);
    const input = await screen.findByLabelText("快速记录内容");
    fireEvent.change(input, { target: { value: "切页前未满250ms的独立草稿" } });
    fireEvent.click(screen.getByRole("tab", { name: "已归档" }));
    await screen.findByText("默认终态任务");
    expect(durable).toMatchObject({ text: "切页前未满250ms的独立草稿", version: 1 });
    fireEvent.click(screen.getByRole("tab", { name: "未完成" }));
    await waitFor(() => expect(screen.getByLabelText("快速记录内容")).toHaveValue("切页前未满250ms的独立草稿"));
    expect(bridge.invoke.mock.calls.filter(([command]) => command === "save_capture_draft")).toHaveLength(1);
    expect(bridge.invoke.mock.calls.some(([command]) => command === "commit_capture")).toBe(false);
  });

  it("new query wins when an older search resolves late, and clearing search restores the full current view", async () => {
    const client = clientFixture();
    let releaseOld!: (value: LifecycleTasks) => void;
    vi.mocked(client.queryTasksByLifecycle).mockImplementation(async (_view, query) => {
      if (query === "旧词")
        return new Promise((resolve) => {
          releaseOld = resolve;
        });
      return result(query === "新词" ? "仅新词结果" : "当前视图完整集合");
    });
    render(<ConnectedHomePage client={client} />);
    await screen.findByLabelText("快速记录内容");
    fireEvent.click(screen.getByRole("tab", { name: "已完成" }));
    await screen.findByText("当前视图完整集合");
    fireEvent.change(screen.getByLabelText("搜索已完成任务"), { target: { value: "旧词" } });
    await waitFor(() => expect(client.queryTasksByLifecycle).toHaveBeenCalledWith("completed", "旧词"));
    fireEvent.change(screen.getByLabelText("搜索已完成任务"), { target: { value: "新词" } });
    await screen.findByText("仅新词结果");
    await act(async () => releaseOld(result("禁止显示的旧词结果")));
    expect(screen.queryByText("禁止显示的旧词结果")).not.toBeInTheDocument();
    expect(screen.getByLabelText("搜索已完成任务")).toHaveValue("新词");
    fireEvent.change(screen.getByLabelText("搜索已完成任务"), { target: { value: "" } });
    await screen.findByText("当前视图完整集合");
    expect(screen.queryByText("仅新词结果")).not.toBeInTheDocument();
  });
});
