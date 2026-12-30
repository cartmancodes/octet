import type { AckFrame, ChangesFrame, Cursor, DiffFrame, RecentFrame, RefusedFrame } from "../protocol";
import { MAX_MESSAGE, PROTOCOL_VERSION } from "../protocol";
import { timeoutSchedule, type Schedule } from "../util/schedule";
import { utf8Length } from "../util/utf8";
import { NO_ANSWER, UNREACHABLE, WRONG } from "../words";
import { cleanChanges, cleanDiff } from "./answers";
import { Backoff } from "./backoff";
import { Cursors } from "./cursors";
import { parseFrame } from "./frames";
import { Keepalive } from "./keepalive";
import type { KeyPair } from "./noise";
import { pairOver } from "./pairing";
import { answerType, wordsOf, type AnswerType } from "./requests";
import { Subscriptions } from "./subscriptions";
import {
  Refusal,
  isUnpaired,
  refusalOf,
  type Ack,
  type AnswerOf,
  type BatchItem,
  type HubState,
  type RequestBody,
  type Socket,
  type SocketFactory,
} from "./types";

// The shared types live in types.ts; importers keep reaching them here.
export type { Ack, AnswerOf, BatchItem, HubState, ReplayedMark, RequestBody, Send, Socket, SocketFactory } from "./types";
export { Refusal };
export { PING_INTERVAL_MS, PING_TIMEOUT_MS } from "./keepalive";

/** The longest `stopClosed` waits for a socket's close to be over. */
export const CLOSE_WAIT_MS = 3_000;

export interface HubClientOptions {
  /** The relay the pairing link named, `wss://<authority>/` (`ws://` in development). */
  url: string;
  /** The hub's channel id at the relay: 64 lowercase hex digits. */
  channel: string;
  /** This phone's key pair for the pairing; null for a pairing the hub has forgotten. */
  key: KeyPair | null;
  /** Makes sockets that carry whole frames: in the app, encrypted ones, made for the hub's
   * key and this `key` (secureSocket.ts), given `<url>v1/phone/<channel>`. */
  factory: SocketFactory;
  now?: () => number;
  /** Runs `fn` after `ms`; returns the function that cancels it. */
  schedule?: Schedule;
  /** [0, 1), for the backoff's jitter. */
  random?: () => number;
  /** Cursors saved by the store, to resume from. */
  cursors?: Record<string, Cursor>;
  /** A connection the app makes from the background (to hand a Live Activity token over, or to
   * send a Deny): its hello says `background: true`, so the hub doesn't take it for the app in
   * front. Any other client sends no such field. */
  background?: boolean;
  /** The least time between two batches handed to `onBatch` listeners, in ms (default 50). At 0
   * every frame is handed on as it is taken: for a consumer that batches already, as the Fleet's
   * coalescer does for every Mac's client. */
  batchMs?: number;
}

/** Past the hub's own deadline for an answer (30 s, swept every 1 s), and the trip back. */
export const REQUEST_TIMEOUT_MS = 45_000;
/** A request that times out takes the link down only if nothing came over it for this long. */
const QUIET_MS = 10_000;
export const HANDSHAKE_TIMEOUT_MS = 15_000;
const BATCH_INTERVAL_MS = 50;
/** A link ready this long counts as good: its drop starts the backoff over. */
const STABLE_MS = 10_000;

interface Pending {
  /** Takes only an answer of the kind `expects`. */
  resolve: (answer: Ack) => void;
  reject: (error: Refusal) => void;
  cancel: () => void;
  /** The kind of frame that answers it (requests.ts). */
  expects: AnswerType;
  /** The most characters of a refusal's words kept. */
  words: number;
}

/** A command as the frame the hub reads. One past the hub's MAX_MESSAGE would make it end the
 * whole channel, so it is refused here instead (`TooLarge`), never sent. The prompt limit counts
 * the text's bytes, and JSON escaping can grow them (a control character is six bytes). */
