import { vi } from "vitest";

/** A fake Web Animations API so motion code can run its real lifecycle under jsdom. */
export type FakeAnimation = {
  id: string;
  currentTime: number | null;
  onfinish: (() => void) | null;
  oncancel: (() => void) | null;
  effect: { getComputedTiming: () => { duration: number }; getKeyframes: () => Keyframe[] };
  playState: string;
  finish: () => void;
  cancel: () => void;
};

export function enableMotionEnvironment({ reduce = false } = {}) {
  const live = new Map<Element, FakeAnimation[]>();
  const listeners: Array<() => void> = [];
  const state = { reduce };
  vi.spyOn(navigator, "userAgent", "get").mockReturnValue("Mozilla/5.0 AppleWebKit");
  vi.stubGlobal("matchMedia", (query: string) => ({
    get matches() {
      return query.includes("reduce") && state.reduce;
    },
    addEventListener: (_type: string, listener: () => void) => listeners.push(listener),
    removeEventListener: () => undefined,
  }));
  const remove = (element: Element, animation: FakeAnimation) =>
    live.set(
      element,
      (live.get(element) ?? []).filter((entry) => entry !== animation),
    );
  const animate = vi.fn(function (this: Element, keyframes: Keyframe[], options?: KeyframeAnimationOptions) {
    const element = this;
    const animation: FakeAnimation = {
      id: options?.id ?? "",
      currentTime: 0,
      onfinish: null,
      oncancel: null,
      playState: "running",
      effect: {
        getComputedTiming: () => ({ duration: Number(options?.duration ?? 0) }),
        getKeyframes: () => keyframes,
      },
      finish() {
        this.playState = "finished";
        remove(element, animation);
        this.onfinish?.();
      },
      cancel() {
        this.playState = "idle";
        remove(element, animation);
        this.oncancel?.();
      },
    };
    live.set(element, [...(live.get(element) ?? []), animation]);
    return animation as unknown as Animation;
  });
  Object.defineProperty(Element.prototype, "animate", { configurable: true, writable: true, value: animate });
  Object.defineProperty(Element.prototype, "getAnimations", {
    configurable: true,
    writable: true,
    value(this: Element) {
      return [...(live.get(this) ?? [])];
    },
  });
  Object.defineProperty(document, "getAnimations", {
    configurable: true,
    writable: true,
    value: () => [...live.values()].flat(),
  });
  return {
    animate,
    animationsOf: (element: Element) => live.get(element) ?? [],
    setReduce(value: boolean) {
      state.reduce = value;
      for (const listener of listeners) listener();
    },
    restore() {
      vi.unstubAllGlobals();
      vi.restoreAllMocks();
      delete (Element.prototype as Partial<Element>).animate;
      delete (Element.prototype as Partial<Element>).getAnimations;
      delete (document as Partial<Document>).getAnimations;
    },
  };
}

export const flushMutations = () => new Promise((resolve) => setTimeout(resolve, 0));
