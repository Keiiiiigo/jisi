/**
 * 配色小样用的预览开关（只在 settings-preview.html 里生效，不进正式代码）：
 * - icons=line：侧栏符号换成线条图标；
 * - date=1：待办标题上方加日期；
 * - capture=1：截图时关掉过渡动画；
 * - layout=c（配合 theme=indigo）：靛青侧栏 + 首页靛青横幅（11-17 靛青版重做在现在的界面上）；
 *   side=mid / light 把侧栏调浅；
 * - theme=sky：同上，换成天蓝；配 layout=c、side=light|mid；
 * - theme=indigo：把现在所有绿色按同样的深浅换成靛青（见 theme-indigo.css，由脚本从 styles.css 生成）。
 */
const params = new URLSearchParams(location.search);

const lineIcons: Record<string, string> = {
  待办: "M9 11l3 3L22 4 M21 12v7a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h11",
  想法收件箱:
    "M9 18h6 M10 22h4 M15.09 14c.18-.98.65-1.74 1.41-2.5A4.65 4.65 0 0 0 18 8 6 6 0 0 0 6 8c0 1 .23 2.23 1.5 3.5A4.61 4.61 0 0 1 8.91 14",
  知识库: "M2 3h6a4 4 0 0 1 4 4v14a3 3 0 0 0-3-3H2z M22 3h-6a4 4 0 0 0-4 4v14a3 3 0 0 1 3-3h7z",
  回收站: "M3 6h18 M19 6v14a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2V6 M8 6V4a2 2 0 0 1 2-2h4a2 2 0 0 1 2 2v2",
  设置: "M12 15a3 3 0 1 0 0-6 3 3 0 0 0 0 6z M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 1 1-4 0v-.09A1.65 1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06A1.65 1.65 0 0 0 4.68 15a1.65 1.65 0 0 0-1.51-1H3a2 2 0 1 1 0-4h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06A1.65 1.65 0 0 0 9 4.68a1.65 1.65 0 0 0 1-1.51V3a2 2 0 1 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06A1.65 1.65 0 0 0 19.4 9a1.65 1.65 0 0 0 1.51 1H21a2 2 0 1 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1z",
};

/** layout=c 的侧栏深浅：side=mid 中等靛青，side=light 浅靛青（深色字）。不写就是 11-17 的深靛青。 */
const sideShades: Record<string, string> = {
  mid: `
.app-sidebar{background:#3b4d74;color:#dde3ee}
.app-navigation button{color:#dde3ee}
.app-navigation button[aria-current="page"]{background:rgb(255 255 255/16%);color:#fff}
.app-navigation button[aria-current="page"]::before{background:#c3d3f0}`,
  light: `
.app-sidebar{background:#e3e8f1;color:#3a4660;border-right:1px solid #d3dbe8}
.app-sidebar .sidebar-brand{border-bottom-color:#d3dbe8}
.app-sidebar .brand-name{color:#1e2a40}
.app-sidebar .sidebar-toggle{border-color:#c9d2e2;color:#56637a}
.app-sidebar .sidebar-toggle:hover{color:#1e2a40;border-color:#9fb0cc}
.app-navigation button{color:#3a4660}
.app-navigation button:hover{color:#1e2a40;background:rgb(55 84 138/7%)}
.app-navigation button[aria-current="page"]{background:#d0dbee;color:#1e3661}
.app-navigation button[aria-current="page"]::before{background:#37548a}`,
};

/** datepos=right|sidebar|top：日期放哪（配合 h1=32 把「待办」恢复成 32px）。只在预览里移动现有的 .home-date。 */
function placeDate() {
  const pos = params.get("datepos");
  const date = document.querySelector<HTMLElement>(".home-hero .home-date");
  if (params.get("h1") === "32") {
    const h1 = document.querySelector<HTMLElement>(".home-hero h1");
    if (h1) h1.style.fontSize = "32px";
  }
  if (!pos || !date || date.dataset.placed) return;
  date.dataset.placed = "1";
  if (pos === "top") {
    date.style.cssText = "font-size:16px;font-weight:650;color:#4f4b45;margin:0 0 6px";
  } else if (pos === "right") {
    const button = document.querySelector(".home-hero .new-task-button");
    date.style.cssText =
      "width:auto;margin:0 18px 0 auto;font-size:16px;font-weight:650;color:#4f4b45;white-space:nowrap;align-self:center";
    button?.before(date);
    (button as HTMLElement | null)?.style.setProperty("margin-left", "0");
  } else if (pos === "sidebar") {
    const name = document.querySelector(".sidebar-brand .brand-name");
    const wrap = document.createElement("div");
    wrap.style.cssText = "display:grid;gap:3px;min-width:0";
    name?.before(wrap);
    if (name) wrap.append(name);
    date.style.cssText = "margin:0;font-size:13px;font-weight:600;color:#68645d;white-space:nowrap";
    wrap.append(date);
  }
}

