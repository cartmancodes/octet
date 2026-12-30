// For the Fleet's tests (src/fleet/fleet.*.test.ts): a Fleet over fake sockets and a clock of its
// own, its Macs reached through one relay, and the Mac's side of a pairing. Two rigs: `oneMacRig`
// pairs the one Mac (`M`) over and over, as most phones do; `macsRig` pairs several, each with an id
// of its own. Not imported by the app.
import * as SecureStore from "expo-secure-store";
import * as Notifications from "expo-notifications";

import { fromHex } from "../client/link";
import { forgetDraftsOf } from "../drafts";
import { newKeyPair } from "../client/noise";
import { Fleet, tokenKeyOf, unpairedNotice, type Keychain } from "../fleet";
import type { Pairing } from "../macs";
import { saveSettings } from "../persist";
import { createOctetStore } from "../store";
import { hideToastOf } from "../toast";
import { settle } from "./async";
import { TOKEN } from "./builders";
import { FakeClock, Sockets, channelOf, hubKeyOf, pairLinkTo, phoneUrlOf, type FakeSocket } from "./fakes";
import { M, newM } from "./keys";

export const SECRET = "ab".repeat(32);
/** The relay every Mac of these tests is reached through. */
export const RELAY = "relay.example.test";
export const PUSH = "ExponentPushToken[abc-123_XYZ]";
export const n = Notifications as jest.Mocked<typeof Notifications>;

// One Mac.

/** The one Mac's pairing link, through `RELAY`. */
export const LINK = pairLinkTo("mac", SECRET, { relay: RELAY });
/** Where its phone sockets go. */
export const URL_ = phoneUrlOf("mac", RELAY);
/** The one pairing's keychain entry; `TOKEN_KEY` is where a version from before keys kept its token. */
export const KEY = tokenKeyOf(M);
export const UNPAIRED_NOTICE = unpairedNotice("mac");
/** The one Mac's pairing as this version saves it. */
export const PAIRING: Pairing = { id: M, relay: `wss://${RELAY}/`, channel: channelOf("mac"), hubKey: hubKeyOf("mac"), deviceName: "iPhone", macName: "mac" };

/** A paired phone's storage: the pairing in settings (with `extra`), its private key in the keychain. */
export async function savedMac(extra: object = {}): Promise<void> {
  await SecureStore.setItemAsync(KEY, TOKEN);
  await saveSettings({ pairings: [PAIRING], ...extra });
}

export function oneMacRig() {
  const sockets = new Sockets();
  const clock = new FakeClock();
  const store = createOctetStore();
  /** The private key, as hex, the next pairing makes. */
  const next = { key: TOKEN };
  const hub = new Fleet({
    factory: () => sockets.factory,
    newKey: () => newKeyPair(() => fromHex(next.key) ?? new Uint8Array(32)),
    store,
    platform: "ios",
    clientOptions: { now: clock.now, schedule: clock.schedule, random: () => 1 },
    newId: newM,
  });
  return { sockets, clock, store, hub, next };
}
export type OneMacRig = ReturnType<typeof oneMacRig>;

/** The Mac accepts the pairing the controller just sent: its code, `paired`, and the paired
 * connection closed. */
export function acceptOne(r: OneMacRig): void {
  const socket = r.sockets.last;
  socket.open();
  const [command] = socket.commandsOf("pair");
  socket.receive({ type: "pair_code", req: command?.req, code: "482913" });
  socket.receive({ type: "paired", req: command?.req, device: "iPhone", name: "mac" });
  socket.drop(1000);
}

/** Pairs, and walks the new connection to ready. */
export async function paired(r: OneMacRig): Promise<void> {
  await r.hub.init();
  const pending = r.hub.pair(LINK, "iPhone");
  acceptOne(r);
  expect(await pending).toEqual({ ok: true, macName: expect.any(String) });
  r.sockets.last.open();
  r.sockets.last.receive({ type: "welcome", device: "iPhone" });
}

export const registrations = (r: OneMacRig) => r.sockets.all.flatMap((s) => s.commandsOf("register_push"));
export const answer = (r: OneMacRig, message = "Notifications on") => {
  const last = r.sockets.last.commandsOf("register_push").at(-1);
  r.sockets.last.receive({ type: "ack", req: last?.req, message });
};

/** A paired app with notifications saved on, its connection ready. */
export async function readyWithPush(on = true): Promise<OneMacRig> {
  await savedMac({ notifications: on });
  const r = oneMacRig();
  r.hub.setForeground(true);
  await r.hub.init();
  r.sockets.last.open();
  r.sockets.last.receive({ type: "welcome", device: "iPhone" });
  await settle(30);
  return r;
}

// Several Macs.

/** Every Mac of these tests is reached through the one relay, as on the hosted relay: only its
 * channel id tells one from another. */
