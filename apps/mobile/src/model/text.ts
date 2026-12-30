// Text from the hub is untrusted: it is cleaned of terminal escapes and control characters (the
// way the TUI's `clean` does, crates/octet-tui/src/text.rs) and clipped before it enters the
// store. Everything here is plain TypeScript, with exact UTF-8 byte counts.
import { utf8Length } from "../util/utf8";

/** Put in front of text whose start was dropped. */
export const EARLIER = "[earlier output is on the Mac]\n";
export const EARLIER_BYTES = utf8Length(EARLIER);

/** Where an escape string is, between calls: escapes can cross streaming records. */
export interface Esc {
  /** "cr": text, just after a carriage return (drawn as a newline), so a newline next is part of
   * it and dropped. */
  mode: "text" | "cr" | "escape" | "intermediate" | "csi" | "string" | "stringEscape";
  /** Characters of the string dropped so far. */
  len: number;
}
export const TEXT: Esc = { mode: "text", len: 0 };

/** The most of one escape string dropped before it is taken as unterminated. */
const STRING_LIMIT = 4096;

/** Only printable ASCII and newlines: nothing to clean. */
const PLAIN = /^[\x20-\x7e\n]*$/;

/** Overrides and isolates (U+202A–202E, U+2066–2069), and the marks LRM, RLM and ALM (U+200E,
 * U+200F, U+061C): the phone applies the bidi algorithm, so a mark alone reorders what it draws
 * ("1<RLM> 22" shows as "22 1"). */
const isBidi = (cp: number): boolean =>
  (cp >= 0x202a && cp <= 0x202e) || (cp >= 0x2066 && cp <= 0x2069) || cp === 0x200e || cp === 0x200f || cp === 0x061c;
/** Zero-width characters with no job in text (U+200B, U+2060, U+FEFF): invisible, so a line of
 * them looks empty and can pad what Allow runs out of sight. The joiners (ZWNJ, ZWJ) stay:
 * emoji sequences and scripts such as Persian need them; the command fold treats them as blank. */
const isInvisible = (cp: number): boolean => cp === 0x200b || cp === 0x2060 || cp === 0xfeff;
const isControl = (cp: number): boolean => cp < 0x20 || (cp >= 0x7f && cp <= 0x9f);
const isSurrogate = (cp: number): boolean => cp >= 0xd800 && cp <= 0xdfff;

/** How the hub marks a string it shortened (`clip`, crates/octet-tui/src/bridge.rs). */
export const isHubClipped = (text: string): boolean => text.endsWith("…");

/** The hub's last entry of a file list it cut: `+N more` (`gist`, crates/octet-hub/src/sessions.rs). */
export const isMoreFiles = (text: string): boolean => /^\+\d+ more$/.test(text);

/**
 * `text` without terminal escapes, control characters (but newlines), bidi controls and lone
 * surrogates, tabs as four spaces; and where the escape state ends. Lone surrogates cannot be
 * in a Rust string, and dropping them keeps byte counts exact. Every line break is a newline: a
 * line or paragraph separator (U+2028, U+2029), a lone carriage return, and CRLF as one, so
 * the command fold sees (and counts) each line the phone would draw.
 */
export function sanitize(text: string, from: Esc): { out: string; esc: Esc } {
  if (from.mode === "text" && PLAIN.test(text)) return { out: text, esc: from };
  let { mode, len } = from;
  let out = "";
  for (const c of text) {
    const cp = c.codePointAt(0) ?? 0;
    if (mode === "cr") {
      mode = "text";
      if (cp === 0x0a) continue; // CRLF: the carriage return was its newline
    }
    switch (mode) {
      case "text":
        if (cp === 0x1b) mode = "escape";
        else if (cp === 0x9b) mode = "csi";
        else if (cp === 0x90 || cp === 0x98 || cp === 0x9d || cp === 0x9e || cp === 0x9f) {
          mode = "string";
          len = 0;
        } else if (cp === 0x0a || cp === 0x2028 || cp === 0x2029) out += "\n";
        else if (cp === 0x0d) {
          out += "\n";
          mode = "cr";
        } else if (cp === 0x09) out += "    ";
        else if (!isControl(cp) && !isBidi(cp) && !isSurrogate(cp) && !isInvisible(cp)) out += c;
        break;
      case "escape":
        if (c === "[") mode = "csi";
        else if (c === "]" || c === "P" || c === "X" || c === "^" || c === "_") {
          mode = "string";
          len = 0;
        } else if (cp >= 0x20 && cp <= 0x2f) mode = "intermediate";
        else mode = "text";
        break;
      case "intermediate":
        if (!(cp >= 0x20 && cp <= 0x2f)) mode = "text";
        break;
      case "csi":
        if (cp >= 0x40 && cp <= 0x7e) mode = "text";
        break;
      case "string":
        if (cp === 0x07 || cp === 0x9c) mode = "text";
        else if (cp === 0x1b) mode = "stringEscape";
        else if (cp === 0x0a) {
          mode = "text"; // unterminated: the line it began on ends it
          out += c;
        } else if (len >= STRING_LIMIT) mode = "text";
        else len += 1;
        break;
      case "stringEscape":
        if (c === "\\" || cp === 0x07) mode = "text";
        else mode = "string";
        break;
    }
  }
  const esc = mode === "text" ? TEXT : { mode, len };
  return { out, esc };
}

