import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { AgentPage, shellQuote } from "../../src/features/agent/agent-page";
import type {
  AgentClient,
  AgentDiagnosticsV2,
  ControlSnapshot,
  CredentialSummary,
} from "../../src/features/agent/agent-client";
import "../../src/styles.css";

const empty: ControlSnapshot = {
  locked: false,
  policyVersion: 1,
  serverNowMs: 10_000,
  credentials: [],
  recentAudit: [],
  unknownOperations: [],
  clientCheck: null,
};
const diagnostics = (control: ControlSnapshot): AgentDiagnosticsV2 => ({
  serverProtocolVersion: "workbench.v2",
  businessSchemaVersion: 8,
  catalog: { revision: "current", digest: "abc", publishedAtMs: 9_000, total: 96, available: 92, read: 35, write: 57 },
  control,
});
const info = {
  serverName: "jisi",
  command: "/Users/x/Applications/集思.app/Contents/MacOS/jisi",
  args: ["--mcp-stdio"],
};
function fakeClient(): AgentClient {
  let snapshot = empty;
  return {
    snapshot: vi.fn(async () => diagnostics(snapshot)),
    revoke: vi.fn(async () => {
      snapshot = { ...snapshot, credentials: snapshot.credentials.map((item) => ({ ...item, revokedAtMs: 2 })) };
    }),
    setLocked: vi.fn(async (locked) => {
      snapshot = { ...snapshot, locked, policyVersion: snapshot.policyVersion + 1 };
    }),
    pairingRequests: vi.fn(async () => []),
    approvePairing: vi.fn(async () => undefined),
    rejectPairing: vi.fn(async () => undefined),
    connectionInfo: vi.fn(async () => info),
  };
}

const DAY = 86_400_000;
const credential = (over: Partial<CredentialSummary>): CredentialSummary => ({
  credentialId: "c",
  label: "Codex",
  actorId: "agent:c",
  scopes: ["read", "business"],
  issuedAtMs: 1,
  expiresAtMs: 10_000 + 300 * DAY,
  lastUsedAtMs: null,
  revokedAtMs: null,
  ...over,
});
const withCredentials = (credentials: CredentialSummary[], extra: Partial<ControlSnapshot> = {}) =>
  diagnostics({ ...empty, credentials, ...extra });

