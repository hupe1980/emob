// The frame around every view: the rail (a sheet on narrow screens), the top bar with the place and
// the command palette, and the keys.
import { type ReactNode, useCallback, useEffect, useRef, useState, useSyncExternalStore } from "react";
import { type Problem, signOut } from "./api/client.ts";
import { AREAS, type Area, areasOf } from "./areas";
import { Icon } from "./design/Icon";
import { hand, Link, navigate, toContent } from "./navigation";
import {
  type Appearance,
  appearance,
  chooseAppearance,
  chooseKeys,
  chooseLanguage,
  singleKeys,
} from "./preferences";
import { useSession } from "./session";
import { Failure, Segments, Submit } from "./ui";
import { lang, t } from "./words.ts";

const narrow = window.matchMedia("(width < 48rem)");
const useNarrow = () =>
  useSyncExternalStore(
    (notify) => {
      narrow.addEventListener("change", notify);
      return () => narrow.removeEventListener("change", notify);
    },
    () => narrow.matches,
  );

/** A native dialog: the browser keeps the focus inside and gives it back. */
function Sheet({
  label,
  close,
  className,
  children,
}: {
  label: string;
  close: () => void;
  className: string;
  children: ReactNode;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  useEffect(() => dialog.current?.showModal(), []);
  return (
    // biome-ignore lint/a11y/useKeyWithClickEvents: Esc closes a native dialog already.
    <dialog
      ref={dialog}
      aria-label={label}
      onClose={close}
      onClick={(e) => e.target === e.currentTarget && e.currentTarget.close()}
      className={`text-text ${className}`}
    >
      {children}
    </dialog>
  );
}
const shut = (e: { currentTarget: Element }) => e.currentTarget.closest("dialog")?.close();

const Key = ({ children }: { children: ReactNode }) => (
  <kbd className="inline-grid min-w-5 place-items-center rounded-[5px] border border-separator bg-surface px-1 font-sans text-caption text-text-2">
    {children}
  </kbd>
);
const command = /Mac|iP/.test(navigator.platform) ? "⌘" : "Ctrl ";
const QUIET_ICON = "grid size-8 shrink-0 place-items-center rounded-control hover:bg-fill";

const looks = (): [Appearance, string][] => [
  ["system", t.shell.system],
  ["light", t.shell.light],
  ["dark", t.shell.dark],
];

function Rail({
  areas,
  current,
  keys,
  sheet,
}: {
  areas: Area[];
  current?: Area;
  keys: () => void;
  sheet: boolean;
}) {
  const session = useSession();
  const groups = [...new Set(areas.map((area) => AREAS[area].group))];
  return (
    <div className="flex h-full flex-col gap-3 p-3">
      <div className="flex h-7 items-center justify-between pl-2">
        <strong className="text-title3 font-semibold">{t.brand}</strong>
        {sheet && (
          <button type="button" aria-label={t.shell.close} onClick={shut} className={QUIET_ICON}>
            <Icon name="close" />
          </button>
        )}
      </div>
      <nav aria-label={t.shell.rail} className="grid min-h-0 flex-1 content-start gap-3 overflow-y-auto">
        {groups.map((group) => (
          <section key={group} aria-labelledby={`group-${group}`}>
            <p id={`group-${group}`} className="px-2 pb-1 text-caption text-text-2">
              {t.groups[group]}
            </p>
            <ul className="grid gap-0.5">
              {areas
                .filter((area) => AREAS[area].group === group)
                .map((area) => (
                  <li key={area}>
                    <Link
                      href={AREAS[area].href}
                      aria-current={area === current ? "page" : undefined}
                      aria-keyshortcuts={singleKeys ? `g ${t.keys[area]}` : undefined}
                      onClickCapture={shut}
                      className="flex min-h-8 items-center gap-2.5 rounded-control px-2 text-text no-underline hover:bg-fill hover:no-underline focus-visible:-outline-offset-3 aria-[current]:bg-fill-strong aria-[current]:font-semibold"
                    >
                      <Icon name={AREAS[area].icon} className="shrink-0 text-text-2" />
                      {t.areas[area]}
                    </Link>
                  </li>
                ))}
            </ul>
          </section>
        ))}
      </nav>
      <div className="grid justify-items-start gap-1.5">
        {!session.write && (
          <p className="flex items-center gap-1.5 px-2 text-callout text-text-2">
            <Icon name="lock" size={14} />
            {t.shell.readOnly}
          </p>
        )}
        <Segments label={t.shell.appearance} value={appearance} options={looks()} choose={chooseAppearance} />
        <Segments
          label={t.shell.language}
          value={lang}
          options={[
            ["de", "Deutsch"],
            ["en", "English"],
          ]}
          choose={chooseLanguage}
        />
        <Segments
          label={t.shell.singleKeys}
          value={singleKeys ? "on" : "off"}
          options={[
            ["on", t.shell.keysOn],
            ["off", t.shell.keysOff],
          ]}
          choose={(value) => chooseKeys(value === "on")}
        />
        <button
          type="button"
          onClick={(e) => {
            shut(e);
            keys();
          }}
          className="inline-flex min-h-7 items-center gap-2 rounded-control px-2 text-callout text-text-2 hover:bg-fill"
        >
          {t.shell.shortcuts} {singleKeys && <Key>?</Key>}
        </button>
      </div>
    </div>
  );
}

function Shortcuts({ areas, close }: { areas: Area[]; close: () => void }) {
  const general: [string[], string][] = [
    [["↑", "↓"], t.shortcuts.move],
    [["↵"], t.shortcuts.open],
    [["Esc"], t.shortcuts.back],
    [[`${command}K`], t.shortcuts.palette],
    ...(singleKeys
      ? ([
          [["/"], t.shortcuts.search],
          [["?"], t.shortcuts.list],
        ] as [string[], string][])
      : []),
  ];
  return (
    <Sheet
      label={t.shell.shortcuts}
      close={close}
      className="m-auto w-[min(28rem,calc(100vw-2rem))] rounded-panel border border-separator bg-surface-raised p-5"
    >
      <div className="mb-4 flex items-center justify-between gap-4">
        <h2 className="text-title2 font-semibold">{t.shell.shortcuts}</h2>
        <button type="button" aria-label={t.shell.close} onClick={shut} className={QUIET_ICON}>
          <Icon name="close" />
        </button>
      </div>
      <dl className="grid grid-cols-[auto_1fr] items-center gap-x-6 gap-y-2">
        {general.map(([keys, does]) => (
          <div key={does} className="contents">
            <dt className="flex items-center gap-1">
              {keys.map((key) => (
                <Key key={key}>{key}</Key>
              ))}
            </dt>
            <dd>{does}</dd>
          </div>
        ))}
        {(singleKeys ? areas : []).map((area) => (
          <div key={area} className="contents">
            <dt className="flex items-center gap-1">
              <Key>g</Key> <span className="text-caption text-text-2">{t.shortcuts.after}</span>{" "}
              <Key>{t.keys[area]}</Key>
            </dt>
            <dd>{t.areas[area]}</dd>
          </div>
        ))}
      </dl>
    </Sheet>
  );
}

/** Ends the session, or says why it could not. */
export function SignOut() {
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState<Problem>();
  return (
    <>
      <Submit
        type="button"
        look="quiet"
        busy={busy}
        className="justify-self-start"
        onClick={() => {
          setBusy(true);
          setProblem(undefined);
          signOut().catch((refused: Problem) => {
            setProblem(refused);
            setBusy(false);
          });
        }}
      >
        {t.account.signOut}
      </Submit>
      {problem && <Failure problem={problem} />}
    </>
  );
}

/** Who is signed in, what they may do here, and the way out. */
function Account({ close }: { close: () => void }) {
  const { name, write, finance, privacy } = useSession();
  const may = [
    t.account.read,
    write && t.account.write,
    finance && t.account.finance,
    privacy && t.account.privacy,
  ].filter((words) => words !== false);
  return (
    <Sheet
      label={t.account.title}
      close={close}
      className="mt-[calc(var(--topbar)+0.25rem)] mr-4 mb-auto ml-auto w-[min(20rem,calc(100vw-2rem))] rounded-panel border border-separator bg-surface-raised p-4 md:mr-(--page-gutter)"
    >
      <div className="grid gap-3">
        <div className="flex items-start justify-between gap-4">
          <h2 className="min-w-0 text-title3 font-semibold wrap-anywhere">{name ?? t.account.signedIn}</h2>
          <button type="button" aria-label={t.shell.close} onClick={shut} className={QUIET_ICON}>
            <Icon name="close" />
          </button>
        </div>
        <div>
          <p className="text-callout text-text-2">{t.account.may}</p>
          <ul className="mt-1 grid gap-1">
            {may.map((words) => (
              <li key={words}>{words}</li>
            ))}
          </ul>
        </div>
        <SignOut />
      </div>
    </Sheet>
  );
}

type Command = { id: string; kind: string; name: string; hint?: string; run: () => void };

/** Every workspace and every action on screen, by name; what nothing matches becomes a search. */
function Palette({ areas, keys, close }: { areas: Area[]; keys: () => void; close: () => void }) {
  const [query, setQuery] = useState("");
  const [at, setAt] = useState(0);
  const list = useRef<HTMLDivElement>(null);
  // The page's own buttons, read once: the page behind an open dialog stays as it is.
  const [actions] = useState<Command[]>(() =>
    [...document.querySelectorAll<HTMLButtonElement>("#workspace button[data-action]:enabled")]
      .filter((button) => button.checkVisibility())
      .map((button, i) => ({
        id: `action-${i}`,
        kind: t.palette.action,
        name: button.getAttribute("aria-label") ?? button.textContent ?? "",
        run: () => {
          button.focus();
          button.click();
        },
      })),
  );
  const term = query.trim();
  const words = term.toLowerCase().split(/\s+/);
  const commands: Command[] = [
    ...areas.map((area) => ({
      id: area,
      kind: t.palette.area,
      name: t.areas[area],
      hint: singleKeys ? `g ${t.keys[area]}` : undefined,
      run: () => {
        navigate(AREAS[area].href);
        toContent();
      },
    })),
    ...actions,
    {
      id: "keys",
      kind: t.palette.action,
      name: t.shell.shortcuts,
      hint: singleKeys ? "?" : undefined,
      run: keys,
    },
    {
      id: "language",
      kind: t.palette.action,
      name: lang === "de" ? t.palette.english : t.palette.german,
      run: () => chooseLanguage(lang === "de" ? "en" : "de"),
    },
    ...looks()
      .filter(([look]) => look !== appearance)
      .map(([look, name]) => ({
        id: `look-${look}`,
        kind: t.palette.action,
        name: t.palette.appearance(name),
        run: () => chooseAppearance(look),
      })),
  ].filter((entry) => words.every((word) => entry.name.toLowerCase().includes(word)));
  if (term)
    commands.push(
      {
        id: "find-station",
        kind: t.palette.find,
        name: t.palette.stations(term),
        run: () => navigate(`/stations?${new URLSearchParams({ q: term })}`),
      },
      {
        id: "find-transaction",
        kind: t.palette.find,
        name: t.palette.transaction(term),
        run: () => hand({ to: "transaction", value: term }, "/lookup"),
      },
    );
  const active = Math.min(at, commands.length - 1);
  function run(entry: Command | undefined) {
    if (!entry) return;
    // Closed at once, not with the dialog's own later event: the next key may open it again.
    list.current?.closest("dialog")?.close();
    close();
    entry.run();
  }
  return (
    <Sheet
      label={t.palette.title}
      close={close}
      className="mx-auto mt-[12vh] mb-auto w-[min(36rem,calc(100vw-1.5rem))] overflow-hidden rounded-panel border border-separator bg-surface-raised p-0"
    >
      <div className="relative border-b border-separator">
        <Icon name="search" className="pointer-events-none absolute top-4 left-4 text-text-2" />
        <input
          role="combobox"
          aria-label={t.palette.title}
          aria-expanded
          aria-controls="commands"
          aria-activedescendant={commands[active] ? `command-${commands[active].id}` : undefined}
          placeholder={t.palette.placeholder}
          autoComplete="off"
          spellCheck={false}
          value={query}
          onChange={(e) => {
            setQuery(e.target.value);
            setAt(0);
          }}
          onKeyDown={(e) => {
            const step = e.key === "ArrowDown" ? 1 : e.key === "ArrowUp" ? -1 : 0;
            if (step) {
              e.preventDefault();
              const next = (active + step + commands.length) % Math.max(1, commands.length);
              setAt(next);
              list.current?.children[next]?.scrollIntoView({ block: "nearest" });
            } else if (e.key === "Enter") {
              e.preventDefault();
              run(commands[active]);
            }
          }}
          className="h-12 w-full bg-transparent pr-4 pl-11 text-title3 focus-visible:-outline-offset-3 placeholder:text-text-2"
        />
      </div>
      <div
        ref={list}
        id="commands"
        role="listbox"
        aria-label={t.palette.results}
        className="max-h-[min(24rem,60vh)] overflow-y-auto p-1.5"
      >
        {commands.map((entry, i) => (
          // biome-ignore lint/a11y/useKeyWithClickEvents: The input above moves and runs the active option.
          <div
            key={entry.id}
            id={`command-${entry.id}`}
            role="option"
            aria-selected={i === active}
            tabIndex={-1}
            onClick={() => run(entry)}
            onPointerMove={() => setAt(i)}
            className="flex min-h-8 cursor-pointer items-center gap-3 rounded-control px-3 py-1 aria-selected:bg-fill-strong"
          >
            <span className="min-w-0 flex-1 wrap-anywhere">{entry.name}</span>
            {entry.hint && <Key>{entry.hint}</Key>}
            <span className="text-caption text-text-2">{entry.kind}</span>
          </div>
        ))}
      </div>
      <p role="status" className={commands.length ? "sr-only" : "px-4 py-4 text-text-2"}>
        {commands.length ? "" : t.palette.none}
      </p>
    </Sheet>
  );
}

const typing = (target: EventTarget | null) =>
  target instanceof Element && target.closest("input, textarea, select, [contenteditable]") !== null;

/** What was typed or chosen in a form of the view and is not sent. */
function changed(control: Element) {
  if (control instanceof HTMLSelectElement) {
    const first = [...control.options].findIndex((option) => option.defaultSelected);
    return control.selectedIndex !== Math.max(0, first);
  }
  return (
    (control instanceof HTMLInputElement || control instanceof HTMLTextAreaElement) &&
    (control.value !== control.defaultValue || control.validity.badInput)
  );
}
/** Whether leaving loses something: a password shown once, or a form somebody has begun. */
const holds = () =>
  document.querySelector("#workspace [data-secret]") !== null ||
  [...document.querySelectorAll("#workspace form :is(input, select, textarea)")].some(changed);

/**
 * One view in the frame. `up` is where Esc and the arrow beside the title step back to; Esc stays
 * where it would lose something.
 */
export function Page({
  area,
  title,
  up,
  width = "reading",
  children,
}: {
  area?: Area;
  title: string;
  up?: { href: string; name: string };
  width?: "reading" | "wide";
  children: ReactNode;
}) {
  const session = useSession();
  const areas = areasOf(session);
  const isNarrow = useNarrow();
  const [sheet, setSheet] = useState<"menu" | "palette" | "keys" | "account">();
  const close = useCallback((which: string) => setSheet((open) => (open === which ? undefined : open)), []);
  const armed = useRef(0);
  const back = up?.href;
  useEffect(() => {
    document.title = `${title} · ${t.brand}`;
  }, [title]);
  useEffect(() => {
    function onKey(e: KeyboardEvent) {
      if (e.key.toLowerCase() === "k" && (e.metaKey || e.ctrlKey) && !e.shiftKey && !e.altKey) {
        e.preventDefault();
        setSheet((open) => open ?? "palette");
        return;
      }
      if (e.defaultPrevented || e.metaKey || e.ctrlKey || e.altKey) return;
      if (typing(e.target) || document.querySelector("dialog[open]")) return;
      if (e.key === "Escape") {
        if (!back || holds()) return;
        e.preventDefault();
        navigate(back);
        return;
      }
      if (!singleKeys) return;
      const after = armed.current > e.timeStamp;
      armed.current = 0;
      const target = after && areas.find((area) => t.keys[area] === e.key);
      if (target) {
        e.preventDefault();
        navigate(AREAS[target].href);
      } else if (e.key === "g") armed.current = e.timeStamp + 1500;
      else if (e.key === "/") {
        e.preventDefault();
        const field = document.querySelector<HTMLInputElement>("[data-page-search]");
        if (field) {
          field.focus();
          field.select();
        } else setSheet("palette");
      } else if (e.key === "?") {
        e.preventDefault();
        setSheet("keys");
      }
    }
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [areas, back]);
  const rail = <Rail areas={areas} current={area} keys={() => setSheet("keys")} sheet={isNarrow} />;
  return (
    <>
      <a
        href="#workspace"
        className="skip no-print sr-only z-20 rounded-control bg-surface-raised px-4 py-2 focus:not-sr-only focus:fixed focus:top-2 focus:left-2"
      >
        {t.shell.skip}
      </a>
      <div className="min-h-dvh md:grid md:grid-cols-[var(--rail)_minmax(0,1fr)]">
        {!isNarrow && (
          <div
            data-chrome
            className="sticky top-0 h-dvh border-r border-separator bg-sidebar [view-transition-name:rail]"
          >
            {rail}
          </div>
        )}
        <div className="min-w-0">
          <header
            data-chrome
            className="material sticky top-0 z-10 flex h-(--topbar) items-center gap-2 border-b border-separator px-4 md:px-(--page-gutter)"
          >
            {isNarrow && (
              <button
                type="button"
                aria-label={t.shell.menu}
                onClick={() => setSheet("menu")}
                className={`-ml-1 ${QUIET_ICON}`}
              >
                <Icon name="menu" size={20} />
              </button>
            )}
            {up && (
              <Link
                href={up.href}
                aria-label={`${t.shell.back}: ${up.name}`}
                className={`-ml-1 text-text ${QUIET_ICON}`}
              >
                <Icon name="back" size={20} />
              </Link>
            )}
            <h1 className="min-w-0 flex-1 truncate text-title3 font-semibold" title={title}>
              {title}
            </h1>
            <button
              type="button"
              aria-keyshortcuts="Control+K Meta+K"
              onClick={() => setSheet("palette")}
              className="flex h-8 shrink-0 items-center gap-2 rounded-control bg-fill px-2.5 text-text-2 hover:bg-fill-strong lg:w-64"
            >
              <Icon name="search" />
              <span className="flex-1 text-left max-lg:sr-only">{t.shell.search}</span>
              <span className="max-lg:hidden">
                <Key>{command}K</Key>
              </span>
            </button>
            <button
              type="button"
              aria-haspopup="dialog"
              aria-label={`${t.account.title}: ${session.name ?? t.account.signedIn}`}
              onClick={() => setSheet("account")}
              className="flex h-8 max-w-48 shrink-0 items-center gap-2 rounded-control px-2 text-text-2 hover:bg-fill"
            >
              <Icon name="person" className="shrink-0" />
              <span className="truncate max-lg:hidden">{session.name ?? t.account.signedIn}</span>
            </button>
          </header>
          <main
            id="workspace"
            tabIndex={-1}
            className={`mx-auto grid gap-4 px-4 py-5 outline-none md:px-(--page-gutter) ${width === "wide" ? "max-w-[1200px]" : "max-w-[calc(var(--page-reading)+2*var(--page-gutter))]"}`}
          >
            {children}
          </main>
        </div>
      </div>
      {sheet === "menu" && isNarrow && (
        <Sheet
          label={t.shell.rail}
          close={() => close("menu")}
          className="m-0 h-dvh max-h-none w-(--rail) border-r border-separator bg-sidebar p-0"
        >
          {rail}
        </Sheet>
      )}
      {sheet === "palette" && (
        <Palette areas={areas} keys={() => setSheet("keys")} close={() => close("palette")} />
      )}
      {sheet === "account" && <Account close={() => close("account")} />}
      {sheet === "keys" && <Shortcuts areas={areas} close={() => close("keys")} />}
    </>
  );
}