/** Where the last `limit` bytes of `s` start, and how many bytes that is (s is well-formed). */
export function tailStart(s: string, limit: number): { start: number; bytes: number } {
  let bytes = 0;
  let i = s.length;
  while (i > 0) {
    const unit = s.charCodeAt(i - 1);
    let size: number;
    let width = 1;
    if (unit >= 0xdc00 && unit <= 0xdfff) {
      size = 4; // the low half of a pair: well-formed text has its high half before it
      width = 2;
    } else if (unit < 0x80) size = 1;
    else if (unit < 0x800) size = 2;
    else size = 3;
    if (bytes + size > limit) break;
    bytes += size;
    i -= width;
  }
  return { start: i, bytes };
}

/** A string with its UTF-8 size. */
export interface Clipped {
  text: string;
  bytes: number;
}

/** A well-formed start: a low surrogate at the front lost its high half to a slice. */
function wholeStart(s: string): string {
  const unit = s.charCodeAt(0);
  return unit >= 0xdc00 && unit <= 0xdfff ? s.slice(1) : s;
}

/**
 * `raw` cleaned and, past `limit` bytes, cut to its last `limit` bytes behind `EARLIER`. A record
 * of megabytes is cut before it is scanned, so its cost is bounded by `limit`. Anything that is
 * not a string is empty.
 */
export function clip(raw: unknown, limit: number): Clipped {
  const s = typeof raw === "string" ? raw : "";
  const keep = limit * 4; // a character is at most 3 bytes, so this holds the last `limit` bytes
  const cut = s.length > keep;
  const { out } = sanitize(cut ? wholeStart(s.slice(-keep)) : s, TEXT);
  const bytes = utf8Length(out);
  if (!cut && bytes <= limit) return { text: out, bytes };
  if (bytes <= limit) return { text: EARLIER + out, bytes: EARLIER_BYTES + bytes };
  const tail = tailStart(out, limit);
  return { text: EARLIER + out.slice(tail.start), bytes: EARLIER_BYTES + tail.bytes };
}

/** `clipped` cut, if need be, to at most `limit` bytes in all: its end behind `EARLIER`, or
 * nothing when `limit` leaves no room for any of it. */
export function fit(clipped: Clipped, limit: number): Clipped {
  if (clipped.bytes <= limit) return clipped;
  if (limit <= EARLIER_BYTES) return { text: "", bytes: 0 };
  const tail = tailStart(clipped.text, limit - EARLIER_BYTES);
  return { text: EARLIER + clipped.text.slice(tail.start), bytes: EARLIER_BYTES + tail.bytes };
}

/** The most characters kept of a short hub string: a name, a reason, a label. */
export const SHORT_CHARS = 512;
/** The most characters kept of a path or an id, and of a session's listed fields. */
export const FIELD_CHARS = 4_096;

/** A short field cleaned and clipped to `limit` characters, for strings that are not output. */
export function field(raw: unknown, limit: number): string {
  return fieldCut(raw, limit).text;
}

/** The invisible characters drawn as tokens, the list agreed with the desk so both draw the same:
 * the Default_Ignorable_Code_Point ranges (the soft hyphen, the combining grapheme joiner, the Arabic
 * letter mark, the Hangul fillers, the Khmer inherent vowels, the Mongolian selectors, the zero-width
 * characters and joiners, bidi marks, overrides and isolates, the word joiner and invisible
 * operators, the variation selectors, the byte order mark, the shorthand and musical format
 * controls, and the tag and supplementary variation characters), and the format characters that
 * are not default-ignorable, as some draw as nothing (the Arabic, Syriac and Kaithi number and
 * abbreviation marks, the interlinear annotation marks U+FFF9-FFFB, the Egyptian format controls).
 * Controls, the line and paragraph separators and lone surrogates are named in `isHidden`. */
