// The app's Fleet (`fleet`), the context that gives screens a Fleet (`FleetContext`), and the hooks
// that read it. The context's default is the app's Fleet, which the app never replaces: only tests
// provide another.
import { createContext, useCallback, useContext, useEffect, useMemo, useState, useSyncExternalStore } from "react";

import type { HubClient } from "../client/HubClient";
import { macLabels, type Links } from "../macs";
import { useReadyMacs } from "../store";
import { Fleet, type FleetSnapshot, type HubStatus, type PullKind } from "./fleet";
import type { MacInfo } from "./macLink";

/** On a live link the list is pushed as it changes: a pull only waits this long for a sessions frame. */
export const LIVE_PULL_MS = 1_000;
/** The pull-to-refresh spinner stops by itself if a Mac that was tried does not answer. */
export const REFRESH_MAX_MS = 8_000;

/** The app's Macs. */
export const fleet = new Fleet();

export const FleetContext = createContext<Fleet>(fleet);

export const useFleet = (): Fleet => useContext(FleetContext);

/** One part of the snapshot. `pick` must return a part as it is (each keeps its identity while
 * it is the same) or a primitive: the hook renders again only when that changes. */
function useFleetPart<T>(pick: (snapshot: FleetSnapshot) => T): T {
  const current = useFleet();
  const get = () => pick(current.snapshot());
  return useSyncExternalStore(current.subscribe, get, get);
}

export const useFleetStatus = (): HubStatus => useFleetPart((s) => s.status);
export const useOffer = (): boolean => useFleetPart((s) => s.offer);
/** The paired Macs; the same array until one of them changes. */
export const useMacs = (): MacInfo[] => useFleetPart((s) => s.macs);
export const useNotice = (): string | null => useFleetPart((s) => s.notice);
/** Each Mac's push notice; the same array until one changes. */
export const useNotices = (): string[] => useFleetPart((s) => s.notices);

/** One paired Mac; the same object until that Mac changes (another Mac's change does not render
 * it again). Null for a Mac not paired. */
export const useMac = (id: string): MacInfo | null => useFleetPart((s) => s.macs.find((m) => m.id === id) ?? null);

/** Whether Mac `mac` is paired (with a link or not); false for null. Renders again only when
 * that changes. */
export const useIsPaired = (mac: string | null): boolean => useFleetPart((s) => mac !== null && s.macs.some((m) => m.id === mac));

/** The paired Macs' names by id, in pairing order, as they are shown: each with its relay while
 * another paired Mac has the same name (`macLabel`). The same map until a Mac is paired, unpaired
 * or renamed (a link's state changing does not make a new one). */
export function useMacNames(): ReadonlyMap<string, string> {
  const key = useFleetPart((s) => s.macs.map((m) => `${m.id}\t${m.relay}\t${m.macName}`).join("\n"));
  return useMemo(() => {
    const macs = (key === "" ? [] : key.split("\n")).map((line) => {
      const [id = "", relay = "", ...name] = line.split("\t");
      return { id, relay, macName: name.join("\t") };
    });
    return macLabels(macs);
  }, [key]);
}

/** How Mac `id` is named where it is shown (`useMacNames`); null for a Mac not paired. */
export const useMacLabel = (id: string): string | null => useMacNames().get(id) ?? null;

/** The connection by Mac, for code that holds a session key: the Fleet's `links`, one object
 * that resolves each Mac at the call, so nothing that holds it renders again as Macs come or go. */
export const useLinks = (): Links => useFleet().links;

/** The connection to Mac `mac`; null for none, and for a Mac with no link. Renders again only when
 * that Mac's connection changes (it is paired again, or goes). */
export function useClient(mac: string | null): HubClient | null {
  const current = useFleet();
  const get = () => (mac === null ? null : current.links.client(mac));
  return useSyncExternalStore(current.subscribe, get, get);
}

const NO_PULL: ReadonlyMap<string, PullKind> = new Map();

/**
 * Pull to refresh, on every paired Mac at once (see `Fleet.pull`). On a live link the sessions are
 * pushed as they change, so a pull keeps the link (no offline flash) and `refreshing` only waits
 * for that Mac's next list, at most `LIVE_PULL_MS`. A Mac that can't be reached is tried now, and
 * waited for until its link is ready, at most `REFRESH_MAX_MS`; once it is, a later drop does not
 * bring the spinner back. A pull while one is out starts the wait again. `refresh` is the same
 * function while the Fleet is.
 */
export function useFleetRefresh(): { refreshing: boolean; refresh: () => void } {
  const current = useFleet();
  const ready = useReadyMacs();
  // The Macs a pull waits for, and what each was asked. Empty when no pull is out.
  const [pull, setPull] = useState(NO_PULL);
  // What the pull under way asked, as it began: a new map at each pull, so that a round's timers
  // and listeners are its own, and live until it is over or another begins (not with each Mac that
  // answers).
  const [round, setRound] = useState(NO_PULL);
  const refresh = useCallback(() => {
    const asked = current.pull();
    if (asked.size === 0) return;
    setPull(asked);
    setRound(asked);
  }, [current]);
  const pulling = pull.size > 0;
  useEffect(() => {
    if (!pulling) return;
    const settle = (keep: (id: string, kind: PullKind) => boolean) =>
      setPull((p) => {
        const next = new Map([...p].filter(([id, kind]) => keep(id, kind)));
        return next.size === p.size ? p : next.size === 0 ? NO_PULL : next;
      });
    const timers = [
      setTimeout(() => settle((_, kind) => kind !== "live"), LIVE_PULL_MS),
      setTimeout(() => settle((_, kind) => kind !== "connect"), REFRESH_MAX_MS),
    ];
    const offs = [...round].flatMap(([id, kind]) => (kind === "live" ? [current.onListed(id, () => settle((other) => other !== id))] : []));
    return () => {
      for (const timer of timers) clearTimeout(timer);
      for (const off of offs) off();
    };
  }, [round, pulling, current]);
  // A Mac that was tried answered: it is done, so a later drop does not bring the spinner back.
  if ([...pull].some(([id, kind]) => kind === "connect" && ready.has(id))) {
    setPull((p) => {
      const next = new Map([...p].filter(([id, kind]) => kind !== "connect" || !ready.has(id)));
      return next.size === 0 ? NO_PULL : next;
    });
  }
  return { refreshing: pulling, refresh };
}
