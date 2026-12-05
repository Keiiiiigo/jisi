import { useEffect, useLayoutEffect, useRef, type RefObject } from "react";
import { prepareGhost } from "./runtime";
import { motionAllowed, token, tokenNumber } from "./tokens";

type Box = { element: HTMLElement; top: number; left: number; width: number; height: number };
type Snapshot = Map<string, Box>;

// Reading a rect is cheap once layout is clean; beyond this many rows the list is
// treated as "too big to choreograph" and simply updates.
const maxItems = 1500;
const maxTravel = 400;
const listAnimationId = "motion-list";

function items(container: HTMLElement) {
  return [...container.querySelectorAll<HTMLElement>("[data-motion-key]")].filter(
    (element) => !element.classList.contains("motion-ghost"),
  );
}

function measure(container: HTMLElement): Snapshot | null {
  const elements = items(container);
  if (elements.length > maxItems) return null;
  const box = container.getBoundingClientRect();
  const snapshot: Snapshot = new Map();
  for (const element of elements) {
    const rect = element.getBoundingClientRect();
    snapshot.set(element.dataset.motionKey!, {
      element,
      top: rect.top - box.top,
      left: rect.left - box.left,
      width: rect.width,
      height: rect.height,
    });
  }
  return snapshot;
}

function visible(top: number, height: number) {
  return top + height > -80 && top < window.innerHeight + 80;
}

function cancelListAnimations(element: HTMLElement) {
  for (const animation of element.getAnimations?.() ?? []) if (animation.id === listAnimationId) animation.cancel();
}

/**
 * Animates a list between two renders: rows that stay slide to their new place,
 * rows that leave fade out where they were, new rows fade in. With `linger`, removed
 * rows hold still first so the row under the pointer never changes mid-click.
 * Runs only when `signature` (the ordered keys) changes; items carry `data-motion-key`.
 * Leaving rows are tracked per key: a row that comes back (undo) replaces its ghost at
 * once, and a new context (filter, search) or unmount clears every ghost immediately.
 */
export function useListMotion(
  container: RefObject<HTMLElement | null>,
  signature: string,
  {
    linger = false,
    context = "",
  }: {
    /** Removed rows hold still for `--dur-dwell` before leaving (task completion). */
    linger?: boolean;
    /** Search / filter state: a change here means "different list", not a move — no choreography. */
    context?: string;
  } = {},
) {
  const committed = useRef<string | null>(null);
  const committedContext = useRef(context);
  const before = useRef<{ signature: string; snapshot: Snapshot } | null>(null);
  const ghosts = useRef(new Map<string, HTMLElement>());

  const dropGhost = (key: string) => {
    ghosts.current.get(key)?.remove();
    ghosts.current.delete(key);
  };
  const dropAllGhosts = () => {
    for (const ghost of ghosts.current.values()) ghost.remove();
    ghosts.current.clear();
  };

  // Measure the old layout during render, before React commits the new list. Every render
  // re-measures (a resumed concurrent render must not reuse an older snapshot), and rects
  // include any slide still running, so an interrupted move continues from where it is.
  if (
    committed.current !== null &&
    committed.current !== signature &&
    committedContext.current === context &&
    container.current &&
    motionAllowed()
  ) {
    const snapshot = measure(container.current);
    before.current = snapshot ? { signature, snapshot } : null;
  }

  useEffect(() => dropAllGhosts, []);

  useLayoutEffect(() => {
    const previous = before.current?.signature === signature ? before.current.snapshot : null;
    before.current = null;
    // Only a change of the list itself counts; the context is compared across list changes,
    // so a search typed now and answered later still reads as "different list".
    if (committed.current === signature) return;
    const first = committed.current === null;
    const sameContext = committedContext.current === context;
    committed.current = signature;
    committedContext.current = context;
    const host = container.current;
    if (!host) return;
    const current = items(host);
    if (first || !sameContext || !motionAllowed()) {
      dropAllGhosts();
      for (const element of current) cancelListAnimations(element);
      return;
    }
    for (const element of current) {
      dropGhost(element.dataset.motionKey!);
      cancelListAnimations(element);
    }
    const after = previous && measure(host);
    if (!previous || !after) return;
    const kept = [...after.keys()].filter((key) => previous.has(key)).length;
    // Mostly new content: no choreography, just let it appear.
    if (kept < Math.min(previous.size, after.size) * 0.3) return;
    const box = host.getBoundingClientRect();
    const removed = [...previous].filter(([key, old]) => !after.has(key) && !old.element.isConnected);
    const delay = removed.length && linger ? tokenNumber("--dur-dwell") : 0;
    const move = { duration: tokenNumber("--dur-layout"), easing: token("--ease-smooth") };
    const appear = (element: HTMLElement) =>
      element.animate([{ opacity: 0 }, { opacity: 1 }], {
        duration: tokenNumber("--dur-control"),
        easing: token("--ease-smooth"),
        delay,
        fill: "backwards",
        id: listAnimationId,
      });
    for (const [key, now] of after) {
      const old = previous.get(key);
      if (!visible(now.top + box.top, now.height) && !(old && visible(old.top + box.top, old.height))) continue;
      if (!old) {
        appear(now.element);
        continue;
      }
      const dx = old.left - now.left;
      const dy = old.top - now.top;
      if (Math.abs(dx) < 0.5 && Math.abs(dy) < 0.5) continue;
      // A long jump (another group far away) reads better as "appears there" than a fly-by.
      if (Math.abs(dy) > maxTravel) {
        appear(now.element);
        continue;
      }
      now.element.animate([{ translate: `${dx}px ${dy}px` }, { translate: "0 0" }], {
        ...move,
        delay,
        fill: "backwards",
        id: listAnimationId,
      });
    }
    // Leaving rows: write all ghosts, read all placements once, then write the offsets.
    const leaving = removed.filter(([, old]) => visible(old.top + box.top, old.height));
    for (const [key, old] of leaving) {
      dropGhost(key);
      for (const animation of old.element.getAnimations?.() ?? []) animation.cancel();
      prepareGhost(old.element);
      Object.assign(old.element.style, {
        position: "absolute",
        top: "0",
        left: "0",
        width: `${old.width}px`,
        height: `${old.height}px`,
        margin: "0",
        translate: "none",
        pointerEvents: "none",
      });
      host.append(old.element);
      ghosts.current.set(key, old.element);
    }
    const placed = leaving.map(([, old]) => old.element.getBoundingClientRect());
    leaving.forEach(([key, old], index) => {
      const ghost = old.element;
      ghost.style.translate = `${old.left + box.left - placed[index].left}px ${old.top + box.top - placed[index].top}px`;
      const fade = ghost.animate(
        [
          { opacity: 1, scale: 1 },
          { opacity: 0, scale: 0.98 },
        ],
        {
          duration: tokenNumber("--dur-exit"),
          easing: token("--ease-exit"),
          delay,
          fill: "both",
          id: "motion-list-exit",
        },
      );
      const done = () => {
        if (ghosts.current.get(key) === ghost) ghosts.current.delete(key);
        ghost.remove();
      };
      fade.onfinish = done;
      fade.oncancel = done;
    });
  }, [container, signature, context, linger]);
}
