// The prompt line's behaviours, as hooks: ⇧tab's mode cycle, ↑'s recall of what was sent, the
// Inbox's Reply focusing the field, and a deny of the front approval ahead of a prompt. The
// prompt line's own tests (components/PromptLine.test.tsx, KeyBar.test.tsx) drive them through
// the screen; these pin what the screen cannot reach.
import AsyncStorage from "@react-native-async-storage/async-storage";
import { act, renderHook } from "@testing-library/react-native";
import type { RefObject } from "react";
import type { TextInput } from "react-native";

import { Refusal } from "./client/HubClient";
import { useAction } from "./hooks/useAction";
import type { PendingApproval } from "./model/session";
import { saveSettings } from "./persist";
import { usePermission } from "./permission";
import { useDenyThenPrompt, useModeCycle, useRecall, useReplyFocus } from "./promptLine";
import type { Mode } from "./protocol";
import { octetStore } from "./store";
import { approval, rig, type Rig } from "./testing/controlsRig";
import { k } from "./testing/keys";
import { flush } from "./testing/ui";

beforeEach(async () => {
  await AsyncStorage.clear();
  await saveSettings({ faceId: false });
  octetStore.getState().reset();
});

describe("useModeCycle", () => {
  const ALL: readonly Mode[] = ["ask", "accept-edits", "auto", "full-access"];
  interface Props {
    session: string;
    mode: Mode;
    modes: readonly Mode[] | null;
    blocked: boolean;
  }
  /** The cycle on its own command, as the prompt line runs it: blocked while that command is out. */
  const mount = (r: Rig, props: Partial<Props> = {}) =>
    renderHook(
      (p: Props) => {
        const control = useAction(r.send);
        return useModeCycle({ session: p.session, mode: p.mode, modes: p.modes, run: control.run, blocked: p.blocked || control.busy });
      },
      { initialProps: { session: "s", mode: "ask", modes: ALL, blocked: false, ...props } },
    );

  it("steps on from the one it sent once the Mac acks, and from the session's mode once that moves", async () => {
    const r = rig();
    const { result, rerender } = await mount(r);
    await act(async () => void result.current.cycle());
    await act(async () => r.waiting[0]?.resolve());
    await rerender({ session: "s", mode: "ask", modes: ALL, blocked: false }); // acked, not moved yet
    await act(async () => void result.current.cycle());
    await act(async () => r.waiting[1]?.resolve());
    await rerender({ session: "s", mode: "full-access", modes: ALL, blocked: false });
    await act(async () => void result.current.cycle());
    expect(r.sent).toEqual([
      { type: "set_mode", session: "s", mode: "accept-edits" },
      { type: "set_mode", session: "s", mode: "auto" },
      { type: "set_mode", session: "s", mode: "ask" }, // on from full access
    ]);
  });

  it("tries the same step again when the Mac refused the change", async () => {
    const r = rig();
    const { result } = await mount(r);
    await act(async () => void result.current.cycle());
    await act(async () => r.waiting[0]?.reject(new Refusal("not_allowed", "Modes are the desk's")));
    expect(result.current.canCycle).toBe(true);
    await act(async () => void result.current.cycle());
    expect(r.sent.map((b) => b.type === "set_mode" && b.mode)).toEqual(["accept-edits", "accept-edits"]);
  });

  it("cycles only when nothing blocks it and the session offers another mode", async () => {
    const r = rig();
    const { result, rerender } = await mount(r, { modes: null });
    expect(result.current.canCycle).toBe(true);
    await rerender({ session: "s", mode: "ask", modes: ["ask", "full-access"], blocked: false });
    expect(result.current.canCycle).toBe(false);
    let sent = true;
    await act(async () => void (sent = result.current.cycle()));
    expect(sent).toBe(false);
    await rerender({ session: "s", mode: "ask", modes: ALL, blocked: true });
    expect(result.current.canCycle).toBe(false);
    await act(async () => void (sent = result.current.cycle()));
    expect(sent).toBe(false);
    expect(r.send).not.toHaveBeenCalled();
  });

  it("a second press while the change is out sends nothing more, even in the same tick", async () => {
    const r = rig();
    const { result } = await mount(r);
    const sent: boolean[] = [];
    await act(async () => {
      sent.push(result.current.cycle());
      sent.push(result.current.cycle());
    });
    expect(sent).toEqual([true, false]);
    expect(result.current.canCycle).toBe(false); // its own command is out
    await act(async () => void sent.push(result.current.cycle()));
    expect(sent).toEqual([true, false, false]);
    expect(r.send).toHaveBeenCalledTimes(1);
  });

  it("a session change while the change is out: it went to the session it was pressed for, and its ack still sets where the next step starts", async () => {
    const r = rig();
    const { result, rerender } = await mount(r);
    await act(async () => void result.current.cycle());
    await rerender({ session: "t", mode: "ask", modes: ALL, blocked: false });
    await act(async () => r.waiting[0]?.resolve());
    await act(async () => void result.current.cycle());
    expect(r.sent).toEqual([
      { type: "set_mode", session: "s", mode: "accept-edits" },
      { type: "set_mode", session: "t", mode: "auto" },
    ]);
  });
});

