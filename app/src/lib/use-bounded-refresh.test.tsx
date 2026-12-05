import { act, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { REFRESH_INTERVAL_MS, useBoundedRefresh, type RefreshGuard } from "./use-bounded-refresh";

beforeEach(() => {
  vi.useFakeTimers();
  Object.defineProperty(document, "visibilityState", { configurable: true, value: "visible" });
});
afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
});

it("慢读期间focus合并为一次尾读，计时从完成后开始", async () => {
  let release!: () => void;
  const work = vi.fn(
    async () =>
      new Promise<void>((resolve) => {
        release = resolve;
      }),
  );
  const page = renderHook(() => useBoundedRefresh(work, "a"));
  await act(async () => {
    for (let i = 0; i < 20; i++) window.dispatchEvent(new Event("focus"));
    await vi.advanceTimersByTimeAsync(30_000);
  });
  expect(work).toHaveBeenCalledTimes(1);
  await act(async () => release());
  expect(work).toHaveBeenCalledTimes(2);
  await act(async () => release());
  await act(async () => vi.advanceTimersByTimeAsync(REFRESH_INTERVAL_MS - 1));
  expect(work).toHaveBeenCalledTimes(2);
  await act(async () => vi.advanceTimersByTimeAsync(1));
  expect(work).toHaveBeenCalledTimes(3);
  page.unmount();
  await act(async () => release());
});

it("hidden暂停，visible和focus恢复；卸载后不再调用", async () => {
  const work = vi.fn(async () => undefined);
  const page = renderHook(() => useBoundedRefresh(work, "a"));
  await act(async () => {});
  Object.defineProperty(document, "visibilityState", { configurable: true, value: "hidden" });
  await act(async () => {
    document.dispatchEvent(new Event("visibilitychange"));
    await vi.advanceTimersByTimeAsync(60_000);
    window.dispatchEvent(new Event("focus"));
  });
  expect(work).toHaveBeenCalledTimes(1);
  Object.defineProperty(document, "visibilityState", { configurable: true, value: "visible" });
  await act(async () => document.dispatchEvent(new Event("visibilitychange")));
  expect(work).toHaveBeenCalledTimes(2);
  page.unmount();
  await act(async () => {
    window.dispatchEvent(new Event("focus"));
    await vi.advanceTimersByTimeAsync(60_000);
  });
  expect(work).toHaveBeenCalledTimes(2);
});

it("A→B→A旧响应guard失效；旧错误不会污染新意图", async () => {
  let guard!: RefreshGuard;
  let reject!: (cause: unknown) => void;
  const work = vi.fn(async (current: RefreshGuard) => {
    guard = current;
    return new Promise<void>((_resolve, fail) => {
      reject = fail;
    });
  });
  const page = renderHook(({ query }) => useBoundedRefresh(work, query), { initialProps: { query: "a" } });
  page.rerender({ query: "b" });
  page.rerender({ query: "a" });
  expect(guard()).toBe(false);
  work.mockImplementation(async () => undefined);
  await act(async () => reject(new Error("old error")));
  expect(page.result.current.error).toBeNull();
  expect(work).toHaveBeenCalledTimes(2);
});

it("失败可见，手动刷新成功后清除错误", async () => {
  const work = vi.fn(async (): Promise<void> => {
    throw new Error("synthetic read failure");
  });
  const page = renderHook(() => useBoundedRefresh(work, "a"));
  await act(async () => {});
  expect(page.result.current.error).toBeInstanceOf(Error);
  work.mockResolvedValue(undefined);
  await act(async () => page.result.current.refresh());
  expect(page.result.current.error).toBeNull();
});
