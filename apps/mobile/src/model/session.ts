// What the phone knows of one session: its transcript, the terminal UI's state and catalog, the
// approvals waiting, and the few journal records that are not transcript (mode, model, usage).
import type {
  ApprovalInfo,
  ApprovalSummary,
  CatalogInfo,
  GoalInfo,
  KnownJournalEvent,
  ModelInfo,
  StateInfo,
} from "../protocol";
import { isObj } from "../util/guards";
import { EMPTY_TRANSCRIPT, TranscriptDraft, type Entry, type Transcript } from "./transcript";
import { ENGINES, MODES, PHASES, count, member } from "./enums";
import { SHORT_CHARS, consentCut, field, hasHidden, isAltered, isHubClipped, isMoreFiles } from "./text";

/** An approval waiting, with the request as the journal recorded it (empty when only the
 * terminal UI's state frame told of it). */
export interface PendingApproval extends ApprovalInfo {
  detail: string;
  /** The command or the detail is not whole: the phone cut it to fit, or the Mac sent it
   * shortened. The sheet says so, since Allow runs what the Mac has. */
  cut?: boolean;
  /** It holds a character drawn as a `\u{…}` token (a control, bidi or invisible character): it
   * is reviewed before it can be allowed, as a shortened one is, and the card opens its full
   * request before Allow. */
  altered?: boolean;
  /** The journal's record of it, whole, came: a state frame's shorter summary does not replace it. */
  journaled?: boolean;
}

/** The terminal UI's state without its approvals, which the view keeps (and updates from the
 * journal) in `approvals`. */
export type SessionState = Omit<StateInfo, "approvals">;

/** How the last turn ended, as the terminal UI's mascot tells it (crates/octet-tui/src/app.rs):
 * a completed turn finished, an interrupted one stopped, anything else (or an error) failed. */
export type TurnEnd = "finished" | "failed" | "stopped";

/** A fresh start (/new) the Mac took, as the journal boundary it falls on. */
export interface FreshStart {
  /** The divider's words. */
  text: string;
  /** The journals the session had when it was asked: the fresh conversation is the first one
   * that is not among them. */
  known: readonly string[];
  /** That journal, once a record came from it; null before. */
  journal: string | null;
}

export interface SessionView {
  transcript: Transcript;
  state: SessionState | null;
  catalog: CatalogInfo | null;
  approvals: PendingApproval[];
  /** The approvals the latest state frame listed, less those closed since. A replay from the
   * start keeps them on screen: the state frame and the replay's start reach the phone in
   * either order, and the approval's own record can be far down a long journal. */
  stated: PendingApproval[];
  mode: string | null;
  model: string | null;
  usage: string | null;
  /** Why the hub refused to stream this session, when it did for good. */
  failed: string | null;
  /** The session left the hub's list; this is what it left behind, held until released. */
  ended: boolean;
  /** The last `MAX_CLOSED` approvals closed, so that a stale state frame cannot bring one back. */
  closed: number[];
  /** The journals the hub listed for this session (newest last), plus any a record came from.
   * A new vendor process starts a new journal, and reuses approval ids: when this list changes,
   * `closed` is forgotten. */
  journals: string[];
  /** A replay from the start began and has brought no record yet. */
  replaying: boolean;
  /** While `replaying`, the entries shown before it began, so the screen does not flash empty
   * between the reset and the replay's first page; null otherwise. */
  held: Entry[] | null;
  /** Moves on at each replay from the start: what the screen keeps by entry key (the groups
   * opened) is forgotten, since keys start over. */
  epoch: number;
  /** How the last turn ended; null before one ends and while the next runs. */
  turn: TurnEnd | null;
  /** The `finished` records seen since the last replay from the start: the turns taken. Counted
   * here, not from the entries, which the view bounds and drops from the top. */
  turns: number;
  /** The last fresh start: its divider goes before the first record of its journal, and again
   * there on each replay from the start. Null for none. */
  fresh: FreshStart | null;
  /** The fresh start's divider is in the transcript as it is now (since the last replay from the
   * start). */
  freshShown: boolean;
}

export const EMPTY_VIEW: SessionView = {
  transcript: EMPTY_TRANSCRIPT,
  state: null,
  catalog: null,
  approvals: [],
  stated: [],
  mode: null,
  model: null,
  usage: null,
  failed: null,
  ended: false,
  closed: [],
  journals: [],
  replaying: false,
  held: null,
  epoch: 0,
  turn: null,
  turns: 0,
  fresh: null,
  freshShown: false,
};

