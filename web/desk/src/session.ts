// Who is signed in and what they may do. deskd refuses what a grant does not allow; the desk only
// leaves out the controls that would be refused.
import { createContext, useContext } from "react";
import type { Session } from "./api/schema.ts";

export const SessionContext = createContext<Session>({
  write: false,
  finance: false,
  privacy: false,
  zone: "Europe/Berlin",
});
export const useSession = () => useContext(SessionContext);
