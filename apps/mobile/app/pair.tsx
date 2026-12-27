import { CameraView, useCameraPermissions } from "expo-camera";
import { useLocalSearchParams } from "expo-router";
import { memo, useCallback, useEffect } from "react";
import { KeyboardAvoidingView, ScrollView, StyleSheet, Text, TextInput, View } from "react-native";
import { useSafeAreaInsets } from "react-native-safe-area-context";

import { showCode } from "../src/client/noise";
import { DevBuildBanner } from "../src/components/DevBuildBanner";
import { NotificationsStep } from "../src/components/NotificationsStep";
import { useGoBack } from "../src/hooks/useGoBack";
import { useFleet, useFleetStatus, useMacs, useNotice, useOffer, type MacInfo, type Fleet } from "../src/fleet";
import { isolateName, macLabel } from "../src/macs";
import { relayWarnings } from "../src/relayCheck";
import type { PairLink } from "../src/client/link";
import { usePairing } from "../src/pairing";
import { useLinkState } from "../src/store";
import { radius, spacing, type, useLargeText, useTheme } from "../src/theme";
import { Button } from "../src/ui";
import { confirmUnpair } from "../src/unpair";

const QR_ONLY = { barcodeTypes: ["qr" as const] };
/** The Mac refuses a name over 64 characters. */
const NAME_CHARS = 64;
/** The scan frame, and its corner brackets, in points. */
const FRAME = 240;
const CORNER = 36;
const CORNER_LINE = 3;

/** Pairing: scan the QR code the Mac shows, or enter its link (`?link=` fills it in, as for a link
 * the system opened). While the Mac asks its owner, the code the hub sent shows under "Check this
 * code on your Mac", and no code shows before the hub sends one. The hub's refusals and every
 * failure are shown as plain text. Opened with `?add=1` on a paired phone, it pairs another
 * machine: the Macs paired already stay, and Cancel goes back, stopping a pairing in flight (as
 * leaving the screen does), which then shows and saves nothing. A link to a Mac paired already asks
 * for no device name: the Mac keeps the one it knows this phone by. With no Mac linked, a pairing that
 * is still saved (its key could not be read) is listed with Unpair, so the phone can be cleared. */
