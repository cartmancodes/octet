import { Stack, useIsFocused, useRouter } from "expo-router";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { KeyboardAvoidingView, Pressable, ScrollView, StyleSheet, Text, TextInput, View } from "react-native";
import { useSafeAreaInsets } from "react-native-safe-area-context";

import { FullAccessConfirm } from "../src/components/FullAccessConfirm";
import { sendFirst } from "../src/firstPrompt";
import { FULL_ACCESS_WORDS, useFullAccessArm } from "../src/fullAccess";
import { HubBanner } from "../src/components/HubBanner";
import { NewChips } from "../src/components/NewChips";
import { useSend } from "../src/send";
import { lightTap } from "../src/haptics";
import { useMacs } from "../src/fleet";
import { macLabel, macStatus } from "../src/macs";
import { PLAIN_MODES, STARTABLE_ENGINES } from "../src/model/enums";
import { useGoBack } from "../src/hooks/useGoBack";
import { isSlash, SLASH_NOTE, TOO_LONG, tooLong } from "../src/prompt";
import type { Engine, Mode } from "../src/protocol";
import { keyOfModel } from "../src/catalog";
import { NO_LINK_MODELS, NO_MODELS, startModels } from "../src/recent";
import { sessionName } from "../src/sessionWords";
import { NO_WORKSPACE, useOpenStarted, useStartSession, useWorkspaceChoices, type StartBody } from "../src/start";
import { octetStore, useCatalogs, useLinkState, useReadyMacs, useStartModels, useTried } from "../src/store";
import { layout, spacing, type, useLargeText, useTheme } from "../src/theme";
import { showToast } from "../src/toast";
import { StatusLine } from "../src/ui";

const BIOMETRIC_REASON = "Start a session with full access";
const EMPTY_PROMPT = "Write a prompt first.";
const LOADING_FOLDERS = "Loading the Mac's folders…";
const ARMED_HINT = `Type ${FULL_ACCESS_WORDS} below to start.`;

/** What a tap on the mode chip cycles through, null (the Mac's default) first: full access is
 * never one of these. */
const MODES: readonly (Mode | null)[] = [null, ...PLAIN_MODES];

/** Why `text` cannot be the first prompt, or null. */
function refusal(text: string): string | null {
  if (text.trim() === "") return EMPTY_PROMPT;
  if (isSlash(text)) return SLASH_NOTE;
  // 128 is the longest session id (`src/macs.ts`); the real one is not known yet.
  if (tooLong(text, "prompt", "x".repeat(128))) return TOO_LONG;
  return null;
}

/**
 * A new session: write the first prompt, choose where and how it runs, and Start. The Mac starts
 * the session; when it is listed the prompt goes to it and the conversation opens. Full access
 * asks for Face ID and then the typed words before it sends anything, every time.
 */
