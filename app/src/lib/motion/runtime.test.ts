import { afterEach, expect, it, vi } from "vitest";
import { installMotion, prepareGhost } from "./runtime";
import { motionAllowed } from "./tokens";

afterEach(() => {
  vi.restoreAllMocks();
  document.body.innerHTML = "";
});

it("测试环境（jsdom）里脚本动效整体关闭，DOM 行为和没有动效时一样", () => {
  expect(motionAllowed()).toBe(false);
  const observe = vi.spyOn(MutationObserver.prototype, "observe");
  const uninstall = installMotion();
  expect(observe).not.toHaveBeenCalled();
  const panel = document.createElement("aside");
  panel.className = "detail-panel";
  document.body.append(panel);
  panel.remove();
  expect(document.querySelector(".detail-panel")).toBeNull();
  uninstall();
});

it("真实浏览器里按系统「减少动态效果」开关，设置改了立即生效", () => {
  vi.spyOn(navigator, "userAgent", "get").mockReturnValue("Mozilla/5.0 AppleWebKit");
  const animate = Element.prototype.animate;
  Element.prototype.animate = (() => undefined) as never;
  let reduce = false;
  vi.stubGlobal("matchMedia", (query: string) => ({ matches: query.includes("reduce") && reduce }));
  try {
    expect(motionAllowed()).toBe(true);
    reduce = true;
    expect(motionAllowed()).toBe(false);
  } finally {
    Element.prototype.animate = animate;
    vi.unstubAllGlobals();
  }
});

it("离场残影不可交互、读屏不可见，也不会和新界面撞 id、name 或 label", () => {
  const panel = document.createElement("aside");
  panel.id = "panel";
  panel.innerHTML = `
    <label for="title">标题</label><input id="title" name="title" />
    <input type="radio" name="status" checked />
    <p aria-describedby="hint" id="hint">提示</p>`;
  prepareGhost(panel);
  expect(panel.hasAttribute("inert")).toBe(true);
  expect(panel.getAttribute("aria-hidden")).toBe("true");
  expect(panel.classList.contains("motion-ghost")).toBe(true);
  expect(panel.querySelectorAll("[id], [name], [for]")).toHaveLength(0);
  expect(panel.id).toBe("");
});
