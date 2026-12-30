import { PROTOCOL_VERSION, type ToPhone } from "../protocol";
import { isObj } from "../util/guards";
import { utf8Length } from "../util/utf8";

/** The largest frame taken, in bytes of UTF-8; a larger one parses to null. The hub keeps its
 * `sessions`, `changes` and `diff` frames within `MAX_MESSAGE` (96 KiB, protocol.ts), well under
 * this. */
export const MAX_FRAME_BYTES = 256 * 1024;

const isStr = (x: unknown): x is string => typeof x === "string";
const isUint = (x: unknown): x is number => typeof x === "number" && Number.isSafeInteger(x) && x >= 0;

type Obj = Record<string, unknown>;

/** What each frame the hub sends must hold for the client to read it. One for every type of
 * `ToPhone`: a type added to the protocol does not compile until it has its shape here. */
const SHAPES: { readonly [T in ToPhone["type"]]: (v: Obj) => boolean } = {
  welcome: (v) => isStr(v.device),
  paired: (v) => isStr(v.device),
  pair_code: (v) => isUint(v.req) && isStr(v.code) && /^[0-9]{6}$/.test(v.code),
  sessions: (v) => Array.isArray(v.sessions),
  subscribed: (v) =>
    isStr(v.session) && (v.from === "cursor" || v.from === "start") && Array.isArray(v.journals) && v.journals.every(isStr),
  event: (v) => isStr(v.session) && isStr(v.journal) && isUint(v.seq) && isObj(v.event) && isStr(v.event.type),
  state: (v) => isStr(v.session) && isObj(v.state),
  catalog: (v) => isStr(v.session) && isObj(v.catalog),
  models: (v) => Array.isArray(v.models),
  recent: (v) => isUint(v.req) && Array.isArray(v.items),
  // Their strings and numbers are cleaned before the request resolves (answers.ts).
  changes: (v) => isUint(v.req) && Array.isArray(v.files),
  diff: (v) => isUint(v.req) && isStr(v.path) && isStr(v.text),
  ack: (v) => isUint(v.req) && isStr(v.message),
  refused: (v) => isUint(v.req) && isStr(v.reason),
};

/** A type the phone has a shape for: SHAPES' own keys, never what an object inherits
 * (`toString`, `__proto__`). */
const isKnown = (type: string): type is ToPhone["type"] => Object.prototype.hasOwnProperty.call(SHAPES, type);

/**
 * Parses one text frame from the hub, or returns null for anything not worth acting on: too
 * large, not JSON, a wrong or missing `v`, an unknown `type`, or fields of the wrong shape.
 * Only the fields the client reads are checked; the payloads inside `sessions`, `state`,
 * `catalog` and `models` are the hub's, and a consumer reads them as untrusted.
 */
export function parseFrame(text: string): ToPhone | null {
  // A UTF-8 byte is at most three UTF-16 units, so short texts need no count.
  if (text.length > MAX_FRAME_BYTES) return null;
  if (text.length * 3 > MAX_FRAME_BYTES && utf8Length(text) > MAX_FRAME_BYTES) return null;

  let value: unknown;
  try {
    value = JSON.parse(text);
  } catch {
    return null;
  }
  if (!isObj(value) || value.v !== PROTOCOL_VERSION || !isStr(value.type)) return null;

  if (!isKnown(value.type) || !SHAPES[value.type](value)) return null;
  // The shape was checked field by field (SHAPES).
  return value as unknown as ToPhone;
}
