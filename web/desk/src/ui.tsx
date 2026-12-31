// The parts every view shares. A state is its word, its icon and its tint together. Every text is
// React text, never markup, so nothing a daemon or an address carries can become HTML.
import {
  type ComponentProps,
  type FormEvent,
  type KeyboardEvent,
  type ReactNode,
  useEffect,
  useId,
  useRef,
  useState,
} from "react";
import type { Act, Problem, Read } from "./api/client.ts";
import { Icon, type IconName, STATUS_ICON } from "./design/Icon";
import { ago, exact, instant } from "./format.ts";
import { Link } from "./navigation";
import { say, t } from "./words.ts";

export type Tone = keyof typeof STATUS_ICON;
// Whole class names, so Tailwind finds them in the source.
const TINT: Record<Tone, string> = {
  critical: "bg-critical-fill text-critical",
  soon: "bg-soon-fill text-soon",
  done: "bg-done-fill text-done",
  info: "bg-info-fill text-info",
};

/** A state in a word. Without a tone it stays grey text. */
export function Status({ tone, children }: { tone?: Tone; children: ReactNode }) {
  if (!tone) return <span className="text-callout text-text-2">{children}</span>;
  return (
    <span
      data-status={tone}
      className={`inline-flex items-center gap-1 rounded-full py-0.5 pr-2 pl-1.5 text-callout font-semibold ${TINT[tone]}`}
    >
      <Icon name={STATUS_ICON[tone]} size={14} className="shrink-0" />
      {children}
    </span>
  );
}

/** A state in a sentence. */
export function Notice({
  tone,
  title,
  children,
  ...props
}: Omit<ComponentProps<"div">, "title"> & { tone: Tone; title?: ReactNode }) {
  return (
    <div
      data-status={tone}
      className={`flex items-start gap-2 rounded-control px-3 py-2 ${TINT[tone]}`}
      {...props}
    >
      <Icon name={STATUS_ICON[tone]} className="mt-px shrink-0" />
      <div className="measure min-w-0 wrap-anywhere">
        {title && <strong className="font-semibold">{title}</strong>}
        {children && <div className="text-text">{children}</div>}
      </div>
    </div>
  );
}

/** What was done, said once without taking the focus. */
export const Said = ({ children }: { children?: ReactNode }) => (
  <div role="status" className="empty:-mb-4">
    {children && <Notice tone="done">{children}</Notice>}
  </div>
);

const now = () => new Date().toISOString();
/** An instant in the desk's zone; to the second, with the zone, on hover. */
export function Time({ at, relative = false }: { at: string; relative?: boolean }) {
  const since = relative ? ago(at, now()) : undefined;
  return (
    <time dateTime={at} title={exact(at)}>
      {instant(at)}
      {since && ` · ${since}`}
    </time>
  );
}

/** A reference nobody reads aloud: shown in full, broken where it must. */
export const Reference = ({ children }: { children: string }) => (
  <span className="num break-all">{children}</span>
);

export function Panel({
  title,
  note,
  aside,
  id,
  className = "",
  children,
}: {
  title?: ReactNode;
  note?: ReactNode;
  aside?: ReactNode;
  id?: string;
  className?: string;
  children?: ReactNode;
}) {
  const own = useId();
  return (
    <section
      id={id}
      aria-labelledby={title ? own : undefined}
      className={`panel grid min-w-0 content-start gap-3 rounded-panel border border-separator bg-surface p-4 ${className}`}
    >
      {title && (
        <header className="flex flex-wrap items-start justify-between gap-x-6 gap-y-2">
          <div className="min-w-0">
            <h2 id={own} className="text-title2 font-semibold">
              {title}
            </h2>
            {note && <p className="measure mt-0.5 text-callout text-text-2">{note}</p>}
          </div>
          {aside}
        </header>
      )}
      {children}
    </section>
  );
}

const LOOK = {
  quiet: "bg-fill text-text enabled:hover:bg-fill-strong",
  strong: "bg-accent text-text-on-accent enabled:hover:brightness-110",
  danger: "bg-critical-fill text-critical enabled:hover:brightness-95",
};
const SHAPE =
  "inline-flex min-h-8 items-center justify-center gap-1.5 rounded-control px-3 py-1 text-headline no-underline transition-colors";

/** Every button is also an action in the command palette, by its name. */
export function Button({
  look = "quiet",
  icon,
  className = "",
  children,
  ...props
}: ComponentProps<"button"> & { look?: keyof typeof LOOK; icon?: IconName }) {
  return (
    <button
      type="button"
      data-action
      className={`no-print ${SHAPE} disabled:opacity-50 ${LOOK[look]} ${className}`}
      {...props}
    >
      {icon && <Icon name={icon} className="shrink-0" />}
      {children}
    </button>
  );
}

