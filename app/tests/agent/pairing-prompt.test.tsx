import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { PairingPrompt } from "../../src/features/agent/pairing-prompt";
import type { AgentClient, PairingRequest } from "../../src/features/agent/agent-client";

const NOW = Date.UTC(2026, 11, 1, 12);
const request = (over: Partial<PairingRequest> = {}): PairingRequest => ({
  requestId: "11111111-1111-4111-8111-111111111111",
  clientId: "codex-mcp-client",
  clientName: "codex-mcp-client",
  displayName: "Codex",
  clientVersion: "0.50.0",
  kind: "first",
  requestedAtMs: NOW - 5 * 60_000,
  pid: 7,
  launcher: "/opt/homebrew/bin/codex",
  ...over,
});
const client = (): AgentClient => ({
  snapshot: vi.fn(),
  revoke: vi.fn(),
  setLocked: vi.fn(),
  pairingRequests: vi.fn(async () => []),
  approvePairing: vi.fn(async () => undefined),
  rejectPairing: vi.fn(async () => undefined),
  connectionInfo: vi.fn(),
});

describe("AI 助手连接提示", () => {
  it("续期时问「继续允许」，写清谁启动的、多久前；只允许读取会传 read", async () => {
    const api = client();
    const onDecided = vi.fn();
    const changed = vi.fn();
    window.addEventListener("workbench:agents-changed", changed);
    render(
      <PairingPrompt
        requests={[
          request({ kind: "renew" }),
          request({ requestId: "22222222-2222-4222-8222-222222222222", clientId: "cursor", displayName: "Cursor" }),
        ]}
        onDecided={onDecided}
        client={api}
        now={() => NOW}
      />,
    );
    const dialog = screen.getByRole("alertdialog", { name: "Codex 的连接到期了，继续允许？" });
    expect(dialog).toHaveTextContent("由 codex 启动 · 5 分钟前 · 还有 1 个在等");
    fireEvent.click(screen.getByRole("button", { name: "只允许读取" }));
    await waitFor(() =>
      expect(api.approvePairing).toHaveBeenCalledWith("11111111-1111-4111-8111-111111111111", "read"),
    );
    await waitFor(() => expect(onDecided).toHaveBeenCalled());
    expect(changed).toHaveBeenCalled();
    window.removeEventListener("workbench:agents-changed", changed);
  });

  it("拒绝只删请求；失败时说明原因并重新读请求", async () => {
    const api = client();
    vi.mocked(api.rejectPairing).mockRejectedValueOnce({ code: "invalid_client", detail: "agent pairing failed" });
    const onDecided = vi.fn();
    render(<PairingPrompt requests={[request()]} onDecided={onDecided} client={api} now={() => NOW} />);
    fireEvent.click(screen.getByRole("button", { name: "拒绝" }));
    expect(await screen.findByText("agent pairing failed")).toBeVisible();
    expect(api.approvePairing).not.toHaveBeenCalled();
    expect(onDecided).toHaveBeenCalled();
  });

  it("请求已失效时说明并重读；换成下一条后不带上一条的错误", async () => {
    const api = client();
    vi.mocked(api.approvePairing).mockRejectedValueOnce({
      code: "pairing_request_gone",
      detail: "agent pairing failed",
    });
    const onDecided = vi.fn();
    const { rerender } = render(
      <PairingPrompt requests={[request()]} onDecided={onDecided} client={api} now={() => NOW} />,
    );
    fireEvent.click(screen.getByRole("button", { name: "允许读取和修改" }));
    expect(await screen.findByText(/这个请求已经失效了/)).toBeVisible();
    rerender(
      <PairingPrompt
        requests={[request({ requestId: "33333333-3333-4333-8333-333333333333", displayName: "Cursor" })]}
        onDecided={onDecided}
        client={api}
        now={() => NOW}
      />,
    );
    expect(screen.getByRole("alertdialog", { name: "Cursor 想连接工作台" })).toBeVisible();
    expect(screen.queryByText(/失效/)).not.toBeInTheDocument();
  });

  it("没有请求时什么都不显示", () => {
    const { container } = render(<PairingPrompt requests={[]} onDecided={() => undefined} client={client()} />);
    expect(container).toBeEmptyDOMElement();
  });
});
