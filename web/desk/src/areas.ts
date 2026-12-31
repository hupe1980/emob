import type { Session } from "./api/schema.ts";
import type { IconName } from "./design/Icon";
import type { t } from "./words.ts";

export type Area = keyof typeof t.areas;
type Group = keyof typeof t.groups;

/** Every workspace: its address, its icon, and the grant without which it would only refuse. */
export const AREAS: Record<
  Area,
  { href: string; icon: IconName; group: Group; grant?: "write" | "finance" | "privacy" }
> = {
  today: { href: "/", icon: "tray", group: "operations" },
  stations: { href: "/stations", icon: "grid", group: "operations" },
  sites: { href: "/sites", icon: "tune", group: "operations" },
  lookup: { href: "/lookup", icon: "search", group: "operations" },
  contracts: { href: "/contracts", icon: "doc", group: "customers" },
  access: { href: "/customer-access", icon: "person", group: "customers", grant: "write" },
  erasure: { href: "/customer-erasure", icon: "blocked", group: "customers", grant: "privacy" },
  months: { href: "/retail-invoices", icon: "check", group: "billing" },
  credits: { href: "/line-credits", icon: "undo", group: "billing", grant: "finance" },
  invoices: { href: "/invoices", icon: "doc", group: "billing", grant: "finance" },
  handovers: { href: "/handovers", icon: "flow", group: "billing", grant: "finance" },
  feedBack: { href: "/feed-back", icon: "renew", group: "operations" },
  quota: { href: "/quota", icon: "sparkle", group: "billing" },
  roaming: { href: "/roaming", icon: "external", group: "network" },
  reliability: { href: "/reliability", icon: "bars", group: "network" },
};

export const areasOf = (session: Session) =>
  (Object.keys(AREAS) as Area[]).filter((area) => {
    const { grant } = AREAS[area];
    return !grant || session[grant];
  });
