import { useState } from "react";
import { ManagementPage, type ManagementRecoveryIssue } from "./management-page";
import type { ManagementClient, ManagementKind } from "./management-client";
import { requestProtectedLeave } from "../editing/leave-protection";
import type { IdeaNavigationRequest } from "../capture/capture-client";

const kinds = [
  { kind: "project", label: "项目" },
  { kind: "area", label: "领域" },
  { kind: "task_type", label: "任务类型" },
] as const;
/**
 * 任务界面只用任务类型：项目和领域只在数据层保留（Agent 仍可管理），页签不显示，面板仍隐藏挂载以便对完未决操作。
 * 例外：从想法跳转到它转成的项目时（showProjects），显示项目页签。
 */
export function ClassificationManagementPage({
  kind,
  onKindChange,
  onReturnTasks,
  client,
  openTarget,
  onTargetConsumed,
  showProjects = false,
}: {
  showProjects?: boolean;
  kind: ManagementKind;
  onKindChange: (kind: ManagementKind) => void;
  onReturnTasks?: () => void;
  client?: ManagementClient;
  openTarget?: IdeaNavigationRequest | null;
  onTargetConsumed?: (requestId: string) => void;
}) {
  const [blocked, setBlocked] = useState<Partial<Record<ManagementKind, boolean>>>({});
  const [issues, setIssues] = useState<Partial<Record<ManagementKind, ManagementRecoveryIssue[]>>>({});
  const reportIssues = (kind: ManagementKind, next: ManagementRecoveryIssue[]) =>
    setIssues((current) => {
      const before = current[kind] ?? [];
      if (
        before.length === next.length &&
        before.every(
          (item, index) =>
            item.id === next[index].id &&
            item.binding === next[index].binding &&
            item.message === next[index].message &&
            Boolean(item.recover) === Boolean(next[index].recover),
        )
      )
        return current;
      return { ...current, [kind]: next };
    });
  const cannotSwitch = Object.values(blocked).some(Boolean);
  // 项目面板有没对完的旧操作时也显示项目页签，否则「核对并重试」的入口就藏起来了。
  const projectNeedsAttention = Boolean(blocked.project) || Boolean(issues.project?.length);
  const visibleTabs = kinds.filter(
    (entry) => entry.kind === "task_type" || (entry.kind === "project" && (showProjects || projectNeedsAttention)),
  );
  return (
    <div>
      {kinds.flatMap((entry) =>
        (issues[entry.kind] ?? []).map((issue) => (
          <div key={`${entry.kind}:${issue.id}`} role="alert">
            <p>
              {entry.label}：{issue.message}
            </p>
            {issue.recover ? (
              <button type="button" disabled={cannotSwitch} onClick={issue.recover}>
                保留{entry.label}异常名称记录并恢复
              </button>
            ) : null}
          </div>
        )),
      )}
      <div
        className="management-toolbar classification-tabs"
        role="tablist"
        aria-label="分类管理"
        hidden={visibleTabs.length < 2}
      >
        {visibleTabs.map((entry) => (
          <button
            key={entry.kind}
            type="button"
            role="tab"
            aria-selected={kind === entry.kind}
            aria-controls={`management-${entry.kind}`}
            disabled={cannotSwitch}
            onClick={() => {
              if (!cannotSwitch) requestProtectedLeave(() => onKindChange(entry.kind), "navigate");
            }}
          >
            {entry.label}
          </button>
        ))}
      </div>
      {kinds.map((entry) => (
        <div
          key={entry.kind}
          id={`management-${entry.kind}`}
          role="tabpanel"
          aria-label={entry.label}
          hidden={kind !== entry.kind}
        >
          <ManagementPage
            kind={entry.kind}
            client={client}
            openTarget={entry.kind === "project" ? openTarget : null}
            onTargetConsumed={onTargetConsumed}
            onRecoveryIssues={(next) => reportIssues(entry.kind, next)}
            onReturnTasks={onReturnTasks}
            onNavigationBlocked={(value) =>
              setBlocked((previous) =>
                previous[entry.kind] === value ? previous : { ...previous, [entry.kind]: value },
              )
            }
          />
        </div>
      ))}
    </div>
  );
}
