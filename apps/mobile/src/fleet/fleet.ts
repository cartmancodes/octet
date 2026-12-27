// The Fleet: every pairing, one `MacLink` each, and what pairing, unpairing, the app's lifecycle
// and notifications do to them.
import { Platform } from "react-native";

import { getRandomBytes } from "expo-crypto";

import { isDevBuild } from "../build";
import { HubClient, Refusal, type HubClientOptions, type RequestBody, type SocketFactory } from "../client/HubClient";
import { NOT_A_LINK, fromHex, isRelayUrl, pairLinkProblem, parsePairLink } from "../client/link";
import { newKeyPair, type KeyPair } from "../client/noise";
import { secureSocketFactory, type LinkKeys } from "../client/secureSocket";
import { webSocketFactory } from "../client/socket";
import { DEFAULT_PUSH_KINDS, readSettings, updateSettings, type Settings } from "../persist";
import { createCoalescer, type Coalescer } from "../coalesce";
import { MAX_MACS, TOO_MANY_MACS, UNNAMED_MAC, cleanMacName, keyFor, macLabel, newMacId, tapKey, type Links, type Pairing, type Tap } from "../macs";
import type { ApproveLink } from "../navigation";
import { dropPushRegistration, projectId } from "../notifications";
import type { PushKinds } from "../protocol";
import { hasEnded, octetStore, type OctetStore } from "../store";
import { timeoutSchedule, type Schedule } from "../util/schedule";
import { settleOnce } from "../util/settle";
import { TOKEN_KEY, keepKey, keyPairOf, keyStore, secureStore, tokenKeyOf, type Keychain } from "./keychain";
import { MacLink, macInfoOf, type LinkHost, type MacInfo } from "./macLink";
import { HAND_OVER_MS, HandOvers, type HandOverResult } from "./handOver";
import { PairingAttempt } from "./pairingAttempt";
import { PushRegistrar, type PushResult } from "./push";
import { approveNow } from "./resolve";

export { NOT_A_LINK, HAND_OVER_MS };
/** How long an approve link waits for its Mac's list before it gives up (and the Inbox stays). */
export const APPROVE_WAIT_MS = 8_000;
/** The Mac revoked this phone: only that pairing goes. */
export const unpairedNotice = (macName: string): string => `This phone was unpaired on ${macName}`;
export const UNPAIR_FAILED_NOTICE = "This phone couldn't delete its pairing. Pair again to replace it.";
/** A link with the channel id of a Mac this phone is paired with but another hub key. One `hub.key`
 * holds both, so no Mac makes such a link; the phone cannot check the channel id against the key
 * (the id is the hash of a key the link does not carry), so it holds to the key it paired with. */
export const NOT_FROM_THAT_MAC = "That link names a Mac this phone is paired with, but it isn't from that Mac";
/** The Mac took the pairing (its secret is spent and the name is registered) but the phone could
 * not keep its key: only revoking on the Mac frees the name. */
const unsaved = (name: string): string =>
  `This phone paired but couldn't save it. On the Mac run \`octet hub revoke ${name}\`, then pair again with a new code.`;

/** `loading` until the saved pairings are read; `paired` with at least one link; `unpaired`
 * shows Pair. */
export type HubStatus = "loading" | "unpaired" | "paired";

/** What a pull to refresh asked of a Mac (see `Fleet.pull`). */
export type PullKind = "live" | "connect";

export interface FleetSnapshot {
  status: HubStatus;
  /** The paired Macs, in the order paired. */
  macs: MacInfo[];
  /** Just paired, and the notifications step is up: Pair stays until `finishOffer`. */
  offer: boolean;
  /** Why some Mac did not take this phone's push registration (or why the phone could not make
   * one), for Settings: one line per Mac, named when there are several. */
  notices: string[];
  /** Why the user is on Pair (a Mac unpaired this phone, or an unpair did not finish); null for
   * a plain first pairing. Set too when one of several Macs unpaired this phone. */
  notice: string | null;
}

/** A failed pairing: `clear` says the link is no good any more (the Mac says its code is spent
 * or expired, or took the secret), so the screen forgets it; any other link is kept, to edit or
 * to try again. `cancelled` says `cancelPair` stopped it: there is nothing to show. */
export type PairResult = { ok: true; macName: string } | { ok: false; message: string; clear: boolean; cancelled?: true };

