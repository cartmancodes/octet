// The store itself: what it holds of every Mac. How one Mac's frames change only its own part is
// `reduceBatches` (batches.ts).
import { createStore, type StoreApi } from "zustand";

import type { HubState } from "../client/HubClient";
import type { Batch } from "../coalesce";
import { macOfKey } from "../macs";
import { EMPTY_VIEW, reduceView, type SessionView } from "../model/session";
import { field } from "../model/text";
import type { ModelInfo } from "../protocol";
import { reduceBatches } from "./batches";
import { FIELD, merged, type ListedSession } from "./rows";

export interface OctetState {
  /** The live sessions of every Mac, each Mac's as it listed them last, Mac after Mac. */
  sessions: ListedSession[];
  /** The same rows by Mac: a Mac's sessions frame replaces only its own. */
  slices: ReadonlyMap<string, ListedSession[]>;
  /** What the phone knows of each session it has heard of, by key. A Map: the keys hold the
   * hub's ids. */
  bySession: ReadonlyMap<string, SessionView>;
  /** The link to each Mac. The one place a link's state is kept:
   * the Fleet's `MacInfo` holds only a Mac's name, channel id and relay. */
  hubs: ReadonlyMap<string, HubState>;
  /** The Macs whose link has ended an attempt (ready, refused, or failed) of its run, the run
   * since its client last started (the app came to the foreground, or it was paired): until then
   * a Mac that is not ready is coming, not asleep. */
  tried: ReadonlySet<string>;
  /** The Macs whose sessions frame came since the store began or was reset: until a Mac's comes,
   * its having no rows means "not told yet", not "none". */
  listed: ReadonlySet<string>;
  /** The Macs whose sessions frame came while their link was ready, since it last became ready.
   * A Mac's list from before (its link dropped, or the app was in the background) stays in
   * `sessions` but is not current until the next one comes: an approve link waits for it. */
  current: ReadonlySet<string>;
  /** The models a new session may be started with, by Mac, as each last said (its `models` frame);
   * a Mac with an older hub says none. Kept while the link is down. */
  models: ReadonlyMap<string, readonly ModelInfo[]>;
  /** Applies each Mac's frames, their sessions already keyed by it, in order, in one commit. Each
   * sessions frame is the Mac's whole list, so only the last of a Mac's in its batch is
   * reconciled. Returns, for each batch, the sessions that just ended (they were listed before and
   * are not now): their views stay, marked `ended`, until the caller releases them. A frame naming
   * another Mac's session is left out, and so is a listed row of another Mac's: a frame of one Mac
   * never makes or changes another's keys. A batch that cannot be applied (a fault in the store)
   * is reported and left out whole, and is null here; the others still apply. */
  applyBatches(batches: readonly Batch[]): (string[] | null)[];
  /** Drops the view of an ended session, or of a failed one the hub does not list. False for
   * any other. */
  release(session: string): boolean;
  /** The Task strip is open: one choice for every session's screen, for the app run. */
  taskOpen: boolean;
  setTaskOpen(open: boolean): void;
  /** Mac `mac`'s link is `state`, and with `tried` given, has (or has not) ended an attempt of
   * its run. */
  setHub(mac: string, state: HubState, tried?: boolean): void;
  /** The first prompt of a session that the Mac did not take, keyed by session: the user's words,
   * kept for that session's prompt box. At most `MAX_DRAFTS`, the oldest dropped. */
  drafts: ReadonlyMap<string, string>;
  setDraft(session: string, text: string): void;
  /** The session's draft, which is then forgotten; "" when it has none. */
  takeDraft(session: string): string;
  /** The first prompt of a New session that waits for its session to connect, by session: shown
   * in its conversation, and sent once it can take a turn (src/firstPrompt.ts). */
  firsts: ReadonlyMap<string, string>;
  /** `text` waits for `session` to connect; null when it no longer does. */
  setFirst(session: string, text: string | null): void;
  /** The texts the Mac took from this phone, by session, newest last, for the key bar's ↑. Kept
   * in memory only: at most `MAX_SENT` a session, for at most `MAX_SENT_SESSIONS` sessions. */
  sent: ReadonlyMap<string, readonly string[]>;
  remember(session: string, text: string): void;
  /** Sessions whose question the user answered from this phone, whose rows the Mac may not have
   * caught up with: such a row's `question` is not kept. A session leaves this when a row of
   * it comes without a question (the Mac caught up), when it leaves the list, when the link to
   * its Mac is ready again, and on reset. */
  answered: ReadonlySet<string>;
  /** The user sent something to `session`: its row stops asking, at once. Nothing for a session
   * that is not asking now (a question that comes later must show). */
  markAnswered(session: string): void;
  /** The session whose prompt the Inbox's Reply asked to focus; null for none. */
  replyTo: string | null;
  setReplyTo(session: string | null): void;
  /** Forgets everything one Mac sent (a Mac unpaired, or paired again), or with no argument
   * everything every Mac sent. */
  reset(mac?: string): void;
  /** The hub refused to stream `session` for good. */
  subscribeFailed(session: string, reason: string): void;
  /** Marks a fresh start the Mac took: its divider goes before the first record of the
   * session's next journal, and again there on a replay from the start. False, and nothing made,
   * for a session the store holds no view of: a view made here would stop a later `watch` from
   * starting fresh. */
  addNote(session: string, text: string): boolean;
  /** Lets go of a live session's transcript and approvals, keeping what other screens read of it
   * (its catalog and last state). False for a session with no view, or one that ended. */
  evict(session: string): boolean;
}

