import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { ProtectionPage } from "../../src/features/protection/protection-page";
import type {
  AutomaticBackupSchedulerStatus,
  BackupSummary,
  ProtectionClient,
  ProtectionOverview,
} from "../../src/features/protection/protection-client";
import "../../src/styles.css";

const backup: BackupSummary = {
  backupId: "30000000-0000-4000-8000-000000000001",
  catalogSequence: 1,
  kind: "manual",
  validationStatus: "verified",
  storageState: "available",
  createdAt: "2026-09-05T00:00:00Z",
  localDate: "2026-09-05",
  localIsoWeek: "2026-W36",
  appVersion: "0.1.0",
  userVersion: 7,
  sourceStoreGeneration: "40000000-0000-4000-8000-000000000001",
  sourceCommitSeq: 9,
  databaseBytes: 4096,
  artifactDigest: "a".repeat(64),
  diagnosticCode: null,
  protected: false,
};

const overview: ProtectionOverview = {
  protectionSchemaVersion: 1,
  managedRootLabel: "应用数据 / protection / backups",
  policy: { enabled: true, recentCount: 7, weeklyCount: 4, version: 1 },
  latestSuccessAt: backup.createdAt,
  backups: { catalogVersion: 1, items: [backup], nextCursor: null },
};
const generation = "40000000-0000-4000-8000-000000000001";
beforeEach(() => localStorage.clear());

function client(): ProtectionClient {
  return {
    overview: vi.fn().mockResolvedValue(overview),
    schedulerStatus: vi.fn().mockResolvedValue({
      state: "ready",
      lastTrigger: "startup",
      lastErrorCode: null,
      attempts: 1,
      completions: 1,
      diagnosticPersisted: false,
    }),
    get: vi.fn(),
    getOperation: vi.fn().mockResolvedValue({
      operationId: "50000000-0000-4000-8000-000000000001",
      capability: "RestoreBackupV1",
      targetType: "backup",
      targetId: backup.backupId,
      outcome: "committed",
      result: { state: "committed" },
      errorCode: null,
      preparedAt: "2026-09-05T00:00:00Z",
      finishedAt: "2026-09-05T00:00:01Z",
    }),
    create: vi.fn(async (_generation, operationId) => ({
      operationId: operationId!,
      outcome: "committed",
      backup,
      replayed: false,
      retentionCleanupPending: [],
    })),
    verify: vi.fn(async (_backup, operationId) => ({
      operationId: operationId!,
      outcome: "committed",
      backup,
      replayed: false,
      retentionCleanupPending: [],
    })),
    updatePolicy: vi.fn(async (_policy, enabled, operationId) => ({
      operationId: operationId!,
      outcome: "committed",
      enabled,
      policyVersion: 2,
      replayed: false,
    })),
    preview: vi.fn().mockResolvedValue({
      previewToken: "preview",
      backup,
      currentStoreGeneration: "generation",
      currentBusinessDigest: "before",
      currentCounts: { tasks: 3 },
      candidateStoreGeneration: "old",
      candidateCommitSeq: 9,
      candidateBusinessDigest: "after",
      candidateCounts: { tasks: 2 },
      impact: { tasks: { before: 3, after: 2, delta: -1 } },
      safetyBackupRequired: true,
      compatibility: "compatible",
      controlDomainPreserved: true,
    }),
    restore: vi.fn().mockResolvedValue({
      operationId: "op",
      outcome: "committed",
      backupId: backup.backupId,
      safetyBackupId: "safety",
      oldStoreGeneration: "generation",
      newStoreGeneration: "next",
      state: "committed",
      replayed: false,
    }),
    delete: vi.fn(async (_backup, operationId) => ({
      operationId: operationId!,
      outcome: "committed",
      backupId: backup.backupId,
      storageState: "deleted",
      replayed: false,
    })),
  };
}