/** One change to a session's view, in the order the hub sent it. */
export type Op =
  | { op: "event"; ev: KnownJournalEvent; journal?: string }
  /** The hub's `subscribed` frame listed these journals (oldest first). */
  | { op: "journals"; journals: readonly string[] }
  /** A replay from the start begins: the journal will bring everything again. */
  | { op: "reset" }
  /** The replay is over (the hub acked the subscribe): a hold still up ends, empty or not. */
  | { op: "replayed" }
  | { op: "state"; state: StateInfo }
  | { op: "catalog"; catalog: CatalogInfo }
  | { op: "failed"; reason: string | null }
  | { op: "ended"; ended: boolean }
  /** The Mac took a fresh start: its divider goes in the transcript before the first record of
   * the next journal. */
  | { op: "note"; text: string };

/** Approvals waiting, at most. */
export const MAX_APPROVALS = 32;
/** Closed approval IDs remembered. */
export const MAX_CLOSED = 256;
/** Journal ids remembered per session. */
export const MAX_JOURNALS = 64;
/** Bounds on what a hub can make the phone hold. */
const TEXT_CHARS = 8_000;
const DETAIL_CHARS = 16_000;
const MAX_FILES = 200;
const MAX_QUEUE = 8;
const MAX_MODELS = 500;
/** The hub's `models` frame: every provider's list, each at most 256. */
const MAX_START_MODELS = 1_024;
const MAX_MODES = 16;

const str = (x: unknown, limit: number): string => field(x, limit);
const optStr = (x: unknown, limit: number): string | null | undefined =>
  x === undefined ? undefined : x === null ? null : typeof x === "string" ? str(x, limit) : null;

/** A summary cleaned and bounded, drawn whole (`consentCut`: what it asks is consented to, so no
 * character of it is dropped), whether some of it is not whole (a field cut to fit, the hub's mark of
 * a cut, or the bridge's reduced edit: `["+N more"]`), and whether it holds a character drawn as a
 * token. */
function cleanSummary(raw: unknown): { summary: ApprovalSummary; cut: boolean; altered: boolean } {
  const s = isObj(raw) ? raw : {};
  let cut = false;
  const one = (x: unknown, limit: number, lines = false): string => {
    const got = consentCut(x, limit, lines);
    cut = cut || got.cut;
    return got.text;
  };
  const files = Array.isArray(s.files) ? s.files.slice(0, MAX_FILES).map((f) => one(f, SHORT_CHARS * 4)) : [];
  const out: ApprovalSummary = { action: one(s.action, TEXT_CHARS), files, scope: one(s.scope, SHORT_CHARS) };
  cut = cut || (files.length === 1 && isMoreFiles(files[0] ?? ""));
  if (typeof s.command === "string") {
    out.command = one(s.command, DETAIL_CHARS, true);
    cut = cut || isHubClipped(out.command);
  } else if (s.command !== undefined) out.command = null;
  if (s.cwd !== undefined) out.cwd = typeof s.cwd === "string" ? one(s.cwd, SHORT_CHARS * 4) : null;
  return { summary: out, cut, altered: isAltered(out) };
}

function cleanApprovals(raw: unknown, known: readonly PendingApproval[], closed: readonly number[]): PendingApproval[] {
  if (!Array.isArray(raw)) return [];
  const out: PendingApproval[] = [];
  for (const a of raw.slice(0, MAX_APPROVALS)) {
    if (!isObj(a) || typeof a.id !== "number" || !Number.isSafeInteger(a.id)) continue;
    const id = a.id;
    if (out.some((x) => x.id === id) || closed.includes(id)) continue;
    const had = known.find((k) => k.id === id);
    if (had?.journaled) {
      out.push(had); // the journal's whole request, not the state frame's shortened summary
      continue;
    }
    const { summary, cut, altered } = cleanSummary(a.summary);
    out.push({ id, summary, detail: had?.detail ?? "", cut, altered });
  }
  return out;
}

/** One approval of a `sessions` row (the session's front one), cleaned as a state frame's are;
 * null when it is not an approval. */
export function cleanFrontApproval(raw: unknown): ApprovalInfo | null {
  const [approval] = cleanApprovals([raw], [], []);
  return approval ? { id: approval.id, summary: approval.summary } : null;
}

function cleanGoal(raw: unknown): GoalInfo | null {
  if (!isObj(raw)) return null;
  return { objective: str(raw.objective, TEXT_CHARS), status: str(raw.status, SHORT_CHARS), turns: count(raw.turns), max: count(raw.max) };
}

/** A state frame's payload, cleaned and bounded: it is the hub's, so untrusted. */
export function cleanState(
  raw: StateInfo,
  known: readonly PendingApproval[] = [],
  closed: readonly number[] = [],
): StateInfo & { approvals: PendingApproval[] } {
  const s: Record<string, unknown> = isObj(raw) ? raw : {};
  const queue = Array.isArray(s.queue) ? s.queue.slice(0, MAX_QUEUE).map((q) => str(q, TEXT_CHARS)) : [];
  const state: StateInfo = {
    phase: member(PHASES, s.phase) ?? "idle",
    queue,
    queued: count(s.queued),
    mode: member(MODES, s.mode) ?? "ask",
    approvals: [],
  };
  const goal = cleanGoal(s.goal);
  if (s.goal !== undefined) state.goal = goal;
  const now = optStr(s.now, TEXT_CHARS);
  if (now !== undefined) state.now = now;
  return { ...state, approvals: cleanApprovals(s.approvals, known, closed) };
}