/** What a pairing that `cancelPair` stopped comes to. */
const CANCELLED: PairResult = { ok: false, message: "", clear: false, cancelled: true };

export interface FleetOptions {
  /** Makes the sockets of a link with `keys`: through the relay, end-to-end encrypted, unless a
   * test gives sockets of its own. */
  factory?: (keys: LinkKeys) => SocketFactory;
  /** Makes the key pair a new pairing pairs with; from `expo-crypto`'s randomness unless a test
   * gives its own. */
  newKey?: () => KeyPair;
  store?: OctetStore;
  /** Where the private keys are kept; the phone's keychain unless a test gives its own. */
  keychain?: Keychain;
  /** "ios" or "android"; sent to the Mac at pairing and names the default device. */
  platform?: string;
  /** Clock and timer overrides for the clients it makes (tests). */
  clientOptions?: Partial<Pick<HubClientOptions, "now" | "schedule" | "random">>;
  /** Makes a new pairing's id; `newMacId` unless a test gives its own. */
  newId?: () => string;
}

/**
 * Every pairing of the app run, one `MacLink` each: all connected in the foreground, all closed
 * in the background. The batches of every Mac go through one coalescer, so the store commits at
 * most once per 50 ms whichever Macs stream. Notifications are one choice for every Mac.
 */
export class Fleet {
  private readonly factory: (keys: LinkKeys) => SocketFactory;
  private readonly newKey: () => KeyPair;
  /** The store every link feeds. */
  readonly store: OctetStore;
  private readonly keychain: Keychain;
  private readonly platform: string;
  private readonly clientOptions: NonNullable<FleetOptions["clientOptions"]>;
  private readonly schedule: Schedule;
  private readonly newId: () => string;
  private readonly coalescer: Coalescer;

  /** The saved pairings, as last saved: a pairing whose key could not be read has no link. */
  private pairings: Pairing[] = [];
  /** The links, in the pairings' order: the one map from Mac to client. */
  private all: MacLink[] = [];
  private current: FleetSnapshot = { status: "loading", macs: [], offer: false, notices: [], notice: null };
  private readonly listeners = new Set<() => void>();
  private foreground = false;
  private savedName: string | null = null;
  /** The pairing in flight, if any. */
  private attempt: PairingAttempt | null = null;
  /** What `macs` shows of each pairing with no link (its key unreadable), kept so that the list
   * keeps its identity. */
  private unlinked = new Map<string, MacInfo>();
  private starting: Promise<void> | null = null;
  /** Unpairs whose storage writes are not done: pairing waits for them. */
  private unpairing = 0;
  /** The background sends under way (`sendInBackground`). */
  private readonly handOvers: HandOvers;
  /** Push registration, with every Mac. */
  private readonly push: PushRegistrar;
  private readonly host: LinkHost;

  constructor(opts: FleetOptions = {}) {
    this.factory = opts.factory ?? ((keys) => secureSocketFactory(keys, webSocketFactory));
    this.newKey = opts.newKey ?? (() => newKeyPair(getRandomBytes));
    this.store = opts.store ?? octetStore;
    this.keychain = opts.keychain ?? secureStore;
    this.platform = opts.platform ?? Platform.OS;
    this.clientOptions = opts.clientOptions ?? {};
    this.newId = opts.newId ?? newMacId;
    this.schedule = this.clientOptions.schedule ?? timeoutSchedule;
    const store = this.store;
    this.coalescer = createCoalescer((batches) => store.getState().applyBatches(batches), {
      now: this.clientOptions.now,
      schedule: this.schedule,
    });
    this.handOvers = new HandOvers(this.schedule);
    this.push = new PushRegistrar({ links: () => this.all, named: (link, message) => this.named(link, message) });
    this.links = this.makeLinks();
    this.host = {
      store: this.store,
      coalescer: this.coalescer,
      links: this.links,
      schedule: this.schedule,
      syncPush: (link) => this.push.syncLink(link),
      changed: () => this.emit(),
      unpaired: (link) => this.macUnpaired(link),
    };
  }

  // What screens read

  snapshot = (): FleetSnapshot => this.current;

  subscribe = (fn: () => void): (() => void) => {
    this.listeners.add(fn);
    return () => this.listeners.delete(fn);
  };

