// The address is the state: filters, cursors and the open view live in it, so Back works, a reload
// loses nothing and every view can be sent as a link. What names a person never enters it; that is
// handed over in memory (`hand`) and is gone after a reload.
import { type ComponentProps, type MouseEvent, useEffect, useState, useSyncExternalStore } from "react";
import { flushSync } from "react-dom";

function subscribe(notify: () => void) {
  window.addEventListener("popstate", notify);
  return () => window.removeEventListener("popstate", notify);
}
const announce = () => window.dispatchEvent(new PopStateEvent("popstate"));

export const useAddress = () => new URL(useSyncExternalStore(subscribe, () => window.location.href));

export const toContent = () => document.getElementById("workspace")?.focus();

/** The id a fragment names; one that decodes to nothing is taken as it stands. */
function fragment(href: string) {
  const { hash } = new URL(href);
  try {
    return decodeURIComponent(hash.slice(1));
  } catch {
    return hash.slice(1);
  }
}
/**
 * Goes to the item the address names as soon as its view has it. What the person does first wins:
 * an item that comes late takes neither the place nor the focus.
 */
export function followFragment(href: string) {
  const id = fragment(href);
  // The browser itself skips to the content.
  if (!id || id === "workspace") return;
  const over = new AbortController();
  const stop = () => over.abort();
  const seek = new MutationObserver(look);
  function look() {
    const item = !over.signal.aborted && document.getElementById(id);
    if (!item) return;
    stop();
    item.scrollIntoView({ block: "center" });
    item.focus({ preventScroll: true });
  }
  over.signal.addEventListener("abort", () => seek.disconnect());
  for (const act of ["pointerdown", "keydown", "wheel"])
    window.addEventListener(act, stop, { signal: over.signal, passive: true });
  seek.observe(document.body, { childList: true, subtree: true });
  // After `navigate` is done with the place and the focus.
  queueMicrotask(look);
  return stop;
}

export function navigate(href: string, replace = false) {
  const from = window.location.pathname;
  const go = () => {
    flushSync(() => {
      if (replace) window.history.replaceState(null, "", href);
      else window.history.pushState(null, "", href);
      announce();
    });
    if (window.location.pathname !== from) {
      window.scrollTo(0, 0);
      toContent();
    }
  };
  const moves = new URL(href, window.location.href).pathname !== from;
  if (moves && document.startViewTransition) document.startViewTransition(go);
  else go();
}

/** The current address with `changes`; an empty value leaves the address. */
export function withParams(changes: Record<string, string | number | null | undefined>) {
  const url = new URL(window.location.href);
  for (const [key, value] of Object.entries(changes)) {
    if (value === null || value === undefined || value === "") url.searchParams.delete(key);
    else url.searchParams.set(key, String(value));
  }
  return url.pathname + url.search;
}

export const plain = (e: MouseEvent) => !e.button && !e.metaKey && !e.altKey && !e.ctrlKey && !e.shiftKey;

export function Link({ href, onClick, ...props }: ComponentProps<"a"> & { href: string }) {
  return (
    <a
      href={href}
      {...props}
      onClick={(e) => {
        onClick?.(e);
        if (e.defaultPrevented || !plain(e)) return;
        e.preventDefault();
        navigate(href);
      }}
    />
  );
}

/** What one view hands to the next without writing it into the address. */
export type Handed =
  | { to: "card"; reference: string }
  | { to: "transaction"; value: string }
  | { to: "agreement"; agreement: string }
  | { to: "withdrawal"; agreement: string }
  | { to: "credit"; agreement: string; account: string }
  | { to: "subject"; subject: string };
let handed: Handed | undefined;
export function forget() {
  handed = undefined;
}

export function hand(what: Handed, href: string) {
  handed = what;
  navigate(href);
  // The view that is already open does not mount again.
  window.dispatchEvent(new Event("emob:handed"));
}

/** Takes what was handed to this view, once. */
export function useHanded<K extends Handed["to"]>(to: K, take: (what: Extract<Handed, { to: K }>) => void) {
  const [turn, setTurn] = useState(0);
  useEffect(() => {
    const again = () => setTurn((n) => n + 1);
    window.addEventListener("emob:handed", again);
    return () => window.removeEventListener("emob:handed", again);
  }, []);
  // biome-ignore lint/correctness/useExhaustiveDependencies: `turn` is the reason to look again.
  useEffect(() => {
    if (handed?.to !== to) return;
    const what = handed as Extract<Handed, { to: K }>;
    handed = undefined;
    take(what);
  }, [turn]);
}
