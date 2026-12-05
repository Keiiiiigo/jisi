import { useCallback, useEffect, useRef, useState } from "react";

export const REFRESH_INTERVAL_MS = 5_000;
export type RefreshGuard = () => boolean;

/** One read in flight, one coalesced follow-up; no interval backlog while a read is slow. */
export function useBoundedRefresh(
  work: (current: RefreshGuard) => Promise<void>,
  key: string,
  enabled = true,
  immediate = true,
) {
  const workRef = useRef(work);
  workRef.current = work;
  const identity = useRef({ key, enabled, epoch: 0 });
  if (identity.current.key !== key || identity.current.enabled !== enabled)
    identity.current = { key, enabled, epoch: identity.current.epoch + 1 };
  const mounted = useRef(true);
  const active = useRef<Promise<void> | null>(null);
  const queued = useRef(false);
  const [error, setError] = useState<unknown>(null);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      queued.current = false;
      identity.current.epoch += 1;
    };
  }, []);

  const refresh = useCallback((): Promise<void> => {
    if (!mounted.current || !identity.current.enabled) return Promise.resolve();
    if (active.current) {
      queued.current = true;
      return active.current;
    }
    const drain = async () => {
      let failure: unknown = null;
      do {
        queued.current = false;
        const requestEpoch = identity.current.epoch;
        const current = () => mounted.current && requestEpoch === identity.current.epoch && identity.current.enabled;
        try {
          await workRef.current(current);
          if (current()) {
            failure = null;
            setError(null);
          }
        } catch (cause) {
          if (current()) {
            failure = cause;
            setError(cause);
          }
        }
      } while (queued.current && mounted.current && identity.current.enabled && document.visibilityState !== "hidden");
      if (failure) throw failure;
    };
    const promise = drain().finally(() => {
      if (active.current === promise) active.current = null;
    });
    active.current = promise;
    return promise;
  }, []);

  useEffect(() => {
    if (!enabled) return;
    let disposed = false;
    let timer: number | undefined;
    const trigger = () => {
      window.clearTimeout(timer);
      if (disposed || document.visibilityState === "hidden") return;
      void refresh()
        .catch(() => undefined)
        .finally(() => {
          if (!disposed && document.visibilityState !== "hidden") {
            window.clearTimeout(timer);
            timer = window.setTimeout(trigger, REFRESH_INTERVAL_MS);
          }
        });
    };
    if (immediate) trigger();
    else if (document.visibilityState !== "hidden") timer = window.setTimeout(trigger, REFRESH_INTERVAL_MS);
    window.addEventListener("focus", trigger);
    document.addEventListener("visibilitychange", trigger);
    return () => {
      disposed = true;
      window.clearTimeout(timer);
      window.removeEventListener("focus", trigger);
      document.removeEventListener("visibilitychange", trigger);
    };
  }, [key, enabled, immediate, refresh]);
  return { refresh, error };
}