  /** Every Mac's client, as the Fleet has them at each call: one object for the Fleet's life, so
   * that a Mac coming or going (or paired again) changes nothing that holds it. A screen that
   * shows one Mac's client reads it with `useClient`. */
  readonly links: Links;

  /** "Android phone" on Android, "iPhone" otherwise. */
  defaultName(): string {
    return this.platform === "android" ? "Android phone" : "iPhone";
  }

  /** The name this phone paired under last, else the platform's. */
  initialName(): string {
    return this.savedName ?? this.defaultName();
  }

  // Lifecycle

  /** Reads the settings and the keychain, once however often it is called, and connects each
   * pairing whose key is there. At the first launch after an app from before keys, its tokens go
   * (and its pairings, which `readSettings` hands over to be forgotten): the user pairs again. A
   * keychain that cannot be read is no key for now: the pairing stays for the next launch. */
  init(): Promise<void> {
    this.starting ??= this.load();
    return this.starting;
  }

  private async load(): Promise<void> {
    const read = await readSettings();
    if (!read.ok) {
      // Settings that could not be read say nothing of the pairings: the keys stay for the next
      // launch, and this one shows Pair.
      this.emit({ status: "unpaired" });
      return;
    }
    const settings = read.settings;
    this.savedName = settings.deviceName;
    await this.finishForgetting(settings);
    if (settings.beforeKeys) await this.dropTokenFromBefore();
    const pairings = settings.pairings;
    const keys = await Promise.all(pairings.map((p) => this.keychain.get(tokenKeyOf(p.id)).then((t) => t, () => undefined)));
    const kept: Pairing[] = [];
    const links: MacLink[] = [];
    const dropped: string[] = [];
    const development = isDevBuild();
    pairings.forEach((pairing, i) => {
      const hex = keys[i];
      const key = typeof hex === "string" ? keyPairOf(hex) : null;
      if (!isRelayUrl(pairing.relay, development)) {
        // A relay that is not one a link gives (a tampered value) can reach nowhere it should.
        dropped.push(pairing.id);
      } else if (hex === undefined) {
        // Unreadable now: kept, not connected.
        kept.push(pairing);
      } else if (key === null) {
        // No key, or not one: it can reach nothing.
        dropped.push(pairing.id);
      } else {
        kept.push(pairing);
        links.push(new MacLink(this.host, pairing, this.clientFor(pairing, key)));
      }
    });
    // They go as an unpair's do: each id is in `forget` until its key is deleted, at the next launch
    // if the keychain will not let go now.
    if (dropped.length > 0) await this.removeStored(dropped, false);
    this.pairings = kept;
    this.all = links;
    for (const link of links) link.attach();
    this.emit({ status: links.length > 0 ? "paired" : "unpaired" });
    if (this.foreground) for (const link of links) link.client.start();
  }

  /** Deletes the keychain entries of pairings that went while the keychain would not let go, and
   * of pairings from before keys. */
  private async finishForgetting(settings: Settings): Promise<void> {
    if (settings.forget.length === 0) return;
    const done: string[] = [];
    for (const id of settings.forget) {
      // A pairing that is still saved keeps its entry (an id is never made twice, but be sure).
      if (settings.pairings.some((p) => p.id === id)) done.push(id);
      else if (await this.keychain.delete(tokenKeyOf(id)).then(() => true, () => false)) done.push(id);
    }
    if (done.length > 0) await updateSettings((s) => ({ forget: s.forget.filter((id) => !done.includes(id)) }));
  }

  /** Deletes the token the app kept while it had one pairing, before keys, and saves the settings
   * as this version writes them (with no `hubUrl`), so that this is done once. A keychain that will
   * not let go leaves both for the next launch. */
  private async dropTokenFromBefore(): Promise<void> {
    if (await this.keychain.delete(TOKEN_KEY).then(() => true, () => false)) await updateSettings(() => ({}));
  }

  /** A client for `pairing` (its relay, channel and hub key), as device `key`. */
  private clientFor(
    pairing: Pick<Pairing, "relay" | "channel" | "hubKey">,
    key: KeyPair,
    extra: Pick<HubClientOptions, "cursors" | "background"> = {},
  ): HubClient {
    // A saved hub key is 64 hex digits (persist.ts), and a link's always is; none reaches nothing.
    const hubKey = fromHex(pairing.hubKey) ?? new Uint8Array(0);
    return new HubClient({
      ...this.clientOptions,
      // The coalescer already holds every Mac's frames to one store commit per 50 ms: a window
      // of the client's own would stack on it, and with two Macs streaming double the wait.
      batchMs: 0,
      ...extra,
      url: pairing.relay,
      channel: pairing.channel,
      key,
      factory: this.factory({ hubKey, device: key }),
    });
  }

