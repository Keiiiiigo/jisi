import { type ClipboardEvent, useEffect, useRef, useState } from "react";
import { tauriWorkbenchClient, commandError } from "../home/workbench-client";
import { captureClient, type Idea, type IdeaNavigationRequest } from "./capture-client";
import { listJournals, removeJournal, writeJournal, type RecoveryJournalV1 } from "./recovery-journal";
import { clearIdeaEditDraft, readIdeaEditDraft, writeIdeaEditDraft } from "./idea-save-draft";
import { DangerConfirm } from "../../components/danger-confirm";
import {
  clipboardImage,
  prepareLocalIdeaImage,
  releaseLocalIdeaImage,
  uploadLocalIdeaImage,
  type LocalIdeaImage,
} from "./image-paste";
import {
  notifyLeaveProtectionChanged,
  registerLeaveProtection,
  requestProtectedLeave,
} from "../editing/leave-protection";
import { useBoundedRefresh } from "../../lib/use-bounded-refresh";
import { QuickCapture } from "./quick-capture";
import { useTrashUndo, type TrashedRoot } from "../trash/trash-undo";
import { useListMotion } from "../../lib/motion/use-list-motion";
import type { TrashCommandResult } from "../trash/trash-operation";

const EMPTY_COPY: Record<string, { title: string; detail: string }> = {
  inbox: { title: "还没有待整理的想法", detail: "先把念头记下来，分类和整理可以稍后再做。" },
  processed: { title: "还没有已处理的想法", detail: "整理过的想法会保留在这里，方便追溯去向。" },
  archived: { title: "还没有已归档的想法", detail: "暂时收起的想法会出现在这里。" },
  trash: { title: "回收站是空的", detail: "移入回收站的想法会保留在这里，并且可以恢复。" },
  all: { title: "还没有想法", detail: "从一句话开始，先记录，再决定它要去哪里。" },
};
type ConversionBinding = {
  ideaId: string;
  ideaVersion: number;
  targetType: "task" | "project" | "knowledge";
  payloadHash: string;
  conversionId: string;
  targetId: string;
  sourceHash?: string;
};
type StatusBinding = {
  action: "status" | "restore";
  ideaId: string;
  ideaVersion: number;
  sourceStatus: Idea["status"];
  sourcePreArchiveStatus: string | null;
  targetStatus: Idea["status"];
  expectedPreArchiveStatus: string | null;
  sourceHash: string;
};
type OwnIdeaBinding = ConversionBinding | StatusBinding;
const conversionSource = (idea: Idea) => ({
  title: idea.title,
  notes: idea.notes,
  tags: idea.tags,
  image: idea.image ?? null,
  createdAt: idea.createdAt,
});
const conversionRelationMatches = (idea: Idea, binding: ConversionBinding) =>
  idea.id === binding.ideaId &&
  idea.version === binding.ideaVersion + 1 &&
  idea.status === "processed" &&
  !idea.trashedAt &&
  idea.conversion?.id === binding.conversionId &&
  idea.conversion.targetId === binding.targetId &&
  idea.conversion.targetType === binding.targetType;
const statusSource = (idea: Idea) => ({
  ...conversionSource(idea),
  conversionRelation: idea.conversion
    ? { id: idea.conversion.id, targetType: idea.conversion.targetType, targetId: idea.conversion.targetId }
    : null,
});
const ownIdeaMatches = (idea: Idea, binding: OwnIdeaBinding) =>
  "action" in binding
    ? idea.id === binding.ideaId &&
      idea.version === binding.ideaVersion + 1 &&
      !idea.trashedAt &&
      idea.status === binding.targetStatus &&
      idea.preArchiveStatus === binding.expectedPreArchiveStatus
    : conversionRelationMatches(idea, binding);
const conversionPayload = (idea: Idea, targetType: ConversionBinding["targetType"]) => ({
  title: idea.title,
  body: targetType === "knowledge" ? idea.notes || "由想法转换" : "",
  tags: idea.tags,
});
const digest = async (value: unknown) => {
  const bytes = new TextEncoder().encode(JSON.stringify(value));
  const hash = await crypto.subtle.digest("SHA-256", bytes);
  return Array.from(new Uint8Array(hash), (x) => x.toString(16).padStart(2, "0")).join("");
};

const ideaStatusLabel: Record<string, string> = { inbox: "待整理", processed: "已处理", archived: "已归档" };

