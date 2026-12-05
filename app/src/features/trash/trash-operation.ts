import { invoke } from "@tauri-apps/api/core";

export type TrashMoveRootKind = "task" | "knowledge_card";

export interface TrashMoveBinding {
  rootKind: TrashMoveRootKind;
  rootId: string;
  objectVersion: number;
}

export interface TrashCommandResult {
  operationId: string;
  outcome: "committed" | "explicit_failed" | "result_unknown";
  rootKind: TrashMoveRootKind;
  rootId: string;
  objectVersion: number | null;
  errorCode: string | null;
  replayed: boolean;
}

export interface BusinessReceipt {
  operationId: string;
  outcome: "prepared" | "committed" | "explicit_failed";
  commitSeq: number | null;
  errorCode: string | null;
  resultCanonical: string | null;
}

export function moveRootToTrash(
  storeGeneration: string,
  operationId: string,
  binding: TrashMoveBinding,
): Promise<TrashCommandResult> {
  return invoke<TrashCommandResult>("move_to_trash_v1", {
    context: { operationId, storeGeneration, actor: "local-ui" },
    request: {
      rootKind: binding.rootKind,
      id: binding.rootId,
      objectVersion: binding.objectVersion,
    },
  });
}

/** Undo a just-made move: restore the same root by its post-move version (fresh operation each try). */
export function restoreRootFromTrash(
  storeGeneration: string,
  binding: TrashMoveBinding | { rootKind: "idea"; rootId: string; objectVersion: number },
): Promise<TrashCommandResult> {
  return invoke<TrashCommandResult>("restore_from_trash_v1", {
    context: { operationId: crypto.randomUUID(), storeGeneration, actor: "local-ui" },
    request: { rootKind: binding.rootKind, id: binding.rootId, objectVersion: binding.objectVersion },
  });
}

export function getTrashOperation(operationId: string): Promise<BusinessReceipt | null> {
  return invoke<BusinessReceipt | null>("get_business_operation", { args: { operationId } });
}
