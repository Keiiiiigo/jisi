import { useLayoutEffect, useState } from "react";
import { createRoot } from "react-dom/client";
import { QuickCapture } from "../../src/features/capture/quick-capture";
import { captureClient, type CaptureDraft } from "../../src/features/capture/capture-client";
import "../../src/styles.css";

let draft: CaptureDraft | null = null;
let commits = 0;
const fixtureClient = {
  ...captureClient,
  getDraft: async () => draft,
  saveDraft: async (
    _generation: string,
    captureId: string,
    _expected: number | null,
    captureType: "task" | "idea" | null,
    text: string,
  ) => {
    draft = {
      captureId,
      captureType,
      text,
      saveState: "editing",
      pendingOperationId: null,
      version: (draft?.version ?? 0) + 1,
    };
    return {};
  },
  commit: async () => {
    commits += 1;
    draft = null;
    return { targetId: crypto.randomUUID() };
  },
};

function Harness() {
  const [collapsed, setCollapsed] = useState(false);
  const [refreshes, setRefreshes] = useState(0);
  const [hitResult, setHitResult] = useState("pending");
  useLayoutEffect(() => {
    const measure = () => {
      const save = document.querySelector<HTMLButtonElement>(".capture-submit");
      if (!save) return;
      const rect = save.getBoundingClientRect();
      const points = [
        [rect.left + rect.width / 2, rect.top + rect.height / 2],
        [rect.left + 2, rect.top + 2],
        [rect.right - 2, rect.top + 2],
        [rect.left + 2, rect.bottom - 2],
        [rect.right - 2, rect.bottom - 2],
      ];
      const hits = points.map(([x, y]) => document.elementFromPoint(x, y) === save);
      setHitResult(
        JSON.stringify({
          viewport: [innerWidth, innerHeight],
          rect: { x: rect.x, y: rect.y, width: rect.width, height: rect.height },
          hits,
          overflow: document.documentElement.scrollWidth > innerWidth,
        }),
      );
    };
    measure();
    window.addEventListener("resize", measure);
    return () => window.removeEventListener("resize", measure);
  }, [collapsed]);
  return (
    <div className="app-shell" data-sidebar-collapsed={collapsed}>
      <aside className="app-sidebar">
        <div className="sidebar-brand">
          <span className="brand-mark">S</span>
          <span className="brand-copy">
            <strong>我的</strong>
            <small>集思</small>
          </span>
          <button
            className="sidebar-toggle"
            aria-label={collapsed ? "展开侧栏" : "折叠侧栏"}
            onClick={() => setCollapsed(!collapsed)}
          >
            {collapsed ? "›" : "‹"}
          </button>
        </div>
      </aside>
      <div className="app-content">
        <main className="page-shell">
          <header className="hero">
            <div className="title-block">
              <p className="eyebrow">JISI · WORKBENCH</p>
              <h1>全部任务</h1>
            </div>
          </header>
          <section className="controls" aria-label="任务视图设置">
            <div className="controls-stack">
              <div className="control-group">
                <span className="control-label">按</span>
                <div className="segmented-control">
                  <button aria-pressed="true">项目</button>
                  <button aria-pressed="false">领域</button>
                  <button aria-pressed="false">类型</button>
                </div>
              </div>
              <QuickCapture
                storeGeneration="fixture-generation"
                client={fixtureClient}
                onCommitted={() => setRefreshes((x) => x + 1)}
              />
            </div>
            <div className="controls-right">
              <div className="control-group">
                <span className="control-label">排序</span>
                <div className="segmented-control">
                  <button aria-pressed="true">优先级</button>
                  <button aria-pressed="false">截止日期</button>
                </div>
              </div>
              <button className="new-task-button">新建任务</button>
            </div>
          </section>
          <output id="fixture-state" data-commits={commits} data-refreshes={refreshes}>
            commits={commits};refreshes={refreshes}
          </output>
          <output id="hit-result">{hitResult}</output>
        </main>
      </div>
    </div>
  );
}
createRoot(document.getElementById("root")!).render(<Harness />);
