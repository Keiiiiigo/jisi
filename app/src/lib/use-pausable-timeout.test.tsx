import { act, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { usePausableTimeout } from "./use-pausable-timeout";

beforeEach(() => vi.useFakeTimers());
afterEach(() => vi.useRealTimers());

it("到时触发一次", () => {
  const expire = vi.fn();
  const timer = renderHook(() => usePausableTimeout());
  act(() => timer.result.current.start(6000, expire));
  act(() => vi.advanceTimersByTime(5999));
  expect(expire).not.toHaveBeenCalled();
  act(() => vi.advanceTimersByTime(1));
  expect(expire).toHaveBeenCalledTimes(1);
});

it("鼠标停在提示条上时暂停，移开后只走剩下的时间", () => {
  const expire = vi.fn();
  const timer = renderHook(() => usePausableTimeout());
  act(() => timer.result.current.start(6000, expire));
  act(() => vi.advanceTimersByTime(4000));
  act(() => timer.result.current.hoverProps.onMouseEnter());
  act(() => vi.advanceTimersByTime(60_000));
  expect(expire).not.toHaveBeenCalled();
  act(() => timer.result.current.hoverProps.onMouseLeave());
  act(() => vi.advanceTimersByTime(1999));
  expect(expire).not.toHaveBeenCalled();
  act(() => vi.advanceTimersByTime(1));
  expect(expire).toHaveBeenCalledTimes(1);
});

it("窗口失焦时暂停，回到窗口后继续", () => {
  const expire = vi.fn();
  const timer = renderHook(() => usePausableTimeout());
  act(() => timer.result.current.start(6000, expire));
  act(() => vi.advanceTimersByTime(1000));
  act(() => window.dispatchEvent(new Event("blur")));
  act(() => vi.advanceTimersByTime(60_000));
  expect(expire).not.toHaveBeenCalled();
  act(() => window.dispatchEvent(new Event("focus")));
  act(() => vi.advanceTimersByTime(5000));
  expect(expire).toHaveBeenCalledTimes(1);
});

it("清除或重新开始后，旧的计时不再触发", () => {
  const first = vi.fn();
  const second = vi.fn();
  const timer = renderHook(() => usePausableTimeout());
  act(() => timer.result.current.start(6000, first));
  act(() => vi.advanceTimersByTime(3000));
  act(() => timer.result.current.start(6000, second));
  act(() => vi.advanceTimersByTime(6000));
  expect(first).not.toHaveBeenCalled();
  expect(second).toHaveBeenCalledTimes(1);
  act(() => timer.result.current.start(6000, first));
  act(() => timer.result.current.clear());
  act(() => vi.advanceTimersByTime(10_000));
  expect(first).not.toHaveBeenCalled();
});

it("悬停中的提示被换掉（旧节点没收到移开事件）：新提示照常倒计时", () => {
  const expire = vi.fn();
  const timer = renderHook(() => usePausableTimeout());
  act(() => timer.result.current.start(6000, vi.fn()));
  act(() => timer.result.current.hoverProps.onMouseEnter());
  act(() => timer.result.current.start(6000, expire));
  act(() => vi.advanceTimersByTime(6000));
  expect(expire).toHaveBeenCalledTimes(1);
});
