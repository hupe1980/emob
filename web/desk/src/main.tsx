import { Component, type ReactNode, useEffect, useRef } from "react";
import { createRoot } from "react-dom/client";
import { useEnded, useRead } from "./api/client.ts";
import type { Session } from "./api/schema.ts";
import { AREAS } from "./areas";
import { setBillingZone, setZone } from "./format.ts";
import { followFragment, forget, useAddress } from "./navigation";
import { begin, usePreferences } from "./preferences";
import { Page, SignOut } from "./Shell";
import { SessionContext } from "./session";
import { Button, ButtonLink, Empty, Notice, Shown } from "./ui";
import { Contracts } from "./views/Contracts";
import { Credits } from "./views/Credits";
import { CustomerAccess } from "./views/CustomerAccess";
import { CustomerErasure } from "./views/CustomerErasure";
import { FeedBack, FeedBackMonth, FeedBackSitePage } from "./views/FeedBack";
import { Gallery } from "./views/Gallery";
import { Handovers } from "./views/Handovers";
import { Invoice, Invoices } from "./views/Invoices";
import { Lookup } from "./views/Lookup";
import { MonthClose } from "./views/MonthClose";
import { Quota } from "./views/Quota";
import { Reliability } from "./views/Reliability";
import { Roaming } from "./views/Roaming";
import { SessionEvidence } from "./views/SessionEvidence";
import { Site, Sites } from "./views/Sites";
import { Station } from "./views/Station";
import { StationForm } from "./views/StationForm";
import { Stations } from "./views/Stations";
import { Today } from "./views/Today";
import { Withdrawal } from "./views/Withdrawal";
import { t } from "./words.ts";
import "./desk.css";

function Missing() {
  return (
    <Page title={t.states.missing}>
      <Empty title={t.states.missing}>
        <p>{t.states.missingHint}</p>
        <ButtonLink href={AREAS.today.href} strong>
          {t.states.home}
        </ButtonLink>
      </Empty>
    </Page>
  );
}

/** The path of a view, with the one name it may carry. */
const VIEWS: [RegExp, (url: URL, name: string) => ReactNode][] = [
  [/^\/$/, (url) => <Today url={url} />],
  [/^\/stations$/, (url) => <Stations url={url} />],
  [/^\/stations\/new$/, () => <StationForm />],
  [/^\/station\/([^/]+)$/, (_, id) => <Station key={id} identity={id} />],
  [/^\/station\/([^/]+)\/edit$/, (_, id) => <StationForm key={id} identity={id} />],
  [/^\/sessions\/(\d+)$/, (_, at) => <SessionEvidence key={at} position={at} />],
  [/^\/sites$/, () => <Sites />],
  [/^\/sites\/([^/]+)$/, (_, id) => <Site key={id} id={id} />],
  [/^\/lookup$/, () => <Lookup />],
  [/^\/contracts$/, () => <Contracts />],
  [/^\/contracts\/withdrawal$/, () => <Withdrawal />],
  [/^\/retail-invoices$/, () => <MonthClose />],
  [/^\/line-credits$/, () => <Credits />],
  [/^\/invoices$/, (url) => <Invoices url={url} />],
  [/^\/invoices\/([^/]+)$/, (url, number) => <Invoice key={number} number={number} url={url} />],
  [/^\/handovers$/, (url) => <Handovers url={url} />],
  [/^\/feed-back$/, (url) => <FeedBack url={url} />],
  [/^\/feed-back\/([^/]+)$/, (_, id) => <FeedBackSitePage key={id} id={id} />],
  [
    /^\/feed-back\/([^/]+)\/\d{4}-\d{2}$/,
    (url, site) => {
      const period = url.pathname.slice(-7);
      return <FeedBackMonth key={site + period} site={site} period={period} />;
    },
  ],
  [/^\/quota$/, (url) => <Quota url={url} />],
  [/^\/customer-access$/, () => <CustomerAccess />],
  [/^\/customer-erasure$/, () => <CustomerErasure />],
  [/^\/roaming$/, () => <Roaming />],
  [/^\/reliability$/, (url) => <Reliability url={url} />],
  [/^\/gallery$/, () => <Gallery />],
];

