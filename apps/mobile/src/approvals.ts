// Answering an approval from the phone, wherever it shows (a session's Permission card and its
// y n esc keys, an Inbox card, Allow all): the guards every Allow goes through. Allow is once only.
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";

import { UNLOCK_TITLE, confirmBiometric, type BiometricResult } from "./auth";
import { useAlive } from "./hooks/useAlive";
import { useLatest } from "./hooks/useLatest";
import { useSingleFlight } from "./hooks/useSingleFlight";
import type { InboxItem } from "./inbox";
import { macOfKey } from "./macs";
import { foldCommand } from "./model/command";
import { failure, type Send } from "./send";
import { successTap } from "./haptics";
import { loadSettings } from "./persist";
import type { ApprovalInfo } from "./protocol";
import { octetStore } from "./store";

/** Allow and Deny stay dead this long after a request comes into view: a tap meant for the one
 * before (or a thumb already on its way) must not answer the next. */
export const ARM_MS = 400;
export const NO_FACE_ID = `${UNLOCK_TITLE} isn't set up on this phone. Turn it off in Settings to allow from here.`;
/** The system prompt's sentence is short; the action can be long. */
const REASON_CHARS = 80;
/** Allow all shows from this many approvals it can answer. */
const ALL_FROM = 2;

/** One request as the user saw it: its session, its id and what it asks. A request whose
 * summary changed (its journal record filled it in) is a new look, armed again. */
export const approvalKey = (session: string, approval: ApprovalInfo): string =>
  `${session}\u0000${approval.id}\u0000${JSON.stringify(approval.summary)}`;

/**
 * True `ARM_MS` after `key` came into view while `reachable`, and until either changes. The delay
 * counts from when it can be seen and answered: its arrival, the link coming back, or a sheet over
 * it closing. Unreachable, it is dead.
 */
function useArm(key: string, reachable: boolean): boolean {
  const [armedFor, setArmedFor] = useState<string | null>(null);
  if (!reachable && armedFor !== null) setArmedFor(null);
  useEffect(() => {
    if (!reachable) return;
    const timer = setTimeout(() => setArmedFor(key), ARM_MS);
    return () => clearTimeout(timer);
  }, [reachable, key]);
  return reachable && armedFor === key;
}

/**
 * The answers out and given, shared by the surfaces of one screen (an Inbox card and Allow all),
 * so one request is never answered twice from it. Keyed by `approvalKey`.
 */
export interface AnswerLedger {
  /** True, and the request is marked out, unless an answer to it is out or was given. */
  claim(key: string): boolean;
  /** The answer is back: `answered` when the Mac took it, so it is not sent again. */
  finish(key: string, answered: boolean): void;
  /** The Mac took an answer to it from here. */
  given(key: string): boolean;
  /** Forgets the answered requests not in `keys`: an id that left and came back is a new
   * request (a vendor numbers its approvals from 1 again after a provider switch). */
  keep(keys: Iterable<string>): void;
  /** For `useSyncExternalStore`: `snapshot` is the requests given, a new set each time it
   * changes. */
  subscribe(listener: () => void): () => void;
  snapshot(): ReadonlySet<string>;
}

export function createAnswerLedger(): AnswerLedger {
  const out = new Set<string>();
  const given = new Set<string>();
  const listeners = new Set<() => void>();
  let snapshot: ReadonlySet<string> = new Set();
  const changed = () => {
    snapshot = new Set(given);
    for (const listener of [...listeners]) listener();
  };
  return {
    claim(key) {
      if (out.has(key) || given.has(key)) return false;
      out.add(key);
      return true;
    },
    finish(key, answered) {
      out.delete(key);
      if (answered && !given.has(key)) {
        given.add(key);
        changed();
      }
    },
    given: (key) => given.has(key),
    keep(keys) {
      const listed = new Set(keys);
      let dropped = false;
      for (const key of given) {
        if (listed.has(key)) continue;
        given.delete(key);
        dropped = true;
      }
      if (dropped) changed();
    },
    subscribe(listener) {
      listeners.add(listener);
      return () => void listeners.delete(listener);
    },
    snapshot: () => snapshot,
  };
}