export function ButtonLink({
  strong = false,
  icon,
  children,
  ...props
}: ComponentProps<typeof Link> & { strong?: boolean; icon?: IconName }) {
  return (
    <Link
      {...props}
      className={`no-print ${SHAPE} hover:no-underline ${strong ? "bg-accent text-text-on-accent hover:brightness-110" : "bg-fill text-text hover:bg-fill-strong"}`}
    >
      {icon && <Icon name={icon} className="shrink-0" />}
      {children}
    </Link>
  );
}

/** Buttons side by side, wrapping where there is no room. */
export const Row = ({ children, className = "" }: { children: ReactNode; className?: string }) => (
  <div className={`flex flex-wrap items-center gap-2 ${className}`}>{children}</div>
);

/** A link that leads on, with its direction drawn beside it. */
export function Onward({ children, ...props }: ComponentProps<typeof Link>) {
  return (
    <Link {...props} className="inline-flex min-h-6 items-center gap-1">
      <span>{children}</span>
      <Icon name="chevron" size={14} className="shrink-0" />
    </Link>
  );
}

/** A page of somebody else, in its own tab, told nothing about this one. */
export const Outside = ({ href, children }: { href: string; children: ReactNode }) => (
  <a href={href} target="_blank" rel="noopener noreferrer" className="inline-flex min-h-6 items-center gap-1">
    <span>{children}</span>
    <Icon name="external" size={14} className="shrink-0" />
  </a>
);

/** Label and value, side by side where there is room. */
export function Facts({ rows }: { rows: ([string, ReactNode] | false | "" | null | undefined)[] }) {
  return (
    <dl className="grid gap-x-6 gap-y-1.5 sm:grid-cols-[minmax(8rem,auto)_minmax(0,1fr)]">
      {rows.map(
        (row) =>
          row && (
            <div key={row[0]} className="sm:contents">
              <dt className="text-text-2">{row[0]}</dt>
              <dd className="min-w-0">{row[1]}</dd>
            </div>
          ),
      )}
    </dl>
  );
}

export function Disclosure({
  summary,
  children,
  ...props
}: ComponentProps<"details"> & { summary: ReactNode }) {
  return (
    <details {...props}>
      <summary className="inline-flex min-h-6 items-center gap-1 rounded-control font-semibold">
        <Icon name="chevron" size={14} className="chevron shrink-0 text-text-2 transition-[rotate]" />
        <span className="min-w-0 wrap-anywhere">{summary}</span>
      </summary>
      <div className="mt-2 pl-[18px]">{children}</div>
    </details>
  );
}

/** Arrow keys walk the rows they are pressed in; Enter opens, as on any link. */
export function walk(event: KeyboardEvent<HTMLElement>) {
  const step = event.key === "ArrowDown" ? 1 : event.key === "ArrowUp" ? -1 : 0;
  if (!step || event.metaKey || event.ctrlKey || event.altKey) return;
  const rows = [...event.currentTarget.querySelectorAll<HTMLElement>("[data-row]")];
  const at = rows.indexOf(document.activeElement as HTMLElement);
  if (at < 0) return;
  event.preventDefault();
  rows[Math.min(rows.length - 1, Math.max(0, at + step))]?.focus();
}

/** A table scrolls inside its own box, which the keyboard can reach. */
export function Table({ label, head, children }: { label: string; head: string[]; children: ReactNode }) {
  return (
    // biome-ignore lint/a11y/noNoninteractiveTabindex: A box that scrolls has to be reachable.
    <section aria-label={label} tabIndex={0} className="overflow-x-auto rounded-control">
      <table className="w-full border-collapse text-left" onKeyDown={walk}>
        <thead>
          <tr>
            {head.map((name) => (
              <th
                key={name}
                scope="col"
                className="border-b border-separator px-2 py-1.5 text-callout font-semibold whitespace-nowrap text-text-2"
              >
                {name}
              </th>
            ))}
          </tr>
        </thead>
        <tbody className="[&_td]:border-b [&_td]:border-separator [&_td]:px-2 [&_td]:py-2 [&_td]:align-top [&_tr:last-child_td]:border-0">
          {children}
        </tbody>
      </table>
    </section>
  );
}

// ── Forms ────────────────────────────────────────────────────────────────────────────────────

