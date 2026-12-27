// The Macs this phone is paired with, as the rest of the app names them. Every session is keyed
// `"<mac>/<session>"`: `<mac>` is the phone's own id for the pairing (never holding a `/`), and
// `<session>` the hub's raw id, which appears only on the wire. Pure: no React, no storage.
import type { HubClient, HubState } from "./client/HubClient";
import { isHex32 } from "./client/link";
import { field } from "./model/text";

/** Pairings kept, at most: one link each, all open in the foreground. */
export const MAX_MACS = 4;
/** Why a 5th pairing is refused, before any network call. */
export const TOO_MANY_MACS = "Unpair a Mac first (4 at most)";
/** A Mac's id: `m` and 8 lowercase hex characters, made by the phone. */
export const MAC_ID = /^m[0-9a-f]{8}$/;

/** Ids made by the last resort, so that two in the same millisecond still differ. */
let made = 0;

/** A new Mac id. From a CSPRNG where there is one: `crypto.getRandomValues` (Hermes, the test
 * runtime), else the native UUID v4 that expo-modules-core installs (whose first 8 hex digits are
 * all random). Failing both, from the time, a counter and `Math.random`: a pairing id is the
 * phone's own name for a Mac, not a secret, and it only has to differ from the other three. Never
 * throws: an id is made before the Mac spends its pairing code, and at the move of an older
 * version's pairing. */
export function newMacId(): string {
  const g = globalThis as { crypto?: { getRandomValues?: (a: Uint8Array) => Uint8Array }; expo?: { uuidv4?: () => string } };
  try {
    if (typeof g.crypto?.getRandomValues === "function") {
      const bytes = g.crypto.getRandomValues(new Uint8Array(4));
      return `m${Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("")}`;
    }
    const uuid = typeof g.expo?.uuidv4 === "function" ? `m${g.expo.uuidv4().toLowerCase().slice(0, 8)}` : "";
    if (MAC_ID.test(uuid)) return uuid;
  } catch {
    // A source that is there but fails is no source: the last resort below.
  }
  made = (made + 1) >>> 0;
  // The low bits of the time, the counter spread over every bit (Knuth's multiplicative hash) and
  // 32 bits of Math.random, mixed: never the same id twice in a row.
  const mixed = (Date.now() ^ Math.imul(made, 0x9e3779b1) ^ Math.floor(Math.random() * 0x1_0000_0000)) >>> 0;
  return `m${mixed.toString(16).padStart(8, "0")}`;
}

/** The store's key of `raw` on Mac `mac`. */
export const keyOf = (mac: string, raw: string): string => `${mac}/${raw}`;

/** The Mac and raw id of a key, split on its first `/` (a Mac id never holds one; a raw id may);
 * null for a string with no Mac or no raw id. */
export function splitKey(key: string): { mac: string; raw: string } | null {
  const at = key.indexOf("/");
  if (at <= 0 || at === key.length - 1) return null;
  return { mac: key.slice(0, at), raw: key.slice(at + 1) };
}

/** The hub's own id of a key; null for a string that is not one. */
export const rawOf = (key: string): string | null => splitKey(key)?.raw ?? null;

/** The Mac of a key; null for a string that is not one. */
export const macOfKey = (key: string): string | null => splitKey(key)?.mac ?? null;

/** One pairing, as the phone keeps it: the phone's own id for it, and, from the pairing link, the
 * relay it reaches the Mac through (`wss://<authority>/`), the hub's channel id there and the
 * hub's static public key (each 64 lowercase hex digits). The private key it pairs with is in the
 * keychain, under the id. */
export interface Pairing {
  id: string;
  relay: string;
  channel: string;
  hubKey: string;
  deviceName: string;
  macName: string;
}

/** Whether `text` is a channel id, as a hub names its Mac outside its link (a push's `mac`, the
 * Island's, an approve link's): 64 lowercase hex digits, the SHA-256 of the hub's identity key. */
export const isChannelId = (text: string): boolean => isHex32(text);

/** The pairing whose channel id is `channel`; null when none is, and for anything that is not a
 * channel id. A Mac is found from outside the app by its channel alone: every Mac on a relay
 * shares the relay's host. */
export function macOfChannel(pairings: readonly Pick<Pairing, "id" | "channel">[], channel: string): string | null {
  if (!isChannelId(channel)) return null;
  return pairings.find((p) => p.channel === channel)?.id ?? null;
}

/** The hub's session ids are `{pid}-{started}`, both numbers. */
const SESSION_ID = /^[0-9]+-[0-9]+$/;
/** No id the hub makes is longer; what names one from outside the app (a push's data) may be. */
const SESSION_ID_CHARS = 128;

/** Whether `raw` is a session id of the hub's shape. */
export const isSessionId = (raw: string): boolean => raw.length <= SESSION_ID_CHARS && SESSION_ID.test(raw);