export function IdeasPage({
  onOpenTask,
  onOpenTarget,
}: { onOpenTask?: (taskId: string) => void; onOpenTarget?: (request: IdeaNavigationRequest) => void } = {}) {
  const [store, setStore] = useState("");
  const [ideas, setIdeas] = useState<Idea[]>([]);
  const [status, setStatus] = useState<string | null>("inbox");
  const [query, setQuery] = useState("");
  const [selected, setSelected] = useState<Idea | null>(null);
  const [notice, setNotice] = useState("");
  const mounted = useRef(true);
  const requestSequence = useRef(0);
  const listFlight = useRef<Promise<void> | null>(null);
  const listAgain = useRef(false);
  const commitSync = useRef<{ id: string; version: number } | null>(null);
  // Only defers classification while the original conversion is being proved;
  // this is not a receipt or a substitute for the authoritative readback.
  const ownConversion = useRef<{ binding: OwnIdeaBinding; generation: string; confirmed: boolean } | null>(null);
  const intent = useRef({ status, query });
  if (intent.current.status !== status || intent.current.query !== query) {
    ++requestSequence.current;
    if (listFlight.current) listAgain.current = true;
  }
  intent.current = { status, query };
  const storeRef = useRef("");
  const boundaryRef = useRef(-1);
  const selectedRef = useRef(selected);
  selectedRef.current = selected;
  const [externalIdea, setExternalIdea] = useState<Idea | null>(null);
  const [externalNotice, setExternalNotice] = useState("");
  const [loadError, setLoadError] = useState("");
  const [editorEpoch, setEditorEpoch] = useState(0);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      ++requestSequence.current;
      listAgain.current = false;
    };
  }, []);
  const load = (
    nextStatus = intent.current.status,
    nextQuery = intent.current.query,
    syncOwnCommit: { id: string; version: number } | null = null,
  ): Promise<void> => {
    ++requestSequence.current;
    intent.current = { status: nextStatus, query: nextQuery };
    if (syncOwnCommit) commitSync.current = syncOwnCommit;
    if (listFlight.current) {
      listAgain.current = true;
      return listFlight.current;
    }
    const drain = async () => {
      do {
        listAgain.current = false;
        const request = requestSequence.current;
        const requested = intent.current;
        const current = () =>
          mounted.current &&
          request === requestSequence.current &&
          requested.status === intent.current.status &&
          requested.query === intent.current.query;
        let context;
        try {
          context = await tauriWorkbenchClient.bootstrap("project", "priority");
        } catch (cause) {
          if (!current()) continue;
          throw cause;
        }
        if (!current()) continue;
        let result;
        try {
          result =
            requested.status === "trash"
              ? await captureClient.listTrashedIdeas(requested.query)
              : await captureClient.listIdeas(requested.status, requested.query, true);
        } catch (cause) {
          if (!current()) continue;
          throw cause;
        }
        if (!current()) continue;
        if (result.storeGeneration && result.storeGeneration !== context.storeGeneration)
          throw new Error("数据存储已变化，请重试刷新。");
        const changedGeneration = Boolean(storeRef.current && storeRef.current !== context.storeGeneration);
        if (changedGeneration && selectedRef.current)
          throw new Error("数据存储已换代；本地输入与原操作已保留，请先处理编辑内容后重新打开页面。");
        if (!changedGeneration && result.readBoundary < boundaryRef.current) continue;
        storeRef.current = context.storeGeneration;
        boundaryRef.current = result.readBoundary;
        setStore(context.storeGeneration);
        setIdeas(result.ideas);
        setLoadError("");
        const old = selectedRef.current;
        if (old) {
          const latest = result.ideas.find((item) => item.id === old.id);
          const own = ownConversion.current;
          const ownTarget = own && ("action" in own.binding ? own.binding.targetStatus : "processed");
          const awaitingOwn =
            own?.generation === context.storeGeneration &&
            own.binding.ideaId === old.id &&
            (latest
              ? ownIdeaMatches(latest, own.binding)
              : Boolean(requested.status && requested.status !== ownTarget));
          if (awaitingOwn) {
            /* The conversion readback, not this list, advances the editor. */
          } else if (
            latest &&
            commitSync.current?.id === old.id &&
            commitSync.current.version === old.version &&
            latest.version === old.version + 1
          )
            setSelected(latest);
          else if (!latest || latest.version > old.version) {
            setExternalIdea(latest ?? null);
            setExternalNotice(
              latest
                ? "想法在其他窗口已更新；本地输入和原版本已保留。"
                : "想法已离开当前筛选；编辑内容仍保留，请核对最新状态。",
            );
          }
        }
        commitSync.current = null;
      } while (listAgain.current && mounted.current);
    };
    const pending = drain()
      .catch((cause) => {
        commitSync.current = null;
        if (mounted.current) setLoadError(`刷新失败，已保留当前内容：${commandError(cause).detail}`);
        throw cause;
      })
      .finally(() => {
        if (listFlight.current === pending) listFlight.current = null;
      });
    listFlight.current = pending;
    return pending;
  };
  const backgroundRefresh = useBoundedRefresh(
    async () => {
      await load();
    },
    JSON.stringify([status, query]),
  );
  const refreshFeedback =
    loadError || externalNotice ? (
      <section className="save-notice warning" role="status">
        <span>{loadError || externalNotice}</span>
        <div className="restore-confirm-actions">
          <button type="button" onClick={() => void backgroundRefresh.refresh().catch(() => undefined)}>
            重试刷新想法
          </button>
          {externalIdea ? (
            <button
              type="button"
              onClick={() => {
                if (readIdeaEditDraft(selectedRef.current?.id ?? "")) {
                  setExternalNotice("已保留本地草稿和原版本；请先处理草稿或完成原操作对账，再打开最新版。");
                  return;
                }
                requestProtectedLeave(() => {
                  setSelected(externalIdea);
                  setEditorEpoch((value) => value + 1);
                  setExternalNotice("");
                  setExternalIdea(null);
                }, "switch-object");
              }}
            >
              查看最新想法
            </button>
          ) : null}
        </div>
      </section>
    ) : null;
  const run = async (action: () => Promise<unknown>, success = "已保存") => {
    const savedObject = selectedRef.current;
    try {
      await action();
      setNotice(success);
      try {
        await load(undefined, undefined, savedObject);
      } catch (error) {
        const result = commandError(error);
        setNotice(`${success}，但列表刷新失败：${result.detail || result.code}`);
      }
      return true;
    } catch (error) {
      const result = commandError(error);
      setNotice(`${result.code}：${result.detail}`);
      return false;
    }
  };

  const ideaList = useRef<HTMLDivElement | null>(null);
  useListMotion(ideaList, ideas.map((idea) => idea.id).join(","), { context: `${status}|${query.trim()}` });
  const trashUndo = useTrashUndo({
    storeGeneration: store,
    onRestored: () => load().catch(() => undefined),
    // Same restore command the trash view uses, at the post-move version.
    restore: async (generation, root) =>
      (await captureClient.restoreFromTrash(generation, { id: root.id, version: root.trashedVersion } as Idea)) as {
        outcome: string;
      },
  });
  const captureRow = useRef<HTMLElement>(null);
  const focusCapture = () => {
    const input = captureRow.current?.querySelector<HTMLInputElement>('input[aria-label="快速记录内容"]');
    if (!input) return;
    if (typeof input.scrollIntoView === "function") input.scrollIntoView({ block: "center", behavior: "smooth" });
    input.focus();
  };

  const empty = EMPTY_COPY[status ?? "all"];
  const isSearchEmpty = Boolean(query.trim());

  return (
    <main className="page-shell ideas-page">
      <header className="hero">
        <div className="title-block">
          <h1>想法收件箱</h1>
        </div>
        <div className="summary">
          <span>
            <strong>{ideas.length}</strong> 条想法
          </span>
        </div>
      </header>

      <section className="home-capture-row idea-capture-row" aria-label="快速记录" ref={captureRow}>
        {store ? (
          <QuickCapture
            storeGeneration={store}
            defaultKind="idea"
            onCommitted={async () => {
              await load().catch(() => undefined);
            }}
          />
        ) : null}
      </section>

      <section className="idea-toolbar" aria-label="想法筛选与搜索">
        <div className="segmented-control">
          {[
            ["inbox", "收件箱"],
            ["processed", "已处理"],
            ["archived", "已归档"],
            [null, "全部"],
            ["trash", "回收站"],
          ].map(([value, label]) => (
            <button key={String(value)} aria-pressed={status === value} onClick={() => setStatus(value)}>
              {label}
            </button>
          ))}
        </div>
        <input
          aria-label="搜索想法"
          placeholder="搜索标题、备注或标签"
          value={query}
          onChange={(event) => setQuery(event.target.value)}
        />
      </section>

      <section className="idea-layout">
        <div className="idea-list" ref={ideaList} data-motion-list="">
          {ideas.map((idea) => (
            <button
              key={idea.id}
              className="idea-card"
              data-motion-key={`idea:${idea.id}`}
              aria-current={selected?.id === idea.id}
              onClick={() => {
                if (selectedRef.current?.id === idea.id) return;
                requestProtectedLeave(() => {
                  setSelected(idea);
                  setExternalIdea(null);
                  setExternalNotice("");
                }, "switch-object");
              }}
            >
              <strong>{idea.title}</strong>
              <span>
                {idea.image ? "▣ 截图 · " : ""}
                {ideaStatusLabel[idea.status] ?? idea.status}
              </span>
              <p>{idea.notes || "暂无备注"}</p>
              <small>{idea.tags.join(" / ")}</small>
            </button>
          ))}
          {!ideas.length ? (
            <div className="idea-empty-state">
              <strong>{isSearchEmpty ? "没有匹配的想法" : empty.title}</strong>
              <p>{isSearchEmpty ? "换个关键词，或直接记录一个新的想法。" : empty.detail}</p>
              <button type="button" onClick={focusCapture}>
                记录一个想法
              </button>
            </div>
          ) : null}
        </div>
        {selected ? (
          <IdeaEditor
            key={`${selected.id}:${editorEpoch}`}
            refreshFeedback={refreshFeedback}
            idea={selected}
            store={store}
            run={run}
            close={() => requestProtectedLeave(() => setSelected(null), "close")}
            notify={setNotice}
            onTrashed={async (root) => {
              setNotice("");
              // Forget the closed editor now, so the refresh below does not report it as "left the filter".
              selectedRef.current = null;
              setSelected(null);
              trashUndo.show(root);
              await load().catch(() => undefined);
            }}
            onOpenTask={onOpenTask}
            onOpenTarget={onOpenTarget}
            onConversionPending={(binding) => {
              if (mounted.current && selectedRef.current?.id === binding.ideaId && storeRef.current === store)
                ownConversion.current = { binding, generation: store, confirmed: false };
            }}
            onConversionConfirmed={(latest, binding) => {
              if (
                !mounted.current ||
                storeRef.current !== store ||
                selectedRef.current?.id !== binding.ideaId ||
                (selectedRef.current.version !== binding.ideaVersion && !ownIdeaMatches(selectedRef.current, binding))
              )
                return false;
              ownConversion.current = { binding, generation: store, confirmed: true };
              selectedRef.current = latest;
              setSelected(latest);
              setExternalIdea(null);
              setExternalNotice("");
              setNotice("action" in binding ? "想法状态已保存" : "想法已原子转换");
              setIdeas((current) =>
                current
                  .map((item) => (item.id === latest.id ? latest : item))
                  .filter((item) => !intent.current.status || item.status === intent.current.status),
              );
              return true;
            }}
          />
        ) : (
          refreshFeedback
        )}
      </section>
      {notice ? (
        <p className="save-notice" role="status">
          {notice}
        </p>
      ) : null}
      {trashUndo.toast}
    </main>
  );
}

