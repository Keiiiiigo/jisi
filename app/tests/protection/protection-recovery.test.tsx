import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ProtectionPage } from "../../src/features/protection/protection-page";
import { listJournals, writeJournal } from "../../src/features/capture/recovery-journal";
import { cancelProtectedLeave, requestProtectedLeave } from "../../src/features/editing/leave-protection";
import type {
  BackupSummary,
  ProtectionClient,
  ProtectionOperation,
  ProtectionOverview,
} from "../../src/features/protection/protection-client";

const generation = "40000000-0000-4000-8000-000000000001";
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
  userVersion: 8,
  sourceStoreGeneration: generation,
  sourceCommitSeq: 9,
  databaseBytes: 4096,
  artifactDigest: "a".repeat(64),
  diagnosticCode: null,
  protected: false,
};
const overview: ProtectionOverview = {
  protectionSchemaVersion: 1,
  managedRootLabel: "合成保护目录",
  policy: { enabled: true, recentCount: 7, weeklyCount: 4, version: 1 },
  latestSuccessAt: backup.createdAt,
  backups: { catalogVersion: 1, items: [backup], nextCursor: null },
};
const kinds = ["create", "verify", "policy", "delete"] as const;
type Kind = (typeof kinds)[number];
const method = (kind: Kind) => (kind === "policy" ? "updatePolicy" : kind);
function apiFixture(): ProtectionClient {
  return {
    overview: vi.fn().mockResolvedValue(overview),
    schedulerStatus: vi.fn().mockResolvedValue({ state: "ready" }),
    get: vi.fn(),
    getOperation: vi.fn().mockResolvedValue(null),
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
    delete: vi.fn(async (_backup, operationId) => ({
      operationId: operationId!,
      outcome: "committed",
      backupId: backup.backupId,
      storageState: "deleted",
      replayed: false,
    })),
    preview: vi.fn().mockResolvedValue({
      previewToken: "synthetic",
      backup,
      currentStoreGeneration: generation,
      currentBusinessDigest: "before",
      currentCounts: {},
      candidateStoreGeneration: generation,
      candidateCommitSeq: 9,
      candidateBusinessDigest: "after",
      candidateCounts: {},
      impact: {},
      safetyBackupRequired: true,
      compatibility: "compatible",
      controlDomainPreserved: true,
    }),
    restore: vi.fn(),
  };
}
function receipt(
  kind: Kind,
  operationId: string,
  outcome: ProtectionOperation["outcome"] = "committed",
): ProtectionOperation {
  const result =
    kind === "policy"
      ? { operationId, outcome, enabled: false, policyVersion: 2, replayed: false }
      : kind === "delete"
        ? { operationId, outcome, backupId: backup.backupId, storageState: "deleted", replayed: false }
        : { operationId, outcome, backup, replayed: false, retentionCleanupPending: [] };
  return {
    operationId,
    capability: {
      create: "CreateBackupV1",
      verify: "VerifyBackupV1",
      policy: "UpdateBackupPolicyV1",
      delete: "DeleteBackupV1",
    }[kind],
    targetType: kind === "policy" ? "backup_policy" : "backup",
    targetId: kind === "policy" ? "singleton" : backup.backupId,
    outcome,
    result: outcome === "committed" ? result : null,
    errorCode: outcome === "explicit_failed" ? "storage_unavailable" : null,
    preparedAt: backup.createdAt,
    finishedAt: outcome === "prepared" ? null : backup.createdAt,
  };
}
async function ready(api: ProtectionClient, loader: () => Promise<string> = async () => generation) {
  const view = render(<ProtectionPage client={api} loadStoreGeneration={loader} showRestoreTools />);
  await waitFor(() => expect(screen.getByRole("button", { name: "立即备份" })).toBeEnabled());
  return view;
}
async function start(kind: Kind) {
  if (kind === "create") fireEvent.click(screen.getByRole("button", { name: "立即备份" }));
  if (kind === "verify") fireEvent.click(screen.getByRole("button", { name: "校验" }));
  if (kind === "policy") fireEvent.click(screen.getByRole("checkbox"));
  if (kind === "delete") {
    fireEvent.click(screen.getByRole("button", { name: /2026/ }));
    fireEvent.click(screen.getByRole("button", { name: "删除这份备份" }));
    fireEvent.click(screen.getByRole("button", { name: "永久删除备份" }));
  }
}
function journals() {
  return kinds.flatMap((kind) => listJournals(`protection.${kind}`));
}
beforeEach(() => localStorage.clear());
afterEach(() => {
  cancelProtectedLeave("navigate");
  vi.restoreAllMocks();
});

