import type { ManagedReferenceItem, ManagementClient, ManagementKind, ManagementSnapshot } from "./management-client";
import { useEffect, useRef, useState } from "react";
import {
  cancelProtectedLeave,
  notifyLeaveProtectionChanged,
  registerLeaveProtection,
} from "../editing/leave-protection";

export interface ManagementNameDraft {
  version: 1;
  generation: string;
  kind: ManagementKind;
  objectId: string;
  newId: string;
  name: string;
  revision: number;
  baseVersion: number | null;
}
const isUuid = (value: unknown) =>
  typeof value === "string" && /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(value);
export const nameDraftKey = (generation: string, kind: ManagementKind, objectId: string) =>
  `workbench:management-name:${generation}:${kind}:${objectId}`;
export function readNameDraft(
  raw: string,
  generation: string,
  kind: ManagementKind,
  objectId: string,
): ManagementNameDraft {
  const value: ManagementNameDraft = JSON.parse(raw);
  if (
    !value ||
    value.version !== 1 ||
    value.generation !== generation ||
    value.kind !== kind ||
    value.objectId !== objectId ||
    (objectId !== "new" && !isUuid(objectId)) ||
    typeof value.name !== "string" ||
    !isUuid(value.newId) ||
    !Number.isSafeInteger(value.revision) ||
    value.revision < 0 ||
    (objectId === "new"
      ? value.baseVersion !== null
      : !Number.isSafeInteger(value.baseVersion) || value.baseVersion! < 1) ||
    Object.keys(value).some(
      (key) => !["version", "generation", "kind", "objectId", "newId", "name", "revision", "baseVersion"].includes(key),
    )
  )
    throw new Error("分类名称草稿绑定异常，原记录已保留");
  return value;
}

type Base = { kind: ManagementKind; snapshot: ManagementSnapshot };
export type ManagementMutation = Base &
  (
    | { action: "create"; id: string; name: string; position: number }
    | { action: "rename"; item: ManagedReferenceItem; name: string }
  );
export interface PendingManagementMutation {
  version: 1;
  operationId: string;
  nameRevision: number;
  label: string;
  mutation: ManagementMutation;
  state: "pending" | "sync_pending" | "explicit_failed";
}
export const managementPendingKey = (generation: string, kind: ManagementKind) =>
  `workbench:management-operation:${generation}:${kind}`;