export const relayOf = (_host: string) => RELAY;
export const linkTo = (host: string) => pairLinkTo(host, SECRET, { relay: relayOf(host) });
/** The address of the phone sockets to the Mac on `host`. */
export const urlOf = (host: string) => phoneUrlOf(host, relayOf(host));

const madeKeys = new Map<string, ReturnType<typeof newKeyPair>>();
/** The key pair whose private half is `hex`, made once (a test may take the random source away). */
export function keyOfHex(hex: string) {
  let key = madeKeys.get(hex);
  if (!key) {
    key = newKeyPair(() => fromHex(hex) ?? new Uint8Array(32));
    madeKeys.set(hex, key);
  }
  return key;
}

/** Ids in order: m00000001, m00000002, ... */
export function ids() {
  let next = 0;
  return () => `m${(++next).toString(16).padStart(8, "0")}`;
}

/** A keychain in memory whose `failAt`th call (0-based, counting every call) throws once. */
export function stubKeychain() {
  const kept = new Map<string, string>();
  const calls: string[] = [];
  let failAt = -1;
  let count = 0;
  const step = (what: string) => {
    calls.push(what);
    if (count++ === failAt) throw new Error(`keychain: ${what}`);
  };
  const keychain: Keychain = {
    get: async (key) => {
      step(`get ${key}`);
      return kept.get(key) ?? null;
    },
    set: async (key, value) => {
      step(`set ${key}`);
      kept.set(key, value);
    },
    delete: async (key) => {
      step(`delete ${key}`);
      kept.delete(key);
    },
  };
  return {
    keychain,
    kept,
    calls,
    failOnce(at: number) {
      failAt = at;
      count = 0;
      calls.length = 0;
    },
    healthy() {
      failAt = -1;
      count = 0;
      calls.length = 0;
    },
  };
}

export function macsRig(keychain?: Keychain, newId: (() => string) | null = ids()) {
  const sockets = new Sockets();
  const clock = new FakeClock();
  // A Mac's toast and drafts go at its reset, as with the app's store (src/store/hooks.ts).
  const store = createOctetStore({
    onReset: (mac) => {
      hideToastOf(mac);
      forgetDraftsOf(mac);
    },
  });
  /** The private key, as hex, the next pairing makes; and the keys each link's sockets were made with. */
  const next = { key: TOKEN };
  const keys: { hubKey: Uint8Array; device: { publicKey: Uint8Array; privateKey: Uint8Array } }[] = [];
  const fleet = new Fleet({
    factory: (k) => {
      keys.push(k);
      return sockets.factory;
    },
    newKey: () => keyOfHex(next.key),
    store,
    platform: "ios",
    clientOptions: { now: clock.now, schedule: clock.schedule, random: () => 1 },
    ...(newId ? { newId } : {}),
    ...(keychain ? { keychain } : {}),
  });
  return { sockets, clock, store, fleet, next, keys };
}
export type MacsRig = ReturnType<typeof macsRig>;

/** The newest socket to `host`'s hub. */
export function socketOf(r: MacsRig, host: string): FakeSocket {
  const all = r.sockets.all.filter((s) => s.url === urlOf(host));
  const socket = all[all.length - 1];
  if (!socket) throw new Error(`no socket to ${host}`);
  return socket;
}

/** What the store holds of Mac `id`'s link: the one place its state is kept. */
export const linkOf = (r: Pick<MacsRig, "store">, id: string) => {
  const s = r.store.getState();
  return { state: s.hubs.get(id) ?? "offline", tried: s.tried.has(id) };
};

/** The Mac on `host` answers the pairing just sent: its code, then `paired` under its name. */
export function acceptFrom(r: MacsRig, host: string): void {
  const pairing = r.sockets.last;
  pairing.open();
  const [command] = pairing.commandsOf("pair");
  pairing.receive({ type: "pair_code", req: command?.req, code: "482913" });
  pairing.receive({ type: "paired", req: command?.req, device: "iPhone", name: host });
  pairing.drop(1000); // the hub closes the paired connection: the phone says hello on its own
}

/** Pairs with `host` (the phone making the key whose private half is `key`, as hex) and walks its
 * link to ready. */
export async function pairWith(r: MacsRig, host: string, key = TOKEN): Promise<FakeSocket> {
  r.next.key = key;
  const pending = r.fleet.pair(linkTo(host), "iPhone");
  // A Mac paired again first closes its own link; the pairing socket is dialled once that is over.
  await settle(30);
  acceptFrom(r, host);
  expect(await pending).toEqual({ ok: true, macName: expect.any(String) });
  r.fleet.finishOffer();
  const socket = socketOf(r, host);
  socket.open();
  socket.receive({ type: "welcome", device: "iPhone" });
  await settle(30);
  return socket;
}
