import { useEffect, useState } from "react";
import { invoke, isTauri } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { ConnectedHomePage } from "./features/home/connected-home-page";
import { KnowledgePage } from "./features/knowledge/knowledge-page";
import { ClassificationManagementPage } from "./features/management/classification-management-page";
import { IdeasPage } from "./features/capture/ideas-page";
import type { IdeaNavigationRequest } from "./features/capture/capture-client";
import { CaptureWindowPage } from "./features/capture/capture-window-page";
import { TrashPage } from "./features/trash/trash-page";
import { SettingsPage } from "./features/settings/settings-page";
import { useAgentPairing } from "./features/agent/agent-attention";
import { PairingPrompt } from "./features/agent/pairing-prompt";
import { useWorkspaceName } from "./features/settings/workspace-name";
import { invalidateProtectedLeave, requestProtectedLeave } from "./features/editing/leave-protection";

type Page = "tasks" | "ideas" | "knowledge" | "trash" | "settings" | "projects" | "areas" | "task-types";
type GuiBootstrapFeedback = { error: string | null; revision: number };
type GuiExitRequest = { listenerToken: number; requestRevision: number; phase?: "flush" | "finalize" };
type WindowCloseCompletion = { request: GuiExitRequest; outcome: "hidden" | "hide_failed"; message?: string | null };
type GuiExitConfirmation = { accepted: boolean; windowClose?: WindowCloseCompletion | null };
type GuiExitCancellation = {
  cancelled: boolean;
  requestRevisions: number[];
  windowClose?: WindowCloseCompletion | null;
};

/** 侧栏只有两组：上面是三个功能，下面贴底放回收站和设置；不显示分组小标题。 */
/** 侧栏线条图标（24px 网格，只描边）。 */
const navigationIcons = {
  tasks: "M9 11l3 3L22 4 M21 12v7a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h11",
  ideas:
    "M9 18h6 M10 22h4 M15.09 14c.18-.98.65-1.74 1.41-2.5A4.65 4.65 0 0 0 18 8 6 6 0 0 0 6 8c0 1 .23 2.23 1.5 3.5A4.61 4.61 0 0 1 8.91 14",
  knowledge: "M2 3h6a4 4 0 0 1 4 4v14a3 3 0 0 0-3-3H2z M22 3h-6a4 4 0 0 0-4 4v14a3 3 0 0 1 3-3h7z",
  trash: "M3 6h18 M19 6v14a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2V6 M8 6V4a2 2 0 0 1 2-2h4a2 2 0 0 1 2 2v2",
  settings:
    "M12 15a3 3 0 1 0 0-6 3 3 0 0 0 0 6z M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 1 1-4 0v-.09A1.65 1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06A1.65 1.65 0 0 0 4.68 15a1.65 1.65 0 0 0-1.51-1H3a2 2 0 1 1 0-4h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06A1.65 1.65 0 0 0 9 4.68a1.65 1.65 0 0 0 1-1.51V3a2 2 0 1 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06A1.65 1.65 0 0 0 19.4 9a1.65 1.65 0 0 0 1.51 1H21a2 2 0 1 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1z",
} as const;

const navigationGroups: Array<{
  label: string;
  items: Array<{ page: Page; label: string; icon: keyof typeof navigationIcons }>;
}> = [
  {
    label: "功能",
    items: [
      { page: "tasks", label: "待办", icon: "tasks" },
      { page: "ideas", label: "想法收件箱", icon: "ideas" },
      { page: "knowledge", label: "知识库", icon: "knowledge" },
    ],
  },
  {
    label: "系统",
    items: [
      { page: "trash", label: "回收站", icon: "trash" },
      { page: "settings", label: "设置", icon: "settings" },
    ],
  },
];
/** 设置的二级页（任务类型管理、从想法跳转的项目）在侧栏上仍高亮「设置」。 */
const settingsSubpages: Page[] = ["settings", "projects", "areas", "task-types"];