export default function NewSession() {
  const theme = useTheme();
  const router = useRouter();
  const insets = useSafeAreaInsets();
  const focused = useIsFocused();
  // Where the session starts: the Mac chosen on the chip (or pinned by Start, or the first online
  // one the screen showed), for as long as it is paired. Asleep, it stays: the chip says so and
  // Start waits for it, so a prompt never lands on a Mac (or in a folder) the user did not pick.
  // Another Mac only while none is chosen yet, or once the chosen one is unpaired: the first
  // online, else the first paired. With one Mac, that one.
  const macs = useMacs();
  const [chosen, setChosen] = useState<string | null>(null);
  const ready = useReadyMacs();
  const online = useMemo(() => macs.filter((m) => ready.has(m.id)), [macs, ready]);
  const target = macs.find((m) => m.id === chosen) ?? online[0] ?? macs[0];
  const targetId = target?.id;
  if (targetId !== undefined && targetId !== chosen && ready.has(targetId)) setChosen(targetId);
  const targetName = target ? macLabel(target, macs) : "Mac";
  const hub = useLinkState(targetId ?? "");
  // With several Macs the chip says when its Mac is not ready (with one, the banner does).
  const tried = useTried(targetId ?? "");
  const macWord = macs.length > 1 ? macStatus(hub, tried) : null;
  const catalogs = useCatalogs(targetId);
  const sent = useStartModels(targetId);
  const { choices: workspaces, loaded: foldersLoaded } = useWorkspaceChoices(targetId);
  const [text, setText] = useState("");
  const [engine, setEngine] = useState<Engine>("claude");
  // The model chosen for it (`keyOfModel`); null for the engine's own default.
  const [modelKey, setModelKey] = useState<string | null>(null);
  const [folder, setFolder] = useState<string | null>(null);
  const [mode, setMode] = useState<Mode | null>(null);
  // The prompt to send when the session shows: what the user started with.
  const pending = useRef("");

  const sendPrompt = useRef<(id: string, text: string) => Promise<string | null>>(() => Promise.resolve(null));
  // The first prompt goes to the launched session once it can take a turn, and the conversation
  // opens at once. A refusal is a toast in the hub's words, and the text goes back to that
  // session's prompt box.
  const openStarted = useOpenStarted();
  const listed = useCallback(
    (id: string) => {
      const sent = pending.current;
      openStarted(id, sendPrompt.current(id, sent));
      // Sent: a New still mounted under another screen does not offer it again. Words typed
      // since are the user's: only an unchanged field is cleared.
      pending.current = "";
      setText((current) => (current === sent ? "" : current));
    },
    [openStarted],
  );
  const { start, failed, fail, locked, notice } = useStartSession(listed, targetId);
  // The first prompt goes to the launched session's own Mac, by its key: whatever the chip says
  // by the time it is listed.
  const sendToSession = useSend();
  // It waits while the session is still connecting (src/firstPrompt.ts).
  useEffect(() => {
    sendPrompt.current = (id, prompt) =>
      sendFirst(octetStore, id, prompt, (words) => sendToSession({ type: "prompt", session: id, text: words }));
  }, [sendToSession]);

  // A refused start (or a phone with no Face ID) is a toast.
  useEffect(() => {
    if (failed) showToast(failed.text);
  }, [failed]);

  // What will be sent: a workspace that has left the list is replaced by the first, and the
  // full-access approval goes with it (it is part of its key).
  const workspace = folder !== null && workspaces.includes(folder) ? folder : (workspaces[0] ?? null);
  // What the Mac says a new session may use; an older hub does not say, and then it is what the
  // conversations opened on this phone listed. A chosen model that has left it is the default again.
  const models = useMemo(() => startModels(sent ? [{ models: sent }] : catalogs, engine), [sent, catalogs, engine]);
  const model = models.find((m) => keyOfModel(m) === modelKey) ?? null;
  const selection = model?.selection ?? null;

  const full = useFullAccessArm({
    reason: BIOMETRIC_REASON,
    key: JSON.stringify(["new", targetId, engine, workspace, selection, "full-access"]),
    failed,
    fail,
  });
  const { armed, arm, disarm, checking } = full;

  const bodyOf = useCallback(
    (full: boolean): StartBody | null => {
      if (workspace === null) return null;
      return {
        type: "start",
        engine,
        workspace,
        ...(selection !== null ? { model: selection } : {}),
        // No mode unless one was chosen: the Mac's own default stands.
        ...(full ? { mode: "full-access" as const, confirm: FULL_ACCESS_WORDS } : mode !== null ? { mode } : {}),
      };
    },
    [engine, workspace, selection, mode],
  );

  /** Checks the prompt and the workspace, then starts. Nothing is spent unless it sends. */
  const begin = useCallback(
    (fullAccess: boolean): boolean => {
      const why = refusal(text);
      if (why !== null) {
        showToast(why);
        return false;
      }
      const body = bodyOf(fullAccess);
      if (body === null) {
        showToast(foldersLoaded ? NO_WORKSPACE : LOADING_FOLDERS);
        return false;
      }
      if (!start(body)) return false; // a start is already out: this press is a second tap
      // The Mac it went to stays the target: another one connecting meanwhile moves nothing.
      setChosen(targetId ?? null);
      pending.current = text;
      lightTap();
      return true;
    },
    [text, bodyOf, start, foldersLoaded, targetId],
  );

  const onStart = useCallback(() => {
    if (locked || checking()) return;
    if (armed) {
      showToast(ARMED_HINT);
      return;
    }
    begin(false);
  }, [locked, checking, armed, begin]);
  const turnOn = useCallback(() => {
    if (locked || !armed) return;
    if (begin(true)) disarm(); // sent: the approval is spent
  }, [locked, armed, begin, disarm]);
  const cancelFull = useCallback(() => {
    disarm();
    fail(null);
  }, [disarm, fail]);

  // With several Macs online, a tap moves to the next online one; otherwise it says where
  // sessions start. While a start is out or its session awaited, the Mac stays as it is.
  const onMac = useCallback(() => {
    if (online.length < 2) {
      showToast(`Sessions start on ${targetName}.`);
      return;
    }
    if (locked) return;
    disarm();
    const at = online.findIndex((m) => m.id === targetId);
    setChosen(online[(at + 1) % online.length]?.id ?? null);
  }, [locked, online, targetId, targetName, disarm]);
  const onFolder = useCallback(() => {
    if (workspaces.length === 0) {
      showToast(foldersLoaded ? NO_WORKSPACE : LOADING_FOLDERS);
      return;
    }
    disarm();
    const at = workspace === null ? -1 : workspaces.indexOf(workspace);
    setFolder(workspaces[(at + 1) % workspaces.length] ?? null);
  }, [workspaces, workspace, disarm, foldersLoaded]);
  // Another engine starts at its own default model.
  const onEngine = useCallback(() => {
    disarm();
    setModelKey(null);
    setEngine((e) => STARTABLE_ENGINES[(STARTABLE_ENGINES.indexOf(e) + 1) % STARTABLE_ENGINES.length] ?? "claude");
  }, [disarm]);
  // The engine's default first, then the models the Mac lists for it, in their order.
  const onModel = useCallback(() => {
    if (models.length === 0) {
      showToast(hub === "ready" ? NO_MODELS : NO_LINK_MODELS);
      return;
    }
    disarm();
    const choices = [null, ...models.map(keyOfModel)];
    setModelKey(choices[(choices.indexOf(model === null ? null : keyOfModel(model)) + 1) % choices.length] ?? null);
  }, [models, model, disarm, hub]);
  const onMode = useCallback(() => {
    disarm();
    setMode((m) => MODES[(MODES.indexOf(m) + 1) % MODES.length] ?? null);
  }, [disarm]);
  // Face ID asks for exactly this form; a phone that is offline or busy asks nothing.
  const onFullAccess = useCallback(() => {
    if (locked || checking()) return;
    fail(null);
    disarm();
    void arm();
  }, [locked, checking, fail, disarm, arm]);

  const cancel = useGoBack();
  // Resume takes New's place, so back from the resumed session (which takes Recent's) is the Inbox.
  const resume = useCallback(() => router.replace("/recent"), [router]);

  const reachable = hub === "ready";
  const startOff = locked;
  const hasText = text.trim() !== "";
  const startColor = hasText && !startOff ? theme.accent : theme.muted;
  const styles = useMemo(() => makeStyles(insets.top, insets.bottom), [insets.top, insets.bottom]);
  // At a large text size Cancel, the title and Start no longer fit on one line: the title goes on
  // a line of its own above them.
  const large = useLargeText();
  const title = (
    <Text accessibilityRole="header" style={[type.body, styles.title, large && styles.titleAlone, { color: theme.fg }]}>
      New session
    </Text>
  );

  // The keyboard pads the screen on Android too: edge-to-edge, the window no longer shrinks for
  // it, and padding adds only what the keyboard still covers.
  return (
    <KeyboardAvoidingView behavior="padding" style={[styles.screen, { backgroundColor: theme.bg }]}>
      <Stack.Screen options={{ title: "New session", headerShown: false }} />
      <View style={[styles.header, large && styles.wrap]}>
        {large ? title : null}
        <Pressable accessibilityRole="button" accessibilityLabel="Cancel" onPress={cancel} style={styles.side}>
          <Text style={[type.body, { color: theme.muted }]}>Cancel</Text>
        </Pressable>
        {large ? null : title}
        <Pressable
          accessibilityRole="button"
          accessibilityLabel="Start session"
          accessibilityState={{ disabled: startOff, busy: locked }}
          disabled={startOff}
          onPress={onStart}
          style={styles.side}
        >
          <Text style={[type.body, styles.start, { color: startColor }]}>Start ↑</Text>
        </Pressable>
      </View>
      <HubBanner state={hub} announce={focused} />
      <ScrollView testID="new-scroll" contentContainerStyle={styles.body} keyboardShouldPersistTaps="handled" alwaysBounceVertical={false}>
        <TextInput
          accessibilityLabel="What should the agent do?"
          placeholder="What should the agent do?"
          placeholderTextColor={theme.muted}
          multiline
          autoFocus
          spellCheck={false}
          textAlignVertical="top"
          selectionColor={theme.accent}
          cursorColor={theme.accent}
          value={text}
          onChangeText={setText}
          style={[type.body, styles.field, { color: theme.fg }]}
        />
        {notice ? (
          <StatusLine text={notice} tone="muted" style={styles.notice} />
        ) : null}
        {armed ? <FullAccessConfirm busy={locked} onTurnOn={turnOn} onCancel={cancelFull} /> : null}
        <NewChips
          mac={targetName}
          status={macWord}
          online={reachable}
          folder={workspace === null ? "" : sessionName(workspace)}
          loading={workspace === null && !foldersLoaded}
          engine={engine}
          model={model?.name ?? "default model"}
          mode={armed ? "full access" : (mode ?? "default mode")}
          fullAccess={armed}
          onMac={onMac}
          onFolder={onFolder}
          onEngine={onEngine}
          onModel={onModel}
          onMode={onMode}
          onFullAccess={onFullAccess}
        />
        <Pressable accessibilityRole="button" accessibilityLabel="Resume a past session" onPress={resume} style={styles.resume}>
          <Text style={[type.body, { color: theme.muted }]}>Resume a past session ›</Text>
        </Pressable>
      </ScrollView>
    </KeyboardAvoidingView>
  );
}

