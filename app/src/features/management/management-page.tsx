import { useEffect, useRef, useState } from "react";
import { useListMotion } from "../../lib/motion/use-list-motion";
import { DangerConfirm } from "../../components/danger-confirm";
import type { IdeaNavigationRequest } from "../capture/capture-client";
import { cancelProtectedLeave, registerLeaveProtection, requestProtectedLeave } from "../editing/leave-protection";
import {
  managementPendingKey,
  nameDraftKey,
  readManagementPending,
  readNameDraft,
  replayManagementMutation,
  useManagementNameDraft,
  type ManagementMutation,
  type PendingManagementMutation,
} from "./management-recovery";
import {
  managementError,
  tauriManagementClient,
  type ManagedReferenceItem,
  type ManagementClient,
  type ManagementKind,
  type ManagementSnapshot,
} from "./management-client";

const copy = {
  project: { title: "项目管理", eyebrow: "JISI · PROJECTS", singular: "项目", unassigned: "无项目" },
  area: { title: "领域管理", eyebrow: "JISI · AREAS", singular: "领域", unassigned: "未分领域" },
  task_type: { title: "任务类型管理", eyebrow: "JISI · TASK TYPES", singular: "任务类型", unassigned: "未分类型" },
} as const;
export interface ManagementRecoveryIssue {
  id: string;
  binding: string;
  message: string;
  recover?: () => void;
}

function itemsFor(snapshot: ManagementSnapshot, kind: ManagementKind) {
  return kind === "project" ? snapshot.projects : kind === "area" ? snapshot.areas : snapshot.taskTypes;
}

function collectionVersion(snapshot: ManagementSnapshot, kind: ManagementKind) {
  return kind === "project"
    ? snapshot.projectCollectionVersion
    : kind === "area"
      ? snapshot.areaCollectionVersion
      : snapshot.taskTypeCollectionVersion;
}

function move(items: ManagedReferenceItem[], index: number, offset: number) {
  const next = [...items];
  const target = index + offset;
  if (target < 0 || target >= next.length) return next.map((item) => item.id);
  [next[index], next[target]] = [next[target], next[index]];
  return next.map((item) => item.id);
}

interface PendingImpact {
  action: "retire_project" | "merge_category" | "retire_category";
  kind: ManagementKind;
  snapshot: ManagementSnapshot;
  item: ManagedReferenceItem;
  target: ManagedReferenceItem | null;
  targetName: string;
}

