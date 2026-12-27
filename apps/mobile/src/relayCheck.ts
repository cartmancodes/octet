// What the Pair screen says of the relay a pairing link names, before the tap that pairs. A link
// from anywhere (a web page, a message, another app's QR code) can name any relay and carry any
// hub's key, and that hub then answers its own code check: the phone cannot tell a stranger's Mac
// from the owner's. So the confirmation names the relay, and flags one no paired Mac uses, an IP
// address, and a private or local name. Pure.

/** The relay Octet's hub dials unless its `hub.json` names another (`DEFAULT_RELAY`,
 * crates/octet-hub/src/store.rs): what a first pairing's relay is compared with. */
export const DEFAULT_RELAY_HOST = "relay.octet.invalid";

/** The host of an authority (`host` or `host:port`, as a pairing link gives it). */
export const hostOf = (authority: string): string => authority.split(":")[0] ?? authority;

/** A label a URL parser reads as a number: decimal, or `0x` hex (octal is decimal digits). */
const NUMBER = /^(?:0x[0-9a-f]*|[0-9]+)$/i;

/** Whether `host` is an IP address as a URL parser reads it: its last label is a number, so
 * `10.0.0.7`, `127.1`, `0x7f.1` and `2130706433` all are (a link's address holds no IPv6). */
export const isIpHost = (host: string): boolean => NUMBER.test(host.split(".").at(-1) ?? "");

/** The endings of names that only a local network, the phone itself or a private DNS answers, and
 * the reserved test names (RFC 2606) no public relay has. Not `.invalid`: the placeholder default
 * relay (`DEFAULT_RELAY_HOST`) ends in it today. */
const LOCAL = ["localhost", "local", "localdomain", "lan", "home", "home.arpa", "internal", "intranet", "corp", "private", "test", "example"];

/** Whether `host` is a private or local name: one label alone, or one of `LOCAL`'s endings. */
export function isLocalHost(host: string): boolean {
  const name = host.toLowerCase();
  return !name.includes(".") || LOCAL.some((end) => name === end || name.endsWith(`.${end}`));
}

/**
 * What the confirmation flags of `relay` (a link's `host` or `host:port`), each in words, in order:
 * no paired Mac uses it (`known`: the paired Macs' relays, in the same form), or, with none paired,
 * it is not Octet's default relay; it is an IP address; it is a private or local name. Empty for
 * none.
 */
export function relayWarnings(relay: string, known: readonly string[]): string[] {
  const out: string[] = [];
  const host = hostOf(relay);
  if (known.length > 0 ? !known.includes(relay) : relay !== DEFAULT_RELAY_HOST) {
    out.push(known.length > 0 ? `${relay} is not a relay your paired Macs use.` : `${relay} is not Octet's default relay.`);
  }
  if (isIpHost(host)) out.push(`${host} is an IP address, not a relay's name.`);
  else if (isLocalHost(host)) out.push(`${host} is a private or local name.`);
  return out;
}
