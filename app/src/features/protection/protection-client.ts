import { invoke } from "@tauri-apps/api/core";

export type BackupKind = "automatic" | "manual" | "safety";

export interface BackupSummary {
  backupId: string;
  catalogSequence: number;
  kind: BackupKind;
  validationStatus: string;
  storageState: string;
  createdAt: string;
  localDate: string;
  localIsoWeek: string;
  appVersion: string;
  userVersion: number | null;
  sourceStoreGeneration: string | null;
  sourceCommitSeq: number | null;
  databaseBytes: number | null;
  artifactDigest: string | null;
  diagnosticCode: string | null;
  protected: boolean;
}

export interface BackupPolicy {
  enabled: boolean;
  recentCount: number;
  weeklyCount: number;
  version: number;
}

export interface BackupList {
  catalogVersion: number;
  items: BackupSummary[];
  nextCursor: string | null;
}

export interface ProtectionOverview {
  protectionSchemaVersion: number;
  managedRootLabel: string;
  policy: BackupPolicy;
  latestSuccessAt: string | null;
  backups: BackupList;
}

export interface AutomaticBackupSchedulerStatus {
  state: "ready" | "checking" | "degraded";
  lastTrigger: "startup" | "foreground" | "periodic" | null;
  lastErrorCode: string | null;
  attempts: number;
  completions: number;
  diagnosticPersisted: boolean;
}

export interface BackupDetail {
  summary: BackupSummary;
  businessDigest: string | null;
  counts: Record<string, number> | null;
  exclusions: string[];
}

export interface BackupWriteResult {
  operationId: string;
  outcome: string;
  backup: BackupSummary;
  replayed: boolean;
  retentionCleanupPending: string[];
}

export interface BackupPolicyResult {
  operationId: string;
  outcome: string;
  enabled: boolean;
  policyVersion: number;
  replayed: boolean;
}

export interface CountDelta {
  before: number;
  after: number;
  delta: number;
}

export interface RestorePreview {
  previewToken: string;
  backup: BackupSummary;
  currentStoreGeneration: string;
  currentBusinessDigest: string;
  currentCounts: Record<string, number>;
  candidateStoreGeneration: string;
  candidateCommitSeq: number;
  candidateBusinessDigest: string;
  candidateCounts: Record<string, number>;
  impact: Record<string, CountDelta>;
  safetyBackupRequired: boolean;
  compatibility: string;
  controlDomainPreserved: boolean;
}

export interface RestoreResult {
  operationId: string;
  outcome: string;
  backupId: string;
  safetyBackupId: string | null;
  oldStoreGeneration: string;
  newStoreGeneration: string | null;
  state: string;
  replayed: boolean;
}

export interface ProtectionOperation {
  operationId: string;
  capability: string;
  targetType: string;
  targetId: string;
  outcome: "prepared" | "committed" | "explicit_failed";
  result: Record<string, unknown> | null;
  errorCode: string | null;
  preparedAt: string;
  finishedAt: string | null;
}

export interface DeleteBackupResult {
  operationId: string;
  outcome: string;
  backupId: string;
  storageState: string;
  replayed: boolean;
}

export interface ProtectionClient {
  overview(): Promise<ProtectionOverview>;
  schedulerStatus(): Promise<AutomaticBackupSchedulerStatus>;
  get(backupId: string): Promise<BackupDetail>;
  getOperation(operationId: string): Promise<ProtectionOperation | null>;
  create(storeGeneration: string, operationId?: string): Promise<BackupWriteResult>;
  verify(backup: Pick<BackupSummary, "backupId" | "artifactDigest">, operationId?: string): Promise<BackupWriteResult>;
  updatePolicy(
    policy: Pick<BackupPolicy, "version">,
    enabled: boolean,
    operationId?: string,
  ): Promise<BackupPolicyResult>;
  preview(backup: BackupSummary, storeGeneration: string): Promise<RestorePreview>;
  restore(preview: RestorePreview, operationId?: string): Promise<RestoreResult>;
  delete(backup: Pick<BackupSummary, "backupId" | "artifactDigest">, operationId?: string): Promise<DeleteBackupResult>;
}

export const tauriProtectionClient: ProtectionClient = {
  overview: () => invoke<ProtectionOverview>("protection_overview_v1"),
  schedulerStatus: () => invoke<AutomaticBackupSchedulerStatus>("automatic_backup_scheduler_status"),
  get: (backupId) =>
    invoke<BackupDetail>("get_backup_v1", {
      request: { schemaVersion: 1, backupId },
    }),
  getOperation: (operationId) =>
    invoke<ProtectionOperation | null>("get_protection_operation_v1", {
      request: { schemaVersion: 1, operationId },
    }),
  create: (storeGeneration, operationId = crypto.randomUUID()) =>
    invoke<BackupWriteResult>("create_manual_backup_v1", {
      request: { schemaVersion: 1, operationId, storeGeneration },
    }),
  verify: (backup, operationId = crypto.randomUUID()) =>
    invoke<BackupWriteResult>("verify_backup_v1", {
      request: { schemaVersion: 1, operationId, backupId: backup.backupId, artifactDigest: backup.artifactDigest },
    }),
  updatePolicy: (policy, enabled, operationId = crypto.randomUUID()) =>
    invoke<BackupPolicyResult>("update_backup_policy_v1", {
      request: { schemaVersion: 1, operationId, enabled, policyVersion: policy.version },
    }),
  preview: (backup, storeGeneration) =>
    invoke<RestorePreview>("preview_restore_backup_v1", {
      request: { schemaVersion: 1, backupId: backup.backupId, artifactDigest: backup.artifactDigest, storeGeneration },
    }),
  restore: (preview, operationId = crypto.randomUUID()) =>
    invoke<RestoreResult>("restore_backup_v1", {
      request: {
        schemaVersion: 1,
        operationId,
        backupId: preview.backup.backupId,
        artifactDigest: preview.backup.artifactDigest,
        storeGeneration: preview.currentStoreGeneration,
        previewToken: preview.previewToken,
      },
    }),
  delete: (backup, operationId = crypto.randomUUID()) =>
    invoke<DeleteBackupResult>("delete_backup_v1", {
      request: { schemaVersion: 1, operationId, backupId: backup.backupId, artifactDigest: backup.artifactDigest },
    }),
};
