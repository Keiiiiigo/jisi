import { invoke } from "@tauri-apps/api/core";
import type { UploadedIdeaImage } from "../capture/capture-client";
import type { PersistedTask, ReferenceItem } from "../home/workbench-client";
import {
  getTrashOperation,
  moveRootToTrash,
  restoreRootFromTrash,
  type BusinessReceipt,
  type TrashCommandResult,
  type TrashMoveBinding,
} from "../trash/trash-operation";

export interface KnowledgeLink {
  id: string;
  label: string | null;
  url: string;
}
export interface KnowledgeRelation {
  id: string;
  targetType: "task" | "project";
  targetId: string;
}
export interface KnowledgePayload {
  title: string;
  body: string;
  links: KnowledgeLink[];
  tags: string[];
  relations: KnowledgeRelation[];
}
export interface KnowledgeDraft {
  draftId: string;
  cardId: string;
  baseVersion: number;
  payload: KnowledgePayload;
  pendingOperationId: string | null;
  pendingPayload: KnowledgePayload | null;
  state: "editing" | "pending" | "reconcile_required";
  version: number;
  updatedAt: string;
}
export interface KnowledgeCardSummary {
  id: string;
  title: string;
  bodyPreview: string;
  tags: string[];
  archived: boolean;
  version: number;
  hasDraft: boolean;
  updatedAt: string;
}
export interface KnowledgeDraftSummary {
  cardId: string;
  draftId: string;
  title: string;
  updatedAt: string;
}
export interface KnowledgeList {
  cards: KnowledgeCardSummary[];
  unsavedDrafts: KnowledgeDraftSummary[];
  searchMode: "authoritative_source_fallback";
  readBoundary: number;
}
export interface KnowledgeCard {
  cardId: string;
  version: number;
  title: string;
  body: string;
  links: KnowledgeLink[];
  tags: string[];
  relations: KnowledgeRelation[];
  archived: boolean;
  draft: KnowledgeDraft | null;
  readBoundary: number;
}
export interface KnowledgeOperationResult {
  operationId: string;
  status: "prepared" | "committed" | "explicit_failed" | "result_unknown" | "not_found";
  knowledgeVersion: number | null;
  commitSeq: number | null;
  errorCode: string | null;
  reconcileAfter: string | null;
}
export interface KnowledgeContext {
  storeGeneration: string;
  projects: ReferenceItem[];
  tasks: PersistedTask[];
}

export interface KnowledgeClient {
  bootstrapContext(): Promise<KnowledgeContext>;
  list(query: string, archived: boolean): Promise<KnowledgeList>;
  get(cardId: string): Promise<KnowledgeCard>;
  saveDraft(
    storeGeneration: string,
    draftId: string,
    cardId: string,
    expectedDraftVersion: number | null,
    baseVersion: number,
    payload: KnowledgePayload,
  ): Promise<void>;
  discardDraft(storeGeneration: string, draftId: string, expectedDraftVersion: number): Promise<void>;
  rebaseDraft(
    storeGeneration: string,
    draftId: string,
    expectedDraftVersion: number,
    newBaseVersion: number,
  ): Promise<void>;
  save(
    storeGeneration: string,
    draftId: string,
    expectedDraftVersion: number,
    cardId: string,
    baseVersion: number,
    operationId: string,
    payload: KnowledgePayload,
  ): Promise<KnowledgeOperationResult>;
  reconcile(
    operationId: string,
    draftId: string,
    cardId: string,
    baseVersion: number,
    payload: KnowledgePayload,
  ): Promise<KnowledgeOperationResult>;
  archive(storeGeneration: string, cardId: string, version: number): Promise<void>;
  restore(storeGeneration: string, cardId: string, version: number): Promise<void>;
  moveToTrash(storeGeneration: string, binding: TrashMoveBinding, operationId: string): Promise<TrashCommandResult>;
  restoreFromTrash?(storeGeneration: string, binding: TrashMoveBinding): Promise<TrashCommandResult>;
  getTrashOperation(operationId: string): Promise<BusinessReceipt | null>;
  uploadImage(
    mimeType: UploadedIdeaImage["mimeType"],
    dataBase64: string,
    width: number,
    height: number,
  ): Promise<UploadedIdeaImage>;
  readImage(objectKey: string): Promise<KnowledgeImageData>;
}
export interface KnowledgeImageData {
  objectKey: string;
  mimeType: string;
  byteLength: number;
  dataBase64: string;
}

