import { memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { Pressable, StyleSheet, Text, TextInput, View, type LayoutChangeEvent, type NativeSyntheticEvent, type TextInputKeyPressEventData } from "react-native";

import { requestMenu } from "../convoMenu";
import { lightTap } from "../haptics";
import type { CommandName, Engine, Mode, Phase } from "../protocol";
import { shortId } from "../conversationWords";
import { octetStore, useDraft } from "../store";
import { dim, radius, spacing, themed, type, useFontScale, useTheme, type Theme } from "../theme";
import { CommandSheet, FreshConfirm } from "./CommandSheet";
import { useDeskCommand } from "../deskCommand";
import { draftOf, keepDraft, subscribeDrafts } from "../drafts";
import { KeyBar, useKeyboardUp } from "./KeyBar";
import type { Permission } from "../permission";
import { SLASH_NOTE, TOO_LONG, isSlash, placeholderFor, sendLabelOf, tooLong } from "../prompt";
import { useDenyThenPrompt, useModeCycle, useRecall, useReplyFocus } from "../promptLine";
import { useAction, type Action } from "../hooks/useAction";
import { useLatest } from "../hooks/useLatest";
import type { Send } from "../send";
import { MENU_LEAST, SlashMenu, slashMatches, type SlashCommand } from "./SlashMenu";

/** Said beside the prompt for a return in the 400 ms after an approval came: nothing was sent. */
export const JUST_APPEARED = "Wait a moment — the approval just appeared";
/** The field grows to this many lines, then scrolls. */
export const PROMPT_LINES = 4;
/** The field's room above and below its text: one line of it is 44 pt tall. */
export const PROMPT_PAD = 12;
/** Under the line, over the key bar. */
const LINE_GAP = spacing.sm;
export const PROMPT_MAX_HEIGHT = PROMPT_LINES * type.body.lineHeight + 2 * PROMPT_PAD;
/** The field's least and most height at a text size (`useFontScale`), so a larger size still
 * shows one whole line, and grows to 4, before it scrolls. */
const fieldHeights = (scale: number) => ({
  minHeight: scale * type.body.lineHeight + 2 * PROMPT_PAD,
  maxHeight: scale * PROMPT_LINES * type.body.lineHeight + 2 * PROMPT_PAD,
});

/** The hub's `command` name of each slash row that runs a desk handler (/new, which asks first,
 * goes through `startFresh`). */
const DESK_COMMAND = {
  "/session": "session",
  "/export": "export",
  "/help": "help",
} as const satisfies Readonly<Partial<Record<SlashCommand["cmd"], CommandName>>>;

function makeSheet(theme: Theme) {
  return StyleSheet.create({
    notes: { marginHorizontal: 14, marginBottom: spacing.xs, gap: spacing.xs },
    note: { ...type.label, color: theme.muted },
    failure: { flexDirection: "row", alignItems: "center", gap: spacing.md },
    failureText: { ...type.label, color: theme.fg, flex: 1 },
    retry: { minHeight: 44, minWidth: 44, alignItems: "center", justifyContent: "center", paddingHorizontal: spacing.sm },
    retryText: { ...type.body, color: theme.accent },
    off: { opacity: dim.off },
    root: { flexShrink: 1 },
    line: {
      flexDirection: "row",
      alignItems: "stretch",
      gap: spacing.sm,
      marginHorizontal: 14,
      marginBottom: LINE_GAP,
      minHeight: 44,
      paddingHorizontal: 10,
      borderWidth: 1,
      borderRadius: radius.md,
      borderColor: theme.edge,
    },
    ready: { borderColor: theme.accent },
    caret: { ...type.body, paddingTop: PROMPT_PAD, color: theme.accent },
    input: {
      ...type.body,
      flex: 1,
      minWidth: 0,
      paddingTop: PROMPT_PAD,
      paddingBottom: PROMPT_PAD,
      textAlignVertical: "top",
      color: theme.fg,
    },
  });
}
type Sheet = ReturnType<typeof makeSheet>;
const lineLooks = (s: Sheet) => ({ ready: [s.line, s.ready], waiting: [s.line] });
const useStyles = themed((theme) => {
  const s = makeSheet(theme);
  return { ...s, looks: lineLooks(s) };
});

interface PromptLineProps {
  session: string;
  phase: Phase;
  /** Codex steers a running turn; the others queue a prompt behind it. */
  engine: Engine;
  /** The current mode, and the ones the session offers (its catalog's; null before it comes). */
  mode: Mode;
  modes: readonly Mode[] | null;
  /** The current model's name, for /model's row. */
  model: string | null;
  /** The front approval and its guards, shared with the Permission card. */
  permission: Permission;
  /** Must be stable. */
  send: Send;
  /** The Mac can't be reached: the words stay, and nothing is sent. */
  offline: boolean;
  /** The agent's last turn ended on a question: the placeholder asks for an answer. */
  question?: boolean;
  /** The safe area under the key bar. */
  bottom: number;
  /** Told when a sheet this line opened (a command's text, the /new ask) goes up and down: an
   * approval under it must not be answered meanwhile. Must be stable. */
  onCovered?: (covered: boolean) => void;
  /** Told the least height the prompt line can give way to on a short screen: its notes, the field's
   * one line and the key bar (the slash menu and the rest of the field scroll). Must be stable. */
  onFloor?: (height: number) => void;
}

/**
 * The prompt line: `>` and a field of up to four lines (then it scrolls), the slash menu over it
 * and the key bar under it. What it sends follows the state: a `prompt` (which queues behind a
 * running Claude turn), a `steer` while a Codex turn runs, and, while an approval waits, a deny of
 * the front one and then the text as a prompt (`useDenyThenPrompt`). The text clears only when the
 * Mac acks it, so a refusal or a lost connection never costs the user their words. One command
 * goes at a time; offline, none does. The phone's own slash commands are /model and /mode, and
 * the desk's four safe ones (/new, /session, /export, /help) through the hub's `command` request;
 * any other is the desk's alone, and is not sent.
 */
export const PromptLine = memo(function PromptLine({
  session,
  phase,
  engine,
  mode,
  modes,
  model,
  permission,
  send,
  offline,
  question = false,
  bottom,
  onCovered,
  onFloor,
}: PromptLineProps) {
  const theme = useTheme();
  const s = useStyles();
  const scale = useFontScale();
  const inputStyle = useMemo(() => [s.input, fieldHeights(scale)], [s.input, scale]);
  // With the keyboard up the line gives way on a short screen, down to the field's one line (and its
  // border): the field is stretched to it, and scrolls. With it down the line stays whole, and the
  // Permission card above gives way instead.
  const keyboard = useKeyboardUp();
  const fieldFloor = fieldHeights(scale).minHeight + 2;
  const lineFloor = useMemo(() => ({ minHeight: fieldFloor, flexShrink: keyboard ? 1 : 0 }), [fieldFloor, keyboard]);
  const [lineHeight, setLineHeight] = useState(0);
  const onLineLayout = useCallback((e: LayoutChangeEvent) => setLineHeight(e.nativeEvent.layout.height), []);
  // What never gives way, measured: the notes and the key bar (neither depends on the room left).
  const [notesHeight, setNotesHeight] = useState(0);
  const [barHeight, setBarHeight] = useState(0);
  const onNotesLayout = useCallback((e: LayoutChangeEvent) => setNotesHeight(e.nativeEvent.layout.height), []);
  const onBarLayout = useCallback((e: LayoutChangeEvent) => setBarHeight(e.nativeEvent.layout.height), []);

  const field = useRef<TextInput>(null);
  // What the field held when this session's conversation was last open, or before the app closed.
  const [text, setText] = useState(() => draftOf(session));
  const prompt = useAction(send);
  const control = useAction(send);
  const { run: runPrompt, fail: failPrompt } = prompt;
  const { run: runControl } = control;
  // The desk's commands (/new, /session, /export, /help): one at a time, like the others.
  const desk = useDeskCommand(session, send);
  const { run: runDesk, fail: failDesk, closeSheet } = desk;
  // The ask before /new is up.
  const [asking, setAsking] = useState(false);
  const covering = asking || desk.sheet !== null;
  useEffect(() => {
    onCovered?.(covering);
    return () => onCovered?.(false);
  }, [covering, onCovered]);
  // Which of the control's commands is out, for its key's busy state.
  const [controlKind, setControlKind] = useState<"cancel" | "mode" | null>(null);
  // The last prompt or steer sent, as it went: Try again sends exactly this.
  const lastBody = useRef<{ kind: "prompt" | "steer"; text: string } | null>(null);
  // Read at a press: whether the link is up now.
  const down = useLatest(offline);

  // A first prompt the Mac did not take comes back into the field, ahead of anything typed,
  // whether it was refused before this screen opened or after.
  const restore = useCallback((words: string) => setText((current) => (current === "" ? words : `${words}\n${current}`)), []);
  // The Inbox's Reply focuses the field.
  const focusOnMount = useReplyFocus(session, field);
  const draft = useDraft(session);
  useEffect(() => {
    if (draft === undefined) return;
    const words = octetStore.getState().takeDraft(session);
    if (words !== "") restore(words);
  }, [draft, session, restore]);
  // The words not sent are kept as the session's draft, on this phone: they are there again after
  // leaving the conversation or closing the app, and go when they are sent (src/drafts.ts).
  const keptFor = useRef<string | null>(null);
  useEffect(() => {
    if (keptFor.current !== session) {
      keptFor.current = session; // what it opened with is kept already
      return;
    }
    keepDraft(session, text);
  }, [session, text]);
  // Opened before the saved drafts were read: an empty field takes this session's.
  useEffect(
    () =>
      subscribeDrafts(() => {
        const saved = draftOf(session);
        if (saved !== "") setText((current) => (current === "" ? saved : current));
      }),
    [session],
  );

  // ↑ brings back what was sent, into the field, and focuses it.
  const recalled = useCallback((words: string) => {
    setText(words);
    field.current?.focus();
  }, []);
  const { canUp, up, forget } = useRecall(session, text, recalled);

  const front = permission.front;
  const { deny: denyFront, allow: allowFront, canAnswer, armed, busy: answering } = permission.answer;
  // A return before the approval armed: the request it was for, so the note goes with it, and
  // once the arm passes.
  const [early, setEarly] = useState<string | null>(null);
  const tooEarly = early !== null && early === permission.look && !armed;
  // Once armed the note has done its work: it does not come back when the arm is lost and
  // regained (the link dropped), since nothing was sent in between.
  if (early !== null && armed) setEarly(null);
  const running = phase === "running";
  const steers = running && engine === "codex";
  const matches = slashMatches(text);
  const target = matches[0] ?? null;
  const deskNote = target === null && isSlash(text);
  // The words in the field as of the last commit or keystroke, for the callbacks that must not
  // change with every key: what they read is what the field holds, not what it held when they
  // were made. A keystroke sets it at once, so a press in the same tick sends what was typed.
  const shown = useRef(text);
  useLayoutEffect(() => {
    shown.current = text;
  });

  const onChange = useCallback(
    (next: string) => {
      shown.current = next;
      setText(next);
      failPrompt(null);
      failDesk(null);
    },
    [failPrompt, failDesk],
  );

  const sendText = useCallback(
    (kind: "prompt" | "steer", sent: string) => {
      lastBody.current = { kind, text: sent };
      runPrompt({ type: kind, session, text: sent }, () => {
        // Words typed while it was out are the user's: only an unchanged field is cleared.
        setText((current) => (current === sent ? "" : current));
        forget();
        octetStore.getState().remember(session, sent);
        // Whatever it said, the user has answered: the question goes until the Mac asks again.
        octetStore.getState().markAnswered(session);
      });
    },
    [runPrompt, session, forget],
  );
  // A deny ahead of a prompt is out: the prompt waits for its ack.
  const { denying, denyThenPrompt } = useDenyThenPrompt(permission, sendText, offline);
  const busy = prompt.busy || control.busy || desk.busy || denying || answering;
  const canSend = !offline && !busy && text.trim() !== "" && !deskNote;

  // ⇧tab and /mode: the control's command, which its key shows busy.
  const runMode = useCallback<Action["run"]>(
    (body, onAck) => {
      setControlKind("mode");
      return runControl(body, onAck);
    },
    [runControl],
  );
  const { current: currentMode, canCycle, cycle } = useModeCycle({ session, mode, modes, run: runMode, blocked: busy });
  // Offline, nothing goes (runSlash says so for /mode).
  const cycleKey = useCallback(() => void (down.current || cycle()), [cycle, down]);

  // The slash menu's commands wait while an approval does (the keys are its) and while a command
  // is out; the words clear only when the command ran.
  const slashOff = offline || busy || front !== null || asking;
  // The desk's commands clear the words when the Mac acks, if they are still what was run: a
  // refusal keeps them, with its words, and words typed meanwhile are the user's.
  const runSlash = useCallback(
    (cmd: SlashCommand["cmd"]) => {
      if (down.current || slashOff) return;
      switch (cmd) {
        case "/model":
        case "/mode":
          if (cmd === "/model" ? requestMenu(session) : cycle()) setText("");
          return;
        case "/new":
          setAsking(true); // nothing goes until the user says Start fresh
          return;
        case "/session":
        case "/export":
        case "/help": {
          const ran = shown.current;
          runDesk(DESK_COMMAND[cmd], () => setText((current) => (current === ran ? "" : current)));
          return;
        }
      }
    },
    [slashOff, session, cycle, runDesk, down],
  );
  const cancelFresh = useCallback(() => setAsking(false), []);
  const startFresh = useCallback(() => {
    setAsking(false);
    if (down.current) return;
    const ran = shown.current;
    runDesk("new", () => setText((current) => (current === ran ? "" : current)));
  }, [runDesk, down]);

  const submit = useCallback(() => {
    const sent = shown.current;
    if (down.current || busy || sent.trim() === "") return;
    const hit = slashMatches(sent)[0];
    if (hit) {
      runSlash(hit.cmd);
      return;
    }
    if (isSlash(sent)) return; // the desk's; the note says so
    // The bytes, then the frame they make: JSON escaping can grow a text within the limit past
    // what the hub takes. Checked before anything goes, so no approval is denied for a prompt
    // that can't follow it.
    if (tooLong(sent, front || !steers ? "prompt" : "steer", session)) {
      failPrompt({ text: TOO_LONG, retry: false });
      return;
    }
    if (front) {
      // Say what to do instead: the front approval is denied first, through its own guards. Too
      // soon after it came, nothing goes, and the note says why.
      if (!canAnswer) {
        if (!armed) setEarly(permission.look);
        return;
      }
      lightTap();
      void denyThenPrompt(sent, front.id);
      return;
    }
    lightTap();
    sendText(steers ? "steer" : "prompt", sent);
  }, [busy, runSlash, failPrompt, session, front, canAnswer, armed, permission.look, denyThenPrompt, sendText, steers, down]);

  const cancel = useCallback(() => {
    if (down.current || busy || !running) return;
    setControlKind("cancel");
    runControl({ type: "cancel", session });
  }, [busy, running, runControl, session, down]);

  // Try again: exactly the body that failed, never a deny, and not past an approval at the front.
  const retryOff = offline || busy || front !== null;
  const retry = useCallback(() => {
    const body = lastBody.current;
    if (down.current || retryOff || !body) return;
    lightTap();
    sendText(body.kind, body.text);
  }, [retryOff, sendText, down]);

  const canSlash = text === "";
  const slash = useCallback(() => {
    if (!canSlash) return;
    setText("/");
    field.current?.focus();
  }, [canSlash]);

  const onKeyPress = useCallback(
    (e: NativeSyntheticEvent<TextInputKeyPressEventData>) => {
      // A hardware keyboard's Tab completes the top match.
      if (e.nativeEvent.key === "Tab" && target) setText(target.cmd);
    },
    [target],
  );

  const allow = useCallback(() => void allowFront(), [allowFront]);
  const deny = useCallback(() => void denyFront(), [denyFront]);

  const floor =
    (matches.length > 0 ? MENU_LEAST : 0) + notesHeight + (keyboard ? fieldFloor : Math.max(lineHeight, fieldFloor)) + LINE_GAP + barHeight;
  useEffect(() => onFloor?.(floor), [floor, onFloor]);

  const values = useMemo(() => ({ "/model": model ?? "", "/mode": currentMode, "/session": shortId(session) }), [model, currentMode, session]);
  const failed = prompt.failed ?? control.failed ?? desk.failed;
  const looks = s.looks;
  return (
    <View testID="prompt-line" style={s.root}>
      <SlashMenu matches={matches} values={values} disabled={slashOff} onRun={runSlash} />
      <View testID="prompt-notes" onLayout={onNotesLayout}>
        {deskNote || failed || tooEarly ? (
          <View style={s.notes}>
            {deskNote ? <Text style={s.note}>{SLASH_NOTE}</Text> : null}
            {tooEarly ? (
              <Text accessibilityLiveRegion="polite" style={s.note}>
                {JUST_APPEARED}
              </Text>
            ) : null}
            {failed ? (
              <View style={s.failure} accessibilityLiveRegion="polite">
                <Text style={s.failureText}>{failed.text}</Text>
                {prompt.failed?.retry ? (
                  <Pressable
                    accessibilityRole="button"
                    accessibilityLabel="Try again"
                    accessibilityState={{ disabled: retryOff }}
                    disabled={retryOff}
                    onPress={retry}
                    style={[s.retry, retryOff && s.off]}
                  >
                    <Text style={s.retryText}>Try again</Text>
                  </Pressable>
                ) : null}
              </View>
            ) : null}
          </View>
        ) : null}
      </View>
      <View style={[front || running ? looks.waiting : looks.ready, lineFloor]} onLayout={onLineLayout}>
        <Text style={s.caret}>&gt;</Text>
        <TextInput
          ref={field}
          accessibilityLabel="Message"
          placeholder={placeholderFor({ approval: front !== null, running, question })}
          placeholderTextColor={theme.muted}
          value={text}
          onChangeText={onChange}
          onSubmitEditing={submit}
          onKeyPress={onKeyPress}
          autoFocus={focusOnMount}
          multiline
          scrollEnabled
          submitBehavior="submit"
          returnKeyType="send"
          style={inputStyle}
        />
      </View>
      {asking ? <FreshConfirm offline={offline} onStart={startFresh} onCancel={cancelFresh} /> : null}
      {desk.sheet ? <CommandSheet title={desk.sheet.title} text={desk.sheet.text} onClose={closeSheet} /> : null}
      <View testID="key-bar-slot" onLayout={onBarLayout}>
        <KeyBar
          approval={front !== null}
          offline={offline}
          running={running}
          canCancel={running && !busy}
          canMode={canCycle}
          canUp={canUp}
          canSlash={canSlash}
          canSend={canSend}
          sendLabel={sendLabelOf({ command: target?.cmd ?? null, steers, running })}
          canAnswer={canAnswer}
          canAllow={canAnswer && !permission.held}
          cancelBusy={control.busy && controlKind === "cancel"}
          modeBusy={control.busy && controlKind === "mode"}
          sendBusy={prompt.busy || denying}
          answerBusy={answering}
          bottom={bottom}
          keyboard={keyboard}
          onCancel={cancel}
          onMode={cycleKey}
          onUp={up}
          onSlash={slash}
          onSend={submit}
          onAllow={allow}
          onDeny={deny}
        />
      </View>
    </View>
  );
});
