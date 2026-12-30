import { memo, useCallback, useState, type ReactNode } from "react";
import { Pressable, ScrollView, StyleSheet, Text, View } from "react-native";

import type { ApprovalAnswer } from "../approvals";
import { foldCommand } from "../model/command";
import type { PendingApproval } from "../model/session";
import type { Permission } from "../permission";
import { dim, radius, spacing, themed, type, useFontScale, useLargeText, type Theme } from "../theme";

export { ARM_MS, NO_FACE_ID } from "../approvals";
/** Files listed before "+N more". */
export const FILES_SHOWN = 5;
/** Said when the command or the request is not whole on the phone: Allow runs the Mac's. */
export const SHORTENED = "Shortened — the full command is on the Mac. Check the desk before allowing.";
/** Said when the request holds characters drawn as `\u{…}` tokens: Allow runs them as they are. */
export const ALTERED = "Hidden characters, shown as \\u{…}. Allow runs them as they are. Open the full request to allow.";
/** The full request of an altered request the Mac sent no more of. */
export const NO_MORE = "The Mac sent nothing more than this.";
/** The card's border. The notch's middle sits on its inside edge. */
const BORDER = 1;
/** Between the notch's last line and what the card holds. */
const NOTCH_GAP = 6;

/** The least the card shows on a short screen, in lines of its text: the notch's line and a little
 * of the next, so it reads as a card that scrolls (what the iPhone 17 leaves at the largest size with
 * the keyboard up and the slash menu open). */
const FLOOR_LINES = 1.4;

/** Between two rows of the body, and between two lines of one row. */
const ROW_GAP = 2;
/** The most the body's text takes, in points: eleven and a half lines at the default size. */
const BODY_ROOM = 11.5 * type.body.lineHeight;

/** The body's most height for a request drawn with `gaps` gaps, its text at `scale`: as many whole
 * lines as `BODY_ROOM` holds, half a line, and every gap. A cap that forgets the gaps (or a flat
 * one) can fall a few points short of the content, which cuts the feet off the last line and looks
 * like the end; with the half line a body either shows whole or ends in the middle of a line, so
 * it reads as one that scrolls. */
function bodyHeight(gaps: number, scale: number): number {
  const line = type.body.lineHeight * scale;
  return (Math.floor(BODY_ROOM / line - 0.5) + 0.5) * line + gaps * ROW_GAP;
}

/** A command longer than this many lines says how many it has. */
const COUNT_PAST = 3;

function makeStyles(theme: Theme) {
  return StyleSheet.create({
    // As tall as the card while there is room; when the screen runs short (a large text size, the
    // keyboard up) it gives way and scrolls, so it never lies over the prompt line under it, but
    // never below FLOOR_LINES (set where it is drawn): the card is never gone while y can allow.
    // The prompt area under it gives way too, down to its own floor; a weight above 1 here was tried
    // and on the device grew the column past the screen instead.
    scroll: { flexGrow: 0, flexShrink: 1, marginTop: spacing.sm + 2 - type.body.lineHeight / 2, marginHorizontal: 14, marginBottom: spacing.sm },
    card: {
      paddingHorizontal: spacing.md,
      paddingBottom: spacing.md,
      gap: 10,
      backgroundColor: theme.panel,
      borderColor: theme.amber,
      borderWidth: 1,
      borderRadius: radius.card,
    },
    // Over the border (drawn after it), 10 pt in from the card's padding edge.
    notch: {
      ...type.body,
      zIndex: 1,
      alignSelf: "flex-start",
      marginLeft: BORDER + 10,
      marginRight: spacing.md,
      paddingHorizontal: 4,
      backgroundColor: theme.bg,
      color: theme.amber,
    },
    bold: { fontWeight: "700" },
    // Its height is capped where it is drawn (`bodyHeight`).
    rows: { gap: ROW_GAP },
    // A label and its value side by side, the value under its label once both no longer fit.
    row: { flexDirection: "row", flexWrap: "wrap" },
    label: { ...type.body, minWidth: 64, flexShrink: 0, paddingRight: spacing.sm, color: theme.muted },
    value: { flexBasis: 0, flexGrow: 1, minWidth: 160, gap: ROW_GAP },
    text: { ...type.body, color: theme.fg },
    muted: { ...type.body, color: theme.muted },
    shortened: { ...type.label, color: theme.amber, fontWeight: "600" },
    toggle: { minHeight: 44, justifyContent: "center", alignSelf: "flex-start" },
    toggleText: { ...type.body, color: theme.fg, textDecorationLine: "underline" },
    status: { ...type.label, color: theme.muted },
    error: { ...type.label, color: theme.amber },
    buttons: { flexDirection: "row", gap: 6 },
    stacked: { flexDirection: "column" },
    button: {
      flex: 1,
      minHeight: 44,
      paddingVertical: spacing.xs,
      alignItems: "center",
      justifyContent: "center",
      borderRadius: radius.card,
      borderColor: theme.edge,
      borderWidth: 1,
    },
    whole: { flex: 0 },
    allow: { borderColor: theme.accent, backgroundColor: theme.selected },
    off: { opacity: dim.off },
    allowLabel: { ...type.body, color: theme.accent },
    denyLabel: { ...type.body, color: theme.fg },
  });
}
type Styles = ReturnType<typeof makeStyles>;
const useStyles = themed(makeStyles);