const BOX = "min-h-8 w-full min-w-0 rounded-control border border-separator bg-surface px-2 py-1 text-text";

/** What `name` was refused for, so its field can say it. */
export const refusedAt = (problem: Problem | undefined, name: string) =>
  problem?.field === name ? (problem.reason ? say(problem.reason) : t.problems.invalid) : undefined;

type Labelled = { label: string; hint?: ReactNode; error?: string };
function Labels({ id, label, hint, error, children }: Labelled & { id: string; children: ReactNode }) {
  return (
    <div className="grid content-start gap-1">
      <label htmlFor={id} className="text-callout text-text-2">
        {label}
      </label>
      {children}
      {hint && (
        <p id={`${id}-hint`} className="text-callout text-text-2">
          {hint}
        </p>
      )}
      {error && (
        <p id={`${id}-error`} className="flex items-start gap-1 text-callout font-semibold text-critical">
          <Icon name="warn" size={14} className="shrink-0" />
          {error}
        </p>
      )}
    </div>
  );
}
const described = (id: string, hint?: ReactNode, error?: string) => ({
  "aria-describedby": [hint && `${id}-hint`, error && `${id}-error`].filter(Boolean).join(" ") || undefined,
  "aria-invalid": error ? true : undefined,
});

export function Field({ label, hint, error, ...input }: ComponentProps<"input"> & Labelled) {
  const id = useId();
  return (
    <Labels {...{ id, label, hint, error }}>
      <input
        id={id}
        type="text"
        autoComplete="off"
        spellCheck={false}
        className={BOX}
        {...described(id, hint, error)}
        {...input}
      />
    </Labels>
  );
}
export function Area({ label, hint, error, ...area }: ComponentProps<"textarea"> & Labelled) {
  const id = useId();
  return (
    <Labels {...{ id, label, hint, error }}>
      <textarea id={id} rows={3} className={BOX} {...described(id, hint, error)} {...area} />
    </Labels>
  );
}
export function Select({
  label,
  hint,
  error,
  options,
  empty,
  ...select
}: ComponentProps<"select"> & Labelled & { options: (readonly [string, string])[]; empty?: string }) {
  const id = useId();
  return (
    <Labels {...{ id, label, hint, error }}>
      <select id={id} className={BOX} {...described(id, hint, error)} {...select}>
        {empty && <option value="">{empty}</option>}
        {options.map(([value, name]) => (
          <option key={value} value={value}>
            {name}
          </option>
        ))}
      </select>
    </Labels>
  );
}

/** Fields that keep what was typed when the answer is a refusal; `send` takes them by name. */
export function Form({
  send,
  children,
  className = "",
  ...props
}: Omit<ComponentProps<"form">, "onSubmit"> & { send: (fields: Record<string, string>) => void }) {
  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const fields: Record<string, string> = {};
    for (const [name, value] of new FormData(event.currentTarget))
      if (typeof value === "string") fields[name] = value;
    send(fields);
  }
  return (
    <form onSubmit={submit} className={`grid gap-3 ${className}`} {...props}>
      {children}
    </form>
  );
}

export const Submit = ({
  busy,
  children,
  look = "strong",
  ...props
}: ComponentProps<typeof Button> & { busy?: boolean }) => (
  <Button type="submit" look={look} disabled={busy} aria-busy={busy || undefined} {...props}>
    {children}
  </Button>
);

/** A choice of a few, one of them on. */
export function Segments<T extends string>({
  label,
  value,
  options,
  choose,
}: {
  label: string;
  value: T;
  options: readonly (readonly [T, string])[];
  choose: (value: T) => void;
}) {
  return (
    <fieldset className="no-print inline-flex max-w-full flex-wrap gap-0.5 justify-self-start rounded-control bg-fill p-0.5">
      <legend className="sr-only">{label}</legend>
      {options.map(([key, name]) => (
        <button
          key={key}
          type="button"
          aria-pressed={key === value}
          onClick={() => choose(key)}
          className="min-h-7 rounded-[8px] px-2.5 text-callout text-text-2 aria-pressed:bg-surface-raised aria-pressed:font-semibold aria-pressed:text-text"
        >
          {name}
        </button>
      ))}
    </fieldset>
  );
}

// ── The four states of a view ────────────────────────────────────────────────────────────────

/** What will appear here, and the one step that makes it appear. */
export function Empty({ title, children }: { title: ReactNode; children?: ReactNode }) {
  return (
    <div className="grid justify-items-start gap-2 py-4 text-text-2">
      <h2 className="text-title3 font-semibold text-text">{title}</h2>
      {children}
    </div>
  );
}

