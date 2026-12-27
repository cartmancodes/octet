import { FlashList, type ListRenderItem } from "@shopify/flash-list";
import { useIsFocused, useNavigationContainerRef, usePathname, useRouter } from "expo-router";
import { useCallback, useLayoutEffect, useMemo, useRef, useState } from "react";
import { StyleSheet, Text, View } from "react-native";
import { useSafeAreaInsets } from "react-native-safe-area-context";

import { useAgoClock } from "../src/agoClock";
import { createAnswerLedger, useAllowAll } from "../src/approvals";
import { AllowAllSheet } from "../src/components/AllowAllSheet";
import { DevBuildBanner } from "../src/components/DevBuildBanner";
import { HubBanner } from "../src/components/HubBanner";
import { InboxCard } from "../src/components/InboxCard";
import type { HubState } from "../src/client/HubClient";
import { openDrawer, useDrawerOpen } from "../src/drawer";
import { useFleetRefresh, useMacNames, useMacs } from "../src/fleet";
import { inboxOf, type InboxItem } from "../src/inbox";
import { fleetLine, isolateName } from "../src/macs";
import { Mascot } from "../src/mascot/Mascot";
import { openSession } from "../src/navigation";
import { useSend } from "../src/send";
import { octetStore, useConnecting, useListed, useReadyMacs, useSessions } from "../src/store";
import { CHROME_SCALE, layout, spacing, type, useTheme } from "../src/theme";
import { BAR_GAP, BAR_HEIGHT, Button, Segmented } from "../src/ui";

/** The mascot is drawn at one whole multiple of its 59-unit width. */
const MASCOT = 59;

type Tab = "needs" | "running" | "done";

const EMPTY: Record<Tab, { pose: "success" | "sleeping"; text: string; offline: string }> = {
  needs: { pose: "success", text: "Nothing needs you.", offline: "Nothing needs you (offline)." },
  running: { pose: "sleeping", text: "Nothing running.", offline: "Nothing running (offline)." },
  done: { pose: "sleeping", text: "No finished sessions.", offline: "No finished sessions (offline)." },
};

const keyOf = (item: InboxItem): string => item.id;
/** FlashList 2 keeps the first visible row in place by default, as a chat wants: a card that came on
 * top was scrolled above the list's top edge, out of sight while the tab and Allow all counted it,
 * and one that left kept its gap. The Inbox is drawn from its top, so every card it counts is in
 * the list. */
const FROM_THE_TOP = { disabled: true } as const;

/** Whether `id` is still `session`'s front approval, as the store has it this instant. */
const isFront = (session: string, id: number): boolean =>
  octetStore.getState().sessions.find((s) => s.id === session)?.approval?.id === id;

/** The Inbox: the live sessions in three tabs (Needs you, Running, Done), approvals answered right
 * on their cards. */