  /** The app came to the foreground (connect every link, or skip a backoff wait: the network may
   * well be back) or went to the background (close every socket and leave no timer, pings
   * included). `inactive` is not the background: a Face ID prompt passes through it. */
  setForeground(active: boolean): void {
    this.foreground = active;
    if (active) {
      // A start when stopped; leaves a live or opening link alone, and a link a pairing holds closed.
      for (const link of this.all) if (link !== this.attempt?.holding) link.client.retry();
    } else {
      this.attempt?.client.stop();
      // A stop ends each link's run: back in the foreground each Mac is coming, not asleep, until
      // an attempt of the new run ends (the store's `tried`).
      for (const link of this.all) link.client.stop();
    }
  }

  /**
   * Pairs with the Mac the link names, through its relay, with a key pair made for it: a new
   * pairing, or, for a channel already paired, one that replaces it (its id, its name, the device
   * name the Mac knows it by whatever `name` says, what the store holds of its sessions and their
   * cursors kept) once the hub has answered `paired`; until
   * then the pairing already held is left as it is, but its link is closed (the hub refuses a
   * pairing under the name of a phone connected to it), and so is any background send to that Mac
   * under way (it comes back `lost`, which its caller holds for the link): `pair` is sent once
   * those closes are over (`stopClosed`), no background send to that Mac is made until the
   * pairing ends, and a pairing that fails or is cancelled connects that link again. `onCode` is handed the hub's six digits when
   * the Mac holds this phone for its owner's answer, and only then. On success the private key is
   * in its keychain entry, the pairing in settings, and the link connects again and says hello
   * (the hub closes the connection it paired on). A 5th channel, or a channel already paired
   * with another hub key, is refused before any network call. Failures come back as the words to
   * show; a pairing `cancelPair` stopped comes back `cancelled`.
   */
  async pair(link: string, name: string, onCode: (code: string) => void = () => undefined): Promise<PairResult> {
    if (this.attempt) return { ok: false, message: "Already pairing", clear: false };
    if (this.unpairing > 0) return { ok: false, message: "Finishing unpairing. Try again in a moment.", clear: false };
    const development = isDevBuild();
    const parsed = parsePairLink(link, development);
    if (!parsed) return { ok: false, message: pairLinkProblem(link, development) ?? NOT_A_LINK, clear: false };
    const before = this.pairings.find((p) => p.channel === parsed.channel);
    if (!before && this.pairings.length >= MAX_MACS) return { ok: false, message: TOO_MANY_MACS, clear: false };
    if (before && before.hubKey !== parsed.hubKey) return { ok: false, message: NOT_FROM_THAT_MAC, clear: false };
    // A Mac paired again is sent the name it knows this phone by: the hub replaces the device of
    // that name, and under another one the old key would stay paired there.
    const deviceName = before?.deviceName ?? (name.trim() === "" ? this.defaultName() : name.trim());
    // The id is made before the Mac spends its code: nothing after the Mac's answer can fail but
    // the saves, which say how to recover.
    const id = before?.id ?? this.freshId(this.pairings);
    const key = this.newKey();
    const client = this.clientFor(parsed, key);
    const attempt = new PairingAttempt(id, client);
    this.attempt = attempt;
    // The hub refuses a pairing under the name of a phone connected to it at that moment: the
    // Mac's own link closes first, and `pair` goes only once that close is over. Unless the
    // pairing replaces it, it connects again when the pairing ends.
    const holding = before ? (this.all.find((l) => l.id === id) ?? null) : null;
    attempt.holding = holding;
    let restore = holding;
    if (this.current.notice !== null) this.emit({ notice: null });
    try {
      if (holding) {
        await Promise.all([holding.client.stopClosed(), this.handOvers.stopClosed(id)]);
        if (attempt.cancelled) return CANCELLED;
      }
      const paired = await client.pair(parsed.secret, deviceName, this.platform, onCode);
      // A `paired` that came with the cancel, or just before it, is not kept: no key, no pairing,
      // and the Mac's old link (of a pairing again) goes on as it was.
      if (attempt.cancelled) return CANCELLED;
      attempt.saving = true;
      // The hub has replaced the old key (and closed its connections): the Mac's old link stops
      // now, before the saves, so that it cannot come back meanwhile to be refused as unpaired.
      const old = this.all.find((l) => l.id === id);
      const cursors = old?.client.cursorsNow();
      if (old) {
        old.client.stop();
        attempt.replaced = old;
      }
      restore = null;
      const macName = before?.macName ?? cleanMacName(paired.name) ?? UNNAMED_MAC;
      const pairing: Pairing = { id, relay: parsed.relay, channel: parsed.channel, hubKey: parsed.hubKey, deviceName, macName };
      const keys = keyStore(this.keychain, pairing.id);
      let notifications = false;
      const kept =
        (await keepKey(keys, key)) &&
        (await updateSettings((s) => {
          notifications = s.notifications;
          return { pairings: withPairing(s.pairings, pairing), deviceName };
        }));
      if (!kept) {
        await keys.clear().catch(() => undefined);
        // Nothing was replaced on the phone: the old link goes on as it was, and hears from its Mac
        // itself whether the hub still knows it.
        attempt.replaced = null;
        if (old && this.all.includes(old) && this.foreground) old.client.start();
        return { ok: false, message: unsaved(deviceName), clear: true };
      }
      this.pairings = withPairing(this.pairings, pairing);
      this.savedName = deviceName;
      // The Mac's old link gives way to the new one, which picks its sessions up where the old one
      // had them.
      if (old && this.all.includes(old)) this.drop(old, { keepStore: true });
      // The notifications step, unless they are on already (the new Mac is sent them at ready), or
      // the user cancelled while it saved: nothing shows for a pairing they left.
      const offer = !attempt.cancelled && projectId() !== null && !notifications;
      this.adopt(pairing, this.clientFor(pairing, key, { cursors }), offer);
      return { ok: true, macName };
    } catch (error) {
      if (attempt.cancelled) return CANCELLED;
      if (!(error instanceof Refusal)) return { ok: false, message: "Pairing failed", clear: false };
      // Only a spent or expired code, or a no at the Mac, is refused as `unpaired`; on any other
      // refusal the Mac keeps the code, and the link is good to try again (another device name, a
      // moment later).
      return { ok: false, message: error.message, clear: error.code === "unpaired" };
    } finally {
      this.attempt = null;
      if (restore && this.all.includes(restore) && this.foreground) restore.client.start();
    }
  }