/**
 * The Permission card at the foot of the conversation: an amber border with "Permission required
 * #id" notched into it, then TOOL (the action), CMD (the command, folded so hidden padding cannot
 * push its tail out of sight) and FILE (the files), and REASON (what it allows, and where). Allow
 * (accent) and Deny answer it once, through `useApprovalAnswer`. Every string is the Mac's and
 * drawn as text. Nothing shows when no approval waits.
 */
export const PermissionCard = memo(function PermissionCard({ permission }: { permission: Permission }) {
  const { front } = permission;
  if (!front) return null;
  // Keyed by what it asks: each request, and the same one once its content is filled in (the
  // journal record after the state frame), starts with its full request closed.
  return (
    <Card
      key={permission.look}
      approval={front}
      more={permission.more}
      answer={permission.answer}
      held={permission.held}
      onOpenedFull={permission.openedFull}
    />
  );
});

interface CardProps {
  approval: PendingApproval;
  more: number;
  answer: ApprovalAnswer;
  /** An altered request whose full request is not open yet: Allow waits for it. */
  held: boolean;
  onOpenedFull: () => void;
}

function Card({ approval, more, answer, held, onOpenedFull }: CardProps) {
  const s = useStyles();
  const [full, setFull] = useState(false);
  const { allow: allowNow, deny: denyNow, busy, canAnswer } = answer;
  const allow = useCallback(() => void allowNow(), [allowNow]);
  const deny = useCallback(() => void denyNow(), [denyNow]);
  const toggle = useCallback(() => {
    if (!full) onOpenedFull();
    setFull(!full);
  }, [full, onOpenedFull]);
  const canAllow = canAnswer && !held;
  const altered = approval.altered === true;

  // Half the notch's line, as the system's text size scales it.
  const scale = useFontScale();
  const half = (type.body.lineHeight / 2) * scale;
  const large = useLargeText();
  const { summary, detail } = approval;
  const files = summary.files.slice(0, FILES_SHOWN);
  const rest = summary.files.length - files.length;
  const command = summary.command ? foldCommand(summary.command) : null;
  // The body's gaps: one over each row but TOOL (the full request is one more), and one between
  // the lines of FILE and of REASON.
  const gaps = 1 + (command ? 1 : 0) + files.length + (rest > 0 ? 1 : 0) + (summary.cwd ? 1 : 0) + (full ? 1 : 0);
  return (
    // The notch's line rises half over the card, into the room above it, inside what scrolls.
    <ScrollView
      testID="permission-scroll"
      accessibilityLiveRegion="polite"
      style={[s.scroll, { minHeight: FLOOR_LINES * type.body.lineHeight * scale }]}
      contentContainerStyle={{ paddingTop: half }}
      keyboardShouldPersistTaps="handled"
      alwaysBounceVertical={false}
    >
      {/* Its last line's middle on the card's border, at any text size: a long one wraps upward. */}
      <Text style={[s.notch, { marginTop: BORDER - half, marginBottom: -BORDER - half }]}>
        <Text style={s.bold}>Permission required</Text>
        {` #${approval.id}`}
      </Text>
      <View testID="permission-card" style={[s.card, { paddingTop: half + NOTCH_GAP }]}>
        {approval.cut ? <Text style={s.shortened}>{SHORTENED}</Text> : null}
        {altered ? <Text style={s.shortened}>{ALTERED}</Text> : null}
        {/* Out of the scrolled body: however far a long command scrolls, its size stays in sight. */}
        {command && command.lines > COUNT_PAST ? <Text style={s.muted}>{`${command.lines} lines`}</Text> : null}
        {/* Inside the card's own scroll: Android scrolls it only when it asks to. */}
        <ScrollView testID="permission-body" style={{ maxHeight: bodyHeight(gaps, scale) }} contentContainerStyle={s.rows} nestedScrollEnabled>
          <Row label="TOOL" s={s}>
            <Text style={s.text}>{summary.action}</Text>
          </Row>
          {command ? (
            <Row label="CMD" s={s}>
              <Text style={s.text}>{command.text}</Text>
            </Row>
          ) : null}
          {files.length > 0 ? (
            <Row label="FILE" s={s}>
              {files.map((file, i) => (
                <Text key={`${i}:${file}`} style={s.text}>
                  {file}
                </Text>
              ))}
              {rest > 0 ? <Text style={s.muted}>{`+${rest} more`}</Text> : null}
            </Row>
          ) : null}
          <Row label="REASON" s={s}>
            <Text style={s.text}>{summary.scope}</Text>
            {summary.cwd ? <Text style={s.muted}>{`in ${summary.cwd}`}</Text> : null}
          </Row>
          {full ? <Text style={s.muted}>{detail !== "" ? detail : NO_MORE}</Text> : null}
        </ScrollView>
        {detail !== "" || altered ? (
          <Pressable
            accessibilityRole="button"
            accessibilityLabel={full ? "Hide full request" : "Show full request"}
            accessibilityState={{ expanded: full }}
            onPress={toggle}
            style={s.toggle}
          >
            <Text style={s.toggleText}>{full ? "Hide full request" : "Show full request"}</Text>
          </Pressable>
        ) : null}
        {more > 0 ? <Text style={s.status}>{`${more} more waiting`}</Text> : null}
        {answer.sending ? <Text style={s.status}>Sending…</Text> : null}
        {answer.failure ? <Text style={s.error}>{answer.failure}</Text> : null}
        <View style={large ? [s.buttons, s.stacked] : s.buttons}>
          <Pressable
            accessibilityRole="button"
            accessibilityLabel="Allow"
            accessibilityState={{ disabled: !canAllow, busy }}
            disabled={!canAllow}
            onPress={allow}
            style={[s.button, s.allow, large && s.whole, !canAllow && s.off]}
          >
            <Text style={s.allowLabel}>Allow</Text>
          </Pressable>
          <Pressable
            accessibilityRole="button"
            accessibilityLabel="Deny"
            accessibilityState={{ disabled: !canAnswer, busy }}
            disabled={!canAnswer}
            onPress={deny}
            style={[s.button, large && s.whole, !canAnswer && s.off]}
          >
            <Text style={s.denyLabel}>Deny</Text>
          </Pressable>
        </View>
      </View>
    </ScrollView>
  );
}

function Row({ label, s, children }: { label: string; s: Styles; children: ReactNode }) {
  return (
    <View testID={`permission-${label}`} style={s.row}>
      <Text style={s.label}>{label}</Text>
      <View style={s.value}>{children}</View>
    </View>
  );
}
