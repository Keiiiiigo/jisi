import { useEffect, useMemo, useRef, useState } from "react";
import { commandError } from "../home/workbench-client";
import type { IdeaNavigationRequest } from "../capture/capture-client";
import { DangerConfirm } from "../../components/danger-confirm";
import { listJournals, removeJournal, writeJournal, type RecoveryJournalV1 } from "../capture/recovery-journal";
import type { TrashCommandResult, TrashMoveBinding } from "../trash/trash-operation";
import { useTrashUndo, type TrashedRoot } from "../trash/trash-undo";
import { useListMotion } from "../../lib/motion/use-list-motion";
import {
  cancelProtectedLeave,
  notifyLeaveProtectionChanged,
  registerLeaveProtection,
  requestProtectedLeave,
  type LeaveReason,
} from "../editing/leave-protection";
import {
  imageAssetUrl,
  imageObjectKey,
  isImageLink,
  tauriKnowledgeClient,
  type KnowledgeCard,
  type KnowledgeClient,
  type KnowledgeContext,
  type KnowledgeLink,
  type KnowledgePayload,
  type KnowledgeRelation,
} from "./knowledge-client";
import { imageFiles, prepareLocalImage, uploadLocalIdeaImage } from "../capture/image-paste";
import { DEFAULT_AUTO_SAVE_DELAY_MS } from "../../lib/auto-save";

const emptyContext: KnowledgeContext = { storeGeneration: "", projects: [], tasks: [] };
const emptyPayload = (): KnowledgePayload => ({ title: "", body: "", links: [], tags: [], relations: [] });
const newId = () => crypto.randomUUID();
export const MAX_CARD_IMAGES = 30;

function KnowledgeImage({
  client,
  link,
  cache,
}: {
  client: KnowledgeClient;
  link: KnowledgeLink;
  cache: Map<string, string>;
}) {
  const objectKey = imageObjectKey(link);
  const [src, setSrc] = useState<string | null>(() => cache.get(objectKey) ?? null);
  const [failed, setFailed] = useState(false);
  useEffect(() => {
    if (cache.has(objectKey)) {
      setSrc(cache.get(objectKey)!);
      return;
    }
    let active = true;
    client
      .readImage(objectKey)
      .then((image) => {
        const url = `data:${image.mimeType};base64,${image.dataBase64}`;
        cache.set(objectKey, url);
        if (active) setSrc(url);
      })
      .catch(() => {
        if (active) setFailed(true);
      });
    return () => {
      active = false;
    };
  }, [client, objectKey, cache]);
  if (failed) return <span className="image-missing">图片读取失败</span>;
  if (!src) return <span className="image-loading">加载中…</span>;
  return <img src={src} alt={link.label ?? "知识卡图片"} />;
}

interface EditorTarget {
  cardId: string;
  draftId?: string;
  isNew?: boolean;
  successfulOnly?: boolean;
  initialCard?: KnowledgeCard;
  navigationId?: string;
}
interface PendingSave {
  operationId: string;
  baseVersion: number;
  payload: KnowledgePayload;
}

function relationKey(relation: Pick<KnowledgeRelation, "targetType" | "targetId">) {
  return `${relation.targetType}:${relation.targetId}`;
}

