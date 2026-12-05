import { motionAllowed, motionSupported, reducedMotionQuery, token, tokenNumber } from "./tokens";

/**
 * Page-wide motion that needs no component changes. Installed once from `main.tsx`:
 * - exit ghosts: a panel / toast / preview that React removes is put back as an inert
 *   copy that plays its exit, so business unmount logic stays exactly as it was;
 * - number ticks and toast text swaps;
 * - the sliding selection indicator of segmented controls and lifecycle tabs.
 * Nothing here runs under jsdom or「减少动态效果」.
 */

type ExitKind = "panel" | "toast" | "preview";
type ExitRule = { kind: ExitKind; selector: string; enter: "--dur-layout" | "--dur-control" };

const exitRules: ExitRule[] = [
  { kind: "panel", selector: ".detail-panel", enter: "--dur-layout" },
  { kind: "toast", selector: ".completion-toast", enter: "--dur-control" },
  { kind: "preview", selector: ".image-preview", enter: "--dur-control" },
];
const rollingNumbers = ".summary strong";
const numberSelector = `${rollingNumbers}, .group-heading-count, .lifecycle-total`;
const swapTextSelector = ".completion-toast > span";
const indicatorHosts = ".segmented-control, .lifecycle-tabs";
const maxTextChangesPerBatch = 12;

const enteredAt = new WeakMap<Element, number>();
const scrollTops = new WeakMap<Element, number>();
const liveGhosts = new Map<ExitKind, Set<HTMLElement>>();

function ruleFor(element: Element): ExitRule | undefined {
  return exitRules.find((rule) => element.matches(rule.selector));
}

/** Strip everything that could collide with the live UI or be reached by input / AT. */
export function prepareGhost(element: HTMLElement) {
  element.setAttribute("inert", "");
  element.setAttribute("aria-hidden", "true");
  element.classList.add("motion-ghost");
  for (const node of [element, ...element.querySelectorAll<HTMLElement>("[id], [name], [for]")]) {
    node.removeAttribute("id");
    node.removeAttribute("name");
    node.removeAttribute("for");
  }
}

function restoreScroll(element: HTMLElement) {
  for (const node of [element, ...element.querySelectorAll<HTMLElement>("*")]) {
    const top = scrollTops.get(node);
    if (top) node.scrollTop = top;
  }
}

/** How far a still-running entrance got (0…1), eased like `--ease-smooth`. */
function enteredProgress(element: Element, rule: ExitRule) {
  const start = enteredAt.get(element);
  if (start === undefined) return 1;
  const linear = Math.min(1, (performance.now() - start) / Math.max(1, tokenNumber(rule.enter)));
  return 1 - (1 - linear) ** 4;
}

function exitFrames(rule: ExitRule, progress: number): Keyframe[] {
  if (rule.kind === "panel") return [{ translate: `${(1 - progress) * 100}% 0` }, { translate: "100% 0" }];
  if (rule.kind === "toast")
    return [
      { opacity: progress, scale: 0.96 + 0.04 * progress },
      { opacity: 0, scale: 0.97 },
    ];
  return [{ opacity: progress }, { opacity: 0 }];
}

/** Inverse of the entrance estimate: how far an entrance should be when continuing from `opacity`. */
function progressFromOpacity(opacity: number) {
  return 1 - (1 - Math.min(1, Math.max(0, opacity))) ** 0.25;
}

/** Removes live ghosts of a kind; returns how visible the most visible one still was (0…1). */
function dropGhosts(kind: ExitKind) {
  const ghosts = liveGhosts.get(kind);
  let visibleShare = 0;
  if (!ghosts) return visibleShare;
  for (const ghost of ghosts) {
    const share = kind === "panel" ? 1 - panelOffsetShare(ghost) : Number.parseFloat(getComputedStyle(ghost).opacity);
    visibleShare = Math.max(visibleShare, Number.isFinite(share) ? share : 0);
    ghost.remove();
  }
  ghosts.clear();
  return visibleShare;
}

/** How far (0…1 of its width) a right-docked panel has slid out, from where it is drawn now. */
function panelOffsetShare(ghost: HTMLElement) {
  const rect = ghost.getBoundingClientRect();
  if (!rect.width) return 1;
  const docked = document.documentElement.clientWidth - rect.width;
  return Math.min(1, Math.max(0, (rect.left - docked) / rect.width));
}

