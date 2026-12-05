import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { useTaskRestoreRecovery } from "../../src/features/home/task-restore-recovery";
import { listJournals } from "../../src/features/capture/recovery-journal";
import {
  tauriWorkbenchClient,
  type PersistedTask,
  type WorkbenchClient,
} from "../../src/features/home/workbench-client";

vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(() => {
    throw new Error("Unexpected native access in isolated review");
  }),
}));
const task: PersistedTask = {
  id: "01000000-0000-4000-8000-000000000001",
  title: "独立合成恢复任务",
  status: "completed",
  priority: "normal",
  timePlan: { kind: "unscheduled", date: null },
  nextAction: null,
  projectId: null,
  areaId: null,
  taskTypeId: null,
  version: 9,
  repairFields: [],
  createdAt: "2026-09-22T00:00:00Z",
};
const generation = "02000000-0000-4000-8000-000000000001";
function clientFixture() {
  const client: WorkbenchClient = {
    ...tauriWorkbenchClient,
    restoreTask: vi.fn<WorkbenchClient["restoreTask"]>(async (_generation, _taskId, _version, operationId) => ({
      operationId,
      commitSeq: 10,
      replayed: false,
    })),
    reconcileTaskRestoreOperation: vi.fn<WorkbenchClient["reconcileTaskRestoreOperation"]>(
      async (_generation, operationId) => ({ operationId, status: "committed", commitSeq: 10, snapshot: null }),
    ),
    getTaskWriteSnapshot: vi.fn<WorkbenchClient["getTaskWriteSnapshot"]>(async () => ({
      task: { ...task, status: "todo", priority: "normal" },
      version: 10,
    })),
  };
  return client;
}
function Harness({
  client,
  sync,
  context = "",
}: {
  client: WorkbenchClient;
  sync: (taskId: string, expectedGeneration: string) => Promise<void>;
  context?: string;
}) {
  const recovery = useTaskRestoreRecovery(client, generation, sync, () => {}, context);
  return (
    <>
      {recovery.feedback}
      <button onClick={() => void recovery.start(task)}>独立开始恢复</button>
    </>
  );
}
beforeEach(() => localStorage.clear());
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

