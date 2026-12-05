import { useState } from "react";
import { commandError } from "../home/workbench-client";
import {
  notifyAgentsChanged,
  tauriAgentClient,
  type AgentClient,
  type PairingAccess,
  type PairingRequest,
} from "./agent-client";

function launcherName(path: string | null) {
  if (!path) return null;
  const parts = path.split("/").filter(Boolean);
  return parts[parts.length - 1] ?? path;
}

function agoText(ms: number, nowMs: number) {
  const minutes = Math.floor(Math.max(0, nowMs - ms) / 60_000);
  if (minutes < 1) return "刚刚";
  if (minutes < 60) return `${minutes} 分钟前`;
  return `${Math.floor(minutes / 60)} 小时前`;
}

/**
 * AI 助手第一次连上来（或连接到期）时，在任何页面右上角请用户决定。
 * 一次只问一个；凭证由工作台签发并直接交给那个 AI 助手，这里不经手。
 */
export function PairingPrompt({
  requests,
  onDecided,
  client = tauriAgentClient,
  now = Date.now,
}: {
  requests: PairingRequest[];
  onDecided: () => void;
  client?: AgentClient;
  now?: () => number;
}) {
  const [busy, setBusy] = useState(false);
  /** 错误跟着请求走：这一条失败了，换成下一条时不能还挂着上一条的错误。 */
  const [error, setError] = useState<{ requestId: string; text: string } | null>(null);
  const request = requests[0];
  if (!request) return null;
  const decide = async (requestId: string, work: () => Promise<void>) => {
    setBusy(true);
    setError(null);
    try {
      await work();
      notifyAgentsChanged();
    } catch (cause) {
      const { code, detail } = commandError(cause);
      setError({
        requestId,
        text: code === "pairing_request_gone" ? "这个请求已经失效了（那边的会话可能已经关掉），已重新读取。" : detail,
      });
    } finally {
      setBusy(false);
      onDecided();
    }
  };
  const approve = (access: PairingAccess) =>
    decide(request.requestId, () => client.approvePairing(request.requestId, access));
  const reject = () => decide(request.requestId, () => client.rejectPairing(request.requestId));
  const errorText = error?.requestId === request.requestId ? error.text : "";
  const launcher = launcherName(request.launcher);
  const titleId = `pairing-${request.requestId}-title`;
  return (
    <div className="pairing-prompt" role="alertdialog" aria-labelledby={titleId} aria-describedby={`${titleId}-detail`}>
      <h2 id={titleId}>
        {request.kind === "renew" ? (
          <>
            <strong>{request.displayName}</strong> 的连接到期了，继续允许？
          </>
        ) : (
          <>
            <strong>{request.displayName}</strong> 想连接工作台
          </>
        )}
      </h2>
      <p id={`${titleId}-detail`}>
        {launcher ? <span title={request.launcher ?? undefined}>由 {launcher} 启动 · </span> : null}
        {agoText(request.requestedAtMs, now())}
        {requests.length > 1 ? ` · 还有 ${requests.length - 1} 个在等` : ""}
      </p>
      <p className="pairing-prompt-note">
        允许后它可以读你的任务、想法和知识卡；选「读取和修改」还能新建和修改。随时可以在设置里断开。
      </p>
      {errorText ? (
        <p className="save-notice warning" role="status">
          {errorText}
        </p>
      ) : null}
      <div className="settings-actions">
        <button type="button" className="settings-primary" disabled={busy} onClick={() => approve("readWrite")}>
          允许读取和修改
        </button>
        <button type="button" className="settings-secondary" disabled={busy} onClick={() => approve("read")}>
          只允许读取
        </button>
        <button type="button" className="settings-secondary" disabled={busy} onClick={reject}>
          拒绝
        </button>
      </div>
    </div>
  );
}