/** Knowledge card images are links whose url is `asset:<objectKey>#<byteLength>`. */
export const IMAGE_ASSET_PREFIX = "asset:";
export function imageAssetUrl(image: Pick<UploadedIdeaImage, "objectKey" | "byteLength">): string {
  return `${IMAGE_ASSET_PREFIX}${image.objectKey}#${image.byteLength}`;
}
export function isImageLink(link: Pick<KnowledgeLink, "url">): boolean {
  return link.url.startsWith(IMAGE_ASSET_PREFIX);
}
export function imageObjectKey(link: Pick<KnowledgeLink, "url">): string {
  return link.url.slice(IMAGE_ASSET_PREFIX.length).split("#")[0];
}

function operationContext(storeGeneration: string, operationId: string = crypto.randomUUID()) {
  return { operationId, storeGeneration };
}
async function call<T>(command: string, args: object): Promise<T> {
  return invoke<T>(command, { args });
}

export const tauriKnowledgeClient: KnowledgeClient = {
  bootstrapContext: async () => {
    const value = await call<{
      storeGeneration: string;
      references: { projects: ReferenceItem[] };
      home: { groups: Array<{ tasks: PersistedTask[] }> };
    }>("bootstrap_workbench_v2", { groupBy: "project", sortBy: "priority" });
    return {
      storeGeneration: value.storeGeneration,
      projects: value.references.projects,
      tasks: value.home.groups.flatMap((group) => group.tasks),
    };
  },
  list: (query, archived) => call("list_knowledge_cards", { query: query || null, archived }),
  get: (cardId) => call("get_knowledge_card", { cardId }),
  saveDraft: async (storeGeneration, draftId, cardId, expectedDraftVersion, baseVersion, payload) => {
    await call("save_knowledge_draft", {
      context: operationContext(storeGeneration),
      draftId,
      cardId,
      expectedDraftVersion,
      baseVersion,
      payload,
    });
  },
  discardDraft: async (storeGeneration, draftId, expectedDraftVersion) => {
    await call("discard_knowledge_draft", {
      context: operationContext(storeGeneration),
      draftId,
      expectedDraftVersion,
    });
  },
  rebaseDraft: async (storeGeneration, draftId, expectedDraftVersion, newBaseVersion) => {
    await call("rebase_knowledge_draft", {
      context: operationContext(storeGeneration),
      draftId,
      expectedDraftVersion,
      newBaseVersion,
    });
  },
  save: (storeGeneration, draftId, expectedDraftVersion, cardId, baseVersion, operationId, payload) =>
    call("save_knowledge_card", {
      context: operationContext(storeGeneration, operationId),
      draftId,
      expectedDraftVersion,
      cardId,
      baseVersion,
      payload,
    }),
  reconcile: (operationId, draftId, cardId, baseVersion, payload) =>
    call("reconcile_knowledge_card", { operationId, draftId, cardId, baseVersion, payload }),
  archive: async (storeGeneration, cardId, version) => {
    await call("archive_knowledge_card", { context: operationContext(storeGeneration), cardId, version });
  },
  restore: async (storeGeneration, cardId, version) => {
    await call("restore_knowledge_card", { context: operationContext(storeGeneration), cardId, version });
  },
  moveToTrash: (storeGeneration, binding, operationId) => moveRootToTrash(storeGeneration, operationId, binding),
  restoreFromTrash: (storeGeneration, binding) => restoreRootFromTrash(storeGeneration, binding),
  uploadImage: (mimeType, dataBase64, width, height) =>
    invoke<UploadedIdeaImage>("upload_idea_image_v1", {
      request: { schemaVersion: 1, mimeType, dataBase64, width, height },
    }),
  readImage: (objectKey) => call("read_image_asset_v1", { objectKey }),
  getTrashOperation,
};