function apply() {
  placeDate();
  if (params.get("icons") === "line") {
    document.querySelectorAll<HTMLButtonElement>(".navigation-group button[title]").forEach((button) => {
      const icon = button.querySelector(".navigation-icon");
      const path = lineIcons[button.title];
      if (!icon || !path || icon.querySelector("svg")) return;
      icon.innerHTML = `<svg viewBox="0 0 24 24" width="17" height="17" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="${path}"/></svg>`;
    });
  }
  if (params.get("date") === "1") {
    const block = document.querySelector(".page-shell .hero .title-block");
    if (block && !block.querySelector(".preview-date, .home-date")) {
      const date = document.createElement("p");
      date.className = "preview-date";
      const today = new Date();
      date.textContent = `${today.getMonth() + 1} 月 ${today.getDate()} 日 · 星期${"日一二三四五六"[today.getDay()]}`;
      date.style.cssText = "margin:0 0 2px;font-size:12px;color:#86827a;letter-spacing:.02em;width:100%";
      block.prepend(date);
    }
  }
}

// capture=1：截图用，关掉过渡动画，免得无头浏览器拍到颜色变到一半。
if (params.get("capture") === "1") {
  const style = document.createElement("style");
  style.textContent = "*,*::before,*::after{transition:none!important;animation:none!important}";
  document.head.append(style);
}
/** theme=sky + layout=c：C 的布局换成天蓝（横幅、输入条、侧栏）。 */
const skyLayout = `
.home-hero{background:linear-gradient(115deg,#d4e8f7 0%,#e4eaee 55%,#ede7db 100%)}
.home-hero h1,.home-hero .summary,.home-hero .summary strong{color:#173247}
.home-hero .preview-date{color:#5b7488!important}
.home-capture-row .capture-kind button[aria-pressed="true"]{background:#2a77ad}`;
const skySide: Record<string, string> = {
  light: `
.app-sidebar{background:#e2eef8;color:#33495c;border-right:1px solid #cfe0ee}
.app-sidebar .sidebar-brand{border-bottom-color:#cfe0ee}
.app-sidebar .brand-name{color:#173247}
.app-sidebar .sidebar-toggle{border-color:#c3d7e8;color:#4f6a80;background:transparent}
.app-navigation button{color:#33495c}
.app-navigation button:hover{color:#173247;background:rgb(42 119 173/8%)}
.app-navigation button[aria-current="page"]{background:#cbe2f3;color:#174d75}
.app-navigation button[aria-current="page"]::before{background:#2a77ad}`,
  mid: `
.app-sidebar{background:#3f7fae;color:#e6f1fa;border-right:0}
.app-sidebar .sidebar-brand{border-bottom-color:rgb(255 255 255/12%)}
.app-sidebar .brand-name{color:#fff}
.app-sidebar .sidebar-toggle{border-color:rgb(255 255 255/22%);color:#e6f1fa;background:transparent}
.app-navigation button{color:#e6f1fa}
.app-navigation button:hover{color:#fff;background:rgb(255 255 255/10%)}
.app-navigation button[aria-current="page"]{background:rgb(255 255 255/18%);color:#fff}
.app-navigation button[aria-current="page"]::before{background:#fff}`,
};
const addStyle = (text: string) => {
  const style = document.createElement("style");
  style.textContent = text;
  document.head.append(style);
};
if (params.get("theme") === "sky") {
  void import("./theme-sky.css").then(() => {
    if (params.get("layout") !== "c") return;
    void import("./theme-indigo-c.css").then(() =>
      addStyle(skyLayout + (skySide[params.get("side") ?? "light"] ?? "")),
    );
  });
}
if (params.get("theme") === "indigo") {
  void import("./theme-indigo.css").then(() => {
    if (params.get("layout") === "c")
      void import("./theme-indigo-c.css").then(() => {
        const side = sideShades[params.get("side") ?? ""];
        if (!side) return;
        const style = document.createElement("style");
        style.textContent = side;
        document.head.append(style);
      });
  });
}
new MutationObserver(apply).observe(document.documentElement, { childList: true, subtree: true });
apply();

export {};