  /**
   * Stops the pairing in flight, if any: its socket closes, and its `pair()` comes back
   * `cancelled`, keeping no key and no pairing, whatever the hub answers after. A pairing of a Mac
   * paired already leaves that pairing as it was, and its link (closed for the pairing) connects
   * again. Once the phone has heard
   * `paired` and begun to save, the save goes on, as the hub has the device by then, but it
   * shows nothing: no notifications step.
   *
   * The hub may have said yes all the same: it then lists a device this phone never kept, which
   * the owner can revoke at the Mac (`octet hub revoke`). For a Mac paired again, that yes
   * replaced the old key there, and the old link hears it is unpaired.
   */
  cancelPair(): void {
    const { attempt } = this;
    if (!attempt) return;
    attempt.cancelled = true;
    if (!attempt.saving) attempt.client.stop();
  }

  /** A new pairing id, not one of `taken`'s. */
  private freshId(taken: readonly Pairing[]): string {
    let id = this.newId();
    for (let i = 0; i < 8 && taken.some((p) => p.id === id); i++) id = this.newId();
    return id;
  }

  /** Renames Mac `mac` (cleaned: 1 to 40 characters). False for a blank name or a Mac that is
   * not paired; the answer of the save otherwise. */
  async rename(mac: string, name: string): Promise<boolean> {
    const macName = cleanMacName(name);
    if (macName === null || !this.pairings.some((p) => p.id === mac)) return false;
    const renamed = (list: Pairing[]) => list.map((p) => (p.id === mac ? { ...p, macName } : p));
    this.pairings = renamed(this.pairings);
    this.all.find((l) => l.id === mac)?.rename(macName);
    this.emit();
    return updateSettings((s) => ({ pairings: renamed(s.pairings) }));
  }

