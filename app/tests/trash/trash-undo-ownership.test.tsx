import { act, fireEvent, render, screen } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { useTrashUndo, type RestoreRoot, type TrashedRoot } from "../../src/features/trash/trash-undo";

const first: TrashedRoot = { rootKind: "idea", id: "a", title: "想法 A", trashedVersion: 2 };
const second: TrashedRoot = { rootKind: "idea", id: "b", title: "想法 B", trashedVersion: 5 };

function Harness({ restore, onRestored }: { restore: RestoreRoot; onRestored: () => void }) {
  const undo = useTrashUndo({ storeGeneration: "g", restore, onRestored });
  return (
    <>
      <button type="button" onClick={() => undo.show(first)}>
        移入 A
      </button>
      <button type="button" onClick={() => undo.show(second)}>
        移入 B
      </button>
      {undo.toast}
    </>
  );
}

it("撤销 A 进行中又移入 B：B 的撤销机会保留，A 的迟到结果只刷新列表、不覆盖 B", async () => {
  let finish!: (value: { outcome: string }) => void;
  const restore = vi.fn(() => new Promise<{ outcome: string }>((resolve) => (finish = resolve)));
  const onRestored = vi.fn();
  render(<Harness restore={restore} onRestored={onRestored} />);
  fireEvent.click(screen.getByRole("button", { name: "移入 A" }));
  fireEvent.click(screen.getByRole("button", { name: "撤销" }));
  fireEvent.click(screen.getByRole("button", { name: "移入 B" }));
  const toast = screen.getByRole("status", { name: "回收站提示" });
  expect(toast).toHaveTextContent("想法 B");
  expect(screen.getByRole("button", { name: "撤销" })).toBeEnabled();
  await act(async () => finish({ outcome: "committed" }));
  expect(onRestored).toHaveBeenCalledTimes(1);
  expect(screen.getByRole("status", { name: "回收站提示" })).toHaveTextContent("想法 B");
  expect(screen.getByRole("status", { name: "回收站提示" })).not.toHaveTextContent("想法 A");
});

it("撤销用的是页面最新的刷新回调（筛选变了也按新筛选刷新）", async () => {
  let finish!: (value: { outcome: string }) => void;
  const restore = vi.fn(() => new Promise<{ outcome: string }>((resolve) => (finish = resolve)));
  const stale = vi.fn();
  const fresh = vi.fn();
  const view = render(<Harness restore={restore} onRestored={stale} />);
  fireEvent.click(screen.getByRole("button", { name: "移入 A" }));
  fireEvent.click(screen.getByRole("button", { name: "撤销" }));
  view.rerender(<Harness restore={restore} onRestored={fresh} />);
  await act(async () => finish({ outcome: "committed" }));
  expect(fresh).toHaveBeenCalledTimes(1);
  expect(stale).not.toHaveBeenCalled();
});

it("撤销结果不明且列表刷新也失败：不说「列表已刷新」", async () => {
  const restore = vi.fn(async () => Promise.reject(new Error("lost")));
  const onRestored = vi.fn(async () => Promise.reject(new Error("offline")));
  render(<Harness restore={restore} onRestored={onRestored} />);
  fireEvent.click(screen.getByRole("button", { name: "移入 A" }));
  await act(async () => fireEvent.click(screen.getByRole("button", { name: "撤销" })));
  const toast = screen.getByRole("status", { name: "回收站提示" });
  expect(toast).toHaveTextContent("没能确认是否已撤销「想法 A」，列表也没刷新成功");
  expect(toast).not.toHaveTextContent("列表已刷新");
});