const frameOf = (cmd: Record<string, unknown>, req: number): string => {
  const json = JSON.stringify({ ...cmd, v: PROTOCOL_VERSION, req });
  if (json.length > MAX_MESSAGE / 3 && utf8Length(json) > MAX_MESSAGE) throw new TooLarge();
  return json;
};

/** Thrown by `frameOf` for a command too big to send. */
class TooLarge extends Error {}

/** Whether `cmd` would go as one frame within the hub's MAX_MESSAGE (with the largest `req`), for
 * a caller that must know before doing anything else (Deny, then the prompt). */
export function fitsFrame(cmd: Record<string, unknown>): boolean {
  try {
    frameOf(cmd, Number.MAX_SAFE_INTEGER);
    return true;
  } catch {
    return false;
  }
}

/**
 * The phone's side of the hub protocol, with no React Native in it.
 *
 * `start()` connects through the relay to `<url>v1/phone/<channel>` (the socket runs the handshake
 * with the device key), says `hello` and, right behind it, subscribes every wanted session after
 * its cursor; on `welcome` it is `ready`, and only then are requests sent. A lost connection
 * reconnects with a jittered backoff (started over once a link has been ready for 10 s) until
 * `stop()` (the app went to the background), which closes the socket and leaves no timer
 * behind. Only a `refused` with code `unpaired` or `revoked` forgets the key and ends in the
 * `unpaired` state; a closed socket never does, whatever its code (the relay's 4404 for a Mac it
 * has no hub for is `offline`).
 *
 * Frames reach `onBatch` listeners in order, at most once per 50 ms (`batchMs`; at 0, each as it
 * is taken). A session's events are deduplicated by `(journal, seq)`. `subscribed` frames are
 * passed on as they come, so a consumer sees `from: "start"` (a reset) in its place in the
 * stream.
 *
 * While ready, the channel's encrypted ping goes out after 25 s of quiet; no pong within 10 s takes
 * the link for dead, as a request timeout does. Pings are the channel's: they are never frames,
 * and no caller's request rides on them.
 */
export class HubClient {
  /** The relay's address, wss://.../ */
  readonly url: string;
  /** The hub's channel id at the relay. */
  readonly channel: string;
  private keyValue: KeyPair | null;
  private readonly factory: SocketFactory;
  private readonly now: () => number;
  private readonly schedule: Schedule;
  private readonly background: boolean;
  private readonly batchMs: number;
  private readonly backoff: Backoff;
  private readonly cursors: Cursors;
  /** The channel's ping while ready (keepalive.ts); it also knows when the link last spoke. */
  private readonly keepalive: Keepalive;
  /** The sessions streamed, and their commands in flight (subscriptions.ts). */
  private readonly subscriptions: Subscriptions;

  private stateValue: HubState;
  private running = false;
  /** How many times `start()` has started the client. */
  private started = 0;
  private socket: Socket | null = null;
  private nextReq = 1;
  private cancelReconnect: (() => void) | null = null;
  private cancelHandshake: (() => void) | null = null;
  /** When this connection said welcome; null before. */
  private readyAt: number | null = null;
  /** This connection's hello has gone: a subscribe may follow it, before the welcome. */
  private helloSent = false;

  private readonly pending = new Map<number, Pending>();
  private readonly subscribeFailedListeners = new Set<(session: string, refusal: Refusal) => void>();
  private readonly pairings = new Set<() => void>();

  private buffer: BatchItem[] = [];
  private cancelFlush: (() => void) | null = null;
  private lastFlush = Number.NEGATIVE_INFINITY;

  private readonly batchListeners = new Set<(frames: BatchItem[]) => void>();
  private readonly stateListeners = new Set<(state: HubState) => void>();

