import { useCallback, useEffect, useRef, useState } from "react";
import { listJournals, removeJournal, writeJournal, type RecoveryJournalV1 } from "../capture/recovery-journal";
import { commandError, type PersistedTask, type RestoreStatus, type WorkbenchClient } from "./workbench-client";

interface RestoreBinding {
  taskId: string;
  baseVersion: number;
  restoreStatus?: RestoreStatus;
}
type RestoreJournal = RecoveryJournalV1<RestoreBinding>;
interface SettledFeedback extends RestoreBinding {
  storeGeneration: string;
  taskVersion: number | null;
  context: string;
  outcome: "synced" | "stopped";
}
const capability = "task.restore";
// Default (todo) restores keep the original call shape; a target is passed only when bound.
const restoreTarget = (journal: RestoreJournal): [] | [RestoreStatus] =>
  journal.binding.restoreStatus ? [journal.binding.restoreStatus] : [];

// Only immutable operation metadata belongs here; task contents stay in the authoritative store.
export function useTaskRestoreRecovery(
  client: WorkbenchClient,
  storeGeneration: string,
  onSync: (taskId: string, expectedGeneration: string) => Promise<void>,
  onViewRestored: () => void,
  feedbackContext = "",
) {
  const [pending, setPending] = useState<RestoreJournal | null>(
    () => listJournals<RestoreBinding>(capability)[0] ?? null,
  );
  const pendingRef = useRef(pending);
  const [busy, setBusy] = useState(false);
  const lock = useRef(false);
  const mounted = useRef(true);
  const [notice, setNotice] = useState("");
  const [settled, setSettled] = useState<SettledFeedback | null>(null);
  const contextRef = useRef(feedbackContext);
  contextRef.current = feedbackContext;
  const [canRetry, setCanRetry] = useState(false);
  const syncRef = useRef(onSync);
  syncRef.current = onSync;
  const generationRef = useRef(storeGeneration);
  generationRef.current = storeGeneration;
  const recovered = useRef<string | null>(null);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);
  const dismissSettled = useCallback(() => {
    if (pendingRef.current || lock.current) return;
    setSettled(null);
    setNotice("");
  }, []);
  useEffect(() => {
    dismissSettled();
  }, [feedbackContext, dismissSettled]);

  const remember = (journal: RestoreJournal, state: RestoreJournal["state"]) => {
    const next = writeJournal(capability, journal.operationId, journal.storeGeneration, journal.binding, state);
    pendingRef.current = next;
    if (mounted.current) setPending(next);
    return next;
  };
  const message = (value: string) => {
    if (mounted.current) setNotice(value);
  };
  const rememberTerminal = (journal: RestoreJournal, state: "conflict" | "explicit_failed") => {
    const terminal = { ...journal, state };
    pendingRef.current = terminal;
    if (mounted.current) setPending(terminal);
    try {
      remember(terminal, state);
    } catch {
      /* Original durable binding remains available for restart reconciliation. */
    }
  };
  const sync = async (journal: RestoreJournal, context: string) => {
    // Retain the authoritative ACK in memory even if persisting the sync marker fails.
    const committed = { ...journal, state: "sync_pending" as const };
    pendingRef.current = committed;
    if (mounted.current) setPending(committed);
    if (generationRef.current !== journal.storeGeneration) throw new Error("store_generation_mismatch");
    remember(journal, "sync_pending");
    message("恢复已提交，正在同步最新任务…");
    // A committed receipt never authorizes another write, even if this read fails.
    const snapshot = await client.getTaskWriteSnapshot(journal.binding.taskId);
    if (snapshot.task.id !== journal.binding.taskId || snapshot.version <= journal.binding.baseVersion)
      throw new Error("restore_snapshot_not_current");
    await syncRef.current(journal.binding.taskId, journal.storeGeneration);
    if (generationRef.current !== journal.storeGeneration) throw new Error("store_generation_mismatch");
    removeJournal(journal.operationId);
    const next = listJournals<RestoreBinding>(capability)[0] ?? null;
    pendingRef.current = next;
    if (mounted.current) {
      setPending(next);
      setCanRetry(false);
      setSettled({
        ...journal.binding,
        storeGeneration: journal.storeGeneration,
        taskVersion: snapshot.version,
        context,
        outcome: "synced",
      });
    }
    message("任务恢复已提交并同步，可在未完成视图查看已恢复任务。");
  };
  const reconcile = async (journal: RestoreJournal, context: string): Promise<boolean> => {
    if (journal.state === "conflict" || journal.state === "explicit_failed") {
      message("本次恢复已停止；请查看最新任务并结束本次操作，再决定是否重新恢复。");
      return false;
    }
    if (journal.state === "sync_pending" || journal.state === "committed") {
      await sync(journal, context);
      return false;
    }
    const result = await client.reconcileTaskRestoreOperation(
      journal.storeGeneration,
      journal.operationId,
      journal.binding.taskId,
      journal.binding.baseVersion,
      ...restoreTarget(journal),
    );
    if (result.operationId !== journal.operationId) throw new Error("restore_receipt_identity_mismatch");
    if (result.status === "committed") {
      await sync(journal, context);
      return false;
    }
    if (result.status === "operation_conflict") {
      rememberTerminal(journal, "conflict");
      message("恢复操作身份冲突；已停止写入，请核对最新任务，原操作不可重绑。");
      return false;
    }
    if (result.status !== "not_found") throw new Error("restore_receipt_unrecognized");
    if (mounted.current) setCanRetry(true);
    message("原恢复操作尚未提交；可使用原操作重试。");
    return true;
  };
  // Resolves true only when this call's own start/retry write committed and synced.
  const run = async (
    action: "reconcile" | "retry" | "start" | "finish-failed",
    task?: PersistedTask,
    restoreStatus?: RestoreStatus,
  ): Promise<boolean> => {
    if (lock.current) return false;
    lock.current = true;
    if (mounted.current) {
      setBusy(true);
      setCanRetry(false);
      setSettled(null);
      setNotice("");
    }
    let journal = pendingRef.current;
    const context = contextRef.current;
    let dispatched = false;
    try {
      if (journal) {
        if (action === "finish-failed" && (journal.state === "explicit_failed" || journal.state === "conflict")) {
          await syncRef.current(journal.binding.taskId, journal.storeGeneration);
          removeJournal(journal.operationId);
          const next = listJournals<RestoreBinding>(capability)[0] ?? null;
          pendingRef.current = next;
          if (mounted.current) {
            setPending(next);
            setSettled({
              ...journal.binding,
              storeGeneration: journal.storeGeneration,
              taskVersion: null,
              context,
              outcome: "stopped",
            });
          }
          message("已刷新最新任务并结束本次失败操作；未重试业务写入。");
          return false;
        }
        const notFound = await reconcile(journal, context);
        if (action !== "retry" || !notFound) return false;
      } else {
        if (action !== "start" || !task || !storeGeneration) return false;
        journal = remember(
          {
            version: 1,
            journalRevision: 0,
            capability,
            operationId: crypto.randomUUID(),
            storeGeneration,
            binding: { taskId: task.id, baseVersion: task.version, ...(restoreStatus ? { restoreStatus } : {}) },
            state: "prepared",
            updatedAt: "",
          },
          "prepared",
        );
      }
      if (!mounted.current) return false;
      remember(journal, "prepared");
      dispatched = true;
      const commit = await client.restoreTask(
        journal.storeGeneration,
        journal.binding.taskId,
        journal.binding.baseVersion,
        journal.operationId,
        ...restoreTarget(journal),
      );
      if (commit.operationId !== journal.operationId) throw new Error("restore_receipt_identity_mismatch");
      await sync(journal, context);
      return true;
    } catch (cause) {
      const current = pendingRef.current;
      const problem = commandError(cause);
      if (current?.state === "sync_pending" || current?.state === "committed") {
        message(`恢复已提交，最新任务同步失败；请重试同步。${problem.code}`);
      } else if (
        dispatched &&
        current &&
        [
          "version_conflict",
          "validation_failed",
          "not_found",
          "target_in_trash",
          "already_trashed",
          "invalid_lifecycle_transition",
          "store_generation_mismatch",
          "operation_conflict",
        ].includes(problem.code)
      ) {
        rememberTerminal(current, problem.code === "operation_conflict" ? "conflict" : "explicit_failed");
        message(`恢复失败：${problem.code}。原操作不能重绑，请刷新查看最新任务。`);
      } else if (current?.state === "conflict" || current?.state === "explicit_failed") {
        message(`最新任务读取失败；本次恢复仍已停止，可重试刷新。${problem.code}`);
      } else if (current) {
        try {
          remember(current, "result_unknown");
        } catch {
          /* The prepared journal still preserves the original identity. */
        }
        message(`恢复结果待确认；请先对账恢复操作。${problem.code}`);
      } else {
        message("恢复尚未派发：本机恢复记录无法持久化，请重试。");
      }
      return false;
    } finally {
      lock.current = false;
      if (mounted.current) setBusy(false);
    }
  };
  useEffect(() => {
    if (!storeGeneration || !pending || recovered.current === pending.operationId) return;
    recovered.current = pending.operationId;
    void run("reconcile");
  }, [storeGeneration, pending?.operationId]);

  return {
    settled,
    dismissSettled,
    start: (task: PersistedTask, restoreStatus?: RestoreStatus) => run("start", task, restoreStatus),
    restoringTaskId: busy ? (pending?.binding.taskId ?? null) : null,
    feedback:
      (notice || pending) && (pending || !settled || settled.context === feedbackContext) ? (
        <section
          className={`save-notice ${busy ? "save-state-saving" : settled?.outcome === "synced" ? "" : "warning"}`}
          aria-label="任务恢复状态"
          role="status"
        >
          <span>{notice || "有恢复结果待确认，请先对账恢复操作。"}</span>
          <div className="restore-confirm-actions">
            {pending && pending.state !== "conflict" && pending.state !== "explicit_failed" ? (
              <button type="button" disabled={busy} onClick={() => void run("reconcile")}>
                {pending.state === "sync_pending" || pending.state === "committed" ? "重试恢复同步" : "对账恢复操作"}
              </button>
            ) : null}
            {pending && (pending.state === "conflict" || pending.state === "explicit_failed") ? (
              <button type="button" disabled={busy} onClick={() => void run("finish-failed")}>
                查看最新任务并结束本次恢复
              </button>
            ) : null}
            {pending && canRetry ? (
              <button type="button" disabled={busy} onClick={() => void run("retry")}>
                使用原操作重试恢复
              </button>
            ) : null}
            {!pending && settled?.outcome === "synced" ? (
              <button type="button" onClick={onViewRestored}>
                查看已恢复任务
              </button>
            ) : null}
          </div>
        </section>
      ) : null,
  };
}
