// A pairing in flight: what `Fleet.pair` holds from its start to its end, and what an unpair, a
// refusal of the Mac's old link and `cancelPair` read of it meanwhile.
import type { HubClient } from "../client/HubClient";
import type { MacLink } from "./macLink";

export class PairingAttempt {
  /** `cancelPair` was called: before `paired` it keeps nothing, whatever the hub answers after;
   * while it saves, it shows nothing. */
  cancelled = false;
  /** It heard `paired` and is saving: too late for `cancelPair` to stop it. */
  saving = false;
  /** The link this pairing has just replaced at the hub (whose `paired` came), stopped, while it
   * saves: the hub no longer knows its key, so its refusal says nothing of the pairing that
   * replaced it. */
  replaced: MacLink | null = null;
  /** The Mac's own link, closed while this pairing is out (the hub refuses a pairing under the name
   * of a phone connected to it): nothing starts it again until the pairing is over. */
  holding: MacLink | null = null;

  constructor(
    /** The id it will keep its key under: an unpair of the same Mac meanwhile must not delete what
     * it saves. */
    readonly id: string,
    /** Its client, which is no Mac's link until it succeeds. */
    readonly client: HubClient,
  ) {}
}