export interface ApprovalAnswerOptions {
  /** Must be stable. */
  send: Send;
  /** The Mac can't be reached: nothing can be answered. */
  offline?: boolean;
  /** Something is over the request (another sheet): nothing can be answered, and the arm delay
   * starts again once it is gone, so a tap that closed it answers nothing. */
  covered?: boolean;
  /** Whether the approval is still open: it may have been closed elsewhere while Face ID was up.
   * Must be stable. */
  isOpen: (id: number) => boolean;
  /** The Mac took the answer. */
  onAnswered?: (id: number) => void;
  /** Shared with the screen's other answer surfaces. */
  ledger?: AnswerLedger;
}

export interface ApprovalAnswer {
  /** The arm delay has passed and nothing is over it. */
  armed: boolean;
  /** Face ID is up, or the answer is out. */
  busy: boolean;
  /** The answer is out, waiting for its ack. */
  sending: boolean;
  /** Why the last answer did not go, in words; null when it did, or none was tried. */
  failure: string | null;
  /** Armed, not busy, reachable, and not already answered from here. */
  canAnswer: boolean;
  /** Each resolves true once the Mac took the answer; false when nothing went (or it failed). */
  allow(): Promise<boolean>;
  deny(): Promise<boolean>;
}

/**
 * Answers `approval` of `session`, once. Allow asks for Face ID when the setting is on (read at
 * the tap, so a change in Settings counts at once). After Face ID the answer goes only if the
 * request is still on screen, still the same one (the generation), still open, and the Mac can
 * still be reached. Two taps send one answer. The object is the same until one of its parts
 * changes, so a memoised surface does not draw again for nothing.
 */
export function useApprovalAnswer(
  session: string,
  approval: ApprovalInfo | null,
  { send, offline = false, covered = false, isOpen, onAnswered, ledger }: ApprovalAnswerOptions,
): ApprovalAnswer {
  const alive = useAlive();
  const key = approval ? approvalKey(session, approval) : "";
  const reachable = approval !== null && !offline && !covered;
  const armed = useArm(key, reachable);
  // "checking": the biometric prompt is up. "sending": the answer is out, waiting for its ack.
  const [stage, setStage] = useState<"checking" | "sending" | null>(null);
  // Each error and answer belongs to the request it was for: the next one starts with neither.
  const [error, setError] = useState<{ key: string; text: string } | null>(null);
  const [answeredKey, setAnsweredKey] = useState<string | null>(null);
  if (approval === null && answeredKey !== null) setAnsweredKey(null);
  const out = useRef(false);
  // Read after Face ID: what is on screen now, and whether the link is up. Layout effects, not
  // passive ones: they run in the commit itself, so a change is seen at once by an answer that is
  // awaiting Face ID, with no frame in between.
  const generation = useLatest(key);
  const down = useLatest(offline);
  // Still armed: a link that dropped and came back while Face ID was up is armed again only 400
  // ms on, and an answer in that window is not sent.
  const armedNow = useLatest(armed);

  const id = approval?.id;
  const action = approval?.summary.action ?? "";
  const answer = useCallback(
    async (allow: boolean): Promise<boolean> => {
      if (id === undefined || out.current || !armed || down.current || answeredKey === key) return false;
      const asked = key;
      if (ledger && !ledger.claim(asked)) return false;
      out.current = true;
      let given = false;
      setError(null);
      setStage("checking");
      try {
        if (allow) {
          const { faceId } = await loadSettings();
          if (faceId) {
            const checked = await confirmBiometric(`Allow: ${action.slice(0, REASON_CHARS)}`);
            if (checked === "unavailable") {
              if (alive()) setError({ key: asked, text: NO_FACE_ID });
              return false;
            }
            if (checked === "failed") return false; // cancelled or no match: nothing is sent
          }
        }
        // Face ID takes a while: send only if this request is still on screen, still the one the
        // user looked at, still armed, still open, and the Mac can still be reached.
        if (!alive() || generation.current !== asked || !armedNow.current || !isOpen(id) || down.current) return false;
        setStage("sending");
        await send({ type: "answer", session, approval: id, allow });
        given = true;
        if (allow) successTap();
        if (alive()) setAnsweredKey(asked);
        onAnswered?.(id);
        return true;
      } catch (e) {
        if (alive()) setError({ key: asked, text: failure(e).text });
        return false;
      } finally {
        out.current = false;
        ledger?.finish(asked, given);
        if (alive()) setStage(null);
      }
    },
    [id, armed, key, answeredKey, action, session, send, isOpen, onAnswered, ledger, alive, armedNow, down, generation],
  );
  const allow = useCallback(() => answer(true), [answer]);
  const deny = useCallback(() => answer(false), [answer]);

  const busy = stage !== null;
  const sending = stage === "sending";
  const shown = error && error.key === key ? error.text : null;
  const canAnswer = armed && !busy && reachable && answeredKey !== key;
  return useMemo(
    () => ({ armed, busy, sending, failure: shown, canAnswer, allow, deny }),
    [armed, busy, sending, shown, canAnswer, allow, deny],
  );
}