/** The first `max` of `raw` that are models, cleaned: they are the hub's, so untrusted. */
function cleanModels(raw: unknown, max: number): ModelInfo[] {
  const models: ModelInfo[] = [];
  if (!Array.isArray(raw)) return models;
  for (const m of (raw as unknown[]).slice(0, max)) {
    const engine = isObj(m) ? member(ENGINES, m.engine) : null;
    if (!isObj(m) || engine === null) continue;
    models.push({
      engine,
      selection: str(m.selection, SHORT_CHARS),
      name: str(m.name, SHORT_CHARS),
      id: str(m.id, SHORT_CHARS),
    });
  }
  return models;
}

/** A `models` frame's list, cleaned; one with no selection cannot be started with, so it goes. */
export const cleanStartModels = (raw: unknown): ModelInfo[] => cleanModels(raw, MAX_START_MODELS).filter((m) => m.selection !== "");

function cleanCatalog(raw: CatalogInfo): CatalogInfo {
  const c: Record<string, unknown> = isObj(raw) ? raw : {};
  const models = cleanModels(c.models, MAX_MODELS);
  const out: CatalogInfo = {
    modes: Array.isArray(c.modes) ? c.modes.slice(0, MAX_MODES).flatMap((m) => member(MODES, m) ?? []) : [],
    current_mode: member(MODES, c.current_mode) ?? "ask",
    models,
  };
  const current = isObj(c.current) ? member(ENGINES, c.current.engine) : null;
  if (isObj(c.current) && current !== null) out.current = { engine: current, selection: str(c.current.selection, SHORT_CHARS) };
  else if (c.current !== undefined) out.current = null;
  return out;
}

/** The same value when `a` and `b` are alike (state and catalog are small and plain data). */
export const alike = (a: unknown, b: unknown): boolean => a === b || JSON.stringify(a) === JSON.stringify(b);

/** `closed` with `ids` added, the oldest forgotten past `MAX_CLOSED`. */
function remember(closed: number[], ids: number[]): number[] {
  const next = closed.filter((id) => !ids.includes(id)).concat(ids);
  return next.length > MAX_CLOSED ? next.slice(next.length - MAX_CLOSED) : next;
}

/** A journal list change means a new vendor process, which may reuse approval ids the old one
 * closed: forget `closed`, and take `journals`. */
function setJournals(v: SessionView, journals: string[]): void {
  if (journals.length === v.journals.length && journals.every((j, i) => j === v.journals[i])) return;
  v.journals = journals.slice(-MAX_JOURNALS);
  if (v.closed.length > 0) v.closed = [];
}

function approve(approvals: PendingApproval[], data: unknown): PendingApproval[] {
  if (!isObj(data) || typeof data.id !== "number" || !Number.isSafeInteger(data.id)) return approvals;
  const id = data.id;
  const detail = consentCut(typeof data.detail === "string" ? data.detail : "", DETAIL_CHARS, true);
  const { summary, cut, altered } = cleanSummary(data.summary);
  const made: PendingApproval = {
    id,
    summary,
    detail: detail.text,
    cut: cut || detail.cut,
    altered: altered || hasHidden(detail.text),
    journaled: true,
  };
  const at = approvals.findIndex((a) => a.id === id);
  if (at >= 0) {
    // Listed already, from a state frame that told only the summary: the journal's record fills it in.
    const next = approvals.slice();
    next[at] = made;
    return alike(approvals[at], made) ? approvals : next;
  }
  return approvals.length >= MAX_APPROVALS ? approvals : [...approvals, made];
}

/** Before a record from `journal`: the fresh start's divider goes in when this is the first
 * record of its journal (the first journal the session did not have when it was asked). */
function freshBefore(v: SessionView, journal: string, own: () => TranscriptDraft): void {
  const fresh = v.fresh;
  if (fresh === null || v.freshShown) return;
  if (fresh.journal === null) {
    if (fresh.known.includes(journal)) return;
    v.fresh = { ...fresh, journal };
  } else if (fresh.journal !== journal) return;
  own().addLocalNote(fresh.text);
  v.freshShown = true;
}

/**
 * The view after `ops`, in order. Returns `view` itself when nothing changed, and keeps the
 * identity of every part that did not: the transcript's entries, an unchanged state or catalog.
 */
