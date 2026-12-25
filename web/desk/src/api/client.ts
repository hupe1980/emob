// How the desk reads and writes: `/api` of its own origin, JSON both ways. A refusal is a typed
// `Problem`; a call without an answer is one too.
import { useCallback, useEffect, useRef, useState } from "react";
import type { Problem as Refused } from "./schema";

export type Problem = Pick<Refused, "code" | "owner" | "field" | "reason">;

const refusal = (code: Problem["code"]): Problem => ({ code, owner: null, field: null, reason: null });

async function call<T>(path: string, init: RequestInit, lost: Problem["code"]): Promise<T> {
  let response: Response;
  try {
    response = await fetch(`/api${path}`, { credentials: "same-origin", cache: "no-store", ...init });
  } catch (error) {
    if (init.signal?.aborted) throw error;
    throw refusal(lost);
  }
  if (response.status === 204) return undefined as T;
  const body: unknown = await response.json().catch(() => undefined);
  if (response.ok && body !== undefined) return body as T;
  if (body && typeof body === "object" && "code" in body) throw body as Problem;
  throw refusal(response.status === 401 || response.status === 403 ? "denied" : lost);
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
    call<T>(path, { signal: controller.signal }, "unavailable").then(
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
  /** Sends `input` and says whether it went through; `then` gets the answer. */
  run: (input: I, then?: (answer: O) => void) => Promise<boolean>;
  busy: boolean;
  data?: O;
  problem?: Problem;
  /** What was sent last, to send the same again. */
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
  const running = useRef(false);
  const alive = useRef(true);
  useEffect(() => {
    alive.current = true;
    return () => {
      alive.current = false;
    };
  }, []);
  async function run(input: I, then?: (answer: O) => void) {
    if (running.current) return false;
    running.current = true;
    setState({ busy: true, sent: input });
    try {
      const data = await call<O>(
        typeof path === "function" ? path(input) : path,
        { method, headers: { "content-type": "application/json" }, body: JSON.stringify(input) },
        confirms ? "unconfirmed" : "unavailable",
      );
      if (alive.current) {
        setState({ busy: false, data, sent: input });
        then?.(data);
      }
      return true;
    } catch (problem) {
      if (alive.current) setState({ busy: false, problem: problem as Problem, sent: input });
      return false;
    } finally {
      running.current = false;
    }
  }
  return { ...state, run, reset: () => setState({ busy: false }) };
}