/** How Allow all ended: the batch was answered, or Face ID did not pass. */
type AllowAllResult = "ok" | Exclude<BiometricResult, "ok">;

/**
 * Allow all: one Face ID pass (when the setting is on) for the whole batch, then `answerOnce` for
 * each item, in order. `answerOnce` checks that its request is still open and still armed, and
 * sends nothing otherwise; the answers go out in order without waiting on each other's acks, and
 * one that fails does not stop the rest.
 */
export async function allowAll<T>(items: readonly T[], answerOnce: (item: T) => Promise<unknown>): Promise<AllowAllResult> {
  if (items.length === 0) return "ok";
  const { faceId } = await loadSettings();
  if (faceId) {
    const checked = await confirmBiometric(`Allow ${items.length} ${items.length === 1 ? "request" : "requests"} once`);
    if (checked !== "ok") return checked;
  }
  const answers: Promise<unknown>[] = [];
  for (const item of items) answers.push(answerOnce(item).catch(() => undefined));
  await Promise.all(answers);
  return "ok";
}

export interface AllowAllOptions {
  /** The Needs you cards. */
  needs: readonly InboxItem[];
  /** The Macs whose link is ready. */
  ready: ReadonlySet<string>;
  /** Every paired Mac (its name by id). */
  macs: ReadonlyMap<string, string>;
  /** The Needs you tab is up. */
  showing: boolean;
  /** The drawer or another screen is over the cards. */
  covered: boolean;
  /** Must be stable. */
  send: Send;
  /** Shared with the cards, which answer through it too. */
  ledger: AnswerLedger;
}

/** One request Allow all would answer, as its sheet lists it. */
export interface AllowAllItem {
  /** Its approval key (`approvalKey`). */
  key: string;
  /** Its session's name, and its Mac's with several. */
  name: string;
  macName?: string;
  /** What it runs: its command's first line that is not blank (drawn whole, as the card draws it);
   * for an edit, its first file; else its action. */
  what: string;
  /** What else it holds, in words ("+2 more lines", "+1 more file"); empty when nothing. */
  more: string;
}

export interface AllowAll {
  /** The approvals it would answer. */
  count: number;
  /** Each of them, in the order the cards are; with the sheet up, only those listed when it opened
   * that still wait as they were (the set its button sends). */
  items: readonly AllowAllItem[];
  /** With the sheet up: requests that arrived, or changed, since it opened. They are not in it and
   * are never sent by it; they stay waiting. */
  newer: number;
  /** Requests waiting on Needs you that it leaves out: shortened or altered (reviewed in their
   * session), not counting those of a Mac it cannot reach. */
  skipped: number;
  /** Its sheet is up: the list of what it will allow, and the button that does. */
  asking: boolean;
  /** Opens the sheet, when the bottom button is armed. Nothing is sent. */
  ask: () => void;
  /** Closes the sheet; nothing is sent. */
  close: () => void;
  /** It shows: on Needs you, with `ALL_FROM` or more to answer. */
  show: boolean;
  /** `ARM_MS` have passed since this batch came into view, with some Mac reachable and nothing
   * over the cards; with the sheet up, since the sheet opened or its list last changed. */
  armed: boolean;
  /** Face ID is up, or the answers are out. */
  busy: boolean;
  /** Why the last press did not answer them all, in words, while the batch is the same; else null. */
  failure: string | null;
  /** Answers the sheet's snapshot (`items`), when armed (the sheet's button). The same function until the batch or what
   * it reads changes. */
  press: () => void;
}

