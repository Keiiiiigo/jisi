import { Component, type ErrorInfo, type ReactNode, useEffect, useRef, useState } from "react";
import { commandError } from "../home/workbench-client";
import {
  AGENTS_CHANGED_EVENT,
  tauriAgentClient,
  type AgentClient,
  type AgentDiagnosticsV2,
  type AgentScope,
  type ConnectionInfo,
  type CredentialSummary,
} from "./agent-client";
import { connectedAgents, credentialHealth, type CredentialHealth } from "./agent-attention";

/** 发给 AI 助手的那句话：只有名字、命令和参数，没有任何密码。 */
export function connectSentence(info: ConnectionInfo) {
  return `请把一个 MCP 服务器加到你的全局（用户级）配置里，让所有项目都能用：名字 ${info.serverName}，类型 stdio，命令 ${info.command}，参数 ${info.args.join(" ")}，不需要环境变量；已经有同名的就替换掉。加好后调用它的任意工具，我会在工作台里点允许。如果你在当前会话里加载不了新加的服务器，直接告诉我要新开一个会话，不要另写脚本或换个名字去连。`;
}

type ManualKind = "codex" | "claude-code" | "claude-desktop" | "cursor";
const manualKinds: Array<{ id: ManualKind; name: string }> = [
  { id: "codex", name: "Codex" },
  { id: "claude-code", name: "Claude Code" },
  { id: "claude-desktop", name: "Claude 桌面版" },
  { id: "cursor", name: "Cursor" },
];
const jsonConfig = (info: ConnectionInfo) =>
  JSON.stringify({ mcpServers: { [info.serverName]: { command: info.command, args: info.args } } }, null, 2);