describe("非恢复保护操作稳定身份（仅合成客户端）", () => {
  it.each(kinds)("%s ACK丢失重启先对账相同ID，committed不再派发", async (kind) => {
    const api = apiFixture();
    vi.mocked(api[method(kind)]).mockRejectedValueOnce({ code: "transport_error", detail: "synthetic ACK lost" });
    const view = await ready(api);
    await start(kind);
    await screen.findByText(/保护操作结果待确认/);
    const original = journals()[0];
    expect(original.operationId).toMatch(/^[0-9a-f-]{36}$/);
    const calls = vi.mocked(api[method(kind)]).mock.calls;
    expect(calls[0].at(-1)).toBe(original.operationId);
    view.unmount();
    vi.mocked(api.getOperation).mockResolvedValue(receipt(kind, original.operationId));
    render(<ProtectionPage client={api} loadStoreGeneration={async () => generation} showRestoreTools />);
    await waitFor(() => expect(journals()).toHaveLength(0));
    expect(api.getOperation).toHaveBeenCalledWith(original.operationId);
    expect(api[method(kind)]).toHaveBeenCalledTimes(1);
  });

  it.each(kinds)("%s 首次journal失败零mutation且禁止丢唯一身份离开", async (kind) => {
    const api = apiFixture();
    await ready(api);
    vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new Error("quota");
    });
    await start(kind);
    await screen.findByText(/保护操作尚未派发/);
    expect(api[method(kind)]).not.toHaveBeenCalled();
    const leave = vi.fn();
    act(() => {
      expect(requestProtectedLeave(leave, "navigate")).toBe(true);
    });
    fireEvent.click(screen.getByRole("button", { name: "保留原操作并离开" }));
    await screen.findByText(/无法持久保存原操作/);
    expect(leave).not.toHaveBeenCalled();
  });

  it("同tick双击只生成一个journal与一次写入", async () => {
    const api = apiFixture();
    let complete!: (value: Awaited<ReturnType<ProtectionClient["create"]>>) => void;
    vi.mocked(api.create).mockImplementation(
      () =>
        new Promise((resolve) => {
          complete = resolve;
        }),
    );
    await ready(api);
    const button = screen.getByRole("button", { name: "立即备份" });
    act(() => {
      button.click();
      button.click();
    });
    await waitFor(() => expect(api.create).toHaveBeenCalledTimes(1));
    expect(journals()).toHaveLength(1);
    const operationId = journals()[0].operationId;
    await act(async () =>
      complete({ operationId, outcome: "committed", backup, replayed: false, retentionCleanupPending: [] }),
    );
  });

  it.each(["verify", "policy", "delete"] as const)("%s 同tick双击只生成一个journal与一次写入", async (kind) => {
    const api = apiFixture();
    vi.mocked(api[method(kind)]).mockImplementationOnce(() => new Promise<never>(() => {}));
    await ready(api);
    let button: HTMLElement;
    if (kind === "verify") button = screen.getByRole("button", { name: "校验" });
    else if (kind === "policy") button = screen.getByRole("checkbox");
    else {
      fireEvent.click(screen.getByRole("button", { name: /2026/ }));
      fireEvent.click(screen.getByRole("button", { name: "删除这份备份" }));
      button = screen.getByRole("button", { name: "永久删除备份" });
    }
    act(() => {
      button.click();
      button.click();
    });
    await waitFor(() => expect(api[method(kind)]).toHaveBeenCalledTimes(1));
    expect(journals()).toHaveLength(1);
  });

  it.each(kinds.flatMap((kind) => [null, "prepared"].map((state) => ({ kind, state }))))(
    "$kind 查询$state只以原绑定/ID重试",
    async ({ kind, state }) => {
      const api = apiFixture();
      vi.mocked(api[method(kind)]).mockRejectedValueOnce({ code: "transport_error" });
      const loader = vi.fn(async () => generation);
      await ready(api, loader);
      await start(kind);
      await screen.findByText(/保护操作结果待确认/);
      const original = journals()[0];
      vi.mocked(api.overview).mockResolvedValue({
        ...overview,
        policy: { ...overview.policy, enabled: false, version: 99 },
        backups: { ...overview.backups, items: [{ ...backup, artifactDigest: "b".repeat(64) }] },
      });
      loader.mockResolvedValue("40000000-0000-4000-8000-000000000099");
      fireEvent.click(screen.getByRole("button", { name: "恢复预览" }));
      await screen.findByRole("heading", { name: "恢复影响" });
      await waitFor(() => expect(screen.getByRole("button", { name: "恢复预览" })).toBeEnabled());
      vi.mocked(api.getOperation).mockResolvedValue(
        state === null ? null : receipt(kind, original.operationId, "prepared"),
      );
      fireEvent.click(screen.getByRole("button", { name: "使用原操作重试" }));
      await waitFor(() => expect(api[method(kind)]).toHaveBeenCalledTimes(2));
      expect(vi.mocked(api[method(kind)]).mock.calls[1]).toEqual(vi.mocked(api[method(kind)]).mock.calls[0]);
      expect(api.getOperation).toHaveBeenCalledWith(original.operationId);
    },
  );

  it("committed后overview失败只重试读同步，零重写", async () => {
    const api = apiFixture();
    await ready(api);
    vi.mocked(api.overview).mockRejectedValueOnce({ code: "storage_unavailable" });
    await start("create");
    await screen.findByText(/保护操作已提交，最新状态同步失败/);
    expect(journals()[0].state).toBe("sync_pending");
    fireEvent.click(screen.getByRole("button", { name: "重试保护同步" }));
    await waitFor(() => expect(journals()).toHaveLength(0));
    expect(api.create).toHaveBeenCalledTimes(1);
    expect(api.getOperation).not.toHaveBeenCalled();
  });

  it("ACK后journal写失败保内存terminal，不倒退重写", async () => {
    const api = apiFixture();
    await ready(api);
    vi.mocked(api.create).mockImplementationOnce(async (_generation, operationId) => {
      vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
        throw new Error("post ACK quota");
      });
      return { operationId: operationId!, outcome: "committed", backup, replayed: false, retentionCleanupPending: [] };
    });
    await start("create");
    await screen.findByText(/保护操作已提交，最新状态同步失败/);
    expect(journals()[0].state).toBe("prepared");
    expect(screen.queryByRole("button", { name: "使用原操作重试" })).not.toBeInTheDocument();
    vi.restoreAllMocks();
    fireEvent.click(screen.getByRole("button", { name: "重试保护同步" }));
    await waitFor(() => expect(journals()).toHaveLength(0));
    expect(api.create).toHaveBeenCalledTimes(1);
  });

  it.each(["version_conflict", "operation_conflict"])(
    "%s刷新失败不结束旧意图，刷新成功并明确结束才允许新操作",
    async (code) => {
      const api = apiFixture();
      await ready(api);
      vi.mocked(api.updatePolicy).mockRejectedValueOnce({ code, detail: "synthetic explicit rejection" });
      await start("policy");
      await screen.findByText(/本次保护操作已停止/);
      vi.mocked(api.overview).mockRejectedValueOnce({ code: "storage_unavailable" });
      fireEvent.click(screen.getByRole("button", { name: "查看最新状态并结束旧操作" }));
      await screen.findByText(/最新状态读取失败/);
      expect(journals()).toHaveLength(1);
      expect(screen.getByRole("checkbox")).toBeDisabled();
      fireEvent.click(screen.getByRole("button", { name: "查看最新状态并结束旧操作" }));
      await waitFor(() => expect(journals()).toHaveLength(0));
      expect(api.updatePolicy).toHaveBeenCalledTimes(1);
      expect(screen.getByRole("checkbox")).toBeEnabled();
    },
  );

  it("durable未决操作允许说明后离开；旧mount ACK不删除新mount恢复身份", async () => {
    const api = apiFixture();
    let complete!: (value: Awaited<ReturnType<ProtectionClient["create"]>>) => void;
    vi.mocked(api.create).mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          complete = resolve;
        }),
    );
    const view = await ready(api);
    await start("create");
    await waitFor(() => expect(api.create).toHaveBeenCalledTimes(1));
    const original = journals()[0];
    const leave = vi.fn();
    act(() => {
      expect(requestProtectedLeave(leave, "navigate")).toBe(true);
    });
    expect(screen.getByText(/回来后可继续对账/)).toBeVisible();
    fireEvent.click(screen.getByRole("button", { name: "保留原操作并离开" }));
    await waitFor(() => expect(leave).toHaveBeenCalledOnce());
    view.unmount();
    render(<ProtectionPage client={api} loadStoreGeneration={async () => generation} showRestoreTools />);
    await waitFor(() => expect(api.getOperation).toHaveBeenCalledWith(original.operationId));
    await act(async () =>
      complete({
        operationId: original.operationId,
        outcome: "committed",
        backup,
        replayed: false,
        retentionCleanupPending: [],
      }),
    );
    expect(journals()[0].operationId).toBe(original.operationId);
    expect(screen.getByRole("button", { name: "使用原操作重试" })).toBeVisible();
  });

  it("多个恢复记录不静默丢弃；混合绑定禁止派发", async () => {
    writeJournal(
      "protection.verify",
      "60000000-0000-4000-8000-000000000001",
      generation,
      { kind: "verify", backupId: backup.backupId, artifactDigest: backup.artifactDigest },
      "prepared",
    );
    writeJournal(
      "protection.policy",
      "60000000-0000-4000-8000-000000000002",
      generation,
      { kind: "policy", enabled: false, baseVersion: 1, backupId: backup.backupId },
      "prepared",
    );
    const api = apiFixture();
    render(<ProtectionPage client={api} loadStoreGeneration={async () => generation} showRestoreTools />);
    await screen.findByText(/本机保护操作记录无效/);
    expect(journals()).toHaveLength(2);
    expect(api.getOperation).not.toHaveBeenCalled();
    expect(screen.getByRole("button", { name: "立即备份" })).toBeDisabled();
  });

  it("preview与旧恢复查询不覆盖未决操作反馈", async () => {
    const api = apiFixture();
    vi.mocked(api.create).mockRejectedValueOnce({ code: "transport_error" });
    await ready(api);
    await start("create");
    await screen.findByText(/保护操作结果待确认/);
    fireEvent.click(screen.getByRole("button", { name: "恢复预览" }));
    await screen.findByRole("heading", { name: "恢复影响" });
    expect(screen.getByText(/保护操作结果待确认/)).toBeVisible();
    fireEvent.change(screen.getByLabelText("恢复 operation ID"), {
      target: { value: "50000000-0000-4000-8000-000000000001" },
    });
    fireEvent.click(screen.getByRole("button", { name: "查询恢复结果" }));
    await waitFor(() => expect(api.getOperation).toHaveBeenCalled());
    expect(screen.getByText(/保护操作结果待确认/)).toBeVisible();
    expect(journals()).toHaveLength(1);
  });

  it("两条合法记录逐条只读对账保留剩余记录，不用新ID", async () => {
    const verifyId = "60000000-0000-4000-8000-000000000003";
    const policyId = "60000000-0000-4000-8000-000000000004";
    writeJournal(
      "protection.verify",
      verifyId,
      generation,
      { kind: "verify", backupId: backup.backupId, artifactDigest: backup.artifactDigest },
      "prepared",
    );
    writeJournal(
      "protection.policy",
      policyId,
      generation,
      { kind: "policy", enabled: false, baseVersion: 1 },
      "prepared",
    );
    const api = apiFixture();
    vi.mocked(api.getOperation).mockImplementation(async (id) => (id === verifyId ? receipt("verify", id) : null));
    render(<ProtectionPage client={api} loadStoreGeneration={async () => generation} showRestoreTools />);
    await waitFor(() => expect(api.getOperation).toHaveBeenCalledWith(policyId));
    expect(journals()).toHaveLength(1);
    expect(journals()[0].operationId).toBe(policyId);
    expect(api.verify).not.toHaveBeenCalled();
    expect(api.updatePolicy).not.toHaveBeenCalled();
    expect(screen.getByRole("checkbox")).toBeDisabled();
  });

  it("首次journal失败后恢复写入可保原ID离开，不会永久锁页", async () => {
    const api = apiFixture();
    await ready(api);
    const storage = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new Error("quota");
    });
    await start("create");
    await screen.findByText(/保护操作尚未派发/);
    const leave = vi.fn();
    act(() => {
      requestProtectedLeave(leave, "close");
    });
    storage.mockRestore();
    fireEvent.click(screen.getByRole("button", { name: "保留原操作并离开" }));
    await waitFor(() => expect(leave).toHaveBeenCalledOnce());
    expect(journals()).toHaveLength(1);
    expect(api.create).not.toHaveBeenCalled();
  });

  it("同mount更换client后旧ACK不能污染当前恢复状态", async () => {
    const oldApi = apiFixture();
    let complete!: (value: Awaited<ReturnType<ProtectionClient["create"]>>) => void;
    vi.mocked(oldApi.create).mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          complete = resolve;
        }),
    );
    const loader = async () => generation;
    const view = await ready(oldApi, loader);
    await start("create");
    await waitFor(() => expect(oldApi.create).toHaveBeenCalledTimes(1));
    const original = journals()[0];
    const api = apiFixture();
    view.rerender(<ProtectionPage client={api} loadStoreGeneration={loader} showRestoreTools />);
    await waitFor(() => expect(api.getOperation).toHaveBeenCalledWith(original.operationId));
    await act(async () =>
      complete({
        operationId: original.operationId,
        outcome: "committed",
        backup,
        replayed: false,
        retentionCleanupPending: [],
      }),
    );
    expect(journals()[0].operationId).toBe(original.operationId);
    expect(screen.getByRole("button", { name: "使用原操作重试" })).toBeVisible();
    expect(api.create).not.toHaveBeenCalled();
  });

  it("混合capability/非法UUID/digest/journal key全部保留且fail closed", async () => {
    const id = "60000000-0000-4000-8000-000000000005";
    writeJournal(
      "protection.create",
      id,
      generation,
      { kind: "delete", backupId: "invalid", artifactDigest: "invalid" },
      "prepared",
    );
    const api = apiFixture();
    render(<ProtectionPage client={api} loadStoreGeneration={async () => generation} showRestoreTools />);
    await screen.findByText(/本机保护操作记录无效/);
    expect(api.getOperation).not.toHaveBeenCalled();
    expect(api.delete).not.toHaveBeenCalled();
    expect(localStorage.getItem(`jisi.recovery.v1.${id}`)).not.toBeNull();
  });

  it("receipt的capability/target不符不得冒充committed或删除原记录", async () => {
    const id = "60000000-0000-4000-8000-000000000006";
    writeJournal(
      "protection.verify",
      id,
      generation,
      { kind: "verify", backupId: backup.backupId, artifactDigest: backup.artifactDigest },
      "prepared",
    );
    const api = apiFixture();
    vi.mocked(api.getOperation).mockResolvedValue(receipt("policy", id));
    render(<ProtectionPage client={api} loadStoreGeneration={async () => generation} showRestoreTools />);
    await screen.findByText(/保护操作结果待确认/);
    expect(journals()).toHaveLength(1);
    expect(api.verify).not.toHaveBeenCalled();
  });

  it("异常详情中的metadata不会进入错误文案", async () => {
    const api = apiFixture();
    vi.mocked(api.create).mockRejectedValueOnce({
      code: "transport_error",
      detail: "secret-token-and-path /private/synthetic",
    });
    await ready(api);
    await start("create");
    await screen.findByText(/保护操作结果待确认/);
    expect(screen.queryByText(/secret-token-and-path/)).not.toBeInTheDocument();
    vi.mocked(api.preview).mockRejectedValueOnce({
      code: "storage_unavailable",
      detail: "secret-token-and-path /private/synthetic",
    });
    fireEvent.click(screen.getByRole("button", { name: "恢复预览" }));
    await screen.findByText(/本地存储暂不可用/);
    expect(screen.queryByText(/secret-token-and-path/)).not.toBeInTheDocument();
  });

  it.each(["{invalid-json", "null", "[]", '{"capability":"protection.unknown"}'])(
    "非法记录%s不会变成空队列开放新写",
    async (raw) => {
      localStorage.setItem("jisi.recovery.v1.60000000-0000-4000-8000-000000000007", raw);
      const api = apiFixture();
      render(<ProtectionPage client={api} loadStoreGeneration={async () => generation} showRestoreTools />);
      await screen.findByText(/本机保护操作记录无效/);
      expect(screen.getByRole("button", { name: "立即备份" })).toBeDisabled();
      expect(api.create).not.toHaveBeenCalled();
      expect(localStorage.length).toBe(1);
    },
  );

  it("journal写入未实际落盘时零派发，不接受伪持久成功", async () => {
    const api = apiFixture();
    await ready(api);
    vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {});
    await start("create");
    await screen.findByText(/保护操作尚未派发/);
    expect(api.create).not.toHaveBeenCalled();
    expect(journals()).toHaveLength(0);
  });

  it("同mount更换client后旧预览回包不替换新界面", async () => {
    const oldApi = apiFixture();
    let complete!: (value: Awaited<ReturnType<ProtectionClient["preview"]>>) => void;
    vi.mocked(oldApi.preview).mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          complete = resolve;
        }),
    );
    const loader = async () => generation;
    const view = await ready(oldApi, loader);
    fireEvent.click(screen.getByRole("button", { name: "恢复预览" }));
    await waitFor(() => expect(oldApi.preview).toHaveBeenCalledTimes(1));
    const api = apiFixture();
    view.rerender(<ProtectionPage client={api} loadStoreGeneration={loader} showRestoreTools />);
    await waitFor(() => expect(screen.getByRole("button", { name: "恢复预览" })).toBeEnabled());
    await act(async () =>
      complete({
        previewToken: "old",
        backup,
        currentStoreGeneration: generation,
        currentBusinessDigest: "before",
        currentCounts: {},
        candidateStoreGeneration: generation,
        candidateCommitSeq: 9,
        candidateBusinessDigest: "after",
        candidateCounts: {},
        impact: {},
        safetyBackupRequired: true,
        compatibility: "compatible",
        controlDomainPreserved: true,
      }),
    );
    expect(screen.queryByRole("heading", { name: "恢复影响" })).not.toBeInTheDocument();
    expect(api.preview).not.toHaveBeenCalled();
  });
});