const WIDTHS = ["w-2/5", "w-4/5", "w-3/5", "w-3/4"];
export function Loading({ rows = 4 }: { rows?: number }) {
  return (
    <div aria-busy="true">
      <p role="status" className="sr-only">
        {t.states.loading}
      </p>
      <div aria-hidden="true" className="skeleton grid gap-3 py-2">
        {Array.from({ length: rows }, (_, i) => (
          // biome-ignore lint/suspicious/noArrayIndexKey: The bars are identical and never reorder.
          <div key={i} className={`h-4 rounded-control bg-fill-strong ${WIDTHS[i % 4]}`} />
        ))}
      </div>
    </div>
  );
}

const OWNERS = "deskd";
/** What a refusal means and what to do next. */
export function why(problem: Problem): string {
  if (problem.reason) return say(problem.reason);
  const words = t.problems[problem.code];
  return typeof words === "function" ? words(problem.owner ?? OWNERS) : words;
}

/** What failed, why, and the next step. */
export function Failure({
  problem,
  says = {},
  children,
}: {
  problem: Problem;
  /** This view's own words for a code. */
  says?: { [K in Problem["code"]]?: string };
  children?: ReactNode;
}) {
  return (
    <div role="alert" className="grid justify-items-start gap-2">
      <Notice tone="critical" title={problem.code === "unconfirmed" ? t.problems.unsure : t.problems.title}>
        {says[problem.code] ?? why(problem)}
      </Notice>
      {children}
    </div>
  );
}

/** A view of one read: its skeleton, its refusal, or what `children` makes of it. */
export function Shown<T>({
  read,
  says,
  rows,
  children,
}: {
  read: Read<T>;
  says?: ComponentProps<typeof Failure>["says"];
  rows?: number;
  children: (data: T) => ReactNode;
}) {
  if (!read.data)
    return read.problem ? (
      <Failure problem={read.problem} says={says}>
        <Button icon="renew" onClick={read.again}>
          {t.states.again}
        </Button>
      </Failure>
    ) : (
      <Loading rows={rows} />
    );
  return (
    <>
      {read.stale && (
        <div role="status">
          <Notice tone="critical">{t.states.stale}</Notice>
        </div>
      )}
      {children(read.data)}
    </>
  );
}

/**
 * The refusal of a call that was sent. When a confirmation got no answer, the first step is to look
 * (`check`), the second to send exactly the same again.
 */
export function Refusal<I, O>({
  act,
  says,
  check,
}: {
  act: Act<I, O>;
  says?: ComponentProps<typeof Failure>["says"];
  check?: { words: string; go: () => void };
}) {
  const { problem } = act;
  if (!problem) return null;
  return (
    <Failure problem={problem} says={says}>
      {problem.code === "unconfirmed" && (
        <Row>
          {check && <Button onClick={check.go}>{check.words}</Button>}
          <Button icon="renew" onClick={act.repeat}>
            {t.problems.same}
          </Button>
        </Row>
      )}
    </Failure>
  );
}

/** Back from a review to its form. The confirmation of the old review goes with it. */
export const Revise = ({
  review,
  confirm,
}: {
  review: { reset: () => void };
  confirm: { busy: boolean; reset: () => void };
}) => (
  <Button
    disabled={confirm.busy}
    onClick={() => {
      confirm.reset();
      review.reset();
    }}
  >
    {t.common.change}
  </Button>
);

/** What is missing from what is shown. */
export const Partial = ({ children }: { children: ReactNode }) => (
  <p className="flex items-start gap-1.5 text-callout text-text-2">
    <Icon name="info" size={14} className="mt-px shrink-0" />
    <span>{children}</span>
  </p>
);

/** Copies `text`; when the browser refuses, it says what to do instead. */
export function Copy({ text, label = t.common.copy }: { text: string; label?: string }) {
  const [said, setSaid] = useState("");
  const timer = useRef(0);
  useEffect(() => () => window.clearTimeout(timer.current), []);
  async function copy() {
    try {
      await navigator.clipboard.writeText(text);
      setSaid(t.common.copied);
    } catch {
      setSaid(t.common.copyRefused);
    }
    timer.current = window.setTimeout(() => setSaid(""), 4000);
  }
  return (
    <span className="no-print inline-flex flex-wrap items-center gap-2">
      <Button icon="copy" onClick={() => void copy()}>
        {label}
      </Button>
      <span role="status" className="text-callout text-text-2">
        {said}
      </span>
    </span>
  );
}
