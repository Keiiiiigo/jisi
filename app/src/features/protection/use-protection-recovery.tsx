import { useEffect, useRef, useState } from "react";
import {
  readJournal,
  removeJournal,
  writeJournal,
  type RecoveryJournalV1,
  type RecoveryState,
} from "../capture/recovery-journal";
import {
  cancelProtectedLeave,
  notifyLeaveProtectionChanged,
  registerLeaveProtection,
  type LeaveReason,
} from "../editing/leave-protection";
import { commandError } from "../home/workbench-client";
import type { ProtectionClient, ProtectionOperation } from "./protection-client";

export type ProtectionBinding =
  | { kind: "create"; storeGeneration: string }
  | { kind: "verify" | "delete"; backupId: string; artifactDigest: string }
  | { kind: "policy"; enabled: boolean; baseVersion: number };
type Journal = RecoveryJournalV1<ProtectionBinding>;
const kinds = ["create", "verify", "policy", "delete"] as const;
const prefix = "jisi.recovery.v1.";
const uuid = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;
const digest = /^[0-9a-f]{64}$/;
const states: RecoveryState[] = [
  "prepared",
  "result_unknown",
  "committed",
  "sync_pending",
  "explicit_failed",
  "conflict",
];
const object = (value: unknown): value is Record<string, unknown> =>
  Boolean(value) && typeof value === "object" && !Array.isArray(value);
const keysAre = (value: Record<string, unknown>, keys: string[]) =>
  Object.keys(value).sort().join(",") === [...keys].sort().join(",");
const capability = (kind: ProtectionBinding["kind"]) => `protection.${kind}`;

function validBinding(value: unknown): value is ProtectionBinding {
  if (!object(value)) return false;
  if (value.kind === "create")
    return (
      keysAre(value, ["kind", "storeGeneration"]) &&
      typeof value.storeGeneration === "string" &&
      uuid.test(value.storeGeneration)
    );
  if (value.kind === "policy")
    return (
      keysAre(value, ["kind", "enabled", "baseVersion"]) &&
      typeof value.enabled === "boolean" &&
      Number.isSafeInteger(value.baseVersion) &&
      (value.baseVersion as number) > 0
    );
  return (
    (value.kind === "verify" || value.kind === "delete") &&
    keysAre(value, ["kind", "backupId", "artifactDigest"]) &&
    typeof value.backupId === "string" &&
    uuid.test(value.backupId) &&
    typeof value.artifactDigest === "string" &&
    digest.test(value.artifactDigest)
  );
}

function validJournal(value: unknown, operationId: string): value is Journal {
  if (
    !object(value) ||
    !keysAre(value, [
      "version",
      "journalRevision",
      "operationId",
      "storeGeneration",
      "capability",
      "binding",
      "state",
      "updatedAt",
    ])
  )
    return false;
  return (
    value.version === 1 &&
    Number.isSafeInteger(value.journalRevision) &&
    (value.journalRevision as number) > 0 &&
    value.operationId === operationId &&
    uuid.test(operationId) &&
    typeof value.storeGeneration === "string" &&
    uuid.test(value.storeGeneration) &&
    validBinding(value.binding) &&
    value.capability === capability(value.binding.kind) &&
    (value.binding.kind !== "create" || value.binding.storeGeneration === value.storeGeneration) &&
    states.includes(value.state as RecoveryState) &&
    typeof value.updatedAt === "string" &&
    Number.isFinite(Date.parse(value.updatedAt))
  );
}

// The same journal namespace is used; this is validation, not a second recovery store.
// Keep every record. Corrupt entries must not silently turn into an empty queue.
function readPending(): { records: Journal[]; invalid: boolean } {
  const records: Journal[] = [];
  let invalid = false;
  try {
    for (let index = 0; index < localStorage.length; index++) {
      const key = localStorage.key(index);
      if (!key?.startsWith(prefix)) continue;
      const id = key.slice(prefix.length);
      const value = readJournal<unknown>(id);
      if (!object(value) || typeof value.capability !== "string") {
        invalid = true;
        continue;
      }
      if (!kinds.some((kind) => value.capability === capability(kind))) {
        if (value.capability.startsWith("protection.")) invalid = true;
        continue;
      }
      if (!validJournal(value, id)) {
        invalid = true;
        continue;
      }
      records.push(value);
    }
  } catch {
    invalid = true;
  }
  return {
    records: records.sort(
      (a, b) => a.updatedAt.localeCompare(b.updatedAt) || a.operationId.localeCompare(b.operationId),
    ),
    invalid,
  };
}