export type OctetStore = StoreApi<OctetState>;
/** Drafts kept, at most. */
const MAX_DRAFTS = 16;
/** Texts sent kept for ↑, at most, per session; and the sessions they are kept for. */
export const MAX_SENT = 20;
const MAX_SENT_SESSIONS = 16;
export const NO_SENT: readonly string[] = [];
const NO_ANSWERED: ReadonlySet<string> = new Set();
const NO_LISTED: ReadonlySet<string> = new Set();
const NO_TRIED: ReadonlySet<string> = new Set();

/** Whether `key` is one of Mac `mac`'s. */
export const ofMac = (mac: string) => {
  const prefix = `${mac}/`;
  return (key: string): boolean => key.startsWith(prefix);
};

/** `map` without the keys `drop` picks; the same map when it has none of them. */
function without<V>(map: ReadonlyMap<string, V>, drop: (key: string) => boolean): ReadonlyMap<string, V> {
  let next: Map<string, V> | null = null;
  for (const key of map.keys()) if (drop(key)) (next ??= new Map(map)).delete(key);
  return next ?? map;
}

/** The data of a new store, each map and set its own: what `reset()` puts back. */
export function initialData(): Pick<
  OctetState,
  "sessions" | "slices" | "bySession" | "hubs" | "tried" | "listed" | "current" | "models" | "taskOpen" | "drafts" | "firsts" | "sent" | "answered" | "replyTo"
> {
  return {
    sessions: [],
    slices: new Map(),
    bySession: new Map(),
    hubs: new Map(),
    tried: NO_TRIED,
    listed: NO_LISTED,
    current: NO_LISTED,
    models: new Map(),
    taskOpen: false,
    drafts: new Map(),
    firsts: new Map(),
    sent: new Map(),
    answered: NO_ANSWERED,
    replyTo: null,
  };
}

/** A store. `onReset` is called with the Mac (none for every Mac) at each `reset`, before the
 * store forgets: for what is kept outside the store of what the Mac sent. */