function KnowledgeEditor({
  client,
  context,
  target,
  onRefresh,
  onClose,
  onTrashed,
  autoSaveDelayMs = null,
}: {
  client: KnowledgeClient;
  context: KnowledgeContext;
  target: EditorTarget;
  onRefresh: () => Promise<void>;
  onClose: () => void;
  /** Called once a move to the trash is committed, so the page can offer 「撤销」. */
  onTrashed?: (root: TrashedRoot) => void;
  autoSaveDelayMs?: number | null;
}) {
  const initial = target.initialCard;
  const initialPayload = initial
    ? {
        title: initial.title,
        body: initial.body,
        links: initial.links,
        tags: initial.tags,
        relations: initial.relations,
      }
    : emptyPayload();
  const [card, setCard] = useState<KnowledgeCard | null>(initial ?? null);
  const [resumedDraft, setResumedDraft] = useState(false);
  const editorMounted = useRef(true);
  const editorLoad = useRef(0);
  const editorGeneration = useRef(context.storeGeneration);
  editorGeneration.current = context.storeGeneration;
  useEffect(() => {
    editorMounted.current = true;
    return () => {
      editorMounted.current = false;
      ++editorLoad.current;
    };
  }, []);
  const [payload, setPayload] = useState<KnowledgePayload>(initialPayload);
  const [draftId, setDraftId] = useState(initial?.draft?.draftId ?? target.draftId ?? newId());
  const [draftVersion, setDraftVersion] = useState<number | null>(initial?.draft?.version ?? null);
  const [baseVersion, setBaseVersion] = useState(initial?.draft?.baseVersion ?? initial?.version ?? 0);
  const [pending, setPending] = useState<PendingSave | null>(
    initial?.draft?.pendingOperationId && initial.draft.pendingPayload
      ? {
          operationId: initial.draft.pendingOperationId,
          baseVersion: initial.draft.baseVersion,
          payload: initial.draft.pendingPayload,
        }
      : null,
  );
  const [dirty, setDirty] = useState(false);
  const [busy, setBusy] = useState(false);
  /** While archiving/trashing, editing is locked so nothing typed afterwards can be lost when the editor closes. */
  const [acting, setActing] = useState(false);
  const [notice, setNotice] = useState(target.isNew ? "新知识卡尚未保存" : "");
  const [tagsText, setTagsText] = useState(initialPayload.tags.join(", "));
  const [trashPending, setTrashPending] = useState<RecoveryJournalV1<TrashMoveBinding> | null>(null);
  const [dangerConfirm, setDangerConfirm] = useState<"discard" | "lifecycle" | null>(null);
  const trashWriteLock = useRef(false);
  const saveWriteLock = useRef(false);
  /** The save currently in flight, so lifecycle actions can wait for it instead of racing it. */
  const saveInFlight = useRef<Promise<void> | null>(null);
  /** Input revision whose automatic save already failed; it is not retried until the input changes. */
  const autoSaveFailedRevision = useRef<number | null>(null);
  /** Set while archiving/trashing so a due autosave timer does not fire mid-action. */
  const autoSaveSuspended = useRef(false);
  const cardRef = useRef(card);
  cardRef.current = card;
  /** After a committed archive/trash/discard: refresh (a failed refresh must not keep the panel open and locked) and close only this editor. */
  const finishAndClose = async () => {
    await onRefresh().catch(() => undefined);
    if (editorMounted.current) onClose();
  };
  const payloadRef = useRef(payload);
  const payloadRevision = useRef(0);
  const draftVersionRef = useRef<number | null>(draftVersion);
  const baseVersionRef = useRef(baseVersion);
  const draftIdRef = useRef(draftId);
  const dirtyRef = useRef(false);
  const pendingRef = useRef<PendingSave | null>(pending);
  const draftWriteQueue = useRef<Promise<void>>(Promise.resolve());
  const [leaveRequest, setLeaveRequest] = useState<{ continueLeave: () => void; reason: LeaveReason } | null>(null);
  const leaveRequestRef = useRef<{ continueLeave: () => void; reason: LeaveReason } | null>(null);
  const [leaveBusy, setLeaveBusy] = useState(false);
  const leaveWriteLock = useRef(false);
  const leaveProtectionId = `knowledge-card:${target.cardId}`;
  const leaveInstanceToken = useRef({}).current;
  payloadRef.current = payload;
  draftVersionRef.current = draftVersion;
  baseVersionRef.current = baseVersion;
  draftIdRef.current = draftId;
  dirtyRef.current = dirty;
  pendingRef.current = pending;

  const load = async (preserve?: KnowledgePayload, preserveRevision?: number) => {
    const sequence = ++editorLoad.current;
    const revision = preserveRevision ?? payloadRevision.current;
    const loaded = await client.get(target.cardId);
    if (
      !editorMounted.current ||
      editorLoad.current !== sequence ||
      editorGeneration.current !== context.storeGeneration
    )
      throw new Error("knowledge_editor_closed");
    if (loaded.cardId !== target.cardId || (target.successfulOnly && loaded.version <= 0))
      throw new Error("原转换目标没有可打开的成功版本，未将草稿作为成功结果。");
    const inputAdvanced = payloadRevision.current !== revision;
    const next = inputAdvanced
      ? payloadRef.current
      : (preserve ??
        (target.successfulOnly && !resumedDraft ? null : loaded.draft?.payload) ?? {
          title: loaded.title,
          body: loaded.body,
          links: loaded.links,
          tags: loaded.tags,
          relations: loaded.relations,
        });
    setCard(loaded);
    setPayload(next);
    setTagsText((current) =>
      JSON.stringify(parseTags(current)) === JSON.stringify(next.tags) ? current : next.tags.join(", "),
    );
    payloadRef.current = next;
    setDraftId(loaded.draft?.draftId ?? target.draftId ?? newId());
    draftIdRef.current = loaded.draft?.draftId ?? target.draftId ?? draftIdRef.current;
    setDraftVersion(loaded.draft?.version ?? null);
    setBaseVersion(loaded.draft?.baseVersion ?? loaded.version);
    draftVersionRef.current = loaded.draft?.version ?? null;
    baseVersionRef.current = loaded.draft?.baseVersion ?? loaded.version;
    const loadedPending =
      loaded.draft?.pendingOperationId && loaded.draft.pendingPayload
        ? {
            operationId: loaded.draft.pendingOperationId,
            baseVersion: loaded.draft.baseVersion,
            payload: loaded.draft.pendingPayload,
          }
        : null;
    setPending(loadedPending);
    pendingRef.current = loadedPending;
    const keepDirty = Boolean(preserve) || inputAdvanced;
    setDirty(keepDirty);
    dirtyRef.current = keepDirty;
    return loaded;
  };
  useEffect(() => {
    if (target.isNew) return;
    if (!target.initialCard)
      load().catch((cause) => {
        if (editorMounted.current) showError(cause);
      });
    const recovered = listJournals<TrashMoveBinding>("trash.move.knowledge_card").find(
      (item) =>
        item.storeGeneration === context.storeGeneration &&
        item.binding.rootKind === "knowledge_card" &&
        item.binding.rootId === target.cardId,
    );
    if (recovered) {
      setTrashPending(recovered);
      setNotice("已恢复未决的移入回收站操作，正在对账…");
      void reconcileTrash(recovered);
    }
  }, [target.cardId, context.storeGeneration]);

  const showError = (cause: unknown) => {
    const { code } = commandError(cause);
    setNotice(
      code === "validation_failed"
        ? "保存失败：有内容格式不对（比如链接地址没填完整），改好后会自动再保存"
        : code === "version_conflict"
          ? "保存冲突：这张卡刚在别处被改过"
          : code === "storage_unavailable"
            ? "保存失败：本地存储暂时不可用，请稍后再试"
            : "操作失败：请再试一次",
    );
  };
  const safely = async (work: () => Promise<void>, onFailure?: () => void) => {
    setBusy(true);
    try {
      await work();
    } catch (cause) {
      onFailure?.();
      showError(cause);
    } finally {
      setBusy(false);
    }
  };
  const update = (next: KnowledgePayload) => {
    payloadRevision.current += 1;
    payloadRef.current = next;
    setPayload(next);
    setDirty(true);
    dirtyRef.current = true;
    notifyLeaveProtectionChanged(leaveProtectionId, leaveInstanceToken);
    setNotice("有未保存更改");
  };
  const persistDraftSnapshot = (snapshot: KnowledgePayload, revision: number) => {
    const run = async () => {
      const expected = draftVersionRef.current;
      await client.saveDraft(
        context.storeGeneration,
        draftIdRef.current,
        target.cardId,
        expected,
        baseVersionRef.current,
        snapshot,
      );
      const nextVersion = (expected ?? 0) + 1;
      setDraftVersion(nextVersion);
      draftVersionRef.current = nextVersion;
      if (payloadRevision.current === revision && JSON.stringify(payloadRef.current) === JSON.stringify(snapshot)) {
        setDirty(false);
        dirtyRef.current = false;
        setNotice("修改已暂存，还没正式保存");
      }
    };
    const queued = draftWriteQueue.current.then(run, run);
    draftWriteQueue.current = queued.then(
      () => undefined,
      () => undefined,
    );
    return queued.then(() => draftVersionRef.current as number);
  };
  const persistDraft = async () => {
    if (!dirtyRef.current && draftVersionRef.current !== null) return draftVersionRef.current;
    return persistDraftSnapshot(payloadRef.current, payloadRevision.current);
  };
  const preserveLatestAfterReadback = async (submitted: KnowledgePayload) => {
    const latest = payloadRef.current;
    const revision = payloadRevision.current;
    const hasLater = JSON.stringify(latest) !== JSON.stringify(submitted);
    await onRefresh();
    await load(hasLater ? latest : undefined, revision);
    while (dirtyRef.current) await persistDraft();
  };
  const save = (): Promise<void> => {
    if (saveWriteLock.current) return saveInFlight.current ?? Promise.resolve();
    saveWriteLock.current = true;
    const operationRevision = payloadRevision.current;
    const running = safely(
      async () => {
        const currentPending = pendingRef.current;
        const operationId = currentPending?.operationId ?? newId();
        const operationPayload = currentPending?.payload ?? payloadRef.current;
        const operationBase = currentPending?.baseVersion ?? baseVersionRef.current;
        const expectedDraftVersion = currentPending
          ? (draftVersionRef.current as number)
          : await persistDraftSnapshot(operationPayload, operationRevision);
        const nextPending = { operationId, baseVersion: operationBase, payload: operationPayload };
        setPending(nextPending);
        pendingRef.current = nextPending;
        try {
          const result = await client.save(
            context.storeGeneration,
            draftIdRef.current,
            expectedDraftVersion,
            target.cardId,
            operationBase,
            operationId,
            operationPayload,
          );
          if (result.status === "committed") {
            setNotice(`知识卡 v${result.knowledgeVersion} 已保存`);
            setPending(null);
            pendingRef.current = null;
            if (cardRef.current)
              cardRef.current = {
                ...cardRef.current,
                version: result.knowledgeVersion ?? cardRef.current.version,
              };
            setCard((current) =>
              current ? { ...current, version: result.knowledgeVersion ?? current.version } : current,
            );
            await preserveLatestAfterReadback(operationPayload);
          } else if (result.status === "explicit_failed") {
            autoSaveFailedRevision.current = operationRevision;
            setNotice("保存冲突：这张卡刚在别处被改过，没有覆盖；你的修改已暂存");
            setPending(null);
            pendingRef.current = null;
            await preserveLatestAfterReadback(operationPayload);
          } else setNotice("保存结果未知，请先重新对账；不可创建新保存操作");
        } catch (cause) {
          const problem = commandError(cause);
          if (["transport_error", "worker_unavailable", "storage_unavailable"].includes(problem.code))
            setNotice("保存结果未知，请使用原操作重新对账或重试");
          else {
            // A definite rejection: nothing was committed, so unfreeze and keep the latest input editable.
            setPending(null);
            pendingRef.current = null;
            throw cause;
          }
        }
      },
      () => {
        autoSaveFailedRevision.current = operationRevision;
      },
    )
      .catch(() => undefined)
      .finally(() => {
        saveWriteLock.current = false;
        saveInFlight.current = null;
      });
    saveInFlight.current = running;
    return running;
  };
  /** Before archiving or trashing: wait for any save in flight, then make sure the latest input is on disk. */
  const flushBeforeAction = async () => {
    autoSaveSuspended.current = true;
    if (saveInFlight.current) await saveInFlight.current;
    if (pendingRef.current) {
      autoSaveSuspended.current = false;
      setNotice("上一次保存结果还没确认，请先点「重试保存」");
      return false;
    }
    for (let attempt = 0; dirtyRef.current && attempt < 3; attempt++) await persistDraft();
    if (dirtyRef.current) {
      autoSaveSuspended.current = false;
      setNotice("修改没能暂存，操作已取消；请稍后再试");
      return false;
    }
    return true;
  };
  const reconcile = () => {
    const frozen = pendingRef.current;
    if (!frozen || saveWriteLock.current) return;
    saveWriteLock.current = true;
    void safely(async () => {
      const result = await client.reconcile(
        frozen.operationId,
        draftIdRef.current,
        target.cardId,
        frozen.baseVersion,
        frozen.payload,
      );
      if (result.status === "committed") {
        setNotice(`对账确认知识卡 v${result.knowledgeVersion} 已保存`);
        setPending(null);
        pendingRef.current = null;
        await preserveLatestAfterReadback(frozen.payload);
      } else if (result.status === "explicit_failed") {
        setNotice("对账确认保存失败；草稿仍保留");
        setPending(null);
        pendingRef.current = null;
        await preserveLatestAfterReadback(frozen.payload);
      } else if (result.status === "not_found") setNotice("权威层未找到原操作；可使用原操作重试");
      else setNotice("原操作仍在 prepared 状态；可使用原操作重试");
    }).finally(() => {
      saveWriteLock.current = false;
    });
  };
  const rebase = () =>
    safely(async () => {
      if (!card || draftVersion === null) return;
      await client.rebaseDraft(context.storeGeneration, draftId, draftVersion, card.version);
      setBaseVersion(card.version);
      baseVersionRef.current = card.version;
      setDraftVersion(draftVersion + 1);
      draftVersionRef.current = draftVersion + 1;
      setPending(null);
      pendingRef.current = null;
      autoSaveFailedRevision.current = null;
      setNotice("已基于最新内容重新对齐，会自动再保存");
    });
  const discard = (confirmed = false) => {
    if (!dirtyRef.current && draftVersion === null) return;
    if (!confirmed) {
      setDangerConfirm("discard");
      return;
    }
    setDangerConfirm(null);
    autoSaveSuspended.current = true;
    setActing(true);
    void draftWriteQueue.current.then(() => {
      autoSaveSuspended.current = false;
      discardSettled();
    });
  };
  /** Runs after any in-flight draft write, so a just-written draft is deleted instead of resurrected. */
  const discardSettled = () => {
    const draftVersion = draftVersionRef.current;
    if (draftVersion !== null) {
      void safely(async () => {
        await client.discardDraft(context.storeGeneration, draftIdRef.current, draftVersion);
        setPending(null);
        pendingRef.current = null;
        if (baseVersion === 0) await finishAndClose();
        else {
          await load();
          setNotice("已放弃修改");
        }
      }).finally(() => setActing(false));
      return;
    }
    setActing(false);
    payloadRevision.current += 1;
    setDirty(false);
    dirtyRef.current = false;
    if (!card || card.version === 0) {
      onClose();
      return;
    }
    const saved = { title: card.title, body: card.body, links: card.links, tags: card.tags, relations: card.relations };
    payloadRef.current = saved;
    setPayload(saved);
    setTagsText(saved.tags.join(", "));
    setNotice("已放弃修改");
    notifyLeaveProtectionChanged(leaveProtectionId, leaveInstanceToken);
  };
  const lifecycle = (confirmed = false) => {
    if (!card || card.version === 0) return;
    if ((dirty || draftVersion !== null) && !confirmed) {
      setDangerConfirm("lifecycle");
      return;
    }
    setDangerConfirm(null);
    setActing(true);
    void safely(async () => {
      try {
        if (!(await flushBeforeAction())) {
          setActing(false);
          return;
        }
        const latest = cardRef.current ?? card;
        if (latest.archived) await client.restore(context.storeGeneration, latest.cardId, latest.version);
        else await client.archive(context.storeGeneration, latest.cardId, latest.version);
      } catch (cause) {
        setActing(false);
        throw cause;
      } finally {
        autoSaveSuspended.current = false;
      }
      await finishAndClose();
    });
  };
  const finishTrash = async (journal: RecoveryJournalV1<TrashMoveBinding>, trashedVersion?: number | null) => {
    removeJournal(journal.operationId);
    setTrashPending(null);
    onTrashed?.({
      rootKind: "knowledge_card",
      id: journal.binding.rootId,
      title: payloadRef.current.title.trim() || cardRef.current?.title || "未命名知识卡",
      // The move bumps the version by one; the receipt path has no result, so derive it.
      trashedVersion: trashedVersion ?? journal.binding.objectVersion + 1,
    });
    await finishAndClose();
  };
  const handleTrashResult = async (journal: RecoveryJournalV1<TrashMoveBinding>, result: TrashCommandResult) => {
    if (result.outcome === "committed") {
      await finishTrash(journal, result.objectVersion);
      return;
    }
    if (result.outcome === "explicit_failed") {
      removeJournal(journal.operationId);
      setTrashPending(null);
      setActing(false);
      setNotice("没能移入回收站，知识卡仍保留在当前视图。");
      return;
    }
    const unknown = writeJournal(
      "trash.move.knowledge_card",
      journal.operationId,
      journal.storeGeneration,
      journal.binding,
      "result_unknown",
    );
    setTrashPending(unknown);
    setNotice("移入结果待确认；只能对账或使用原操作重试。");
  };
  async function moveKnowledgeToTrash(forced?: RecoveryJournalV1<TrashMoveBinding>) {
    if (!card || card.version === 0 || trashWriteLock.current) return;
    setDangerConfirm(null);
    trashWriteLock.current = true;
    setBusy(true);
    setNotice("");
    setActing(true);
    if (!forced && !(await flushBeforeAction().catch(() => false))) {
      autoSaveSuspended.current = false;
      trashWriteLock.current = false;
      setActing(false);
      setBusy(false);
      return;
    }
    const latest = cardRef.current ?? card;
    const binding: TrashMoveBinding = forced?.binding ?? {
      rootKind: "knowledge_card",
      rootId: latest.cardId,
      objectVersion: latest.version,
    };
    const journal = forced ?? writeJournal("trash.move.knowledge_card", newId(), context.storeGeneration, binding);
    setTrashPending(journal);
    try {
      await handleTrashResult(journal, await client.moveToTrash(journal.storeGeneration, binding, journal.operationId));
    } catch (cause) {
      const problem = commandError(cause);
      if (["transport_error", "worker_unavailable", "storage_unavailable"].includes(problem.code)) {
        const unknown = writeJournal(
          "trash.move.knowledge_card",
          journal.operationId,
          journal.storeGeneration,
          binding,
          "result_unknown",
        );
        setTrashPending(unknown);
        setNotice("移入结果待确认；只能对账或使用原操作重试。");
      } else {
        removeJournal(journal.operationId);
        setTrashPending(null);
        setActing(false);
        setNotice("没能移入回收站，知识卡仍保留在当前视图。");
      }
    } finally {
      autoSaveSuspended.current = false;
      trashWriteLock.current = false;
      setBusy(false);
    }
  }
  async function reconcileTrash(journal = trashPending) {
    if (!journal || trashWriteLock.current) return;
    trashWriteLock.current = true;
    setBusy(true);
    try {
      const receipt = await client.getTrashOperation(journal.operationId);
      if (receipt?.outcome === "committed") await finishTrash(journal);
      else if (receipt?.outcome === "explicit_failed") {
        removeJournal(journal.operationId);
        setTrashPending(null);
        setNotice(`对账确认移入失败：${receipt.errorCode ?? "explicit_failed"}；知识卡仍在当前视图。`);
      } else {
        setTrashPending(journal);
        setNotice(receipt ? "原操作仍处于 prepared；可使用原操作重试。" : "权威层未找到原操作；可使用原操作重试。");
      }
    } catch (cause) {
      const problem = commandError(cause);
      setNotice(`对账失败：${problem.code}；原操作仍保留。`);
    } finally {
      trashWriteLock.current = false;
      setBusy(false);
    }
  }
  const attemptLeave = (request: { continueLeave: () => void; reason: LeaveReason }) => {
    leaveRequestRef.current = request;
    setLeaveRequest(request);
    if (leaveWriteLock.current) return;
    leaveWriteLock.current = true;
    setLeaveBusy(true);
    void (async () => {
      if (saveWriteLock.current || pendingRef.current)
        throw { code: "save_in_progress", detail: "知识卡保存或对账尚未完成" };
      while (dirtyRef.current) await persistDraft();
      await onRefresh();
    })()
      .then(() => {
        const latest = leaveRequestRef.current;
        leaveRequestRef.current = null;
        setLeaveRequest(null);
        latest?.continueLeave();
      })
      .catch((cause) => {
        const problem = commandError(cause);
        setNotice(`草稿持久失败，已阻止离开：${problem.code}：${problem.detail}`);
      })
      .finally(() => {
        leaveWriteLock.current = false;
        setLeaveBusy(false);
      });
  };
  useEffect(
    () =>
      registerLeaveProtection({
        id: leaveProtectionId,
        instanceToken: leaveInstanceToken,
        shouldProtect: () => dirtyRef.current || saveWriteLock.current || Boolean(pendingRef.current),
        revision: () => payloadRevision.current,
        request: (continueLeave, reason) => attemptLeave({ continueLeave, reason }),
      }),
    [target.cardId, context.storeGeneration],
  );
  const confirmLeave = () => {
    if (leaveRequest) attemptLeave(leaveRequest);
  };
  const close = () => {
    requestProtectedLeave(() => {
      // A draft written in the background should appear in the list (e.g. "继续编辑") right away.
      if (draftVersionRef.current !== null) void onRefresh();
      onClose();
    }, "close");
  };
  const copyDraft = () =>
    safely(async () => {
      await navigator.clipboard.writeText(JSON.stringify(payload, null, 2));
      setNotice("草稿内容已复制");
    });

  const imageCache = useRef(new Map<string, string>()).current;
  const fileInput = useRef<HTMLInputElement>(null);
  const [imageBusy, setImageBusy] = useState(false);
  const [dragging, setDragging] = useState(false);
  const [previewImage, setPreviewImage] = useState<KnowledgeLink | null>(null);
  const images = payload.links.filter(isImageLink);
  const webLinks = payload.links.filter((link) => !isImageLink(link));
  const addImages = async (files: File[]) => {
    if (!files.length || imageBusy || readOnlyView) return;
    const room = MAX_CARD_IMAGES - payloadRef.current.links.filter(isImageLink).length;
    if (room <= 0) {
      setNotice(`添加失败：一张知识卡最多 ${MAX_CARD_IMAGES} 张图片`);
      return;
    }
    const accepted = files.slice(0, room);
    setImageBusy(true);
    setNotice(`正在添加 ${accepted.length} 张图片…`);
    const added: KnowledgeLink[] = [];
    const problems: string[] = [];
    for (const file of accepted) {
      try {
        const prepared = await prepareLocalImage(file);
        const uploaded = await uploadLocalIdeaImage(prepared, client.uploadImage);
        imageCache.set(uploaded.objectKey, prepared.previewUrl);
        added.push({ id: newId(), label: file.name || null, url: imageAssetUrl(uploaded) });
      } catch (cause) {
        const reason = cause instanceof Error ? cause.message : commandError(cause).detail;
        problems.push(`${file.name || "图片"}：${reason}`);
      }
    }
    setImageBusy(false);
    if (added.length) update({ ...payloadRef.current, links: [...payloadRef.current.links, ...added] });
    if (files.length > accepted.length)
      problems.push(`超出 ${MAX_CARD_IMAGES} 张上限，${files.length - accepted.length} 张没有添加`);
    if (problems.length)
      setNotice(`${added.length ? `已添加 ${added.length} 张；` : ""}添加失败：${problems.join("；")}`);
    else if (!added.length) setNotice("");
  };
  const removeImage = (link: KnowledgeLink) =>
    update({ ...payloadRef.current, links: payloadRef.current.links.filter((item) => item.id !== link.id) });
  const relationSet = useMemo(() => new Set(payload.relations.map(relationKey)), [payload.relations]);
  /** 关联默认收成一行：十几个勾选框不再把「移入回收站」挤到很下面。 */
  const [relationsOpen, setRelationsOpen] = useState(false);
  const relatedProjects = payload.relations.filter((item) => item.targetType === "project").length;
  const relatedTasks = payload.relations.filter((item) => item.targetType === "task").length;
  const relationSummary =
    relatedProjects || relatedTasks
      ? [relatedProjects ? `项目 ${relatedProjects}` : "", relatedTasks ? `任务 ${relatedTasks}` : ""]
          .filter(Boolean)
          .join(" · ")
      : "还没关联";
  const toggleRelation = (targetType: "task" | "project", targetId: string) => {
    const key = `${targetType}:${targetId}`;
    update({
      ...payload,
      relations: relationSet.has(key)
        ? payload.relations.filter((item) => relationKey(item) !== key)
        : [...payload.relations, { id: newId(), targetType, targetId }],
    });
  };
  const applyTags = (value: string) => {
    setTagsText(value);
    update({ ...payload, tags: parseTags(value) });
  };
  const validationReady =
    payload.title.trim() && (payload.body.trim() || payload.links.some((link) => link.url.trim()));
  const readOnlyView = Boolean(target.successfulOnly && card?.draft && !resumedDraft);
  const hasChanges = dirty || draftVersion !== null || !card || card.version === 0;
  const canSave = !busy && !readOnlyView && Boolean(validationReady) && (Boolean(pending) || hasChanges);
  const rebaseNeeded = Boolean(card && baseVersion !== card.version && !pending);
  const autoSave = autoSaveDelayMs !== null;
  const showDiscard =
    (dirty || draftVersion !== null) && !pending && !busy && !readOnlyView && (!autoSave || !validationReady);
  const noticeWarning = notice.includes("失败") || notice.includes("冲突") || notice.includes("未知");
  const missingForSave = !payload.title.trim()
    ? "标题"
    : !(payload.body.trim() || payload.links.some((link) => link.url.trim()))
      ? "正文、链接或图片"
      : "";
  const statusText =
    hasChanges && missingForSave && !pending && !noticeWarning
      ? `还差${missingForSave}，填好后才能保存`
      : notice || (hasChanges ? "有未保存更改" : "无更改");
  const autoSaveBlocked = autoSaveFailedRevision.current === payloadRevision.current;
  const autoSaveWaiting = autoSave && canSave && !pending && hasChanges && !autoSaveBlocked;
  const autoStatusText =
    busy || autoSaveWaiting
      ? "正在保存…"
      : hasChanges && missingForSave && !pending && !noticeWarning
        ? `还差${missingForSave}，填好后会自动保存`
        : noticeWarning || pending
          ? notice
          : /已保存$/.test(notice)
            ? "已保存"
            : "";
  const visibleStatus = autoSave ? autoStatusText : statusText;
  const showSaveButton = !autoSave || Boolean(pending) || (noticeWarning && canSave);
  const saveBarEmpty = autoSave && !visibleStatus && !showSaveButton && !rebaseNeeded && !showDiscard && !leaveRequest;
  const saveRef = useRef(save);
  saveRef.current = save;
  useEffect(() => {
    if (autoSaveDelayMs === null || !canSave || pending || !hasChanges || autoSaveBlocked || trashPending) return;
    const timer = window.setTimeout(() => {
      if (!autoSaveSuspended.current) void saveRef.current();
    }, autoSaveDelayMs);
    return () => window.clearTimeout(timer);
  }, [autoSaveDelayMs, canSave, pending, hasChanges, autoSaveBlocked, trashPending, payload, draftVersion]);
  // Not complete enough to save yet: still keep the input on disk so a crash cannot lose it.
  const persistDraftRef = useRef(persistDraft);
  persistDraftRef.current = persistDraft;
  useEffect(() => {
    if (autoSaveDelayMs === null || validationReady || !dirty || pending || busy || readOnlyView) return;
    const timer = window.setTimeout(() => {
      if (!autoSaveSuspended.current)
        void persistDraftRef.current().catch(() => setNotice("暂存失败：修改还没存到本机，请检查链接等内容后再试"));
    }, autoSaveDelayMs);
    return () => window.clearTimeout(timer);
  }, [autoSaveDelayMs, validationReady, dirty, pending, busy, readOnlyView, payload]);
  const dangerConfirmNode = dangerConfirm ? (
    <DangerConfirm
      label="确认危险操作"
      title={
        dangerConfirm === "discard" ? "确认放弃未保存的修改？" : `确认${card?.archived ? "恢复" : "归档"}这张知识卡？`
      }
      detail={
        dangerConfirm === "discard"
          ? card && card.version > 0
            ? "知识卡会回到上次保存的版本。"
            : "这张新知识卡还没保存过，放弃后会关闭编辑器。"
          : "你刚才的修改会先保留下来，归档后可以随时恢复。"
      }
      confirmLabel={dangerConfirm === "discard" ? "确认放弃修改" : `确认${card?.archived ? "恢复" : "归档"}`}
      busy={busy}
      onCancel={() => setDangerConfirm(null)}
      onConfirm={() => {
        if (dangerConfirm === "discard") discard(true);
        else lifecycle(true);
      }}
    />
  ) : null;

  return (
    <aside
      className={`detail-panel knowledge-editor${dragging ? " image-drop-active" : ""}`}
      aria-label="知识卡编辑器"
      onPaste={(event) => {
        const files = imageFiles(event.clipboardData);
        if (!files.length) return;
        event.preventDefault();
        void addImages(files);
      }}
      onDragOver={(event) => {
        if (!Array.from(event.dataTransfer.types).includes("Files")) return;
        event.preventDefault();
        if (!dragging) setDragging(true);
      }}
      onDragLeave={(event) => {
        if (!event.currentTarget.contains(event.relatedTarget as Node | null)) setDragging(false);
      }}
      onDrop={(event) => {
        const files = imageFiles(event.dataTransfer);
        setDragging(false);
        if (!files.length) return;
        event.preventDefault();
        void addImages(files);
      }}
    >
      <div className="panel-header">
        <div>
          <h2>{payload.title || "新知识卡"}</h2>
        </div>
        <button type="button" aria-label="关闭知识卡" onClick={close}>
          ×
        </button>
      </div>
      <section className="panel-section knowledge-form">
        {target.successfulOnly && card?.draft && !resumedDraft ? (
          <div role="status">
            <p>这里显示已保存的内容；另有一份没保存的修改仍为你保留着。</p>
            <button
              type="button"
              onClick={() => {
                setResumedDraft(true);
                const saved = card.draft!;
                setPayload(saved.payload);
                payloadRef.current = saved.payload;
                setTagsText(saved.payload.tags.join(", "));
              }}
            >
              继续已有草稿
            </button>
          </div>
        ) : null}
        <fieldset disabled={Boolean(target.successfulOnly && card?.draft && !resumedDraft) || acting}>
          <label>
            标题
            <input
              aria-label="知识卡标题"
              value={payload.title}
              onChange={(event) => update({ ...payload, title: event.target.value })}
            />
          </label>
          <label>
            正文
            <textarea
              aria-label="知识卡正文"
              rows={10}
              value={payload.body}
              onChange={(event) => update({ ...payload, body: event.target.value })}
            />
          </label>
          <label>
            标签（逗号分隔）
            <input aria-label="知识卡标签" value={tagsText} onChange={(event) => applyTags(event.target.value)} />
          </label>
          <div className="knowledge-images">
            <div className="section-title">
              <h3>图片</h3>
              {images.length ? (
                <span>
                  {images.length} / {MAX_CARD_IMAGES}
                </span>
              ) : null}
            </div>
            {images.length ? (
              <div className="image-grid">
                {images.map((link, index) => (
                  <figure key={link.id}>
                    <button
                      type="button"
                      className="image-thumb"
                      aria-label={`查看图片 ${index + 1}`}
                      onClick={() => setPreviewImage(link)}
                    >
                      <KnowledgeImage client={client} link={link} cache={imageCache} />
                    </button>
                    <button type="button" aria-label={`移除图片 ${index + 1}`} onClick={() => removeImage(link)}>
                      移除
                    </button>
                  </figure>
                ))}
              </div>
            ) : (
              <p className="image-hint">可以直接粘贴截图、把图片从访达拖进来，或点「添加图片」。</p>
            )}
            <button
              type="button"
              disabled={imageBusy || images.length >= MAX_CARD_IMAGES}
              onClick={() => fileInput.current?.click()}
            >
              {imageBusy ? "正在添加…" : "添加图片"}
            </button>
            <input
              ref={fileInput}
              type="file"
              accept="image/*,.heic,.heif"
              multiple
              hidden
              aria-label="选择图片文件"
              onChange={(event) => {
                const files = Array.from(event.target.files ?? []);
                event.target.value = "";
                void addImages(files);
              }}
            />
          </div>
          <div className="links-editor">
            <div className="section-title">
              <h3>链接</h3>
              {webLinks.length ? <span>{webLinks.length}</span> : null}
            </div>
            {webLinks.map((link, index) => (
              <div className="link-row" key={link.id}>
                <input
                  aria-label={`知识链接 ${index + 1} 名称`}
                  placeholder="名称（可选）"
                  value={link.label ?? ""}
                  onChange={(event) =>
                    update({
                      ...payload,
                      links: payload.links.map((item) =>
                        item.id === link.id ? { ...item, label: event.target.value || null } : item,
                      ),
                    })
                  }
                />
                <input
                  aria-label={`知识链接 ${index + 1} 地址`}
                  placeholder="https://"
                  value={link.url}
                  onChange={(event) =>
                    update({
                      ...payload,
                      links: payload.links.map((item) =>
                        item.id === link.id ? { ...item, url: event.target.value } : item,
                      ),
                    })
                  }
                />
                <button
                  type="button"
                  aria-label={`移除知识链接 ${index + 1}`}
                  onClick={() => update({ ...payload, links: payload.links.filter((item) => item.id !== link.id) })}
                >
                  移除
                </button>
              </div>
            ))}
          </div>
          <button
            type="button"
            onClick={() => update({ ...payload, links: [...payload.links, { id: newId(), label: null, url: "" }] })}
          >
            添加链接
          </button>
          <div className="relation-editor">
            <div className="section-title">
              <h3>关联</h3>
              <span>{relationSummary}</span>
              {context.projects.length || context.tasks.length ? (
                <button
                  type="button"
                  className="relation-toggle"
                  aria-expanded={relationsOpen}
                  onClick={() => setRelationsOpen((value) => !value)}
                >
                  {relationsOpen ? "收起" : "修改"}
                </button>
              ) : null}
            </div>
            {relationsOpen && context.projects.length ? (
              <fieldset>
                <legend>项目</legend>
                {context.projects.map((project) => (
                  <label key={project.id}>
                    <input
                      type="checkbox"
                      checked={relationSet.has(`project:${project.id}`)}
                      onChange={() => toggleRelation("project", project.id)}
                    />
                    {project.name}
                  </label>
                ))}
              </fieldset>
            ) : null}
            {relationsOpen && context.tasks.length ? (
              <fieldset>
                <legend>未完成任务</legend>
                {context.tasks.map((task) => (
                  <label key={task.id}>
                    <input
                      type="checkbox"
                      checked={relationSet.has(`task:${task.id}`)}
                      onChange={() => toggleRelation("task", task.id)}
                    />
                    {task.title}
                  </label>
                ))}
              </fieldset>
            ) : null}
          </div>
        </fieldset>
        <div className="panel-actions compact">
          {card && card.version > 0 ? (
            <button type="button" onClick={() => lifecycle()} disabled={busy || acting || readOnlyView}>
              {card.archived ? "恢复知识卡" : "归档知识卡"}
            </button>
          ) : null}
          {card && card.version > 0 ? (
            <button
              className="danger-action"
              type="button"
              onClick={() => {
                setNotice("");
                setDangerConfirm(null);
                void moveKnowledgeToTrash();
              }}
              disabled={busy || acting || readOnlyView || Boolean(trashPending)}
            >
              移入回收站
            </button>
          ) : null}
          {trashPending ? (
            <>
              <button type="button" onClick={() => void reconcileTrash()} disabled={busy}>
                对账移入操作
              </button>
              <button type="button" onClick={() => void moveKnowledgeToTrash(trashPending)} disabled={busy}>
                使用原操作重试移入
              </button>
            </>
          ) : null}
        </div>
        {dangerConfirm !== "discard" ? dangerConfirmNode : null}
      </section>
      <div className="detail-save-bar" role="group" aria-label="保存知识卡" hidden={saveBarEmpty}>
        {visibleStatus ? (
          <p
            className={`save-notice ${noticeWarning ? "warning" : hasChanges ? "save-state-dirty" : ""}`}
            role="status"
          >
            {visibleStatus}
          </p>
        ) : null}
        <div className="panel-actions compact">
          {showSaveButton ? (
            <button className="primary-action" type="button" onClick={save} disabled={!canSave}>
              {busy ? "处理中…" : pending ? "使用原操作重试" : autoSave ? "重试保存" : "保存知识卡"}
            </button>
          ) : null}
          {pending ? (
            <button type="button" onClick={reconcile} disabled={busy}>
              重新对账
            </button>
          ) : null}
          {rebaseNeeded ? (
            <>
              <button type="button" onClick={rebase} disabled={busy || readOnlyView}>
                保留草稿并基于最新版重试
              </button>
              <button type="button" onClick={copyDraft} disabled={busy}>
                复制草稿
              </button>
            </>
          ) : null}
          {showDiscard ? (
            <button className="danger-action" type="button" onClick={() => discard()}>
              放弃修改
            </button>
          ) : null}
        </div>
        {dangerConfirm === "discard" ? dangerConfirmNode : null}
        {leaveRequest ? (
          <div className="navigation-confirm" role="group" aria-label="离开前保存知识卡草稿">
            <strong>有未保存更改</strong>
            <span>离开前会暂存你的修改。</span>
            <button type="button" onClick={confirmLeave} disabled={leaveBusy}>
              {leaveBusy ? "正在保存…" : "保存草稿并离开"}
            </button>
            <button
              type="button"
              onClick={() => {
                if (leaveRequest) cancelProtectedLeave(leaveRequest.reason);
                setLeaveRequest(null);
              }}
              disabled={leaveBusy}
            >
              取消离开
            </button>
          </div>
        ) : null}
      </div>
      {previewImage ? (
        <div
          className="image-preview"
          role="dialog"
          aria-label="查看图片"
          onClick={() => setPreviewImage(null)}
          onKeyDown={(event) => {
            if (event.key === "Escape") setPreviewImage(null);
          }}
        >
          <KnowledgeImage client={client} link={previewImage} cache={imageCache} />
          <button type="button" autoFocus onClick={() => setPreviewImage(null)}>
            关闭
          </button>
        </div>
      ) : null}
    </aside>
  );
}

