import { act, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import "../../src/styles.css";
import { trashUndoMs, useTrashUndo, type RestoreRoot, type TrashedRoot } from "../../src/features/trash/trash-undo";

const root: TrashedRoot = {
  rootKind: "task",
  id: "t1",
  title: "一个很长很长很长的任务标题用来测试省略",
  trashedVersion: 3,
};

function Harness({ restore }: { restore: RestoreRoot }) {
  const undo = useTrashUndo({ storeGeneration: "g", restore });
  return (
    <>
      <button type="button" onClick={() => undo.show(root)}>
        移入
      </button>
      {undo.toast}
    </>
  );
}

beforeEach(() => vi.useFakeTimers());
afterEach(() => vi.useRealTimers());

it("本地撤销很快完成时不闪「正在撤销…」，直接显示结果", async () => {
  let resolve!: (value: { outcome: string }) => void;
  const restore = vi.fn(() => new Promise<{ outcome: string }>((done) => (resolve = done)));
  render(<Harness restore={restore} />);
  fireEvent.click(screen.getByRole("button", { name: "移入" }));
  const toast = screen.getByRole("status", { name: "回收站提示" });
  expect(toast).toHaveTextContent(`「${root.title}」已移入回收站`);
  fireEvent.click(screen.getByRole("button", { name: "撤销" }));
  expect(screen.getByRole("button", { name: "撤销" })).toBeDisabled();
  await act(async () => vi.advanceTimersByTime(150));
  expect(toast).not.toHaveTextContent("正在撤销…");
  await act(async () => resolve({ outcome: "committed" }));
  expect(screen.getByRole("status", { name: "回收站提示" })).toHaveTextContent(`已恢复「${root.title}」`);
});

it("撤销超过 200ms 才显示「正在撤销…」", async () => {
  let resolve!: (value: { outcome: string }) => void;
  const restore = vi.fn(() => new Promise<{ outcome: string }>((done) => (resolve = done)));
  render(<Harness restore={restore} />);
  fireEvent.click(screen.getByRole("button", { name: "移入" }));
  fireEvent.click(screen.getByRole("button", { name: "撤销" }));
  await act(async () => vi.advanceTimersByTime(199));
  expect(screen.getByRole("status", { name: "回收站提示" })).not.toHaveTextContent("正在撤销…");
  await act(async () => vi.advanceTimersByTime(1));
  expect(screen.getByRole("status", { name: "回收站提示" })).toHaveTextContent("正在撤销…");
  await act(async () => resolve({ outcome: "committed" }));
  expect(screen.getByRole("status", { name: "回收站提示" })).toHaveTextContent(`已恢复「${root.title}」`);
});

it("鼠标停在提示条上时不会自动消失，移开后按剩余时间消失", async () => {
  render(<Harness restore={vi.fn()} />);
  fireEvent.click(screen.getByRole("button", { name: "移入" }));
  const toast = screen.getByRole("status", { name: "回收站提示" });
  await act(async () => vi.advanceTimersByTime(trashUndoMs - 1000));
  fireEvent.mouseEnter(toast);
  await act(async () => vi.advanceTimersByTime(30_000));
  expect(screen.getByRole("status", { name: "回收站提示" })).toBeInTheDocument();
  fireEvent.mouseLeave(toast);
  await act(async () => vi.advanceTimersByTime(1000));
  expect(screen.queryByRole("status", { name: "回收站提示" })).not.toBeInTheDocument();
});

it("标题放在单独的省略区里，「撤销」按钮始终完整", () => {
  render(<Harness restore={vi.fn()} />);
  fireEvent.click(screen.getByRole("button", { name: "移入" }));
  const title = screen.getByText(root.title);
  expect(title).toHaveClass("toast-title");
  expect(getComputedStyle(title).textOverflow).toBe("ellipsis");
  expect(screen.getByRole("button", { name: "撤销" })).toBeVisible();
});
