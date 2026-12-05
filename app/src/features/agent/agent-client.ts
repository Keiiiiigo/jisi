import { invoke } from "@tauri-apps/api/core";

export type AgentScope = "read" | "business" | "destructive" | "admin";
export interface CredentialSummary {
  credentialId: string;
  label: string;
  actorId: string;
  scopes: AgentScope[];
  issuedAtMs: number;
  expiresAtMs: number;
  lastUsedAtMs: number | null;
  revokedAtMs: number | null;
}
export interface AuditSummary {
  auditId: string;
  createdAtMs: number;
  credentialId: string | null;
  capabilityId: string;
  outcome: string;
  errorCode: string | null;
}
export interface OperationSummary {
  operationId: string;
  capabilityId: string;
  status: string;
  storeGeneration: string;
}
export type ClientCheckStatus = "current" | "stale" | "incompatible" | "undetected";
export interface ClientCheckSummary {
  credentialId: string;
  checkedAtMs: number;
  status: ClientCheckStatus;
  errorCode: string | null;
}
export interface ControlSnapshot {
  locked: boolean;
  policyVersion: number;
  serverNowMs: number;
  credentials: CredentialSummary[];
  recentAudit: AuditSummary[];
  unknownOperations: OperationSummary[];
  clientCheck: ClientCheckSummary | null;
}
export interface CatalogDiagnostics {
  revision: string;
  digest: string;
  publishedAtMs: number;
  total: number;
  available: number;
  read: number;
  write: number;
}
export interface AgentDiagnosticsV2 {
  serverProtocolVersion: string;
  businessSchemaVersion: number;
  catalog: CatalogDiagnostics;
  control: ControlSnapshot;
}
/** AI 助手发起、等工作台点「允许」的连接请求（见 src-tauri/src/pairing.rs）。 */
export type PairingKind = "first" | "renew";
export interface PairingRequest {
  /** 每条请求自己的编号；允许 / 拒绝只作用于这一条。 */
  requestId: string;
  clientId: string;
  clientName: string;
  displayName: string;
  clientVersion: string;
  kind: PairingKind;
  requestedAtMs: number;
  pid: number;
  launcher: string | null;
}
export type PairingAccess = "read" | "readWrite";
/** 给 AI 助手的那句话里要写的命令：本应用自己的可执行文件。 */
export interface ConnectionInfo {
  serverName: string;
  command: string;
  args: string[];
}
export interface AgentClient {
  snapshot(): Promise<AgentDiagnosticsV2>;
  revoke(credentialId: string): Promise<void>;
  setLocked(locked: boolean): Promise<void>;
  pairingRequests(): Promise<PairingRequest[]>;
  approvePairing(requestId: string, access: PairingAccess): Promise<void>;
  rejectPairing(requestId: string): Promise<void>;
  connectionInfo(): Promise<ConnectionInfo>;
}

type RecordValue = Record<string, unknown>;
const allowedScopes: AgentScope[] = ["read", "business", "destructive", "admin"];
const record = (value: unknown): value is RecordValue =>
  typeof value === "object" && value !== null && !Array.isArray(value);
const integer = (value: unknown): value is number => Number.isSafeInteger(value);
const nullableString = (value: unknown): value is string | null => value === null || typeof value === "string";
const invalid = (detail: string): never => {
  throw { code: "invalid_response", detail };
};
function assertRecord(value: unknown): asserts value is RecordValue {
  if (!record(value)) invalid("Agent diagnostics 不是对象");
}
const credential = (value: unknown): value is CredentialSummary =>
  record(value) &&
  typeof value.credentialId === "string" &&
  typeof value.label === "string" &&
  typeof value.actorId === "string" &&
  Array.isArray(value.scopes) &&
  value.scopes.every((item) => allowedScopes.includes(item as AgentScope)) &&
  integer(value.issuedAtMs) &&
  integer(value.expiresAtMs) &&
  (value.lastUsedAtMs === null || integer(value.lastUsedAtMs)) &&
  (value.revokedAtMs === null || integer(value.revokedAtMs));
const audit = (value: unknown): value is AuditSummary =>
  record(value) &&
  typeof value.auditId === "string" &&
  integer(value.createdAtMs) &&
  nullableString(value.credentialId) &&
  typeof value.capabilityId === "string" &&
  typeof value.outcome === "string" &&
  nullableString(value.errorCode);
