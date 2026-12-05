import { useCallback, useEffect, useRef, useState } from "react";
import { isTauri } from "@tauri-apps/api/core";
import {
  AGENTS_CHANGED_EVENT,
  tauriAgentClient,
  type AgentClient,
  type ControlSnapshot,
  type CredentialSummary,
  type PairingRequest,
} from "./agent-client";

export type CredentialHealth = "active" | "expired";

export function credentialHealth(credential: CredentialSummary, nowMs: number): CredentialHealth {
  return credential.expiresAtMs <= nowMs ? "expired" : "active";
}

/**
 * 每个 AI 助手（按凭证名字区分）只看最新签发、未撤销的那一个凭证：
 * 重新允许后旧凭证退到技术详情里。
 */
export function connectedAgents(control: ControlSnapshot): CredentialSummary[] {
  const latest = new Map<string, CredentialSummary>();
  for (const credential of control.credentials) {
    if (credential.revokedAtMs !== null) continue;
    const key = credential.label.trim();
    const current = latest.get(key);
    if (!current || credential.issuedAtMs > current.issuedAtMs) latest.set(key, credential);
  }
  return [...latest.values()].sort((left, right) => right.issuedAtMs - left.issuedAtMs);
}

/** AI 助手发起连接后多快能看到提示：窗口开着时每 3 秒看一次（只读一个文件夹）。 */
export const PAIRING_POLL_MS = 3000;
const requestKey = (request: PairingRequest) => request.requestId;

/**
 * 等「允许」的连接请求。启动时、窗口回到前台时、每 3 秒、设置页有变化时各读一次；读失败时不打扰。
 * 出现新请求时让 Dock 图标跳一下，人在 AI 助手那边也能注意到。
 */
export function useAgentPairing(enabled: boolean, client: AgentClient = tauriAgentClient) {
  const [requests, setRequests] = useState<PairingRequest[]>([]);
  const sequence = useRef(0);
  const seen = useRef(new Set<string>());
  const refresh = useCallback(() => {
    if (!enabled || !isTauri()) return;
    const id = ++sequence.current;
    client
      .pairingRequests()
      .then((next) => {
        if (id !== sequence.current) return;
        const fresh = next.some((request) => !seen.current.has(requestKey(request)));
        seen.current = new Set(next.map(requestKey));
        setRequests(next);
        if (fresh) void requestAttention();
      })
      .catch(() => undefined);
  }, [client, enabled]);
  useEffect(() => {
    refresh();
    window.addEventListener("focus", refresh);
    window.addEventListener(AGENTS_CHANGED_EVENT, refresh);
    const timer = window.setInterval(refresh, PAIRING_POLL_MS);
    return () => {
      window.removeEventListener("focus", refresh);
      window.removeEventListener(AGENTS_CHANGED_EVENT, refresh);
      window.clearInterval(timer);
    };
  }, [refresh]);
  return { requests, refresh };
}

async function requestAttention() {
  try {
    const { getCurrentWindow, UserAttentionType } = await import("@tauri-apps/api/window");
    await getCurrentWindow().requestUserAttention(UserAttentionType.Informational);
  } catch {
    /* 没有权限或不在 Tauri 里：只是少一次 Dock 跳动 */
  }
}