export function App() {
  const isCaptureWindow = new URLSearchParams(window.location.search).get("window") === "capture";
  const [page, setPage] = useState<Page>("tasks");
  const agentPairing = useAgentPairing(!isCaptureWindow);
  const agentNeedsAttention = agentPairing.requests.length > 0;
  const workspace = useWorkspaceName();
  const [sidebarCollapsed, setSidebarCollapsed] = useState(false);
  const [openTarget, setOpenTarget] = useState<IdeaNavigationRequest | null>(null);
  const consumeTarget = (requestId: string) =>
    setOpenTarget((current) => (current?.requestId === requestId ? null : current));
  const navigateTarget = (request: IdeaNavigationRequest) =>
    requestProtectedLeave(() => {
      setOpenTarget(request);
      setPage(
        request.hint.route === "tasks.detail"
          ? "tasks"
          : request.hint.route === "projects.management"
            ? "projects"
            : "knowledge",
      );
    }, "navigate");
  const [shutdownError, setShutdownError] = useState<string | null>(null);
  const [nativeExitError, setNativeExitError] = useState<string | null>(null);
  const [nativeExitPreparing, setNativeExitPreparing] = useState(false);
  const [nativeExitCancelling, setNativeExitCancelling] = useState(false);
  const [bootstrapFeedback, setBootstrapFeedback] = useState<GuiBootstrapFeedback | null>(null);
  useEffect(() => {
    if (!isTauri()) return;
    let disposed = false;
    let phase: "idle" | "registering" | "ready" | "failed" = "idle";
    let listenerToken: number | null = null;
    let queuedExitRequest: GuiExitRequest | null = null;
    let deferredExitRequest: GuiExitRequest | null = null;
    let closeQueued = false;
    let beginInFlight = false;
    let activeRequest: GuiExitRequest | null = null;
    let cancellationRequest: GuiExitRequest | null = null;
    const invalidatedRevisions = new Set<number>();
    let windowLabel = "";
    const unlisteners: Array<() => void> = [];
    const retain = (unlisten: () => void) => {
      if (disposed) unlisten();
      else unlisteners.push(unlisten);
    };
    const applyBootstrapFeedback = (next: GuiBootstrapFeedback) => {
      if (disposed) return;
      setBootstrapFeedback((current) => (current && current.revision > next.revision ? current : next));
    };
    const sameRequest = (left: GuiExitRequest | null, right: GuiExitRequest) =>
      Boolean(
        left &&
          left.listenerToken === right.listenerToken &&
          left.requestRevision === right.requestRevision &&
          (left.phase ?? "flush") === (right.phase ?? "flush"),
      );
    const showNativeExitError = (message: string) => {
      if (!disposed) setNativeExitError(message);
    };
    const confirmRequest = (request: GuiExitRequest) => {
      if (cancellationRequest) return;
      void invoke<GuiExitConfirmation>("confirm_gui_exit_after_draft_flush", request)
        .then((result) => {
          if (disposed || !sameRequest(activeRequest, request)) return;
          if (retireWindowClose(result?.windowClose)) return;
          // A duplicate ACK can be refused while another window can still finish
          // the same exit. Only authoritative cancellation may release the lock.
          if (result?.accepted === false && !cancellationRequest) cancelNativeExit();
        })
        .catch(() => {
          if (!disposed && !cancellationRequest && sameRequest(activeRequest, request))
            showNativeExitError("退出确认结果待确认，输入保护仍保留；可重试或取消退出。");
        });
    };
    const acceptRequest = (request: GuiExitRequest, reason: "close" | "exit") => {
      if (disposed || request.listenerToken !== listenerToken || invalidatedRevisions.has(request.requestRevision))
        return;
      const defer = () => {
        if (activeRequest && request.requestRevision <= activeRequest.requestRevision) return;
        if (!deferredExitRequest || request.requestRevision > deferredExitRequest.requestRevision)
          deferredExitRequest = request;
      };
      if (cancellationRequest) {
        defer();
        return;
      }
      if (activeRequest) {
        if (
          (activeRequest.phase ?? "flush") === "flush" &&
          request.phase === "finalize" &&
          request.requestRevision > activeRequest.requestRevision
        ) {
          activeRequest = null;
          invalidateProtectedLeave();
        } else {
          defer();
          return;
        }
      }
      activeRequest = request;
      if (deferredExitRequest && deferredExitRequest.requestRevision <= request.requestRevision)
        deferredExitRequest = null;
      setNativeExitPreparing(request.phase === "finalize");
      closeQueued = false;
      setNativeExitError(null);
      requestProtectedLeave(() => {
        if (sameRequest(activeRequest, request)) confirmRequest(request);
      }, reason);
    };
    const drainDeferredExit = () => {
      if (disposed || activeRequest || cancellationRequest) return;
      const request = deferredExitRequest;
      deferredExitRequest = null;
      if (request) acceptRequest(request, "exit");
    };
    const retireWindowClose = (completion?: WindowCloseCompletion | null) => {
      if (
        !completion ||
        disposed ||
        !sameRequest(activeRequest, completion.request) ||
        (completion.request.phase ?? "flush") !== "flush"
      )
        return false;
      if (completion.outcome !== "hidden" && completion.outcome !== "hide_failed") return false;
      // This is proof that this exact local hide has ended, not proof that an
      // application-exit request was cancelled. Never infer it from accepted.
      invalidatedRevisions.add(completion.request.requestRevision);
      activeRequest = null;
      cancellationRequest = null;
      closeQueued = completion.outcome === "hide_failed";
      setNativeExitPreparing(false);
      setNativeExitCancelling(false);
      invalidateProtectedLeave();
      setNativeExitError(
        completion.outcome === "hide_failed"
          ? `窗口隐藏失败，输入仍保留；可重试关闭。${completion.message ?? ""}`
          : null,
      );
      drainDeferredExit();
      return true;
    };
    const startQueuedClose = () => {
      if (disposed || phase !== "ready" || listenerToken === null || !closeQueued || beginInFlight || activeRequest)
        return;
      const expectedToken = listenerToken;
      beginInFlight = true;
      void invoke<GuiExitRequest | null>("begin_gui_exit_draft_flush_request", { listenerToken: expectedToken })
        .then((request) => {
          beginInFlight = false;
          if (disposed) {
            if (request) void invoke("cancel_gui_exit_draft_flush", request);
            return;
          }
          if (listenerToken !== expectedToken || phase !== "ready") {
            if (request) void invoke("cancel_gui_exit_draft_flush", request);
            return;
          }
          if (activeRequest) return;
          if (!request) {
            phase = "failed";
            showNativeExitError("未能建立退出保护请求，当前页面仍保留；可安全重试。");
            return;
          }
          acceptRequest(request, "close");
        })
        .catch(() => {
          beginInFlight = false;
          if (!disposed && listenerToken === expectedToken) {
            phase = "failed";
            showNativeExitError("建立退出保护请求失败，当前页面仍保留；可安全重试。");
          }
        });
    };
    const registerNativeExit = () => {
      if (disposed || phase === "registering" || phase === "ready") return;
      phase = "registering";
      setNativeExitError(null);
      void invoke<number>("register_gui_exit_draft_flush_listener", { windowLabel })
        .then((token) => {
          if (disposed) {
            void invoke("unregister_gui_exit_draft_flush_listener", { listenerToken: token });
            return;
          }
          listenerToken = token;
          phase = "ready";
          const queued = queuedExitRequest;
          queuedExitRequest = null;
          if (queued?.listenerToken === token) acceptRequest(queued, "exit");
          else startQueuedClose();
        })
        .catch(() => {
          if (!disposed) {
            phase = "failed";
            showNativeExitError("退出保护初始化失败，当前页面仍保留；可安全重试。");
          }
        });
    };
    const retryNativeExit = () => {
      if (disposed) return;
      if (cancellationRequest) {
        cancelNativeExit();
        return;
      }
      if (activeRequest) {
        confirmRequest(activeRequest);
        return;
      }
      if (phase === "failed" && listenerToken === null) registerNativeExit();
      else {
        phase = "ready";
        startQueuedClose();
      }
    };
    const cancelNativeExit = () => {
      const request = cancellationRequest ?? activeRequest;
      if (!request) return;
      cancellationRequest = request;
      closeQueued = false;
      invalidateProtectedLeave();
      setNativeExitPreparing(true);
      setNativeExitCancelling(true);
      setNativeExitError(null);
      void invoke<GuiExitCancellation>("cancel_gui_exit_draft_flush", request)
        .then((result) => {
          if (disposed || cancellationRequest !== request) return;
          if (retireWindowClose(result?.windowClose)) return;
          if (
            result?.cancelled === true &&
            Array.isArray(result.requestRevisions) &&
            result.requestRevisions.includes(request.requestRevision)
          ) {
            invalidateNativeExit(result.requestRevisions);
          } else {
            showNativeExitError("尚未确认取消退出（可能已通过最终确认）；输入保持锁定，请重试取消。");
          }
        })
        .catch(() => {
          if (disposed || cancellationRequest !== request) return;
          showNativeExitError("取消退出结果待确认；输入保持锁定，请用原请求重试取消。");
        });
    };
    const invalidateNativeExit = (revisions: number[]) => {
      if (!Array.isArray(revisions) || !revisions.every(Number.isSafeInteger)) return;
      revisions.forEach((revision) => invalidatedRevisions.add(revision));
      if (deferredExitRequest && revisions.includes(deferredExitRequest.requestRevision)) deferredExitRequest = null;
      if (!activeRequest || !revisions.includes(activeRequest.requestRevision)) return;
      const wasCancelling = cancellationRequest !== null;
      activeRequest = null;
      cancellationRequest = null;
      closeQueued = false;
      setNativeExitPreparing(false);
      setNativeExitCancelling(false);
      invalidateProtectedLeave();
      setNativeExitError(wasCancelling ? null : "退出请求已失效，当前页面仍保留；请重新关闭。");
      drainDeferredExit();
    };
    const cancelNativeExitForContentChange = () => {
      if (!activeRequest) return;
      cancelNativeExit();
    };
    const blockDuringFinalize = (event: Event) => {
      if (activeRequest?.phase !== "finalize" && !cancellationRequest) return;
      const target = event.target instanceof Element ? event.target : null;
      if (event instanceof KeyboardEvent && event.key === "Escape") {
        event.preventDefault();
        event.stopImmediatePropagation();
        cancelNativeExit();
        return;
      }
      if (target?.closest("[data-native-exit-control]")) return;
      event.preventDefault();
      event.stopImmediatePropagation();
    };
    void (async () => {
      retain(
        await listen<string>("business-runtime-shutdown-failed", ({ payload }) => {
          if (!disposed) setShutdownError(payload);
        }),
      );
      retain(
        await listen<GuiBootstrapFeedback>("business-runtime-bootstrap-feedback", ({ payload }) => {
          applyBootstrapFeedback(payload);
        }),
      );
      const handleExitRequest = (payload: GuiExitRequest) => {
        if (disposed || payload.listenerToken !== listenerToken) return;
        acceptRequest(payload, "exit");
      };
      retain(
        await listen<GuiExitRequest>("gui-exit-draft-flush-requested", ({ payload }) => {
          if (listenerToken === null) {
            queuedExitRequest ??= payload;
            return;
          }
          handleExitRequest(payload);
        }),
      );
      retain(
        await listen<number[]>("gui-exit-draft-flush-invalidated", ({ payload }) => invalidateNativeExit(payload)),
      );
      let appWindow: ReturnType<typeof getCurrentWindow>;
      try {
        appWindow = getCurrentWindow();
        windowLabel = appWindow.label;
      } catch {
        showNativeExitError("未能安装原生窗口关闭保护，请保留当前页面并重试。");
        return;
      }
      retain(
        await appWindow.onCloseRequested((event) => {
          event.preventDefault();
          closeQueued = true;
          startQueuedClose();
        }),
      );
      window.addEventListener("jisi:native-exit-draft-flush-cancelled", cancelNativeExit);
      window.addEventListener("jisi:leave-protection-content-changed", cancelNativeExitForContentChange);
      window.addEventListener("jisi:retry-native-exit-protection", retryNativeExit);
      ["beforeinput", "change", "click", "paste", "drop", "keydown"].forEach((name) =>
        document.addEventListener(name, blockDuringFinalize, true),
      );
      registerNativeExit();
      try {
        applyBootstrapFeedback(await invoke<GuiBootstrapFeedback>("gui_business_bootstrap_status"));
      } catch {
        // Event delivery still covers active failures; the status command exists to
        // close the setup-before-listener window, not to replace bootstrap errors.
      }
    })();
    return () => {
      disposed = true;
      unlisteners.splice(0).forEach((unlisten) => unlisten());
      window.removeEventListener("jisi:native-exit-draft-flush-cancelled", cancelNativeExit);
      window.removeEventListener("jisi:leave-protection-content-changed", cancelNativeExitForContentChange);
      window.removeEventListener("jisi:retry-native-exit-protection", retryNativeExit);
      ["beforeinput", "change", "click", "paste", "drop", "keydown"].forEach((name) =>
        document.removeEventListener(name, blockDuringFinalize, true),
      );
      const token = listenerToken;
      listenerToken = null;
      activeRequest = null;
      deferredExitRequest = null;
      cancellationRequest = null;
      if (token !== null) void invoke("unregister_gui_exit_draft_flush_listener", { listenerToken: token });
    };
  }, []);
  const navigate = (next: Page) => {
    const event = new CustomEvent("jisi:before-navigate", { cancelable: true, detail: { from: page, to: next } });
    if (window.dispatchEvent(event))
      requestProtectedLeave(() => {
        setOpenTarget(null);
        setPage(next);
      }, "navigate");
  };

  if (isCaptureWindow)
    return (
      <div className="capture-window-shell">
        {nativeExitPreparing ? (
          <div className="shutdown-error-banner capture-exit-feedback" role="status">
            <span>
              {nativeExitCancelling
                ? "正在确认取消退出；输入暂时锁定，确认取消后才可继续编辑。"
                : "正在完成最终退出确认；输入暂时锁定，按 Esc 或取消可请求取消退出。"}
            </span>
            <button
              data-native-exit-control
              type="button"
              onClick={() => window.dispatchEvent(new Event("jisi:native-exit-draft-flush-cancelled"))}
            >
              取消退出
            </button>
          </div>
        ) : null}
        {nativeExitError ? (
          <div className="shutdown-error-banner capture-exit-feedback" role="alert">
            <span>{nativeExitError}</span>
            <button
              data-native-exit-control
              type="button"
              onClick={() => window.dispatchEvent(new Event("jisi:retry-native-exit-protection"))}
            >
              {nativeExitCancelling ? "重试取消退出" : "重试退出保护"}
            </button>
          </div>
        ) : null}
        <CaptureWindowPage />
      </div>
    );

  return (
    <>
      <div className="app-shell" data-sidebar-collapsed={sidebarCollapsed}>
        {nativeExitPreparing ? (
          <div className="runtime-error-stack">
            <div className="shutdown-error-banner" role="status">
              <span>
                {nativeExitCancelling
                  ? "正在确认取消退出；输入暂时锁定，确认取消后才可继续编辑。"
                  : "正在完成最终退出确认；输入暂时锁定，按 Esc 或取消可请求取消退出。"}
              </span>
              <button
                data-native-exit-control
                type="button"
                onClick={() => window.dispatchEvent(new Event("jisi:native-exit-draft-flush-cancelled"))}
              >
                取消退出
              </button>
            </div>
          </div>
        ) : null}
        {bootstrapFeedback?.error || shutdownError || nativeExitError ? (
          <div className="runtime-error-stack">
            {bootstrapFeedback?.error ? (
              <div className="shutdown-error-banner" role="alert">
                <span>启动后的快捷键与自动备份尚未恢复（{bootstrapFeedback.error}）。工作台会自动重试。</span>
              </div>
            ) : null}
            {shutdownError ? (
              <div className="shutdown-error-banner" role="alert">
                <span>{shutdownError}</span>
                <button type="button" onClick={() => setShutdownError(null)}>
                  知道了
                </button>
              </div>
            ) : null}
            {nativeExitError ? (
              <div className="shutdown-error-banner" role="alert">
                <span>{nativeExitError}</span>
                <button
                  data-native-exit-control
                  type="button"
                  onClick={() => window.dispatchEvent(new Event("jisi:retry-native-exit-protection"))}
                >
                  {nativeExitCancelling ? "重试取消退出" : "重试退出保护"}
                </button>
              </div>
            ) : null}
          </div>
        ) : null}
        <aside className="app-sidebar">
          <div className="sidebar-brand">
            <strong className="brand-copy brand-name" title={workspace.name}>
              {workspace.name}
            </strong>
            <button
              type="button"
              className="sidebar-toggle"
              aria-expanded={!sidebarCollapsed}
              aria-label={sidebarCollapsed ? "展开侧栏" : "折叠侧栏"}
              title={sidebarCollapsed ? "展开侧栏" : "折叠侧栏"}
              onClick={() => setSidebarCollapsed((value) => !value)}
            >
              <span aria-hidden="true">{sidebarCollapsed ? "›" : "‹"}</span>
            </button>
          </div>
          <nav className="app-navigation" aria-label="工作台主导航">
            {navigationGroups.map(({ label, items }) => (
              <section className="navigation-group" key={label} aria-label={label}>
                {items.map((item) => (
                  <button
                    key={item.page}
                    type="button"
                    aria-current={
                      page === item.page || (item.page === "settings" && settingsSubpages.includes(page))
                        ? "page"
                        : undefined
                    }
                    aria-label={
                      item.page === "settings" && agentNeedsAttention ? "设置（有 AI 助手在等你允许连接）" : item.label
                    }
                    title={item.label}
                    onClick={() => navigate(item.page)}
                  >
                    <span className="navigation-icon" aria-hidden="true">
                      <svg viewBox="0 0 24 24" width="17" height="17">
                        <path d={navigationIcons[item.icon]} />
                      </svg>
                    </span>
                    <span className="navigation-label">{item.label}</span>
                    {item.page === "settings" && agentNeedsAttention ? (
                      <span className="navigation-attention" aria-hidden="true" />
                    ) : null}
                  </button>
                ))}
              </section>
            ))}
          </nav>
        </aside>
        <div className="app-content">
          {page === "tasks" ? (
            <ConnectedHomePage openTarget={openTarget} onTargetConsumed={consumeTarget} />
          ) : page === "ideas" ? (
            <IdeasPage onOpenTarget={navigateTarget} />
          ) : page === "trash" ? (
            <TrashPage />
          ) : page === "knowledge" ? (
            <KnowledgePage openTarget={openTarget} onTargetConsumed={consumeTarget} />
          ) : page === "settings" ? (
            <SettingsPage
              onOpenTaskTypes={() => requestProtectedLeave(() => setPage("task-types"), "navigate")}
              onAgentChanged={agentPairing.refresh}
            />
          ) : (
            <ClassificationManagementPage
              openTarget={openTarget}
              onTargetConsumed={consumeTarget}
              kind={page === "projects" ? "project" : page === "areas" ? "area" : "task_type"}
              showProjects={page === "projects"}
              onKindChange={(kind) => {
                setOpenTarget(null);
                setPage(kind === "project" ? "projects" : kind === "area" ? "areas" : "task-types");
              }}
            />
          )}
        </div>
      </div>
      <PairingPrompt requests={agentPairing.requests} onDecided={agentPairing.refresh} />
    </>
  );
}