export function createOctetStore(o?: { onReset?: (mac?: string) => void }): OctetStore {
  const onReset = o?.onReset;
  return createStore<OctetState>()((set, get) => ({
    ...initialData(),

    reset(mac) {
      onReset?.(mac);
      if (mac === undefined) {
        set(initialData());
        return;
      }
      const mine = ofMac(mac);
      const st = get();
      const slices = new Map(st.slices);
      slices.delete(mac);
      const listed = new Set(st.listed);
      listed.delete(mac);
      const current = st.current.has(mac) ? new Set([...st.current].filter((m) => m !== mac)) : st.current;
      const hubs = new Map(st.hubs);
      hubs.delete(mac);
      const tried = st.tried.has(mac) ? new Set([...st.tried].filter((m) => m !== mac)) : st.tried;
      set({
        sessions: merged(slices),
        slices,
        bySession: without(st.bySession, mine),
        hubs,
        tried,
        listed,
        current,
        models: without(st.models, (key) => key === mac),
        drafts: without(st.drafts, mine),
        firsts: without(st.firsts, mine),
        sent: without(st.sent, mine),
        answered: new Set([...st.answered].filter((id) => !mine(id))),
        replyTo: st.replyTo !== null && mine(st.replyTo) ? null : st.replyTo,
      });
    },

    remember(session, text) {
      const old = get().sent.get(session) ?? NO_SENT;
      if (old[old.length - 1] === text) return; // the same again: one is enough to bring back
      const sent = new Map(get().sent);
      sent.delete(session); // the session sent to last goes last
      sent.set(session, [...old, text].slice(-MAX_SENT));
      for (const oldest of sent.keys()) {
        if (sent.size <= MAX_SENT_SESSIONS) break;
        sent.delete(oldest);
      }
      set({ sent });
    },

    setDraft(session, text) {
      const drafts = new Map(get().drafts);
      drafts.delete(session); // a fresh one goes last
      drafts.set(session, text);
      for (const oldest of drafts.keys()) {
        if (drafts.size <= MAX_DRAFTS) break;
        drafts.delete(oldest);
      }
      set({ drafts });
    },

    setFirst(session, text) {
      const had = get().firsts;
      if (text === null ? !had.has(session) : had.get(session) === text) return;
      const firsts = new Map(had);
      if (text === null) firsts.delete(session);
      else firsts.set(session, text);
      set({ firsts });
    },

    takeDraft(session) {
      const text = get().drafts.get(session);
      if (text === undefined) return "";
      const drafts = new Map(get().drafts);
      drafts.delete(session);
      set({ drafts });
      return text;
    },

    markAnswered(session) {
      const { slices, answered } = get();
      const mac = macOfKey(session);
      const rows = mac === null ? undefined : slices.get(mac);
      const at = rows?.findIndex((x) => x.id === session) ?? -1;
      const row = rows?.[at];
      if (mac === null || !rows || !row?.question) return;
      const { question: _asked, ...quiet } = row;
      const next = rows.slice();
      next[at] = quiet;
      const all = new Map(slices).set(mac, next);
      set({ sessions: merged(all), slices: all, answered: new Set(answered).add(session) });
    },

    setReplyTo(replyTo) {
      if (get().replyTo !== replyTo) set({ replyTo });
    },

    setTaskOpen(taskOpen) {
      if (get().taskOpen !== taskOpen) set({ taskOpen });
    },

    applyBatches(batches) {
      const { patch, ended } = reduceBatches(get(), batches);
      if (patch) set(patch);
      return ended;
    },

    release(session) {
      const { bySession, sessions } = get();
      const view = bySession.get(session);
      const failedUnlisted = view?.failed != null && !sessions.some((s) => s.id === session);
      if (!view?.ended && !failedUnlisted) return false;
      const views = new Map(bySession);
      views.delete(session);
      set({ bySession: views });
      return true;
    },

    setHub(mac, hub, attempted) {
      const st = get();
      const was = st.tried.has(mac);
      const tried =
        attempted === undefined || attempted === was
          ? st.tried
          : attempted
            ? new Set(st.tried).add(mac)
            : new Set([...st.tried].filter((m) => m !== mac));
      if (st.hubs.get(mac) === hub) {
        if (tried !== st.tried) set({ tried });
        return;
      }
      const hubs = new Map(st.hubs).set(mac, hub);
      // Whichever way the link went, the list held is from before it: current again only when
      // the next list comes over a ready link.
      const current = st.current.has(mac) ? new Set([...st.current].filter((m) => m !== mac)) : st.current;
      // A link ready again brings a fresh list, which is the truth: an answer the Mac never heard
      // (the link went down first) must not hide its question.
      if (hub !== "ready") {
        set({ hubs, tried, current });
        return;
      }
      const mine = ofMac(mac);
      const answered = [...st.answered].some(mine) ? new Set([...st.answered].filter((id) => !mine(id))) : st.answered;
      set({ hubs, tried, current, answered: answered.size === 0 ? NO_ANSWERED : answered });
    },

    evict(session) {
      const v = get().bySession.get(session);
      if (!v || v.ended) return false;
      // A fresh start's divider is made again from its journal when the transcript comes back.
      const kept: SessionView = { ...EMPTY_VIEW, state: v.state, catalog: v.catalog, mode: v.mode, model: v.model, usage: v.usage, epoch: v.epoch + 1, fresh: v.fresh };
      set((st) => ({ bySession: new Map(st.bySession).set(session, kept) }));
      return true;
    },

    addNote(session, text) {
      const old = get().bySession.get(session);
      if (!old) return false;
      const next = reduceView(old, [{ op: "note", text: field(text, FIELD) }]);
      if (next !== old) set((s) => ({ bySession: new Map(s.bySession).set(session, next) }));
      return true;
    },

    subscribeFailed(session, reason) {
      const old = get().bySession.get(session) ?? EMPTY_VIEW;
      const next = reduceView(old, [{ op: "failed", reason: field(reason, FIELD) }]);
      if (next !== old) set((s) => ({ bySession: new Map(s.bySession).set(session, next) }));
    },
  }));
}

/** Whether session `key` is over, as far as the phone knows: its view is kept as ended, or its
 * Mac has listed its sessions and `key` is not one of them. False before the Mac has listed (not
 * told yet is not over) and for a string that is no key. */
export function hasEnded(state: Pick<OctetState, "bySession" | "listed" | "slices">, key: string): boolean {
  if (state.bySession.get(key)?.ended) return true;
  const mac = macOfKey(key);
  if (mac === null || !state.listed.has(mac)) return false;
  return !(state.slices.get(mac) ?? []).some((s) => s.id === key);
}