function IdeaEditor({
  idea,
  store,
  run,
  close,
  onOpenTask,
  onOpenTarget,
  refreshFeedback,
  onConversionPending,
  onConversionConfirmed,
  onTrashed,
  notify,
}: {
  idea: Idea;
  store: string;
  run: (action: () => Promise<unknown>, success?: string) => Promise<boolean>;
  close: () => void;
  /** Called once a move to the trash is committed: the page refreshes, closes the editor and offers 「撤销」. */
  onTrashed: (root: TrashedRoot) => Promise<void>;
  notify: (message: string) => void;
  onOpenTask?: (taskId: string) => void;
  onOpenTarget?: (request: IdeaNavigationRequest) => void;
  refreshFeedback?: React.ReactNode;
  onConversionPending: (binding: OwnIdeaBinding) => void;
  onConversionConfirmed: (latest: Idea, binding: OwnIdeaBinding) => boolean;
}) {
  const navigationCurrent = useRef({ mounted: true, id: idea.id, store });
  navigationCurrent.current.id = idea.id;
  navigationCurrent.current.store = store;
  useEffect(() => {
    navigationCurrent.current.mounted = true;
    return () => {
      navigationCurrent.current.mounted = false;
    };
  }, []);
  const conversion = idea.conversion;
  const snapshot = conversion?.targetSnapshot;
  const hint = snapshot?.openHint;
  const expectedRoute =
    conversion?.targetType === "task"
      ? "tasks.detail"
      : conversion?.targetType === "project"
        ? "projects.management"
        : conversion?.targetType === "knowledge"
          ? "knowledge.editor"
          : null;
  const canOpen = Boolean(
    hint &&
      expectedRoute === hint.route &&
      hint.targetId === conversion?.targetId &&
      (snapshot?.availability === "active" || snapshot?.availability === "archived") &&
      (onOpenTarget || (hint.route === "tasks.detail" && onOpenTask)),
  );
  const openConversion = () => {
    if (!canOpen || !hint) return;
    const request: IdeaNavigationRequest = {
      requestId: crypto.randomUUID(),
      storeGeneration: store,
      hint: { ...hint },
    };
    const id = idea.id;
    requestProtectedLeave(() => {
      if (
        !navigationCurrent.current.mounted ||
        navigationCurrent.current.id !== id ||
        navigationCurrent.current.store !== request.storeGeneration
      )
        return;
      if (onOpenTarget) onOpenTarget(request);
      else if (request.hint.route === "tasks.detail") onOpenTask?.(request.hint.targetId);
    }, "navigate");
  };
  const recoveredEdit = useRef(readIdeaEditDraft(idea.id));
  const usableEdit = recoveredEdit.current?.baseVersion === idea.version ? recoveredEdit.current : null;
  const [title, setTitle] = useState(usableEdit?.title ?? idea.title);
  const [notes, setNotes] = useState(usableEdit?.notes ?? idea.notes);
  const [tags, setTags] = useState(usableEdit?.tags ?? idea.tags.join(" / "));
  const [target, setTarget] = useState<"task" | "project" | "knowledge">("task");
  const [confirming, setConfirming] = useState(false);
  const [conversionPending, setConversionPending] = useState(
    () =>
      listJournals<ConversionBinding>("idea.convert").find(
        (entry) => entry.binding.ideaId === idea.id && entry.storeGeneration === store,
      ) ?? null,
  );
  const conversionPendingRef = useRef(conversionPending);
  conversionPendingRef.current = conversionPending;
  const conversionLock = useRef(false);
  const acknowledgedConversion = useRef<string | null>(null);
  const conversionCompletion = useRef<Promise<void> | null>(null);
  const [conversionBusy, setConversionBusy] = useState(false);
  const [conversionNotice, setConversionNotice] = useState("");
  const [statusPending, setStatusPending] = useState(
    () =>
      listJournals<StatusBinding>("idea.status").find(
        (entry) => entry.binding.ideaId === idea.id && entry.storeGeneration === store,
      ) ?? null,
  );
  const statusPendingRef = useRef(statusPending);
  statusPendingRef.current = statusPending;
  const acknowledgedStatus = useRef<string | null>(null);
  const [statusNotice, setStatusNotice] = useState("");
  const [imageSrc, setImageSrc] = useState("");
  const [pendingImage, setPendingImage] = useState<LocalIdeaImage | null>(null);
  const [imageNotice, setImageNotice] = useState("");
  const [confirmingImageRemoval, setConfirmingImageRemoval] = useState(false);
  const trashLock = useRef(false);
  const pendingImageRef = useRef(pendingImage);
  pendingImageRef.current = pendingImage;
  const savingRef = useRef(false);
  const editRevisionRef = useRef(0);
  const leaveProtectionId = `idea-editor:${idea.id}`;
  const leaveInstanceToken = useRef({}).current;
  const saveCompletionRef = useRef<Promise<void> | null>(null);
  const editRef = useRef({ title, notes, tags });
  editRef.current = { title, notes, tags };
  const parsedTags = () =>
    tags
      .split("/")
      .map((value) => value.trim())
      .filter(Boolean);
  const isTrashed = Boolean(idea.trashedAt);
  const persistEdit = (next: { title: string; notes: string; tags: string }) => {
    const old = readIdeaEditDraft(idea.id);
    const clean = next.title === idea.title && next.notes === idea.notes && next.tags === idea.tags.join(" / ");
    if (clean && !old?.pendingOperationId) {
      clearIdeaEditDraft(idea.id);
      return;
    }
    writeIdeaEditDraft({
      ideaId: idea.id,
      baseVersion: idea.version,
      ...next,
      pendingOperationId: old?.pendingOperationId ?? null,
      pendingPayload: old?.pendingPayload ?? null,
      pendingPayloadHash: old?.pendingPayloadHash ?? null,
      state: old?.state ?? "editing",
    });
  };
  const markEditorChanged = () => {
    editRevisionRef.current += 1;
    notifyLeaveProtectionChanged(leaveProtectionId, leaveInstanceToken);
  };
  const saveEdit = async (forced = readIdeaEditDraft(idea.id)) => {
    if (
      savingRef.current ||
      conversionLock.current ||
      trashLock.current ||
      conversionPendingRef.current ||
      statusPendingRef.current
    )
      return false;
    savingRef.current = true;
    let resolveCompletion: () => void = () => {};
    saveCompletionRef.current = new Promise<void>((resolve) => {
      resolveCompletion = resolve;
    });
    try {
      const current = editRef.current;
      const payload = forced?.pendingPayload ?? {
        title: current.title,
        notes: current.notes,
        tags: current.tags
          .split("/")
          .map((value) => value.trim())
          .filter(Boolean),
      };
      const operationId = forced?.pendingOperationId ?? crypto.randomUUID();
      const payloadHash = await digest(payload);
      writeIdeaEditDraft({
        ideaId: idea.id,
        baseVersion: idea.version,
        ...current,
        pendingOperationId: operationId,
        pendingPayload: payload,
        pendingPayloadHash: payloadHash,
        state: "saving",
      });
      let failure: unknown;
      const ok = await run(async () => {
        try {
          await captureClient.updateIdea(store, idea, payload, operationId);
        } catch (error) {
          failure = error;
          throw error;
        }
      }, "想法已保存");
      if (ok) {
        const latest = editRef.current;
        const unchanged =
          (await digest({
            title: latest.title,
            notes: latest.notes,
            tags: latest.tags
              .split("/")
              .map((value) => value.trim())
              .filter(Boolean),
          })) === payloadHash;
        if (unchanged) clearIdeaEditDraft(idea.id);
        else
          writeIdeaEditDraft({
            ideaId: idea.id,
            baseVersion: idea.version + 1,
            ...latest,
            pendingOperationId: null,
            pendingPayload: null,
            pendingPayloadHash: null,
            state: "editing",
          });
        return true;
      }
      const problem = commandError(failure);
      const unknown = ["transport_error", "worker_unavailable", "storage_unavailable"].includes(problem.code);
      writeIdeaEditDraft({
        ideaId: idea.id,
        baseVersion: idea.version,
        ...editRef.current,
        pendingOperationId: unknown ? operationId : null,
        pendingPayload: unknown ? payload : null,
        pendingPayloadHash: unknown ? payloadHash : null,
        state: unknown ? "result_unknown" : "explicit_failed",
      });
      return false;
    } finally {
      savingRef.current = false;
      resolveCompletion();
      saveCompletionRef.current = null;
    }
  };
  useEffect(
    () =>
      registerLeaveProtection({
        id: leaveProtectionId,
        instanceToken: leaveInstanceToken,
        shouldProtect: () =>
          Boolean(pendingImageRef.current || savingRef.current || conversionLock.current || readIdeaEditDraft(idea.id)),
        revision: () => editRevisionRef.current,
        request: (continueLeave) => {
          void (async () => {
            if (pendingImageRef.current) {
              setImageNotice("新截图仍未保存；请先保存截图或取消替换。");
              return;
            }
            const pending = readIdeaEditDraft(idea.id);
            if (conversionCompletion.current) await conversionCompletion.current;
            if (saveCompletionRef.current) await saveCompletionRef.current;
            if (savingRef.current) {
              setImageNotice("想法仍在保存，当前页面已保留。");
              return;
            }
            if (pending?.pendingOperationId && !(await saveEdit(pending))) return;
            continueLeave();
          })();
        },
      }),
    [idea.id, store],
  );
  useEffect(() => {
    const pending = readIdeaEditDraft(idea.id);
    if (!pending?.pendingOperationId || !pending.pendingPayload) return;
    void captureClient
      .operation(pending.pendingOperationId)
      .then(async (receipt) => {
        if (receipt?.outcome === "committed") {
          const currentHash = await digest({
            title: pending.title,
            notes: pending.notes,
            tags: pending.tags
              .split("/")
              .map((value) => value.trim())
              .filter(Boolean),
          });
          if (currentHash === pending.pendingPayloadHash) clearIdeaEditDraft(idea.id);
          else
            writeIdeaEditDraft({
              ideaId: idea.id,
              baseVersion: idea.version + 1,
              title: pending.title,
              notes: pending.notes,
              tags: pending.tags,
              pendingOperationId: null,
              pendingPayload: null,
              pendingPayloadHash: null,
              state: "editing",
            });
          return;
        }
        if (receipt?.outcome === "explicit_failed") {
          writeIdeaEditDraft({
            ...pending,
            pendingOperationId: null,
            pendingPayload: null,
            pendingPayloadHash: null,
            state: "explicit_failed",
          });
          return;
        }
        await saveEdit(pending);
      })
      .catch(() => undefined);
  }, [idea.id, store]);
  useEffect(() => {
    let active = true;
    if (!idea.image) {
      setImageSrc("");
      return () => {
        active = false;
      };
    }
    void captureClient
      .readIdeaImage(idea.id)
      .then(({ image, dataBase64 }) => {
        if (active) setImageSrc(`data:${image.mimeType};base64,${dataBase64}`);
      })
      .catch((error) => {
        if (active) setImageNotice(`截图暂时无法读取：${commandError(error).detail}`);
      });
    return () => {
      active = false;
    };
  }, [idea.id, idea.version, idea.image?.assetDigest]);
  useEffect(() => () => releaseLocalIdeaImage(pendingImage), [pendingImage]);
  const pasteReplacement = async (event: ClipboardEvent<HTMLElement>) => {
    const file = clipboardImage(event);
    if (!file || isTrashed) return;
    event.preventDefault();
    try {
      const next = await prepareLocalIdeaImage(file);
      releaseLocalIdeaImage(pendingImage);
      pendingImageRef.current = next;
      setPendingImage(next);
      markEditorChanged();
      setImageNotice("新截图已预览，点击“保存截图”后替换");
    } catch (error) {
      setImageNotice(error instanceof Error ? error.message : "没有识别出可用图片");
    }
  };
  const saveImage = async () => {
    if (!pendingImage) return;
    try {
      const uploaded = await uploadLocalIdeaImage(pendingImage, captureClient.uploadIdeaImage);
      const ok = await run(
        () => captureClient.setIdeaImage(store, idea, uploaded),
        idea.image ? "截图已替换" : "截图已保存",
      );
      if (ok) {
        releaseLocalIdeaImage(pendingImage);
        setPendingImage(null);
        setImageNotice(idea.image ? "截图已替换" : "截图已保存");
      }
    } catch (error) {
      setImageNotice(`截图没有保存成功：${commandError(error).detail}`);
    }
  };
  const removeImage = async () => {
    const ok = await run(() => captureClient.setIdeaImage(store, idea, null), "截图已从想法移除");
    if (ok) {
      setConfirmingImageRemoval(false);
      setImageSrc("");
    }
  };
  const trash = async () => {
    if (
      trashLock.current ||
      savingRef.current ||
      conversionLock.current ||
      conversionPendingRef.current ||
      statusPendingRef.current
    )
      return;
    // Moving away would drop a replacement screenshot that only exists in this editor.
    if (pendingImageRef.current) {
      setImageNotice("新截图还没保存；请先保存截图或取消替换，再移入回收站。");
      return;
    }
    trashLock.current = true;
    try {
      const result = (await captureClient.trash(store, idea)) as TrashCommandResult | null | undefined;
      if (result && result.outcome !== "committed") {
        notify(
          result.outcome === "result_unknown"
            ? "还没确认是否已移入回收站，可以到回收站里看看。"
            : "没能移入回收站，想法还在原处。",
        );
        return;
      }
      await onTrashed({
        rootKind: "idea",
        id: idea.id,
        title: idea.title,
        trashedVersion: result?.objectVersion ?? idea.version + 1,
      });
    } catch (error) {
      // The command may have landed even though the answer was lost: say so instead of guessing.
      const problem = commandError(error);
      notify(
        `没能确认是否已移入回收站${problem.detail ? `（${problem.detail}）` : ""}，可以刷新列表或到回收站里看看。`,
      );
    } finally {
      trashLock.current = false;
    }
  };
  const restoreFromTrash = async () => {
    if (await run(() => captureClient.restoreFromTrash(store, idea), "想法已恢复")) close();
  };
  const preserveOwnEditor = (latest: Idea) => {
    const local = editRef.current;
    if (local.title !== latest.title || local.notes !== latest.notes || local.tags !== latest.tags.join(" / "))
      writeIdeaEditDraft({
        ideaId: latest.id,
        baseVersion: latest.version,
        ...local,
        pendingOperationId: null,
        pendingPayload: null,
        pendingPayloadHash: null,
        state: "editing",
      });
    else clearIdeaEditDraft(latest.id);
  };
  const finishConversion = async (
    entry: RecoveryJournalV1<ConversionBinding>,
    acknowledged: boolean,
    current: () => boolean,
  ) => {
    const binding = entry.binding;
    const uuid = /^[a-f0-9]{8}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{12}$/i;
    if (
      entry.storeGeneration !== store ||
      binding.ideaId !== idea.id ||
      ![entry.operationId, binding.ideaId, binding.conversionId, binding.targetId].every((id) => uuid.test(id)) ||
      !Number.isInteger(binding.ideaVersion) ||
      binding.ideaVersion < 1 ||
      !["task", "project", "knowledge"].includes(binding.targetType) ||
      !/^[a-f0-9]{64}$/.test(binding.sourceHash ?? "") ||
      !/^[a-f0-9]{64}$/.test(binding.payloadHash)
    )
      throw new Error("原转换记录不完整；已保留原身份，未重新派发。");
    onConversionPending(binding);
    if (!acknowledged) {
      const receipt = await captureClient.operation(entry.operationId);
      if (!current()) return;
      if (receipt && receipt.operationId !== entry.operationId) throw new Error("operation_conflict");
      if (receipt?.outcome === "explicit_failed") throw new Error("原转换已明确失败；原记录保留，请核对源想法。");
      {
        const source = await captureClient.getIdea(binding.ideaId);
        if (!current()) return;
        const payload = conversionPayload(source, binding.targetType);
        const originalSource =
          source.id === binding.ideaId &&
          source.version === binding.ideaVersion &&
          !source.trashedAt &&
          !source.conversion;
        const committedSource = receipt?.outcome === "committed" && conversionRelationMatches(source, binding);
        if (
          (!originalSource && !committedSource) ||
          (await digest(conversionSource(source))) !== binding.sourceHash ||
          (await digest(payload)) !== binding.payloadHash
        )
          throw new Error("operation_conflict：原冻结转换与当前源想法不匹配，未重新派发。");
        if (!current()) return;
        // A generic committed receipt does not prove capability/request binding.
        // Replay the exact original command; authority validates its identity.
        await captureClient.convert(
          store,
          { ...source, version: binding.ideaVersion },
          binding.targetType,
          payload.title,
          payload.body,
          payload.tags,
          { operationId: entry.operationId, conversionId: binding.conversionId, targetId: binding.targetId },
        );
        if (!current()) return;
        acknowledgedConversion.current = entry.operationId;
      }
    }
    const durable = writeJournal("idea.convert", entry.operationId, store, binding, "sync_pending");
    conversionPendingRef.current = durable;
    setConversionPending(durable);
    setConversionNotice("转换已提交，权威详情待同步；可核对原转换，不会新建第二对象。");
    const context = await tauriWorkbenchClient.bootstrap("project", "priority");
    if (!current()) return;
    if (context.storeGeneration !== store) throw new Error("数据存储已换代；原转换身份与本地输入保留。");
    const latest = await captureClient.getIdea(binding.ideaId);
    if (!current()) return;
    if (
      !conversionRelationMatches(latest, binding) ||
      (await digest(conversionSource(latest))) !== binding.sourceHash ||
      (await digest(conversionPayload(latest, binding.targetType))) !== binding.payloadHash
    )
      throw new Error("转换详情存在外部版本或绑定冲突；本地输入与原转换保留。");
    if (!current()) return;
    preserveOwnEditor(latest);
    if (!onConversionConfirmed(latest, binding)) return;
    removeJournal(entry.operationId);
    conversionPendingRef.current = null;
    setConversionPending(null);
    setConfirming(false);
    setConversionNotice("想法已原子转换；权威详情已同步。");
  };
  const convert = async (retry = false) => {
    if (conversionLock.current || savingRef.current || trashLock.current || statusPendingRef.current) return;
    if (!retry && conversionPendingRef.current) return;
    if (!retry && !confirming) {
      setConfirming(true);
      return;
    }
    if (!retry && (title !== idea.title || notes !== idea.notes || tags !== idea.tags.join(" / "))) {
      setConversionNotice("请先保存标题、备注和标签的修改，再转换。");
      return;
    }
    conversionLock.current = true;
    setConversionBusy(true);
    let complete: () => void = () => {};
    conversionCompletion.current = new Promise<void>((resolve) => {
      complete = resolve;
    });
    const context = navigationCurrent.current;
    const id = idea.id;
    const generation = store;
    const current = () =>
      context.mounted && navigationCurrent.current === context && context.id === id && context.store === generation;
    let entry = conversionPendingRef.current;
    const restoring = Boolean(entry);
    let ack = Boolean(entry && acknowledgedConversion.current === entry.operationId);
    try {
      if (!entry) {
        const payload = conversionPayload(idea, target);
        const binding: ConversionBinding = {
          ideaId: idea.id,
          ideaVersion: idea.version,
          targetType: target,
          payloadHash: await digest(payload),
          sourceHash: await digest(conversionSource(idea)),
          conversionId: crypto.randomUUID(),
          targetId: crypto.randomUUID(),
        };
        if (!current()) return;
        entry = writeJournal("idea.convert", crypto.randomUUID(), store, binding);
        conversionPendingRef.current = entry;
        setConversionPending(entry);
        onConversionPending(binding);
        await captureClient.convert(store, idea, target, payload.title, payload.body, payload.tags, {
          operationId: entry.operationId,
          conversionId: binding.conversionId,
          targetId: binding.targetId,
        });
        ack = true;
        acknowledgedConversion.current = entry.operationId;
        if (!current()) return;
      }
      await finishConversion(entry, ack, current);
    } catch (cause) {
      if (!current()) return;
      let persistenceFailure = "";
      if (entry && !restoring && conversionPendingRef.current?.state !== "sync_pending") {
        try {
          const pending = writeJournal(
            "idea.convert",
            entry.operationId,
            store,
            entry.binding,
            ack ? "sync_pending" : "result_unknown",
          );
          conversionPendingRef.current = pending;
          setConversionPending(pending);
        } catch {
          persistenceFailure = "；恢复记录更新失败，原耐久记录仍保留";
        }
      }
      const message = commandError(cause).detail || String(cause);
      setConversionNotice(
        `${ack || conversionPendingRef.current?.state === "sync_pending" ? "转换已提交，详情待同步" : "转换结果待确认"}：${message}${persistenceFailure}；原操作和输入保留，请核对原转换。`,
      );
    } finally {
      conversionLock.current = false;
      complete();
      conversionCompletion.current = null;
      if (current()) setConversionBusy(false);
    }
  };

  const changeStatus = async (action: StatusBinding["action"], targetStatus?: Idea["status"], retry = false) => {
    if (
      conversionLock.current ||
      savingRef.current ||
      trashLock.current ||
      conversionPendingRef.current ||
      (!retry && statusPendingRef.current)
    )
      return;
    conversionLock.current = true;
    setConversionBusy(true);
    let complete: () => void = () => {};
    conversionCompletion.current = new Promise<void>((resolve) => {
      complete = resolve;
    });
    const context = navigationCurrent.current;
    const id = idea.id;
    const generation = store;
    const current = () =>
      context.mounted && navigationCurrent.current === context && context.id === id && context.store === generation;
    let entry = statusPendingRef.current;
    const restoring = Boolean(entry);
    let ack = Boolean(entry && acknowledgedStatus.current === entry.operationId);
    try {
      if (!entry) {
        const target = action === "restore" ? (idea.preArchiveStatus ?? "inbox") : targetStatus;
        if (
          !target ||
          !["inbox", "processed", "archived"].includes(target) ||
          (action === "restore" && (idea.status !== "archived" || target === "archived"))
        )
          throw new Error("归档前状态不合法；原输入保留，未派发。");
        const binding: StatusBinding = {
          action,
          ideaId: idea.id,
          ideaVersion: idea.version,
          sourceStatus: idea.status,
          sourcePreArchiveStatus: idea.preArchiveStatus,
          targetStatus: target as Idea["status"],
          expectedPreArchiveStatus:
            target === "archived" ? (idea.status === "processed" ? "processed" : "inbox") : null,
          sourceHash: await digest(statusSource(idea)),
        };
        if (!current()) return;
        entry = writeJournal("idea.status", crypto.randomUUID(), store, binding);
        statusPendingRef.current = entry;
        setStatusPending(entry);
        onConversionPending(binding);
        if (action === "restore") await captureClient.restore(store, idea, entry.operationId);
        else await captureClient.status(store, idea, binding.targetStatus, entry.operationId);
        ack = true;
        acknowledgedStatus.current = entry.operationId;
        if (!current()) return;
      }
      const binding = entry.binding;
      const uuid = /^[a-f0-9]{8}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{12}$/i;
      const targets = ["inbox", "processed", "archived"];
      const expectedTarget =
        binding.action === "restore" ? (binding.sourcePreArchiveStatus ?? "inbox") : binding.targetStatus;
      const expectedPre =
        binding.targetStatus === "archived" ? (binding.sourceStatus === "processed" ? "processed" : "inbox") : null;
      if (
        entry.storeGeneration !== store ||
        binding.ideaId !== idea.id ||
        ![entry.operationId, binding.ideaId].every((value) => uuid.test(value)) ||
        !Number.isInteger(binding.ideaVersion) ||
        binding.ideaVersion < 1 ||
        !["status", "restore"].includes(binding.action) ||
        !targets.includes(binding.sourceStatus) ||
        !targets.includes(binding.targetStatus) ||
        binding.targetStatus !== expectedTarget ||
        binding.expectedPreArchiveStatus !== expectedPre ||
        !/^[a-f0-9]{64}$/.test(binding.sourceHash)
      )
        throw new Error("原状态操作记录不完整；原记录保留，未重新派发。");
      onConversionPending(binding);
      if (!ack) {
        const receipt = await captureClient.operation(entry.operationId);
        if (!current()) return;
        if (receipt && receipt.operationId !== entry.operationId) throw new Error("operation_conflict");
        if (receipt?.outcome === "explicit_failed") throw new Error("原状态操作已明确失败；原记录与输入保留。");
        const source = await captureClient.getIdea(binding.ideaId);
        if (!current()) return;
        const original =
          source.id === binding.ideaId &&
          source.version === binding.ideaVersion &&
          !source.trashedAt &&
          source.status === binding.sourceStatus &&
          source.preArchiveStatus === binding.sourcePreArchiveStatus;
        const committed = receipt?.outcome === "committed" && ownIdeaMatches(source, binding);
        if ((!original && !committed) || (await digest(statusSource(source))) !== binding.sourceHash)
          throw new Error("operation_conflict：当前源想法不匹配原状态请求，未重新派发。");
        if (!current()) return;
        // restore_idea delegates to the exact same idea_status:id:base:target
        // binding. Its committed retry uses set-status, proved by Rust parity.
        if (original && binding.action === "restore") await captureClient.restore(store, source, entry.operationId);
        else
          await captureClient.status(
            store,
            { ...source, version: binding.ideaVersion },
            binding.targetStatus,
            entry.operationId,
          );
        if (!current()) return;
        ack = true;
        acknowledgedStatus.current = entry.operationId;
      }
      const durable = writeJournal("idea.status", entry.operationId, store, binding, "sync_pending");
      statusPendingRef.current = durable;
      setStatusPending(durable);
      setStatusNotice("状态操作已提交，详情待同步；可核对原状态操作。");
      const active = await tauriWorkbenchClient.bootstrap("project", "priority");
      if (!current()) return;
      if (active.storeGeneration !== store) throw new Error("数据存储已换代；原状态操作与输入保留。");
      const latest = await captureClient.getIdea(binding.ideaId);
      if (!current()) return;
      if (!ownIdeaMatches(latest, binding) || (await digest(statusSource(latest))) !== binding.sourceHash)
        throw new Error("状态详情存在外部版本或绑定冲突；原操作和输入保留。");
      if (!current()) return;
      preserveOwnEditor(latest);
      if (!onConversionConfirmed(latest, binding)) return;
      removeJournal(entry.operationId);
      statusPendingRef.current = null;
      setStatusPending(null);
      setStatusNotice("想法状态已保存；权威详情已同步。");
    } catch (cause) {
      if (!current()) return;
      let persistenceFailure = "";
      if (entry && !restoring && statusPendingRef.current?.state !== "sync_pending") {
        try {
          const durable = writeJournal(
            "idea.status",
            entry.operationId,
            store,
            entry.binding,
            ack ? "sync_pending" : "result_unknown",
          );
          statusPendingRef.current = durable;
          setStatusPending(durable);
        } catch {
          persistenceFailure = "；恢复记录更新失败，原耐久记录仍保留";
        }
      }
      setStatusNotice(
        `${ack || statusPendingRef.current?.state === "sync_pending" ? "状态操作已提交，详情待同步" : "状态结果待确认"}：${commandError(cause).detail || String(cause)}${persistenceFailure}；请核对原状态操作。`,
      );
    } finally {
      conversionLock.current = false;
      complete();
      conversionCompletion.current = null;
      if (current()) setConversionBusy(false);
    }
  };

  return (
    <aside className="detail-panel idea-editor">
      <div className="panel-header">
        <div>
          <h2>{idea.title}</h2>
        </div>
        <button onClick={close}>×</button>
      </div>
      <div className="idea-editor-body">
        {refreshFeedback}
        {conversionNotice || conversionPending ? (
          <p role="status">{conversionNotice || "已保留原转换；请显式核对原转换，不会自动派发。"}</p>
        ) : null}
        {conversionPending ? (
          <div className="idea-editor-image-actions">
            <button type="button" disabled={conversionBusy} onClick={() => void convert(true)}>
              {conversionBusy ? "正在核对原转换…" : "核对原转换"}
            </button>
          </div>
        ) : null}
        {statusNotice || statusPending ? (
          <p role="status">{statusNotice || "原状态操作已保留；请显式核对，不会自动派发。"}</p>
        ) : null}
        {statusPending ? (
          <div className="idea-editor-image-actions">
            <button
              type="button"
              disabled={conversionBusy}
              onClick={() => void changeStatus(statusPending.binding.action, statusPending.binding.targetStatus, true)}
            >
              {conversionBusy ? "正在核对原状态操作…" : "核对原状态操作"}
            </button>
          </div>
        ) : null}
        <section className="idea-editor-section idea-editor-meta" aria-label="想法状态">
          <span>{isTrashed ? "回收站" : (ideaStatusLabel[idea.status] ?? idea.status)}</span>
          <span>更新于 {new Date(idea.updatedAt).toLocaleString()}</span>
        </section>
        {isTrashed ? <p className="idea-trash-note">这条想法仍保留原文、标签和转换关联，恢复后回到原状态。</p> : null}
        <section className="idea-editor-section idea-editor-fields">
          <label>
            标题
            <input
              value={title}
              readOnly={isTrashed}
              onChange={(event) => {
                const next = { title: event.target.value, notes, tags };
                setTitle(next.title);
                persistEdit(next);
                markEditorChanged();
              }}
            />
          </label>
          <label>
            备注
            <textarea
              rows={8}
              value={notes}
              readOnly={isTrashed}
              onChange={(event) => {
                const next = { title, notes: event.target.value, tags };
                setNotes(next.notes);
                persistEdit(next);
                markEditorChanged();
              }}
            />
          </label>
          <label>
            标签
            <input
              value={tags}
              readOnly={isTrashed}
              onChange={(event) => {
                const next = { title, notes, tags: event.target.value };
                setTags(next.tags);
                persistEdit(next);
                markEditorChanged();
              }}
              placeholder="用 / 分隔"
            />
          </label>
        </section>
        <section className="idea-editor-section idea-editor-image" aria-label="想法截图">
          <div className="idea-editor-image-heading">
            <h3>截图</h3>
            <span>PNG / JPEG / WebP · 最大 15 MB</span>
          </div>
          {pendingImage ? (
            <img src={pendingImage.previewUrl} alt="待保存的新截图" />
          ) : imageSrc ? (
            <img src={imageSrc} alt={`${idea.title} 的截图`} />
          ) : null}
          {!isTrashed ? (
            <div className="idea-image-paste-target" tabIndex={0} onPaste={(event) => void pasteReplacement(event)}>
              {idea.image || pendingImage ? "聚焦这里并按 ⌘V，可替换截图" : "聚焦这里并按 ⌘V，粘贴一张截图"}
            </div>
          ) : null}
          {!isTrashed ? (
            <div className="idea-editor-image-actions">
              {pendingImage ? (
                <>
                  <button type="button" className="primary-action" onClick={() => void saveImage()}>
                    保存截图
                  </button>
                  <button
                    type="button"
                    onClick={() => {
                      releaseLocalIdeaImage(pendingImage);
                      pendingImageRef.current = null;
                      setPendingImage(null);
                      markEditorChanged();
                      setImageNotice("");
                    }}
                  >
                    取消替换
                  </button>
                </>
              ) : null}
              {idea.image && !pendingImage ? (
                <button type="button" className="danger-action" onClick={() => setConfirmingImageRemoval(true)}>
                  移除截图
                </button>
              ) : null}
            </div>
          ) : null}
          {imageNotice ? <p role="status">{imageNotice}</p> : null}
          {confirmingImageRemoval ? (
            <DangerConfirm
              label="确认移除想法截图"
              title="从这条想法移除截图？"
              detail="想法文字不会改变；图片将不再显示在这条想法中。"
              confirmLabel="确认移除"
              onConfirm={() => void removeImage()}
              onCancel={() => setConfirmingImageRemoval(false)}
            />
          ) : null}
        </section>
        {!isTrashed && !idea.conversion && idea.status !== "archived" ? (
          <section className="conversion-box idea-editor-section">
            <h3>转换为真对象</h3>
            <select
              aria-label="转换目标"
              value={target}
              disabled={conversionBusy || Boolean(conversionPending) || Boolean(statusPending)}
              onChange={(event) => setTarget(event.target.value as typeof target)}
            >
              <option value="task">任务</option>
              <option value="project">项目</option>
              <option value="knowledge">知识卡</option>
            </select>
            {confirming ? (
              <p role="alert">将创建「{title}」并把本想法标为已处理。创建与源追溯将在同一事务完成。</p>
            ) : null}
            <button
              disabled={conversionBusy || Boolean(conversionPending) || Boolean(statusPending)}
              onClick={() => void convert()}
            >
              {confirming ? "确认创建并转换" : "预览转换"}
            </button>
            {confirming ? <button onClick={() => setConfirming(false)}>取消</button> : null}
          </section>
        ) : conversion ? (
          <div className="source-trace">
            {snapshot ? (
              <>
                已转换为 {snapshot.title ?? conversion.targetId} ·{" "}
                {
                  {
                    active: "活动",
                    archived: "已归档",
                    retired: "已退出",
                    trashed: "已移入回收站",
                    missing: "目标不存在",
                  }[snapshot.availability]
                }
                {canOpen ? (
                  <button type="button" onClick={openConversion}>
                    {conversion.targetType === "task"
                      ? "打开任务"
                      : conversion.targetType === "project"
                        ? "打开项目"
                        : "打开知识卡"}
                  </button>
                ) : (
                  <p>原转换关系仍保留；当前目标不可打开。</p>
                )}
              </>
            ) : (
              <>
                已转换为 {conversion.targetType} · {conversion.targetId}；目标状态暂不可读。
              </>
            )}
          </div>
        ) : null}
      </div>
      <footer className="idea-editor-actions">
        {isTrashed ? (
          <button className="primary-action" onClick={() => void restoreFromTrash()}>
            恢复想法
          </button>
        ) : (
          <>
            <button
              className="primary-action"
              disabled={conversionBusy || Boolean(conversionPending) || Boolean(statusPending)}
              onClick={() => void saveEdit()}
            >
              保存修改
            </button>
            {idea.status !== "processed" ? (
              <button
                disabled={conversionBusy || Boolean(conversionPending) || Boolean(statusPending)}
                onClick={() => void changeStatus("status", "processed")}
              >
                标为已处理
              </button>
            ) : (
              <button
                disabled={conversionBusy || Boolean(conversionPending) || Boolean(statusPending)}
                onClick={() => void changeStatus("status", "inbox")}
              >
                退回收件箱
              </button>
            )}
            {idea.status !== "archived" ? (
              <button
                disabled={conversionBusy || Boolean(conversionPending) || Boolean(statusPending)}
                onClick={() => void changeStatus("status", "archived")}
              >
                归档
              </button>
            ) : (
              <button
                disabled={conversionBusy || Boolean(conversionPending) || Boolean(statusPending)}
                onClick={() => void changeStatus("restore")}
              >
                恢复归档前状态
              </button>
            )}
            <button
              className="danger-action"
              onClick={() => {
                setConfirming(false);
                void trash();
              }}
            >
              移入回收站
            </button>
          </>
        )}
      </footer>
    </aside>
  );
}