/** 自己手动配置时：贴到哪里 + 要贴的内容。都不含凭证，第一次连上来时在工作台里点允许。 */
export function manualGuide(kind: ManualKind, info: ConnectionInfo): { where: string; text: string } {
  switch (kind) {
    case "codex":
      return {
        where:
          "加到 ~/.codex/config.toml 末尾（已经有 [mcp_servers.jisi] 的话，连同下面的 .env 那一段一起换成这几行）：",
        text: `[mcp_servers.${info.serverName}]\ncommand = ${JSON.stringify(info.command)}\nargs = ${JSON.stringify(info.args)}`,
      };
    case "claude-code":
      return {
        where: "在终端里运行：",
        text: ["claude", "mcp", "add", info.serverName, "--scope", "user", "--", info.command, ...info.args]
          .map(shellQuote)
          .join(" "),
      };
    case "claude-desktop":
      return {
        where:
          "打开 ~/Library/Application Support/Claude/claude_desktop_config.json。文件不存在就整段粘贴；已经有 mcpServers 的话，只把里面这一项放进去（有同名的就替换）：",
        text: jsonConfig(info),
      };
    case "cursor":
      return {
        where:
          "打开 ~/.cursor/mcp.json。文件不存在就整段粘贴；已经有 mcpServers 的话，只把里面这一项放进去（有同名的就替换）：",
        text: jsonConfig(info),
      };
  }
}
/** POSIX shell 参数转义：只含安全字符的原样输出，其余用单引号包起来（路径里有 $、空格也不会被展开）。 */
export function shellQuote(value: string) {
  return /^[A-Za-z0-9_./:=@%+-]+$/.test(value) ? value : `'${value.replace(/'/g, `'\\''`)}'`;
}
/** 同一个助手（按名字）所有还没撤销的凭证。 */
const sameAgent = (credentials: CredentialSummary[], label: string) =>
  credentials.filter((item) => item.revokedAtMs === null && item.label.trim() === label.trim());

/**
 * 同名助手可能有好几个还有效的凭证（例如 codex 和 codex-mcp-client 都显示为 Codex），
 * 显示它们权限的合集，免得列表写「只能读取」而另一个会话其实还能改。
 */
function activeScopes(credentials: CredentialSummary[], shown: CredentialSummary, nowMs: number) {
  const scopes = new Set<AgentScope>(shown.scopes);
  for (const item of sameAgent(credentials, shown.label))
    if (item.expiresAtMs > nowMs) item.scopes.forEach((scope) => scopes.add(scope));
  return [...scopes];
}
function scopeSummary(scopes: AgentScope[]) {
  const parts = [scopes.includes("business") ? "可以读取和修改" : "只能读取"];
  if (scopes.includes("destructive")) parts.push("也能删除");
  if (scopes.includes("admin")) parts.push("还能管理凭证");
  return parts.join("，");
}
function dateText(ms: number, nowMs: number) {
  const date = new Date(ms);
  const sameYear = date.getFullYear() === new Date(nowMs).getFullYear();
  return `${sameYear ? "" : `${date.getFullYear()} 年 `}${date.getMonth() + 1} 月 ${date.getDate()} 日`;
}
const healthText: Record<CredentialHealth, string> = { active: "已连接", expired: "已过期" };

class AgentPageBoundary extends Component<{ children: ReactNode }, { failed: boolean }> {
  state = { failed: false };
  static getDerivedStateFromError() {
    return { failed: true };
  }
  componentDidCatch(_error: Error, _info: ErrorInfo) {
    /* Render isolation is the evidence boundary; do not log DTO/token data. */
  }
  render() {
    if (!this.state.failed) return this.props.children;
    return (
      <section className="settings-card agent-fatal" role="alert">
        <div className="settings-row">
          <div>
            <h3>AI 助手设置暂时无法显示</h3>
            <p>其他页面没有受到影响，可以重试。</p>
          </div>
          <button type="button" className="settings-secondary" onClick={() => this.setState({ failed: false })}>
            重试
          </button>
        </div>
      </section>
    );
  }
}

export function AgentPage(props: { client?: AgentClient; embedded?: boolean; onChanged?: () => void }) {
  const content = (
    <AgentPageBoundary>
      <AgentPageContent {...props} />
    </AgentPageBoundary>
  );
  if (props.embedded) return content;
  return (
    <main className="page-shell settings-page agent-page">
      <header className="hero">
        <div className="title-block">
          <h1>AI 助手</h1>
        </div>
      </header>
      {content}
    </main>
  );
}

function AgentPageContent({ client = tauriAgentClient, onChanged }: { client?: AgentClient; onChanged?: () => void }) {
  const [diagnostics, setDiagnostics] = useState<AgentDiagnosticsV2 | null>(null);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const busyRef = useRef(false);
  const [authorityCurrent, setAuthorityCurrent] = useState(false);
  const authorityCurrentRef = useRef(false);
  const [techOpen, setTechOpen] = useState(false);
  const snapshot = diagnostics?.control ?? null;

  /** 只有最新一次读取能更新快照、错误和写入开关；旧回包先回来也不能提前解锁写操作。 */
  const refreshSeq = useRef(0);
  const onChangedRef = useRef(onChanged);
  onChangedRef.current = onChanged;
  const refresh = async () => {
    const seq = ++refreshSeq.current;
    authorityCurrentRef.current = false;
    setAuthorityCurrent(false);
    try {
      const next = await client.snapshot();
      if (seq !== refreshSeq.current) return;
      setDiagnostics(next);
      authorityCurrentRef.current = true;
      setAuthorityCurrent(true);
      setError("");
      // 每次读到新状态都让侧栏红点跟着重算。
      onChangedRef.current?.();
    } catch (cause) {
      if (seq === refreshSeq.current) throw cause;
    }
  };
  const showError = (cause: unknown) => setError(commandError(cause).detail);
  useEffect(() => {
    void refresh().catch(showError);
    const onFocus = () => {
      if (!busyRef.current) void refresh().catch(showError);
    };
    window.addEventListener("focus", onFocus);
    // 在弹出的提示里点了允许 / 拒绝之后，列表跟着变。
    window.addEventListener(AGENTS_CHANGED_EVENT, onFocus);
    return () => {
      window.removeEventListener("focus", onFocus);
      window.removeEventListener(AGENTS_CHANGED_EVENT, onFocus);
    };
  }, []);
  const run = async (work: () => Promise<void>) => {
    setBusy(true);
    busyRef.current = true;
    setError("");
    try {
      await work();
    } catch (cause) {
      showError(cause);
    } finally {
      busyRef.current = false;
      setBusy(false);
    }
  };
  const requireAuthority = () => {
    if (!authorityCurrentRef.current) throw { code: "diagnostics_stale", detail: "状态还没刷新完，请稍后再试" };
  };
  const writable = !busy && authorityCurrent && Boolean(snapshot);

  /** 「断开」撤销这个助手名下所有还有效的凭证，不留一枚旧的还能读写。 */
  const revokeAgent = (credential: CredentialSummary) =>
    run(async () => {
      requireAuthority();
      if (!snapshot) return;
      for (const item of sameAgent(snapshot.credentials, credential.label)) await client.revoke(item.credentialId);
      await refresh();
    });
  const revokeOne = (credential: CredentialSummary) =>
    run(async () => {
      requireAuthority();
      await client.revoke(credential.credentialId);
      await refresh();
    });
  const toggleLock = () =>
    run(async () => {
      requireAuthority();
      if (!snapshot) return;
      await client.setLocked(!snapshot.locked);
      await refresh();
    });

  const now = snapshot?.serverNowMs ?? 0;
  const agents = snapshot ? connectedAgents(snapshot) : [];

  return (
    <section className="settings-card agent-settings" aria-label="AI 助手连接">
      {error ? (
        <div className="settings-row" role="alert">
          <div>
            <h3>读不到 AI 助手的连接状态</h3>
            <p>{error}</p>
          </div>
          <button type="button" className="settings-secondary" onClick={() => run(refresh)} disabled={busy}>
            重试读取
          </button>
        </div>
      ) : null}
      {!snapshot && !error ? <p className="settings-fold-empty">正在读取…</p> : null}
      {agents.map((credential) => {
        const health = credentialHealth(credential, now);
        return (
          <div className="settings-row" key={credential.credentialId}>
            <div>
              <h3>
                {credential.label}
                {" · "}
                <span className={`settings-health${health === "active" ? "" : " warning"}`}>{healthText[health]}</span>
              </h3>
              <p>
                {scopeSummary(activeScopes(snapshot!.credentials, credential, now))}。
                {health === "expired"
                  ? `连接 ${dateText(credential.expiresAtMs, now)}已到期；它下次连工作台时会弹出提示，点允许就接上。`
                  : `有效期到 ${dateText(credential.expiresAtMs, now)}，到期后它再连时会请你允许。`}
              </p>
            </div>
            <div className="settings-actions">
              <button
                type="button"
                className="settings-secondary"
                disabled={!writable}
                aria-label={`${health === "expired" ? "移除" : "断开"} ${credential.label}`}
                onClick={() => revokeAgent(credential)}
              >
                {health === "expired" ? "移除" : "断开"}
              </button>
            </div>
          </div>
        );
      })}
      <ConnectCard client={client} />
      {snapshot?.unknownOperations.length ? (
        <p className="save-notice warning" role="status">
          有 {snapshot.unknownOperations.length} 个 AI 助手的操作还没确认结果，详情见下面的技术详情。
        </p>
      ) : null}
      <details className="settings-fold" open={techOpen}>
        <summary
          onClick={(event) => {
            event.preventDefault();
            setTechOpen((value) => !value);
          }}
        >
          技术详情
        </summary>
        {techOpen && snapshot && diagnostics ? (
          <div className="agent-tech-details">
            <div className="settings-row">
              <div>
                <h3>紧急停用</h3>
                <p>
                  {snapshot.locked
                    ? "已停用：所有 AI 助手现在都不能改你的数据。"
                    : "出问题时可以一键让所有 AI 助手暂时不能改你的数据。"}
                </p>
              </div>
              <button
                type="button"
                className={snapshot.locked ? "settings-primary" : "settings-secondary danger-action"}
                disabled={!writable}
                onClick={toggleLock}
              >
                {snapshot.locked ? "恢复" : "立即停用"}
              </button>
            </div>
            <p>
              <span>可用工具</span>
              <code>
                {diagnostics.catalog.available}/{diagnostics.catalog.total}（读 {diagnostics.catalog.read} · 写{" "}
                {diagnostics.catalog.write}）
              </code>
            </p>
            <p>
              <span>协议版本</span>
              <code>{diagnostics.serverProtocolVersion}</code>
            </p>
            <p>
              <span>数据版本</span>
              <code>v{diagnostics.businessSchemaVersion}</code>
            </p>
            <p>
              <span>目录 revision</span>
              <code>{diagnostics.catalog.revision}</code>
            </p>
            <h4>全部凭证</h4>
            {snapshot.credentials.map((item) => (
              <p key={item.credentialId}>
                <span>{item.label}</span>
                <code>
                  {item.credentialId} ·{" "}
                  {item.revokedAtMs !== null ? "已撤销" : item.expiresAtMs <= now ? "已过期" : "有效"}
                </code>
                {item.revokedAtMs === null && item.expiresAtMs > now ? (
                  <button
                    type="button"
                    className="settings-secondary danger-action"
                    disabled={!writable}
                    aria-label={`撤销凭证 ${item.credentialId}`}
                    onClick={() => revokeOne(item)}
                  >
                    撤销
                  </button>
                ) : null}
              </p>
            ))}
            <h4>最近调用</h4>
            {snapshot.recentAudit.length ? (
              snapshot.recentAudit.slice(0, 12).map((item) => (
                <p key={item.auditId}>
                  <span>{item.capabilityId}</span>
                  <code>
                    {item.outcome}
                    {item.errorCode ? ` · ${item.errorCode}` : ""}
                  </code>
                </p>
              ))
            ) : (
              <p>还没有调用记录。</p>
            )}
            {snapshot.unknownOperations.length ? <h4>待确认的操作</h4> : null}
            {snapshot.unknownOperations.map((item) => (
              <p key={item.operationId}>
                <span>{item.capabilityId}</span>
                <code>
                  {item.operationId} · {item.status}
                </code>
              </p>
            ))}
            <button type="button" className="settings-secondary" onClick={() => run(refresh)} disabled={busy}>
              刷新
            </button>
          </div>
        ) : null}
      </details>
    </section>
  );
}

/** 「连接 AI 助手」：一句话发给 AI 助手，它自己配好；第一次连上来时工作台弹出提示请你允许。 */
function ConnectCard({ client }: { client: AgentClient }) {
  const [info, setInfo] = useState<ConnectionInfo | null>(null);
  const [failed, setFailed] = useState(false);
  const [copied, setCopied] = useState<"sentence" | "manual" | null>(null);
  const [manualOpen, setManualOpen] = useState(false);
  const [kind, setKind] = useState<ManualKind>("codex");
  useEffect(() => {
    let active = true;
    client
      .connectionInfo()
      .then((value) => {
        if (active) setInfo(value);
      })
      .catch(() => {
        if (active) setFailed(true);
      });
    return () => {
      active = false;
    };
  }, [client]);
  const copy = async (text: string, which: "sentence" | "manual") => {
    try {
      await navigator.clipboard.writeText(text);
      setCopied(which);
    } catch {
      setCopied(null);
    }
  };
  const guide = info ? manualGuide(kind, info) : null;
  return (
    <div className="agent-connect-card" role="group" aria-label="连接 AI 助手">
      <div className="settings-row">
        <div>
          <h3>连接 AI 助手</h3>
          <p>
            把下面这句话发给 Codex、Claude Code、Cursor 等支持 MCP 的 AI
            助手，它会自己配好。它第一次连上来时，工作台会弹出提示，点「允许」就行，不用复制任何密码。
          </p>
        </div>
      </div>
      {failed ? <p className="save-notice warning">读不到本应用的位置，暂时生成不了这句话。</p> : null}
      {info ? (
        <>
          <p className="agent-connect-sentence" aria-label="发给 AI 助手的话">
            {connectSentence(info)}
          </p>
          <div className="settings-actions">
            <button
              type="button"
              className="settings-primary"
              onClick={() => void copy(connectSentence(info), "sentence")}
            >
              {copied === "sentence" ? "已复制" : "复制这句话"}
            </button>
          </div>
          <details className="settings-fold" open={manualOpen}>
            <summary
              onClick={(event) => {
                event.preventDefault();
                setManualOpen((value) => !value);
              }}
            >
              自己手动配置
            </summary>
            {manualOpen && guide ? (
              <div className="agent-connect">
                <fieldset className="agent-kind">
                  <legend>哪个助手？</legend>
                  {manualKinds.map((item) => (
                    <label key={item.id}>
                      <input
                        type="radio"
                        name="agent-manual-kind"
                        checked={kind === item.id}
                        onChange={() => {
                          setKind(item.id);
                          setCopied(null);
                        }}
                      />
                      {item.name}
                    </label>
                  ))}
                </fieldset>
                <p className="agent-connect-note">
                  {guide.where}
                  <br />
                  改完后完全退出这个助手再打开。Claude 桌面版不能自己改配置，只能用这种方式。
                </p>
                <pre className="agent-config" aria-label="连接配置">
                  {guide.text}
                </pre>
                <div className="settings-actions">
                  <button type="button" className="settings-secondary" onClick={() => void copy(guide.text, "manual")}>
                    {copied === "manual" ? "已复制" : "复制"}
                  </button>
                </div>
              </div>
            ) : null}
          </details>
        </>
      ) : null}
    </div>
  );
}