/** The field's least height: three lines of the default size, and its padding. */
const FIELD_MIN = 3 * type.body.lineHeight + 2 * spacing.lg;

function makeStyles(top: number, bottom: number) {
  return StyleSheet.create({
    screen: { flex: 1, paddingTop: top },
    header: {
      minHeight: 48,
      flexDirection: "row",
      alignItems: "center",
      justifyContent: "space-between",
      paddingHorizontal: spacing.md,
    },
    side: { minHeight: 44, minWidth: 44, justifyContent: "center", paddingHorizontal: spacing.sm },
    wrap: { flexWrap: "wrap", alignContent: "center" },
    title: { fontWeight: "700" },
    titleAlone: { width: "100%", textAlign: "center" },
    // Under the header: the field fills what the chips and Resume leave; once a large text size
    // makes them taller than the room over the keyboard, it all scrolls, the field keeping 3 lines.
    body: { flexGrow: 1 },
    start: { fontWeight: "700" },
    field: { flex: 1, minHeight: FIELD_MIN, paddingHorizontal: layout.side, paddingVertical: spacing.lg },
    notice: { paddingHorizontal: spacing.lg, paddingBottom: spacing.sm },
    resume: {
      minHeight: 44,
      justifyContent: "center",
      paddingHorizontal: spacing.lg + spacing.xs,
      marginBottom: Math.max(bottom, spacing.lg),
    },
  });
}
