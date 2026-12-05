import { expect, it } from "vitest";
import "../../styles.css";

// Vitest injects styles.css into the test document (see `test.css` in vite.config.ts).
const source = [...document.querySelectorAll("style")].map((style) => style.textContent ?? "").join("\n");
const css = source.replace(/\/\*[\s\S]*?\*\//g, "");

it("styles.css 的时长和曲线只出自顶部的动效变量，没有散落的裸值", () => {
  const offenders = css
    .split("\n")
    .map((line, index) => ({ line: line.trim(), number: index + 1 }))
    .filter(
      ({ line }) =>
        /^(transition|animation)/.test(line) ||
        /^\s*(opacity|visibility|transform|height|margin|padding|background-color|border-color|color|text-decoration-color|outline-color|width|grid-template-columns)\s/.test(
          line,
        ),
    )
    .filter(({ line }) => !line.startsWith("--"))
    .filter(({ line }) =>
      /\b(?!0s\b)\d+(\.\d+)?m?s\b|cubic-bezier|linear\(|\bease(-in|-out|-in-out)?\b/.test(
        line.replace(/var\(--[\w-]+\)/g, ""),
      ),
    );
  expect(offenders).toEqual([]);
});

it("「减少动态效果」把所有位移、缩放归零", () => {
  const reduced = css.slice(css.indexOf("@media (prefers-reduced-motion: reduce)"));
  for (const token of [
    "--move-xs: 0px",
    "--move-sm: 0px",
    "--panel-from: 0%",
    "--scale-toast: 1",
    "--scale-preview: 1",
    "--scale-pop: 1",
    "--dur-geometry: 0ms",
    "--press-scale: 1",
  ])
    expect(reduced).toContain(token);
});
