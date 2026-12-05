import { invoke } from "@tauri-apps/api/core";

export type TrashFilter = "all" | "task" | "project" | "idea" | "knowledge_card";
export type TrashItem = {
  rootKind: "task" | "project" | "idea" | "knowledge_card";
  id: string;
  title: string;
  version: number;
  trashedAt: string;
  status?: string;
  isCurrent?: false;
  originalLifecycle?: "active" | "archived";
  preTrashSortOrder?: number | null;
  taskMigrationReversible?: false;
  archivedAt?: string | null;
};
export type TrashList = { items: TrashItem[]; readBoundary: number; trashRevision: number; nextCursor: string | null };
export type ProjectTrashPreview = {
  previewToken: string;
  readBoundary: number;
  projectId: string;
  projectVersion: number;
  originalLifecycle: "active" | "archived";
  preTrashSortOrder: number | null;
  projectsRevision: number;
  targetProjectId: string | null;
  targetProjectVersion: number | null;
  taskSetCount: number;
  taskSetDigest: string;
  taskCounts: {
    todo: number;
    inProgress: number;
    completed: number;
    archived: number;
    needsRepair: number;
    trashedTotal: number;
  };
  impact: { taskProjectAssignmentChanges: number; taskMigrationReversible: false };
};
export type TrashResult = {
  operationId: string;
  outcome: "committed" | "explicit_failed" | "result_unknown";
  rootKind: string;
  rootId: string;
  objectVersion: number | null;
  errorCode: string | null;
  projectsRevision?: number | null;
};
export type ProjectChoice = { id: string; name: string; version: number; archived: boolean };
export type TrashBootstrap = { storeGeneration: string; projects: ProjectChoice[]; projectsRevision: number };

const call = <T>(command: string, args: Record<string, unknown> = {}) => invoke<T>(command, args);
const context = (storeGeneration: string) => ({ operationId: crypto.randomUUID(), storeGeneration, actor: "local-ui" });

export const trashClient = {
  bootstrap: async (): Promise<TrashBootstrap> => {
    const snapshot = await call<{
      storeGeneration: string;
      projectCollectionVersion: number;
      projects: ProjectChoice[];
    }>("get_management_snapshot");
    return {
      storeGeneration: snapshot.storeGeneration,
      projects: snapshot.projects,
      projectsRevision: snapshot.projectCollectionVersion,
    };
  },
  list: (filter: TrashFilter, cursor: string | null = null) =>
    call<TrashList>("list_trash_v1", { request: { schemaVersion: 1, filter, cursor, limit: 50 } }),
  previewProject: (projectId: string, targetProjectId: string | null) =>
    call<ProjectTrashPreview>("preview_project_trash_v1", {
      request: { schemaVersion: 1, projectId, targetProjectId },
    }),
  move: (storeGeneration: string, request: Record<string, unknown>) =>
    call<TrashResult>("move_to_trash_v1", { context: context(storeGeneration), request }),
  restore: (storeGeneration: string, item: TrashItem, projectsRevision: number) =>
    call<TrashResult>("restore_from_trash_v1", {
      context: context(storeGeneration),
      request:
        item.rootKind === "project"
          ? { rootKind: "project", id: item.id, objectVersion: item.version, projectsRevision }
          : { rootKind: item.rootKind, id: item.id, objectVersion: item.version },
    }),
};
