import { type ClipboardEvent, useEffect, useRef, useState } from "react";
import { notifyLeaveProtectionChanged, registerLeaveProtection } from "../editing/leave-protection";
import { commandError } from "../home/workbench-client";
import {
  captureClient,
  type CaptureDraft,
  type CaptureLeaseRequest,
  type CapturePending,
  type CaptureType,
  type UploadedIdeaImage,
} from "./capture-client";
import { listJournals, removeJournal, writeJournal, type RecoveryJournalV1 } from "./recovery-journal";
import {
  clipboardImage,
  prepareLocalIdeaImage,
  releaseLocalIdeaImage,
  uploadLocalIdeaImage,
  type LocalIdeaImage,
} from "./image-paste";

type CaptureBinding = {
  captureId: string;
  version: number;
  captureType: CaptureType;
  payloadHash: string;
  targetId: string;
  nextCaptureId: string;
  image?: UploadedIdeaImage | null;
  attachmentId?: string | null;
  imageRevision?: number;
};
type CaptureClient = Pick<
  typeof captureClient,
  "getDraft" | "getPending" | "saveDraft" | "commit" | "uploadIdeaImage"
> &
  Partial<Pick<typeof captureClient, "operation" | "acquireSlot" | "renewSlot" | "releaseSlot">>;
type DurableImage = { version: 1; storeGeneration: string; captureId: string; descriptor: UploadedIdeaImage };

const imageKey = (generation: string) => `jisi.capture.image.v1.${generation}.default`;
const screenshotTitle = () => {
  const now = new Date();
  return `截图 ${String(now.getMonth() + 1).padStart(2, "0")}-${String(now.getDate()).padStart(2, "0")} ${String(now.getHours()).padStart(2, "0")}:${String(now.getMinutes()).padStart(2, "0")}`;
};
const sha256 = async (kind: CaptureType, text: string, imageDigest?: string | null) => {
  const canonical = imageDigest ? { type: kind, text, imageDigest } : { type: kind, text };
  const bytes = new TextEncoder().encode(JSON.stringify(canonical));
  const hash = await crypto.subtle.digest("SHA-256", bytes);
  return Array.from(new Uint8Array(hash), (value) => value.toString(16).padStart(2, "0")).join("");
};
const isUnknown = (code: string) => ["transport_error", "worker_unavailable", "storage_unavailable"].includes(code);
const readImage = (generation: string): DurableImage | null => {
  try {
    const raw = localStorage.getItem(imageKey(generation));
    const value = raw ? (JSON.parse(raw) as DurableImage) : null;
    return value?.version === 1 && value.storeGeneration === generation ? value : null;
  } catch {
    return null;
  }
};