export function reduceView(view: SessionView, ops: readonly Op[]): SessionView {
  const v: SessionView = { ...view };
  let draft: TranscriptDraft | null = null;
  const own = (): TranscriptDraft => (draft ??= new TranscriptDraft(v.transcript));

  for (const op of ops) {
    switch (op.op) {
      case "reset":
        if (!v.replaying) {
          // What the screen showed (this batch's earlier records included) stays up until the replay brings something.
          const shown = draft ? (draft as TranscriptDraft).finish() : v.transcript;
          v.held = shown.entries.length > 0 ? shown.entries : null;
          v.replaying = true;
        }
        draft = new TranscriptDraft(EMPTY_TRANSCRIPT);
        v.epoch += 1;
        v.turn = null;
        v.turns = 0; // the replay brings every finished record again
        v.freshShown = false; // the replay brings its journal's first record again
        // What the latest state frame listed is still waiting; the replay fills it in or closes it.
        if (!alike(v.approvals, v.stated)) v.approvals = v.stated;
        if (v.closed.length > 0) v.closed = [];
        v.failed = null;
        break;
      case "journals":
        setJournals(
          v,
          op.journals.filter((j): j is string => typeof j === "string").map((j) => str(j, SHORT_CHARS)),
        );
        break;
      case "replayed":
        if (v.replaying) {
          v.replaying = false;
          v.held = null;
        }
        break;
      case "ended":
        v.ended = op.ended;
        break;
      case "note":
        // Not at the end of what is there: the old journal may still have records to come (its
        // last words, or the rest of a replay). The divider waits for the new journal's first.
        // A repeated ack, while the same start waits for its journal, is the same start.
        if (v.fresh !== null && v.fresh.journal === null && v.fresh.text === op.text) break;
        v.fresh = { text: op.text, known: v.journals, journal: null };
        v.freshShown = false;
        break;
      case "failed":
        v.failed = op.reason;
        break;
      case "state": {
        const state = cleanState(op.state, v.approvals, v.closed);
        const { approvals, ...rest } = state;
        if (!alike(v.state, rest)) v.state = rest;
        if (!alike(v.approvals, approvals)) v.approvals = approvals;
        if (!alike(v.stated, approvals)) v.stated = approvals;
        break;
      }
      case "catalog": {
        const catalog = cleanCatalog(op.catalog);
        if (!alike(v.catalog, catalog)) v.catalog = catalog;
        break;
      }
      case "event": {
        const ev = op.ev;
        if (op.journal !== undefined) {
          const journal = str(op.journal, SHORT_CHARS);
          freshBefore(v, journal, own);
          if (!v.journals.includes(journal)) setJournals(v, [...v.journals, journal]); // one the hub did not list yet
        }
        if (v.replaying) {
          v.replaying = false;
          v.held = null;
        }
        switch (ev.type) {
          case "approval":
            v.approvals = approve(v.approvals, ev.data);
            if (isObj(ev.data) && v.closed.includes(ev.data.id as number)) v.closed = v.closed.filter((id) => id !== ev.data.id);
            break;
          case "approval_closed":
            if (typeof ev.data !== "number" || !Number.isSafeInteger(ev.data)) break;
            v.closed = remember(v.closed, [ev.data]);
            if (v.approvals.some((a) => a.id === ev.data)) v.approvals = v.approvals.filter((a) => a.id !== ev.data);
            if (v.stated.some((a) => a.id === ev.data)) v.stated = v.stated.filter((a) => a.id !== ev.data);
            break;
          case "stopped":
            if (v.turn !== "failed") v.turn = "stopped";
            if (v.approvals.length > 0) {
              v.closed = remember(v.closed, v.approvals.map((a) => a.id)); // nothing would answer them
              v.approvals = [];
            }
            if (v.stated.length > 0) v.stated = [];
            own().apply(ev);
            break;
          case "mode":
            if (typeof ev.data === "string") v.mode = str(ev.data, SHORT_CHARS);
            break;
          case "model_selected":
            if (typeof ev.data === "string") v.model = str(ev.data, SHORT_CHARS);
            break;
          case "usage":
            if (typeof ev.data === "string") v.usage = str(ev.data, SHORT_CHARS);
            break;
          case "started":
          case "ready":
            v.turn = null;
            own().apply(ev);
            break;
          case "finished":
            v.turns += 1;
            v.turn = ev.data === "completed" ? "finished" : ev.data === "interrupted" ? "stopped" : "failed";
            own().apply(ev);
            break;
          case "error":
            v.turn = "failed";
            own().apply(ev);
            break;
          default:
            own().apply(ev);
        }
        break;
      }
    }
  }
  if (draft) v.transcript = (draft as TranscriptDraft).finish();

  // Every key of the view: one added to `SessionView` is compared without a line here.
  const same = (Object.keys(v) as (keyof SessionView)[]).every((key) => v[key] === view[key]);
  return same ? view : v;
}
