// A session's pending approvals as the Conversation uses them: which one is at the front, how to
// answer it, and what the Permission card and the prompt line read of it.
import { useCallback, useMemo, useState } from "react";

import { useApprovalAnswer, type ApprovalAnswer } from "./approvals";
import { useAnnounce } from "./hooks/useAnnounce";
import { useLatest } from "./hooks/useLatest";
import type { PendingApproval } from "./model/session";
import type { Send } from "./send";

/** What VoiceOver says when a request comes to the front. */
export const ANNOUNCED = "Approval waiting";

/** Allow while an altered request's full request is not open: nothing is sent. */
const notYet = (): Promise<boolean> => Promise.resolve(false);

/** A session's front approval and how to answer it: what the Permission card shows, and what the
 * key bar's y, n and esc and the prompt line's deny-then-prompt answer, through the same guards. */
export interface Permission {
  /** The approval at the front, or null when none waits. */
  front: PendingApproval | null;
  /** How many wait behind it. */
  more: number;
  /** The ids of the approvals waiting, front first. The same array until one comes or goes. */
  waiting: readonly number[];
  /** The guards and the answer (`useApprovalAnswer`) for `front`; its Allow sends nothing while
   * `held`. */
  answer: ApprovalAnswer;
  /** The front request is altered (`PendingApproval.altered`) and its full request has not been
   * opened: Allow (the card's, and the key bar's y) waits for that. */
  held: boolean;
  /** The user opened the front request's full request: an altered one can be allowed now. */
  openedFull: () => void;
  /** The front request as the user sees it: its id and what it asks. New for each request, and
   * for the same one once its content is filled in. Empty when none waits. */
  look: string;
}

interface PermissionOptions {
  /** Must be stable. */
  send: Send;
  /** The Mac can't be reached: the request stays on screen and nothing can be answered. */
  offline?: boolean;
  /** Something is over the request (the header's menu or Session info, or the drawer): nothing can
   * be answered, and the arm delay starts again once it is gone, so a tap that closed it answers
   * nothing. */
  covered?: boolean;
}

/**
 * A session's pending approvals, one at a time: the oldest comes first, the others wait behind it.
 * A request another device closed goes (the store drops it); one answered here goes at once, and
 * stays gone while the Mac still lists it. Mounted only while the session takes commands:
 * unmounting it is what stops a late Face ID result from sending anything.
 */
export function usePermission(session: string, approvals: PendingApproval[], { send, offline = false, covered = false }: PermissionOptions): Permission {
  // Answered here and not closed by the Mac yet: hidden. Only ids still listed are kept, so an id
  // that left and came back is a new request (a vendor numbers its approvals from 1 again after a
  // provider switch or a reconnect), shown and answerable.
  const [answered, setAnswered] = useState<readonly number[]>([]);
  const listed = answered.filter((id) => approvals.some((a) => a.id === id));
  if (listed.length !== answered.length) setAnswered(listed);
  const onAnswered = useCallback((id: number) => setAnswered((prev) => (prev.includes(id) ? prev : [...prev, id])), []);
  // The ids still open, for a request to ask after Face ID: the store may have closed it meanwhile.
  // A layout effect, not a passive one: it runs in the commit itself, so a close is visible at
  // once to an Allow that is awaiting Face ID, with no frame in between.
  const open = useLatest(approvals.map((a) => a.id));
  const isOpen = useCallback((id: number) => open.current.includes(id), [open]);
  const waiting = approvals.filter((a) => !listed.includes(a.id));
  const front = waiting[0] ?? null;
  const more = Math.max(0, waiting.length - 1);
  // A new request at the front is news. Android speaks the live region; iOS has none, so it is
  // announced there (both would speak twice). Its record filling in later is the same request.
  const frontId = front?.id;
  useAnnounce(frontId !== undefined ? ANNOUNCED : null, frontId);
  const base = useApprovalAnswer(session, front, { send, offline, covered, isOpen, onAnswered });
  const look = front ? `${front.id}:${JSON.stringify(front.summary)}` : "";
  // An altered request is allowed only once its full request was opened: for this look of it (the
  // same request filled in again is a new look, opened again).
  const [opened, setOpened] = useState("");
  const held = front?.altered === true && opened !== look;
  const openedFull = useCallback(() => setOpened(look), [look]);
  const answer = useMemo(() => (held ? { ...base, allow: notYet } : base), [held, base]);
  const ids = waiting.map((a) => a.id).join(",");
  const waitingIds = useMemo(() => (ids === "" ? [] : ids.split(",").map(Number)), [ids]);
  return useMemo(
    () => ({ front, more, waiting: waitingIds, answer, look, held, openedFull }),
    [front, more, waitingIds, answer, look, held, openedFull],
  );
}
