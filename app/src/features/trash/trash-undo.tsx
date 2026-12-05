import { useEffect, useRef, useState } from "react";
import { usePausableTimeout } from "../../lib/use-pausable-timeout";
import { restoreRootFromTrash } from "./trash-operation";

/** A root the user just moved to the trash; `trashedVersion` is its version after the move. */
export type TrashedRoot = {
  rootKind: "task" | "idea" | "knowledge_card";
  id: string;
  title: string;
  trashedVersion: number;
};
type UndoState = {
  root: TrashedRoot;
  state: "ready" | "undoing" | "undone" | "failed" | "unknown" | "unknown-stale";
};
export type RestoreRoot = (
  storeGeneration: string,
  root: TrashedRoot,
) => Promise<{ outcome: string } | null | undefined>;

export const trashUndoMs = 6000;
/** A local undo usually lands in a few ms; only a slow one says「正在撤销…」. */
export const slowUndoMs = 200;

/** The title inside a toast: clipped when long so the action button always fits. */
export function ToastTitle({ title }: { title: string }) {
  return (
    <>
      「<span className="toast-title">{title}</span>」
    </>
  );
}

/**
 * Bottom toast shown right after a move to the trash: 「标题」已移入回收站 · 撤销.
 * Undo restores the same root by its post-move version; anything other than a
 * committed restore points the user to the trash page instead of guessing.
 * Every show/hide takes ownership of the toast: a late undo result for a toast that
 * has since been replaced only refreshes the list and never overwrites the newer toast.
 * The countdown pauses while the pointer rests on the toast or the window is in the background.
 */
export function useTrashUndo({
  storeGeneration,
  onRestored,
  restore = (generation, root) =>
    restoreRootFromTrash(generation, { rootKind: root.rootKind, rootId: root.id, objectVersion: root.trashedVersion }),
}: {
  storeGeneration: string;
  onRestored?: (root: TrashedRoot) => Promise<unknown> | void;
  /** Pages with an injectable client pass its restore; defaults to the Tauri command. */
  restore?: RestoreRoot;
}) {
  const [undo, setUndo] = useState<UndoState | null>(null);
  const [slow, setSlow] = useState(false);
  const countdown = usePausableTimeout();
  const slowTimer = useRef<number | undefined>(undefined);
  const mounted = useRef(true);
  const owner = useRef(0);
  const undoing = useRef<number | null>(null);
  // Always call the page's latest callbacks: its list filters may have changed while undoing.
  const latest = useRef({ onRestored, restore });
  latest.current = { onRestored, restore };
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      window.clearTimeout(slowTimer.current);
    };
  }, []);
  const put = (value: UndoState | null) => {
    countdown.clear();
    window.clearTimeout(slowTimer.current);
    if (!mounted.current) return;
    setSlow(false);
    setUndo(value);
    if (value?.state === "undoing")
      slowTimer.current = window.setTimeout(() => {
        if (mounted.current) setSlow(true);
      }, slowUndoMs);
    else if (value)
      countdown.start(trashUndoMs, () => {
        if (mounted.current) setUndo((current) => (current === value ? null : current));
      });
  };
  const show = (root: TrashedRoot) => {
    owner.current += 1;
    put({ root, state: "ready" });
  };
  const hide = () => {
    owner.current += 1;
    put(null);
  };
  const refresh = async (root: TrashedRoot) => {
    try {
      await latest.current.onRestored?.(root);
      return true;
    } catch {
      // A failed list refresh is retried by the page's own refresh.
      return false;
    }
  };
  const runUndo = async (value: UndoState) => {
    const token = owner.current;
    if (undoing.current === token || value.state !== "ready") return;
    undoing.current = token;
    put({ ...value, state: "undoing" });
    let outcome: "committed" | "failed" | "unknown" = "failed";
    try {
      const result = await latest.current.restore(storeGeneration, value.root);
      outcome =
        result?.outcome === "committed" ? "committed" : result?.outcome === "explicit_failed" ? "failed" : "unknown";
    } catch {
      // The command may have landed even though the answer was lost.
      outcome = "unknown";
    }
    if (undoing.current === token) undoing.current = null;
    const stillMine = owner.current === token;
    if (outcome === "failed") {
      if (stillMine) put({ ...value, state: "failed" });
      return;
    }
    if (outcome === "committed") {
      if (stillMine) put({ ...value, state: "undone" });
      await refresh(value.root);
      return;
    }
    // Unknown result: only claim "列表已刷新" once the refresh really happened.
    const refreshed = await refresh(value.root);
    if (owner.current === token) put({ ...value, state: refreshed ? "unknown" : "unknown-stale" });
  };
  const title = undo ? <ToastTitle title={undo.root.title} /> : null;
  const toast = undo ? (
    <div className="completion-toast trash-undo-toast" role="status" aria-label="回收站提示" {...countdown.hoverProps}>
      <span>
        {undo.state === "undoing" && slow ? (
          "正在撤销…"
        ) : undo.state === "undone" ? (
          <>已恢复{title}</>
        ) : undo.state === "failed" ? (
          <>没能撤销{title}，可以到回收站里恢复</>
        ) : undo.state === "unknown" ? (
          <>没能确认是否已撤销{title}，列表已刷新；没回来的话可以到回收站里恢复</>
        ) : undo.state === "unknown-stale" ? (
          <>没能确认是否已撤销{title}，列表也没刷新成功；可以稍后到回收站里看看</>
        ) : (
          <>{title}已移入回收站</>
        )}
      </span>
      {undo.state === "undone" ? null : ["failed", "unknown", "unknown-stale"].includes(undo.state) ? (
        <button type="button" onClick={() => put(null)}>
          知道了
        </button>
      ) : (
        <button type="button" disabled={undo.state === "undoing"} onClick={() => void runUndo(undo)}>
          撤销
        </button>
      )}
    </div>
  ) : null;
  return { show, hide, toast, visible: Boolean(undo) };
}
