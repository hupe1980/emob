// Generated from services/deskd/desk-api.schema.json by `npm run gen`. Do not edit.
/** A refusal. */
export type Problem = { code: Code; owner: string | null; field: string | null; reason: Text | null };
/** Why the desk refused, as the code its words are kept under. */
export type Code = "read_only" | "other_origin" | "invalid" | "denied" | "desk_denied" | "not_found" | "conflict" | "changed" | "refused" | "unavailable" | "unconfirmed";
/** One sentence in both languages of the desk. */
export type Text = { de: string; en: string };
/** `GET /api/session`: what this operator may do, and where the desk is. */
export type Session = { write: boolean; finance: boolean; privacy: boolean; zone: string };
/** `GET /api/today`. */
export type Today = { now: string; csmsd: FleetReading; billd: BilldReading; roamd: RoamdReading; publication: DeliveryReading | null; duties: Array<Duty>; journals: Array<Journal> };
/** What one daemon said, or since when it has said nothing. */
export type FleetReading = { state: "up"; view: Fleet } | { state: "down"; since: string; why: Text };
/** What `csmsd` said. */
export type Fleet = { station_count: number; today: Window; week: Window; days: Array<Day>; refused: PageOfRefusal; silent: PageOfStation; networks: Array<NetworkShare>; agent_holds: PageOfAgentHold };
/** The rate over a span of days. */
export type Window = { estate: RateView; worst: Array<Weak> };
/** A success rate: the figure and what it is made of. */
export type RateView = { attempted: number; billed: number; percent: string | null; failed: Array<Failed> };
/** One cause and how often. */
export type Failed = { cause: Text; by_driver: boolean; count: number };
/** One point's rate. */
export type Weak = { point: string; rate: RateView };
/** One civil day. */
export type Day = { date: string; rate: RateView };
/** One page of a list, newest first, and the cursor for the older ones. */
export type PageOfRefusal = { total: number; items: Array<Refusal>; older: number | null };
/** One refused session. */
export type Refusal = { position: number; identity: string; transaction: string; why: Explanation };
/** Why a session was refused. */
export type Explanation = { headline: Text; cite: string | null; findings: Array<Explained>; diagnostics: Array<string>; omitted_findings: number; omitted_reasons: number };
/** One finding, as the desk opens it under "Warum?". */
export type Explained = { what: Text; cite: string; takes: Text; detail: string; fix: Text };
/** One page of a list, newest first, and the cursor for the older ones. */
export type PageOfStation = { total: number; items: Array<Station>; older: number | null };
/** One silent station. */
export type Station = { identity: string; evse: string; heartbeat_secs: number; silent_since: string; network: string | null; carrier: string | null; note: string | null; reserved_until: string | null };
/** One mobile network with a silent station (spec 022). */
export type NetworkShare = { network: string; carrier: string | null; silent: number; stations: number };
/** One page of a list, newest first, and the cursor for the older ones. */
export type PageOfAgentHold = { total: number; items: Array<AgentHold>; older: number | null };
/** An agent's command a station has not answered: it holds the station. */
export type AgentHold = { station: string; tool: string; agent: string; at: string };
/** What one daemon said, or since when it has said nothing. */
export type BilldReading = { state: "up"; view: Billd } | { state: "down"; since: string; why: Text };
/** `GET /v1/billd/today`. */
export type Billd = { invoices: PageOfDocument; handovers: PageOfHandover };
/** One page of a list, newest first, and the cursor for the older ones. */
export type PageOfDocument = { total: number; items: Array<Document>; older: number | null };
/** One document. */
export type Document = { number: string; total: string; submission: Submission };
/** `billd`'s `Submission`. */
export type Submission = "issued" | { accepted: object } | { rejected: { reason: string } };
/** One page of a list, newest first, and the cursor for the older ones. */
export type PageOfHandover = { total: number; items: Array<Handover>; older: number | null };
/** One handover to the account system. */
export type Handover = { reference: string; account: string; kind: string; period: string | null; state: string; reason: string | null };
/** What one daemon said, or since when it has said nothing. */
export type RoamdReading = { state: "up"; view: Roamd } | { state: "down"; since: string; why: Text };
/** `GET /v1/roamd/today`. */
export type Roamd = { consignments: PageOfConsignment; collisions: PageOfCollision };
/** One page of a list, newest first, and the cursor for the older ones. */
export type PageOfConsignment = { total: number; items: Array<Consignment>; older: number | null };
/** One consignment. */
export type Consignment = { key: string; recipient: string; delivery: string; reason: string | null };
/** One page of a list, newest first, and the cursor for the older ones. */
export type PageOfCollision = { total: number; items: Array<Collision>; older: number | null };
/** One uid two or more partners hold. `roamd` never sends the uid. */
export type Collision = { card: string; last4: string; holders: Array<string>; since: string; last: Tap | null };
/** What came of a tap on a shared uid. */
export type Tap = { outcome: string; party: string | null; at: string };
/** What one daemon said, or since when it has said nothing. */
export type DeliveryReading = { state: "up"; view: Delivery } | { state: "down"; since: string; why: Text };
/** Direct dynamic-offer receipt and cumulative delivery evidence from poid. */
export type Delivery = { static_attempts: number | null; static_last_attempt: string | null; static_accepted_at: string | null; snapshot_at: string | null; accepted_at: string | null; pending_since: string | null; last_source_change: string | null; last_measured_at: string | null; attempts: number | null; last_attempt: string | null; changes: number; missed_deadlines: number; problem: string | null };
/** A duty that starts within [`DUTY_HORIZON_DAYS`]. */
export type Duty = { id: string; title: Text; citation: string; binds: Text; from: string; days: number };
/** One daemon's journal, as the witness holds it. */
export type Journal = { daemon: string; position: number; at: string; key_from_estate: boolean; alarm: Alarm | null };
/** A head that went wrong (SR-098). */
export type Alarm = { word: Text; says: Text };
/** `GET /api/stations`. */
export type StationList = { total: number; items: Array<Row>; limit: number; map: Map | null };
/** One row of `csmsd`'s search. */
export type Row = { identity: string; evse: string; ocpp: string; presence: string; vendor: string | null; model: string | null; firmware: string | null; network: string | null; carrier: string | null; reserved_until: string | null };
/** A map of the desk: the outline and what lies on it, in one plane of 1000 by `height` units. */
export type Map = { width: number; height: number; land: string; points: Array<MapPoint>; cells: Array<MapCell> };
/** One station. */
export type MapPoint = { identity: string; presence: string; x: number; y: number };
/** One cell. */
export type MapCell = { area: string; x: number; y: number; stations: number; silent: number };
/** The onboarding form, as the desk sends it. */
export type Form = { version: string; identity: string; ocpp: string; security_profile: string; evse: string; rated_power_kw: string; connector: string; publicly_accessible: boolean; fully_renewable: boolean | null; show_price: boolean; tariff: string; location_id: string; location_name: string; street: string; house_number: string; postal_code: string; city: string; country: string; latitude: string; longitude: string; time_zone: string; commissioned: string; receipt_display_minutes: string; reason: string };
/** The installer sheet: everything a technician types into the station, the password this once. */
export type Sheet = { identity: string; url: string | null; ocpp: string; security_profile: string; password: string | null };
/** `GET /api/stations/{identity}`. */
export type StationView = { station: StationPage; today: RateView | null; week: RateView | null; map: Map | null; misplaced: Misplaced | null; price_page: string | null };
/** `csmsd`'s station view, as this page reads it. */
export type StationPage = { version: string; identity: string; evse: string; ocpp: string; security_profile: number; rated_power_kw: string; commissioned: string | null; publicly_accessible: boolean; fully_renewable: boolean | null; show_price: boolean; station_tariff: StationTariff | null; tariff: string; connector: string; receipt_display_minutes: number | null; notes: Array<Note>; agent_holds: Array<AgentHold>; reservation: Held | null; price: Price | null; location: Place | null; presence: Presence | null; reported_identity: Reported | null; firmware_history: Array<Change>; meters: Array<Meter>; reports: Array<Report>; boots_7d: number; recent: Array<Recent>; afir: Afir };
/** The result of trying to install the OCPP 2.1 default tariff. */
export type StationTariff = { version: string; facility_version: number; boot: string; at: string; outcome: string; retry: boolean };
/** An operator's note. */
export type Note = { number: number; by: string; text: string; at: string };
/** A reservation holding the point. */
export type Held = { number: number; card: string; until: string; by: string };
/** The price in force, as the price page shows it. */
export type Price = { line: Text; preisstand: string };
/** Where a station stands, as the registry holds it. */
export type Place = { id: string; name: string; street: string; house_number: string; postal_code: string; city: string; country: string; latitude: string; longitude: string; time_zone: string };
/** Presence. */
export type Presence = { state: string; since: string; last_heard: string | null };
/** The station's word at boot. */
export type Reported = { vendor: string; model: string; serial: string | null; firmware: string | null; network: string | null; carrier: string | null; at: string };
/** A firmware change. */
export type Change = { at: string; component: string; from: string | null; to: string };
/** A meter, as it signs. */
export type Meter = { evse: string; vendor: string | null; model: string | null; serial: string | null; firmware: string | null; gateway_version: string | null; since: string; key_registered: boolean; registered_key: RegisteredKey | null };
/** A registered meter key as received from its owner. */
export type RegisteredKey = { curve: string; sec1: string };
/** A report. */
export type Report = { at: string; kind: string; status: string | null; event: string | null; detail: string | null };
/** A session. */
export type Recent = { position: number; transaction: string; at: string; billed: boolean; receipt: string | null };
/** What a point has shown in operation of the duties binding from 1 January 2027 (spec 058). */
export type Afir = { card: Shown; iso15118_2: Shown; iso15118_20: Shown };
/** How often, first and last. */
export type Shown = { count: number; first: string | null; last: string | null };
/** Coordinates outside the station's country (spec 022): a warning and never a refusal, because the outline is simplified. */
export type Misplaced = { swapped: boolean };
/** `GET /api/sessions/{position}`: one outcome and what it stands on. */
export type SessionView = { position: number; identity: string; station_registered: boolean; transaction: string; billed: boolean; why: Explanation | null; started_at: string | null; ended_at: string | null; decided_at: string; observed_frames: number; missing_frames: number; complete: boolean; card_reference: string | null; receipt: string | null };
/** `POST /api/lookup`. */
export type Matches = { found: "sessions"; items: Array<SessionMatch>; next: string | null } | { found: "cards"; items: Array<Card>; next: string | null } | { found: "card"; card: Card };
/** One session that matches. */
export type SessionMatch = { position: number; identity: string; transaction: string; decided_at: string };
/** One card, as its provider knows it. */
export type Card = { reference: string; visual: string; blocked: boolean; retired: boolean; history: Array<CardChange> };
/** A decision that took effect. */
export type CardChange = { operation: string; reference: string; visual: string; blocked: boolean; reason: string; actor: string; reviewed_at: string; at: string };
/** What a decision would do. */
export type CardReview = { operation: string; reference: string; visual: string; blocked: boolean; reason: string; expires_at: string; effect: Effect; offline_cache: Cache };
export type Effect = "refuse_online" | "evaluate_contract";
/** A station without a connection keeps what it has: a decision never says otherwise. */
export type Cache = "unchanged";
/** `GET /api/contracts`: what an enrolment chooses from. */
export type Enrolment = { accounts: Array<AccountChoice>; offers: Array<OfferChoice>; orders: Array<WaitingOrder> | null };
/** A billing account to choose. */
export type AccountChoice = { id: string; kind: AccountKind };
/** Who a billing account is for. */
export type AccountKind = "private" | "fleet";
/** An offer a card can be enrolled under. */
export type OfferChoice = { point: string; provider: string; plan: string; name: string };
/** An order that waits for a card. */
export type WaitingOrder = { sender: string; client_reference: string; item: string; offer: string | null };
/** `POST /api/contracts/preview`: what a confirmation would issue. */
export type EnrolmentReview = { account: string; card: string; operation: string; offer: OfferView; expires_at: string };
/** Prices as the driver agrees to them, gross. */
export type OfferView = { name: string; provider: string; plan: string; point: string; prices: Array<PriceLine>; monthly: string; currency: string; vat: string; energy_fee: string; session_fee: string; roaming_fee: string; from: string; until: string | null; version: string; reference: string };
/** One component of a price. */
export type PriceLine = { per: Per; amount: string };
/** What a price is charged by. */
export type Per = "energy" | "session" | "charging_minute" | "parking_minute";
/** `POST /api/contracts/lookup`: one agreement and what became of it. */
export type Agreement = { reference: string; emaid: string; account: string | null; card: string; card_reference: string; actor: string; at: string; offer: OfferView; change: AgreementChange | null; withdrawal: Stage | null };
/** A change that took effect. */
export type AgreementChange = { operation: string; agreement: string; action: ChangeKind; account: string; previous_card: string; current_card: string | null; actor: string; at: string };
/** What is changed. */
export type ChangeKind = "replace" | "end";
/** Where a case stands. */
export type Stage = "received" | "held" | "approved" | "declined";
/** What a change would do. */
export type ChangeReview = { agreement: string; action: ChangeKind; operation: string; account: string; current_card: string; replacement_card: string | null; expires_at: string };
/** `POST /api/contracts/withdrawal/lookup`: the agreement's case, or none yet. */
export type WithdrawalFile = { agreement: string; case: WithdrawalCase | null };
/** One withdrawal. */
export type WithdrawalCase = { agreement: string; account: string; offer_reference: string; accepted_at: string; request_ref: string; received_at: string; channel: Channel; recorded_by: string; stage: Stage; decision: WithdrawalDecision | null };
/** How a declaration arrived. */
export type Channel = "email" | "letter" | "phone" | "in_person" | "other";
/** A decision that took effect. */
export type WithdrawalDecision = { agreement: string; outcome: Outcome; evidence_ref: string; billing: Billing; actor: string; at: string; operation: string };
/** What staff decide. */
export type Outcome = "hold" | "approve" | "decline";
/** Whether somebody has to look at what was billed. */
export type Billing = "unaffected" | "review_required";
/** What a decision would do. */
export type WithdrawalReview = { operation: string; agreement: string; outcome: Outcome; evidence_ref: string; billing: Billing; blocks_online: boolean; expires_at: string };
/** `GET /api/accounts`. */
export type AccountList = { accounts: Array<AccountChoice> };
/** `POST /api/months/{review,lookup,close}`. */
export type MonthView = { account: string; period: string; state: MonthState; review: string | null; revision: number | null; currency: string; net: string; tax: string; gross: string; rounding: string; payable: string; lines: Array<MonthLine>; withheld: Array<Unbilled>; set_aside: Array<Unbilled> };
/** Where a month stands. */
export type MonthState = "ready" | "held" | "closed";
/** One line of the month. */
export type MonthLine = { kind: LineKind; agreement: string; source: string; offer: string; net: string; tax: string; gross: string; cpo: string | null; cpo_net: string | null; cpo_gross: string | null };
/** What a line bills. */
export type LineKind = "monthly" | "session";
/** Something that is not billed, and the code of why. */
export type Unbilled = { source: string; reason: string };
/** `POST /api/credits/lines`. */
export type MonthLines = { agreement: string | null; account: string; period: string; revision: number; currency: string; lines: Array<BilledLine>; next_page: number | null };
/** A handed-over line. */
export type BilledLine = { line: string; agreement: string | null; source: string; kind: string; description: string | null; gross: string; left: string; credit: string | null };
/** `POST /api/credits/review` and `/confirm`. */
export type CreditDecision = { account: string; period: string; line: string; amount: string; currency: string; left: string; state: CreditStage; review: string; credit: string | null };
/** Where a credit stands. */
export type CreditStage = "ready" | "credited";
/** `GET /api/handovers`. */
export type HandoverList = { items: Array<HandoverRow>; next: number | null };
/** One handover. */
export type HandoverRow = { reference: string; account: string; kind: string; period: string | null; state: string; status: number | null; reason: string | null; at: string; settled: string | null };
/** The code `empd` made: it keeps the hash, so this answer is the only copy. */
export type Invitation = { code: string; expires_at: string };
/** What one person may see in the portal. */
export type CustomerAccess = { subject: string; revision: number; accounts: Array<string>; agreements: Array<string> };
/** `GET /api/customer-erasure`: what other platforms asked for, due first. */
export type ErasureRequests = { items: Array<ErasureRequest> };
/** An erasure another platform asked for, as `empd` lists it. */
export type ErasureRequest = { sender: string; erasure: string; client_reference: string | null; reference: ErasureReference | null; expected_by: string; days_left: number; subjects: Array<string> };
/** Whom an erasure is about, in the sender's words. */
export type ErasureReference = { kind: string; id: string; scheme: string | null };
/** `POST /api/customer-erasure/{status,review,confirm}`. */
export type Erasure = { policy: Policy; subject: string; accounts: number; agreements: number; state: ErasureState; operation: string | null; actor: string | null; erased_at: string | null };
/** Each version names the exact data classes the review and the receipt show; another policy is no answer. */
export type Policy = "portal_access_v1";
/** Where an erasure stands. */
export type ErasureState = "active" | "ready" | "erased";
/** `GET /api/roaming`. A part `roamd` did not answer is `None`. */
export type Roaming = { partners: Array<Partner> | null; collisions: PageOfCollision | null; published: Published | null; sessions: Array<PartnerSession> | null };
/** One estate partner, as `roamd` reports it. */
export type Partner = { party: string; registered: boolean; roles: Array<string>; open: boolean; attempt: Attempt | null; cards: number; cards_read_at: string | null; pushed: Pushed | null };
/** The last attempt to register with a partner from emob's side. */
export type Attempt = { at: string; failed: string | null };
/** The last push to a partner. */
export type Pushed = { ok_at: string | null; failed: string | null; waiting: number };
/** What partners read of emob. */
export type Published = { locations: number; evses: number; tariffs: number; excluded: Array<Excluded> };
/** Something that cannot cross to a partner without being cut. */
export type Excluded = { what: string; reason: string };
/** A session at a partner's station. */
export type PartnerSession = { owner: string; id: string; status: string; kwh: string | null; card: string; evse: string };
/** `GET /api/reliability?month=YYYY-MM`. */
export type Reliability = { month: string; previous: string; next: string; from: string; to: string; hours: number; zone: string; method: string; position: number; percent: string | null; estate: RateView; unavailable: string | null; points: Array<PointShare>; days_with_outcomes: number; days: number; closed: boolean; external: Array<External>; public: PublicShare; review: string; published: Publication | null };
/** One point's month. */
export type PointShare = { identity: string; attempted: number; billed: number; percent: string | null };
/** A figure another method would give, and what it would need. */
export type External = { method: string; missing: Array<string> };
/** The public projection. `None` is withheld. */
export type PublicShare = { attempted: number | null; percent: string | null; causes: Array<Failed> | null; withheld: string | null };
/** The publication of a month. */
export type Publication = { by: string; at: string; current: boolean; page: string | null };
