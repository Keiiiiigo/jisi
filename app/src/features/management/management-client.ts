import { invoke } from "@tauri-apps/api/core";
import { commandError, type CommandCommit, type CommandError } from "../home/workbench-client";

export type ManagementKind = "project" | "area" | "task_type";
export type CategoryKind = Exclude<ManagementKind, "project">;

export interface ManagedReferenceItem {
  id: string;
  name: string;
  sortOrder: number | null;
  version: number;
  archived: boolean;
  taskCount: number;
}

export interface ManagementSnapshot {
  storeGeneration: string;
  projectCollectionVersion: number;
  areaCollectionVersion: number;
  taskTypeCollectionVersion: number;
  projects: ManagedReferenceItem[];
  areas: ManagedReferenceItem[];
  taskTypes: ManagedReferenceItem[];
  readBoundary: number;
}

export interface ManagementClient {
  snapshot(): Promise<ManagementSnapshot>;
  createProject(
    snapshot: ManagementSnapshot,
    id: string,
    name: string,
    position: number,
    operationId?: string,
  ): Promise<void | CommandCommit>;
  renameProject(
    snapshot: ManagementSnapshot,
    item: ManagedReferenceItem,
    name: string,
    operationId?: string,
  ): Promise<void | CommandCommit>;
  reorderProjects(snapshot: ManagementSnapshot, ids: string[]): Promise<void>;
  archiveProject(snapshot: ManagementSnapshot, item: ManagedReferenceItem): Promise<void>;
  restoreProject(snapshot: ManagementSnapshot, item: ManagedReferenceItem): Promise<void>;
  retireProject(
    snapshot: ManagementSnapshot,
    item: ManagedReferenceItem,
    target: ManagedReferenceItem | null,
  ): Promise<void>;
  createCategory(
    snapshot: ManagementSnapshot,
    kind: CategoryKind,
    id: string,
    name: string,
    position: number,
    operationId?: string,
  ): Promise<void | CommandCommit>;
  renameCategory(
    snapshot: ManagementSnapshot,
    kind: CategoryKind,
    item: ManagedReferenceItem,
    name: string,
    operationId?: string,
  ): Promise<void | CommandCommit>;
  reorderCategories(snapshot: ManagementSnapshot, kind: CategoryKind, ids: string[]): Promise<void>;
  mergeCategory(
    snapshot: ManagementSnapshot,
    kind: CategoryKind,
    source: ManagedReferenceItem,
    target: ManagedReferenceItem,
  ): Promise<void>;
  retireCategory(snapshot: ManagementSnapshot, kind: CategoryKind, source: ManagedReferenceItem): Promise<void>;
}

function context(snapshot: ManagementSnapshot, operationId: string = crypto.randomUUID()) {
  return { operationId, storeGeneration: snapshot.storeGeneration };
}

async function call<T = void>(command: string, args: object): Promise<T> {
  return invoke<T>(command, { args });
}

function categoryVersion(snapshot: ManagementSnapshot, kind: CategoryKind) {
  return kind === "area" ? snapshot.areaCollectionVersion : snapshot.taskTypeCollectionVersion;
}

export const tauriManagementClient: ManagementClient = {
  snapshot: () => invoke("get_management_snapshot"),
  createProject: (snapshot, id, name, position, operationId) =>
    call<CommandCommit>("create_project", {
      context: context(snapshot, operationId),
      id,
      name,
      position,
      collectionVersion: snapshot.projectCollectionVersion,
    }),
  renameProject: (snapshot, item, name, operationId) =>
    call<CommandCommit>("rename_project", {
      context: context(snapshot, operationId),
      id: item.id,
      name,
      version: item.version,
    }),
  reorderProjects: (snapshot, ids) =>
    call("reorder_projects", { context: context(snapshot), ids, collectionVersion: snapshot.projectCollectionVersion }),
  archiveProject: (snapshot, item) =>
    call("archive_project", {
      context: context(snapshot),
      id: item.id,
      version: item.version,
      collectionVersion: snapshot.projectCollectionVersion,
    }),
  restoreProject: (snapshot, item) =>
    call("restore_project", {
      context: context(snapshot),
      id: item.id,
      version: item.version,
      collectionVersion: snapshot.projectCollectionVersion,
    }),
  retireProject: (snapshot, item, target) =>
    call("retire_project", {
      context: context(snapshot),
      sourceId: item.id,
      targetId: target?.id ?? null,
      sourceVersion: item.version,
      targetVersion: target?.version ?? null,
      collectionVersion: snapshot.projectCollectionVersion,
    }),
  createCategory: (snapshot, kind, id, name, position, operationId) =>
    call<CommandCommit>("create_category", {
      context: context(snapshot, operationId),
      kind,
      id,
      name,
      position,
      collectionVersion: categoryVersion(snapshot, kind),
    }),
  renameCategory: (snapshot, kind, item, name, operationId) =>
    call<CommandCommit>("rename_category", {
      context: context(snapshot, operationId),
      kind,
      id: item.id,
      name,
      version: item.version,
    }),
  reorderCategories: (snapshot, kind, ids) =>
    call("reorder_categories", {
      context: context(snapshot),
      kind,
      ids,
      collectionVersion: categoryVersion(snapshot, kind),
    }),
  mergeCategory: (snapshot, kind, source, target) =>
    call("merge_category", {
      context: context(snapshot),
      kind,
      sourceId: source.id,
      targetId: target.id,
      sourceVersion: source.version,
      targetVersion: target.version,
      collectionVersion: categoryVersion(snapshot, kind),
    }),
  retireCategory: (snapshot, kind, source) =>
    call("retire_category", {
      context: context(snapshot),
      kind,
      sourceId: source.id,
      sourceVersion: source.version,
      collectionVersion: categoryVersion(snapshot, kind),
    }),
};

export function managementError(error: unknown): CommandError {
  return commandError(error);
}
