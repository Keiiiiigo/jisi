import { invoke } from "@tauri-apps/api/core";
export type CaptureType = "task" | "idea";
export interface IdeaOpenHint {
  route: "tasks.detail" | "projects.management" | "knowledge.editor";
  targetId: string;
}
export interface IdeaNavigationRequest {
  requestId: string;
  storeGeneration: string;
  hint: IdeaOpenHint;
}
export interface CaptureDraft {
  captureId: string;
  captureType: CaptureType | null;
  text: string;
  saveState: string;
  pendingOperationId: string | null;
  version: number;
}
export interface CapturePending {
  storeGeneration: string;
  captureId: string;
  operationId: string;
  captureType: CaptureType;
  text: string;
  payloadHash: string;
  currentDraftVersion: number;
}
export interface UploadedIdeaImage {
  assetDigest: string;
  objectKey: string;
  mimeType: "image/png" | "image/jpeg" | "image/webp";
  byteLength: number;
  width: number;
  height: number;
}
export interface IdeaImage {
  attachmentId: string;
  assetDigest: string;
  mimeType: string;
  byteLength: number;
  width: number;
  height: number;
}
export interface Idea {
  id: string;
  title: string;
  notes: string;
  tags: string[];
  status: "inbox" | "processed" | "archived";
  preArchiveStatus: string | null;
  version: number;
  createdAt: string;
  updatedAt: string;
  trashedAt: string | null;
  image?: IdeaImage | null;
  conversion: {
    id: string;
    targetType: string;
    targetId: string;
    targetSnapshot?: {
      title: string | null;
      lifecycle: string | null;
      availability: "active" | "archived" | "retired" | "trashed" | "missing";
      openHint: IdeaOpenHint | null;
    };
  } | null;
}
export interface IdeaList {
  storeGeneration?: string;
  ideas: Idea[];
  readBoundary: number;
  collectionVersion: number;
}
export interface ShortcutPolicy {
  enabled: boolean;
  accelerator: string | null;
  version: number;
  runtimeState: string;
  runtimeError: string | null;
}
export interface BusinessReceipt {
  operationId: string;
  outcome: "prepared" | "committed" | "explicit_failed";
  commitSeq: number | null;
  errorCode: string | null;
  resultCanonical: string | null;
}
export interface CaptureLeaseRequest {
  storeGeneration: string;
  slot: "default";
  operationId: string;
  leaseId: string;
  ownerWindowLabel: "main" | "capture";
}
export interface CaptureLeaseResult {
  acquired: boolean;
  leaseId: string;
  leaseVersion: number;
  expiresInMs: number;
}
export interface IdeaCreateBinding {
  operationId: string;
  ideaId: string;
  attachmentId?: string | null;
}
const call = <T>(command: string, args: object = {}) => invoke<T>(command, { args });
const context = (storeGeneration: string, operationId: string = crypto.randomUUID()) => ({
  storeGeneration,
  operationId,
});
export const captureClient = {
  openWindow: () => invoke<void>("open_capture_window"),
  getDraft: () => call<CaptureDraft | null>("get_capture_draft"),
  getPending: (storeGeneration: string, captureId: string, operationId: string) =>
    call<CapturePending | null>("get_capture_pending_v1", { storeGeneration, captureId, operationId }),
  saveDraft: (
    storeGeneration: string,
    captureId: string,
    expectedVersion: number | null,
    captureType: CaptureType | null,
    text: string,
  ) => call("save_capture_draft", { context: context(storeGeneration), captureId, expectedVersion, captureType, text }),
  discard: (storeGeneration: string, draft: CaptureDraft) =>
    call("discard_capture_draft", {
      context: context(storeGeneration),
      captureId: draft.captureId,
      version: draft.version,
    }),
  commit: (
    storeGeneration: string,
    draft: CaptureDraft,
    binding?: {
      operationId: string;
      targetId: string;
      nextCaptureId: string;
      image?: UploadedIdeaImage | null;
      attachmentId?: string | null;
    },
  ) => {
    const frozen = binding ?? {
      operationId: crypto.randomUUID(),
      targetId: crypto.randomUUID(),
      nextCaptureId: crypto.randomUUID(),
    };
    return call<{ targetId: string; operationId?: string }>("commit_capture", {
      context: context(storeGeneration, frozen.operationId),
      captureId: draft.captureId,
      version: draft.version,
      captureType: draft.captureType,
      text: draft.text,
      targetId: frozen.targetId,
      nextCaptureId: frozen.nextCaptureId,
      image: frozen.image ?? null,
      attachmentId: frozen.attachmentId ?? null,
    });
  },
  listIdeas: (status: string | null, query: string, includeArchived = true) =>
    call<IdeaList>("list_ideas", { status, query: query || null, includeArchived }),
  listTrashedIdeas: (query: string) => call<IdeaList>("list_trashed_ideas", { query: query || null }),
  getIdea: (ideaId: string) => call<Idea>("get_idea", { ideaId }),
  createIdea: (
    storeGeneration: string,
    payload: { title: string; notes: string; tags: string[] },
    binding: IdeaCreateBinding = { operationId: crypto.randomUUID(), ideaId: crypto.randomUUID() },
  ) =>
    call("create_idea", {
      context: context(storeGeneration, binding.operationId),
      ideaId: binding.ideaId,
      version: null,
      payload,
    }),
  createIdeaWithImage: (
    storeGeneration: string,
    payload: { title: string; notes: string; tags: string[] },
    image: UploadedIdeaImage,
    binding: IdeaCreateBinding = {
      operationId: crypto.randomUUID(),
      ideaId: crypto.randomUUID(),
      attachmentId: crypto.randomUUID(),
    },
  ) =>
    call("create_idea_with_image_v1", {
      context: context(storeGeneration, binding.operationId),
      ideaId: binding.ideaId,
      attachmentId: binding.attachmentId ?? crypto.randomUUID(),
      payload,
      image,
    }),
  updateIdea: (
    storeGeneration: string,
    idea: Idea,
    payload: { title: string; notes: string; tags: string[] },
    operationId: string = crypto.randomUUID(),
  ) =>
    call("update_idea", {
      context: context(storeGeneration, operationId),
      ideaId: idea.id,
      version: idea.version,
      payload,
    }),
  setIdeaImage: (
    storeGeneration: string,
    idea: Idea,
    image: UploadedIdeaImage | null,
    binding: { operationId: string; attachmentId: string | null } = {
      operationId: crypto.randomUUID(),
      attachmentId: image ? crypto.randomUUID() : null,
    },
  ) =>
    call("set_idea_image_v1", {
      context: context(storeGeneration, binding.operationId),
      ideaId: idea.id,
      version: idea.version,
      attachmentId: binding.attachmentId,
      image,
    }),
  uploadIdeaImage: (mimeType: UploadedIdeaImage["mimeType"], dataBase64: string, width: number, height: number) =>
    invoke<UploadedIdeaImage>("upload_idea_image_v1", {
      request: { schemaVersion: 1, mimeType, dataBase64, width, height },
    }),
  readIdeaImage: (ideaId: string) => call<{ image: IdeaImage; dataBase64: string }>("read_idea_image_v1", { ideaId }),
  status: (storeGeneration: string, idea: Idea, status: string, operationId: string = crypto.randomUUID()) =>
    call("set_idea_status", {
      context: context(storeGeneration, operationId),
      ideaId: idea.id,
      version: idea.version,
      status,
    }),
  restore: (storeGeneration: string, idea: Idea, operationId: string = crypto.randomUUID()) =>
    call("restore_idea", {
      context: context(storeGeneration, operationId),
      ideaId: idea.id,
      version: idea.version,
      status: "inbox",
    }),
  trash: (storeGeneration: string, idea: Idea) =>
    invoke("move_to_trash_v1", {
      context: { ...context(storeGeneration), actor: "local-ui" },
      request: { rootKind: "idea", id: idea.id, objectVersion: idea.version },
    }),
  restoreFromTrash: (storeGeneration: string, idea: Idea) =>
    invoke("restore_from_trash_v1", {
      context: { ...context(storeGeneration), actor: "local-ui" },
      request: { rootKind: "idea", id: idea.id, objectVersion: idea.version },
    }),
  convert: (
    storeGeneration: string,
    idea: Idea,
    targetType: "task" | "project" | "knowledge",
    title: string,
    body: string,
    tags: string[],
    binding?: { operationId: string; conversionId: string; targetId: string },
  ) => {
    const frozen: { operationId: string; conversionId: string; targetId: string } = binding ?? {
      operationId: crypto.randomUUID(),
      conversionId: crypto.randomUUID(),
      targetId: crypto.randomUUID(),
    };
    return call("convert_idea", {
      context: context(storeGeneration, frozen.operationId),
      ideaId: idea.id,
      ideaVersion: idea.version,
      conversionId: frozen.conversionId,
      targetType,
      targetId: frozen.targetId,
      title,
      body,
      tags,
    });
  },
  shortcut: () => call<ShortcutPolicy>("get_capture_shortcut_state"),
  updateShortcut: (
    storeGeneration: string,
    policy: ShortcutPolicy,
    enabled: boolean,
    accelerator: string | null,
    operationId: string = crypto.randomUUID(),
  ) =>
    call("update_capture_shortcut", {
      context: context(storeGeneration, operationId),
      version: policy.version,
      enabled,
      accelerator,
    }),
  operation: (operationId: string) => call<BusinessReceipt | null>("get_business_operation", { operationId }),
  acquireSlot: (lease: CaptureLeaseRequest) => call<CaptureLeaseResult>("acquire_capture_slot", lease),
  renewSlot: (lease: CaptureLeaseRequest) => call<CaptureLeaseResult>("renew_capture_slot", lease),
  releaseSlot: (lease: CaptureLeaseRequest) => call<boolean>("release_capture_slot", lease),
};