  /**
   * The user unpairs Mac `mac` (with none, every Mac): each one's connection and what it sent
   * (keys, views, drafts, sent texts and toasts) are dropped at once, and Pair shows, with no
   * notice, when no Mac is left. Each ready link first tells its Mac "notifications off" (see
   * `MacLink.goodbye`); when no Mac is left and none of those unpaired had a link, the phone
   * drops its push registration instead. Then the pairing leaves settings and its key the keychain
   * (tried twice). If either will not go, the notice says so; a key left behind is deleted at the
   * next launch. The device name stays to prefill the next pairing. The Mac keeps listing the phone
   * until `octet hub revoke` there. Pairing waits for the writes, so they cannot delete a new
   * key.
   */
  async unpair(mac?: string): Promise<void> {
    // A pairing with no link (its key unreadable) is unpaired too.
    const ids = this.pairings.filter((p) => mac === undefined || p.id === mac).map((p) => p.id);
    if (ids.length === 0) return;
    this.unpairing += 1;
    try {
      const last = ids.length === this.pairings.length;
      const going = this.all.filter((l) => ids.includes(l.id));
      // A background send still on its way could land a register_activity after the goodbye's
      // clear_activity: it stops first.
      for (const id of ids) this.handOvers.stop(id);
      for (const link of going) {
        // Best effort, sent before the link is released and never waited on.
        link.goodbye(last);
        this.drop(link);
      }
      // A pairing with no link fed the store nothing, but its drafts are kept on this phone: its
      // reset forgets them, as dropping a link does.
      for (const id of ids) if (!going.some((l) => l.id === id)) this.store.getState().reset(id);
      // No Mac is left, and none of these had a link to say "notifications off" on (each had its
      // key unreadable): the phone drops its push registration itself, so that any Mac still
      // pushing to it bounces and forgets the token.
      if (last && going.length === 0) void dropPushRegistration();
      const removed = this.removeStored(ids, last);
      // Before any await: a foreground event now finds no client to start.
      this.emit(this.all.length === 0 ? { status: "unpaired", notice: null, offer: false } : { notice: null });
      if (!(await removed)) this.emit({ notice: UNPAIR_FAILED_NOTICE });
    } finally {
      this.unpairing -= 1;
    }
  }

  /** The Mac refused this phone's key as unpaired or revoked: only its pairing goes (its key
   * deleted), and the notice names it; Pair shows when no Mac is left. Only the hub's refusal,
   * inside the encrypted channel, gets here; a dropped network or a close from the relay never
   * does. Nor does the refusal of a link a pairing of its Mac has just replaced. */
  private macUnpaired(link: MacLink): void {
    if (!this.all.includes(link) || link === this.attempt?.replaced) return;
    const last = this.pairings.every((p) => p.id === link.id);
    const name = this.labelOf(link);
    this.drop(link);
    this.unpairing += 1;
    void this.removeStored([link.id], last).finally(() => {
      this.unpairing -= 1;
    });
    const notice = unpairedNotice(name);
    this.emit(this.all.length === 0 ? { status: "unpaired", notice, offer: false } : { notice });
  }

  /** Lets go of `link`: it stops feeding the store, and the store forgets what its Mac sent, but
   * with `keepStore` (a link that a new pairing of its Mac replaces, and feeds on from there). */
  private drop(link: MacLink, { keepStore = false }: { keepStore?: boolean } = {}): void {
    this.handOvers.stop(link.id);
    link.release();
    this.all = this.all.filter((l) => l !== link);
    if (!keepStore) this.store.getState().reset(link.id);
  }

