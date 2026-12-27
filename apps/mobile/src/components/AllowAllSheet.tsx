// What Allow all will allow, asked before anything is sent: every request in the batch, its session
// and its command's first line (drawn whole, as the card draws it), in a sheet that scrolls, with the
// count in its button. Shortened and altered requests are not in it: they wait to be reviewed. It keeps
// the list it opened with: what arrives or changes meanwhile is only counted, and never sent by it.
import { memo } from "react";
import { StyleSheet, Text, View } from "react-native";

import type { AllowAllItem } from "../approvals";
import { radius, spacing, themed, type, useLargeText, type Theme } from "../theme";
import { Button, Sheet } from "../ui";

function makeStyles(theme: Theme) {
  return StyleSheet.create({
    heading: { ...type.body, fontWeight: "700", color: theme.fg },
    muted: { ...type.body, color: theme.muted },
    list: { gap: spacing.sm },
    row: { gap: 2, padding: spacing.sm, borderColor: theme.edge, borderWidth: 1, borderRadius: radius.card },
    head: { flexDirection: "row", flexWrap: "wrap", columnGap: spacing.sm },
    name: { ...type.body, fontWeight: "700", color: theme.fg, flexShrink: 1 },
    what: { ...type.body, color: theme.fg },
    note: { ...type.body, color: theme.amber },
    buttons: { flexDirection: "row", gap: spacing.sm },
    stacked: { flexDirection: "column" },
    button: { flex: 1 },
    whole: { flex: 0 },
  });
}
const useStyles = themed(makeStyles);

/** The words under the list for `n` requests it leaves out. */
export const skippedWords = (n: number): string =>
  n === 1 ? "1 more waits for you to review it in its session." : `${n} more wait for you to review them in their sessions.`;

/** The words for `n` requests that arrived or changed since the sheet opened: never sent by it. */
export const newerWords = (n: number): string =>
  n === 1
    ? "1 more arrived or changed since this list opened: it is not included, and stays waiting."
    : `${n} more arrived or changed since this list opened: they are not included, and stay waiting.`;

interface AllowAllSheetProps {
  /** What it sends: the requests listed when it opened that still wait as they were. */
  items: readonly AllowAllItem[];
  /** Requests that arrived or changed since it opened. */
  newer: number;
  /** Requests on Needs you it leaves out (shortened or altered). */
  skipped: number;
  /** Its button is armed: `ARM_MS` after it opened or its list changed. */
  armed: boolean;
  busy: boolean;
  /** Each must be stable. */
  onAllow: () => void;
  onCancel: () => void;
}

/** Allow all's question: what it will allow, then Cancel and Allow N once. */
export const AllowAllSheet = memo(function AllowAllSheet({ items, newer, skipped, armed, busy, onAllow, onCancel }: AllowAllSheetProps) {
  const s = useStyles();
  const large = useLargeText();
  const n = items.length;
  const button = large ? s.whole : s.button;
  return (
    <Sheet testID="allow-all" bodyTestID="allow-all-body" onClose={onCancel}>
      <Text accessibilityRole="header" style={s.heading}>
        {`Allow these ${n} requests once?`}
      </Text>
      <Text style={s.muted}>Each runs on its Mac as listed here.</Text>
      <View style={s.list}>
        {items.map((item) => (
          <View key={item.key} style={s.row}>
            <View style={s.head}>
              <Text style={s.name}>{item.name}</Text>
              {item.macName ? <Text style={s.muted}>{item.macName}</Text> : null}
            </View>
            <Text style={s.what}>{item.what}</Text>
            {item.more > 0 ? <Text style={s.muted}>{item.more === 1 ? "+1 more line" : `+${item.more} more lines`}</Text> : null}
          </View>
        ))}
      </View>
      {newer > 0 ? <Text style={s.note}>{newerWords(newer)}</Text> : null}
      {skipped > 0 ? <Text style={s.note}>{skippedWords(skipped)}</Text> : null}
      <View style={large ? [s.buttons, s.stacked] : s.buttons}>
        <Button label="Cancel" accessibilityLabel="Cancel Allow all" onPress={onCancel} style={button} />
        <Button
          label={`Allow ${n} once`}
          accessibilityLabel={`Allow these ${n} once`}
          variant="accent"
          disabled={!armed || busy || n === 0}
          busy={busy}
          onPress={onAllow}
          style={button}
        />
      </View>
    </Sheet>
  );
});