export function readManagementPending(
  raw: string,
  generation: string,
  kind: ManagementKind,
): PendingManagementMutation {
  const value: PendingManagementMutation = JSON.parse(raw);
  const m = value?.mutation;
  if (
    !value ||
    value.version !== 1 ||
    !isUuid(value.operationId) ||
    !isUuid(generation) ||
    !Number.isSafeInteger(value.nameRevision) ||
    value.nameRevision < 0 ||
    typeof value.label !== "string" ||
    !["pending", "sync_pending", "explicit_failed"].includes(value.state) ||
    !m ||
    m.kind !== kind ||
    m.snapshot?.storeGeneration !== generation ||
    !["create", "rename"].includes(m.action)
  )
    throw new Error("分类原操作恢复记录异常，原记录已保留");
  if (
    ![
      m.snapshot.projectCollectionVersion,
      m.snapshot.areaCollectionVersion,
      m.snapshot.taskTypeCollectionVersion,
      m.snapshot.readBoundary,
    ].every((value) => Number.isSafeInteger(value) && value >= 0) ||
    ![m.snapshot.projects, m.snapshot.areas, m.snapshot.taskTypes].every(Array.isArray)
  )
    throw new Error("分类原快照恢复参数异常");
  if (
    m.action === "create" &&
    (!isUuid(m.id) || typeof m.name !== "string" || !Number.isSafeInteger(m.position) || m.position < 0)
  )
    throw new Error("分类创建恢复参数异常");
  if (
    m.action === "rename" &&
    (!m.item ||
      !isUuid(m.item.id) ||
      typeof m.name !== "string" ||
      !Number.isSafeInteger(m.item.version) ||
      m.item.version < 1)
  )
    throw new Error("分类名称恢复参数异常");
  if (
    Object.keys(value).some(
      (key) => !["version", "operationId", "nameRevision", "label", "mutation", "state"].includes(key),
    ) ||
    Object.keys(m).some(
      (key) =>
        !(
          m.action === "create"
            ? ["action", "kind", "snapshot", "id", "name", "position"]
            : ["action", "kind", "snapshot", "item", "name"]
        ).includes(key),
    )
  )
    throw new Error("分类恢复记录含未知参数");
  const validItem = (item: ManagedReferenceItem) =>
    item &&
    isUuid(item.id) &&
    typeof item.name === "string" &&
    typeof item.archived === "boolean" &&
    Number.isSafeInteger(item.version) &&
    item.version >= 1 &&
    Number.isSafeInteger(item.taskCount) &&
    item.taskCount >= 0 &&
    (item.sortOrder === null || (Number.isSafeInteger(item.sortOrder) && item.sortOrder >= 0));
  if (
    ![...m.snapshot.projects, ...m.snapshot.areas, ...m.snapshot.taskTypes].every(validItem) ||
    (m.action === "rename" && !validItem(m.item))
  )
    throw new Error("分类原快照对象异常");
  const items =
    m.kind === "project" ? m.snapshot.projects : m.kind === "area" ? m.snapshot.areas : m.snapshot.taskTypes;
  if (m.action === "rename" && !items.some((item) => item.id === m.item.id))
    throw new Error("分类恢复对象不属于原快照");
  return value;
}
export function replayManagementMutation(client: ManagementClient, pending: PendingManagementMutation) {
  const m = pending.mutation;
  const op = pending.operationId;
  switch (m.action) {
    case "create":
      return m.kind === "project"
        ? client.createProject(m.snapshot, m.id, m.name, m.position, op)
        : client.createCategory(m.snapshot, m.kind, m.id, m.name, m.position, op);
    case "rename":
      return m.kind === "project"
        ? client.renameProject(m.snapshot, m.item, m.name, op)
        : client.renameCategory(m.snapshot, m.kind, m.item, m.name, op);
  }
  throw new Error("分类原操作类别不兼容");
}

