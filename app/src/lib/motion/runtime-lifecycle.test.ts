import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { enableMotionEnvironment, flushMutations } from "./motion-test-env";
import { installMotion } from "./runtime";

let env: ReturnType<typeof enableMotionEnvironment>;
let uninstall: () => void;
let clock = 0;

beforeEach(() => {
  env = enableMotionEnvironment();
  clock = 0;
  vi.spyOn(performance, "now").mockImplementation(() => clock);
  uninstall = installMotion();
});
afterEach(() => {
  uninstall();
  env.restore();
  document.body.innerHTML = "";
});

function panel(id: string) {
  const element = document.createElement("aside");
  element.className = "detail-panel";
  element.innerHTML = `<input id="${id}" name="title" />`;
  return element;
}

it("关闭详情面板：同一个节点放回原父元素播完离场，播完即删除，且不可交互", async () => {
  const host = document.createElement("main");
  document.body.append(host);
  const open = panel("title-a");
  host.append(open);
  await flushMutations();
  clock = 1000;
  open.remove();
  await flushMutations();
  const ghost = host.querySelector<HTMLElement>(".detail-panel.motion-ghost");
  expect(ghost).toBe(open);
  expect(ghost).toHaveAttribute("inert");
  expect(ghost).toHaveAttribute("aria-hidden", "true");
  expect(ghost!.querySelector("[id], [name]")).toBeNull();
  env.animationsOf(ghost!)[0].finish();
  expect(host.querySelector(".detail-panel")).toBeNull();
});

it("A→B 原地切换：不留残影，新面板也不重播滑入", async () => {
  const host = document.createElement("main");
  document.body.append(host);
  const first = panel("a");
  host.append(first);
  await flushMutations();
  clock = 1000;
  const second = panel("b");
  const entrance = { finish: vi.fn() };
  second.getAnimations = () => [entrance as unknown as Animation];
  first.replaceWith(second);
  await flushMutations();
  expect(host.querySelectorAll(".motion-ghost")).toHaveLength(0);
  expect(entrance.finish).toHaveBeenCalled();
});

it("离场途中又打开：旧残影立即移除，不会两块面板叠在一起", async () => {
  const host = document.createElement("main");
  document.body.append(host);
  const first = panel("a");
  host.append(first);
  await flushMutations();
  clock = 1000;
  first.remove();
  await flushMutations();
  expect(host.querySelectorAll(".motion-ghost")).toHaveLength(1);
  host.append(panel("b"));
  await flushMutations();
  expect(host.querySelectorAll(".detail-panel")).toHaveLength(1);
  expect(host.querySelector(".motion-ghost")).toBeNull();
});

it("动画进行中打开「减少动态效果」：残影立即清掉，之后的关闭直接消失", async () => {
  const host = document.createElement("main");
  document.body.append(host);
  const first = panel("a");
  host.append(first);
  await flushMutations();
  clock = 1000;
  first.remove();
  await flushMutations();
  expect(host.querySelector(".motion-ghost")).not.toBeNull();
  env.setReduce(true);
  expect(host.querySelector(".motion-ghost")).toBeNull();
  const second = panel("b");
  host.append(second);
  await flushMutations();
  second.remove();
  await flushMutations();
  expect(host.querySelector(".detail-panel")).toBeNull();
});

it("打开「减少动态效果」只收尾动效模块自己的动画，不动别的动画，遇到无限动画也不中断", async () => {
  const foreign = { id: "business", finish: vi.fn() };
  const endless = {
    id: "motion-endless",
    finish: vi.fn(() => {
      throw new DOMException("endless", "InvalidStateError");
    }),
  };
  const mine = { id: "motion-list", finish: vi.fn() };
  Object.defineProperty(document, "getAnimations", {
    configurable: true,
    writable: true,
    value: () => [foreign, endless, mine],
  });
  env.setReduce(true);
  expect(foreign.finish).not.toHaveBeenCalled();
  expect(endless.finish).toHaveBeenCalled();
  expect(mine.finish).toHaveBeenCalled();
});