const operation = (value: unknown): value is OperationSummary =>
  record(value) &&
  typeof value.operationId === "string" &&
  typeof value.capabilityId === "string" &&
  typeof value.status === "string" &&
  typeof value.storeGeneration === "string";
const clientCheckStatuses: ClientCheckStatus[] = ["current", "stale", "incompatible", "undetected"];
const clientCheck = (value: unknown): value is ClientCheckSummary | null =>
  value === null ||
  (record(value) &&
    typeof value.credentialId === "string" &&
    integer(value.checkedAtMs) &&
    clientCheckStatuses.includes(value.status as ClientCheckStatus) &&
    nullableString(value.errorCode));

export function validateAgentDiagnosticsV2(value: unknown): AgentDiagnosticsV2 {
  assertRecord(value);
  if (value.serverProtocolVersion !== "workbench.v2" || !integer(value.businessSchemaVersion))
    invalid("Agent diagnostics 协议或业务 schema 版本不兼容");
  const catalog = value.catalog;
  if (
    !record(catalog) ||
    typeof catalog.revision !== "string" ||
    typeof catalog.digest !== "string" ||
    !integer(catalog.publishedAtMs) ||
    !integer(catalog.total) ||
    !integer(catalog.available) ||
    !integer(catalog.read) ||
    !integer(catalog.write) ||
    catalog.total < 0 ||
    catalog.available < 0 ||
    catalog.read < 0 ||
    catalog.write < 0 ||
    catalog.available > catalog.total ||
    catalog.read + catalog.write !== catalog.available
  )
    invalid("Agent diagnostics catalog 形状或计数不变量不兼容");
  const control = value.control;
  if (
    !record(control) ||
    typeof control.locked !== "boolean" ||
    !integer(control.policyVersion) ||
    !integer(control.serverNowMs) ||
    !Array.isArray(control.credentials) ||
    !control.credentials.every(credential) ||
    !Array.isArray(control.recentAudit) ||
    !control.recentAudit.every(audit) ||
    !Array.isArray(control.unknownOperations) ||
    !control.unknownOperations.every(operation) ||
    !clientCheck(control.clientCheck)
  )
    invalid("Agent diagnostics control 形状不兼容");
  return value as unknown as AgentDiagnosticsV2;
}
const pairingRequest = (value: unknown): value is PairingRequest =>
  record(value) &&
  typeof value.requestId === "string" &&
  typeof value.clientId === "string" &&
  typeof value.clientName === "string" &&
  typeof value.displayName === "string" &&
  typeof value.clientVersion === "string" &&
  (value.kind === "first" || value.kind === "renew") &&
  integer(value.requestedAtMs) &&
  integer(value.pid) &&
  nullableString(value.launcher);
export function validatePairingRequests(value: unknown): PairingRequest[] {
  if (!Array.isArray(value) || !value.every(pairingRequest)) invalid("AI 助手连接请求形状不兼容");
  return value as PairingRequest[];
}
function validateConnectionInfo(value: unknown): ConnectionInfo {
  if (
    !record(value) ||
    typeof value.serverName !== "string" ||
    typeof value.command !== "string" ||
    !Array.isArray(value.args) ||
    !value.args.every((item) => typeof item === "string")
  )
    invalid("AI 助手连接信息形状不兼容");
  return value as unknown as ConnectionInfo;
}
export const tauriAgentClient: AgentClient = {
  snapshot: async () => validateAgentDiagnosticsV2(await invoke<unknown>("agent_control_snapshot")),
  revoke: (credentialId) => invoke("revoke_agent_credential", { args: { credentialId } }),
  setLocked: (locked) => invoke("set_agent_control_lock", { args: { locked } }),
  pairingRequests: async () => validatePairingRequests(await invoke<unknown>("list_agent_pairing_requests")),
  approvePairing: (requestId, access) => invoke("approve_agent_pairing", { args: { requestId, access } }),
  rejectPairing: (requestId) => invoke("reject_agent_pairing", { args: { requestId } }),
  connectionInfo: async () => validateConnectionInfo(await invoke<unknown>("agent_connection_info")),
};

/** 批准、拒绝或断开之后通知设置页和侧栏重新读。 */
export const AGENTS_CHANGED_EVENT = "workbench:agents-changed";
export const notifyAgentsChanged = () => window.dispatchEvent(new Event(AGENTS_CHANGED_EVENT));