describe("AI 助手设置", () => {
  it("连接 AI 助手：给一句不含密码的话，复制即可；没有签发凭证的按钮", async () => {
    const client = fakeClient();
    const writeText = vi.fn(async () => undefined);
    Object.assign(navigator, { clipboard: { writeText } });
    render(<AgentPage embedded client={client} />);
    const sentence = await screen.findByLabelText("发给 AI 助手的话");
    expect(sentence).toHaveTextContent("名字 jisi");
    expect(sentence).toHaveTextContent(`命令 ${info.command}`);
    expect(sentence).toHaveTextContent("参数 --mcp-stdio");
    expect(sentence).toHaveTextContent("全局（用户级）配置");
    expect(sentence).toHaveTextContent("不要另写脚本或换个名字去连");
    expect(sentence).not.toHaveTextContent(/swb_mcp|TOKEN/);
    fireEvent.click(screen.getByRole("button", { name: "复制这句话" }));
    await waitFor(() => expect(writeText).toHaveBeenCalledWith(expect.stringContaining(info.command)));
    expect(await screen.findByRole("button", { name: "已复制" })).toBeVisible();
    expect(screen.queryByRole("button", { name: /生成|复制凭证|显示凭证/ })).not.toBeInTheDocument();
  });

  it("自己手动配置默认收起；四种助手的配置都直接指向本应用、不含凭证", async () => {
    const client = fakeClient();
    render(<AgentPage embedded client={client} />);
    await screen.findByLabelText("发给 AI 助手的话");
    expect(screen.queryByLabelText("连接配置")).not.toBeInTheDocument();
    fireEvent.click(screen.getByText("自己手动配置"));
    const config = () => screen.getByLabelText("连接配置");
    expect(config()).toHaveTextContent("[mcp_servers.jisi]");
    expect(config()).toHaveTextContent(`command = "${info.command}"`);
    fireEvent.click(screen.getByRole("radio", { name: "Claude Code" }));
    expect(config()).toHaveTextContent(`claude mcp add jisi --scope user -- '${info.command}' --mcp-stdio`);
    fireEvent.click(screen.getByRole("radio", { name: "Claude 桌面版" }));
    expect(screen.getByText(/文件不存在就整段粘贴/)).toBeVisible();
    expect(JSON.parse(config().textContent!).mcpServers["jisi"]).toEqual({
      command: info.command,
      args: ["--mcp-stdio"],
    });
    for (const kind of ["Codex", "Claude Code", "Claude 桌面版", "Cursor"]) {
      fireEvent.click(screen.getByRole("radio", { name: kind }));
      expect(config()).not.toHaveTextContent(/TOKEN|swb_mcp|local\/bin/);
    }
  });

  it("每个助手只显示最新未撤销的凭证，写清能做什么和有效期；撤销的不显示", async () => {
    const client = fakeClient();
    vi.mocked(client.snapshot).mockResolvedValue(
      withCredentials([
        credential({ credentialId: "old", issuedAtMs: 1, expiresAtMs: 5_000 }),
        credential({ credentialId: "new", issuedAtMs: 2 }),
        credential({ credentialId: "ro", label: "Claude Code", scopes: ["read"] }),
        credential({ credentialId: "gone", label: "Cursor", revokedAtMs: 3 }),
      ]),
    );
    render(<AgentPage embedded client={client} />);
    expect(await screen.findByRole("heading", { name: "Codex · 已连接" })).toBeVisible();
    expect(screen.getAllByRole("heading", { name: /Codex/ })).toHaveLength(1);
    expect(screen.getByRole("heading", { name: "Claude Code · 已连接" })).toBeVisible();
    expect(screen.getByText(/只能读取。有效期到/)).toBeVisible();
    expect(screen.queryByRole("heading", { name: /Cursor/ })).not.toBeInTheDocument();
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    expect(screen.queryByText(/凭证 ID|c1|catalog/)).not.toBeInTheDocument();
  });

  it("终端命令里的路径按 shell 规则转义，$ 和单引号不会被展开或截断", () => {
    expect(shellQuote("--mcp-stdio")).toBe("--mcp-stdio");
    expect(shellQuote("/Apps/$HOME's app/bin")).toBe(`'/Apps/$HOME'\\''s app/bin'`);
  });

  it("同名助手有多个有效凭证时，显示权限合集，不让「只能读取」掩盖另一个还能改", async () => {
    const client = fakeClient();
    vi.mocked(client.snapshot).mockResolvedValue(
      withCredentials([
        credential({ credentialId: "rw", issuedAtMs: 1, scopes: ["read", "business"] }),
        credential({ credentialId: "ro", issuedAtMs: 2, scopes: ["read"] }),
      ]),
    );
    render(<AgentPage embedded client={client} />);
    expect(await screen.findByRole("heading", { name: "Codex · 已连接" })).toBeVisible();
    expect(screen.getByText(/可以读取和修改/)).toBeVisible();
  });

  it("过期的助手说明它下次连接时会请你允许，没有要手动处理的按钮", async () => {
    const client = fakeClient();
    vi.mocked(client.snapshot).mockResolvedValue(
      withCredentials([credential({ credentialId: "codex", expiresAtMs: 5_000, scopes: ["read", "business"] })]),
    );
    render(<AgentPage embedded client={client} />);
    expect(await screen.findByRole("heading", { name: "Codex · 已过期" })).toBeVisible();
    expect(screen.getByText(/下次连工作台时会弹出提示/)).toBeVisible();
    expect(screen.getByRole("button", { name: "移除 Codex" })).toBeVisible();
    expect(screen.queryByRole("button", { name: "重新连接" })).not.toBeInTheDocument();
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });

  it("在提示里允许之后，列表跟着刷新", async () => {
    const client = fakeClient();
    render(<AgentPage embedded client={client} />);
    await screen.findByLabelText("发给 AI 助手的话");
    const calls = vi.mocked(client.snapshot).mock.calls.length;
    window.dispatchEvent(new Event("workbench:agents-changed"));
    await waitFor(() => expect(vi.mocked(client.snapshot).mock.calls.length).toBeGreaterThan(calls));
  });

  it("断开是真实撤销并通知侧栏刷新", async () => {
    const client = fakeClient();
    const onChanged = vi.fn();
    vi.mocked(client.snapshot).mockResolvedValue(withCredentials([credential({ credentialId: "c9" })]));
    render(<AgentPage embedded client={client} onChanged={onChanged} />);
    fireEvent.click(await screen.findByRole("button", { name: "断开 Codex" }));
    await waitFor(() => expect(client.revoke).toHaveBeenCalledWith("c9"));
    await waitFor(() => expect(onChanged).toHaveBeenCalled());
  });

  it("技术详情默认收起；里面有紧急停用和工具目录", async () => {
    const client = fakeClient();
    render(<AgentPage embedded client={client} />);
    await screen.findByLabelText("发给 AI 助手的话");
    expect(screen.queryByText("协议版本")).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "立即停用" })).not.toBeInTheDocument();
    fireEvent.click(screen.getByText("技术详情"));
    expect(screen.getByText("92/96（读 35 · 写 57）")).toBeVisible();
    fireEvent.click(screen.getByRole("button", { name: "立即停用" }));
    await waitFor(() => expect(client.setLocked).toHaveBeenCalledWith(true));
  });

  it("读取失败时说明并能重试", async () => {
    const client = fakeClient();
    vi.mocked(client.snapshot)
      .mockRejectedValueOnce({ code: "transport_error", detail: "stdio unavailable" })
      .mockResolvedValueOnce(diagnostics(empty));
    render(<AgentPage embedded client={client} />);
    expect(await screen.findByRole("alert")).toHaveTextContent("读不到 AI 助手的连接状态");
    fireEvent.click(screen.getByRole("button", { name: "重试读取" }));
    await waitFor(() => expect(screen.queryByRole("alert")).not.toBeInTheDocument());
  });

  it("渲染异常只影响这一组，可重试", async () => {
    const client = fakeClient();
    const broken = diagnostics({ ...empty });
    Object.defineProperty(broken.control, "credentials", {
      get() {
        throw new Error("render probe");
      },
    });
    vi.mocked(client.snapshot).mockResolvedValue(broken);
    const consoleError = vi.spyOn(console, "error").mockImplementation(() => undefined);
    render(<AgentPage embedded client={client} />);
    expect(await screen.findByRole("alert")).toHaveTextContent("其他页面没有受到影响");
    expect(screen.getByRole("button", { name: "重试" })).toBeVisible();
    consoleError.mockRestore();
  });

  it("刷新中或刷新失败时，所有写操作都停用，直到读到新状态", async () => {
    const client = fakeClient();
    let rejectRefresh!: (reason: unknown) => void;
    vi.mocked(client.snapshot)
      .mockResolvedValueOnce(withCredentials([credential({ credentialId: "c1" })]))
      .mockImplementationOnce(
        () =>
          new Promise((_resolve, reject) => {
            rejectRefresh = reject;
          }),
      )
      .mockResolvedValueOnce(withCredentials([credential({ credentialId: "c1" })]));
    render(<AgentPage embedded client={client} />);
    const disconnect = await screen.findByRole("button", { name: "断开 Codex" });
    expect(disconnect).toBeEnabled();
    fireEvent.click(screen.getByText("技术详情"));
    fireEvent.click(screen.getByRole("button", { name: "刷新" }));
    expect(screen.getByRole("button", { name: "断开 Codex" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "立即停用" })).toBeDisabled();
    rejectRefresh({ code: "transport_error", detail: "refresh failed" });
    expect(await screen.findByText("refresh failed")).toBeVisible();
    fireEvent.click(screen.getByRole("button", { name: "断开 Codex" }));
    fireEvent.click(screen.getByRole("button", { name: "立即停用" }));
    expect(client.revoke).not.toHaveBeenCalled();
    expect(client.setLocked).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "重试读取" }));
    await waitFor(() => expect(screen.getByRole("button", { name: "断开 Codex" })).toBeEnabled());
  });

  it("断开会撤销这个助手名下所有还有效的凭证；技术详情里可以逐枚撤销", async () => {
    const client = fakeClient();
    vi.mocked(client.snapshot).mockResolvedValue(
      withCredentials([
        credential({ credentialId: "old", issuedAtMs: 1 }),
        credential({ credentialId: "new", issuedAtMs: 2 }),
        credential({ credentialId: "other", label: "Cursor", issuedAtMs: 3 }),
      ]),
    );
    render(<AgentPage embedded client={client} />);
    fireEvent.click(await screen.findByRole("button", { name: "断开 Codex" }));
    await waitFor(() => expect(client.revoke).toHaveBeenCalledTimes(2));
    expect(
      vi
        .mocked(client.revoke)
        .mock.calls.map((call) => call[0])
        .sort(),
    ).toEqual(["new", "old"]);
    fireEvent.click(screen.getByText("技术详情"));
    fireEvent.click(await screen.findByRole("button", { name: "撤销凭证 other" }));
    await waitFor(() => expect(client.revoke).toHaveBeenCalledWith("other"));
  });

  it("两次刷新重叠时，先回来的旧结果不能提前解锁写操作", async () => {
    const client = fakeClient();
    let resolveFirst!: (value: AgentDiagnosticsV2) => void;
    let rejectSecond!: (reason: unknown) => void;
    vi.mocked(client.snapshot)
      .mockResolvedValueOnce(withCredentials([credential({ credentialId: "c1" })]))
      .mockImplementationOnce(() => new Promise((resolve) => (resolveFirst = resolve)))
      .mockImplementationOnce(() => new Promise((_resolve, reject) => (rejectSecond = reject)));
    render(<AgentPage embedded client={client} />);
    expect(await screen.findByRole("button", { name: "断开 Codex" })).toBeEnabled();
    fireEvent.focus(window);
    fireEvent.focus(window);
    resolveFirst(withCredentials([credential({ credentialId: "c1" })]));
    await Promise.resolve();
    expect(screen.getByRole("button", { name: "断开 Codex" })).toBeDisabled();
    rejectSecond({ code: "transport_error", detail: "second failed" });
    expect(await screen.findByText("second failed")).toBeVisible();
    expect(screen.getByRole("button", { name: "断开 Codex" })).toBeDisabled();
  });
});
