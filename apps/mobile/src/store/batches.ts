// What a commit of the Macs' batches does to the store, as a function of the state it reads: the
// store applies the patch in one `set`, or makes none when nothing changed.
import type { BatchItem } from "../client/HubClient";
import type { Batch } from "../coalesce";
import { EMPTY_VIEW, alike, cleanStartModels, reduceView, type Op, type SessionView } from "../model/session";
import { isKnownEvent } from "../protocol";
import { isObj } from "../util/guards";
import type { OctetState } from "./core";
import { answeredAfter, merged, reconcile, type ListedSession } from "./rows";

/** The parts of the store a commit of batches reads. */
export type BatchState = Pick<OctetState, "slices" | "bySession" | "hubs" | "listed" | "current" | "answered" | "models">;

const NO_ROWS: ListedSession[] = [];

/** Says so, in development, when a frame of one Mac names another's session: a fault upstream,
 * since `connectStore` keys every frame by its own Mac. */
function stray(mac: string, what: string): void {
  if (typeof __DEV__ !== "undefined" && __DEV__) console.warn(`octet: a frame of ${mac} names ${what}, which is not its own; it was left out`);
}

/** Mac `mac`'s frames without those that name another Mac's session; the same array when none
 * does. A sessions frame's rows of another Mac are left out by `cleanRow`. */
function ownFrames(mac: string, frames: readonly BatchItem[]): readonly BatchItem[] {
  const prefix = `${mac}/`;
  let kept: BatchItem[] | null = null;
  frames.forEach((frame, i) => {
    if (frame.type === "sessions") {
      if (Array.isArray(frame.sessions)) {
        for (const row of frame.sessions as unknown[]) {
          if (isObj(row) && typeof row.id === "string" && row.id !== "" && !row.id.startsWith(prefix)) stray(mac, `the row ${row.id}`);
        }
      }
    } else if ("session" in frame && !(typeof frame.session === "string" && frame.session.startsWith(prefix))) {
      stray(mac, `the session ${String(frame.session)}`);
      kept ??= frames.slice(0, i);
      return;
    }
    kept?.push(frame);
  });
  return kept ?? frames;
}

/** Each Mac's frames over `st`, in order, as `OctetState.applyBatches` describes them. `patch` holds
 * only the parts that changed (the sessions with their slices, the views, `listed`, `current`,
 * `answered`, `models`), each new; every other part keeps its identity. Null when no part changed. `ended`
 * is, for each batch, the sessions that just ended, or null for one that could not be applied. */
export function reduceBatches(st: BatchState, batches: readonly Batch[]): { patch: Partial<OctetState> | null; ended: (string[] | null)[] } {
  let slices = st.slices;
  let answered = st.answered;
  let listed = st.listed;
  let current = st.current;
  let models = st.models;
  let views: Map<string, SessionView> | null = null;
  const ended: (string[] | null)[] = [];

  /** One Mac's batch over what the batches before it made. Its views go into `changed`, which
   * the caller merges only if the whole batch went through. */
  const step = (mac: string, frames: readonly BatchItem[], changed: Map<string, SessionView>): string[] => {
    const before = slices.get(mac) ?? NO_ROWS;
    let rows = before;
    let heard = false;
    const ops = new Map<string, Op[]>();
    const push = (session: string, op: Op) => {
      const list = ops.get(session);
      if (list) list.push(op);
      else ops.set(session, [op]);
    };
    const own = ownFrames(mac, frames);
    // Each list is the whole of the Mac's sessions, so only the batch's last one is reconciled;
    // one before it only lets go of the answered marks it would have.
    let lastList = -1;
    own.forEach((frame, i) => {
      if (frame.type === "sessions" && Array.isArray(frame.sessions)) lastList = i;
    });
    for (const [i, frame] of own.entries()) {
      switch (frame.type) {
        case "sessions":
          if (Array.isArray(frame.sessions)) {
            if (i === lastList) ({ sessions: rows, answered } = reconcile(mac, rows, frame.sessions, answered));
            else answered = answeredAfter(mac, frame.sessions, answered);
            heard = true;
          }
          break;
        case "subscribed":
          if (frame.from === "start") push(frame.session, { op: "reset" });
          push(frame.session, { op: "journals", journals: frame.journals });
          break;
        case "event":
          if (isKnownEvent(frame.event)) push(frame.session, { op: "event", ev: frame.event, journal: frame.journal });
          break;
        case "state":
          push(frame.session, { op: "state", state: frame.state });
          break;
        case "catalog":
          push(frame.session, { op: "catalog", catalog: frame.catalog });
          break;
        case "models": {
          const list = cleanStartModels(frame.models);
          if (!alike(models.get(mac), list)) models = new Map(models).set(mac, list);
          break;
        }
        case "replayed":
          push(frame.session, { op: "replayed" });
          break;
        default:
          break; // replies to requests are the client's
      }
    }
    if (heard && !listed.has(mac)) listed = new Set(listed).add(mac);
    // Only a list heard over a ready link is the Mac's now (one flushed as the link stopped is not).
    if (heard && st.hubs.get(mac) === "ready" && !current.has(mac)) current = new Set(current).add(mac);
    // The first list of a Mac places it among the others, rows or none.
    if (rows !== before || (heard && !slices.has(mac))) slices = new Map(slices).set(mac, rows);

    // A listed session is live; one that was listed and is not now has ended, and keeps its
    // view. One refused for good that comes into the list is a session again (it started
    // since a deep link asked for it, or started over under its id): its failure is over.
    const gone: string[] = [];
    const known = views ?? st.bySession;
    if (rows !== before) {
      const now = new Set(rows.map((s) => s.id));
      const was = new Set(before.map((s) => s.id));
      for (const s of before) {
        if (now.has(s.id)) continue;
        gone.push(s.id);
        if (known.has(s.id) || ops.has(s.id)) push(s.id, { op: "ended", ended: true });
      }
      for (const id of now) {
        const old = known.get(id);
        if (old?.ended) push(id, { op: "ended", ended: false });
        if (old?.failed != null && !was.has(id)) push(id, { op: "failed", reason: null });
      }
    }
    for (const [session, list] of ops) {
      const old = known.get(session);
      const next = reduceView(old ?? EMPTY_VIEW, list);
      if (next === old || (old === undefined && next === EMPTY_VIEW)) continue;
      changed.set(session, next);
    }
    return gone;
  };

  for (const { mac, frames } of batches) {
    const saved = { slices, answered, listed, current, models };
    const changed = new Map<string, SessionView>();
    try {
      ended.push(step(mac, frames, changed));
    } catch (error) {
      // A fault in the store, not the Mac: this batch costs only itself.
      ({ slices, answered, listed, current, models } = saved);
      console.error(`octet: a batch of ${mac} could not be applied; it was left out`, error);
      ended.push(null);
      continue;
    }
    if (changed.size > 0) {
      views ??= new Map(st.bySession);
      for (const [session, view] of changed) views.set(session, view);
    }
  }
  if (views === null && slices === st.slices && listed === st.listed && current === st.current && answered === st.answered && models === st.models) return { patch: null, ended };
  const patch: Partial<OctetState> = {
    ...(slices !== st.slices ? { slices, sessions: merged(slices) } : {}),
    ...(views ? { bySession: views } : {}),
    ...(listed !== st.listed ? { listed } : {}),
    ...(current !== st.current ? { current } : {}),
    ...(answered !== st.answered ? { answered } : {}),
    ...(models !== st.models ? { models } : {}),
  };
  return { patch, ended };
}
