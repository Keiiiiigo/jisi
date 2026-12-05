/** Installs a minimal fake Tauri IPC so real pages render in a plain browser. Fixture use only. */
const params = new URLSearchParams(location.search);
const day = 86_400_000;
const now = Date.now();
const agent = params.get("agent") ?? "expired";
const expiresAtMs = agent === "expired" ? now - 62 * day : now + 300 * day;
/** pairing=claude | renew | none：有没有 AI 助手在等允许。 */
const pairing = params.get("pairing") ?? "claude";
let pairingRequests =
  pairing === "none"
    ? []
    : [
        {
          requestId: "00000000-0000-4000-8000-000000000001",
          clientId: pairing === "renew" ? "codex-mcp-client" : "claude-code",
          clientName: pairing === "renew" ? "codex-mcp-client" : "claude-code",
          displayName: pairing === "renew" ? "Codex" : "Claude Code",
          clientVersion: "2.1.0",
          kind: pairing === "renew" ? "renew" : "first",
          requestedAtMs: now - 20_000,
          pid: 4242,
          launcher: pairing === "renew" ? "/opt/homebrew/bin/codex" : "/Users/preview/.local/bin/claude",
        },
      ];
const credentials = [
  {
    credentialId: "c-codex",
    label: "Codex",
    actorId: "agent:codex",
    scopes: ["read", "business"],
    issuedAtMs: expiresAtMs - 30 * day,
    expiresAtMs,
    lastUsedAtMs: now - 90 * day,
    revokedAtMs: null,
  },
  {
    credentialId: "c-claude",
    label: "Claude Code",
    actorId: "agent:claude",
    scopes: ["read"],
    issuedAtMs: now - 10 * day,
    expiresAtMs: now + 180 * day,
    lastUsedAtMs: now - day,
    revokedAtMs: null,
  },
];
const backups = Array.from({ length: 14 }, (_, index) => ({
  backupId: `b-${index}`,
  catalogSequence: index,
  kind: index === 0 ? "manual" : "automatic",
  validationStatus: "verified",
  storageState: index < 11 ? "available" : "deleted",
  createdAt: new Date(now - (index + 1) * day + 3_600_000).toISOString(),
  localDate: "",
  localIsoWeek: "",
  appVersion: "0.1.0",
  userVersion: 8,
  sourceStoreGeneration: "g",
  sourceCommitSeq: index,
  databaseBytes: 2_400_000,
  artifactDigest: `digest-${index}`,
  diagnosticCode: null,
  protected: false,
}));
/** tasks=demo：首页放几条示例任务，看配色小样用（只在这个预览里）。 */
const demoTypes = ["产品开发", "内容创作", "工具研究", "日常事务"].map((name, index) => ({
  id: `20000000-0000-4000-8000-00000000000${index + 1}`,
  name,
  sortOrder: index,
  version: 1,
}));
const demoRows: Array<[string, string, string, string, number]> = [
  ["完成首页信息架构调整", "in_progress", "urgent", "long_term", 0],
  ["确定本周 AI 选题", "todo", "urgent", "unscheduled", 1],
  ["复核任务分组边界", "todo", "high", "short_term", 2],
  ["完成模型更新口播初稿", "todo", "high", "short_term", 1],
  ["预约年度体检", "todo", "high", "short_term", 3],
  ["补齐桌面端启动说明", "todo", "high", "unscheduled", 1],
  ["整理 Agent 工具对比笔记", "in_progress", "normal", "unscheduled", 2],
  ["读完一本 AI 入门书", "todo", "normal", "long_term", 1],
  ["整理视频素材库", "todo", "low", "unscheduled", 1],
];
const demoHome = () => ({
  readBoundary: 1,
  groups:
    params.get("tasks") === "demo"
      ? [
          {
            key: "system-no-project",
            label: "无项目",
            archived: false,
            tasks: demoRows.map(([title, status, priority, kind, type], index) => ({
              id: `30000000-0000-4000-8000-${String(index + 1).padStart(12, "0")}`,
              title,
              status,
              priority,
              timePlan: { kind, date: null },
              nextAction: "",
              projectId: null,
              areaId: null,
              taskTypeId: demoTypes[type].id,
              version: 1,
              repairFields: [],
              createdAt: new Date(now - index * day).toISOString(),
            })),
          },
        ]
      : [],
});
const handlers: Record<string, (args: Record<string, unknown>) => unknown> = {
  agent_control_snapshot: () => ({
    serverProtocolVersion: "workbench.v2",
    businessSchemaVersion: 8,
    catalog: { revision: "r1", digest: "d1", publishedAtMs: now, total: 99, available: 99, read: 36, write: 63 },
    control: {
      locked: false,
      policyVersion: 1,
      serverNowMs: now,
      credentials,
      recentAudit: [
        {
          auditId: "a1",
          createdAtMs: now - 60_000,
          credentialId: null,
          capabilityId: "workbench.v1.control.connect",
          outcome: "denied",
          errorCode: "authentication_failed",
        },
      ],
      unknownOperations: [],
      clientCheck: null,
    },
  }),
  list_agent_pairing_requests: () => pairingRequests,
  approve_agent_pairing: () => {
    pairingRequests = [];
    return null;
  },
  reject_agent_pairing: () => {
    pairingRequests = [];
    return null;
  },
  agent_connection_info: () => ({
    serverName: "jisi",
    command: "/Users/preview/Applications/集思.app/Contents/MacOS/jisi",
    args: ["--mcp-stdio"],
  }),
  get_capture_shortcut_state: () => ({
    enabled: params.get("shortcut") === "on",
    accelerator: params.get("shortcut") === "on" ? "Control+Option+KeyN" : null,
    version: 1,
    runtimeState: "disabled",
    runtimeError: null,
  }),
  protection_overview_v1: () => ({
    protectionSchemaVersion: 1,
    managedRootLabel: "backups",
    policy: { enabled: true, recentCount: 7, weeklyCount: 4, version: 1 },
    latestSuccessAt: new Date(now - 3_600_000).toISOString(),
    backups: { catalogVersion: 1, items: backups, nextCursor: null },
  }),
  automatic_backup_scheduler_status: () => ({
    state: "ready",
    lastTrigger: "startup",
    lastErrorCode: null,
    attempts: 1,
  }),
  bootstrap_workbench_v2: () => ({
    storeGeneration: "40000000-0000-4000-8000-000000000001",
    references: { projects: [], areas: [], taskTypes: demoTypes, readBoundary: 1 },
    home: demoHome(),
  }),
  query_home_tasks_v2: () => demoHome(),
  get_capture_draft: () => null,
  get_capture_pending_v1: () => null,
  gui_business_bootstrap_status: () => ({ error: null, revision: 0 }),
  register_gui_exit_draft_flush_listener: () => 1,
};
let callbackId = 0;
(window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {
  metadata: { currentWindow: { label: "main" }, currentWebview: { windowLabel: "main", label: "main" } },
  transformCallback: () => ++callbackId,
  invoke: async (command: string, args: Record<string, unknown> = {}) => {
    if (command.startsWith("plugin:")) return 0;
    const handler = handlers[command];
    if (handler) return handler((args.args as Record<string, unknown>) ?? args);
    throw { code: "storage_unavailable", detail: `preview has no ${command}` };
  },
};
(globalThis as unknown as Record<string, unknown>).isTauri = true;
