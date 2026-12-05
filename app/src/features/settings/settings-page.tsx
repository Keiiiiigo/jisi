import { useEffect, useRef, useState, type ReactNode } from "react";
import { AgentPage } from "../agent/agent-page";
import { CaptureSettingsPage } from "../capture/capture-settings-page";
import { ExportPage } from "../export/export-page";
import { ProtectionPage } from "../protection/protection-page";
import { MAX_WORKSPACE_NAME, saveWorkspaceName, useWorkspaceName } from "./workspace-name";

export type SettingsSection = "general" | "capture" | "data" | "agent" | "task-types";

const sectionTitles: Record<SettingsSection, string> = {
  general: "通用",
  capture: "快速记录",
  data: "数据与备份",
  agent: "AI 助手",
  "task-types": "分类",
};

/** 原来的快速记录、备份与恢复、数据与导出、Agent 管理四页合成一页；任务类型管理从这里进入。 */
export function SettingsPage({
  focus = null,
  onFocusConsumed,
  onOpenTaskTypes,
  onAgentChanged,
}: {
  focus?: SettingsSection | null;
  onFocusConsumed?: () => void;
  onOpenTaskTypes: () => void;
  onAgentChanged?: () => void;
}) {
  const sections = useRef<Partial<Record<SettingsSection, HTMLElement | null>>>({});
  useEffect(() => {
    if (!focus) return;
    sections.current[focus]?.scrollIntoView?.({ block: "start" });
    onFocusConsumed?.();
  }, [focus, onFocusConsumed]);
  const group = (section: SettingsSection, children: ReactNode) => (
    <section
      className="settings-group"
      aria-labelledby={`settings-${section}-title`}
      ref={(node) => {
        sections.current[section] = node;
      }}
    >
      <h2 className="settings-group-title" id={`settings-${section}-title`}>
        {sectionTitles[section]}
      </h2>
      {children}
    </section>
  );
  return (
    <main className="page-shell settings-page">
      <header className="hero">
        <div className="title-block">
          <h1>设置</h1>
        </div>
      </header>
      {group("general", <WorkspaceNameRow />)}
      {group("capture", <CaptureSettingsPage embedded />)}
      {group(
        "data",
        <>
          <ProtectionPage embedded />
          <ExportPage embedded />
        </>,
      )}
      {group("agent", <AgentPage embedded onChanged={onAgentChanged} />)}
      {group(
        "task-types",
        <section className="settings-card">
          <div className="settings-row">
            <div>
              <h3>任务类型</h3>
              <p>改名、合并或停用任务类型。新建类型可以直接在任务详情的下拉框里做。</p>
            </div>
            <button type="button" className="settings-secondary" onClick={onOpenTaskTypes}>
              管理…
            </button>
          </div>
        </section>,
      )}
    </main>
  );
}

/** 侧栏顶部的名字：改完离开输入框或按回车就生效；清空就回到默认名字。 */
function WorkspaceNameRow() {
  const { custom, defaultName } = useWorkspaceName();
  const [draft, setDraft] = useState(custom);
  useEffect(() => setDraft(custom), [custom]);
  const commit = () => {
    if (draft.trim() !== custom) saveWorkspaceName(draft);
  };
  return (
    <section className="settings-card">
      <div className="settings-row">
        <div>
          <h3>名字</h3>
          <p>显示在侧栏顶部。不填就用应用自己的名字（{defaultName}）。</p>
        </div>
        <input
          className="settings-text-input"
          aria-label="侧栏显示的名字"
          value={draft}
          maxLength={MAX_WORKSPACE_NAME}
          placeholder={defaultName}
          onChange={(event) => setDraft(event.target.value)}
          onBlur={commit}
          onKeyDown={(event) => {
            if (event.key === "Enter") event.currentTarget.blur();
          }}
        />
      </div>
    </section>
  );
}