const sameBinding = (a: Journal, b: Journal) =>
  a.operationId === b.operationId &&
  a.capability === b.capability &&
  a.storeGeneration === b.storeGeneration &&
  JSON.stringify(a.binding) === JSON.stringify(b.binding);
const stopped = (journal: Journal) => journal.state === "conflict" || journal.state === "explicit_failed";
const committed = (journal: Journal) => journal.state === "committed" || journal.state === "sync_pending";
const failureCodes = new Set([
  "version_conflict",
  "store_generation_conflict",
  "store_generation_mismatch",
  "artifact_identity_conflict",
  "backup_missing",
  "backup_protected",
  "backup_delete_busy",
  "validation_failed",
  "backup_validation_failed",
  "invalid_request",
  "schema_version_unsupported",
]);

function receiptMatches(journal: Journal, receipt: ProtectionOperation) {
  const kind = journal.binding.kind;
  const expected = {
    create: "CreateBackupV1",
    verify: "VerifyBackupV1",
    policy: "UpdateBackupPolicyV1",
    delete: "DeleteBackupV1",
  }[kind];
  return (
    receipt.operationId === journal.operationId &&
    receipt.capability === expected &&
    receipt.targetType === (kind === "policy" ? "backup_policy" : "backup") &&
    (kind === "policy"
      ? receipt.targetId === "singleton"
      : kind === "create"
        ? uuid.test(receipt.targetId)
        : receipt.targetId === journal.binding.backupId)
  );
}