describe("备份与恢复页面", () => {
  it("读取失败时在状态行说明原因；不再显示「恢复正在升级」横幅，也不触发恢复", async () => {
    const api = client();
    api.overview = vi.fn().mockRejectedValue(new Error("isolated storage unavailable"));
    render(<ProtectionPage client={api} />);
    await screen.findByText("读取失败：暂时无法确认读取结果，请重试；原保护操作记录会保留");
    expect(screen.queryByText(/从备份恢复的功能正在升级/)).not.toBeInTheDocument();
    expect(api.restore).not.toHaveBeenCalled();
  });
  const ready: AutomaticBackupSchedulerStatus = {
    state: "ready",
    lastTrigger: "periodic",
    lastErrorCode: null,
    attempts: 3,
    completions: 3,
    diagnosticPersisted: false,
  };
  const pending: AutomaticBackupSchedulerStatus = {
    ...ready,
    state: "degraded",
    lastErrorCode: "retention_cleanup_pending",
  };

  it("维护诊断：回到窗口自动刷新 ready→维护欠账→实际清理后 ready，不伪称创建失败", async () => {
    const api = client();
    vi.mocked(api.schedulerStatus)
      .mockResolvedValueOnce(ready)
      .mockResolvedValueOnce(pending)
      .mockResolvedValueOnce(ready);
    render(<ProtectionPage client={api} loadStoreGeneration={() => Promise.resolve(generation)} />);
    await waitFor(() => expect(screen.getByRole("button", { name: "立即备份" })).toBeEnabled());
    expect(screen.queryByRole("button", { name: /刷新/ })).not.toBeInTheDocument();
    expect(screen.queryByText(/旧备份稍后会自动清理/)).not.toBeInTheDocument();
    fireEvent.focus(window);
    expect(await screen.findByText(/备份已保存，旧备份稍后会自动清理/)).toBeVisible();
    expect(screen.queryByText(/没有成功/)).not.toBeInTheDocument();
    fireEvent.focus(window);
    await waitFor(() => expect(api.schedulerStatus).toHaveBeenCalledTimes(3));
    await waitFor(() => expect(screen.queryByText(/旧备份稍后会自动清理/)).not.toBeInTheDocument());
    expect(api.create).not.toHaveBeenCalled();
    expect(api.delete).not.toHaveBeenCalled();
  });

  it("维护诊断：旧慢回包不能覆盖刷新或重挂后的新诊断", async () => {
    const api = client();
    let release!: (value: AutomaticBackupSchedulerStatus) => void;
    vi.mocked(api.schedulerStatus)
      .mockReturnValueOnce(
        new Promise((resolve) => {
          release = resolve;
        }),
      )
      .mockResolvedValue(pending);
    const view = render(<ProtectionPage client={api} loadStoreGeneration={() => Promise.resolve(generation)} />);
    await waitFor(() => expect(screen.getByRole("button", { name: "立即备份" })).toBeEnabled());
    fireEvent.focus(window);
    expect(await screen.findByText(/备份已保存，旧备份稍后会自动清理/)).toBeVisible();
    await act(async () => release(ready));
    expect(screen.getByText(/备份已保存，旧备份稍后会自动清理/)).toBeVisible();
    let oldMount!: (value: AutomaticBackupSchedulerStatus) => void;
    const old = client();
    vi.mocked(old.schedulerStatus).mockReturnValue(
      new Promise((resolve) => {
        oldMount = resolve;
      }),
    );
    view.rerender(<ProtectionPage client={old} loadStoreGeneration={() => Promise.resolve(generation)} />);
    await waitFor(() => expect(old.schedulerStatus).toHaveBeenCalledTimes(1));
    view.unmount();
    const fresh = client();
    vi.mocked(fresh.schedulerStatus).mockResolvedValue(pending);
    render(<ProtectionPage client={fresh} loadStoreGeneration={() => Promise.resolve(generation)} />);
    expect(await screen.findByText(/备份已保存，旧备份稍后会自动清理/)).toBeVisible();
    await act(async () => oldMount(ready));
    expect(screen.getByText(/备份已保存，旧备份稍后会自动清理/)).toBeVisible();
  });

  it("维护诊断：读取失败不改变 committed 回执或重派 mutation，恢复后仅刷新", async () => {
    const api = client();
    vi.mocked(api.schedulerStatus)
      .mockResolvedValueOnce(ready)
      .mockRejectedValueOnce(new Error("diagnostic unavailable"))
      .mockResolvedValueOnce(ready);
    render(<ProtectionPage client={api} loadStoreGeneration={() => Promise.resolve(generation)} />);
    await waitFor(() => expect(screen.getByRole("button", { name: "立即备份" })).toBeEnabled());
    fireEvent.click(screen.getByRole("button", { name: "立即备份" }));
    expect(await screen.findByText("已完成。")).toBeVisible();
    expect(await screen.findByText(/暂时读不到自动备份的运行情况/)).toBeVisible();
    fireEvent.click(screen.getByText("查看备份历史"));
    expect(screen.getByRole("region", { name: "备份列表" })).toBeVisible();
    expect(screen.queryByRole("button", { name: "重试保护同步" })).not.toBeInTheDocument();
    expect(screen.queryByText(/操作失败/)).not.toBeInTheDocument();
    expect(api.create).toHaveBeenCalledTimes(1);
    fireEvent.focus(window);
    await waitFor(() => expect(screen.queryByText(/暂时读不到自动备份的运行情况/)).not.toBeInTheDocument());
    expect(api.schedulerStatus).toHaveBeenCalledTimes(3);
    expect(api.create).toHaveBeenCalledTimes(1);
    expect(api.getOperation).not.toHaveBeenCalled();
    expect(screen.getByText("已完成。")).toBeVisible();
  });

  it("已被清理的备份不列出；状态行写份数；自动备份开关收在历史里", async () => {
    const api = client();
    const base = await api.overview();
    vi.mocked(api.overview).mockResolvedValue({
      ...base,
      backups: {
        ...base.backups,
        items: [...base.backups.items, { ...backup, backupId: "pruned", storageState: "deleted" } as never],
      },
    });
    render(<ProtectionPage client={api} loadStoreGeneration={() => Promise.resolve(generation)} embedded />);
    expect(await screen.findByText(/现有 1 份/)).toBeVisible();
    expect(screen.getByRole("heading", { name: "自动备份 · 正常" })).toBeVisible();
    expect(screen.getByRole("checkbox")).not.toBeVisible();
    expect(screen.queryByText("文件不可用")).not.toBeInTheDocument();
    fireEvent.click(screen.getByText("查看备份历史"));
    expect(screen.getByRole("checkbox")).toBeVisible();
    expect(screen.getAllByRole("article")).toHaveLength(1);
  });

  it("恢复暂停时不显示恢复预览与旧恢复查询，每条备份只显示时间、大小和校验状态", async () => {
    const api = client();
    render(<ProtectionPage client={api} loadStoreGeneration={() => Promise.resolve(generation)} />);
    fireEvent.click(screen.getByText("查看备份历史"));
    await waitFor(() => expect(screen.getByRole("button", { name: "校验" })).toBeEnabled());
    expect(screen.queryByRole("button", { name: "恢复预览" })).not.toBeInTheDocument();
    expect(screen.queryByLabelText("恢复 operation ID")).not.toBeInTheDocument();
    expect(screen.getByText("已校验")).toBeVisible();
    expect(screen.queryByText(/schema/)).not.toBeInTheDocument();
    expect(screen.queryByText(/verified/)).not.toBeInTheDocument();
  });

  it("通过真实客户端合同创建、校验并生成恢复预览", async () => {
    const api = client();
    render(<ProtectionPage client={api} loadStoreGeneration={() => Promise.resolve(generation)} showRestoreTools />);
    fireEvent.click(screen.getByText("查看备份历史"));
    await waitFor(() => expect(screen.getByRole("button", { name: "立即备份" })).toBeEnabled());
    fireEvent.click(screen.getByRole("button", { name: "立即备份" }));
    await waitFor(() => expect(api.create).toHaveBeenCalledWith(generation, expect.any(String)));
    await waitFor(() => expect(screen.getByRole("button", { name: "校验" })).toBeEnabled());
    fireEvent.click(screen.getByRole("button", { name: "校验" }));
    await waitFor(() =>
      expect(api.verify).toHaveBeenCalledWith(
        expect.objectContaining({ backupId: backup.backupId }),
        expect.any(String),
      ),
    );
    await waitFor(() => expect(screen.getByRole("button", { name: "恢复预览" })).toBeEnabled());
    fireEvent.click(screen.getByRole("button", { name: "恢复预览" }));
    expect(await screen.findByRole("heading", { name: "恢复影响" })).toBeVisible();
    expect(screen.getByText(/3 → 2/)).toBeVisible();
    expect(api.restore).not.toHaveBeenCalled();
  });

  it("BR-R0 保留预览但禁用新恢复，并提供旧 operation 只读查询", async () => {
    const api = client();
    render(<ProtectionPage client={api} loadStoreGeneration={() => Promise.resolve(generation)} showRestoreTools />);
    fireEvent.click(screen.getByText("查看备份历史"));
    fireEvent.click(await screen.findByRole("button", { name: "恢复预览" }));
    const restore = await screen.findByRole("button", { name: "恢复暂不可用" });
    expect(restore).toBeDisabled();
    expect(
      screen.getByText("恢复暂不可用，正在完成安全升级。备份预览、校验和既有 operation 查询仍可使用。"),
    ).toBeVisible();
    expect(api.restore).not.toHaveBeenCalled();

    fireEvent.change(screen.getByLabelText("恢复 operation ID"), {
      target: { value: "50000000-0000-4000-8000-000000000001" },
    });
    fireEvent.click(screen.getByRole("button", { name: "查询恢复结果" }));
    await waitFor(() => expect(api.getOperation).toHaveBeenCalledWith("50000000-0000-4000-8000-000000000001"));
    expect(await screen.findByText(/committed/)).toBeVisible();

    fireEvent.click(await screen.findByRole("button", { name: /2026/ }));
    fireEvent.click(screen.getByRole("button", { name: "删除这份备份" }));
    expect(api.delete).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "永久删除备份" }));
    await waitFor(() => expect(api.delete).toHaveBeenCalledTimes(1));
  });

  it("自动备份失败时用一句人话说明且不暴露错误码", async () => {
    const api = client();
    vi.mocked(api.schedulerStatus).mockResolvedValue({
      state: "degraded",
      lastTrigger: "startup",
      lastErrorCode: "storage_unavailable",
      attempts: 1,
      completions: 1,
      diagnosticPersisted: false,
    });
    render(<ProtectionPage client={api} loadStoreGeneration={() => Promise.resolve(generation)} />);
    expect(await screen.findByText("上次自动备份没有成功，工作台会自动重试。")).toBeVisible();
    expect(screen.queryByText(/storage_unavailable/)).not.toBeInTheDocument();
  });

  it("校验失败被隔离的备份仍在历史里（标校验未通过），被清理的不列", async () => {
    const api = client();
    const base = await api.overview();
    vi.mocked(api.overview).mockResolvedValue({
      ...base,
      backups: {
        ...base.backups,
        items: [
          ...base.backups.items,
          { ...backup, backupId: "bad", storageState: "quarantined", validationStatus: "invalid" } as never,
          { ...backup, backupId: "gone", storageState: "pruned" } as never,
        ],
      },
    });
    render(<ProtectionPage client={api} loadStoreGeneration={() => Promise.resolve(generation)} embedded />);
    expect(await screen.findByText(/现有 1 份/)).toBeVisible();
    fireEvent.click(screen.getByText("查看备份历史"));
    expect(screen.getAllByRole("article")).toHaveLength(2);
    expect(screen.getByText("校验未通过")).toBeVisible();
  });

  it("读到过之后刷新失败：保留上次数据，但状态改成「暂无法确认」", async () => {
    const api = client();
    render(<ProtectionPage client={api} loadStoreGeneration={() => Promise.resolve(generation)} embedded />);
    expect(await screen.findByRole("heading", { name: "自动备份 · 正常" })).toBeVisible();
    vi.mocked(api.overview).mockRejectedValueOnce(new Error("offline"));
    fireEvent.focus(window);
    expect(await screen.findByRole("heading", { name: "自动备份 · 暂无法确认" })).toBeVisible();
    expect(screen.getByText(/下面是上次读到的情况/)).toBeVisible();
  });
});
