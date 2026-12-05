import { useEffect, useRef } from "react";

type Pending = { remaining: number; startedAt: number | null; onExpire: () => void };

/**
 * A single timeout for bottom toasts that stops counting while the pointer rests on
 * the toast or the window is in the background, and resumes with the time it had left.
 */
export function usePausableTimeout() {
  const timer = useRef<number | undefined>(undefined);
  const pending = useRef<Pending | null>(null);
  const hovered = useRef(false);
  const node = useRef<HTMLElement | null>(null);
  const blurred = useRef(false);

  const halt = () => {
    window.clearTimeout(timer.current);
    const current = pending.current;
    if (current?.startedAt != null) {
      current.remaining = Math.max(0, current.remaining - (Date.now() - current.startedAt));
      current.startedAt = null;
    }
  };
  const arm = () => {
    const current = pending.current;
    if (!current || current.startedAt != null || hovered.current || blurred.current) return;
    current.startedAt = Date.now();
    timer.current = window.setTimeout(() => {
      if (pending.current !== current) return;
      pending.current = null;
      current.onExpire();
    }, current.remaining);
  };
  const clear = () => {
    window.clearTimeout(timer.current);
    pending.current = null;
  };
  const start = (ms: number, onExpire: () => void) => {
    clear();
    // Hover follows the real node: a toast that was replaced (unmounted under the pointer,
    // no mouseleave) starts unpaused, while an updated toast still under the pointer stays paused.
    hovered.current = Boolean(node.current?.isConnected && node.current.matches(":hover"));
    pending.current = { remaining: ms, startedAt: null, onExpire };
    arm();
  };

  useEffect(() => {
    const onBlur = () => {
      blurred.current = true;
      halt();
    };
    const onFocus = () => {
      blurred.current = false;
      arm();
    };
    window.addEventListener("blur", onBlur);
    window.addEventListener("focus", onFocus);
    return () => {
      window.removeEventListener("blur", onBlur);
      window.removeEventListener("focus", onFocus);
      window.clearTimeout(timer.current);
    };
    // halt/arm only touch refs, so the listeners never need re-binding.
  }, []);

  const hoverProps = {
    ref: (element: HTMLElement | null) => {
      node.current = element;
    },
    onMouseEnter: () => {
      hovered.current = true;
      halt();
    },
    onMouseLeave: () => {
      hovered.current = false;
      arm();
    },
  };
  return { start, clear, hoverProps };
}