  /** Removes pairings `ids` from settings and their keys from the keychain. With `last`, no Mac
   * is left: notifications go off with the kinds back at the defaults, so that a new pairing
   * starts there on the Mac (which forgot this phone's push token with the phone). False when
   * either could not be done; a key left is in `forget`, for the next launch. */
  private async removeStored(ids: string[], last: boolean): Promise<boolean> {
    this.pairings = this.pairings.filter((p) => !ids.includes(p.id));
    const settings = await updateSettings((s) => ({
      pairings: s.pairings.filter((p) => !ids.includes(p.id)),
      forget: [...new Set([...s.forget, ...ids])],
      ...(last ? { notifications: false, pushKinds: DEFAULT_PUSH_KINDS } : {}),
    }));
    const deleted: string[] = [];
    for (const id of ids) {
      // The same Mac pairing again meanwhile keeps its id: its new key is not this one's to
      // delete. (The id stays in `forget`, which the next launch drops for a saved pairing.)
      if (id === this.attempt?.id || this.pairings.some((p) => p.id === id)) continue;
      const clear = () => this.keychain.delete(tokenKeyOf(id)).then(() => true, () => false);
      if ((await clear()) || (await clear())) deleted.push(id);
    }
    if (settings && deleted.length > 0) await updateSettings((s) => ({ forget: s.forget.filter((id) => !deleted.includes(id)) }));
    return settings && ids.every((id) => deleted.includes(id) || this.pairings.some((p) => p.id === id) || id === this.attempt?.id);
  }

  /** Makes `client` Mac `pairing.id`'s link, feeding the store, and connects it if in the
   * foreground. `offer` holds Pair for the notifications step. */
  private adopt(pairing: Pairing, client: HubClient, offer: boolean): void {
    const link = new MacLink(this.host, pairing, client);
    const order = (l: MacLink) => this.pairings.findIndex((p) => p.id === l.id);
    this.all = [...this.all, link].sort((a, b) => order(a) - order(b));
    link.attach();
    this.emit({ status: "paired", notice: null, offer });
    if (this.foreground) client.start();
  }

  // Notifications

  /** Turns notifications on, on every Mac (see `PushRegistrar.turnOn`). */
  turnOnNotifications(): Promise<PushResult> {
    return this.push.turnOn();
  }

  /** Turns one kind of push on or off, on every Mac (see `PushRegistrar.setKind`). */
  setPushKind(kind: keyof PushKinds, on: boolean): Promise<PushResult> {
    return this.push.setKind(kind, on);
  }

  /** The phone's key of session `raw` on the Mac whose channel id is `channel` (see `keyFor`): the
   * one way from what a hub sends (a push, the Island, an approve link) to a key. Null for no
   * channel, a channel no pairing has, and a raw id that is not one. A pairing with no link
   * counts. */
  keyFor(channel: string | null, raw: string): string | null {
    return keyFor(this.pairings, channel, raw);
  }

  /** The key a push tap opens (see `tapKey`, which resolves through `keyFor`): null for the Inbox,
   * and for a session that Mac has ended. A pairing with no link counts: its session's screen
   * says it can't be reached. */
  tapKey(tap: Tap): string | null {
    const state = this.store.getState();
    return tapKey(tap, this.pairings, (key) => hasEnded(state, key));
  }

  /** The key of the session whose approval an approve link (the Island's Allow) names, now (see
   * `approveNow` in resolve.ts; undefined until its Mac has listed since its link was last ready,
   * which `approveKey` waits for). Nothing is sent either way: the session's screen answers it,
   * behind Face ID and the arm. */
  approveNow(link: ApproveLink): string | null | undefined {
    return approveNow(this.pairings, this.store.getState(), link);
  }

  /** `approveNow`, waiting for the Mac's list when it has not come since its link was last ready,
   * at most `APPROVE_WAIT_MS` (then null). */
  approveKey(link: ApproveLink): Promise<string | null> {
    const now = this.approveNow(link);
    if (now !== undefined) return Promise.resolve(now);
    return settleOnce<string | null>(this.schedule, APPROVE_WAIT_MS, null, (finish) =>
      this.store.subscribe(() => {
        const got = this.approveNow(link);
        if (got !== undefined) finish(got);
      }),
    );
  }

  /**
   * Sends `body` to Mac `mac` over a connection of its own, made for it alone: a hello that says
   * `background: true`, `body`, then closed, once the Mac answers or after `HAND_OVER_MS`. The hub
   * doesn't count it as the app in front, it subscribes to nothing and it feeds nothing to the
   * store. For the app in the background (its links are closed): handing the hub a Live Activity's
   * new token, or a Deny tapped on the Island. `refused` only when the Mac answered a no it would
   * give again; `lost` for no answer in time, a dropped link, an unpaired phone, a Mac with no
   * link, a command that could not be written, and a "not now" (see handOver.ts). Unpairing a Mac stops any send to it that is under way.
   * While that Mac is paired again (`pair`), none is made: `lost`.
   */
  sendInBackground(mac: string, body: RequestBody): Promise<HandOverResult> {
    const link = this.all.find((l) => l.id === mac);
    const key = link?.client.key ?? null;
    if (!link || key === null || this.attempt?.holding === link) return Promise.resolve("lost");
    return this.handOvers.send(link, () => this.clientFor(link.pairing, key, { background: true }), body);
  }