describe("useRecall", () => {
  it("recalls what was sent, newest first, and stops at the oldest", async () => {
    octetStore.getState().remember(k("s"), "one");
    octetStore.getState().remember(k("s"), "two");
    let text = "";
    const { result, rerender } = await renderHook(() => useRecall(k("s"), text, (t) => (text = t)));
    await act(async () => result.current.up());
    expect(text).toBe("two");
    expect(result.current.canUp).toBe(true);
    await act(async () => result.current.up());
    expect(text).toBe("one");
    await rerender({});
    expect(result.current.canUp).toBe(false); // the oldest
    await act(async () => result.current.up());
    expect(text).toBe("one");
  });

  it("offers ↑ on an empty field once something was sent, and never over the user's own words", async () => {
    let text = "";
    const set = jest.fn((t: string) => void (text = t));
    const { result, rerender } = await renderHook(() => useRecall(k("s"), text, set));
    expect(result.current.canUp).toBe(false); // nothing sent yet
    await act(async () => octetStore.getState().remember(k("s"), "one"));
    expect(result.current.canUp).toBe(true);
    text = "my own words";
    await rerender({});
    expect(result.current.canUp).toBe(false);
    await act(async () => result.current.up());
    expect(set).not.toHaveBeenCalled();
  });

  it("typing after a recall makes the words the user's; typing back the recalled text finds its place again", async () => {
    octetStore.getState().remember(k("s"), "one");
    octetStore.getState().remember(k("s"), "two");
    let text = "";
    const { result, rerender } = await renderHook(() => useRecall(k("s"), text, (t) => (text = t)));
    await act(async () => result.current.up());
    text = "two, and more";
    await rerender({});
    expect(result.current.canUp).toBe(false);
    text = "two";
    await rerender({});
    expect(result.current.canUp).toBe(true);
    await act(async () => result.current.up());
    expect(text).toBe("one");
  });

  it("forget drops the place: the recalled text is the user's own, and an empty field starts from the newest", async () => {
    octetStore.getState().remember(k("s"), "one");
    octetStore.getState().remember(k("s"), "two");
    let text = "";
    const { result, rerender } = await renderHook(() => useRecall(k("s"), text, (t) => (text = t)));
    await act(async () => result.current.up());
    await act(async () => result.current.forget());
    expect(result.current.canUp).toBe(false);
    text = "";
    await rerender({});
    await act(async () => result.current.up());
    expect(text).toBe("two");
  });

  it("reads the list the store keeps under the session's key, and follows the session", async () => {
    octetStore.getState().remember(k("s"), "for s");
    let text = "";
    const { result, rerender } = await renderHook(({ session }: { session: string }) => useRecall(session, text, (t) => (text = t)), {
      initialProps: { session: "s" }, // the hub's id, not the store's key
    });
    expect(result.current.canUp).toBe(false);
    await rerender({ session: k("s") });
    expect(result.current.canUp).toBe(true);
    await rerender({ session: k("t") });
    expect(result.current.canUp).toBe(false);
    await act(async () => result.current.up());
    expect(text).toBe("");
  });
});

describe("useReplyFocus", () => {
  const fieldOf = () => {
    const focus = jest.fn();
    const field = { current: { focus } as unknown as TextInput } as RefObject<TextInput | null>;
    return { field, focus };
  };

  it("focuses on mount for a Reply to this session, and spends it", async () => {
    octetStore.getState().setReplyTo(k("s"));
    const { field, focus } = fieldOf();
    const { result } = await renderHook(() => useReplyFocus(k("s"), field));
    expect(result.current).toBe(true); // the field's autoFocus
    expect(focus).toHaveBeenCalledTimes(1);
    expect(octetStore.getState().replyTo).toBeNull();
  });

  it("focuses once for each Reply, not again at a later draw", async () => {
    const { field, focus } = fieldOf();
    const { result, rerender } = await renderHook(() => useReplyFocus(k("s"), field));
    expect(result.current).toBe(false);
    await act(async () => octetStore.getState().setReplyTo(k("s")));
    await rerender({});
    expect(focus).toHaveBeenCalledTimes(1);
    await act(async () => octetStore.getState().setReplyTo(k("s")));
    expect(focus).toHaveBeenCalledTimes(2);
    expect(result.current).toBe(false); // what it was at mount
  });

  it("leaves another session's Reply alone, while it is here and as it goes", async () => {
    const { field, focus } = fieldOf();
    const { unmount } = await renderHook(() => useReplyFocus(k("s"), field));
    await act(async () => octetStore.getState().setReplyTo(k("t")));
    await unmount();
    expect(focus).not.toHaveBeenCalled();
    expect(octetStore.getState().replyTo).toBe(k("t"));
  });

  it("spends a Reply to its session that came as it went", async () => {
    const { field, focus } = fieldOf();
    const { unmount } = await renderHook(() => useReplyFocus(k("s"), field));
    await act(async () => {
      octetStore.getState().setReplyTo(k("s"));
      void unmount();
    });
    expect(focus).not.toHaveBeenCalled();
    expect(octetStore.getState().replyTo).toBeNull();
  });
});