/** The approval `session` shows now, as the store has it this instant, or null. */
const frontNow = (session: string): ApprovalInfo | null =>
  octetStore.getState().sessions.find((s) => s.id === session)?.approval ?? null;

/**
 * The Inbox's Allow all: every whole request on its Needs you cards (a shortened one is reviewed in
 * its session) not already answered from this screen, answered at one press behind one Face ID
 * (see `allowAll`). With several Macs, only those of a Mac that can be reached (with one, Allow all
 * stays, unarmed, while it can't). It shows, and arms, only on Needs you: coming back to it, the
 * batch changing or the cards uncovered arms it again `ARM_MS` on. After Face ID each request is
 * answered only if it is still drawn as it was at the press, still its session's front one, not
 * answered from its card, and its Mac's link never dropped meanwhile. The ledger forgets an answer
 * once its request is no longer listed.
 */
export function useAllowAll({ needs, ready, macs, showing, covered, send, ledger }: AllowAllOptions): AllowAll {
  const alive = useAlive();
  const several = macs.size > 1;
  // Some Mac can be reached (with one Mac: that one).
  const reachable = ready.size > 0;
  // What the ledger has given is read as a store, so the count drops the moment a card's answer is
  // taken.
  const given = useSyncExternalStore(ledger.subscribe, ledger.snapshot, ledger.snapshot);
  // Every front approval listed: the ledger forgets an answer once its request is gone.
  const listedKeys = useMemo(() => needs.flatMap((i) => (i.approval ? [approvalKey(i.id, i.approval)] : [])), [needs]);
  useEffect(() => ledger.keep(listedKeys), [ledger, listedKeys]);
  const answerable = useMemo(
    () =>
      needs.flatMap((i) =>
        i.approval && !i.shortened && (!several || ready.has(i.mac ?? "")) && !given.has(approvalKey(i.id, i.approval))
          ? [{ session: i.id, approval: i.approval, item: i }]
          : [],
      ),
    [needs, given, ready, several],
  );
  const keys = useMemo(() => answerable.map((a) => approvalKey(a.session, a.approval)), [answerable]);
  const batchKey = keys.join("\n");
  // The sheet's snapshot: the keys it listed when it opened. While it is up it lists, and its button
  // sends, only those still answerable as they were (a key holds the summary, so a request that
  // changed is not one of them); what arrived or changed since is counted, never listed or sent.
  const [snapshot, setSnapshot] = useState<ReadonlySet<string> | null>(null);
  const asking = snapshot !== null;
  const included = useMemo(
    () => (snapshot ? answerable.filter((_, i) => snapshot.has(keys[i] ?? "")) : answerable),
    [snapshot, answerable, keys],
  );
  const includedKeys = useMemo(() => included.map((a) => approvalKey(a.session, a.approval)), [included]);
  const newer = snapshot ? keys.filter((k) => !snapshot.has(k)).length : 0;
  const items = useMemo(() => included.map((a, i) => listed(includedKeys[i] ?? "", a.item, a.approval)), [included, includedKeys]);
  const skipped = useMemo(
    () => needs.filter((i) => i.approval && i.shortened && (!several || ready.has(i.mac ?? ""))).length,
    [needs, several, ready],
  );

  const show = showing && answerable.length >= ALL_FROM;
  // The sheet: open only while Allow all shows. Its button arms `ARM_MS` after it opens and again
  // after its list changes, so a tap meant for one list never allows another.
  if (asking && !show) setSnapshot(null);
  const buttonArmed = useArm(batchKey, reachable && show && !covered && !asking);
  const sheetArmed = useArm(`sheet\n${includedKeys.join("\n")}`, reachable && show && !covered && asking && included.length > 0);
  const armed = asking ? sheetArmed : buttonArmed;

  // What is drawn, which Macs can be reached, and whether every link is down or something is over
  // the cards, for a press awaiting Face ID: layout effects, so a change is seen in the commit that
  // makes it. A Mac's count in `drops` moves on with each render while it can't be reached: a link
  // that dropped and came back during Face ID answers nothing.
  const shownKeys = useMemo<ReadonlySet<string>>(() => new Set(show ? keys : []), [show, keys]);
  const shown = useLatest(shownKeys);
  const down = useLatest(!reachable || covered);
  const readyNow = useLatest(ready);
  const drops = useRef(new Map<string, number>());
  useLayoutEffect(() => {
    for (const id of macs.keys()) if (!ready.has(id)) drops.current.set(id, (drops.current.get(id) ?? 0) + 1);
  });

  // Belongs to the requests it was for: it goes when they change.
  const [batchError, setBatchError] = useState<{ batch: string; text: string } | null>(null);
  const shownFailure = batchError && batchError.batch === batchKey ? batchError.text : null;
  const allowEvery = useCallback(async () => {
    const batch = batchKey;
    const since = new Map(drops.current);
    setBatchError(null);
    let taken = 0;
    const result = await allowAll(included, async ({ session, approval }) => {
      // Each still drawn as it was when pressed (so shown and armed), still the session's front
      // one, and not answered from its card; and the link never dropped meanwhile. A request that
      // closed or arrived since is left alone.
      const key = approvalKey(session, approval);
      const at = macOfKey(session) ?? "";
      const dropped = !readyNow.current.has(at) || (drops.current.get(at) ?? 0) !== (since.get(at) ?? 0);
      if (!alive() || down.current || dropped || !shown.current.has(key)) return;
      const front = frontNow(session);
      if (!front || approvalKey(session, front) !== key) return;
      if (!ledger.claim(key)) return;
      let ok = false;
      try {
        await send({ type: "answer", session, approval: approval.id, allow: true });
        ok = true;
        taken += 1;
      } catch (e) {
        if (alive()) setBatchError({ batch, text: failure(e).text });
      } finally {
        ledger.finish(key, ok);
      }
    });
    if (result === "unavailable" && alive()) setBatchError({ batch, text: NO_FACE_ID });
    if (taken > 0) successTap();
  }, [included, batchKey, alive, ledger, send, down, readyNow, shown]);
  const { busy, go } = useSingleFlight(allowEvery);
  const press = useCallback(() => {
    if (!armed || down.current) return;
    setSnapshot(null);
    go();
  }, [armed, go, down]);
  const ask = useCallback(() => {
    if (armed && !down.current) setSnapshot(new Set(keys));
  }, [armed, down, keys]);
  const close = useCallback(() => setSnapshot(null), []);
  return useMemo(
    () => ({ count: answerable.length, items, newer, skipped, asking, ask, close, show, armed, busy, failure: shownFailure, press }),
    [answerable.length, items, newer, skipped, asking, ask, close, show, armed, busy, shownFailure, press],
  );
}

/** "+1 more line", "+3 more files"; empty for none. */
const plural = (n: number, what: string): string => (n <= 0 ? "" : n === 1 ? `+1 more ${what}` : `+${n} more ${what}s`);

/** How Allow all's sheet lists the request `approval` of card `item`. */
function listed(key: string, item: InboxItem, approval: ApprovalInfo): AllowAllItem {
  const { command, action, files } = approval.summary;
  const out: AllowAllItem = { key, name: item.name, what: action, more: "" };
  if (command) {
    // Its first line that shows something: a command that opens on a blank line is not "Bash".
    const lines = foldCommand(command).text.split("\n");
    const first = lines.findIndex((line) => line.trim() !== "");
    if (first >= 0) {
      out.what = lines[first] ?? action;
      out.more = plural(lines.filter((line, i) => i !== first && line.trim() !== "").length, "line");
    }
  } else if (files.length > 0) {
    // An edit: its first file, and how many more.
    out.what = files[0] ?? action;
    out.more = plural(files.length - 1, "file");
  }
  if (item.macName !== undefined) out.macName = item.macName;
  return out;
}
