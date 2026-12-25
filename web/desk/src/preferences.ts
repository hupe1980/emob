// The two things the desk remembers in the browser: the language and the appearance.
import { useSyncExternalStore } from "react";
import { type Lang, lang, speak } from "./words.ts";

export type Appearance = "system" | "light" | "dark";
const LANGUAGE = "emob-language";
const APPEARANCE = "emob-appearance";

const listeners = new Set<() => void>();
let turn = 0;
function changed() {
  turn += 1;
  for (const notify of listeners) notify();
}
/** Counts the changes, so the whole desk is drawn again in the other language. */
export const usePreferences = () =>
  useSyncExternalStore(
    (notify) => {
      listeners.add(notify);
      return () => listeners.delete(notify);
    },
    () => turn,
  );

function kept(key: string) {
  try {
    return window.localStorage.getItem(key);
  } catch {
    return null;
  }
}
function keep(key: string, value: string) {
  try {
    window.localStorage.setItem(key, value);
  } catch {
    // A browser that keeps nothing still changes what is on screen.
  }
}

const language = (value: string | null | undefined): Lang | undefined =>
  value === "de" || value === "en" ? value : undefined;
export let appearance: Appearance = "system";

function dress() {
  if (appearance === "system") delete document.documentElement.dataset.theme;
  else document.documentElement.dataset.theme = appearance;
}
/** The address (`?lang=en`) wins over what was kept, and that over what the browser prefers. */
export function begin() {
  const asked = language(new URL(window.location.href).searchParams.get("lang"));
  speak(asked ?? language(kept(LANGUAGE)) ?? (navigator.language.startsWith("de") ? "de" : "en"));
  const look = kept(APPEARANCE);
  appearance = look === "light" || look === "dark" ? look : "system";
  dress();
}
export function chooseLanguage(next: Lang) {
  if (next === lang) return;
  keep(LANGUAGE, next);
  const url = new URL(window.location.href);
  if (url.searchParams.has("lang")) {
    url.searchParams.set("lang", next);
    window.history.replaceState(null, "", url);
  }
  speak(next);
  changed();
}
export function chooseAppearance(next: Appearance) {
  keep(APPEARANCE, next);
  appearance = next;
  dress();
  changed();
}
