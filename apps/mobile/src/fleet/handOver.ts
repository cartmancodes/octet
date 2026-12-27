// Background sends: one command to one Mac over a connection of its own, for the app in the
// background (its links are closed), and the stop of every one under way to a Mac that goes.
import { CLOSE_WAIT_MS, Refusal, type HubClient, type RequestBody } from "../client/HubClient";
import type { Schedule } from "../util/schedule";
import { settleOnce } from "../util/settle";
import type { MacLink } from "./macLink";

/** How long a background connection (`Fleet.sendInBackground`) stays open, at most: well inside
 * the time iOS gives an app woken in the background. */
export const HAND_OVER_MS = 10_000;

/** What came of a background send: the Mac acked it; the Mac answered a no it would give again;
 * or no answer is known, or only a "not now" (no answer in time, the link dropped or was never
 * made, the phone is unpaired there, the command could not be written, the hub or the session was
 * busy), or a refusal the phone does not know. */
export type HandOverResult = "acked" | "refused" | "lost";

/**
 * The refusals that are the Mac's no to the command, which it would give again: sending it later
 * would be refused too. `invalid` (no such approval waiting, or malformed), `not_allowed` and
 * `turn_open`. Every other refusal is no answer, or not the last one, and sending it again later
 * may be taken:
 * - the phone's own: `unsent` (never sent), `lost` (sent, no answer), `too_large` (not written);
 * - the hub's "not now": `busy` (the session is not keeping up, or the approval only just
 *   opened), `rate_limited`, `not_connected` (the session's link is down: never delivered);
 * - the hub's "outcome unknown": `timeout` (the session did not answer in time), `unavailable`
 *   (among others, the session's link dropped with the command waiting);
 * - an unpaired phone (`unpaired`, `revoked`), whose refusal says nothing of the command;
 * - a code the phone does not know (`refused` frames are not checked for theirs): a newer hub's
 *   may be a "not now".
 * (activityRegistrar.ts's `RETRIED`, the registrations it tries once more, is a narrower choice
 * for another command: it leaves `not_connected` out.)
 */
const THE_MACS_NO = new Set<Refusal["code"]>(["invalid", "not_allowed", "turn_open"]);

/** Whether `error` is the Mac's own refusal of the command. */
const refusedByMac = (error: unknown): boolean => error instanceof Refusal && THE_MACS_NO.has(error.code);

/** The background sends under way, by Mac. */
export class HandOvers {
  /** Each send under way, by Mac: its stop, which resolves once its socket's close is over. */
  private readonly handing = new Map<string, Set<() => Promise<void>>>();

  constructor(private readonly schedule: Schedule) {}

  /**
   * Sends `body` to Mac `link` over the client `connect` makes for it alone: once it is ready,
   * `body`, then closed, once the Mac answers or after `HAND_OVER_MS`. An answer that comes after
   * the Mac was unpaired is for a pairing that is gone: `lost`.
   */
  send(link: Pick<MacLink, "id" | "gone">, connect: () => HubClient, body: RequestBody): Promise<HandOverResult> {
    return settleOnce<HandOverResult>(this.schedule, HAND_OVER_MS, "lost", (finish) => {
      const client = connect();
      let asked = false;
      const stops = this.handing.get(link.id) ?? new Set<() => Promise<void>>();
      this.handing.set(link.id, stops);
      const ended = (result: HandOverResult) => finish(link.gone ? "lost" : result);
      let closed = (): void => undefined;
      const over = new Promise<void>((resolve) => (closed = resolve));
      const stop = (): Promise<void> => {
        ended("lost");
        return over;
      };
      stops.add(stop);
      const off = client.onState((state) => {
        if (state === "unpaired") ended("lost");
        if (state !== "ready" || asked) return;
        asked = true;
        client.request(body).then(
          () => ended("acked"),
          (error: unknown) => ended(refusedByMac(error) ? "refused" : "lost"),
        );
      });
      client.start();
      return () => {
        stops.delete(stop);
        if (stops.size === 0 && this.handing.get(link.id) === stops) this.handing.delete(link.id);
        off();
        client.stop(closed);
      };
    });
  }

  /** Stops every background send to Mac `mac` that is under way: each resolves `lost`. */
  stop(mac: string): void {
    for (const stop of [...(this.handing.get(mac) ?? [])]) void stop();
  }

  /** Stops as `stop` does, and resolves once the socket of every send it stopped has closed (the
   * hub no longer counts the phone connected through it), or after `limitMs` at most. */
  stopClosed(mac: string, limitMs = CLOSE_WAIT_MS): Promise<void> {
    const closing = [...(this.handing.get(mac) ?? [])].map((stop) => stop());
    if (closing.length === 0) return Promise.resolve();
    return settleOnce<void>(this.schedule, limitMs, undefined, (finish) => {
      void Promise.all(closing).then(() => finish());
      return () => undefined;
    });
  }
}