export default function Inbox() {
  const theme = useTheme();
  const router = useRouter();
  const nav = useNavigationContainerRef();
  // The screen showing, for a card tap to read from a ref, so that the tap's callbacks stay the same
  // as it changes (the cards draw again only for their own data).
  const pathname = usePathname();
  const here = useRef(pathname);
  useLayoutEffect(() => {
    here.current = pathname;
  });
  const insets = useSafeAreaInsets();
  const macs = useMacs();
  // The paired Macs' names: with several, each card names its Mac and the header counts them.
  const names = useMacNames();
  const several = names.size > 1;
  // Offline is per Mac: a card is greyed, and answers nothing, while its own Mac is not ready.
  const ready = useReadyMacs();
  const connecting = useConnecting();
  const sessions = useSessions();
  const listed = useListed();
  const focused = useIsFocused();
  // The drawer is over the cards, or another screen is: they answer nothing then, and arm again
  // 400 ms after the Inbox is in view once more.
  const drawerOpen = useDrawerOpen();
  const covered = drawerOpen || !focused;
  const send = useSend();
  // Some Mac can be reached (with one Mac: that one).
  const reachable = ready.size > 0;
  const mac = macs[0]?.macName ?? "Mac";
  const online = macs.reduce((n, m) => (ready.has(m.id) ? n + 1 : n), 0);
  // What the banner over the list says: with several Macs, only when none can be reached.
  const bannerState: HubState = reachable ? "ready" : connecting ? "connecting" : "offline";
  const [tab, setTab] = useState<Tab>("needs");

  // The clock the cards count "ago" from, moved on by a timer rather than read during render: the
  // drawer's too, so that it reuses these lists.
  const now = useAgoClock();
  const inbox = useMemo(() => inboxOf(sessions, several ? { mac, now, names } : { mac, now }), [sessions, mac, now, several, names]);

  // The answers out and given from this screen, shared by the cards and Allow all.
  const [ledger] = useState(createAnswerLedger);
  // Allow all shows, and arms, only on Needs you: coming back to it arms it again.
  const all = useAllowAll({ needs: inbox.needs, ready, macs: names, showing: tab === "needs", covered, send, ledger });
  // Allow all's sheet is over the cards: they answer nothing while it is up.
  const cardsCovered = covered || all.asking;

  // A card opens its session the one way every other surface does: back to it when it is
  // already in the stack. A plain open spends any earlier Reply; Reply asks for the prompt.
  const open = useCallback(
    (id: string) => {
      octetStore.getState().setReplyTo(null);
      openSession(router, nav.getRootState(), here.current, id);
    },
    [router, nav],
  );
  const reply = useCallback(
    (id: string) => {
      octetStore.getState().setReplyTo(id);
      openSession(router, nav.getRootState(), here.current, id);
    },
    [router, nav],
  );
  const openNew = useCallback(() => router.push("/new"), [router]);
  const openMenu = useCallback(() => openDrawer(), []);

  // Each card is greyed by its own Mac: one Mac's link changing draws only that Mac's cards again.
  const renderItem = useCallback<ListRenderItem<InboxItem>>(
    ({ item }) => (
      <InboxCard
        item={item}
        offline={!ready.has(item.mac ?? "")}
        covered={cardsCovered}
        send={send}
        ledger={ledger}
        isFront={isFront}
        onOpen={open}
        onReply={reply}
      />
    ),
    [ready, cardsCovered, send, ledger, open, reply],
  );
  const extraData = useMemo(() => ({ ready, covered: cardsCovered }), [ready, cardsCovered]);

  // Every paired Mac at once: a live link is kept, and waited for briefly; another is tried now.
  const { refreshing, refresh } = useFleetRefresh();

  const tabs = useMemo(
    () => [
      { key: "needs" as const, label: counted("Needs you", inbox.needs.length) },
      { key: "running" as const, label: counted("Running", inbox.running.length) },
      { key: "done" as const, label: "Done" },
    ],
    [inbox.needs.length, inbox.running.length],
  );

  const empty = useMemo(
    () =>
      !listed ? (
        reachable ? (
          <View style={styles.empty}>
            <Text style={[type.body, { color: theme.muted }]}>Loading sessions…</Text>
          </View>
        ) : null
      ) : (
        <View style={styles.empty}>
          <Mascot pose={EMPTY[tab].pose} size={MASCOT} />
          <Text style={[type.body, { color: theme.muted }]}>{reachable ? EMPTY[tab].text : EMPTY[tab].offline}</Text>
        </View>
      ),
    [listed, reachable, tab, theme],
  );

  return (
    <View style={[styles.screen, { backgroundColor: theme.bg, paddingTop: insets.top }]}>
      <View style={styles.header}>
        <Button label="☰" accessibilityLabel="Menu" variant="bare" maxFontSizeMultiplier={CHROME_SCALE} onPress={openMenu} />
        <View style={styles.title}>
          <Text style={[type.body, styles.bold, { color: theme.fg }]}>Inbox</Text>
          <Text style={[type.label, { color: theme.muted }]}>
            <Text style={{ color: reachable ? theme.accent : theme.muted }}>●</Text>
            {several ? ` ${fleetLine(names.size, online)}` : ` ${isolateName(mac)} · ${reachable ? "online" : "offline"}`}
          </Text>
        </View>
        <Button label="+" accessibilityLabel="New session" variant="bare" maxFontSizeMultiplier={CHROME_SCALE} onPress={openNew} />
      </View>
      <DevBuildBanner inset />
      <HubBanner state={bannerState} announce={focused} several={several} notices />
      <View style={styles.tabs}>
        <Segmented options={tabs} value={tab} onChange={setTab} />
      </View>
      <FlashList
        testID="inbox-list"
        data={inbox[tab]}
        extraData={extraData}
        renderItem={renderItem}
        keyExtractor={keyOf}
        ItemSeparatorComponent={Gap}
        ListEmptyComponent={empty}
        refreshing={refreshing}
        onRefresh={refresh}
        contentContainerStyle={styles.list}
        maintainVisibleContentPosition={FROM_THE_TOP}
      />
      <View style={[styles.bottom, { paddingBottom: Math.max(insets.bottom, BAR_GAP) }]}>
        {all.failure ? <Text style={[type.body, { color: theme.amber }]}>{all.failure}</Text> : null}
        {all.show ? (
          <Button
            label={`Allow all ${all.count} once`}
            variant="primary"
            disabled={!all.armed || all.busy || all.asking}
            busy={all.busy}
            onPress={all.ask}
            style={styles.main}
          />
        ) : (
          <Button label="New session" accessibilityLabel="Start a new session" variant="primary" onPress={openNew} style={styles.main} />
        )}
      </View>
      {all.asking ? (
        <AllowAllSheet items={all.items} newer={all.newer} skipped={all.skipped} armed={all.armed} busy={all.busy} onAllow={all.press} onCancel={all.close} />
      ) : null}
    </View>
  );
}

/** "Running 2"; just "Running" for none. */
const counted = (label: string, n: number): string => (n > 0 ? `${label} ${n}` : label);

const Gap = () => <View style={styles.gap} />;

const styles = StyleSheet.create({
  screen: { flex: 1 },
  header: { flexDirection: "row", alignItems: "center", gap: spacing.xs, paddingHorizontal: spacing.sm, paddingBottom: spacing.md },
  title: { flex: 1, alignItems: "center" },
  bold: { fontWeight: "700" },
  tabs: { marginHorizontal: layout.side, marginBottom: 14 },
  list: { paddingHorizontal: layout.side, paddingTop: 2, paddingBottom: spacing.md },
  gap: { height: spacing.md },
  empty: { alignItems: "center", gap: 14, padding: spacing.xl },
  bottom: { paddingHorizontal: layout.side, paddingTop: spacing.md, gap: spacing.sm },
  main: { minHeight: BAR_HEIGHT },
});
