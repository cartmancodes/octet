// The drawer's rows: a session, a session under its Mac's header, and that header. Each reads only
// what it draws, so a change to one session or one Mac draws only its own rows again.
import { memo, useCallback } from "react";
import { Pressable, StyleSheet, Text } from "react-native";

import { useMac, useMacLabel } from "../fleet";
import { drawerRowLabel, type DrawerRow } from "../inbox";
import { isolateName, macStatus } from "../macs";
import { useLinkState, useTried } from "../store";
import { radius, spacing, themed, type, type Theme } from "../theme";

function makeSheet(theme: Theme) {
  return StyleSheet.create({
    row: { minHeight: 44, flexDirection: "row", alignItems: "center", gap: 10, marginHorizontal: spacing.sm, paddingHorizontal: spacing.md, borderRadius: radius.md },
    on: { backgroundColor: theme.selected },
    name: { ...type.body, flex: 1 },
    macHead: { ...type.label, color: theme.muted, paddingHorizontal: 20, paddingTop: spacing.md, paddingBottom: 4 },
    grey: { opacity: 0.5 },
    fg: { color: theme.fg },
    muted: { color: theme.muted },
    accent: { color: theme.accent },
    amber: { color: theme.amber },
  });
}
/** The rows' styles, which the drawer's own Inbox and Settings rows share. */
export const useRowStyles = themed((theme) => {
  const s = makeSheet(theme);
  return { ...s, rows: { on: [s.row, s.on], off: [s.row] } };
});

/** A row's style, selected or not: the same array each time. */
export const rowStyle = (s: ReturnType<typeof useRowStyles>, selected: boolean) => s.rows[selected ? "on" : "off"];

export const SELECTED = { selected: true } as const;
export const NOT_SELECTED = { selected: false } as const;
const SELECTED_OFF = { selected: true, disabled: true } as const;
const OFF = { selected: false, disabled: true } as const;

interface RowProps {
  row: DrawerRow;
  /** The screen showing is this session's. */
  selected: boolean;
  /** The Mac can be reached: its sessions are in the foreground colour. */
  online: boolean;
  /** With several Macs: a row of a Mac that can't be reached is greyed, and opens nothing. */
  grouped?: boolean;
  /** Must be stable. */
  onOpen: (id: string) => void;
}

/** One session in the drawer: its name, and a word for where it stands. Both are the Mac's and
 * drawn as text. */
export const SessionRow = memo(function SessionRow({ row, selected, online, grouped = false, onOpen }: RowProps) {
  const s = useRowStyles();
  const open = useCallback(() => onOpen(row.id), [onOpen, row.id]);
  const nameColor = selected ? s.accent : online ? s.fg : s.muted;
  const off = grouped && !online;
  return (
    <Pressable
      testID={`drawer-row-${row.id}`}
      accessibilityRole="button"
      accessibilityLabel={drawerRowLabel(row)}
      accessibilityState={off ? (selected ? SELECTED_OFF : OFF) : selected ? SELECTED : NOT_SELECTED}
      disabled={off}
      onPress={open}
      style={off ? [rowStyle(s, selected), s.grey] : rowStyle(s, selected)}
    >
      <Text numberOfLines={1} style={[s.name, nameColor]}>
        {row.name}
      </Text>
      {row.status !== "" ? <Text style={[type.label, s[row.tone]]}>{row.status}</Text> : null}
    </Pressable>
  );
}, sameRow);

/** Two rows that draw the same: the list hands each a fresh row object. */
const sameData = (a: DrawerRow, b: DrawerRow): boolean =>
  a.id === b.id && a.name === b.name && a.status === b.status && a.tone === b.tone && a.mac === b.mac;

function sameRow(a: RowProps, b: RowProps): boolean {
  return (
    sameData(a.row, b.row) &&
    a.selected === b.selected &&
    a.online === b.online &&
    a.grouped === b.grouped &&
    a.onOpen === b.onOpen
  );
}

type MacRowProps = Omit<RowProps, "online" | "grouped">;

/** A row under its Mac's header: it reads its own Mac's link, so that one Mac's link changing
 * draws only that Mac's rows again. */
export const MacRow = memo(
  function MacRow({ row, selected, onOpen }: MacRowProps) {
    const online = useLinkState(row.mac ?? "") === "ready";
    return <SessionRow row={row} selected={selected} online={online} grouped onOpen={onOpen} />;
  },
  (a: MacRowProps, b: MacRowProps) => sameData(a.row, b.row) && a.selected === b.selected && a.onOpen === b.onOpen,
);

/** A Mac's header over its sessions: its name, and "asleep" or "connecting…" while it is not
 * ready. It reads only its own Mac. */
export const MacHeader = memo(function MacHeader({ mac }: { mac: string }) {
  const s = useRowStyles();
  const info = useMac(mac);
  const label = useMacLabel(mac) ?? info?.macName ?? "";
  const hub = useLinkState(mac);
  const tried = useTried(mac);
  if (!info) return null;
  const word = macStatus(hub, tried);
  const online = word === null;
  return (
    <Text testID={`drawer-mac-${mac}`} accessibilityRole="header" style={s.macHead}>
      <Text style={online ? s.accent : s.muted}>{online ? "●" : "○"}</Text>
      {word === null ? ` ${isolateName(label)}` : ` ${isolateName(label)} · ${word}`}
    </Text>
  );
});