export function QuickCapture({
  storeGeneration,
  onCommitted,
  compact = false,
  defaultKind = "task",
  client = captureClient,
}: {
  storeGeneration: string;
  onCommitted?: (draftRemaining: boolean) => Promise<void> | void;
  compact?: boolean;
  /** Initial type when there is no saved draft; a saved draft keeps its own type. */
  defaultKind?: CaptureType;
  client?: CaptureClient;
}) {
  const [draft, setDraft] = useState<CaptureDraft | null>(null);
  const [kind, setKind] = useState<CaptureType>(defaultKind);
  const [text, setText] = useState("");
  const [notice, setNotice] = useState("");
  const [busy, setBusy] = useState(false);
  const [image, setImage] = useState<LocalIdeaImage | null>(null);
  const [uploadedImage, setUploadedImage] = useState<UploadedIdeaImage | null>(null);
  const [uploadState, setUploadState] = useState<"idle" | "uploading" | "failed">("idle");
  const owner = useRef(crypto.randomUUID());
  const leaveInstanceToken = useRef({}).current;
  const draftRef = useRef(draft);
  const kindRef = useRef(kind);
  const textRef = useRef(text);
  const imageRef = useRef(image);
  const uploadedRef = useRef(uploadedImage);
  const revisionRef = useRef(0);
  const persistedRevisionRef = useRef(0);
  const persistErrorRef = useRef<string | null>(null);
  const imageRevisionRef = useRef(0);
  const baselineStartRevisionRef = useRef(revisionRef.current);
  const baselineStartImageRevisionRef = useRef(imageRevisionRef.current);
  const initializedRef = useRef(false);
  const initialLoadPromiseRef = useRef<Promise<CaptureDraft | null> | null>(null);
  const persistChainRef = useRef<Promise<CaptureDraft | null>>(Promise.resolve(null));
  const timer = useRef<number | undefined>(undefined);
  const uploadStateRef = useRef<"idle" | "uploading" | "failed">("idle");
  const uploadPromiseRef = useRef<Promise<UploadedIdeaImage | null> | null>(null);
  const busyRef = useRef(false);
  const submitPromiseRef = useRef<Promise<void> | null>(null);
  const pendingRef = useRef<RecoveryJournalV1<CaptureBinding> | null>(null);
  const heldLease = useRef<CaptureLeaseRequest | null>(null);
  const leaseLostRef = useRef(false);
  const renewTimer = useRef<number | undefined>(undefined);
  draftRef.current = draft;
  kindRef.current = kind;
  textRef.current = text;
  imageRef.current = image;
  uploadedRef.current = uploadedImage;

  const setUpload = (value: "idle" | "uploading" | "failed") => {
    uploadStateRef.current = value;
    setUploadState(value);
  };
  const setUploaded = (value: UploadedIdeaImage | null) => {
    uploadedRef.current = value;
    setUploadedImage(value);
  };
  const applyDraft = (value: CaptureDraft | null, replaceInput = true) => {
    draftRef.current = value;
    setDraft(value);
    if (replaceInput) {
      textRef.current = value?.text ?? "";
      setText(textRef.current);
      if (value?.captureType) {
        kindRef.current = value.captureType;
        setKind(value.captureType);
      }
    }
  };
  const writeImage = (captureId: string, descriptor: UploadedIdeaImage) =>
    localStorage.setItem(
      imageKey(storeGeneration),
      JSON.stringify({ version: 1, storeGeneration, captureId, descriptor } satisfies DurableImage),
    );
  const clearImage = () => localStorage.removeItem(imageKey(storeGeneration));
  const leaseFor = (operationId: string): CaptureLeaseRequest => ({
    storeGeneration,
    slot: "default",
    operationId,
    leaseId: `${owner.current}:${crypto.randomUUID()}`,
    ownerWindowLabel: compact ? "capture" : "main",
  });
  const holdLease = async (operationId: string) => {
    if (!client.acquireSlot) return true;
    if (heldLease.current?.operationId === operationId && !leaseLostRef.current) return true;
    const lease = leaseFor(operationId);
    const acquired = await client.acquireSlot(lease);
    if (acquired.acquired === false) return false;
    heldLease.current = lease;
    leaseLostRef.current = false;
    window.clearInterval(renewTimer.current);
    renewTimer.current = window.setInterval(() => {
      const held = heldLease.current;
      if (!held) return;
      void client
        .renewSlot?.(held)
        .then((result) => {
          if (result.acquired === false) {
            leaseLostRef.current = true;
            setNotice("提交所有权已失效；输入仍保留，请等待另一窗口完成后重试");
          }
        })
        .catch(() => {
          leaseLostRef.current = true;
          setNotice("提交续租失败；输入仍保留，离开已阻止");
        });
    }, 10_000);
    return true;
  };
  const releaseTerminal = async () => {
    const held = heldLease.current;
    heldLease.current = null;
    leaseLostRef.current = false;
    window.clearInterval(renewTimer.current);
    if (held) await client.releaseSlot?.(held);
  };

  const flushLatest = () => {
    const run = async () => {
      await initializeBaseline();
      while (persistedRevisionRef.current < revisionRef.current) {
        const revision = revisionRef.current;
        const value = textRef.current;
        const type = kindRef.current;
        const current = draftRef.current;
        if (!value.trim() && !current && !imageRef.current && !uploadedRef.current) {
          persistedRevisionRef.current = revision;
          continue;
        }
        const captureId = current?.captureId ?? crypto.randomUUID();
        try {
          await client.saveDraft(storeGeneration, captureId, current?.version ?? null, type, value);
          const next: CaptureDraft = {
            captureId,
            captureType: type,
            text: value,
            saveState: current?.saveState ?? "editing",
            pendingOperationId: current?.pendingOperationId ?? null,
            version: (current?.version ?? 0) + 1,
          };
          draftRef.current = next;
          setDraft(next);
          persistedRevisionRef.current = revision;
          persistErrorRef.current = null;
          if (uploadedRef.current) writeImage(captureId, uploadedRef.current);
          setNotice("草稿已保留");
        } catch (error) {
          const problem = commandError(error);
          persistErrorRef.current = problem.code;
          setNotice(
            `${problem.code.includes("conflict") ? "另一窗口已更新草稿" : "草稿未保存"}：${problem.detail || problem.code}；本窗口输入仍保留`,
          );
          throw error;
        }
      }
      return draftRef.current;
    };
    persistChainRef.current = persistChainRef.current.catch(() => draftRef.current).then(run);
    return persistChainRef.current;
  };
  const schedulePersist = () => {
    window.clearTimeout(timer.current);
    timer.current = window.setTimeout(() => {
      void flushLatest().catch(() => undefined);
    }, 250);
  };
  const editText = (value: string) => {
    textRef.current = value;
    setText(value);
    revisionRef.current += 1;
    notifyLeaveProtectionChanged(`quick-capture:${owner.current}`, leaveInstanceToken);
    persistErrorRef.current = null;
    setNotice("正在保留…");
    schedulePersist();
  };
  const editKind = (value: CaptureType) => {
    kindRef.current = value;
    setKind(value);
    revisionRef.current += 1;
    notifyLeaveProtectionChanged(`quick-capture:${owner.current}`, leaveInstanceToken);
    persistErrorRef.current = null;
    setNotice("正在保留…");
    schedulePersist();
  };

  const initializeBaseline = () => {
    if (initializedRef.current) return Promise.resolve(draftRef.current);
    if (initialLoadPromiseRef.current) return initialLoadPromiseRef.current;
    const promise = client
      .getDraft()
      .then((current) => {
        const inputUnchanged = revisionRef.current === baselineStartRevisionRef.current;
        if (current) applyDraft(current, inputUnchanged);
        initializedRef.current = true;
        persistErrorRef.current = null;
        setNotice(current ? "草稿已恢复" : inputUnchanged ? "" : "权威基线已读取，正在保留加载期间输入");
        return current;
      })
      .catch((error) => {
        persistErrorRef.current = "initial_load_failed";
        setNotice("权威草稿读取失败；本地输入已保留，重试保存前不会创建新记录");
        throw error;
      })
      .finally(() => {
        if (initialLoadPromiseRef.current === promise) initialLoadPromiseRef.current = null;
      });
    initialLoadPromiseRef.current = promise;
    return promise;
  };

  const syncAfterCommit = async (binding: CaptureBinding, frozenRevision: number) => {
    await persistChainRef.current.catch(() => undefined);
    const returned = await client.getDraft();
    let loaded = returned?.captureId === binding.captureId ? null : returned;
    const hasLaterInput = revisionRef.current > frozenRevision;
    if (hasLaterInput) {
      const latestText = textRef.current;
      const latestKind = kindRef.current;
      const latestRevision = revisionRef.current;
      if (!loaded || loaded.text !== latestText || loaded.captureType !== latestKind) {
        const captureId = loaded?.captureId ?? binding.nextCaptureId;
        await client.saveDraft(storeGeneration, captureId, loaded?.version ?? null, latestKind, latestText);
        loaded = {
          captureId,
          captureType: latestKind,
          text: latestText,
          saveState: "editing",
          pendingOperationId: null,
          version: (loaded?.version ?? 0) + 1,
        };
      }
      applyDraft(loaded, false);
      persistedRevisionRef.current = latestRevision;
      persistErrorRef.current = null;
    } else {
      applyDraft(loaded);
      persistedRevisionRef.current = revisionRef.current;
    }
    const hasLaterImage =
      imageRevisionRef.current > (binding.imageRevision ?? imageRevisionRef.current) ||
      Boolean(uploadedRef.current && uploadedRef.current.assetDigest !== binding.image?.assetDigest);
    if (hasLaterImage) {
      if (loaded && uploadedRef.current) writeImage(loaded.captureId, uploadedRef.current);
    } else {
      clearImage();
      setUploaded(null);
      releaseLocalIdeaImage(imageRef.current);
      imageRef.current = null;
      setImage(null);
      setUpload("idle");
    }
    return loaded;
  };
  const authoritativePending = async (journal: RecoveryJournalV1<CaptureBinding>) => {
    const binding = journal.binding;
    const pending: CapturePending | null = await client.getPending(
      storeGeneration,
      binding.captureId,
      journal.operationId,
    );
    if (
      !pending ||
      pending.storeGeneration !== storeGeneration ||
      pending.captureId !== binding.captureId ||
      pending.operationId !== journal.operationId
    )
      throw { code: "operation_conflict", detail: "权威 pending 与原操作身份不一致" };
    const draftHash = await sha256(pending.captureType, pending.text);
    const bindingHash = await sha256(pending.captureType, pending.text, binding.image?.assetDigest);
    if (
      pending.captureType !== binding.captureType ||
      pending.payloadHash !== draftHash ||
      binding.payloadHash !== bindingHash
    )
      throw { code: "operation_conflict", detail: "权威 pending 与原冻结载荷不一致" };
    return {
      captureId: binding.captureId,
      captureType: pending.captureType,
      text: pending.text,
      saveState: "pending",
      pendingOperationId: journal.operationId,
      version: binding.version,
    } satisfies CaptureDraft;
  };
  const finishCommitted = async (
    journal: RecoveryJournalV1<CaptureBinding>,
    frozenRevision: number,
    message: string,
  ) => {
    const syncing = writeJournal(
      "capture.commit",
      journal.operationId,
      storeGeneration,
      journal.binding,
      "sync_pending",
    );
    pendingRef.current = syncing;
    try {
      const later = await syncAfterCommit(journal.binding, frozenRevision);
      removeJournal(journal.operationId);
      pendingRef.current = null;
      let releaseFailed = false;
      try {
        await releaseTerminal();
      } catch {
        releaseFailed = true;
      }
      setNotice(
        releaseFailed
          ? "主记录已提交；临时提交锁清理未确认，将自动过期且不会重复创建"
          : later
            ? "原记录已提交，后续输入已保留"
            : message,
      );
      try {
        await onCommitted?.(Boolean(later));
      } catch {
        setNotice("已提交，列表同步待重试");
      }
      return true;
    } catch (error) {
      await releaseTerminal().catch(() => undefined);
      setNotice("主记录已提交，草稿同步待恢复；将沿原操作身份继续，不会重复创建");
      throw error;
    }
  };
  const resumePending = async (journal: RecoveryJournalV1<CaptureBinding>) => {
    const resumeRevision = revisionRef.current;
    if (leaseLostRef.current || !(await holdLease(journal.operationId))) {
      setNotice("另一窗口正在提交或对账；本窗口输入保持只读等待");
      return false;
    }
    const receipt = await client.operation?.(journal.operationId);
    if (receipt?.outcome === "committed") return finishCommitted(journal, resumeRevision, "上次记录已确认提交");
    if (receipt?.outcome === "explicit_failed") {
      writeJournal("capture.commit", journal.operationId, storeGeneration, journal.binding, "explicit_failed");
      pendingRef.current = null;
      await releaseTerminal();
      setNotice("上次保存明确失败，原草稿与输入仍保留，可重新提交");
      return false;
    }
    if (journal.state === "sync_pending") {
      setNotice("主记录已提交但权威收据暂不可读；原同步身份已保留");
      return false;
    }
    const frozen = await authoritativePending(journal);
    await client.commit(storeGeneration, frozen, {
      operationId: journal.operationId,
      targetId: journal.binding.targetId,
      nextCaptureId: journal.binding.nextCaptureId,
      image: journal.binding.image,
      attachmentId: journal.binding.attachmentId,
    });
    return finishCommitted(journal, resumeRevision, "上次记录已完成对账");
  };

  const uploadCurrentImage = async (local: LocalIdeaImage) => {
    setUpload("uploading");
    setNotice("截图正在保存到本机待提交区…");
    const promise = uploadLocalIdeaImage(local, client.uploadIdeaImage)
      .then(async (uploaded) => {
        if (imageRef.current !== local) return null;
        setUploaded(uploaded);
        setUpload("idle");
        const saved = await flushLatest();
        if (saved) writeImage(saved.captureId, uploaded);
        setNotice("截图已保存到本机待提交区");
        return uploaded;
      })
      .catch((error) => {
        if (imageRef.current === local) {
          setUpload("failed");
          setNotice(`截图保存失败：${commandError(error).detail || "请重试或移除截图"}`);
        }
        throw error;
      })
      .finally(() => {
        if (uploadPromiseRef.current === promise) uploadPromiseRef.current = null;
      });
    uploadPromiseRef.current = promise;
    return promise;
  };
  const submitNow = async () => {
    if (busyRef.current || (!textRef.current.trim() && !imageRef.current && !uploadedRef.current)) return;
    if (uploadedRef.current && kindRef.current !== "idea") {
      setNotice("旧待提交截图与当前任务类型冲突；请移除截图或明确选择想法后再保存");
      return;
    }
    busyRef.current = true;
    setBusy(true);
    let dispatchPhase: "preparing" | "dispatched" | "committed" = "preparing";
    try {
      const existing =
        pendingRef.current ??
        listJournals<CaptureBinding>("capture.commit").find((item) => item.storeGeneration === storeGeneration) ??
        null;
      if (existing) {
        pendingRef.current = existing;
        await resumePending(existing);
        return;
      }
      window.clearTimeout(timer.current);
      if (imageRef.current && !uploadedRef.current)
        await (uploadPromiseRef.current ?? uploadCurrentImage(imageRef.current));
      const type: CaptureType = uploadedRef.current ? "idea" : kindRef.current;
      const value = textRef.current.trim() || screenshotTitle();
      if (type !== kindRef.current) {
        kindRef.current = type;
        setKind(type);
        revisionRef.current += 1;
      }
      if (value !== textRef.current) {
        textRef.current = value;
        setText(value);
        revisionRef.current += 1;
      }
      const frozenRevision = revisionRef.current;
      const saved = await flushLatest();
      if (!saved?.captureType) throw { code: "validation_failed", detail: "快速记录草稿尚未持久化" };
      const operationId = crypto.randomUUID();
      if (!(await holdLease(operationId))) {
        setNotice("另一个快速记录窗口正在提交；本窗口输入仍保留");
        return;
      }
      const binding: CaptureBinding = {
        captureId: saved.captureId,
        version: saved.version,
        captureType: saved.captureType,
        payloadHash: await sha256(saved.captureType, saved.text, uploadedRef.current?.assetDigest),
        targetId: crypto.randomUUID(),
        nextCaptureId: crypto.randomUUID(),
        image: uploadedRef.current,
        attachmentId: uploadedRef.current ? crypto.randomUUID() : null,
        imageRevision: imageRevisionRef.current,
      };
      const journal = writeJournal("capture.commit", operationId, storeGeneration, binding);
      pendingRef.current = journal;
      dispatchPhase = "dispatched";
      await client.commit(storeGeneration, saved, {
        operationId,
        targetId: binding.targetId,
        nextCaptureId: binding.nextCaptureId,
        image: binding.image,
        attachmentId: binding.attachmentId,
      });
      dispatchPhase = "committed";
      await finishCommitted(journal, frozenRevision, saved.captureType === "task" ? "任务已创建" : "想法已收进收件箱");
    } catch (error) {
      const problem = commandError(error);
      const journal = pendingRef.current;
      if (journal?.state === "sync_pending" || dispatchPhase === "committed") {
        setNotice("主记录已提交，草稿同步待恢复；原操作身份已保留");
      } else if (journal) {
        const terminal =
          problem.code.includes("conflict") || ["validation_failed", "target_inactive"].includes(problem.code);
        writeJournal(
          "capture.commit",
          journal.operationId,
          storeGeneration,
          journal.binding,
          terminal ? "explicit_failed" : "result_unknown",
        );
        if (terminal) {
          pendingRef.current = null;
          await releaseTerminal();
        }
        setNotice(
          isUnknown(problem.code) ? "结果未知，原身份已保留且本窗口持续续租" : `${problem.code}：${problem.detail}`,
        );
      } else {
        await releaseTerminal().catch(() => undefined);
        setNotice(`尚未提交：${problem.detail || problem.code}；输入仍保留，可重试`);
      }
    } finally {
      busyRef.current = false;
      setBusy(false);
    }
  };
  const submit = () => {
    if (busyRef.current) return submitPromiseRef.current ?? Promise.resolve();
    const promise = submitNow().finally(() => {
      if (submitPromiseRef.current === promise) submitPromiseRef.current = null;
    });
    submitPromiseRef.current = promise;
    return promise;
  };

  // Until the shared draft (written by another page or the shortcut window) has been read,
  // typing would race it and overwrite it; the read is local and usually takes a few ms.
  const [baselinePending, setBaselinePending] = useState(true);
  useEffect(() => {
    let disposed = false;
    void initializeBaseline()
      .finally(() => {
        if (!disposed) setBaselinePending(false);
      })
      .then(async (current) => {
        if (disposed) return;
        const durable = readImage(storeGeneration);
        const imageUnchanged = imageRevisionRef.current === baselineStartImageRevisionRef.current;
        const inputUnchanged = revisionRef.current === baselineStartRevisionRef.current;
        if (durable && current?.captureId === durable.captureId && imageUnchanged) {
          setUploaded(durable.descriptor);
          if (inputUnchanged) {
            kindRef.current = "idea";
            setKind("idea");
            setNotice("待提交截图已恢复；预览需重新粘贴，保存能力仍保留");
          } else {
            setNotice("旧待提交截图已恢复；当前输入和类型保持不变，请移除截图或重新选择想法");
          }
        }
        if (revisionRef.current > persistedRevisionRef.current) {
          await flushLatest();
          if (current && !disposed) setNotice("草稿已恢复");
        }
        const pending = listJournals<CaptureBinding>("capture.commit").find(
          (item) => item.storeGeneration === storeGeneration,
        );
        if (!pending || disposed) return;
        pendingRef.current = pending;
        setNotice("正在对账上次未确认的快速记录…");
        try {
          await resumePending(pending);
        } catch (error) {
          const problem = commandError(error);
          setNotice(`对账未结束：${problem.detail || problem.code}；原身份和当前输入均保留`);
        }
      })
      .catch(() => {
        if (!disposed) setNotice("草稿或待对账记录暂时不可用；本地输入仍保留");
      });
    return () => {
      disposed = true;
    };
  }, [client, storeGeneration]);
  useEffect(
    () =>
      registerLeaveProtection({
        id: `quick-capture:${owner.current}`,
        instanceToken: leaveInstanceToken,
        shouldProtect: () => {
          const hasLocalWork =
            revisionRef.current > baselineStartRevisionRef.current ||
            Boolean(textRef.current.trim()) ||
            Boolean(imageRef.current || uploadedRef.current || pendingRef.current);
          return (
            (!initializedRef.current && hasLocalWork) ||
            persistedRevisionRef.current < revisionRef.current ||
            (Boolean(persistErrorRef.current) && hasLocalWork) ||
            uploadStateRef.current !== "idle" ||
            busyRef.current ||
            Boolean(pendingRef.current) ||
            leaseLostRef.current
          );
        },
        revision: () => `${revisionRef.current}:${imageRevisionRef.current}`,
        request: (continueLeave) => {
          window.clearTimeout(timer.current);
          void (async () => {
            try {
              for (;;) {
                await flushLatest();
                if (uploadPromiseRef.current) await uploadPromiseRef.current;
                if (submitPromiseRef.current) await submitPromiseRef.current;
                if (pendingRef.current) await resumePending(pendingRef.current);
                await flushLatest();
                if (
                  persistErrorRef.current ||
                  uploadStateRef.current !== "idle" ||
                  busyRef.current ||
                  pendingRef.current ||
                  leaseLostRef.current
                )
                  return;
                if (persistedRevisionRef.current === revisionRef.current) {
                  continueLeave();
                  return;
                }
              }
            } catch {
              setNotice("尚有内容未安全保留，已阻止离开；请重试或移除失败截图");
            }
          })();
        },
      }),
    [client, storeGeneration],
  );
  useEffect(
    () => () => {
      window.clearTimeout(timer.current);
      window.clearInterval(renewTimer.current);
      releaseLocalIdeaImage(imageRef.current);
    },
    [],
  );

  const onPaste = async (event: ClipboardEvent<HTMLInputElement>) => {
    const file = clipboardImage(event);
    if (!file) return;
    event.preventDefault();
    await pasteImageFile(file);
  };
  /** A paste that lands while the shared draft is still being read is applied right after it. */
  const deferPaste = (event: ClipboardEvent<HTMLInputElement>) => {
    event.preventDefault();
    const file = clipboardImage(event);
    const pasted = file ? "" : event.clipboardData.getData("text/plain");
    void initializeBaseline()
      .catch(() => undefined)
      .then(() => {
        if (file) return pasteImageFile(file);
        if (pasted) editText(textRef.current + pasted);
      });
  };
  const pasteImageFile = async (file: File) => {
    try {
      const next = await prepareLocalIdeaImage(file);
      releaseLocalIdeaImage(imageRef.current);
      imageRevisionRef.current += 1;
      revisionRef.current += 1;
      imageRef.current = next;
      setImage(next);
      setUploaded(null);
      notifyLeaveProtectionChanged(`quick-capture:${owner.current}`, leaveInstanceToken);
      clearImage();
      if (kindRef.current !== "idea") editKind("idea");
      await flushLatest();
      await uploadCurrentImage(next);
    } catch (error) {
      setUpload("failed");
      setNotice(error instanceof Error ? error.message : "截图无法读取或保存");
    }
  };
  const removeImage = () => {
    imageRevisionRef.current += 1;
    releaseLocalIdeaImage(imageRef.current);
    imageRef.current = null;
    setImage(null);
    setUploaded(null);
    setUpload("idle");
    clearImage();
    notifyLeaveProtectionChanged(`quick-capture:${owner.current}`, leaveInstanceToken);
    setNotice("截图已移除，文字草稿仍保留");
  };
  return (
    <form
      className={compact ? "quick-capture compact" : "quick-capture"}
      aria-label="快速记录"
      onSubmit={(event) => {
        event.preventDefault();
        void submit();
      }}
    >
      <div className="capture-kind" role="group" aria-label="记录类型">
        <button
          type="button"
          aria-pressed={kind === "task"}
          onClick={() => {
            if (image || uploadedImage) {
              setNotice("移除截图后才能切换为任务");
              return;
            }
            editKind("task");
          }}
        >
          任务
        </button>
        <button type="button" aria-pressed={kind === "idea"} onClick={() => editKind("idea")}>
          想法
        </button>
      </div>
      <input
        aria-label="快速记录内容"
        placeholder={kind === "task" ? "输入任务，按 Enter 保存" : "输入想法或粘贴截图"}
        value={text}
        readOnly={baselinePending}
        aria-busy={baselinePending}
        onPaste={(event) => {
          if (baselinePending) deferPaste(event);
          else void onPaste(event);
        }}
        onChange={(event) => editText(event.target.value)}
        onKeyDown={(event) => {
          if (event.nativeEvent.isComposing) return;
          if (event.key === "Enter" && !event.shiftKey) {
            event.preventDefault();
            void submit();
          }
        }}
        autoFocus={compact}
      />
      {image || uploadedImage ? (
        <div className="quick-capture-image">
          {image ? (
            <img src={image.previewUrl} alt="待保存截图" />
          ) : (
            <span className="quick-capture-image-placeholder" role="img" aria-label="待提交截图预览不可用">
              ▣
            </span>
          )}
          <span>
            {uploadState === "uploading"
              ? "正在保存截图…"
              : uploadState === "failed"
                ? "截图保存失败"
                : "截图已在本机待提交区"}
          </span>
          {uploadState === "failed" && image ? (
            <button type="button" onClick={() => void uploadCurrentImage(image)}>
              重试截图
            </button>
          ) : null}
          <button type="button" onClick={removeImage}>
            移除截图
          </button>
        </div>
      ) : null}
      <button
        className="capture-submit"
        type="submit"
        disabled={busy || uploadState === "uploading" || (!text.trim() && !image && !uploadedImage)}
      >
        {uploadState === "uploading" ? "保存截图中…" : busy ? "正在保存…" : pendingRef.current ? "继续对账" : "保存"}
      </button>
      <span className="capture-notice" role="status">
        {notice || "Enter 保存 · 截图可直接 ⌘V"}
      </span>
    </form>
  );
}
