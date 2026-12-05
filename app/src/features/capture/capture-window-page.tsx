import { useEffect, useState } from "react";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { requestProtectedLeave } from "../editing/leave-protection";
import { tauriWorkbenchClient } from "../home/workbench-client";
import { QuickCapture } from "./quick-capture";
export function CaptureWindowPage() {
  const [store, setStore] = useState("");
  useEffect(() => {
    void tauriWorkbenchClient.bootstrap("project", "priority").then((x) => setStore(x.storeGeneration));
    const escape = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        requestProtectedLeave(() => {
          void getCurrentWindow().hide();
        }, "close");
      }
    };
    window.addEventListener("keydown", escape);
    return () => window.removeEventListener("keydown", escape);
  }, []);
  return (
    <main className="capture-window">
      <p>快速记录</p>
      {store ? (
        <QuickCapture
          storeGeneration={store}
          compact
          onCommitted={(remaining) => {
            if (!remaining) void getCurrentWindow().hide();
          }}
        />
      ) : (
        <span>正在连接本地工作台…</span>
      )}
    </main>
  );
}
