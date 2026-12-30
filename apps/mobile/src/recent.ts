// What the Recent and New screen derives: how long ago a session started, which workspaces and
// models can be offered, and the tmux name in the hub's start ack. Pure; the screen draws it.
import { ENGINES, member } from "./model/enums";
import { FIELD_CHARS, field } from "./model/text";
import type { Engine, ModelInfo, RecentFrame, RecentInfo, SessionInfo } from "./protocol";
import { folderName } from "./sessionWords";

const isItem = (r: unknown): r is RecentInfo =>
  typeof r === "object" &&
  r !== null &&
  member(ENGINES, (r as RecentInfo).engine) !== null &&
  typeof (r as RecentInfo).workspace === "string" &&
  typeof (r as RecentInfo).session === "string" &&
  typeof (r as RecentInfo).title === "string" &&
  typeof (r as RecentInfo).started === "number";

/** The items of a `recent` answer that have the shape of one, each the hub's and so unchecked
 * until here (the client has checked only that they are a list). The title and workspace are
 * cleaned and clipped like a listed session's; the session id is kept exactly, for the Mac to
 * resume by. */
export function recentItems(frame: RecentFrame): RecentInfo[] {
  return (frame.items as unknown[])
    .filter(isItem)
    .map((r) => ({ ...r, title: field(r.title, FIELD_CHARS), workspace: field(r.workspace, FIELD_CHARS) }));
}

const MINUTE = 60;
const HOUR = 3_600;
const DAY = 86_400;

/** "just now", "5 min ago", "3 h ago", "2 d ago", "2 w ago", "3 mo ago", "1 y ago". `started` is
 * Unix seconds and `nowMs` the clock in milliseconds. A start in the future (clock skew) is just
 * now; zero or not a number is not known, so nothing. */
export function startedAgo(started: number, nowMs: number): string {
  if (!Number.isFinite(started) || started <= 0) return "";
  const seconds = Math.max(0, Math.floor(nowMs / 1000 - started));
  if (seconds < MINUTE) return "just now";
  if (seconds < HOUR) return `${Math.floor(seconds / MINUTE)} min ago`;
  if (seconds < DAY) return `${Math.floor(seconds / HOUR)} h ago`;
  const days = Math.floor(seconds / DAY);
  if (days < 7) return `${days} d ago`;
  if (days < 30) return `${Math.floor(days / 7)} w ago`;
  if (days < 365) return `${Math.floor(days / 30)} mo ago`;
  return `${Math.floor(days / 365)} y ago`;
}

/** The workspaces a `recent` answer says a new session may start in (hub.json's and the recent
 * journals'), each the hub's and so unchecked until here: the strings that are whole paths, which
 * cleaning leaves as they are (a cleaned one would not be the folder the hub allows). An older hub
 * names none. */
export function recentWorkspaces(frame: RecentFrame): string[] {
  const listed: unknown = frame.workspaces;
  if (!Array.isArray(listed)) return [];
  return (listed as unknown[]).filter((w): w is string => typeof w === "string" && w !== "" && field(w, FIELD_CHARS) === w);
}

/** The workspaces a new session may start in: the live sessions', the recent items' and those the
 * hub names (`allowed`), each once, by folder name (the full path breaks a tie). The hub refuses
 * any other. */
export function workspaceChoices(
  sessions: readonly SessionInfo[],
  recent: readonly RecentInfo[],
  allowed: readonly string[] = [],
): string[] {
  const all = new Set<string>();
  for (const s of sessions) if (s.workspace !== "") all.add(s.workspace);
  for (const r of recent) if (r.workspace !== "") all.add(r.workspace);
  for (const w of allowed) all.add(w);
  return [...all].sort((a, b) => {
    const byFolder = folderName(a).localeCompare(folderName(b));
    return byFolder !== 0 ? byFolder : a < b ? -1 : a > b ? 1 : 0;
  });
}

/** A list of models: a session's catalog, or the Mac's of what a new session may use. */
interface Listing {
  models: readonly ModelInfo[];
}

/** The models of `engine` that any of `catalogs` (live sessions', or the Mac's own list) offers, in
 * their order, the first of a selection winning. */
export function modelsFor(catalogs: readonly Listing[], engine: Engine): ModelInfo[] {
  const seen = new Set<string>();
  const models: ModelInfo[] = [];
  for (const catalog of catalogs) {
    for (const m of catalog.models) {
      if (m.engine !== engine || seen.has(m.selection)) continue;
      seen.add(m.selection);
      models.push(m);
    }
  }
  return models;
}

const STARTING = /^Starting (octet-[\w-]+) in /;

/** The tmux session's name from a start ack ("Starting octet-a1b2c3 in /path"), else null. */
export function tmuxOfAck(ack: unknown): string | null {
  if (typeof ack !== "object" || ack === null) return null;
  const message = (ack as { message?: unknown }).message;
  if (typeof message !== "string") return null;
  return STARTING.exec(message)?.[1] ?? null;
}

/** A recent session as Recent lists it: the Mac it is on, and that Mac's name (only drawn with
 * several Macs). */
export type RecentItem = RecentInfo & { mac: string; macName: string };

/** A recent item's list key: its Mac, engine, workspace and id. */
export const recentKey = (r: RecentItem): string => `${r.mac}:${r.engine}:${r.workspace}:${r.session}`;

const byText = (a: string, b: string): number => (a < b ? -1 : a > b ? 1 : 0);

/** Every Mac's recent items as one list: newest start first, a tie by the Mac's name, then by
 * key. An item that `before` (the last list) holds unchanged is that same object, so its row does
 * not draw again. */
export function mergeRecent(
  lists: readonly { mac: string; macName: string; items: readonly RecentInfo[] }[],
  before: readonly RecentItem[] = [],
): RecentItem[] {
  const had = new Map(before.map((r) => [recentKey(r), r]));
  const all: RecentItem[] = [];
  for (const { mac, macName, items } of lists) {
    for (const r of items) {
      const next: RecentItem = { ...r, mac, macName };
      const old = had.get(recentKey(next));
      all.push(old && old.title === next.title && old.started === next.started && old.macName === macName ? old : next);
    }
  }
  return all.sort((a, b) => (b.started || 0) - (a.started || 0) || byText(a.macName, b.macName) || byText(recentKey(a), recentKey(b)));
}

/** Said when there is no model but the engine's own default to choose, and the Mac is connected:
 * it has no list of the engine's, or lists only the default, or its hub is an older one that sends
 * none. */
export const NO_MODELS = "The Mac has sent no other models for this engine: a new session uses its default.";
/** Said in its place while the phone is not connected to the Mac. */
export const NO_LINK_MODELS = "No models to choose from while the phone is not connected to the Mac.";

/** The models a new session of `engine` may be started with, after the engine's own default
 * (which is no model sent): `modelsFor`, less a model that is that default by name ("default"). */
export function startModels(catalogs: readonly Listing[], engine: Engine): ModelInfo[] {
  return modelsFor(catalogs, engine).filter((m) => m.selection !== "default");
}