function ManagementRow({
  item,
  items,
  index,
  kind,
  snapshot,
  busy,
  client,
  run,
  runBound,
  requestImpact,
  clearImpact,
  located,
  onRecoveryIssue,
}: {
  located?: boolean;
  onRecoveryIssue?: (issue: ManagementRecoveryIssue | null, id: string) => void;
  item: ManagedReferenceItem;
  items: ManagedReferenceItem[];
  index: number;
  kind: ManagementKind;
  snapshot: ManagementSnapshot;
  busy: boolean;
  client: ManagementClient;
  run: (label: string, work: () => Promise<void>) => void;
  runBound: (label: string, mutation: ManagementMutation, settle?: () => void) => void;
  requestImpact: (impact: PendingImpact) => void;
  clearImpact: () => void;
}) {
  const labels = copy[kind];
  const draft = useManagementNameDraft(snapshot.storeGeneration, kind, item.id, item.name, item.version);
  const name = draft.name;
  const row = useRef<HTMLElement | null>(null);
  const recoveryBinding = `${snapshot.storeGeneration}:${kind}:${item.id}`;
  const currentRecoveryBinding = useRef(recoveryBinding);
  currentRecoveryBinding.current = recoveryBinding;
  const rowMounted = useRef(true);
  useEffect(() => {
    rowMounted.current = true;
    return () => {
      rowMounted.current = false;
    };
  }, []);
  useEffect(() => {
    if (located) row.current?.focus();
  }, [located, item.id]);
  useEffect(() => {
    onRecoveryIssue?.(
      draft.error
        ? {
            id: item.id,
            binding: recoveryBinding,
            message: draft.error,
            recover: draft.invalid
              ? () => {
                  if (rowMounted.current && currentRecoveryBinding.current === recoveryBinding) draft.recoverInvalid();
                }
              : undefined,
          }
        : null,
      item.id,
    );
  }, [draft.error, draft.invalid, snapshot.storeGeneration, kind, onRecoveryIssue]);
  const [targetId, setTargetId] = useState("__select__");
  const candidates = items.filter((candidate) => candidate.id !== item.id && !candidate.archived);
  const reorder = (offset: number) =>
    run("顺序已保存", () =>
      kind === "project"
        ? client.reorderProjects(snapshot, move(items, index, offset))
        : client.reorderCategories(snapshot, kind, move(items, index, offset)),
    );
  const canRename = !busy && !item.archived && Boolean(name.trim()) && name.trim() !== item.name;
  const rename = () => {
    try {
      draft.ensure();
      const version = draft.record.current.baseVersion ?? item.version;
      runBound(
        `${labels.singular}已重命名`,
        { action: "rename", kind, snapshot, item: { ...item, version }, name },
        () => draft.settle(name, version + 1),
      );
    } catch {
      /* The name draft exposes its storage failure; no mutation dispatch. */
    }
  };

  const retireProject = () => {
    if (targetId === "__select__") return;
    const target = targetId ? (candidates.find((candidate) => candidate.id === targetId) ?? null) : null;
    const targetName = target?.name ?? labels.unassigned;
    requestImpact({ action: "retire_project", kind, snapshot, item, target, targetName });
  };

  const mergeCategory = () => {
    const target = candidates.find((candidate) => candidate.id === targetId);
    if (!target || kind === "project") return;
    requestImpact({ action: "merge_category", kind, snapshot, item, target, targetName: target.name });
  };

  const retireCategory = () => {
    if (kind === "project") return;
    requestImpact({ action: "retire_category", kind, snapshot, item, target: null, targetName: labels.unassigned });
  };

  return (
    <article
      className="management-row"
      data-reference-id={item.id}
      data-motion-key={`row:${item.id}`}
      aria-current={located ? "true" : undefined}
      tabIndex={-1}
      ref={row}
    >
      <div className="management-identity">
        <input
          aria-label={`重命名 ${item.name}`}
          value={name}
          disabled={item.archived}
          onChange={(event) => draft.edit(event.target.value)}
          onKeyDown={(event) => {
            // Enter/Esc while a Chinese input method is still composing picks a candidate, not a command.
            if (event.nativeEvent.isComposing || event.keyCode === 229) return;
            if (event.key === "Enter" && canRename) rename();
            if (event.key === "Escape") draft.edit(item.name);
          }}
          onBlur={() => {
            if (canRename && !draft.error) rename();
          }}
        />
        <span>
          {item.taskCount} 条任务
          {item.archived ? " · 已归档" : ""}
        </span>
        {draft.error ? (
          <p className="inline-error" role="alert">
            {draft.error}
          </p>
        ) : null}
        {draft.invalid ? (
          <button type="button" onClick={draft.recoverInvalid}>
            保留异常名称记录并重新开始
          </button>
        ) : null}
      </div>
      <div className="management-actions">
        {item.archived ? (
          <button
            type="button"
            disabled={busy}
            onClick={() => run("项目已恢复", () => client.restoreProject(snapshot, item))}
          >
            恢复
          </button>
        ) : (
          <>
            <button
              type="button"
              aria-label={`上移 ${item.name}`}
              disabled={busy || index === 0}
              onClick={() => reorder(-1)}
            >
              ↑
            </button>
            <button
              type="button"
              aria-label={`下移 ${item.name}`}
              disabled={busy || index === items.length - 1}
              onClick={() => reorder(1)}
            >
              ↓
            </button>
            {kind === "project" ? (
              <button
                type="button"
                disabled={busy}
                onClick={() => run("项目已归档", () => client.archiveProject(snapshot, item))}
              >
                归档
              </button>
            ) : null}
          </>
        )}
      </div>
      {!item.archived ? (
        <details className="management-advanced">
          <summary>合并或删除</summary>
          <p>合并或迁移退出会改变关联任务归属；请核对影响范围后确认。</p>
          <div className="management-exit">
            <label>
              {kind === "project" ? "退出后迁移到" : "合并到"}
              <select
                aria-label={`${item.name} 迁移目标`}
                value={targetId}
                onChange={(event) => {
                  setTargetId(event.target.value);
                  clearImpact();
                }}
              >
                <option value="__select__">请选择明确目标</option>
                {kind === "project" ? <option value="">{labels.unassigned}</option> : null}
                {candidates.map((candidate) => (
                  <option key={candidate.id} value={candidate.id}>
                    {candidate.name} · {candidate.taskCount} 条任务
                  </option>
                ))}
              </select>
            </label>
            {kind === "project" ? (
              <button
                className="danger-action"
                type="button"
                disabled={busy || targetId === "__select__"}
                onClick={retireProject}
              >
                迁移并退出
              </button>
            ) : (
              <>
                <button type="button" disabled={busy || targetId === "__select__"} onClick={mergeCategory}>
                  显式合并
                </button>
                <button className="danger-action" type="button" disabled={busy} onClick={retireCategory}>
                  迁移到{labels.unassigned}并退出
                </button>
              </>
            )}
          </div>
        </details>
      ) : null}
    </article>
  );
}