  constructor(opts: HubClientOptions) {
    this.url = opts.url;
    this.channel = opts.channel;
    this.keyValue = opts.key;
    this.background = opts.background === true;
    this.batchMs = opts.batchMs ?? BATCH_INTERVAL_MS;
    this.factory = opts.factory;
    this.now = opts.now ?? Date.now;
    this.schedule = opts.schedule ?? timeoutSchedule;
    this.backoff = new Backoff(opts.random);
    this.cursors = new Cursors(opts.cursors);
    this.keepalive = new Keepalive({
      schedule: this.schedule,
      now: this.now,
      // Armed only while a socket is up: `teardown` stops it before the socket goes.
      ping: () => this.socket !== null && this.socket.ping(),
      onDead: () => this.lost(),
    });
    this.subscriptions = new Subscriptions({
      cursors: this.cursors,
      schedule: this.schedule,
      open: () => this.helloSent,
      send: (cmd) => this.send(cmd),
      queue: (item) => this.queue(item),
      failed: (session, refusal) => {
        for (const fn of [...this.subscribeFailedListeners]) {
          try {
            fn(session, refusal);
          } catch {
            // One listener's failure is not the connection's.
          }
        }
      },
    });
    this.stateValue = opts.key === null ? "unpaired" : "offline";
  }

  get state(): HubState {
    return this.stateValue;
  }

  /** Which run the client is in: a new number at each `start()` that connects, and null while it
   * is stopped (by `stop()`, or the hub refusing the key). Every attempt to connect is of a run. */
  get run(): number | null {
    return this.running ? this.started : null;
  }

  /** The device key; null once the hub unpaired this phone. */
  get key(): KeyPair | null {
    return this.keyValue;
  }

  /** Where each session's stream has got to, for a client that takes over this pairing. */
  cursorsNow(): Record<string, Cursor> {
    return this.cursors.snapshot();
  }

  /** The address of the phone's sockets: the relay's phone path for the hub's channel. */
  private get socketUrl(): string {
    return `${this.url}v1/phone/${this.channel}`;
  }

  /**
   * Pairs this client's key with the Mac, on a connection of its own: sends `pair` with the
   * one-time `secret`, the phone's `name` and `platform`, and hands `onCode` the six digits of the
   * hub's `pair_code` (the code the Mac shows its owner) when it comes; never before. Resolves
   * with the device's name and the Mac's (as the hub sent it, untrusted) on `paired`, rejects with
   * the hub's refusal, or `lost` when the connection goes, its channel has not opened in 10 s, or
   * no answer comes in 130 s. The hub closes the paired connection: `start()` then connects again
   * and says hello. `stop()` ends a pairing still out (`lost`). The exchange is pairOver's
   * (pairing.ts).
   */
  pair(secret: string, name: string, platform: string, onCode: (code: string) => void): Promise<{ device: string; name: string }> {
    if (this.keyValue === null) return Promise.reject(new Refusal("unsent", UNREACHABLE));
    let socket: Socket;
    try {
      socket = this.factory(this.socketUrl);
    } catch (error) {
      return Promise.reject(error); // rejects, as every other failure to pair does; never throws
    }
    const attempt = pairOver(socket, this.schedule, this.nextReq++, { secret, name, platform }, onCode);
    this.pairings.add(attempt.abort);
    const over = (): void => {
      this.pairings.delete(attempt.abort);
    };
    attempt.done.then(over, over);
    return attempt.done;
  }

  /** Connects (foreground). Does nothing when running already, or with no key. */
  start(): void {
    if (this.running || this.keyValue === null) return;
    this.running = true;
    this.started += 1;
    this.backoff.reset();
    this.connect();
  }

  /** Goes to the background: delivers what is buffered, closes the socket, cancels every timer.
   * `closed`, when given, is called once that socket's close is over (at once with none). */
  stop(closed?: () => void): void {
    this.running = false;
    this.cancelReconnect?.();
    this.cancelReconnect = null;
    this.cancelHandshake?.();
    this.cancelHandshake = null;
    for (const abort of [...this.pairings]) abort();
    this.flush();
    this.teardown(closed);
    if (this.stateValue !== "unpaired") this.setState("offline");
  }

