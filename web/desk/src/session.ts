// Who is signed in and what they may do. deskd refuses what a grant does not allow; the desk only
// leaves out the controls that would be refused.
import { createContext, useContext } from "react";
import type { Session } from "./api/schema.ts";
import { t } from "./words.ts";

export const SessionContext = createContext<Session>({
  name: null,
  people: {},
  write: false,
  finance: false,
  privacy: false,
  zone: "Europe/Berlin",
  billing_zone: "Europe/Berlin",
});
export const useSession = () => useContext(SessionContext);

/**
 * What to call whoever a record names. It holds a person's digest, never their name; deskd knows
 * the names of those who signed in lately, and the start of the digest tells the others apart.
 */
export function called(by: string, people: Session["people"]): string {
  const [kind, id = ""] = by.split(/:(.*)/s);
  if (kind === "operator") return people[id] ?? t.who.person(id.slice(0, 8));
  if (kind === "agent") return t.who.agent(id);
  return by;
}
export function useWho() {
  const { people } = useSession();
  return (by: string) => called(by, people);
}
