// The pairing flow of the Pair screen, which only draws it: the link (typed, pasted, scanned or
// opened by the system) and the device name, what is wrong with the link, the pairing in flight
// and the code the hub sent for it, and how a pairing ends: paired, refused, cancelled, or left.
import { useRouter } from "expo-router";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Alert } from "react-native";

import { isDevBuild } from "./build";
import { NOT_A_LINK, pairLinkProblem, parsePairLink, type PairLink } from "./client/link";
import type { Fleet } from "./fleet/fleet";
import { useAlive } from "./hooks/useAlive";
import { macLabel } from "./macs";
import { showToast } from "./toast";

export interface Pairing {
  /** The link in the field. */
  link: string;
  /** The device name in its field (a Mac paired already is sent the name it knows instead). */
  name: string;
  /** The link's parts; null while it is not a pairing link. */
  parsed: PairLink | null;
  /** What is wrong with a link in the field that is not a pairing link; null for none, or no link. */
  problem: string | null;
  /** What the last scan or pairing came to, when that was not a pairing: the words to show. */
  error: string | null;
  /** A pairing is out. */
  busy: boolean;
  /** The six digits the hub sent while the Mac asks its owner; null until it sends them. */
  code: string | null;
  /** The paste and name fields show: asked for, or a scan, a paste or an opened link filled the link. */
  entering: boolean;
  /** A link typed or pasted: it takes the place of what was there. */
  setLink(text: string): void;
  setName(text: string): void;
  /** What the camera read. */
  onScan(data: string): void;
  /** "Enter code instead". */
  enter(): void;
  /** Pairs with the Mac the link names; nothing while a pairing is out or with no pairing link. */
  pair(): void;
  /** A pairing in flight stops: its answer then shows and saves nothing. With none, the link and
   * its error go; the scan stays remembered, as the camera still sees the code just cancelled. */
  cancel(): void;
}

/**
 * After a pairing: when another paired Mac has the new Mac's name, says in plain words that it is a
 * different Mac, names both by their relay, and offers to remove the new one (only that one). A
 * hostile pairing link can carry any name, the owner's real Mac's included.
 */
function warnSameName(fleet: Fleet, id: string): void {
  const macs = fleet.snapshot().macs;
  const added = macs.find((m) => m.id === id);
  const other = added && macs.find((m) => m.id !== id && m.macName.toLowerCase() === added.macName.toLowerCase());
  if (!added || !other) return;
  Alert.alert(
    `Two Macs are named ${added.macName}`,
    `The Mac you just paired is a different Mac from the ${other.macName} already on this phone. The new one is reached through ${added.relay}, the other through ${other.relay}. If you did not mean to add a second Mac, remove the new one.`,
    [
      { text: "Keep both", style: "cancel" },
      { text: "Remove the new Mac", style: "destructive", onPress: () => void fleet.unpair(id) },
    ],
  );
}

/** Pairing with `fleet`, from `opened` (a link the system opened, filled in) or from nothing. On a
 * pairing, a toast says so, and the app goes on to the Inbox unless the notifications step is to
 * show. Leaving the screen stops a pairing in flight, as `cancel` does. Another link the system
 * opens while the screen is up takes the place of what was there, unless a pairing is out. */
export function usePairing(fleet: Fleet, opened?: string): Pairing {
  const router = useRouter();
  const alive = useAlive();
  const [link, setLinkText] = useState(() => opened ?? "");
  const [name, setName] = useState(() => fleet.initialName());
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [entering, setEntering] = useState(() => opened !== undefined && opened !== "");
  const [code, setCode] = useState<string | null>(null);
  const attempting = useRef(false);
  // The pairing in flight was stopped by Cancel or by leaving: its answer shows nothing.
  const cancelled = useRef(false);
  const lastScan = useRef<string | null>(null);

  // Another link the system opens while Pair is up takes the place of what was there.
  useEffect(() => {
    if (opened === undefined || opened === "" || attempting.current) return;
    lastScan.current = null;
    setError(null);
    setEntering(true);
    setLinkText(opened);
  }, [opened]);

  const parsed = useMemo(() => parsePairLink(link, isDevBuild()), [link]);
  const problem = link.trim() !== "" && parsed === null ? (pairLinkProblem(link, isDevBuild()) ?? NOT_A_LINK) : null;

  const run = useCallback(async () => {
    if (attempting.current || parsed === null) return;
    attempting.current = true;
    cancelled.current = false;
    setBusy(true);
    setError(null);
    // Still on screen, and not cancelled.
    const here = () => alive() && !cancelled.current;
    try {
      const result = await fleet.pair(link, name, (sent) => {
        if (here()) setCode(sent);
      });
      if (!here()) return;
      if (result.ok) {
        // The name the pairing has (a Mac paired again keeps the one it was given), with its relay
        // while another paired Mac has the same name.
        const macs = fleet.snapshot().macs;
        const added = macs.find((m) => m.channel === parsed.channel);
        showToast(`Paired with ${added ? macLabel(added, macs) : result.macName}`);
        if (added) warnSameName(fleet, added.id);
        // With a notifications step to show, Pair stays up until the user answers it.
        if (!fleet.snapshot().offer) router.replace("/");
        return;
      }
      setError(result.message);
      if (result.clear) {
        // The secret is spent or refused: forget it, so that the camera can offer the next code.
        setLinkText("");
        lastScan.current = null;
      }
    } finally {
      attempting.current = false;
      if (here()) {
        setBusy(false);
        setCode(null);
      }
    }
  }, [alive, fleet, link, name, parsed, router]);
  // Not the promise itself: a press handler's returned promise would be awaited by the caller.
  const pair = useCallback(() => void run(), [run]);

  // Leaving the screen, or Cancel, stops a pairing in flight: the Mac's answer then keeps nothing.
  const stopPairing = useCallback(() => {
    if (!attempting.current) return false;
    cancelled.current = true;
    fleet.cancelPair();
    return true;
  }, [fleet]);
  useEffect(
    () => () => {
      stopPairing();
    },
    [stopPairing],
  );

  const cancel = useCallback(() => {
    if (stopPairing()) return;
    setError(null);
    setLinkText("");
  }, [stopPairing]);

  const onScan = useCallback((data: string) => {
    // The camera reports the same code many times a second: one look at each. A code only
    // fills the field; the user confirms the Mac it names, and pairing waits for the tap.
    if (attempting.current || data === lastScan.current) return;
    lastScan.current = data;
    const scanned = pairLinkProblem(data, isDevBuild());
    if (scanned !== null) {
      setError(scanned);
      return;
    }
    setError(null);
    setEntering(true);
    setLinkText(data);
  }, []);

  const setLink = useCallback((text: string) => {
    lastScan.current = null;
    setError(null);
    setEntering(true);
    setLinkText(text);
  }, []);

  const enter = useCallback(() => setEntering(true), []);

  return { link, name, parsed, problem, error, busy, code, entering, setLink, setName, onScan, enter, pair, cancel };
}
