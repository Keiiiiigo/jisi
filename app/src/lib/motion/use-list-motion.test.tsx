import { act, render } from "@testing-library/react";
import { useRef } from "react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { enableMotionEnvironment } from "./motion-test-env";
import { useListMotion } from "./use-list-motion";

let env: ReturnType<typeof enableMotionEnvironment>;
const rowHeight = 58;

beforeEach(() => {
  env = enableMotionEnvironment();
  // Rows sit one under another in DOM order; ghosts report where their translate puts them.
  vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (this: HTMLElement) {
    const key = this.dataset.motionKey;
    if (!key || this.classList.contains("motion-ghost") || !this.isConnected) {
      return { top: 0, left: 0, width: 600, height: rowHeight, right: 600, bottom: rowHeight } as DOMRect;
    }
    const rows = [...this.parentElement!.querySelectorAll("[data-motion-key]:not(.motion-ghost)")];
    const top = rows.indexOf(this) * rowHeight;
    return { top, left: 0, width: 600, height: rowHeight, right: 600, bottom: top + rowHeight } as DOMRect;
  });
});
afterEach(() => env.restore());

function List({ keys, context = "", linger = false }: { keys: string[]; context?: string; linger?: boolean }) {
  const host = useRef<HTMLDivElement | null>(null);
  useListMotion(host, keys.join(","), { context, linger });
  return (
    <div ref={host} data-motion-list="">
      {keys.map((key) => (
        <div key={key} data-motion-key={key} id={`row-${key}`}>
          {key}
        </div>
      ))}
    </div>
  );
}

const ghosts = (container: HTMLElement) =>
  [...container.querySelectorAll(".motion-ghost")].map((node) => node.textContent);

it("删掉一行：它原地淡出（残影不可交互），下面的行从旧位置滑上来", () => {
  const view = render(<List keys={["a", "b", "c"]} />);
  view.rerender(<List keys={["a", "c"]} />);
  expect(ghosts(view.container)).toEqual(["b"]);
  const ghost = view.container.querySelector(".motion-ghost")!;
  expect(ghost).toHaveAttribute("inert");
  expect(ghost.id).toBe("");
  const c = view.container.querySelector<HTMLElement>('[data-motion-key="c"]:not(.motion-ghost)')!;
  const slide = env.animationsOf(c)[0];
  expect(slide.effect.getKeyframes()[0].translate).toBe(`0px ${rowHeight}px`);
  env.animationsOf(ghost)[0].finish();
  expect(ghosts(view.container)).toEqual([]);
});

it("完成后停顿：离场和让位都等 --dur-dwell 再开始", () => {
  const view = render(<List keys={["a", "b", "c"]} linger />);
  view.rerender(<List keys={["a", "c"]} linger />);
  const ghost = view.container.querySelector(".motion-ghost")!;
  const options = env.animate.mock.calls.map((call) => call[1] as KeyframeAnimationOptions);
  expect(options.every((option) => option.delay === 420)).toBe(true);
  expect(ghost).toBeTruthy();
});

it("撤销让同一行马上回来：它的残影立即移除，不会新旧两行叠在一起", () => {
  const view = render(<List keys={["a", "b", "c"]} />);
  view.rerender(<List keys={["a", "c"]} />);
  expect(ghosts(view.container)).toEqual(["b"]);
  view.rerender(<List keys={["a", "b", "c"]} />);
  expect(ghosts(view.container)).toEqual([]);
  expect(view.container.querySelectorAll('[data-motion-key="b"]')).toHaveLength(1);
});

it("换筛选或搜索：不演重排，已有残影立即清掉", () => {
  const view = render(<List keys={["a", "b", "c"]} context="全部" />);
  view.rerender(<List keys={["a", "c"]} context="全部" />);
  expect(ghosts(view.container)).toEqual(["b"]);
  env.animate.mockClear();
  view.rerender(<List keys={["c"]} context="写作" />);
  expect(ghosts(view.container)).toEqual([]);
  expect(env.animate).not.toHaveBeenCalled();
});

it("连续删两行：上一轮的位移先取消，残影按 key 各自独立", () => {
  const view = render(<List keys={["a", "b", "c", "d"]} />);
  view.rerender(<List keys={["a", "c", "d"]} />);
  view.rerender(<List keys={["a", "d"]} />);
  expect(ghosts(view.container).sort()).toEqual(["b", "c"]);
  const c = view.container.querySelector('.motion-ghost[data-motion-key="c"]')!;
  expect(env.animationsOf(c).filter((animation) => animation.id === "motion-list")).toHaveLength(0);
});

it("卸载列表时残影一并清掉", () => {
  const view = render(<List keys={["a", "b"]} />);
  view.rerender(<List keys={["a"]} />);
  const container = view.container;
  const ghost = container.querySelector(".motion-ghost")!;
  act(() => view.unmount());
  expect(ghost.isConnected).toBe(false);
});

it("「减少动态效果」下不演，也不留残影", () => {
  env.setReduce(true);
  const view = render(<List keys={["a", "b", "c"]} />);
  view.rerender(<List keys={["a", "c"]} />);
  expect(ghosts(view.container)).toEqual([]);
  expect(env.animate).not.toHaveBeenCalled();
});