  /** Stops as `stop()` does, and resolves once the socket's close is over (the relay has seen the
   * phone go, and tells the hub), or after `limitMs` at most: a relay that never ends the close
   * holds nothing up. */
  stopClosed(limitMs = CLOSE_WAIT_MS): Promise<void> {
    return new Promise((resolve) => {
      let over = false;
      const finish = (): void => {
        if (over) return;
        over = true;
        cancel();
        resolve();
      };
      const cancel = this.schedule(finish, limitMs);
      this.stop(finish);
    });
  }

  /** Connects now instead of waiting out the backoff (the user pulled to refresh). A link that is
   * up or opening is left alone; a stopped client starts. */
  retry(): void {
    if (!this.running) {
      this.start();
      return;
    }
    if (this.cancelReconnect === null) return;
    this.cancelReconnect();
    this.cancelReconnect = null;
    this.connect();
  }

  /** Sends a command and resolves with the frame its command implies: `recent`, `changes` or
   * `diff` for those three, `ack` for any other (`AnswerOf`, requests.ts). Rejects with a
   * `Refusal`: the hub's code and words, `invalid` for an answer of another kind, `lost` after
   * 45 s, or `unsent` when not ready. The hub answers a command it gave up on (30 s, swept every
   * second) with its own `timeout`, so the phone waits longer than that. A request with no answer
   * in 45 s on a link that has also been silent for 10 s takes the link for dead: the socket is
   * closed and the client reconnects with its backoff, resuming every session from its cursor. A
   * link that is still talking is kept. */
  request<C extends RequestBody>(cmd: C): Promise<AnswerOf<C>> {
    const socket = this.socket;
    if (this.stateValue !== "ready" || !socket) {
      return Promise.reject(new Refusal("unsent", UNREACHABLE));
    }
    const req = this.nextReq++;
    return new Promise<AnswerOf<C>>((resolve, reject) => {
      const cancel = this.schedule(() => {
        this.pending.delete(req);
        reject(new Refusal("lost", NO_ANSWER));
        // A hub that is up answers in time; a half-open link (Wi-Fi gone, the Mac asleep) only
        // looks open, and is silent. Its late answers die with it. One that spoke lately is alive.
        if (this.socket === socket && this.keepalive.quietFor() >= QUIET_MS) this.lost();
      }, REQUEST_TIMEOUT_MS);
      // `answered` resolves it only with a frame of the kind `expects`: the kind `AnswerOf<C>` is.
      const settle = resolve as (answer: Ack) => void;
      this.pending.set(req, { resolve: settle, reject, cancel, expects: answerType(cmd), words: wordsOf(cmd) });
      try {
        socket.send(frameOf(cmd, req));
      } catch (error) {
        this.pending.delete(req);
        cancel();
        reject(
          error instanceof TooLarge
            ? new Refusal("too_large", "That's too long to send.")
            : new Refusal("unsent", UNREACHABLE),
        );
      }
    });
  }

  /** Streams a session: replays after its cursor, then live, and again after every reconnect.
   * `fresh` forgets the cursor first, for a store that holds no transcript to resume. A session
   * already subscribed on this connection is unsubscribed first, and the new subscribe waits
   * for that ack so that no stale live event lands among the replay. */
  subscribe(session: string, fresh = false): void {
    this.subscriptions.want(session, fresh);
  }

  /** Stops streaming a session. Its cursor is kept for a later subscribe. */
  unsubscribe(session: string): void {
    this.subscriptions.drop(session);
  }

  /** Unsubscribes and drops the session's cursor, for a session that ended. */
  forget(session: string): void {
    this.subscriptions.forget(session);
  }

  /** Called when a subscribe is refused for good: at once for most codes, and for
   * `rate_limited` or `timeout` after three retries 5 s apart. The session stays wanted; the
   * consumer decides whether to `forget` it. */
  onSubscribeFailed(fn: (session: string, refusal: Refusal) => void): () => void {
    this.subscribeFailedListeners.add(fn);
    return () => this.subscribeFailedListeners.delete(fn);
  }