describe("useDenyThenPrompt", () => {
  beforeEach(() => jest.useFakeTimers());
  afterEach(() => jest.useRealTimers());

  interface Props {
    approvals: PendingApproval[];
    offline: boolean;
  }
  /** The deny-then-prompt on the session's own approvals, armed. */
  async function mount(r: Rig, approvals: PendingApproval[]) {
    const sendText = jest.fn();
    const hook = await renderHook(
      (p: Props) => useDenyThenPrompt(usePermission("s", p.approvals, { send: r.send, offline: p.offline }), sendText, p.offline),
      { initialProps: { approvals, offline: false } },
    );
    await flush(400);
    return { ...hook, sendText };
  }

  it("denies the approval, then hands the text on as a prompt once the deny is acked; denying meanwhile", async () => {
    const r = rig();
    const { result, sendText } = await mount(r, [approval(3)]);
    expect(result.current.denying).toBe(false);
    let done: Promise<void> = Promise.resolve();
    await act(async () => void (done = result.current.denyThenPrompt("do it by hand", 3)));
    expect(r.sent).toEqual([{ type: "answer", session: "s", approval: 3, allow: false }]);
    expect(result.current.denying).toBe(true);
    expect(sendText).not.toHaveBeenCalled();
    await act(async () => r.waiting[0]?.resolve());
    await act(async () => done);
    expect(result.current.denying).toBe(false);
    expect(sendText.mock.calls).toEqual([["prompt", "do it by hand"]]);
  });

  it("a second press while the deny is out denies nothing more, even in the same tick", async () => {
    const r = rig();
    const { result, sendText } = await mount(r, [approval(3)]);
    await act(async () => {
      void result.current.denyThenPrompt("first", 3);
      void result.current.denyThenPrompt("second", 3);
    });
    expect(r.send).toHaveBeenCalledTimes(1);
    expect(result.current.denying).toBe(true); // the first is still out
    await act(async () => r.waiting[0]?.resolve());
    await flush(0);
    expect(sendText.mock.calls).toEqual([["prompt", "first"]]);
  });

  it("denies nothing when another approval is at the front by the time it runs", async () => {
    const r = rig();
    const { result, sendText } = await mount(r, [approval(4)]);
    await act(async () => result.current.denyThenPrompt("do it by hand", 3));
    expect(r.send).not.toHaveBeenCalled();
    expect(result.current.denying).toBe(false);
    expect(sendText).not.toHaveBeenCalled();
  });

  it("hands nothing on when the deny is refused, or the link drops while it is out", async () => {
    const r = rig();
    const { result, rerender, sendText } = await mount(r, [approval(3)]);
    await act(async () => void result.current.denyThenPrompt("refused", 3));
    await act(async () => r.waiting[0]?.reject(new Refusal("invalid", "That approval is already closed")));
    await flush(0);
    expect(result.current.denying).toBe(false);
    await flush(400);
    await act(async () => void result.current.denyThenPrompt("dropped", 3));
    await rerender({ approvals: [approval(3)], offline: true });
    await act(async () => r.waiting[1]?.resolve());
    await flush(0);
    expect(r.sent).toHaveLength(2);
    expect(sendText).not.toHaveBeenCalled();
  });

  it("hands nothing on when another approval waits once the deny is acked", async () => {
    const r = rig();
    const { result, rerender, sendText } = await mount(r, [approval(3)]);
    await act(async () => void result.current.denyThenPrompt("do it by hand", 3));
    await rerender({ approvals: [approval(3), approval(5)], offline: false });
    await act(async () => r.waiting[0]?.resolve());
    await flush(0);
    expect(sendText).not.toHaveBeenCalled();
  });

  it("gone while the deny is out, hands nothing on and sets nothing", async () => {
    const error = jest.spyOn(console, "error").mockImplementation(() => undefined);
    const r = rig();
    const { result, unmount, sendText } = await mount(r, [approval(3)]);
    let done: Promise<void> = Promise.resolve();
    await act(async () => void (done = result.current.denyThenPrompt("do it by hand", 3)));
    await unmount();
    await act(async () => r.waiting[0]?.resolve());
    await act(async () => done);
    expect(sendText).not.toHaveBeenCalled();
    expect(error).not.toHaveBeenCalled();
    error.mockRestore();
  });
});