function playExit(element: HTMLElement, rule: ExitRule, parent: Node | null, nextSibling: Node | null) {
  const progress = enteredProgress(element, rule);
  enteredAt.delete(element);
  if (progress <= 0.05) return;
  prepareGhost(element);
  const host = parent instanceof HTMLElement && parent.isConnected ? parent : document.body;
  host.insertBefore(element, nextSibling && nextSibling.parentNode === host ? nextSibling : null);
  restoreScroll(element);
  const ghosts = liveGhosts.get(rule.kind) ?? new Set<HTMLElement>();
  liveGhosts.set(rule.kind, ghosts);
  ghosts.add(element);
  const timing = {
    duration: tokenNumber(rule.kind === "panel" ? "--dur-control" : "--dur-exit"),
    easing: token("--ease-exit"),
    fill: "forwards" as const,
    id: "motion-exit",
  };
  const animation = element.animate(exitFrames(rule, progress), timing);
  if (rule.kind === "preview") {
    element.querySelector("img")?.animate([{ scale: 1 }, { scale: 0.96 }], timing);
  }
  const finish = () => {
    ghosts.delete(element);
    element.remove();
  };
  animation.onfinish = finish;
  animation.oncancel = finish;
}

function handleChildList(records: MutationRecord[]) {
  const added = new Map<ExitKind, HTMLElement[]>();
  const removed: Array<{ element: HTMLElement; rule: ExitRule; parent: Node | null; next: Node | null }> = [];
  for (const record of records) {
    for (const node of record.addedNodes) {
      if (!(node instanceof HTMLElement) || node.classList.contains("motion-ghost")) continue;
      const rule = ruleFor(node);
      if (!rule) continue;
      added.set(rule.kind, [...(added.get(rule.kind) ?? []), node]);
    }
    for (const node of record.removedNodes) {
      if (!(node instanceof HTMLElement) || node.classList.contains("motion-ghost") || node.isConnected) continue;
      const rule = ruleFor(node);
      if (rule) removed.push({ element: node, rule, parent: record.target, next: record.nextSibling });
    }
  }
  for (const [kind, elements] of added) {
    const swapped = removed.some((entry) => entry.rule.kind === kind);
    const resumeFrom = dropGhosts(kind);
    for (const element of elements) {
      const entrance = element.getAnimations();
      if (swapped) {
        // A→B swap: content changes in place, no second slide-in.
        for (const animation of entrance) animation.finish();
        continue;
      }
      // Reopened while the previous one was still leaving: continue from where it was.
      const share = progressFromOpacity(resumeFrom);
      for (const animation of entrance) {
        const duration = Number(animation.effect?.getComputedTiming().duration) || 0;
        animation.currentTime = share * duration;
      }
      enteredAt.set(element, performance.now() - share * tokenNumber(ruleFor(element)!.enter));
    }
  }
  for (const entry of removed) {
    if (added.has(entry.rule.kind)) continue;
    playExit(entry.element, entry.rule, entry.parent, entry.next);
  }
}

function numberIn(text: string | null) {
  const match = text?.match(/-?\d+/);
  return match ? Number(match[0]) : null;
}

function handleText(records: MutationRecord[]) {
  const changed = new Map<HTMLElement, number>();
  for (const record of records) {
    const target = record.type === "characterData" ? record.target.parentElement : record.target;
    if (!(target instanceof HTMLElement) || target.closest(".motion-ghost")) continue;
    const numberHost = target.closest<HTMLElement>(numberSelector);
    const host = numberHost ?? target.closest<HTMLElement>(swapTextSelector);
    if (!host || changed.has(host)) continue;
    let direction = 0;
    if (numberHost && record.type === "characterData") {
      const before = numberIn(record.oldValue);
      const after = numberIn(record.target.textContent);
      if (before !== null && after !== null && before !== after) direction = after > before ? 1 : -1;
    }
    changed.set(host, direction);
  }
  if (changed.size > maxTextChangesPerBatch) return;
  for (const [host, direction] of changed) {
    const roll = direction !== 0 && host.matches(rollingNumbers);
    const offset = roll ? `0 ${direction * tokenNumber("--move-xs")}px` : "0 0";
    host.animate(
      [
        { opacity: 0, translate: offset },
        { opacity: 1, translate: "0 0" },
      ],
      {
        duration: tokenNumber("--dur-micro"),
        easing: token("--ease-smooth"),
        id: "motion-text",
      },
    );
  }
}

type Indicator = { element: HTMLElement; target: HTMLElement; animation: Animation };
const indicators = new Map<HTMLElement, Indicator>();
const hiddenSelection = ["background-color", "box-shadow", "border-bottom-color"];

function selected(element: Element) {
  return element.getAttribute("aria-pressed") === "true" || element.getAttribute("aria-selected") === "true";
}

function releaseIndicator(host: HTMLElement) {
  const current = indicators.get(host);
  if (!current) return;
  indicators.delete(host);
  for (const property of hiddenSelection) current.target.style.removeProperty(property);
  current.element.remove();
}

