// How the desk reads and writes: `/api` of its own origin, JSON both ways. A refusal is a typed
// `Problem`; a call without an answer is one too.
import { useCallback, useEffect, useRef, useState, useSyncExternalStore } from "react";
import type { Problem as Refused } from "./schema";

export type Problem = Pick<Refused, "code" | "owner" | "field" | "reason">;

const refusal = (code: Problem["code"]): Problem => ({ code, owner: null, field: null, reason: null });

let ended = false;
const watching = new Set<() => void>();
function end() {
  ended = true;
  for (const notify of watching) notify();
}
/** Whether the session is over. Only a new page load, after signing in, starts another. */
export const useEnded = () =>
  useSyncExternalStore(
    (notify) => {
      watching.add(notify);
      return () => watching.delete(notify);
    },
    () => ended,
  );

async function call<T>(path: string, init: RequestInit, lost: Problem["code"]): Promise<T> {
  let response: Response;
  try {
    response = await fetch(path, { credentials: "same-origin", cache: "no-store", ...init });
  } catch (error) {
    if (init.signal?.aborted) throw error;
    throw refusal(lost);
  }
  if (response.status === 401) {
    end();
    throw refusal("signed_out");
  }
  if (response.status === 204) return undefined as T;
  const body: unknown = await response.json().catch(() => undefined);
  if (response.ok && body !== undefined) return body as T;
  if (body && typeof body === "object" && "code" in body) throw body as Problem;
  throw refusal(response.status === 403 ? "denied" : lost);
}

/** Ends the session here and leaves for the page the provider ends it on. */
export async function signOut() {
  const { to } = await call<{ to: string }>("/signout", { method: "POST" }, "unavailable");
  // The browser may keep this page for Back; it keeps it without a person's data.
  end();
  window.location.assign(to);
}

export type Read<T> = {
  data?: T;
  problem?: Problem;
  /** The view could not be refreshed: `data` is what was read last. */
  stale: boolean;
  again: () => void;
};

/**
 * Reads `path`; `every` milliseconds again while the page is visible. The last answer stays on
 * screen while the next one is on its way, and when it does not come.
 */
export function useRead<T>(path: string | null, every?: number): Read<T> {
  const [held, setHeld] = useState<{ path: string | null; data?: T; problem?: Problem }>({ path: null });
  const [turn, setTurn] = useState(0);
  const again = useCallback(() => setTurn((n) => n + 1), []);
  // biome-ignore lint/correctness/useExhaustiveDependencies: `turn` is the reason to read again.
  useEffect(() => {
    if (!path) return;
    const controller = new AbortController();
    call<T>(`/api${path}`, { signal: controller.signal }, "unavailable").then(
      (data) => !controller.signal.aborted && setHeld({ path, data }),
      (problem: Problem) =>
        !controller.signal.aborted &&
        setHeld((last) => ({ path, data: last.path === path ? last.data : undefined, problem })),
    );
    return () => controller.abort();
  }, [path, turn]);
  useEffect(() => {
    if (!every || !path) return;
    const tick = () => document.visibilityState === "visible" && again();
    const timer = window.setInterval(tick, every);
    document.addEventListener("visibilitychange", tick);
    return () => {
      window.clearInterval(timer);
      document.removeEventListener("visibilitychange", tick);
    };
  }, [every, path, again]);
  const now = held.path === path ? held : { path };
  return { data: now.data, problem: now.problem, stale: Boolean(now.data && now.problem), again };
}

export type Act<I, O> = {
  /**
   * Sends `input`; `then` gets the answer. A new run takes the place of the one before it, but a
   * confirmation under way is not sent a second time.
   */
  run: (input: I, then?: (answer: O) => void) => Promise<void>;
  /** Sends exactly the same again, for the same `then`. */
  repeat: () => void;
  busy: boolean;
  data?: O;
  problem?: Problem;
  /** What was sent last. */
  sent?: I;
  reset: () => void;
};

/**
 * A call that changes something or names a person. With `confirms`, a lost answer reads as "it may
 * have happened"; everything else can simply be sent again.
 */
export function useAct<I, O = void>(
  path: string | ((input: I) => string),
  { confirms = false, method = "POST" }: { confirms?: boolean; method?: "POST" | "PUT" } = {},
): Act<I, O> {
  const [state, setState] = useState<{ busy: boolean; data?: O; problem?: Problem; sent?: I }>({
    busy: false,
  });
  // The number of the last run: the answer to an older one is nobody's any more.
  const last = useRef(0);
  const confirming = useRef(false);
  const again = useRef<() => void>(undefined);
  useEffect(
    () => () => {
      last.current += 1;
    },
    [],
  );
  async function run(input: I, then?: (answer: O) => void) {
    if (confirming.current) return;
    confirming.current = confirms;
    last.current += 1;
    const own = last.current;
    again.current = () => void run(input, then);
    setState({ busy: true, sent: input });
    try {
      const data = await call<O>(
        `/api${typeof path === "function" ? path(input) : path}`,
        { method, headers: { "content-type": "application/json" }, body: JSON.stringify(input) },
        confirms ? "unconfirmed" : "unavailable",
      );
      if (own !== last.current) return;
      confirming.current = false;
      setState({ busy: false, data, sent: input });
      then?.(data);
    } catch (problem) {
      if (own !== last.current) return;
      confirming.current = false;
      setState({ busy: false, problem: problem as Problem, sent: input });
    }
  }
  function reset() {
    last.current += 1;
    confirming.current = false;
    setState({ busy: false });
  }
  return { ...state, run, repeat: () => again.current?.(), reset };
}