export default function Pair() {
  const theme = useTheme();
  const large = useLargeText();
  const insets = useSafeAreaInsets();
  const fleet = useFleet();
  const notice = useNotice();
  const offer = useOffer();
  const macs = useMacs();
  const status = useFleetStatus();
  const { add, link: opened } = useLocalSearchParams<{ add?: string; link?: string }>();
  const adding = add === "1" && status === "paired";
  const [permission, requestPermission] = useCameraPermissions();
  const { link, name, parsed, problem, error, busy, code, entering, setLink, setName, onScan, enter, pair, cancel } = usePairing(
    fleet,
    typeof opened === "string" ? opened : undefined,
  );

  useEffect(() => {
    if (permission && !permission.granted && permission.canAskAgain) void requestPermission();
    // Asked once, when the screen shows and the permission is still undetermined.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [permission?.status]);

  // A Mac paired already is sent the name it knows this phone by, so no name is asked for.
  const again = parsed === null ? undefined : macs.find((m) => m.channel === parsed.channel);
  const pasted = link.trim() !== "";
  const shownError = error ?? problem;
  const onCamera = useCallback(({ data }: { data: string }) => onScan(data), [onScan]);

  const goBack = useGoBack();
  // Cancel while the Mac asks stops the pairing (it then shows and saves nothing), then goes back.
  const onBack = useCallback(() => {
    if (busy) cancel();
    goBack();
  }, [busy, cancel, goBack]);

  if (offer) return <NotificationsStep />;

  const cameraOn = permission?.granted === true;
  const cameraOff = permission !== null && !permission.granted && !permission.canAskAgain;
  // The fields show once asked for (or once a scan or a paste filled the link), and stay; with no camera they are all there is.
  const fields = entering || cameraOff;
  const field = [styles.field, { color: theme.fg, backgroundColor: theme.panel, borderColor: theme.edge }];
  const corner = { borderColor: theme.accent };

  // The keyboard pads the screen on Android too: edge-to-edge, the window no longer shrinks for
  // it, and padding adds only what the keyboard still covers.
  return (
    <KeyboardAvoidingView style={{ flex: 1, backgroundColor: theme.panel }} behavior="padding">
      <ScrollView
        contentContainerStyle={[styles.content, { paddingTop: insets.top }]}
        keyboardShouldPersistTaps="handled"
        showsVerticalScrollIndicator={false}
      >
        <DevBuildBanner inset />
        {adding ? (
          <View style={large ? [styles.addHeader, styles.stacked] : styles.addHeader}>
            <Text accessibilityRole="header" style={[type.body, styles.bold, !large && styles.grow, { color: theme.fg }]}>
              Pair another machine
            </Text>
            <Button label="Cancel" accessibilityLabel="Cancel adding a Mac" variant="link" onPress={onBack} />
          </View>
        ) : (
          <Text accessibilityRole="header" style={[type.body, styles.heading, { color: theme.fg }]}>
            {"Scan the code from "}
            <Text style={styles.bold}>octet pair</Text>
          </Text>
        )}
        <Text style={[type.label, styles.hint, { color: theme.muted }]}>On your Mac, run octet pair in a terminal.</Text>

        <View style={styles.scan}>
          <View testID="scan-frame" style={cameraOff && large ? [styles.frame, styles.wide] : styles.frame}>
            {cameraOn && (
              <CameraView
                style={StyleSheet.absoluteFill}
                facing="back"
                barcodeScannerSettings={QR_ONLY}
                onBarcodeScanned={busy ? undefined : onCamera}
                accessibilityLabel="Camera for the pairing code"
              />
            )}
            {cameraOff && (
              <Text style={[type.body, styles.off, { color: theme.muted }]}>Camera access is off — paste the link instead</Text>
            )}
            <View pointerEvents="none" style={StyleSheet.absoluteFill}>
              <View testID="scan-corner-tl" style={[styles.corner, styles.tl, corner]} />
              <View testID="scan-corner-tr" style={[styles.corner, styles.tr, corner]} />
              <View testID="scan-corner-bl" style={[styles.corner, styles.bl, corner]} />
              <View testID="scan-corner-br" style={[styles.corner, styles.br, corner]} />
            </View>
          </View>
        </View>

        <View
          style={[
            styles.sheet,
            { backgroundColor: theme.bg, borderColor: theme.edge, paddingBottom: Math.max(insets.bottom, spacing.lg) + spacing.lg },
          ]}
        >
          <Text style={[type.label, { color: theme.muted }]}>PAIRED</Text>
          {macs.length === 0 ? (
            <View style={styles.mac}>
              <Text style={[type.body, { color: theme.muted }]}>No Mac yet</Text>
            </View>
          ) : (
            macs.map((m) => <PairedRow key={m.id} mac={m} label={macLabel(m, macs)} fleet={fleet} unpairable={status === "unpaired"} />)
          )}

          {notice !== null && (
            <Text accessibilityRole="alert" style={[type.body, { color: theme.amber }]}>
              {notice}
            </Text>
          )}

          {fields ? (
            <>
              <Text style={[type.label, { color: theme.muted }]}>Paste link</Text>
              <TextInput
                style={field}
                value={link}
                onChangeText={setLink}
                placeholder="octet://pair/…"
                placeholderTextColor={theme.muted}
                autoCapitalize="none"
                autoCorrect={false}
                spellCheck={false}
                keyboardType="url"
                accessibilityLabel="Pairing link"
              />

              {again ? (
                <Text style={[type.body, { color: theme.muted }]}>{`${isolateName(macLabel(again, macs))} keeps the name it knows this phone by.`}</Text>
              ) : (
                <>
                  <Text style={[type.label, { color: theme.muted }]}>Device name</Text>
                  <TextInput
                    style={field}
                    value={name}
                    onChangeText={setName}
                    maxLength={NAME_CHARS}
                    autoCorrect={false}
                    accessibilityLabel="Device name"
                  />
                </>
              )}

              {parsed !== null ? <PairQuestion link={parsed} again={again} macs={macs} /> : null}
              {busy && code !== null ? (
                <View accessibilityLiveRegion="polite" style={styles.code}>
                  <Text style={[type.body, { color: theme.muted }]}>Check this code on your Mac</Text>
                  <Text style={[type.display, styles.digits, { color: theme.fg }]}>{showCode(code)}</Text>
                </View>
              ) : null}
            </>
          ) : null}

          {shownError !== null && (
            <Text accessibilityRole="alert" style={[type.body, { color: theme.amber }]}>
              {shownError}
            </Text>
          )}

          {fields ? (
            <>
              <Button
                label={busy ? "Pairing…" : "Pair"}
                accessibilityLabel="Pair"
                variant="primary"
                onPress={pair}
                disabled={busy || parsed === null}
                busy={busy}
              />
              {pasted && !busy && <Button label="Cancel" onPress={cancel} />}
            </>
          ) : (
            <Button label="Enter code instead" variant="link" onPress={enter} style={styles.enter} />
          )}
        </View>
      </ScrollView>
    </KeyboardAvoidingView>
  );
}

/** The pairing link's relay as a paired Mac's is kept: `host` or `host:port`. */
const relayOf = (link: PairLink): string => /^wss?:\/\/([^/]*)\/$/.exec(link.relay)?.[1] ?? link.relay;

interface PairQuestionProps {
  link: PairLink;
  /** The paired Mac the link names again, if it names one. */
  again: MacInfo | undefined;
  macs: readonly MacInfo[];
}

/** What a pairing link asks before the tap that pairs: which relay it reaches its Mac through, that
 * it adds a new Mac (unless it names a paired one again), and what is odd about that relay. */
const PairQuestion = memo(function PairQuestion({ link, again, macs }: PairQuestionProps) {
  const theme = useTheme();
  const relay = relayOf(link);
  const warnings = relayWarnings(
    relay,
    macs.map((m) => m.relay),
  );
  return (
    <View style={styles.question}>
      <Text style={[type.title, { color: theme.fg }]}>{again ? `Pair with ${isolateName(macLabel(again, macs))} again?` : "Pair with a new Mac?"}</Text>
      <Text style={[type.body, { color: theme.fg }]}>
        {again ? `Reached through the relay ${relay}.` : `This adds a new Mac to this phone, reached through the relay ${relay}.`}
      </Text>
      {warnings.map((warning) => (
        <Text key={warning} style={[type.body, { color: theme.amber }]}>
          {warning}
        </Text>
      ))}
      {warnings.length > 0 ? <Text style={[type.body, { color: theme.amber }]}>Pair only if you just ran octet pair on your own Mac.</Text> : null}
    </View>
  );
});

interface PairedRowProps {
  mac: MacInfo;
  /** Its name as shown (`macLabel`): with its relay while another paired Mac has the same name. */
  label: string;
  fleet: Fleet;
  /** No Mac is linked: the row offers Unpair. */
  unpairable: boolean;
}

/** One paired Mac under PAIRED: its name, and, while no Mac is linked, Unpair (asked first). */
const PairedRow = memo(function PairedRow({ mac, label, fleet, unpairable }: PairedRowProps) {
  const theme = useTheme();
  const unpair = useCallback(() => confirmUnpair(label, () => void fleet.unpair(mac.id)), [fleet, mac.id, label]);
  const online = useLinkState(mac.id) === "ready";
  return (
    <View style={[styles.mac, styles.macRow]}>
      <Text numberOfLines={1} style={[type.body, styles.grow, { color: online ? theme.fg : theme.muted }]}>
        {`${online ? "●" : "○"} ${isolateName(label)}`}
      </Text>
      {unpairable ? <Button label="Unpair" accessibilityLabel={`Unpair ${label}`} onPress={unpair} /> : null}
    </View>
  );
});

const styles = StyleSheet.create({
  content: { flexGrow: 1 },
  heading: { paddingHorizontal: spacing.xl, paddingTop: spacing.sm },
  hint: { paddingHorizontal: spacing.xl, paddingBottom: spacing.sm },
  bold: { fontWeight: "700" },
  addHeader: { flexDirection: "row", alignItems: "center", paddingHorizontal: spacing.xl, paddingTop: spacing.sm, gap: spacing.sm },
  grow: { flex: 1 },
  // At a large text size the heading takes the width, Cancel under it.
  stacked: { flexDirection: "column", alignItems: "flex-start" },
  scan: { flex: 1, minHeight: FRAME + 2 * spacing.xl, alignItems: "center", justifyContent: "center" },
  // At least square; with the camera off, a large text size grows it to hold its words.
  frame: { width: FRAME, minHeight: FRAME, borderRadius: radius.card, overflow: "hidden", alignItems: "center", justifyContent: "center" },
  // With the camera off at a large text size: as wide as the page, so its words wrap whole.
  wide: { width: "auto", alignSelf: "stretch", marginHorizontal: spacing.xl },
  off: { textAlign: "center", paddingHorizontal: spacing.xl, paddingVertical: CORNER },
  corner: { position: "absolute", width: CORNER, height: CORNER },
  tl: { left: 0, top: 0, borderLeftWidth: CORNER_LINE, borderTopWidth: CORNER_LINE, borderTopLeftRadius: radius.card },
  tr: { right: 0, top: 0, borderRightWidth: CORNER_LINE, borderTopWidth: CORNER_LINE, borderTopRightRadius: radius.card },
  bl: { left: 0, bottom: 0, borderLeftWidth: CORNER_LINE, borderBottomWidth: CORNER_LINE, borderBottomLeftRadius: radius.card },
  br: { right: 0, bottom: 0, borderRightWidth: CORNER_LINE, borderBottomWidth: CORNER_LINE, borderBottomRightRadius: radius.card },
  sheet: {
    borderTopWidth: 1,
    borderTopLeftRadius: radius.card,
    borderTopRightRadius: radius.card,
    paddingHorizontal: spacing.xl,
    paddingTop: spacing.lg,
    gap: spacing.sm,
  },
  mac: { minHeight: 44, justifyContent: "center" },
  macRow: { flexDirection: "row", alignItems: "center", gap: spacing.md },
  enter: { alignSelf: "flex-start", paddingHorizontal: 0 },
  code: { gap: spacing.xs, paddingVertical: spacing.sm },
  question: { gap: spacing.xs },
  digits: { fontVariant: ["tabular-nums"], letterSpacing: 2 },
  field: { minHeight: 44, borderWidth: 1, borderRadius: radius.card, paddingHorizontal: spacing.md, fontSize: 16 },
});
