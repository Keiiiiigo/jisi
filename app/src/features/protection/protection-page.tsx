import { useCallback, useEffect, useRef, useState } from "react";
import { DangerConfirm } from "../../components/danger-confirm";
import { commandError, tauriWorkbenchClient } from "../home/workbench-client";
import {
  type BackupSummary,
  type AutomaticBackupSchedulerStatus,
  type ProtectionOperation,
  type ProtectionClient,
  type ProtectionOverview,
  type RestorePreview,
  tauriProtectionClient,
} from "./protection-client";
import { useProtectionRecovery } from "./use-protection-recovery";

const kindLabel = { automatic: "自动", manual: "手动", safety: "恢复前安全" } as const;

function humanBytes(bytes: number | null) {
  if (bytes === null) return "—";
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / 1024 / 1024).toFixed(1)} MB`;
}

function relativeTime(value: string, now = Date.now()) {
  const minutes = Math.floor((now - new Date(value).getTime()) / 60000);
  if (minutes < 1) return "刚刚";
  if (minutes < 60) return `${minutes} 分钟前`;
  if (minutes < 24 * 60) return `${Math.floor(minutes / 60)} 小时前`;
  if (minutes < 7 * 24 * 60) return `${Math.floor(minutes / (24 * 60))} 天前`;
  return new Date(value).toLocaleString();
}

function backupState(backup: BackupSummary) {
  if (backup.storageState === "quarantined") return "校验未通过";
  if (backup.storageState !== "available") return "文件不可用";
  if (backup.validationStatus === "verified") return "已校验";
  if (backup.validationStatus === "invalid") return "校验未通过";
  return "未校验";
}

function failureMessage(error: unknown) {
  const failure = commandError(error);
  if (failure.code === "storage_unavailable") return "本地存储暂不可用，请稍后重试";
  if (failure.code === "backup_missing") return "备份已不可用，请刷新最新状态";
  if (failure.code === "artifact_identity_conflict") return "备份身份已改变，请刷新最新状态";
  return "暂时无法确认读取结果，请重试；原保护操作记录会保留";
}

const defaultStoreGeneration = async () =>
  (await tauriWorkbenchClient.bootstrap("project", "priority")).storeGeneration;

export function ProtectionPage({
  client = tauriProtectionClient,
  loadStoreGeneration = defaultStoreGeneration,
  showRestoreTools = false,
  embedded = false,
}: {
  embedded?: boolean;
  client?: ProtectionClient;
  loadStoreGeneration?: () => Promise<string>;
  /** Restore is paused for a safety upgrade; its preview/query tools stay hidden until it ships. */
  showRestoreTools?: boolean;
}) {
  const [overview, setOverview] = useState<ProtectionOverview | null>(null);
  const [schedulerStatus, setSchedulerStatus] = useState<AutomaticBackupSchedulerStatus | null>(null);
  const [schedulerRead, setSchedulerRead] = useState<"loading" | "available" | "unavailable">("loading");
  const [storeGeneration, setStoreGeneration] = useState("");
  const [selected, setSelected] = useState<BackupSummary | null>(null);
  const [preview, setPreview] = useState<RestorePreview | null>(null);
  const [confirm, setConfirm] = useState<"delete" | null>(null);
  const [operationId, setOperationId] = useState("");
  const [operation, setOperation] = useState<ProtectionOperation | null>(null);
  const [readBusy, setReadBusy] = useState(false);
  const readLock = useRef(false);
  const mounted = useRef(true);
  const pageEpoch = useRef(0);
  const loadRevision = useRef(0);
  const [notice, setNotice] = useState("正在读取备份…");
  const [historyOpen, setHistoryOpen] = useState(false);

  const load = useCallback(async () => {
    const revision = ++loadRevision.current;
    const epoch = pageEpoch.current;
    const isCurrent = () => mounted.current && pageEpoch.current === epoch && loadRevision.current === revision;
    setSchedulerRead("loading");
    setSchedulerStatus(null);
    // Runtime diagnostics have their own failure projection. A failed/slow
    // diagnostic must not turn an already committed mutation into a retry.
    void Promise.resolve()
      .then(() => client.schedulerStatus())
      .then((status) => {
        if (isCurrent()) {
          setSchedulerStatus(status);
          setSchedulerRead("available");
        }
      })
      .catch(() => {
        if (isCurrent()) {
          setSchedulerStatus(null);
          setSchedulerRead("unavailable");
        }
      });
    const [nextOverview, nextGeneration] = await Promise.all([client.overview(), loadStoreGeneration()]);
    if (!mounted.current) return;
    if (pageEpoch.current !== epoch) throw new Error("protection_projection_superseded");
    if (loadRevision.current !== revision) throw new Error("protection_projection_superseded");
    setOverview(nextOverview);
    setStoreGeneration(nextGeneration);
    setSelected((current) =>
      current ? (nextOverview.backups.items.find((item) => item.backupId === current.backupId) ?? null) : null,
    );
  }, [client, loadStoreGeneration]);
  const recovery = useProtectionRecovery(client, load);
  const recoveryRef = useRef(recovery);
  recoveryRef.current = recovery;
  const busy = readBusy || recovery.busy;

  useEffect(() => {
    mounted.current = true;
    pageEpoch.current++;
    setReadBusy(false);
    let active = true;
    load()
      .then(() => {
        if (!active) return;
        setNotice("");
      })
      .catch((error) => {
        if (active && !(error instanceof Error && error.message === "protection_projection_superseded"))
          setNotice(`读取失败：${failureMessage(error)}`);
      });
    return () => {
      active = false;
      mounted.current = false;
      pageEpoch.current++;
      loadRevision.current++;
      readLock.current = false;
    };
  }, [client, load]);

  // Coming back to the window refreshes silently; there is no manual refresh button.
  useEffect(() => {
    const refresh = () => {
      if (readLock.current || recoveryRef.current.isBusy()) return;
      load()
        .then(() =>
          setNotice((current) => (current.startsWith("读取失败") || current === "正在读取备份…" ? "" : current)),
        )
        .catch((error) => {
          if (!(error instanceof Error && error.message === "protection_projection_superseded"))
            setNotice(`读取失败：${failureMessage(error)}`);
        });
    };
    window.addEventListener("focus", refresh);
    return () => window.removeEventListener("focus", refresh);
  }, [load]);

  const run = async (label: string, work: (isCurrent: () => boolean) => Promise<void>, refreshedNotice?: string) => {
    if (readLock.current || recovery.isBusy()) return;
    readLock.current = true;
    const epoch = pageEpoch.current;
    const isCurrent = () => mounted.current && pageEpoch.current === epoch;
    setReadBusy(true);
    setNotice(label);
    try {
      await work(isCurrent);
      if (!isCurrent()) return;
      await load();
      if (isCurrent() && refreshedNotice) setNotice(refreshedNotice);
    } catch (error) {
      if (isCurrent()) setNotice(`操作失败：${failureMessage(error)}`);
    } finally {
      if (isCurrent()) {
        readLock.current = false;
        setReadBusy(false);
      }
    }
  };

  const createBackup = () => {
    if (!readLock.current) void recovery.start({ kind: "create", storeGeneration }, storeGeneration);
  };

  const updatePolicy = (enabled: boolean) => {
    if (!overview || readLock.current) return;
    void recovery.start({ kind: "policy", enabled, baseVersion: overview.policy.version }, storeGeneration);
  };

  const verify = (backup: BackupSummary) => {
    if (!readLock.current && backup.artifactDigest)
      void recovery.start(
        { kind: "verify", backupId: backup.backupId, artifactDigest: backup.artifactDigest },
        storeGeneration,
      );
  };

  const openPreview = (backup: BackupSummary) =>
    void run("正在计算恢复影响…", async (isCurrent) => {
      const value = await client.preview(backup, storeGeneration);
      if (!isCurrent()) return;
      setSelected(backup);
      setPreview(value);
      setConfirm(null);
      setNotice("恢复预览已生成；尚未修改工作台数据");
    });

  const queryOperation = async () => {
    if (readLock.current || recovery.isBusy() || !operationId.trim()) return;
    readLock.current = true;
    const epoch = pageEpoch.current;
    const isCurrent = () => mounted.current && pageEpoch.current === epoch;
    setReadBusy(true);
    setOperation(null);
    setNotice("正在查询原恢复 operation…");
    try {
      const result = await client.getOperation(operationId.trim());
      if (!isCurrent()) return;
      setOperation(result);
      setNotice(result ? "已读取权威恢复状态；未执行任何恢复写入" : "没有找到这个恢复 operation");
    } catch (error) {
      if (isCurrent()) setNotice(`查询失败：${failureMessage(error)}`);
    } finally {
      if (isCurrent()) {
        readLock.current = false;
        setReadBusy(false);
      }
    }
  };

  const deleteBackup = () => {
    if (!selected?.artifactDigest || readLock.current) return;
    void recovery.start(
      { kind: "delete", backupId: selected.backupId, artifactDigest: selected.artifactDigest },
      storeGeneration,
    );
    setConfirm(null);
  };

  const impactRows = preview ? Object.entries(preview.impact).filter(([, value]) => value.delta !== 0) : [];

  /**
   * 被保留策略清理掉的备份不再列出：它们只剩记录，没有文件。
   * 校验失败被隔离的仍有文件，照样列出（标「校验未通过」），方便删掉。
   */
  const kept =
    overview?.backups.items.filter((item) => item.storageState !== "pruned" && item.storageState !== "deleted") ?? [];
  const keptAvailable = kept.filter((item) => item.storageState === "available").length;
  /** 之前读到过、这次刷新失败：保留上次的数据，但不能再说「正常」。 */
  const stale = Boolean(overview && notice.startsWith("读取失败"));
  const policyOff = Boolean(overview && !overview.policy.enabled);
  const cleanupPending =
    schedulerStatus?.state === "degraded" && schedulerStatus.lastErrorCode === "retention_cleanup_pending";
  const failing = schedulerStatus?.state === "degraded" && !cleanupPending;
  const health = !overview ? null : stale ? "暂无法确认" : policyOff ? "已停用" : failing ? "需要注意" : "正常";
  const summary = !overview
    ? notice.startsWith("读取失败")
      ? notice
      : "正在读取…"
    : policyOff
      ? "自动备份已停用，打开后每天备份一次。"
      : failing
        ? "上次自动备份没有成功，工作台会自动重试。"
        : `每天自动备份一次，${
            overview.latestSuccessAt ? `上次是 ${relativeTime(overview.latestSuccessAt)}` : "还没有备份"
          }，现有 ${keptAvailable} 份。${cleanupPending ? "备份已保存，旧备份稍后会自动清理。" : ""}${
            schedulerRead === "unavailable" ? "暂时读不到自动备份的运行情况，备份记录不受影响。" : ""
          }`;
  const shownSummary = stale ? `${notice}。下面是上次读到的情况：${summary}` : summary;
  const footnote = notice && notice !== "正在读取备份…" && !notice.startsWith("读取失败") ? notice : "";
  const card = (
    <section className="settings-card protection-settings" aria-label="备份">
      <div className="settings-row">
        <div>
          <h3>
            自动备份
            {health ? (
              <>
                {" · "}
                <span className={`settings-health${health === "正常" ? "" : " warning"}`}>{health}</span>
              </>
            ) : null}
          </h3>
          <p>{shownSummary}</p>
        </div>
        <div className="settings-actions">
          {policyOff ? (
            <button
              type="button"
              className="settings-secondary"
              disabled={busy || recovery.blocksNew || !storeGeneration}
              onClick={() => updatePolicy(true)}
            >
              开启
            </button>
          ) : null}
          <button
            type="button"
            className="settings-secondary"
            disabled={busy || recovery.blocksNew || !storeGeneration}
            onClick={createBackup}
          >
            {busy ? "正在处理…" : "立即备份"}
          </button>
        </div>
      </div>
      {recovery.feedback}
      {recovery.leaveFeedback}
      {footnote ? (
        <p className="panel-notice" role="status">
          {footnote}
        </p>
      ) : null}
      <details className="settings-fold" open={historyOpen}>
        <summary
          onClick={(event) => {
            event.preventDefault();
            setHistoryOpen((value) => !value);
          }}
        >
          查看备份历史
        </summary>
        {overview ? (
          <label className="protection-switch">
            <input
              type="checkbox"
              checked={overview.policy.enabled}
              disabled={busy || recovery.blocksNew || !storeGeneration}
              onChange={(event) => updatePolicy(event.target.checked)}
            />
            <span>
              每天自动备份（保留最近 {overview.policy.recentCount} 份和此前 {overview.policy.weeklyCount} 周每周一份）
            </span>
          </label>
        ) : null}
        <section className="protection-list" aria-label="备份列表">
          {!kept.length ? (
            <p className="settings-fold-empty">还没有可用备份。点「立即备份」创建第一份。</p>
          ) : (
            kept.map((backup) => {
              const available = backup.validationStatus === "verified" && Boolean(backup.artifactDigest);
              return (
                <article
                  className="protection-row"
                  data-selected={selected?.backupId === backup.backupId}
                  key={backup.backupId}
                >
                  <button
                    className="protection-row-main"
                    type="button"
                    onClick={() => {
                      setSelected(backup);
                      setPreview(null);
                      setConfirm(null);
                    }}
                  >
                    <span className={`backup-kind kind-${backup.kind}`}>{kindLabel[backup.kind]}</span>
                    <strong>{new Date(backup.createdAt).toLocaleString()}</strong>
                    <small>{humanBytes(backup.databaseBytes)}</small>
                    <em>{backupState(backup)}</em>
                  </button>
                  <div className="protection-row-actions">
                    <button
                      type="button"
                      disabled={busy || recovery.blocksNew || !storeGeneration || !backup.artifactDigest}
                      onClick={() => verify(backup)}
                    >
                      校验
                    </button>
                    {showRestoreTools && (
                      <button type="button" disabled={busy || !available} onClick={() => openPreview(backup)}>
                        恢复预览
                      </button>
                    )}
                  </div>
                </article>
              );
            })
          )}
        </section>
        {showRestoreTools && preview && selected && (
          <section className="restore-preview" aria-labelledby="restore-preview-title">
            <div>
              <h2 id="restore-preview-title">恢复影响</h2>
            </div>
            <p>
              候选提交 #{preview.candidateCommitSeq}。此预览只读，不会修改工作台数据；全新覆盖恢复正在完成安全升级。
            </p>
            <div className="restore-impact-grid">
              {impactRows.length ? (
                impactRows.map(([name, value]) => (
                  <span key={name}>
                    <strong>{name}</strong>
                    {value.before} → {value.after}（{value.delta > 0 ? "+" : ""}
                    {value.delta}）
                  </span>
                ))
              ) : (
                <span>业务对象数量没有变化，但内容仍可能回到该备份时点。</span>
              )}
            </div>
            <p className="restore-paused-note">
              恢复暂不可用，正在完成安全升级。备份预览、校验和既有 operation 查询仍可使用。
            </p>
            <button className="danger-action" type="button" disabled>
              恢复暂不可用
            </button>
          </section>
        )}

        {showRestoreTools && (
          <section className="restore-operation-query" aria-labelledby="restore-operation-query-title">
            <div>
              <h2 id="restore-operation-query-title">查询既有恢复结果</h2>
              <p>只读取原 operation 的权威终态或待确认态，不会创建新恢复。</p>
            </div>
            <label htmlFor="restore-operation-id">恢复 operation ID</label>
            <div className="restore-operation-controls">
              <input
                id="restore-operation-id"
                value={operationId}
                onChange={(event) => setOperationId(event.target.value)}
                placeholder="00000000-0000-4000-8000-000000000000"
              />
              <button type="button" disabled={busy || !operationId.trim()} onClick={() => void queryOperation()}>
                查询恢复结果
              </button>
            </div>
            {operation && (
              <p className="restore-operation-result">
                <strong>{operation.outcome}</strong>
                {operation.errorCode ? ` · ${operation.errorCode}` : ""} · {operation.operationId}
              </p>
            )}
          </section>
        )}

        {selected && (
          <section className="backup-actions" aria-label="选定备份操作">
            <div>
              <strong>选中的备份</strong>
              <span>{new Date(selected.createdAt).toLocaleString()}</span>
            </div>
            {selected.protected ? (
              <p>这份恢复前安全备份当前受保护，不能删除。</p>
            ) : confirm === "delete" ? (
              <DangerConfirm
                label="确认删除备份"
                title="永久删除这份备份？"
                detail="只删除该备份文件和目录，不会删除工作台中的任务、想法或知识卡。"
                confirmLabel="永久删除备份"
                busy={busy}
                onConfirm={deleteBackup}
                onCancel={() => setConfirm(null)}
              />
            ) : (
              <button
                className="danger-action"
                type="button"
                disabled={busy || recovery.blocksNew || !storeGeneration}
                onClick={() => setConfirm("delete")}
              >
                删除这份备份
              </button>
            )}
          </section>
        )}
      </details>
    </section>
  );
  if (embedded) return card;
  return (
    <main className="page-shell protection-page settings-page">
      <header className="hero">
        <div className="title-block">
          <h1>备份</h1>
        </div>
      </header>
      {card}
    </main>
  );
}
