import { useLayoutEffect, useRef, useState } from "react";
import { createRoot } from "react-dom/client";
import sourceCss from "../../src/styles.css?inline";

const sealedCssUrl = "/qa-artifacts/LOCAL-20261008-delivery-qa-r1/dist/assets/index-CvA_jtj6.css";
const sealedCssSha256 = "4ff75f71c86566abda591cc19d0b3214cf5ecfd7055fafcb2976951bbf544dc6";

function rect(element: Element) {
  const value = element.getBoundingClientRect();
  return {
    left: value.left,
    right: value.right,
    top: value.top,
    bottom: value.bottom,
    width: value.width,
    height: value.height,
  };
}

function Harness() {
  const [result, setResult] = useState("pending");
  const [collapsed, setCollapsed] = useState(false);
  const [cssMode, setCssMode] = useState<"source" | "sealed">(
    new URLSearchParams(location.search).get("css") === "sealed" ? "sealed" : "source",
  );
  const [cssReady, setCssReady] = useState(cssMode === "source");
  const sampleSequence = useRef(0);
  useLayoutEffect(() => {
    let frame = 0;
    let previous = "";
    let equalFrames = 0;
    let attempts = 0;
    const measure = () => {
      const shell = document.querySelector(".app-shell")!;
      const sidebar = document.querySelector(".app-sidebar")!;
      const content = document.querySelector(".app-content")!;
      const panel = document.querySelector(".detail-panel")!;
      const save = document.querySelector<HTMLButtonElement>(".field-save-button")!;
      const style = (element: Element) => {
        const value = getComputedStyle(element);
        return {
          sidebarVariable: value.getPropertyValue("--sidebar-width").trim(),
          gridTemplateColumns: value.gridTemplateColumns,
          width: value.width,
          minWidth: value.minWidth,
          position: value.position,
          left: value.left,
          right: value.right,
          transform: value.transform,
          boxSizing: value.boxSizing,
          overflowX: value.overflowX,
          zIndex: value.zIndex,
          transitionProperty: value.transitionProperty,
          transitionDuration: value.transitionDuration,
          transitionTimingFunction: value.transitionTimingFunction,
        };
      };
      const hit = (element: Element) => {
        const box = element.getBoundingClientRect();
        const points = [
          [box.left + box.width / 2, box.top + box.height / 2],
          [box.left + 2, box.top + 2],
          [box.right - 2, box.top + 2],
          [box.left + 2, box.bottom - 2],
          [box.right - 2, box.bottom - 2],
        ];
        return points.map(([x, y]) => {
          const target = document.elementFromPoint(x, y);
          return {
            x,
            y,
            inViewport: x >= 0 && y >= 0 && x < innerWidth && y < innerHeight,
            hit: target === element || (target !== null && element.contains(target)),
            target: target ? { tag: target.tagName, className: target.className } : null,
          };
        });
      };
      const title = document.querySelector(".panel-header h2")!;
      const field = document.querySelector("#layout-title-field")!;
      const snapshot = {
        cssMode,
        cssReady,
        cssUrl: cssMode === "sealed" ? sealedCssUrl : "source styles.css?inline",
        sealedCssSha256: cssMode === "sealed" ? sealedCssSha256 : null,
        sidebarCollapsedAttribute: shell.getAttribute("data-sidebar-collapsed"),
        viewport: {
          innerWidth,
          innerHeight,
          clientWidth: document.documentElement.clientWidth,
          scrollWidth: document.documentElement.scrollWidth,
          devicePixelRatio,
        },
        media: {
          compact900: matchMedia("(max-width: 900px)").matches,
          narrow800: matchMedia("(max-width: 800px)").matches,
        },
        shell: rect(shell),
        sidebar: rect(sidebar),
        content: rect(content),
        panel: rect(panel),
        title: rect(title),
        field: rect(field),
        save: rect(save),
        shellStyle: style(shell),
        sidebarStyle: style(sidebar),
        panelStyle: style(panel),
        contentStyle: style(content),
        hits: { title: hit(title), field: hit(field), save: hit(save) },
      };
      const encoded = JSON.stringify(snapshot);
      equalFrames = encoded === previous ? equalFrames + 1 : 0;
      previous = encoded;
      attempts += 1;
      const stable = cssReady && equalFrames >= 3;
      if (stable || attempts >= 120) {
        setResult(JSON.stringify({ sequence: sampleSequence.current, stable, attempts, ...snapshot }, null, 2));
      } else {
        frame = requestAnimationFrame(measure);
      }
    };
    const schedule = () => {
      cancelAnimationFrame(frame);
      sampleSequence.current += 1;
      previous = "";
      equalFrames = 0;
      attempts = 0;
      setResult("pending stable layout sample");
      frame = requestAnimationFrame(measure);
    };
    schedule();
    window.addEventListener("resize", schedule);
    return () => {
      cancelAnimationFrame(frame);
      window.removeEventListener("resize", schedule);
    };
  }, [collapsed, cssMode, cssReady]);

  return (
    <>
      {cssMode === "source" ? (
        <style>{sourceCss}</style>
      ) : (
        <link
          rel="stylesheet"
          href={sealedCssUrl}
          onLoad={() => setCssReady(true)}
          onError={() => {
            setCssReady(false);
            setResult("sealed stylesheet load failed; not a layout PASS");
          }}
        />
      )}
      <div className="app-shell" data-sidebar-collapsed={collapsed}>
        <aside className="app-sidebar">
          <div className="sidebar-brand">
            <span className="brand-mark">S</span>
            <span className="brand-copy">布局诊断</span>
            <button
              className="sidebar-toggle"
              type="button"
              aria-expanded={!collapsed}
              aria-label={collapsed ? "展开侧栏" : "折叠侧栏"}
              onClick={() => setCollapsed((value) => !value)}
            >
              {collapsed ? "›" : "‹"}
            </button>
          </div>
          <nav className="app-navigation">
            <section className="navigation-group">
              <p>诊断导航</p>
              <button type="button">
                <span className="navigation-icon">T</span>
                <span className="navigation-label">合成任务</span>
              </button>
            </section>
          </nav>
        </aside>
        <main className="app-content">
          <section className="page-shell" />
          <aside className="detail-panel">
            <div className="panel-header">
              <div>
                <p>TASK DETAIL</p>
                <h2>任务详情布局诊断</h2>
              </div>
            </div>
            <section className="panel-section">
              <div className="form-grid">
                <label className="field-wide">
                  标题
                  <input id="layout-title-field" defaultValue="仅合成布局，无业务调用" />
                </label>
              </div>
              <p className="save-notice save-state-clean">无更改</p>
              <div className="panel-actions compact">
                <button className="primary-action field-save-button" data-save-state="clean" disabled>
                  ✓ 已保存
                </button>
              </div>
            </section>
          </aside>
        </main>
      </div>
      <section
        style={{
          position: "fixed",
          zIndex: 2000,
          right: 8,
          bottom: 8,
          width: "min(560px, calc(100vw - 16px))",
          maxHeight: "25vh",
          overflow: "auto",
          background: "white",
          border: "1px solid #777",
          padding: 8,
        }}
        aria-label="布局诊断输出"
      >
        <button
          type="button"
          onClick={() => {
            setCssMode("source");
            setCssReady(true);
          }}
        >
          源码 CSS
        </button>
        <button
          type="button"
          onClick={() => {
            setCssMode("sealed");
            setCssReady(cssMode === "sealed" && cssReady);
          }}
        >
          sealed r1 CSS
        </button>
        <pre>
          <output id="layout-result">{result}</output>
        </pre>
      </section>
    </>
  );
}

createRoot(document.getElementById("root")!).render(<Harness />);
