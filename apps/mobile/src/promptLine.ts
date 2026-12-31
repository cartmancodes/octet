// The prompt line's behaviours, apart from what it draws: ⇧tab's mode cycle, ↑'s recall of what
// was sent, the Inbox's Reply focusing the field, and a deny of the front approval ahead of a
// prompt.
import { useCallback, useEffect, useRef, useState, type RefObject } from "react";
import type { TextInput } from "react-native";

import type { Action } from "./hooks/useAction";
import { useAlive } from "./hooks/useAlive";
import { useLatest } from "./hooks/useLatest";
import type { Permission } from "./permission";
import { nextMode } from "./prompt";
import type { Mode } from "./protocol";
import { octetStore, useReplying, useSent } from "./store";

/**
 * ⇧tab and /mode: the session's next mode (`nextMode`), sent with `run`. The step starts at the
 * mode the last acked change asked for, until the session's `mode` moves, so that two presses go
 * two steps. That is no mode to show: the Mac acks a change before the vendor has made it, and a
 * vendor that then refuses says so only in the transcript, the session's `mode` unmoved. What is
 * drawn is `mode`. Nothing goes while `blocked`; `cycle` is true if it sent.
 */
export function useModeCycle({
  session,
  mode,
  modes,
  run,
  blocked,
}: {
  session: string;
  mode: Mode;
  modes: readonly Mode[] | null;
  run: Action["run"];
  blocked: boolean;
}): { canCycle: boolean; cycle: () => boolean } {
  // The mode the last acked change asked for, until the session's moves. A change the Mac itself
  // refused is never one.
  const [assumed, setAssumed] = useState<Mode | null>(null);
  const [seenMode, setSeenMode] = useState(mode);
  if (seenMode !== mode) {
    setSeenMode(mode);
    setAssumed(null);
  }
  const from = assumed ?? mode;
  const canCycle = !blocked && nextMode(from, modes) !== null;
  const cycle = useCallback((): boolean => {
    if (blocked) return false;
    const next = nextMode(from, modes);
    if (next === null) return false;
    return run({ type: "set_mode", session, mode: next }, () => setAssumed(next));
  }, [blocked, from, modes, run, session]);
  return { canCycle, cycle };
}

/**
 * ↑: what was sent to `session` from this phone (the store's list under the session's key),
 * newest first, into the field through `setText`. Only over an empty field or a text it put
 * there: words the user typed are theirs. `forget` drops the place once a text is sent.
 */
export function useRecall(session: string, text: string, setText: (text: string) => void): { canUp: boolean; up: () => void; forget: () => void } {
  const history = useSent(session);
  // How far back the field's text is in what was sent (0 the newest), while it is unchanged.
  const [recall, setRecall] = useState<number | null>(null);
  // Where ↑ stands: -1 for an empty field, the entry shown, or null for the user's own words.
  const n = history.length;
  const at = text === "" ? -1 : recall !== null && text === history[n - 1 - recall] ? recall : null;
  const canUp = at !== null && at + 1 < n;
  const up = useCallback(() => {
    if (at === null) return;
    const entry = history[history.length - 2 - at];
    if (entry === undefined) return;
    setText(entry);
    setRecall(at + 1);
  }, [at, history, setText]);
  const forget = useCallback(() => setRecall(null), []);
  return { canUp, up, forget };
}

/**
 * The Inbox's Reply: the field is focused as the conversation opens (the `autoFocus` this
 * returns, from what was asked when it mounted) or, when it is already open under another
 * screen, as the ask comes. The ask is spent once used, so that a second Reply focuses again;
 * and when this goes.
 */
export function useReplyFocus(session: string, field: RefObject<TextInput | null>): boolean {
  const replying = useReplying(session);
  const [focusOnMount] = useState(replying);
  useEffect(() => {
    if (!replying) return;
    field.current?.focus();
    octetStore.getState().setReplyTo(null);
  }, [replying, field]);
  useEffect(
    () => () => {
      if (octetStore.getState().replyTo === session) octetStore.getState().setReplyTo(null);
    },
    [session],
  );
  return focusOnMount;
}

/**
 * Say what to do instead: deny `approval`, the one at the front when the user sent, through the
 * permission's own guards, then hand `text` to `sendText` as a prompt once the Mac acks the deny.
 * Nothing at all goes if another approval is at the front by then or a deny is out. The prompt
 * goes only if the Mac took the deny, this is still here, the link is still up and no other
 * approval waits by then: otherwise the words stay where they are, for the user to send once
 * they have seen it. `denying` while the deny is out.
 */
export function useDenyThenPrompt(
  permission: Permission,
  sendText: (kind: "prompt" | "steer", text: string) => void,
  offline: boolean,
): { denying: boolean; denyThenPrompt: (text: string, approval: number) => Promise<void> } {
  const alive = useAlive();
  const [denying, setDenying] = useState(false);
  const denyOut = useRef(false);
  // The approvals waiting, front first, as of the last commit: read after the deny's await.
  const waitingNow = useLatest(permission.waiting);
  // Read after an await: whether the link is up now.
  const down = useLatest(offline);
  const denyFront = permission.answer.deny;
  const denyThenPrompt = useCallback(
    async (sent: string, pinned: number) => {
      // Only the approval at the front when the user sent: if another is there now, nothing goes.
      if (denyOut.current || waitingNow.current[0] !== pinned) return;
      denyOut.current = true;
      setDenying(true);
      let denied = false;
      try {
        denied = await denyFront();
      } finally {
        denyOut.current = false;
        if (alive()) setDenying(false);
      }
      // The deny is the Mac's now. The prompt goes only if it took it, the link is still up, and no
      // other approval is at the front by now (one behind it, or one that came meanwhile): the
      // words stay for the user to send once they have seen it.
      if (!denied || !alive() || down.current) return;
      if (waitingNow.current.some((id) => id !== pinned)) return;
      sendText("prompt", sent);
    },
    [denyFront, alive, sendText, down, waitingNow],
  );
  return { denying, denyThenPrompt };
}