  /** Called with each batch of frames, at most once per 50 ms (`batchMs`). Returns the
   * unsubscribe function. */
  onBatch(fn: (frames: BatchItem[]) => void): () => void {
    this.batchListeners.add(fn);
    return () => this.batchListeners.delete(fn);
  }

  onState(fn: (state: HubState) => void): () => void {
    this.stateListeners.add(fn);
    return () => this.stateListeners.delete(fn);
  }

  // Connection

  private connect(): void {
    const socket = this.factory(this.socketUrl);
    this.socket = socket;
    this.setState("connecting");
    this.cancelHandshake = this.schedule(() => {
      this.cancelHandshake = null;
      if (this.socket !== socket) return;
      socket.close();
      this.lost();
    }, HANDSHAKE_TIMEOUT_MS);

    // A socket that is no longer `this.socket` was replaced or stopped; what it still says is moot.
    socket.onopen = () => {
      if (this.socket !== socket || this.keyValue === null) return;
      this.setState("authenticating");
      if (this.socket !== socket) return; // a listener stopped the client: this socket is closed
      // No token: the hub knows the phone by the key its handshake proved.
      const hello = { v: PROTOCOL_VERSION, type: "hello", req: this.nextReq++, ...(this.background ? { background: true } : {}) };
      try {
        socket.send(JSON.stringify(hello));
      } catch {
        this.lost(); // a channel that cannot take its hello is as good as dead
        return;
      }
      // The hub handles a connection's frames in order, so subscribes right behind the hello are
      // handled once it knows the device: the replays start a round trip sooner than after the
      // welcome. A hello it refuses closes the connection, and these go with it.
      this.helloSent = true;
      this.subscriptions.opened();
    };
    socket.onmessage = (text) => {
      if (this.socket === socket) this.handle(text);
    };
    socket.onpong = () => {
      if (this.socket === socket) this.keepalive.ponged();
    };
    socket.onclose = () => {
      if (this.socket === socket) this.lost();
    };
  }

  /** The socket is gone (or given up on): fail what waits, and come back if still wanted. */
  private lost(): void {
    // A link that was good for a while starts the climb over; one that drops just after its
    // welcome (a flapping network, a hub in a crash loop) keeps climbing.
    if (this.readyAt !== null && this.now() - this.readyAt >= STABLE_MS) this.backoff.reset();
    this.teardown();
    if (!this.running || this.stateValue === "unpaired") return;
    this.setState("offline");
    this.cancelReconnect = this.schedule(() => {
      this.cancelReconnect = null;
      if (this.running) this.connect();
    }, this.backoff.next());
  }

  /** Detaches and closes the socket, and fails every request that waits on it. `closed` is called
   * once the close is over (at once when there was no socket). */
  private teardown(closed?: () => void): void {
    this.cancelHandshake?.();
    this.cancelHandshake = null;
    this.keepalive.stop();
    this.readyAt = null;
    this.helloSent = false;
    const socket = this.socket;
    this.socket = null;
    if (socket) {
      socket.onopen = socket.onmessage = socket.onclose = socket.onpong = undefined;
      try {
        socket.close(closed);
      } catch {
        // Already closed.
        closed?.();
      }
    } else {
      closed?.();
    }
    for (const [, entry] of this.pending) {
      entry.cancel();
      entry.reject(new Refusal("lost", UNREACHABLE));
    }
    this.pending.clear();
    // A new connection has no stale frames and no subscriptions.
    this.subscriptions.reset();
  }

  private unpair(): void {
    this.keyValue = null;
    this.running = false;
    this.cancelReconnect?.();
    this.cancelReconnect = null;
    this.flush();
    this.teardown();
    this.setState("unpaired");
  }

  private setState(state: HubState): void {
    if (state === this.stateValue) return;
    this.stateValue = state;
    for (const fn of [...this.stateListeners]) {
      try {
        fn(state);
      } catch {
        // One listener's failure is not the connection's.
      }
    }
  }