function parseTags(value: string) {
  return value
    .split(",")
    .map((tag) => tag.trim())
    .filter(Boolean);
}

export function KnowledgePage({
  client = tauriKnowledgeClient,
  openTarget,
  onTargetConsumed,
  autoSaveDelayMs = DEFAULT_AUTO_SAVE_DELAY_MS,
}: {
  client?: KnowledgeClient;
  openTarget?: IdeaNavigationRequest | null;
  onTargetConsumed?: (requestId: string) => void;
  autoSaveDelayMs?: number | null;
}) {
  const [context, setContext] = useState<KnowledgeContext>(emptyContext);
  const [query, setQuery] = useState("");
  const [archived, setArchived] = useState(false);
  const [list, setList] = useState<Awaited<ReturnType<KnowledgeClient["list"]>> | null>(null);
  const [selected, setSelected] = useState<EditorTarget | null>(null);
  const selectionEpoch = useRef(0);
  const contextRef = useRef(context);
  contextRef.current = context;
  const consumedTargets = useRef(new Set<string>());
  const [targetNotice, setTargetNotice] = useState("");
  const [targetLoading, setTargetLoading] = useState(false);
  const chooseTarget = (target: EditorTarget | null) => {
    ++selectionEpoch.current;
    setTargetLoading(false);
    setTargetNotice("");
    setSelected(target);
  };
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState("");
  const mounted = useRef(true);
  const request = useRef(0);
  const bootstrapRequest = useRef(0);
  const intent = useRef({ query, archived });
  if (intent.current.query !== query || intent.current.archived !== archived) ++request.current;
  intent.current = { query, archived };
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      ++request.current;
      ++selectionEpoch.current;
    };
  }, []);
  useEffect(() => {
    if (!openTarget || !context.storeGeneration || consumedTargets.current.has(openTarget.requestId)) return;
    consumedTargets.current.add(openTarget.requestId);
    onTargetConsumed?.(openTarget.requestId);
    const epoch = ++selectionEpoch.current;
    const current = () =>
      mounted.current &&
      selectionEpoch.current === epoch &&
      contextRef.current.storeGeneration === openTarget.storeGeneration;
    if (openTarget.storeGeneration !== context.storeGeneration || openTarget.hint.route !== "knowledge.editor") {
      setTargetNotice("数据存储或目标类别已变化，未打开原知识卡。");
      return;
    }
    setTargetLoading(true);
    setTargetNotice("正在核对原知识卡目标…");
    void (async () => {
      try {
        const card = await client.get(openTarget.hint.targetId);
        if (!current()) return;
        const authority = await client.bootstrapContext();
        if (!current()) return;
        if (
          authority.storeGeneration !== openTarget.storeGeneration ||
          card.cardId !== openTarget.hint.targetId ||
          card.version <= 0
        )
          throw new Error("原知识卡不存在、已移入回收站或没有成功版本；原转换关系仍保留。");
        requestProtectedLeave(() => {
          if (current()) {
            setSelected({
              cardId: card.cardId,
              successfulOnly: true,
              initialCard: card,
              navigationId: openTarget.requestId,
            });
            setTargetNotice("");
            setTargetLoading(false);
          }
        }, "switch-object");
      } catch (cause) {
        if (current()) {
          const problem = commandError(cause);
          setTargetNotice(`${problem.code}：${problem.detail}`);
        }
      } finally {
        if (current()) setTargetLoading(false);
      }
    })();
  }, [openTarget, context.storeGeneration, client, onTargetConsumed]);
  const trashUndo = useTrashUndo({
    storeGeneration: context.storeGeneration,
    onRestored: () => load(),
    restore: client.restoreFromTrash
      ? (generation, root) =>
          client.restoreFromTrash!(generation, {
            rootKind: "knowledge_card",
            rootId: root.id,
            objectVersion: root.trashedVersion,
          })
      : undefined,
  });
  const load = async () => {
    const sequence = ++request.current;
    const current = () =>
      mounted.current &&
      sequence === request.current &&
      query === intent.current.query &&
      archived === intent.current.archived;
    setLoading(true);
    try {
      const value = await client.list(query, archived);
      if (current()) {
        setList(value);
        setError("");
      }
    } catch (cause) {
      if (current()) {
        const problem = commandError(cause);
        setError(`${problem.code}：${problem.detail}`);
        throw cause;
      }
    } finally {
      if (current()) setLoading(false);
    }
  };
  const bootstrap = async () => {
    const selection = selectionEpoch.current;
    const boot = ++bootstrapRequest.current;
    const sequence = ++request.current;
    const currentBootstrap = () => mounted.current && boot === bootstrapRequest.current;
    const current = () =>
      mounted.current &&
      sequence === request.current &&
      query === intent.current.query &&
      archived === intent.current.archived;
    setLoading(true);
    setError("");
    try {
      const listResult = client.list(query, archived).then(
        (value) => ({ value, cause: null }),
        (cause: unknown) => ({ value: null, cause }),
      );
      const nextContext = await client.bootstrapContext();
      if (!currentBootstrap()) return;
      setContext(nextContext);
      const nextList = await listResult;
      if (!currentBootstrap()) return;
      if (current()) {
        if (nextList.cause) {
          const problem = commandError(nextList.cause);
          setError(`${problem.code}：${problem.detail}`);
        } else {
          setList(nextList.value);
          setError("");
        }
      }
      const recovered = listJournals<TrashMoveBinding>("trash.move.knowledge_card").find(
        (item) => item.storeGeneration === nextContext.storeGeneration && item.binding.rootKind === "knowledge_card",
      );
      if (recovered && selectionEpoch.current === selection && !openTarget)
        setSelected({ cardId: recovered.binding.rootId });
    } catch (cause) {
      if (currentBootstrap()) {
        const problem = commandError(cause);
        setError(`${problem.code}：${problem.detail}`);
        setLoading(false);
      }
    } finally {
      if (currentBootstrap() && current()) setLoading(false);
    }
  };
  useEffect(() => {
    bootstrap();
  }, []);
  useEffect(() => {
    if (!context.storeGeneration) return;
    const handle = window.setTimeout(() => {
      void load().catch(() => undefined);
    }, 180);
    return () => window.clearTimeout(handle);
  }, [query, archived, context.storeGeneration]);
  const cards = list?.cards ?? [];
  const drafts = archived ? [] : (list?.unsavedDrafts ?? []);
  const board = useRef<HTMLElement | null>(null);
  useListMotion(
    board,
    [...drafts.map((draft) => `draft:${draft.cardId}`), ...cards.map((card) => `card:${card.id}`)].join(","),
    { context: `${archived}|${query.trim()}` },
  );
  return (
    <main className="page-shell knowledge-page">
      <header className="hero">
        <div className="title-block">
          <h1>知识库</h1>
        </div>
        <div className="summary" aria-label="知识库概览">
          <span>
            <strong>{cards.length}</strong> {archived ? "张已归档" : "张知识卡"}
          </span>
        </div>
      </header>
      <section className="controls knowledge-controls" aria-label="知识库工具">
        <label className="knowledge-search">
          <input
            aria-label="搜索知识卡"
            type="search"
            value={query}
            onChange={(event) => setQuery(event.target.value)}
            placeholder="标题、正文、链接或标签"
          />
        </label>
        <div className="controls-right">
          <button type="button" aria-pressed={archived} onClick={() => setArchived((value) => !value)}>
            {archived ? "查看活动" : "查看归档"}
          </button>
          <button
            className="new-task-button"
            type="button"
            onClick={() =>
              requestProtectedLeave(
                () => chooseTarget({ cardId: newId(), draftId: newId(), isNew: true }),
                "switch-object",
              )
            }
          >
            新建知识卡
          </button>
        </div>
      </section>
      {targetNotice ? (
        <p role="status">
          {targetNotice}
          {targetLoading ? (
            <button type="button" onClick={() => chooseTarget(null)}>
              取消定位
            </button>
          ) : null}
        </p>
      ) : null}
      {loading ? (
        <section className="state-panel loading-state">
          <strong>正在加载本地知识卡…</strong>
        </section>
      ) : error ? (
        <section className="state-panel error-state" role="alert">
          <strong>无法加载本地知识库</strong>
          <p>{error}</p>
          <button type="button" onClick={bootstrap}>
            重试加载
          </button>
        </section>
      ) : cards.length === 0 && drafts.length === 0 ? (
        <section className="state-panel empty-state">
          <strong>{query ? "没有匹配的知识卡" : archived ? "还没有归档知识卡" : "还没有知识卡"}</strong>
          <p>
            {query
              ? "换个关键词试试，标题、正文、链接和标签都能搜到。"
              : "把读到的、学到的记成一张张卡片，一张卡一个要点。"}
          </p>
          {!archived && !query ? (
            <button
              type="button"
              onClick={() =>
                requestProtectedLeave(
                  () => chooseTarget({ cardId: newId(), draftId: newId(), isNew: true }),
                  "switch-object",
                )
              }
            >
              创建第一张知识卡
            </button>
          ) : null}
        </section>
      ) : (
        <section className="knowledge-board" aria-live="polite" ref={board} data-motion-list="">
          {drafts.length ? (
            <section className="knowledge-drafts">
              <h2>未提交草稿</h2>
              {drafts.map((draft) => (
                <button
                  type="button"
                  className="knowledge-card-row draft-row"
                  key={draft.cardId}
                  data-motion-key={`draft:${draft.cardId}`}
                  onClick={() =>
                    requestProtectedLeave(
                      () => chooseTarget({ cardId: draft.cardId, draftId: draft.draftId }),
                      "switch-object",
                    )
                  }
                >
                  <span>
                    <strong>{draft.title}</strong>
                    <small>还没正式保存 · 修改已暂存</small>
                  </span>
                  <i>继续编辑</i>
                </button>
              ))}
            </section>
          ) : null}
          <section>
            {archived || drafts.length ? <h2>{archived ? "已归档知识卡" : "知识卡"}</h2> : null}
            {cards.map((card) => (
              <button
                type="button"
                className="knowledge-card-row"
                key={card.id}
                data-motion-key={`card:${card.id}`}
                onClick={() => requestProtectedLeave(() => chooseTarget({ cardId: card.id }), "switch-object")}
              >
                <span>
                  <strong>{card.title}</strong>
                  <small>{card.bodyPreview || "仅链接知识卡"}</small>
                  <em>{card.tags.map((tag) => `#${tag}`).join("  ")}</em>
                </span>
                <i>{card.hasDraft ? "有未保存的修改" : ""}</i>
              </button>
            ))}
          </section>
        </section>
      )}
      {selected ? (
        <KnowledgeEditor
          key={`${context.storeGeneration}:${selected.cardId}:${selected.navigationId ?? selected.draftId ?? "saved"}`}
          client={client}
          context={context}
          target={selected}
          onRefresh={load}
          onClose={() => chooseTarget(null)}
          onTrashed={trashUndo.show}
          autoSaveDelayMs={autoSaveDelayMs}
        />
      ) : null}
      {trashUndo.toast}
    </main>
  );
}
