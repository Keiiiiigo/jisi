import { useEffect, useRef, useState, type KeyboardEvent } from "react";
import { tauriWorkbenchClient, commandError } from "../home/workbench-client";
import { captureClient, type ShortcutPolicy } from "./capture-client";
import { listJournals, removeJournal, writeJournal } from "./recovery-journal";

type ShortcutBinding = {
  policy: ShortcutPolicy;
  enabled: boolean;
  accelerator: string | null;
};

export function CaptureSettingsPage({ embedded = false }: { embedded?: boolean } = {}) {
  const [store, setStore] = useState("");
  const [policy, setPolicy] = useState<ShortcutPolicy | null>(null);
  const [enabled, setEnabled] = useState(false);
  const [accelerator, setAccelerator] = useState("");
  const [notice, setNotice] = useState("");
  const [recording, setRecording] = useState(false);
  const policyRef = useRef<ShortcutPolicy | null>(null);
  const recorderRef = useRef<HTMLButtonElement | null>(null);
  const cardRef = useRef<HTMLElement | null>(null);
  /** 失败回包来得晚时，她可能已经在别处打字了；只有焦点还在这里才自动进入录入。 */
  const focusStillHere = () => {
    const active = document.activeElement;
    return !active || active === document.body || Boolean(cardRef.current?.contains(active));
  };
  useEffect(() => {
    if (recording) recorderRef.current?.focus();
  }, [recording]);
  /** Settings changes run one after another so the last thing the person chose is what sticks. */
  const applyQueue = useRef<Promise<void>>(Promise.resolve());

  const applySeq = useRef(0);
  /** Always refreshes the base for the next write; only the newest choice may change what the switch shows. */
  const load = (seq?: number) =>
    captureClient.shortcut().then((value) => {
      policyRef.current = value;
      setPolicy(value);
      // Decided when the answer arrives, not when it was asked: a newer choice may have been made meanwhile.
      if (seq !== undefined && seq !== applySeq.current) return;
      setEnabled(value.enabled);
      setAccelerator(value.accelerator ?? "");
    });

  useEffect(() => {
    void load().catch((error) => {
      const result = commandError(error);
      setNotice("暂时读不到快捷键设置：" + result.detail);
    });
    void tauriWorkbenchClient
      .bootstrap("project", "priority")
      .then(async (snapshot) => {
        setStore(snapshot.storeGeneration);
        const pending = listJournals<ShortcutBinding>("shortcut.update").find(
          (journal) => journal.storeGeneration === snapshot.storeGeneration,
        );
        if (!pending) return;
        const receipt = await captureClient.operation(pending.operationId);
        if (receipt?.outcome === "committed") {
          removeJournal(pending.operationId);
          await load();
          setNotice("");
        } else if (!receipt || receipt.outcome === "prepared") {
          const binding = pending.binding;
          await captureClient.updateShortcut(
            snapshot.storeGeneration,
            binding.policy,
            binding.enabled,
            binding.accelerator,
            pending.operationId,
          );
          removeJournal(pending.operationId);
          await load();
          setNotice("");
        }
      })
      .catch((error) => {
        const result = commandError(error);
        setNotice("");
      });
  }, []);

  const apply = (nextEnabled: boolean, nextAccelerator: string | null) => {
    setEnabled(nextEnabled);
    setAccelerator(nextAccelerator ?? "");
    const seq = ++applySeq.current;
    const run = () => applyNow(nextEnabled, nextAccelerator, seq);
    applyQueue.current = applyQueue.current.then(run, run);
    return applyQueue.current;
  };

  const applyNow = async (nextEnabled: boolean, nextAccelerator: string | null, seq: number) => {
    const latest = () => seq === applySeq.current;
    const policy = policyRef.current;
    if (!policy || !store) return;
    const operationId = crypto.randomUUID();
    const binding: ShortcutBinding = { policy, enabled: nextEnabled, accelerator: nextAccelerator };
    writeJournal("shortcut.update", operationId, store, binding);
    try {
      await captureClient.updateShortcut(store, policy, nextEnabled, nextAccelerator, operationId);
      removeJournal(operationId);
      if (latest()) setNotice("");
      await load(seq);
    } catch (error) {
      const result = commandError(error);
      writeJournal(
        "shortcut.update",
        operationId,
        store,
        binding,
        ["version_conflict", "validation_failed", "shortcut_conflict"].includes(result.code)
          ? "explicit_failed"
          : "result_unknown",
      );
      if (
        latest() &&
        nextEnabled &&
        ["shortcut_conflict", "validation_failed"].includes(result.code) &&
        focusStillHere()
      )
        setRecording(true);
      if (latest())
        setNotice(
          result.code === "shortcut_conflict"
            ? "这个组合已被其他应用占用，换一个试试；原来的快捷键仍然可用"
            : result.code === "validation_failed"
              ? "这个组合不能用，请换一个；原来的快捷键仍然可用"
              : "没能设置成功，原来的快捷键仍然可用",
        );
      await load(seq).catch(() => undefined);
    }
  };

  const onRecordKey = (event: KeyboardEvent<HTMLButtonElement>) => {
    if (!recording) return;
    event.preventDefault();
    event.stopPropagation();
    if (event.key === "Escape") {
      setRecording(false);
      return;
    }
    if ((event.key === "Backspace" || event.key === "Delete") && !event.metaKey && !event.ctrlKey && !event.altKey) {
      setRecording(false);
      void apply(false, null);
      return;
    }
    if (MODIFIER_CODES.has(event.code)) return;
    if (!event.metaKey && !event.ctrlKey && !event.altKey) {
      setNotice("请至少按住 ⌘、⌥ 或 ⌃ 中的一个，再按一个字母或数字");
      return;
    }
    if (!/^[A-Za-z0-9]+$/.test(event.code)) return;
    const parts = [
      event.ctrlKey ? "Control" : null,
      event.altKey ? "Option" : null,
      event.shiftKey ? "Shift" : null,
      event.metaKey ? "Command" : null,
      event.code,
    ].filter(Boolean);
    setRecording(false);
    void apply(true, parts.join("+"));
  };

  const runtimeProblem = enabled && policy?.runtimeState === "registration_failed";
  /** 从没设过时先摆一个候选组合，打开开关才去注册，不替她静默开启。 */
  const shown = accelerator || DEFAULT_ACCELERATOR;
  const card = (
    <section className="settings-card" ref={cardRef}>
      <div className="settings-row">
        <div>
          <h3>
            全局快捷键 <kbd className="shortcut-key">{formatAccelerator(shown)}</kbd>
          </h3>
          <p>
            {enabled
              ? "在任何应用里按下就能记一条待办或想法。"
              : accelerator
                ? "已关闭。打开开关就能在任何应用里按下记一条。"
                : "已经帮你选好这个组合，打开开关就能在任何应用里按下记一条。"}
          </p>
        </div>
        <div className="settings-actions">
          <button
            type="button"
            className={`settings-secondary shortcut-recorder${recording ? " recording" : ""}`}
            aria-label={recording ? "正在录入快捷键" : "更改快捷键"}
            onClick={() => {
              setRecording(true);
              setNotice("");
            }}
            onKeyDown={onRecordKey}
            onBlur={() => setRecording(false)}
            ref={recorderRef}
            disabled={!policy || !store}
          >
            {recording ? "请按下组合键…（Esc 取消）" : "更改"}
          </button>
          <label className="switch">
            <input
              type="checkbox"
              role="switch"
              aria-label="启用全局快捷键"
              checked={enabled}
              disabled={!policy || !store}
              onChange={(event) => {
                setRecording(false);
                void apply(event.target.checked, event.target.checked ? shown : accelerator || null);
              }}
            />
            <span aria-hidden="true" />
          </label>
        </div>
      </div>
      {runtimeProblem ? (
        <p className="save-notice warning" role="alert">
          快捷键没能生效{policy?.runtimeError ? `：${policy.runtimeError}` : ""}。可以点「更改」换一个组合试试。
        </p>
      ) : null}
      {notice ? (
        <p role="status" className="settings-status">
          {notice}
        </p>
      ) : null}
    </section>
  );
  if (embedded) return card;
  return (
    <main className="page-shell settings-page">
      <header className="hero">
        <div className="title-block">
          <h1>快速记录</h1>
        </div>
      </header>
      {card}
    </main>
  );
}

/** 默认候选：⌃⌥N。避开 ⌃Space / ⌃⌥Space（macOS 切换输入法）和 ⌥Space（ChatGPT 等常用）。 */
export const DEFAULT_ACCELERATOR = "Control+Option+KeyN";

const MODIFIER_CODES = new Set([
  "ShiftLeft",
  "ShiftRight",
  "ControlLeft",
  "ControlRight",
  "AltLeft",
  "AltRight",
  "MetaLeft",
  "MetaRight",
]);

export function formatAccelerator(value: string | null): string {
  if (!value) return "";
  const symbols: Record<string, string> = { Control: "⌃", Option: "⌥", Shift: "⇧", Command: "⌘" };
  return value
    .split("+")
    .map((part) => symbols[part] ?? part.replace(/^Key/, "").replace(/^Digit/, ""))
    .join("");
}
