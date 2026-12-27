// What the client and its parts share: the link's states, the socket it runs over, what a batch
// carries, what answers a request, and how a command fails. HubClient.ts re-exports all of it.
import type { AckFrame, DiffFrame, FromPhone, RecentFrame, RefusalCode, RefusedFrame, ToPhone } from "../protocol";
import { SHORT_CHARS, field } from "../model/text";
import type { ChangesAnswer } from "./answers";

export type HubState = "connecting" | "authenticating" | "ready" | "offline" | "unpaired";

/** What the client needs of a socket to the hub: whole JSON frames each way over the encrypted
 * channel (secureSocket.ts), opened once its handshake is done. Tests use a fake. */
export interface Socket {
  send(text: string): void;
  /** Closes it; nothing more is handed on. `done`, when given, is called once, when the transport
   * says the close is over (at once for a socket that never dialled). */
  close(done?: () => void): void;
  /** Sends the channel's own ping, which the hub answers with `onpong`; false when it cannot (the
   * last ping is still unanswered, or the channel failed): the link is dead. */
  ping(): boolean;
  onmessage?: (text: string) => void;
  onopen?: () => void;
  onclose?: (code: number) => void;
  /** The hub answered the last `ping`. */
  onpong?: () => void;
}
export type SocketFactory = (url: string) => Socket;

/** Not a wire frame: the client's note, in a batch, that a session's replay is over (the hub
 * acks a subscribe after the replay's last record, and the ack itself stays in the client). */
export interface ReplayedMark {
  type: "replayed";
  session: string;
}

/** What a batch carries: the hub's frames, in order, and the client's replayed marks among them. */
export type BatchItem = ToPhone | ReplayedMark;

/** What answers a request: `ack`, or the frame of the same name for `recent`, `changes` and
 * `diff` (the last two cleaned, answers.ts). */
export type Ack = AckFrame | RecentFrame | ChangesAnswer | DiffFrame;

/** What answers command `C`: the frame of its own name for `recent`, `changes` and `diff`, and
 * `ack` for any other. The client refuses an answer of another kind (requests.ts). */
export type AnswerOf<C> = C extends { type: "recent" }
  ? RecentFrame
  : C extends { type: "changes" }
    ? ChangesAnswer
    : C extends { type: "diff" }
      ? DiffFrame
      : AckFrame;

/**
 * A command that was not done. `code` is the hub's, or one of two the phone makes up:
 * - `unsent`: the command never left the phone (no link yet, or the socket was already closed).
 *   It is safe to offer the user a resend.
 * - `lost`: it was sent and the outcome is unknown (the link dropped, or no answer in 45 s). Never
 *   resend automatically, and offer a resend only after the user has looked at the session.
 * The hub's own `timeout` (a session that did not answer) is a `lost` too. Any other hub code is
 * a definite no: `busy`, `rate_limited` and `unavailable` may be offered again later, the rest
 * (`not_allowed`, `invalid`, `turn_open`, ...) only after something changed.
 */
export class Refusal extends Error {
  readonly code: RefusalCode | "unsent" | "lost";

  constructor(code: RefusalCode | "unsent" | "lost", reason: string) {
    super(reason);
    Object.setPrototypeOf(this, new.target.prototype);
    this.name = "Refusal";
    this.code = code;
  }
}

/** Whether a refusal's code ends the pairing: the hub no longer knows this phone's key. */
export const isUnpaired = (code: RefusalCode | null | undefined): boolean => code === "unpaired" || code === "revoked";

/** A refusal's words, as the user will read them: the hub's, cleaned and clipped to `limit`. */
export const refusalOf = (frame: RefusedFrame, limit = SHORT_CHARS): Refusal => new Refusal(frame.code ?? "invalid", field(frame.reason, limit));

/** The commands `request` sends, without the `v` and `req` it adds. Connection and
 * subscription commands have their own methods. */
export type RequestBody = FromPhone extends infer C
  ? C extends { type: "hello" | "pair" | "subscribe" | "unsubscribe" }
    ? never
    : C extends FromPhone
      ? Omit<C, "v" | "req">
      : never
  : never;

/** Sends a command to the Mac; resolves with the answer its command implies, rejects with a
 * `Refusal`. */
export type Send = <C extends RequestBody>(body: C) => Promise<AnswerOf<C>>;
