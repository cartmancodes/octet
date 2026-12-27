import Constants from "expo-constants";
import { memo } from "react";
import { StyleSheet, Text, View } from "react-native";

import { Mascot } from "../mascot/Mascot";
import type { PoseName } from "../mascot/poses";
import { type TextSize } from "../persist";
import { LAST_LINE_ROOM, sizedStyles, transcriptText } from "../sizedStyles";
import type { Mode, Phase } from "../protocol";
import { headWord, homePath } from "../conversationWords";
import { spacing, type, useTheme, type Theme } from "../theme";

/** The mascot over the transcript, in points. */
export const TRANSCRIPT_MASCOT = 44;

function makeStyles(theme: Theme, size: TextSize) {
  const text = transcriptText(size);
  return StyleSheet.create({
    head: { flexDirection: "row", alignItems: "center", gap: 10, paddingHorizontal: spacing.lg, paddingTop: 6, paddingBottom: spacing.sm },
    lines: { flex: 1, minWidth: 0 },
    // The list's header is a row of the transcript's scroll: its text views hold their last line
    // whole (`LAST_LINE_ROOM`); the spans inside them need no room of their own.
    text: { ...text, ...LAST_LINE_ROOM, color: theme.muted },
    accentBold: { ...text, color: theme.accent, fontWeight: "700" },
    mutedBold: { ...text, color: theme.muted, fontWeight: "700" },
    accent: { ...text, color: theme.accent },
    amber: { ...text, color: theme.amber },
    muted: { ...text, color: theme.muted },
    earlier: { ...type.caption, color: theme.muted, paddingHorizontal: spacing.lg, paddingBottom: spacing.sm + LAST_LINE_ROOM.paddingBottom },
  });
}

/** What the transcript says, at its top, in place of the oldest entries it let go of. */
export const earlierEntries = (n: number): string =>
  n === 1 ? "1 earlier entry of this session is on the Mac" : `${n} earlier entries of this session are on the Mac`;
const stylesFor = sizedStyles(makeStyles);

const VERSION = Constants.expoConfig?.version;

interface TranscriptHeaderProps {
  pose: PoseName;
  /** The session's phase: "connecting" reads CONNECTING. */
  phase: Phase;
  mode: Mode;
  /** "claude / Sonnet". */
  engineModel: string;
  workspace: string;
  /** The Mac's name. */
  mac: string;
  size: TextSize;
  /** Entries before the first one shown, which only the Mac has. */
  earlier?: number;
}

/**
 * The lines over the transcript, as the terminal UI's: the mascot in the session's pose, "Octet
 * v<version> · <mac>", the mode (accent unless ask) with the engine and model, and the phase
 * (accent; amber for an approval or an error; CONNECTING while the agent connects) with the
 * workspace. Every string is the Mac's, drawn as text. Under them, when the transcript let go of
 * its oldest entries, how many.
 */
export const TranscriptHeader = memo(function TranscriptHeader({ pose, phase, mode, engineModel, workspace, mac, size, earlier = 0 }: TranscriptHeaderProps) {
  const theme = useTheme();
  const s = stylesFor(theme, size);
  const alarm = pose === "approval" || pose === "error";
  const head = (
    <View testID="transcript-header" style={s.head}>
      <View testID="session-mascot">
        <Mascot pose={pose} size={TRANSCRIPT_MASCOT} />
      </View>
      <View style={s.lines}>
        <Text style={s.text}>
          <Text style={s.accentBold}>Octet</Text>
          <Text style={s.muted}>{VERSION ? ` v${VERSION} · ${mac}` : ` · ${mac}`}</Text>
        </Text>
        <Text style={s.text}>
          <Text style={mode === "ask" ? s.mutedBold : s.accentBold}>{mode}</Text>
          <Text style={s.muted}>{` · ${engineModel}`}</Text>
        </Text>
        <Text numberOfLines={1} style={s.text}>
          <Text style={alarm ? s.amber : s.accent}>{headWord(pose, phase)}</Text>
          <Text style={s.muted}>{`  ·  ${homePath(workspace)}`}</Text>
        </Text>
      </View>
    </View>
  );
  if (earlier <= 0) return head;
  return (
    <View>
      {head}
      <Text style={s.earlier}>{earlierEntries(earlier)}</Text>
    </View>
  );
});