function View({ url }: { url: URL }) {
  for (const [path, view] of VIEWS) {
    const found = path.exec(url.pathname);
    if (!found) continue;
    try {
      return view(url, decodeURIComponent(found[1] ?? ""));
    } catch {
      break;
    }
  }
  return <Missing />;
}

/** A fault in a view leaves the frame standing and says so. */
class Guard extends Component<{ at: string; children: ReactNode }, { broke?: string }> {
  state: { broke?: string } = {};
  static getDerivedStateFromError() {
    return { broke: window.location.pathname };
  }
  componentDidUpdate(before: { at: string }) {
    if (before.at !== this.props.at && this.state.broke) this.setState({ broke: undefined });
  }
  render() {
    if (!this.state.broke) return this.props.children;
    return (
      <Page title={t.states.broken}>
        <Empty title={t.states.broken}>
          <p>{t.states.brokenHint}</p>
          <Button look="strong" onClick={() => window.location.reload()}>
            {t.states.reload}
          </Button>
        </Empty>
      </Page>
    );
  }
}

/** A page outside the frame, for somebody the desk shows nothing to. */
function Outside({ title, children }: { title: string; children: ReactNode }) {
  const heading = useRef<HTMLHeadingElement>(null);
  useEffect(() => heading.current?.focus(), []);
  useEffect(() => {
    document.title = `${title} · ${t.brand}`;
  }, [title]);
  return (
    <>
      <header className="flex h-(--topbar) items-center border-b border-separator px-4 font-semibold">
        {t.brand}
      </header>
      <main className="mx-auto grid max-w-(--page-reading) justify-items-start gap-3 p-4">
        <h1 ref={heading} tabIndex={-1} className="text-title1 font-semibold outline-none">
          {title}
        </h1>
        {children}
      </main>
    </>
  );
}

const SIGNED_OUT = "/signed-out";

/** The session is over: every view is gone, and with it what it held. Nothing is sent again. */
function SignedOut({ url }: { url: URL }) {
  useEffect(forget, []);
  // Whoever signed out starts at the front page; whoever a session ended for goes on where it did.
  const left = url.pathname === SIGNED_OUT;
  const why = left && url.searchParams.get("why");
  return (
    <Outside title={t.signedOut.title}>
      {left ? (
        (why === "failed" || why === "unavailable") && <Notice tone="critical">{t.signedOut[why]}</Notice>
      ) : (
        <p className="measure text-text-2">{t.signedOut.hint}</p>
      )}
      <a
        href={`/signin?${new URLSearchParams({ to: left ? "/" : url.pathname + url.search })}`}
        className="tap font-semibold"
      >
        {t.signedOut.signIn}
      </a>
    </Outside>
  );
}

function Desk({ url }: { url: URL }) {
  const session = useRead<Session>("/session");
  const zone = session.data?.zone;
  if (zone) setZone(zone);
  if (session.data) setBillingZone(session.data.billing_zone);
  const ready = Boolean(session.data);
  useEffect(() => (ready ? followFragment(url.href) : undefined), [ready, url.href]);
  if (session.problem?.code === "no_role")
    return (
      <Outside title={t.noRole.title}>
        <p className="measure text-text-2">{t.noRole.hint}</p>
        <SignOut />
      </Outside>
    );
  if (!session.data)
    return (
      <main className="mx-auto max-w-(--page-reading) p-4">
        <h1 className="sr-only">{t.brand}</h1>
        <Shown read={session}>{() => null}</Shown>
      </main>
    );
  return (
    <SessionContext value={session.data}>
      <Guard at={url.pathname}>
        <View url={url} />
      </Guard>
    </SessionContext>
  );
}

function App() {
  const url = useAddress();
  usePreferences();
  const over = useEnded();
  return over || url.pathname === SIGNED_OUT ? <SignedOut url={url} /> : <Desk url={url} />;
}

begin();
const root = document.getElementById("root");
if (root) createRoot(root).render(<App />);
