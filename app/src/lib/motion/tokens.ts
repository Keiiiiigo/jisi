/**
 * Script-driven motion reads its timing from the CSS variables at the top of
 * `styles.css`, so CSS and JS animations share one language.
 */
export type MotionToken =
  | "--ease-smooth"
  | "--ease-snappy"
  | "--ease-bouncy"
  | "--ease-exit"
  | "--dur-press"
  | "--dur-micro"
  | "--dur-exit"
  | "--dur-control"
  | "--dur-layout"
  | "--dur-pop"
  | "--dur-dwell"
  | "--move-xs"
  | "--move-sm";

const fallback: Record<MotionToken, string> = {
  "--ease-smooth": "cubic-bezier(0.22, 1, 0.36, 1)",
  "--ease-snappy": "cubic-bezier(0.2, 0.9, 0.3, 1)",
  "--ease-bouncy": "cubic-bezier(0.34, 1.45, 0.64, 1)",
  "--ease-exit": "cubic-bezier(0.25, 0.1, 0.25, 1)",
  "--dur-press": "70ms",
  "--dur-micro": "120ms",
  "--dur-exit": "150ms",
  "--dur-control": "220ms",
  "--dur-layout": "280ms",
  "--dur-pop": "320ms",
  "--dur-dwell": "420ms",
  "--move-xs": "4px",
  "--move-sm": "10px",
};

export function token(name: MotionToken): string {
  const value = getComputedStyle(document.documentElement).getPropertyValue(name).trim();
  return value || fallback[name];
}

/** Milliseconds or pixels as a number ("220ms" → 220, "24px" → 24). */
export function tokenNumber(name: MotionToken): number {
  const value = Number.parseFloat(token(name));
  return Number.isFinite(value) ? value : Number.parseFloat(fallback[name]);
}

const reducedQuery = "(prefers-reduced-motion: reduce)";

/** A real browser with the Web Animations API (not jsdom). */
export function motionSupported(): boolean {
  if (typeof window === "undefined" || typeof window.matchMedia !== "function") return false;
  if (typeof Element === "undefined" || typeof Element.prototype.animate !== "function") return false;
  return !navigator.userAgent.includes("jsdom");
}

export function reducedMotionQuery(): MediaQueryList {
  return window.matchMedia(reducedQuery);
}

/** Script motion runs only in a real browser and without「减少动态效果」; checked at every use. */
export function motionAllowed(): boolean {
  return motionSupported() && !reducedMotionQuery().matches;
}