/**
 * The phone's key of session `raw` on the Mac whose channel id is `channel`: the one way from what
 * a hub sends outside its link (a push's `mac` and `session`, the Island's, an approve link's) to
 * a key, so that nothing splits a key that came from outside. Null for no channel (even with one
 * pairing: what names no Mac, such as a push or an activity from before the relay, opens nothing),
 * a channel no pairing has, and a raw id that is not one.
 */
export function keyFor(pairings: readonly Pick<Pairing, "id" | "channel">[], channel: string | null, raw: string): string | null {
  if (!isSessionId(raw) || channel === null) return null;
  const mac = macOfChannel(pairings, channel);
  return mac === null ? null : keyOf(mac, raw);
}

/** What a push tap names: the channel id of the Mac that sent it (its `mac`; null when it named
 * none that is a channel id) and the hub's raw session id (null when it named none that is valid). */
export interface Tap {
  channel: string | null;
  session: string | null;
}

/**
 * The key a push tap opens, or null for the Inbox: the tap's session on its Mac, by `keyFor`. No
 * session, any tap `keyFor` finds no key for, or a session `ended` says is over: the Inbox.
 */
export function tapKey(tap: Tap, pairings: readonly Pick<Pairing, "id" | "channel">[], ended: (key: string) => boolean): string | null {
  const key = tap.session === null ? null : keyFor(pairings, tap.channel, tap.session);
  return key === null || ended(key) ? null : key;
}

/** A Mac's name when its hub gave none that is left once cleaned (`cleanMacName`). */
export const UNNAMED_MAC = "Mac";

/** Where the connection to each Mac is: what code that holds a key asks for its Mac's client. */
export interface Links {
  /** The connection to `mac`; null for a Mac not paired, or not connected yet. */
  client(mac: string): HubClient | null;
  /** The Macs there are connections to. */
  macs(): string[];
}

/** The longest name a Mac is given. */
export const MAC_NAME_CHARS = 40;

/** A Mac's name as the user gave it, cleaned: control and bidi characters dropped, each run of
 * spaces one space, at most `MAC_NAME_CHARS`; null when nothing is left. */
export function cleanMacName(raw: unknown): string | null {
  const name = field(field(raw, MAC_NAME_CHARS * 4).replace(/\s+/g, " ").trim(), MAC_NAME_CHARS).trim();
  return name === "" ? null : name;
}

/** What `macLabel` reads of a Mac: its id, its name and its relay (`host` or `host:port`). */
export interface Named {
  id: string;
  macName: string;
  relay: string;
}

/** Whether two Macs' names are the same to a person: case aside. */
export const sameName = (a: string, b: string): boolean => a.toLowerCase() === b.toLowerCase();

/** How `mac` is named wherever its name is shown: its name, and, while another of `macs` has the
 * same name (a different Mac, perhaps a stranger's that copied it), its relay with it. */
export function macLabel(mac: Named, macs: readonly Named[]): string {
  return macs.some((m) => m.id !== mac.id && sameName(m.macName, mac.macName)) ? `${mac.macName} (${mac.relay})` : mac.macName;
}

/** `macLabel` of each of `macs`, by id, in their order. */
export function macLabels(macs: readonly Named[]): Map<string, string> {
  return new Map(macs.map((m) => [m.id, macLabel(m, macs)]));
}

/** What a Mac's group header says after its name: nothing when ready; "asleep" once its first
 * attempt is over and it is not ready (a dropped link, a Mac asleep or away); "connecting…"
 * before that. */
export function macStatus(state: HubState, tried: boolean): "asleep" | "connecting…" | null {
  if (state === "ready") return null;
  return tried ? "asleep" : "connecting…";
}

/** What Settings › Machines says of a Mac: "online" when ready; "offline" for a pairing with no
 * link (never tried, and not trying: its key could not be read); else its
 * `macStatus`, "asleep" or "connecting…". */
export function machineWords(state: HubState, tried: boolean): "online" | "offline" | "asleep" | "connecting…" {
  if (state === "ready") return "online";
  if (state === "offline" && !tried) return "offline";
  return macStatus(state, tried) ?? "online";
}

/** A letter of a right-to-left script: Hebrew, Arabic, Syriac, Thaana, N'Ko and the rest up to
 * U+08FF, their presentation forms, and those past the first plane. */
const RTL_LETTER = /[\u0590-\u08FF\uFB1D-\uFDFF\uFE70-\uFEFF]|[\u{10800}-\u{10FFF}\u{1E800}-\u{1EFFF}]/u;

/** A Mac's name for a line that starts with its ● or ○: a name in a right-to-left script is set
 * apart (Unicode's first-strong isolate), so the line's direction is not taken from it and the dot
 * stays before the name. Any other name is left as it is. */
export const isolateName = (name: string): string => (RTL_LETTER.test(name) ? `\u2068${name}\u2069` : name);

/** The Inbox's header line with several Macs: "2 Macs · 1 online". */
export const fleetLine = (paired: number, online: number): string => `${paired} Macs · ${online} online`;
