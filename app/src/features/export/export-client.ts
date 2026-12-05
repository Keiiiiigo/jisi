import { invoke } from "@tauri-apps/api/core";

export type PortableExportFormat = "json" | "csv" | "markdown";

export interface ExportFile {
  name: string;
  mediaType: string;
  bytes: number;
  sha256: string;
}

export interface DraftCounts {
  editing: number;
  pending: number;
  reconcileRequired: number;
  total: number;
}

export interface DraftSummary {
  taskDetail: DraftCounts;
  knowledge: DraftCounts;
  capture: DraftCounts;
}

export interface PortableExportResult {
  operationId: string;
  outcome: "committed" | "explicit_failed" | "result_unknown";
  exportId: string;
  format: PortableExportFormat;
  storeGeneration: string;
  snapshotBoundary: number;
  artifactDigest: string;
  files: ExportFile[];
  draftSummary: DraftSummary;
  replayed: boolean;
  warning: string;
}

export interface ExportFileChunk {
  exportId: string;
  fileKey: string;
  cursor: number;
  dataBase64: string;
  nextCursor: number | null;
  eof: boolean;
  fileSha256: string;
}

export interface ExportSaveCopyResult {
  operationId: string;
  exportId: string;
  mode: "create";
  outcome: "committed" | "cancelled" | "explicit_failed" | "result_unknown";
  artifactDigest: string | null;
  fileCount: number;
  targetMutationCount: number;
}

export interface ExportClient {
  create(storeGeneration: string, format: PortableExportFormat, operationId?: string): Promise<PortableExportResult>;
  read(exportId: string, fileKey: string, cursor?: number, limit?: number): Promise<ExportFileChunk>;
  saveCopy(exportId: string, operationId?: string): Promise<ExportSaveCopyResult>;
}

export const tauriExportClient: ExportClient = {
  create: (storeGeneration, format, operationId = crypto.randomUUID()) =>
    invoke<PortableExportResult>("create_portable_export_v1", {
      request: { schemaVersion: 1, format, storeGeneration, operationId },
    }),
  read: (exportId, fileKey, cursor = 0, limit = 64 * 1024) =>
    invoke<ExportFileChunk>("read_portable_export_file_v1", {
      request: { schemaVersion: 1, exportId, fileKey, cursor, limit },
    }),
  saveCopy: (exportId, operationId = crypto.randomUUID()) =>
    invoke<ExportSaveCopyResult>("save_portable_export_copy_v1", {
      request: { schemaVersion: 1, operationId, exportId, mode: "create" },
    }),
};