function slideIndicator(host: HTMLElement, from: DOMRect, target: HTMLElement) {
  const hostRect = host.getBoundingClientRect();
  const to = target.getBoundingClientRect();
  if (!to.width || !from.width) return;
  const indicator = document.createElement("span");
  indicator.className = "motion-indicator";
  indicator.setAttribute("aria-hidden", "true");
  // Tabs slide their 2px underline; segmented controls slide the whole pill.
  const underline = host.matches(".lifecycle-tabs");
  const height = underline ? 2 : to.height;
  const left = (rect: DOMRect) => `${rect.left - hostRect.left - host.clientLeft + host.scrollLeft}px`;
  const top = (rect: DOMRect) =>
    `${rect.top - hostRect.top - host.clientTop + (underline ? rect.height - height : 0)}px`;
  indicator.style.height = `${height}px`;
  host.append(indicator);
  for (const property of hiddenSelection) target.style.setProperty(property, "transparent");
  target.style.setProperty("box-shadow", "none");
  const animation = indicator.animate(
    [
      { left: left(from), top: top(from), width: `${from.width}px` },
      { left: left(to), top: top(to), width: `${to.width}px` },
    ],
    {
      duration: tokenNumber("--dur-control"),
      easing: token("--ease-snappy"),
      fill: "forwards",
      id: "motion-indicator",
    },
  );
  indicators.set(host, { element: indicator, target, animation });
  const done = () => {
    if (indicators.get(host)?.animation === animation) releaseIndicator(host);
  };
  animation.onfinish = done;
  animation.oncancel = done;
}

function handleSelection(records: MutationRecord[]) {
  const changes = new Map<HTMLElement, { from?: HTMLElement; to?: HTMLElement }>();
  for (const record of records) {
    const button = record.target;
    if (!(button instanceof HTMLElement)) continue;
    const host = button.parentElement?.closest<HTMLElement>(indicatorHosts);
    if (!host || button.parentElement !== host) continue;
    const entry = changes.get(host) ?? {};
    const was = record.oldValue === "true";
    const is = selected(button);
    if (was && !is) entry.from = button;
    if (!was && is) entry.to = button;
    changes.set(host, entry);
  }
  for (const [host, { from, to }] of changes) {
    if (!to) {
      releaseIndicator(host);
      continue;
    }
    // Interrupted mid-slide: continue from where the indicator is now.
    const running = indicators.get(host);
    const start = running ? running.element.getBoundingClientRect() : from?.getBoundingClientRect();
    releaseIndicator(host);
    if (start) slideIndicator(host, start, to);
  }
}

let installed = false;

/** macOS dims accents of a window in the background; mirror that with a root attribute. */
export function installWindowFocusState() {
  const sync = () => {
    if (document.hasFocus()) document.documentElement.removeAttribute("data-window-inactive");
    else document.documentElement.setAttribute("data-window-inactive", "");
  };
  window.addEventListener("focus", sync);
  window.addEventListener("blur", sync);
  sync();
  return () => {
    window.removeEventListener("focus", sync);
    window.removeEventListener("blur", sync);
  };
}

/** Settles everything in flight at once: used when「减少动态效果」is switched on mid-animation. */
export function settleMotion() {
  for (const host of [...indicators.keys()]) releaseIndicator(host);
  for (const kind of [...liveGhosts.keys()]) dropGhosts(kind);
  for (const ghost of document.querySelectorAll(".motion-ghost")) ghost.remove();
  // Only animations this module started (ids / CSS names prefixed "motion-"); never others.
  for (const animation of document.getAnimations()) {
    const name = "animationName" in animation ? String(animation.animationName) : animation.id;
    if (!name.startsWith("motion-")) continue;
    try {
      animation.finish();
    } catch {
      // An endless animation cannot finish; it is left to its own reduced-motion rule.
    }
  }
}

export function installMotion(root: HTMLElement = document.body) {
  // Installed whenever the browser can animate; the reduce-motion preference is read at
  // every mutation, so switching it either way takes effect immediately.
  if (installed || !motionSupported()) return () => undefined;
  installed = true;
  const preference = reducedMotionQuery();
  const onPreference = () => {
    if (preference.matches) settleMotion();
  };
  preference.addEventListener?.("change", onPreference);
  const onScroll = (event: Event) => {
    if (event.target instanceof HTMLElement) scrollTops.set(event.target, event.target.scrollTop);
  };
  document.addEventListener("scroll", onScroll, { capture: true, passive: true });
  const observer = new MutationObserver((records) => {
    if (!motionAllowed()) return;
    handleChildList(records.filter((record) => record.type === "childList"));
    handleText(records.filter((record) => record.type === "characterData" || record.type === "childList"));
    handleSelection(records.filter((record) => record.type === "attributes"));
  });
  observer.observe(root, {
    subtree: true,
    childList: true,
    characterData: true,
    characterDataOldValue: true,
    attributes: true,
    attributeOldValue: true,
    attributeFilter: ["aria-pressed", "aria-selected"],
  });
  return () => {
    observer.disconnect();
    document.removeEventListener("scroll", onScroll, { capture: true });
    preference.removeEventListener?.("change", onPreference);
    installed = false;
  };
}