export function useProtectionRecovery(client: ProtectionClient, refresh: () => Promise<void>) {
  const [initial] = useState(readPending);
  const [records, setRecords] = useState(initial.records);
  const pendingRef = useRef(initial.records);
  const [invalid, setInvalid] = useState(initial.invalid);
  const invalidRef = useRef(initial.invalid);
  const [busy, setBusy] = useState(false);
  const lock = useRef(false);
  const alive = useRef(true);
  const owner = useRef(0);
  const token = useRef({}).current;
  const revision = useRef(0);
  const refreshRef = useRef(refresh);
  refreshRef.current = refresh;
  const [notice, setNotice] = useState(initial.invalid ? "本机保护操作记录无效；已保留原记录，禁止创建新操作。" : "");
  const [leave, setLeave] = useState<{ continueLeave: () => void; reason: LeaveReason } | null>(null);
  const leaveRef = useRef(leave);
  const recovered = useRef("");
  useEffect(() => {
    alive.current = true;
    owner.current++;
    lock.current = false;
    recovered.current = "";
    return () => {
      alive.current = false;
      owner.current++;
    };
  }, [client]);

  const adopt = (next: Journal[]) => {
    pendingRef.current = next;
    revision.current++;
    if (alive.current) setRecords(next);
    notifyLeaveProtectionChanged("protection-operations", token);
  };
  const replace = (journal: Journal) =>
    adopt(pendingRef.current.map((current) => (current.operationId === journal.operationId ? journal : current)));
  const persist = (journal: Journal, state: RecoveryState) => {
    const old = readJournal<ProtectionBinding>(journal.operationId);
    if (old && (!validJournal(old, journal.operationId) || !sameBinding(old, journal)))
      throw new Error("journal_binding_changed");
    const next = writeJournal(journal.capability, journal.operationId, journal.storeGeneration, journal.binding, state);
    const durable = readJournal<ProtectionBinding>(journal.operationId);
    if (
      !durable ||
      !validJournal(durable, journal.operationId) ||
      !sameBinding(durable, next) ||
      durable.state !== state ||
      durable.journalRevision !== next.journalRevision
    )
      throw new Error("journal_not_durable");
    replace(next);
    return next;
  };
  const terminal = (journal: Journal, state: "sync_pending" | "explicit_failed" | "conflict") => {
    const next = { ...journal, state };
    // ACK knowledge cannot be undone by a local journal write failure.
    replace(next);
    return next;
  };

  useEffect(
    () =>
      registerLeaveProtection({
        id: "protection-operations",
        instanceToken: token,
        shouldProtect: () => invalidRef.current || pendingRef.current.length > 0,
        revision: () => revision.current,
        request: (continueLeave, reason) => {
          const next = { continueLeave, reason };
          leaveRef.current = next;
          setLeave(next);
        },
      }),
    [],
  );

  const leaveSafely = () => {
    if (!leave) return;
    try {
      // Even during an in-flight mutation, the immutable original identity is enough
      // to return later and reconcile; leaving does not pretend it has committed.
      for (const journal of pendingRef.current) {
        const durable = readJournal<ProtectionBinding>(journal.operationId);
        if (!durable || !validJournal(durable, journal.operationId) || !sameBinding(durable, journal))
          persist(journal, journal.state);
      }
      const continuation = leaveRef.current?.continueLeave;
      leaveRef.current = null;
      setLeave(null);
      continuation?.();
    } catch {
      setNotice("无法持久保存原操作；请重试保存，当前页面已保留，不能丢失唯一身份。");
    }
  };

  const run = async (
    action: "start" | "reconcile" | "retry" | "finish",
    binding?: ProtectionBinding,
    generation?: string,
  ) => {
    if (lock.current || invalidRef.current || !alive.current) return;
    lock.current = true;
    setBusy(true);
    const epoch = owner.current;
    const owns = () => alive.current && owner.current === epoch;
    const message = (value: string) => {
      if (owns()) setNotice(value);
    };
    let journal = pendingRef.current[0];
    let dispatched = false;
    let confirmedFailure = false;
    const sync = async (current: Journal) => {
      const next = terminal(current, "sync_pending");
      persist(next, "sync_pending");
      message("保护操作已提交，正在同步最新状态…");
      await refreshRef.current();
      if (!owns()) return;
      removeJournal(next.operationId);
      const remaining = readPending();
      invalidRef.current = remaining.invalid;
      setInvalid(remaining.invalid);
      adopt(remaining.records);
      message(remaining.invalid ? "本机保护操作记录无效；已保留原记录，禁止创建新操作。" : "已完成。");
    };
    try {
      if (journal) {
        if (action === "start") return;
        if (stopped(journal)) {
          if (action !== "finish") {
            message("本次保护操作已停止；查看最新状态并明确结束旧操作后，才能开始新意图。");
            return;
          }
          confirmedFailure = true;
          await refreshRef.current();
          if (!owns()) return;
          removeJournal(journal.operationId);
          const remaining = readPending();
          invalidRef.current = remaining.invalid;
          setInvalid(remaining.invalid);
          adopt(remaining.records);
          message("已刷新最新状态并结束旧操作；未重新派发业务写入。");
          return;
        }
        if (committed(journal)) {
          await sync(journal);
          return;
        }
        // Before any query/retry, recover a failed initial journal write using the
        // same in-memory identity. Null and prepared never prove non-commit.
        journal = persist(journal, journal.state);
        message("正在对账原保护操作…");
        const receipt = await client.getOperation(journal.operationId);
        if (!owns()) return;
        if (receipt && !receiptMatches(journal, receipt)) throw new Error("receipt_identity_mismatch");
        if (receipt?.outcome === "committed") {
          await sync(journal);
          return;
        }
        if (receipt?.outcome === "explicit_failed") {
          journal = terminal(journal, "explicit_failed");
          try {
            persist(journal, journal.state);
          } catch {
            /* Keep the known terminal in memory. */
          }
          message("本次保护操作已停止；请查看最新状态并结束旧操作，不会自动生成新操作。");
          return;
        }
        if (receipt && receipt.outcome !== "prepared") throw new Error("receipt_state_invalid");
        if (action !== "retry") {
          message("保护操作结果待确认；未查到终态不代表未提交，可使用原操作重试。");
          return;
        }
      } else {
        if (action !== "start" || !validBinding(binding) || !generation || !uuid.test(generation)) return;
        const discovered = readPending();
        if (discovered.invalid || discovered.records.length) {
          invalidRef.current = discovered.invalid;
          setInvalid(discovered.invalid);
          adopt(discovered.records);
          message(
            discovered.invalid
              ? "本机保护操作记录无效；已保留原记录，禁止创建新操作。"
              : "已恢复既有保护操作，请先对账原操作。",
          );
          return;
        }
        journal = {
          version: 1,
          journalRevision: 0,
          operationId: crypto.randomUUID(),
          storeGeneration: generation,
          capability: capability(binding.kind),
          binding,
          state: "prepared",
          updatedAt: new Date().toISOString(),
        };
        adopt([journal]);
        // One synchronous ref lock and one durable write precede the first dispatch.
        journal = persist(journal, "prepared");
      }
      if (!owns()) return;
      message("正在执行原保护操作…");
      dispatched = true;
      const b = journal.binding;
      const result =
        b.kind === "create"
          ? await client.create(b.storeGeneration, journal.operationId)
          : b.kind === "policy"
            ? await client.updatePolicy({ version: b.baseVersion }, b.enabled, journal.operationId)
            : b.kind === "verify"
              ? await client.verify({ backupId: b.backupId, artifactDigest: b.artifactDigest }, journal.operationId)
              : await client.delete({ backupId: b.backupId, artifactDigest: b.artifactDigest }, journal.operationId);
      if (!owns()) return;
      if (result.operationId !== journal.operationId) throw new Error("receipt_identity_mismatch");
      if (result.outcome === "committed") {
        await sync(journal);
        return;
      }
      if (result.outcome === "explicit_failed") {
        journal = terminal(journal, "explicit_failed");
        try {
          persist(journal, journal.state);
        } catch {
          /* Original durable binding remains. */
        }
        message("本次保护操作已停止；查看最新状态并明确结束旧操作后，才能开始新意图。");
        return;
      }
      throw new Error("operation_result_unknown");
    } catch (cause) {
      if (!owns()) return;
      const current = pendingRef.current[0];
      const code = commandError(cause).code;
      if (current && committed(current))
        message("保护操作已提交，最新状态同步失败；请重试保护同步，不会重写业务操作。");
      else if (current && (confirmedFailure || stopped(current)))
        message("最新状态读取失败；本次保护操作仍已停止，请重试刷新后明确结束。");
      else if (current && dispatched && (code === "operation_conflict" || failureCodes.has(code))) {
        const next = terminal(current, code === "operation_conflict" ? "conflict" : "explicit_failed");
        try {
          persist(next, next.state);
        } catch {
          /* Do not undo the in-memory stop. */
        }
        message("本次保护操作已停止；查看最新状态并明确结束旧操作后，才能开始新意图。");
      } else if (current) {
        const durable = readJournal<ProtectionBinding>(current.operationId);
        if (!durable) message("保护操作尚未派发：本机原身份无法持久化，请重试保存；不要离开丢失唯一身份。");
        else {
          try {
            persist(current, "result_unknown");
          } catch {
            /* Durable original metadata still permits reconciliation. */
          }
          message("保护操作结果待确认；请先对账，重试只使用原操作和原输入。");
        }
      } else message("保护操作尚未派发：原输入无效或本机恢复记录不可用。");
    } finally {
      if (owns()) {
        lock.current = false;
        setBusy(false);
      }
    }
  };
  useEffect(() => {
    const first = records[0];
    const key = `${owner.current}:${first?.operationId ?? ""}`;
    if (!first || invalid || recovered.current === key) return;
    recovered.current = key;
    void run("reconcile");
  }, [client, records[0]?.operationId, invalid]);

  const current = records[0];
  return {
    busy,
    blocksNew: invalid || records.length > 0,
    isBusy: () => lock.current,
    start: (binding: ProtectionBinding, generation: string) => run("start", binding, generation),
    feedback:
      notice || current || invalid ? (
        <section
          className={`save-notice${current || invalid ? " warning" : ""}`}
          role="status"
          aria-label="保护操作状态"
        >
          <span>{notice || "有原保护操作待确认，请先对账。"}</span>
          {records.length > 1 ? <p>还有 {records.length - 1} 条原保护操作记录；将逐条对账，未丢弃任何记录。</p> : null}
          {current && !invalid ? (
            <div className="restore-confirm-actions">
              {stopped(current) ? (
                <button type="button" disabled={busy} onClick={() => void run("finish")}>
                  查看最新状态并结束旧操作
                </button>
              ) : committed(current) ? (
                <button type="button" disabled={busy} onClick={() => void run("reconcile")}>
                  重试保护同步
                </button>
              ) : (
                <>
                  <button type="button" disabled={busy} onClick={() => void run("reconcile")}>
                    对账保护操作
                  </button>
                  <button type="button" disabled={busy} onClick={() => void run("retry")}>
                    使用原操作重试
                  </button>
                </>
              )}
            </div>
          ) : null}
        </section>
      ) : null,
    leaveFeedback: leave ? (
      <section className="navigation-confirm" role="group" aria-label="保护操作离开确认">
        <strong>原保护操作尚未结束</strong>
        <span>保留原操作身份后可以离开；回来后可继续对账，不会另建操作或假定保存成功。</span>
        <button type="button" onClick={leaveSafely}>
          保留原操作并离开
        </button>
        <button
          type="button"
          onClick={() => {
            cancelProtectedLeave(leave.reason);
            leaveRef.current = null;
            setLeave(null);
          }}
        >
          取消离开
        </button>
      </section>
    ) : null,
  };
}