export function useManagementNameDraft(
  generation: string,
  kind: ManagementKind,
  objectId: string,
  initialName: string,
  baseVersion: number | null,
) {
  const key = nameDraftKey(generation, kind, objectId);
  const activeKey = useRef(key);
  activeKey.current = key;
  const initializedKey = useRef<string | null>(null);
  const makeFresh = (): ManagementNameDraft => ({
    version: 1,
    generation,
    kind,
    objectId,
    newId: crypto.randomUUID(),
    name: initialName,
    revision: 0,
    baseVersion,
  });
  const current = useRef(makeFresh());
  const raw = useRef<string | null>(null);
  const invalid = useRef(false);
  const mounted = useRef(true);
  const token = useRef({}).current;
  const [name, setName] = useState(initialName);
  const [error, setError] = useState("");
  // Establish the new binding before its input can be committed as editable.
  // A post-render effect leaves a window where an old-generation record could
  // be edited and written under the new key.
  if (initializedKey.current !== key) {
    initializedKey.current = key;
    current.current = makeFresh();
    raw.current = null;
    invalid.current = false;
    let failure = "";
    if (generation)
      try {
        raw.current = localStorage.getItem(key);
        if (raw.current) current.current = readNameDraft(raw.current, generation, kind, objectId);
      } catch {
        invalid.current = true;
        failure = "分类名称草稿异常，原记录保留，未派发";
      }
    setName(current.current.name);
    setError(failure);
  }
  const protectionId = `management-name:${key}`;
  const persist = () => {
    if (!generation || invalid.current || !mounted.current || activeKey.current !== key)
      throw new Error("分类名称草稿异常，原记录已保留");
    if (localStorage.getItem(key) !== raw.current) throw new Error("分类名称由其他实例变化，本地输入未覆盖原记录");
    const next = JSON.stringify(current.current);
    localStorage.setItem(key, next);
    if (localStorage.getItem(key) !== next) throw new Error("分类草稿写入未确认");
    raw.current = next;
  };
  const reload = () => {
    raw.current = localStorage.getItem(key);
    current.current = raw.current ? readNameDraft(raw.current, generation, kind, objectId) : makeFresh();
    setName(current.current.name);
  };
  const settle = (frozenName: string, version: number | null) => {
    if (!mounted.current || activeKey.current !== key) return;
    raw.current = localStorage.getItem(key);
    if (current.current.name === frozenName) {
      current.current = makeFresh();
      if (objectId !== "new") current.current.name = frozenName.trim();
      setName(current.current.name);
    } else {
      current.current = {
        ...current.current,
        baseVersion: version,
        newId: objectId === "new" ? crypto.randomUUID() : current.current.newId,
      };
    }
  };
  useEffect(() => {
    // An authority refresh must not erase newer input that failed to persist.
    if (initializedKey.current === key && current.current.revision > 0) {
      try {
        const nextRaw = localStorage.getItem(key);
        if (nextRaw !== raw.current) {
          const next = nextRaw ? readNameDraft(nextRaw, generation, kind, objectId) : makeFresh();
          if (next.name === current.current.name || current.current.name === initialName) {
            raw.current = nextRaw;
            current.current = next;
            setName(next.name);
          }
        }
      } catch {
        setError("分类名称草稿未安全保留，当前输入保留");
      }
      mounted.current = true;
      return () => {
        mounted.current = false;
      };
    }
    mounted.current = true;
    if (!invalid.current && current.current.name !== initialName) {
      current.current = { ...current.current, name: initialName, baseVersion };
      setName(initialName);
    }
    return () => {
      mounted.current = false;
    };
  }, [key, initialName, baseVersion]);
  const edit = (value: string) => {
    current.current = { ...current.current, name: value, revision: current.current.revision + 1 };
    setName(value);
    notifyLeaveProtectionChanged(protectionId, token);
    try {
      persist();
      setError("");
    } catch (cause) {
      setError(`分类名称草稿未安全保留：${cause instanceof Error ? cause.message : "本地存储不可用"}`);
    }
  };
  const clearIfUnchanged = (frozen: string) => {
    if (current.current.name !== frozen || invalid.current) return;
    if (localStorage.getItem(key) !== raw.current) throw new Error("分类名称草稿实例变化");
    localStorage.removeItem(key);
    raw.current = null;
    current.current = { ...makeFresh(), name: objectId === "new" ? "" : frozen.trim() };
    setName(current.current.name);
  };
  useEffect(
    () =>
      registerLeaveProtection({
        id: protectionId,
        instanceToken: token,
        shouldProtect: () => Boolean(generation && (current.current.revision || invalid.current)),
        revision: () => current.current.revision,
        request: (continueLeave, reason) => {
          try {
            persist();
            continueLeave();
          } catch (cause) {
            cancelProtectedLeave(reason);
            setError(`分类名称未安全保留，已阻止离开：${cause instanceof Error ? cause.message : "本地存储不可用"}`);
          }
        },
      }),
    [key],
  );
  const recoverInvalid = () => {
    try {
      if (raw.current !== null) localStorage.setItem(`${key}:invalid:${crypto.randomUUID()}`, raw.current);
      invalid.current = false;
      raw.current = localStorage.getItem(key);
      persist();
      setError("");
    } catch {
      invalid.current = true;
      setError("异常分类草稿副本未安全保留，仍未派发");
    }
  };
  const ensure = () => {
    try {
      persist();
    } catch (cause) {
      setError(`分类名称草稿未安全保留：${cause instanceof Error ? cause.message : "本地存储不可用"}`);
      throw cause;
    }
  };
  return {
    name,
    edit,
    error,
    invalid: invalid.current,
    recoverInvalid,
    ensure,
    reload,
    settle,
    record: current,
    clearIfUnchanged,
  };
}