describe("restore journal review — synthetic clients only", () => {
  it("context changes during an in-flight unknown preserve the same journal and retry binding", async () => {
    const client = clientFixture();
    let reject!: (error: unknown) => void;
    vi.mocked(client.restoreTask).mockImplementationOnce(
      () =>
        new Promise((_resolve, fail) => {
          reject = fail;
        }),
    );
    vi.mocked(client.reconcileTaskRestoreOperation).mockImplementation(async (_generation, operationId) => ({
      operationId,
      status: "not_found",
      commitSeq: null,
      snapshot: null,
    }));
    const sync = vi.fn(async () => {});
    const view = render(<Harness client={client} sync={sync} context="completed:1" />);
    fireEvent.click(screen.getByRole("button", { name: "独立开始恢复" }));
    await waitFor(() => expect(client.restoreTask).toHaveBeenCalledTimes(1));
    const original = listJournals("task.restore")[0];
    view.rerender(<Harness client={client} sync={sync} context="archived:2" />);
    expect(listJournals("task.restore")[0].operationId).toBe(original.operationId);
    expect(screen.getByRole("button", { name: "对账恢复操作" })).toBeDisabled();
    await act(async () => reject({ code: "transport_error", detail: "late unknown" }));
    fireEvent.click(await screen.findByRole("button", { name: "对账恢复操作" }));
    await screen.findByRole("button", { name: "使用原操作重试恢复" });
    view.rerender(<Harness client={client} sync={sync} context="active:3" />);
    fireEvent.click(screen.getByRole("button", { name: "使用原操作重试恢复" }));
    await waitFor(() => expect(client.restoreTask).toHaveBeenCalledTimes(2));
    expect(vi.mocked(client.restoreTask).mock.calls[1]).toEqual(vi.mocked(client.restoreTask).mock.calls[0]);
    expect(client.reconcileTaskRestoreOperation).toHaveBeenLastCalledWith(generation, original.operationId, task.id, 9);
    await waitFor(() => expect(listJournals("task.restore")).toHaveLength(0));
  });

  it("sync_pending remains actionable across contexts without replaying the committed write", async () => {
    const client = clientFixture();
    const sync = vi
      .fn<(_taskId: string, _generation: string) => Promise<void>>()
      .mockRejectedValueOnce(new Error("postcommit refresh failed"))
      .mockResolvedValue(undefined);
    const view = render(<Harness client={client} sync={sync} context="completed:1" />);
    fireEvent.click(screen.getByRole("button", { name: "独立开始恢复" }));
    await screen.findByRole("button", { name: "重试恢复同步" });
    const original = listJournals("task.restore")[0];
    expect(original.state).toBe("sync_pending");
    view.rerender(<Harness client={client} sync={sync} context="archived:2" />);
    expect(listJournals("task.restore")[0]).toEqual(original);
    fireEvent.click(screen.getByRole("button", { name: "重试恢复同步" }));
    await waitFor(() => expect(listJournals("task.restore")).toHaveLength(0));
    expect(client.restoreTask).toHaveBeenCalledTimes(1);
    expect(client.reconcileTaskRestoreOperation).not.toHaveBeenCalled();
    expect(sync).toHaveBeenLastCalledWith(task.id, generation);
  });

  it("late success from an old context stays hidden after ABA and never recreates a journal", async () => {
    const client = clientFixture();
    let release!: () => void;
    const sync = vi.fn(
      () =>
        new Promise<void>((resolve) => {
          release = resolve;
        }),
    );
    const view = render(<Harness client={client} sync={sync} context="completed:1" />);
    fireEvent.click(screen.getByRole("button", { name: "独立开始恢复" }));
    await waitFor(() => expect(sync).toHaveBeenCalledTimes(1));
    view.rerender(<Harness client={client} sync={sync} context="archived:2" />);
    view.rerender(<Harness client={client} sync={sync} context="completed:3" />);
    await act(async () => release());
    expect(listJournals("task.restore")).toHaveLength(0);
    expect(screen.queryByRole("status")).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "查看已恢复任务" })).not.toBeInTheDocument();
    expect(client.restoreTask).toHaveBeenCalledTimes(1);
  });

  it("actual unknown operation survives remount; committed receipt plus failed sync never causes a second restore", async () => {
    const client = clientFixture();
    vi.mocked(client.restoreTask).mockRejectedValueOnce({ code: "transport_error", detail: "committed ACK lost" });
    const first = render(<Harness client={client} sync={vi.fn(async () => {})} />);
    fireEvent.click(screen.getByRole("button", { name: "独立开始恢复" }));
    await screen.findByText(/恢复结果待确认/);
    const journal = listJournals<{ taskId: string; baseVersion: number }>("task.restore")[0];
    expect(journal).toMatchObject({
      storeGeneration: generation,
      binding: { taskId: task.id, baseVersion: 9 },
      state: "result_unknown",
    });
    expect(JSON.stringify(journal)).not.toContain(task.title);
    first.unmount();
    const sync = vi
      .fn<(_taskId: string, _generation: string) => Promise<void>>()
      .mockRejectedValueOnce({ code: "storage_unavailable", detail: "postcommit list failed" })
      .mockResolvedValue(undefined);
    render(<Harness client={client} sync={sync} />);
    await screen.findByText(/恢复已提交，最新任务同步失败/);
    expect(client.reconcileTaskRestoreOperation).toHaveBeenCalledWith(generation, journal.operationId, task.id, 9);
    expect(listJournals("task.restore")[0].state).toBe("sync_pending");
    fireEvent.click(screen.getByRole("button", { name: "重试恢复同步" }));
    await screen.findByText(/任务恢复已提交并同步/);
    expect(client.restoreTask).toHaveBeenCalledTimes(1);
    expect(client.reconcileTaskRestoreOperation).toHaveBeenCalledTimes(1);
    expect(sync).toHaveBeenLastCalledWith(task.id, generation);
    expect(listJournals("task.restore")).toHaveLength(0);
  });

  it("CAS result stays visible if terminal journal persistence fails, and can be explicitly ended without replay", async () => {
    const client = clientFixture();
    vi.mocked(client.restoreTask).mockImplementationOnce(async () => {
      vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
        throw new Error("quota after dispatch");
      });
      throw { code: "version_conflict", detail: "synthetic CAS" };
    });
    render(<Harness client={client} sync={vi.fn(async () => {})} />);
    fireEvent.click(screen.getByRole("button", { name: "独立开始恢复" }));
    await screen.findByText(/恢复失败：version_conflict/);
    expect(listJournals("task.restore")[0].state).toBe("prepared");
    expect(screen.queryByRole("button", { name: "使用原操作重试恢复" })).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "查看最新任务并结束本次恢复" }));
    await screen.findByText(/已刷新最新任务并结束/);
    expect(client.restoreTask).toHaveBeenCalledTimes(1);
    expect(listJournals("task.restore")).toHaveLength(0);
  });

  it("committed ACK stays committed in memory even if sync marker storage fails", async () => {
    const client = clientFixture();
    let storageSpy: ReturnType<typeof vi.spyOn> | undefined;
    vi.mocked(client.restoreTask).mockImplementationOnce(async (_generation, _taskId, _version, operationId) => {
      storageSpy = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
        throw new Error("quota after commit");
      });
      return { operationId, commitSeq: 10, replayed: false };
    });
    render(<Harness client={client} sync={vi.fn(async () => {})} />);
    fireEvent.click(screen.getByRole("button", { name: "独立开始恢复" }));
    await screen.findByText(/恢复已提交，最新任务同步失败/);
    expect(screen.queryByRole("button", { name: "使用原操作重试恢复" })).not.toBeInTheDocument();
    storageSpy?.mockRestore();
    fireEvent.click(screen.getByRole("button", { name: "重试恢复同步" }));
    await screen.findByText(/任务恢复已提交并同步/);
    expect(client.restoreTask).toHaveBeenCalledTimes(1);
    expect(client.reconcileTaskRestoreOperation).not.toHaveBeenCalled();
  });

  it("mismatched commit operation never clears the original journal or announces success", async () => {
    const client = clientFixture();
    vi.mocked(client.restoreTask).mockResolvedValueOnce({
      operationId: "wrong-operation",
      commitSeq: 10,
      replayed: false,
    });
    render(<Harness client={client} sync={vi.fn(async () => {})} />);
    await act(async () => fireEvent.click(screen.getByRole("button", { name: "独立开始恢复" })));
    await waitFor(() => expect(listJournals("task.restore")[0].state).toBe("result_unknown"));
    expect(listJournals("task.restore")[0].operationId).not.toBe("wrong-operation");
    expect(screen.queryByText(/任务恢复已提交并同步/)).not.toBeInTheDocument();
    expect(client.getTaskWriteSnapshot).not.toHaveBeenCalled();
  });
});