  // Frames

  private handle(text: string): void {
    this.keepalive.heard();
    const frame = parseFrame(text);
    if (!frame) return;
    switch (frame.type) {
      case "welcome": {
        const socket = this.socket;
        this.cancelHandshake?.();
        this.cancelHandshake = null;
        this.readyAt = this.now();
        this.setState("ready");
        // A listener may have stopped (and started) the client: the keepalive is this socket's only.
        if (this.socket === socket) this.keepalive.arm();
        return; // the wanted sessions were subscribed right behind the hello
      }
      case "paired":
      case "pair_code":
        return; // only answer a pairing, which has its own connection
      case "ack":
      case "recent": {
        if (this.answered(frame)) return;
        this.subscriptions.acked(frame.req); // else a late answer to a request that timed out: dropped
        return;
      }
      case "changes":
      case "diff":
        // Only ever an answer to a request: a late one (it timed out) is dropped.
        this.answered(frame);
        return;
      case "refused":
        this.refused(frame);
        return;
      case "event":
        if (!this.subscriptions.takes(frame.session)) return;
        if (this.cursors.accept(frame.session, frame.journal, frame.seq)) this.queue(frame);
        return;
      case "subscribed":
        if (!this.subscriptions.takes(frame.session)) return;
        this.subscriptions.replaying(frame.session);
        this.cursors.apply(frame.session, frame.from, frame.journals);
        this.queue(frame);
        return;
      default:
        this.queue(frame);
    }
  }

  /** Settles the request `frame` answers, if one waits: with the frame (`changes` and `diff`
   * cleaned, answers.ts) when it is of the kind the request expects, else with a refusal. False
   * when no request waits on its `req`. */
  private answered(frame: AckFrame | RecentFrame | ChangesFrame | DiffFrame): boolean {
    const entry = this.pending.get(frame.req);
    if (!entry) return false;
    this.pending.delete(frame.req);
    entry.cancel();
    if (frame.type !== entry.expects) entry.reject(new Refusal("invalid", WRONG));
    else if (frame.type === "changes") entry.resolve(cleanChanges(frame));
    else if (frame.type === "diff") entry.resolve(cleanDiff(frame));
    else entry.resolve(frame);
    return true;
  }

  private refused(frame: RefusedFrame): void {
    const entry = this.pending.get(frame.req);
    if (entry) {
      this.pending.delete(frame.req);
      entry.cancel();
      entry.reject(refusalOf(frame, entry.words));
    } else if (!this.subscriptions.refused(frame) && frame.req === 0) {
      this.queue(frame); // unsolicited (a revoked phone) or to a frame the hub could not parse
    }
    if (isUnpaired(frame.code)) this.unpair();
  }

  /** Sends a command whose answer the caller does not await; returns its req, or null when unsent. */
  private send(cmd: { type: string } & Record<string, unknown>): number | null {
    const socket = this.socket;
    if (!socket) return null;
    const req = this.nextReq++;
    try {
      socket.send(frameOf(cmd, req));
      return req;
    } catch {
      return null;
    }
  }

  // Batching

  private queue(frame: BatchItem): void {
    this.buffer.push(frame);
    if (this.batchMs <= 0) {
      this.flush(); // no window of its own: the consumer batches
      return;
    }
    if (this.cancelFlush) return;
    const wait = Math.max(0, this.lastFlush + this.batchMs - this.now());
    this.cancelFlush = this.schedule(() => {
      this.cancelFlush = null;
      this.flush();
    }, wait);
  }

  /** Hands the buffered frames to the listeners. */
  private flush(): void {
    this.cancelFlush?.();
    this.cancelFlush = null;
    if (this.buffer.length === 0) return;
    const frames = this.buffer;
    this.buffer = [];
    this.lastFlush = this.now();
    for (const fn of [...this.batchListeners]) {
      try {
        fn(frames);
      } catch {
        // One listener's failure is not the connection's.
      }
    }
  }
}