  /** The user pulled to refresh: a Mac whose link is ready is left as it is (it pushes its list as
   * it changes, so the pull waits for its next one: `live`); every other is tried now, skipping
   * what is left of its backoff (`connect`). What each Mac was asked, by id; empty with no link. */
  pull(): Map<string, PullKind> {
    const asked = new Map<string, PullKind>();
    for (const link of this.all) {
      if (link.client.state === "ready") asked.set(link.id, "live");
      else {
        link.client.retry();
        asked.set(link.id, "connect");
      }
    }
    return asked;
  }

  /** Calls `fn` each time Mac `mac`'s link delivers a batch that holds a sessions list, until the
   * function it returns is called. Nothing for a Mac with no link. */
  onListed(mac: string, fn: () => void): () => void {
    const client = this.links.client(mac);
    if (!client) return () => undefined;
    return client.onBatch((frames) => {
      if (frames.some((f) => f.type === "sessions")) fn();
    });
  }

  /** The user dismissed the notice the Inbox shows (a Mac that unpaired this phone, an unpair
   * that did not finish) while some Mac is still paired. */
  dismissNotice(): void {
    if (this.current.notice !== null) this.emit({ notice: null });
  }

  /** The user answered the notifications step (or skipped it): Pair gives way to Sessions. */
  finishOffer(): void {
    if (this.current.offer) this.emit({ offer: false });
  }

  // Internals

  /** `message` about `link`'s Mac, with its name in front when there are several Macs. */
  private named(link: MacLink, message: string): string {
    return this.pairings.length > 1 ? `${this.labelOf(link)}: ${message}` : message;
  }

  /** How `link`'s Mac is named: with its relay while another paired Mac has its name (`macLabel`). */
  private labelOf(link: MacLink): string {
    return macLabel(link.info(), this.current.macs);
  }

  /** A `Links` over the links as they are at each call. */
  private makeLinks(): Links {
    return {
      client: (mac) => this.all.find((l) => l.id === mac)?.client ?? null,
      macs: () => this.all.map((l) => l.id),
    };
  }

  /** What `macs` shows of each pairing, in order: its link's, or, with no link, its own (the
   * store holds no link state for it, so it reads offline and not tried). */
  private describeMacs(): MacInfo[] {
    const unlinked = new Map<string, MacInfo>();
    const macs = this.pairings.map((p) => {
      const link = this.all.find((l) => l.id === p.id);
      if (link) return link.info();
      const fresh = macInfoOf(p);
      const had = this.unlinked.get(p.id);
      const info: MacInfo = had && had.macName === fresh.macName && had.channel === fresh.channel && had.relay === fresh.relay ? had : fresh;
      unlinked.set(p.id, info);
      return info;
    });
    this.unlinked = unlinked;
    return macs;
  }

  /** Rebuilds what is shown of the links, with `patch`, and tells every listener. Each part
   * keeps its identity while it is the same, so a hook that selects one part (`useMacs`,
   * `useFleetStatus`...) renders again only when that part changed. */
  private emit(patch: Partial<Pick<FleetSnapshot, "status" | "offer" | "notice">> = {}): void {
    const before = this.current;
    const macs = sameItems(before.macs, this.describeMacs());
    const notices = sameItems(
      before.notices,
      this.all.flatMap((l) => (l.pushNotice === null ? [] : [this.named(l, l.pushNotice)])),
    );
    this.current = { ...before, ...patch, macs, notices };
    for (const fn of [...this.listeners]) fn();
  }
}

/** `before` when `next` holds the same items in the same order, else `next`. */
function sameItems<T>(before: T[], next: T[]): T[] {
  return before.length === next.length && next.every((x, i) => x === before[i]) ? before : next;
}

/** `list` with `pairing` in place of the one of its id, or at the end. */
function withPairing(list: readonly Pairing[], pairing: Pairing): Pairing[] {
  return list.some((p) => p.id === pairing.id) ? list.map((p) => (p.id === pairing.id ? pairing : p)) : [...list, pairing];
}