export function ManagementPage({
  kind,
  client = tauriManagementClient,
  onReturnTasks,
  onNavigationBlocked,
  openTarget,
  onTargetConsumed,
  onRecoveryIssues,
}: {
  kind: ManagementKind;
  client?: ManagementClient;
  onReturnTasks?: () => void;
  onNavigationBlocked?: (blocked: boolean) => void;
  openTarget?: IdeaNavigationRequest | null;
  onTargetConsumed?: (requestId: string) => void;
  onRecoveryIssues?: (issues: ManagementRecoveryIssue[]) => void;
}) {
  const labels = copy[kind];
  const [snapshot, setSnapshot] = useState<ManagementSnapshot | null>(null);
  const consumedTargets = useRef(new Set<string>());
  const [locatedId, setLocatedId] = useState<string | null>(null);
  const [targetNotice, setTargetNotice] = useState("");
  useEffect(() => {
    if (!snapshot || !openTarget || kind !== "project" || consumedTargets.current.has(openTarget.requestId)) return;
    consumedTargets.current.add(openTarget.requestId);
    onTargetConsumed?.(openTarget.requestId);
    if (openTarget.storeGeneration !== snapshot.storeGeneration || openTarget.hint.route !== "projects.management") {
      setLocatedId(null);
      setTargetNotice("数据存储或目标类别已变化，未定位原项目。");
      return;
    }
    const item = snapshot.projects.find((entry) => entry.id === openTarget.hint.targetId);
    setLocatedId(item?.id ?? null);
    setTargetNotice(
      item
        ? `已定位项目：${item.name} · ${item.archived ? "已归档" : "活动"}`
        : "原项目已退出、移入回收站或不存在；原转换关系仍保留。",
    );
  }, [snapshot, openTarget, kind, onTargetConsumed]);
  const nameDraft = useManagementNameDraft(snapshot?.storeGeneration ?? "", kind, "new", "", null);
  const name = nameDraft.name;
  const [rowIssues, setRowIssues] = useState<Record<string, ManagementRecoveryIssue>>({});
  const reportRowIssue = (issue: ManagementRecoveryIssue | null, id: string) =>
    setRowIssues((current) => {
      if (
        (current[id]?.binding ?? "") === (issue?.binding ?? "") &&
        (current[id]?.message ?? "") === (issue?.message ?? "") &&
        Boolean(current[id]?.recover) === Boolean(issue?.recover)
      )
        return current;
      const next = { ...current };
      if (issue) next[id] = issue;
      else delete next[id];
      return next;
    });
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [pendingImpact, setPendingImpact] = useState<PendingImpact | null>(null);
  const impactLock = useRef(false);
  const mounted = useRef(true);
  const lock = useRef(false);
  const flight = useRef<Promise<void> | null>(null);
  const pendingRef = useRef<PendingManagementMutation | null>(null);
  const invalidOperation = useRef(false);
  const [operation, setOperation] = useState<PendingManagementMutation | null>(null);
  useEffect(() => {
    const binding = `${snapshot?.storeGeneration ?? ""}:${kind}`;
    onRecoveryIssues?.([
      ...(nameDraft.error
        ? [
            {
              id: "new",
              binding: `${binding}:new`,
              message: nameDraft.error,
              recover: nameDraft.invalid
                ? () => {
                    if (mounted.current && activeContext.current === `${kind}:${snapshot?.storeGeneration ?? ""}`)
                      nameDraft.recoverInvalid();
                  }
                : undefined,
            },
          ]
        : []),
      ...Object.values(rowIssues).filter((issue) => issue.binding.startsWith(`${binding}:`)),
      ...(invalidOperation.current
        ? [
            {
              id: "operation",
              binding: `${binding}:operation`,
              message: "原分类操作恢复记录异常，原文保留并停止派发；不能重建身份重试。",
            },
          ]
        : []),
    ]);
  }, [nameDraft.error, nameDraft.invalid, rowIssues, error, snapshot?.storeGeneration, kind, onRecoveryIssues]);
  const activeContext = useRef("");
  activeContext.current = `${kind}:${snapshot?.storeGeneration ?? ""}`;
  const operationRaw = useRef<string | null>(null);
  const operationBinding = useRef<string | null>(null);
  const pendingSettlement = useRef<(() => void) | null>(null);
  const loadRevision = useRef(0);
  const activeKind = useRef(kind);
  activeKind.current = kind;
  const impactRef = useRef(pendingImpact);
  impactRef.current = pendingImpact;
  useEffect(() => {
    onNavigationBlocked?.(busy || pendingImpact !== null);
  }, [busy, pendingImpact, onNavigationBlocked]);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);

  const load = async () => {
    const revision = ++loadRevision.current;
    const current = () => mounted.current && activeKind.current === kind && loadRevision.current === revision;
    try {
      const next = await client.snapshot();
      if (!current()) return null;
      setSnapshot(next);
      setError(null);
      return next;
    } catch (caught) {
      const failure = managementError(caught);
      if (current()) setError(`${failure.code}：${failure.detail}`);
      return null;
    }
  };

  useEffect(() => {
    setPendingImpact(null);
    void load();
  }, [kind]);
  if (snapshot && operationBinding.current !== `${snapshot.storeGeneration}:${kind}`) {
    operationBinding.current = `${snapshot.storeGeneration}:${kind}`;
    pendingRef.current = null;
    operationRaw.current = null;
    invalidOperation.current = false;
    try {
      const raw = localStorage.getItem(managementPendingKey(snapshot.storeGeneration, kind));
      operationRaw.current = raw;
      pendingRef.current = raw ? readManagementPending(raw, snapshot.storeGeneration, kind) : null;
      invalidOperation.current = false;
      setOperation(pendingRef.current);
    } catch {
      invalidOperation.current = true;
      setOperation(null);
      setError("分类原操作恢复记录异常，已保留原记录并停止派发");
    }
  }

  const run = (label: string, work: () => Promise<void>) => {
    if (lock.current || pendingRef.current || invalidOperation.current) return;
    lock.current = true;
    setBusy(true);
    setError(null);
    setNotice(null);
    const promise = work()
      .then(async () => {
        if (!mounted.current) return;
        if (!(await load())) throw new Error("原操作已返回，权威刷新暂不可用；不要按新身份重复执行");
        setNotice(label);
      })
      .catch((caught) => {
        const failure = managementError(caught);
        if (mounted.current) setError(`${failure.code}：${failure.detail}。本地输入保留，请核对原结果。`);
      })
      .finally(() => {
        lock.current = false;
        flight.current = null;
        if (mounted.current) setBusy(false);
      });
    flight.current = promise;
  };

  const runBound = (label: string, mutation?: ManagementMutation, settle?: () => void) => {
    if (lock.current || invalidOperation.current || !snapshot) return;
    lock.current = true;
    setBusy(true);
    setError(null);
    setNotice(null);
    const key = managementPendingKey(snapshot.storeGeneration, kind);
    if (settle) pendingSettlement.current = settle;
    const context = activeContext.current;
    const current = () => mounted.current && activeContext.current === context;
    const savePending = () => {
      if (!current() || localStorage.getItem(key) !== operationRaw.current)
        throw new Error("分类恢复记录实例变化，未覆盖原记录");
      const raw = JSON.stringify(pendingRef.current);
      localStorage.setItem(key, raw);
      if (localStorage.getItem(key) !== raw) throw new Error("分类原操作恢复写入未确认");
      operationRaw.current = raw;
      setOperation(pendingRef.current);
    };
    const promise = (async () => {
      try {
        if (!pendingRef.current) {
          if (!mutation) return;
          const objectId = mutation.action === "create" ? "new" : mutation.item.id;
          const draft = readNameDraft(
            localStorage.getItem(nameDraftKey(snapshot.storeGeneration, kind, objectId))!,
            snapshot.storeGeneration,
            kind,
            objectId,
          );
          pendingRef.current = {
            version: 1,
            operationId: crypto.randomUUID(),
            nameRevision: draft.revision,
            label,
            mutation: structuredClone(mutation),
            state: "pending",
          };
        }
        const pending = readManagementPending(JSON.stringify(pendingRef.current), snapshot.storeGeneration, kind);
        pendingRef.current = pending;
        savePending();
        if (pending.state === "explicit_failed") return;
        if (pending.state === "pending") {
          const m = pending.mutation;
          const objectId = m.action === "create" ? "new" : m.item.id;
          const draft = readNameDraft(
            localStorage.getItem(nameDraftKey(snapshot.storeGeneration, kind, objectId))!,
            snapshot.storeGeneration,
            kind,
            objectId,
          );
          if (
            draft.revision < pending.nameRevision ||
            (m.action === "create" ? draft.newId !== m.id : draft.baseVersion !== m.item.version)
          )
            throw new Error("分类名称与原请求绑定异常，未派发");
          const result = await replayManagementMutation(client, pending);
          if (result && result.operationId !== pending.operationId) throw new Error("分类原操作回执身份不匹配");
          if (!current()) return;
          pending.state = "sync_pending";
          savePending();
        }
        const m = pending.mutation;
        const draftKey = nameDraftKey(m.snapshot.storeGeneration, m.kind, m.action === "create" ? "new" : m.item.id);
        const raw = localStorage.getItem(draftKey);
        if (raw) {
          const draft = readNameDraft(
            raw,
            m.snapshot.storeGeneration,
            m.kind,
            m.action === "create" ? "new" : m.item.id,
          );
          if (draft.name === m.name) localStorage.removeItem(draftKey);
          else {
            if (m.action === "create") draft.newId = crypto.randomUUID();
            else draft.baseVersion = m.item.version + 1;
            localStorage.setItem(draftKey, JSON.stringify(draft));
          }
        }
        pendingSettlement.current?.();
        const next = await load();
        if (!next) throw new Error("已提交，分类权威快照暂不可用；仅重新同步原操作");
        if (next.storeGeneration !== m.snapshot.storeGeneration) return;
        if (!current()) return;
        if (localStorage.getItem(key) !== operationRaw.current) throw new Error("分类恢复记录实例变化");
        localStorage.removeItem(key);
        operationRaw.current = null;
        pendingRef.current = null;
        setOperation(null);
        if (m.action === "create" && !pendingSettlement.current) nameDraft.reload();
        pendingSettlement.current = null;
        setNotice(pending.label);
      } catch (cause) {
        if (!current()) return;
        const failure = managementError(cause);
        if (
          pendingRef.current?.state === "pending" &&
          ["validation_failed", "version_conflict", "target_inactive", "collection_conflict"].includes(failure.code)
        ) {
          pendingRef.current.state = "explicit_failed";
          try {
            savePending();
          } catch {
            /* Original request remains durable; no new operation. */
          }
        }
        setOperation(pendingRef.current);
        setError(`${failure.code}：${failure.detail}。名称与原请求已保留，不使用新身份重复写入。`);
      } finally {
        lock.current = false;
        flight.current = null;
        if (mounted.current) setBusy(false);
      }
    })();
    flight.current = promise;
  };
  const correctBoundFailure = async () => {
    if (lock.current || pendingRef.current?.state !== "explicit_failed") return;
    lock.current = true;
    setBusy(true);
    try {
      const pending = pendingRef.current;
      const next = await load();
      if (!next || !mounted.current) return;
      const m = pending.mutation;
      if (next.storeGeneration !== m.snapshot.storeGeneration) return;
      if (m.action === "rename") {
        const latest = itemsFor(next, kind).find((item) => item.id === m.item.id);
        if (!latest) throw new Error("原对象目前不可用，名称保留；不能以新对象替代原重命名");
        const key = nameDraftKey(next.storeGeneration, kind, m.item.id);
        const raw = localStorage.getItem(key);
        if (raw) {
          const draft = readNameDraft(raw, next.storeGeneration, kind, m.item.id);
          draft.baseVersion = latest.version;
          localStorage.setItem(key, JSON.stringify(draft));
        }
      }
      localStorage.removeItem(managementPendingKey(m.snapshot.storeGeneration, kind));
      operationRaw.current = null;
      pendingRef.current = null;
      pendingSettlement.current = null;
      setOperation(null);
      setNotice("原请求明确失败，名称仍保留；已核最新版本，仍需显式提交纠正后的请求");
    } catch (cause) {
      if (mounted.current) setError(`核对未结束：${managementError(cause).detail}`);
    } finally {
      lock.current = false;
      if (mounted.current) setBusy(false);
    }
  };
  useEffect(
    () =>
      registerLeaveProtection({
        id: `management-operation:${kind}`,
        shouldProtect: () =>
          lock.current || invalidOperation.current || Boolean(pendingRef.current) || Boolean(impactRef.current),
        request: (continueLeave, reason) => {
          void (async () => {
            if (flight.current) await flight.current;
            if (!mounted.current) return;
            if (lock.current) {
              cancelProtectedLeave(reason);
              setNotice("原分类核对仍在进行，请完成后再离开");
              return;
            }
            if (impactRef.current) {
              cancelProtectedLeave(reason);
              setNotice("请先取消或完成迁移确认，再离开分类管理");
              return;
            }
            try {
              const pending = pendingRef.current;
              if (pending) {
                const key = managementPendingKey(pending.mutation.snapshot.storeGeneration, kind);
                const raw = localStorage.getItem(key);
                if (
                  raw !== operationRaw.current ||
                  JSON.stringify(readManagementPending(raw!, pending.mutation.snapshot.storeGeneration, kind)) !==
                    JSON.stringify(pending)
                )
                  throw new Error("原分类记录尚未安全保留");
              }
              if (invalidOperation.current) throw new Error("原分类恢复记录异常，已保留原文");
              continueLeave();
            } catch (cause) {
              cancelProtectedLeave(reason);
              setError(`原分类记录未安全保留，已阻止离开：${managementError(cause).detail}`);
            }
          })();
        },
      }),
    [kind],
  );

  const confirmImpact = () => {
    if (!pendingImpact || impactLock.current || lock.current || pendingRef.current || invalidOperation.current) return;
    impactLock.current = true;
    const frozen = pendingImpact;
    setPendingImpact(null);
    const label =
      frozen.action === "retire_project"
        ? "项目已安全退出"
        : `${copy[frozen.kind].singular}${frozen.action === "merge_category" ? "已合并" : "已退出"}`;
    let work: () => Promise<void>;
    if (frozen.action === "retire_project")
      work = () => client.retireProject(frozen.snapshot, frozen.item, frozen.target);
    else if (frozen.kind !== "project" && frozen.action === "merge_category" && frozen.target)
      work = () =>
        client.mergeCategory(frozen.snapshot, frozen.kind as "area" | "task_type", frozen.item, frozen.target!);
    else if (frozen.kind !== "project")
      work = () => client.retireCategory(frozen.snapshot, frozen.kind as "area" | "task_type", frozen.item);
    else {
      impactLock.current = false;
      return;
    }
    run(label, async () => {
      try {
        await work();
      } finally {
        impactLock.current = false;
      }
    });
  };

  const page = useRef<HTMLElement | null>(null);
  useListMotion(
    page,
    snapshot
      ? itemsFor(snapshot, kind)
          .map((item) => `${item.archived ? "archived" : "active"}:${item.id}`)
          .join(",")
      : "",
    { context: kind },
  );

  if (!snapshot)
    return (
      <main className="page-shell management-page">
        <section
          className={`state-panel ${error ? "error-state" : "loading-state"}`}
          role={error ? "alert" : undefined}
        >
          <strong>{error ?? `正在加载${labels.title}…`}</strong>
          {error ? (
            <button type="button" onClick={() => void load()}>
              重试加载
            </button>
          ) : null}
        </section>
      </main>
    );

  const allItems = itemsFor(snapshot, kind);
  const activeItems = allItems.filter((item) => !item.archived);
  const archivedItems = allItems.filter((item) => item.archived);
  const version = collectionVersion(snapshot, kind);
  const create = () => {
    try {
      nameDraft.ensure();
      runBound(
        `${labels.singular}已创建`,
        { action: "create", kind, snapshot, id: nameDraft.record.current.newId, name, position: activeItems.length },
        () => nameDraft.settle(name, null),
      );
    } catch (cause) {
      setError(`分类名称草稿未安全保留：${cause instanceof Error ? cause.message : "本地存储不可用"}`);
    }
  };

  return (
    <main className="page-shell management-page" ref={page} data-motion-list="">
      <header className="hero">
        <div className="title-block">
          <h1>{labels.title}</h1>
        </div>
        <div className="summary">
          {onReturnTasks ? (
            <button type="button" onClick={() => requestProtectedLeave(onReturnTasks, "navigate")}>
              返回原任务详情
            </button>
          ) : null}
          <span>
            <strong>{activeItems.length}</strong> 使用中
          </span>
          <span>
            <strong>{activeItems.reduce((sum, item) => sum + item.taskCount, 0)}</strong> 关联任务
          </span>
        </div>
      </header>
      <section className="management-toolbar" aria-label={`${labels.title}新建`}>
        <label>
          新建{labels.singular}
          <input
            value={name}
            onChange={(event) => nameDraft.edit(event.target.value)}
            placeholder={`输入${labels.singular}名称`}
          />
        </label>
        <button
          className="primary-action"
          type="button"
          disabled={busy || Boolean(operation) || !name.trim()}
          onClick={create}
        >
          新建
        </button>
      </section>
      {error ? (
        <p className="inline-error" role="alert">
          {error}
        </p>
      ) : null}
      {nameDraft.error ? (
        <p className="inline-error" role="alert">
          {nameDraft.error}
        </p>
      ) : null}
      {nameDraft.invalid ? (
        <button type="button" onClick={nameDraft.recoverInvalid}>
          保留异常名称记录并重新开始
        </button>
      ) : null}
      {operation ? (
        <button
          type="button"
          disabled={busy}
          onClick={() => {
            if (operation.state === "explicit_failed") void correctBoundFailure();
            else runBound(operation.label);
          }}
        >
          {operation.state === "sync_pending"
            ? "重新同步已提交分类"
            : operation.state === "explicit_failed"
              ? "纠正明确失败的分类请求"
              : "核对并重试原分类请求"}
        </button>
      ) : null}
      {notice ? (
        <p className="save-notice" role="status">
          {notice}
        </p>
      ) : null}
      {targetNotice ? <p role="status">{targetNotice}</p> : null}
      <section className="management-list" aria-label={`使用中的${labels.title}`}>
        <h2>使用中</h2>
        {activeItems.length ? (
          activeItems.map((item, index) => (
            <ManagementRow
              key={item.id}
              item={item}
              items={activeItems}
              index={index}
              kind={kind}
              located={locatedId === item.id}
              onRecoveryIssue={reportRowIssue}
              snapshot={snapshot}
              busy={busy || Boolean(operation)}
              client={client}
              run={run}
              runBound={runBound}
              requestImpact={setPendingImpact}
              clearImpact={() => setPendingImpact(null)}
            />
          ))
        ) : (
          <p className="management-empty">暂无{labels.singular}。系统未分类桶始终可用且不作为普通条目显示。</p>
        )}
      </section>
      {pendingImpact ? (
        <section className="management-confirm">
          <DangerConfirm
            label="确认管理迁移"
            title={`${pendingImpact.action === "merge_category" ? "合并" : "退出"}${copy[pendingImpact.kind].singular}“${pendingImpact.item.name}”？`}
            detail={`目标：${pendingImpact.targetName}。影响：${pendingImpact.item.taskCount} 条任务（包含待办、进行中、已完成、已归档）。此操作全成或全不成。`}
            confirmLabel={pendingImpact.action === "merge_category" ? "确认合并" : "确认迁移并退出"}
            busy={busy}
            onConfirm={confirmImpact}
            onCancel={() => setPendingImpact(null)}
          />
        </section>
      ) : null}
      {kind === "project" && archivedItems.length ? (
        <section className="management-list" aria-label="已归档项目">
          <h2>已归档</h2>
          {archivedItems.map((item, index) => (
            <ManagementRow
              key={item.id}
              item={item}
              items={archivedItems}
              index={index}
              kind={kind}
              located={locatedId === item.id}
              onRecoveryIssue={reportRowIssue}
              snapshot={snapshot}
              busy={busy || Boolean(operation)}
              client={client}
              run={run}
              runBound={runBound}
              requestImpact={setPendingImpact}
              clearImpact={() => setPendingImpact(null)}
            />
          ))}
        </section>
      ) : null}
    </main>
  );
}
