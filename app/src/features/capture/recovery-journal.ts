export type RecoveryState =
  | "prepared"
  | "result_unknown"
  | "committed"
  | "sync_pending"
  | "explicit_failed"
  | "conflict";
export interface RecoveryJournalV1<T> {
  version: 1;
  journalRevision: number;
  operationId: string;
  storeGeneration: string;
  capability: string;
  binding: T;
  state: RecoveryState;
  updatedAt: string;
}
const PREFIX = "jisi.recovery.v1.";
const FORBIDDEN_KEYS = new Set(["text", "body", "notes", "draft", "payload", "idea"]);
function assertMetadataOnly(value: unknown, path = "binding"): void {
  if (!value || typeof value !== "object") return;
  for (const [key, child] of Object.entries(value)) {
    if (FORBIDDEN_KEYS.has(key.toLowerCase())) throw new Error(`recovery_journal_sensitive_field:${path}.${key}`);
    assertMetadataOnly(child, `${path}.${key}`);
  }
}
export function writeJournal<T>(
  capability: string,
  operationId: string,
  storeGeneration: string,
  binding: T,
  state: RecoveryState = "prepared",
): RecoveryJournalV1<T> {
  assertMetadataOnly(binding);
  const key = PREFIX + operationId;
  const old = readJournal<T>(operationId);
  const value = {
    version: 1 as const,
    journalRevision: (old?.journalRevision ?? 0) + 1,
    operationId,
    storeGeneration,
    capability,
    binding,
    state,
    updatedAt: new Date().toISOString(),
  };
  localStorage.setItem(key, JSON.stringify(value));
  return value;
}
export function readJournal<T>(operationId: string): RecoveryJournalV1<T> | null {
  try {
    const raw = localStorage.getItem(PREFIX + operationId);
    return raw ? (JSON.parse(raw) as RecoveryJournalV1<T>) : null;
  } catch {
    return null;
  }
}
export function removeJournal(operationId: string) {
  localStorage.removeItem(PREFIX + operationId);
}
export function listJournals<T>(capability: string): RecoveryJournalV1<T>[] {
  const values: RecoveryJournalV1<T>[] = [];
  for (let i = 0; i < localStorage.length; i++) {
    const key = localStorage.key(i);
    if (!key?.startsWith(PREFIX)) continue;
    const item = readJournal<T>(key.slice(PREFIX.length));
    if (item?.capability === capability) values.push(item);
  }
  return values.sort((a, b) => b.journalRevision - a.journalRevision);
}