const FORMAT: readonly (readonly [number, number])[] = [
  [0x00ad, 0x00ad],
  [0x034f, 0x034f],
  [0x0600, 0x0605],
  [0x061c, 0x061c],
  [0x06dd, 0x06dd],
  [0x070f, 0x070f],
  [0x0890, 0x0891],
  [0x08e2, 0x08e2],
  [0x115f, 0x1160],
  [0x17b4, 0x17b5],
  [0x180b, 0x180f],
  [0x200b, 0x200f],
  [0x202a, 0x202e],
  [0x2060, 0x206f],
  [0x3164, 0x3164],
  [0xfe00, 0xfe0f],
  [0xfeff, 0xfeff],
  [0xffa0, 0xffa0],
  [0xfff0, 0xfffb],
  [0x110bd, 0x110bd],
  [0x110cd, 0x110cd],
  [0x13430, 0x1343f],
  [0x1bca0, 0x1bca3],
  [0x1d173, 0x1d17a],
  [0xe0000, 0xe0fff],
];
const isFormat = (cp: number): boolean => FORMAT.some(([from, to]) => cp >= from && cp <= to);

/** Whether `cp` is drawn as a token in text a person consents to: every control character (but a
 * newline where `lines` keeps it), every invisible formatting character, the line and paragraph
 * separators, and a lone surrogate (which no Rust string holds, so only a hostile hub sends). */
const isHidden = (cp: number, lines: boolean): boolean =>
  cp === 0x0a ? !lines : isControl(cp) || isFormat(cp) || cp === 0x2028 || cp === 0x2029 || isSurrogate(cp);

/** The token drawn for code point `cp`: `\u{9d}`, lower-case hex with no padding, as the desk draws it. */
export const hiddenToken = (cp: number): string => `\\u{${cp.toString(16)}}`;

/** A token `consentCut` drew: text that holds one held a character it would not draw as it is
 * (or the six characters of a token, typed: that too is reviewed first). */
const TOKEN = /\\u\{[0-9a-f]{1,6}\}/;

/** Only printable ASCII, and newlines where they are kept: nothing to draw as a token. */
const PLAIN_LINE = /^[\x20-\x7e]*$/;

/**
 * Text a person consents to (what an approval asks: its action, command, files, folder and full
 * request), drawn whole: no character is ever dropped. Each character `isHidden` names is drawn as
 * its token (`\u{1b}`); a newline stays a line break where `lines` says (a command, the full
 * request), and is a token elsewhere. At most `limit` characters, cut before a token rather than
 * through it; `cut` says the end was dropped. Its cost is bounded by `limit`, however long `raw`
 * is. Anything that is not a string is empty.
 */
export function consentCut(raw: unknown, limit: number, lines: boolean): { text: string; cut: boolean } {
  const s = typeof raw === "string" ? raw : "";
  const head = s.length > limit ? s.slice(0, limit) : s;
  if ((lines ? PLAIN : PLAIN_LINE).test(head)) return { text: head, cut: head.length < s.length };
  let text = "";
  for (const c of s) {
    const cp = c.codePointAt(0) ?? 0;
    const piece = isHidden(cp, lines) ? hiddenToken(cp) : c;
    if (text.length + piece.length > limit) return { text, cut: true };
    text += piece;
  }
  return { text, cut: false };
}

/** `consentCut`'s text alone. */
export const consent = (raw: unknown, limit: number, lines: boolean): string => consentCut(raw, limit, lines).text;

/** Whether `text` holds a token `consentCut` draws. */
export const hasHidden = (text: string): boolean => TOKEN.test(text);

/** Whether an approval's summary, as cleaned, holds a character that is drawn as a token: such a
 * request is altered, and takes a shortened request's path (reviewed before it can be allowed). */
export function isAltered(summary: { action: string; command?: string | null; files: readonly string[]; cwd?: string | null; scope: string }): boolean {
  return (
    hasHidden(summary.action) ||
    hasHidden(summary.command ?? "") ||
    summary.files.some(hasHidden) ||
    hasHidden(summary.cwd ?? "") ||
    hasHidden(summary.scope)
  );
}

/** `field`, and whether its end was dropped to fit `limit`. */
export function fieldCut(raw: unknown, limit: number): { text: string; cut: boolean } {
  const s = typeof raw === "string" ? raw : "";
  const long = s.length > limit * 2;
  const { out } = sanitize(long ? wholeStart(s.slice(0, limit * 2)) : s, TEXT);
  if (out.length <= limit) return { text: out, cut: long };
  const end = out.charCodeAt(limit - 1);
  return { text: out.slice(0, end >= 0xd800 && end <= 0xdbff ? limit - 1 : limit), cut: true };
}
