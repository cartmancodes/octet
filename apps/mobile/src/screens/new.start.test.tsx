// Route: app/new.tsx
// New session: the screen, its chips (the Mac, the folder and the rest), Start, and full access.
import { act, fireEvent, screen } from "@testing-library/react-native";
import * as LocalAuthentication from "expo-local-authentication";
import { router } from "expo-router";
import { Platform, StyleSheet } from "react-native";

import NewSession from "../../app/new";
import Recent from "../../app/recent";
import Session from "../../app/session/[id]";
import { hear, launch, pairedStorage, type Rig } from "../testing/screenRig";
import type { CatalogInfo, RecentInfo, RefusalCode } from "../protocol";
import { FIRST_WAITING, FIRST_WAIT_MS } from "../firstPrompt";
import { NO_LINK_MODELS, NO_MODELS } from "../recent";
import { STARTED_TOAST } from "../start";
import { octetStore } from "../store";
import { hideToast, toastStore } from "../toast";
import { dark, light } from "../theme";
import { applyM, k, sessionPath } from "../testing/keys";
import { info } from "../testing/builders";
import { ack as replyAck, lastReq, refuse as replyRefusal, requests } from "../testing/replies";
import { LARGEST_TEXT, flush, keyboardBehavior, setTextScale } from "../testing/ui";

const auth = LocalAuthentication as jest.Mocked<typeof LocalAuthentication>;

beforeEach(async () => {
  await pairedStorage();
  auth.authenticateAsync.mockClear();
});
afterEach(() => {
  hideToast();
  jest.restoreAllMocks();
});

const starts = (rig: Rig) => requests(rig.sockets.last, "start");
const prompts = (rig: Rig) => requests(rig.sockets.last, "prompt");

const catalog = (models: CatalogInfo["models"]): CatalogInfo => ({
  modes: ["ask", "accept-edits", "auto", "full-access"],
  current_mode: "ask",
  models,
  current: null,
});
const MODELS: CatalogInfo["models"] = [
  { engine: "claude", selection: "sonnet", name: "Sonnet", id: "claude-sonnet-5" },
  { engine: "claude", selection: "opus", name: "Opus", id: "claude-opus-5" },
  { engine: "codex", selection: "gpt", name: "GPT", id: "gpt-6" },
];
const hearCatalog = async (rig: Rig, models = MODELS) => {
  await act(async () => {
    applyM(octetStore, [{ v: 1, type: "catalog", session: "live", catalog: catalog(models) }]);
    rig.clock.advance(50);
  });
  await flush();
};

/** The Mac says which models a new session may use, as it does after its first list. */
const hearModels = async (rig: Rig, models: unknown[] = MODELS) => {
  await act(async () => {
    rig.sockets.last.receive({ type: "models", models });
    rig.clock.advance(50);
  });
  await flush();
};

/** Sessions first, then New session on top of it, as the user gets there. */
async function open(list = [info("live")]) {
  const rig = await launch("/", { new: NewSession, recent: Recent, "session/[id]": Session }, list);
  await act(async () => router.push("/new"));
  await flush();
  return rig;
}
async function answerRecent(rig: Rig, items: RecentInfo[]) {
  await act(async () => {
    rig.sockets.last.receive({ type: "recent", req: lastReq(rig.sockets.last, "recent"), items });
    rig.clock.advance(50);
  });
  await flush();
}
async function ack(rig: Rig, type: string, message: string) {
  await act(async () => replyAck(rig.sockets.last, type, message));
}
async function refuse(rig: Rig, type: string, reason: string, code: RefusalCode) {
  await act(async () => replyRefusal(rig.sockets.last, type, reason, code));
}
const button = (name: string | RegExp) => screen.queryByRole("button", { name });
const press = async (name: string | RegExp) => {
  await fireEvent.press(screen.getByRole("button", { name }));
  await flush();
};
const field = () => screen.getByLabelText("What should the agent do?");
const write = async (text: string) => {
  await fireEvent.changeText(field(), text);
  await flush();
};
const chip = (name: RegExp) => screen.getByRole("button", { name });
const start = () => press("Start session");
const typed = () => screen.queryByLabelText("Type full access to confirm");
const FULL = /^Mode /;

describe("New session", () => {
  describe("the screen", () => {
    it("has Cancel, a title, Start, a field and five chips, and no drawer", async () => {
      await open();
      expect(screen.getByText("New session")).toBeTruthy();
      expect(button("Cancel")).toBeTruthy();
      expect(button("Start session")).toBeTruthy();
      expect(field().props.multiline).toBe(true);
      expect(field().props.placeholder).toBe("What should the agent do?");
      expect(chip(/^Mac/)).toBeTruthy();
      expect(chip(/^Folder/)).toBeTruthy();
      expect(chip(/^Engine/)).toBeTruthy();
      expect(chip(/^Model/)).toBeTruthy();
      expect(chip(/^Mode /)).toBeTruthy();
      expect(screen.queryByTestId("drawer")).toBeNull();
    });

    it("sizes every pressable to 44 pt and puts the hub's strings in Text", async () => {
      await open();
      for (const b of [button("Cancel"), button("Start session"), chip(/^Mac/), chip(/^Folder/), chip(/^Engine/), chip(/^Model/), chip(/^Mode /)]) {
        const s = StyleSheet.flatten(b?.props.style);
        expect(Number(s.minHeight ?? s.height)).toBeGreaterThanOrEqual(44);
      }
    });

    it("at a large text size puts the title on a line of its own over Cancel and Start, and scrolls what is under them", async () => {
      await open();
      const look = (node: unknown) => StyleSheet.flatten((node as { props: { style?: unknown } }).props.style as never) as Record<string, unknown>;
      const header = () => screen.getByText("New session").parent as never;
      expect(look(header()).height).toBeUndefined();
      expect(look(header())).toMatchObject({ minHeight: 48, flexDirection: "row" });
      // The field, the chips and Resume scroll once they are taller than the room over the
      // keyboard; at the default size they fit, and the field fills what the rest leave.
      const scroll = screen.getByTestId("new-scroll");
      expect(scroll.props.keyboardShouldPersistTaps).toBe("handled");
      expect(look({ props: { style: scroll.props.contentContainerStyle } }).flexGrow).toBe(1);
      expect(look(field())).toMatchObject({ flex: 1, minHeight: expect.any(Number) });
      await setTextScale(LARGEST_TEXT);
      // The title first, whole width; Cancel and Start under it, wrapping if they must.
      expect(look(header())).toMatchObject({ flexWrap: "wrap", alignContent: "center" });
      expect(look(screen.getByText("New session"))).toMatchObject({ width: "100%", textAlign: "center" });
      const order = (header() as { children: { props: { accessibilityLabel?: string; children?: unknown } }[] }).children.map(
        (c) => c.props.accessibilityLabel ?? c.props.children,
      );
      expect(order).toEqual(["New session", "Cancel", "Start session"]);
    });

    it("pads itself over the keyboard on Android too, whose edge-to-edge window does not shrink for it", async () => {
      jest.replaceProperty(Platform, "OS", "android");
      expect(await keyboardBehavior(open)).toBe("padding");
    });

    it("Cancel goes back", async () => {
      const rig = await open();
      await press("Cancel");
      expect(rig.view.getPathname()).toBe("/");
    });

    it("Start is accent with text and muted without", async () => {
      await open();
      const color = () => {
        const label = screen.getByText("Start ↑");
        return StyleSheet.flatten(label.props.style).color;
      };
      expect([dark.muted, light.muted]).toContain(color());
      await write("fix the build");
      expect([dark.accent, light.accent]).toContain(color());
    });

    it("a muted Resume row opens the resume list", async () => {
      const rig = await open();
      await press("Resume a past session");
      expect(rig.view.getPathname()).toBe("/recent");
    });

    it("Resume takes New's place: back from the resumed session returns to the Inbox", async () => {
      const rig = await open();
      await press("Resume a past session");
      expect(rig.view.getPathname()).toBe("/recent");
      await answerRecent(rig, [{ engine: "claude", session: "s-1", workspace: "/Users/me/Projects/octet", title: "one", started: 1 }]);
      await press(/^Resume one/);
      await ack(rig, "start", "Starting octet-a1b2c3 in /Users/me/Projects/octet");
      await hear(rig, [info("live"), info("new-id", { tmux: "octet-a1b2c3", from_phone: true })]);
      await flush();
      expect(rig.view.getPathname()).toBe(`/session/${k("new-id")}`);
      await act(async () => router.back());
      expect(rig.view.getPathname()).toBe("/");
    });
  });

  describe("the chips", () => {
    it("the Mac chip names the Mac, and a tap says where sessions start", async () => {
      await open();
      expect(chip(/^Mac/).props.accessibilityLabel).toBe("Mac mac");
      await fireEvent.press(chip(/^Mac/));
      expect(screen.getByText("Sessions start on mac.")).toBeTruthy();
    });

    it("the folder chip cycles the offered workspaces, by folder name", async () => {
      const rig = await open([info("live"), info("beta"), info("zeta")]);
      expect(chip(/^Folder/).props.accessibilityLabel).toBe("Folder beta");
      await press(/^Folder/);
      expect(chip(/^Folder/).props.accessibilityLabel).toBe("Folder live");
      await press(/^Folder/);
      await press(/^Folder/);
      expect(chip(/^Folder/).props.accessibilityLabel).toBe("Folder beta");
      await press(/^Folder/);
      await write("go");
      await start();
      expect(starts(rig)[0]).toMatchObject({ workspace: "/Users/me/Projects/live" });
    });

    it("offers the recent items' workspaces too, once each", async () => {
      const rig = await open([info("live")]);
      const items: RecentInfo[] = [
        { engine: "claude", workspace: "/Users/me/Projects/zeta", session: "s1", title: "t", started: 1 },
        { engine: "claude", workspace: "/Users/me/Projects/live", session: "s2", title: "t", started: 1 },
      ];
      await act(async () => {
        rig.sockets.last.receive({ type: "recent", req: lastReq(rig.sockets.last, "recent"), items });
        rig.clock.advance(50);
      });
      await flush();
      await press(/^Folder/);
      expect(chip(/^Folder/).props.accessibilityLabel).toBe("Folder zeta");
      await press(/^Folder/);
      expect(chip(/^Folder/).props.accessibilityLabel).toBe("Folder live");
    });

    it("offers the workspaces the Mac allows (hub.json's), though no session ran there yet", async () => {
      const rig = await open([info("live")]);
      await act(async () => {
        rig.sockets.last.receive({
          type: "recent",
          req: lastReq(rig.sockets.last, "recent"),
          items: [],
          workspaces: ["/Users/me/Projects/live", "/Users/me/ws/new", 7, "", "/bad\u0000path"],
        });
        rig.clock.advance(50);
      });
      await flush();
      expect(chip(/^Folder/).props.accessibilityLabel).toBe("Folder live");
      await press(/^Folder/);
      expect(chip(/^Folder/).props.accessibilityLabel).toBe("Folder new");
      await press(/^Folder/);
      expect(chip(/^Folder/).props.accessibilityLabel).toBe("Folder live"); // each once, nothing else
      await press(/^Folder/);
      await write("go");
      await start();
      expect(starts(rig)[0]).toMatchObject({ workspace: "/Users/me/ws/new" });
    });

    it("a Mac that names no workspaces in its answer (an older hub) offers the sessions' as before", async () => {
      const rig = await open([info("live")]);
      await answerRecent(rig, [{ engine: "claude", workspace: "/Users/me/Projects/zeta", session: "s", title: "t", started: 1 }]);
      await press(/^Folder/);
      await press(/^Folder/);
      expect(chip(/^Folder/).props.accessibilityLabel).toBe("Folder live");
    });

    it("with no workspace known the folder chip says so and Start explains", async () => {
      const rig = await open([]);
      await answerRecent(rig, []);
      expect(chip(/^Folder/).props.accessibilityLabel).toBe("Folder none");
      await write("go");
      await start();
      expect(screen.getByText("Start a session on the Mac first, or add a workspace to hub.json.")).toBeTruthy();
      expect(starts(rig)).toHaveLength(0);
    });

    it("before the Mac's folders arrive the chip says loading, and Start says so rather than none", async () => {
      const rig = await open([]);
      expect(chip(/^Folder/).props.accessibilityLabel).toBe("Folder loading…");
      expect(screen.getByText("loading…")).toBeTruthy();
      await write("go");
      await start();
      expect(screen.getByText("Loading the Mac's folders…")).toBeTruthy();
      expect(screen.queryByText(/hub\.json/)).toBeNull();
      expect(starts(rig)).toHaveLength(0);
      await answerRecent(rig, [{ engine: "claude", workspace: "/Users/me/Projects/zeta", session: "s", title: "t", started: 1 }]);
      expect(chip(/^Folder/).props.accessibilityLabel).toBe("Folder zeta");
    });

    it("a failed folder request ends the loading: the live sessions' folders stand", async () => {
      const rig = await open([]);
      await refuse(rig, "recent", "Too many requests", "rate_limited");
      await flush();
      expect(chip(/^Folder/).props.accessibilityLabel).toBe("Folder none");
    });

    it("the engine chip cycles the engines, each at its default model", async () => {
      const rig = await open();
      expect(chip(/^Engine/).props.accessibilityLabel).toBe("Engine claude");
      expect(chip(/^Model/).props.accessibilityLabel).toBe("Model default model");
      await hearCatalog(rig);
      expect(chip(/^Model/).props.accessibilityLabel).toBe("Model default model"); // the engine's own default comes first
      await press(/^Engine/);
      expect(chip(/^Engine/).props.accessibilityLabel).toBe("Engine codex");
      expect(chip(/^Model/).props.accessibilityLabel).toBe("Model default model");
      await write("go");
      await start();
      expect(starts(rig)[0]).toMatchObject({ engine: "codex" });
      expect(starts(rig)[0]).not.toHaveProperty("model");
      await press(/^Engine/); // locked: ignored while a start is out
    });

    it("the model chip cycles the engine's default and then the catalog's models of that engine, and Start sends it", async () => {
      const rig = await open();
      await hearCatalog(rig, [{ engine: "claude", selection: "default", name: "Default (recommended)", id: "claude-opus-5" }, ...MODELS]);
      const label = () => chip(/^Model/).props.accessibilityLabel;
      const seen = [label()];
      for (let i = 0; i < 3; i++) {
        await press(/^Model/);
        seen.push(label());
      }
      // "default" is the engine's default again: offered once, first.
      expect(seen).toEqual(["Model default model", "Model Sonnet", "Model Opus", "Model default model"]);
      await press(/^Model/);
      await press(/^Model/); // Opus
      await write("go");
      await start();
      expect(starts(rig)[0]).toMatchObject({ engine: "claude", model: "opus" });
    });

    it("a change of engine takes the model back to the default", async () => {
      const rig = await open();
      await hearCatalog(rig);
      await press(/^Model/); // Sonnet
      await press(/^Engine/); // codex
      await press(/^Engine/); // opencode …
      while (chip(/^Engine/).props.accessibilityLabel !== "Engine claude") await press(/^Engine/);
      expect(chip(/^Model/).props.accessibilityLabel).toBe("Model default model");
      await press(/^Engine/); // codex
      await press(/^Model/);
      expect(chip(/^Model/).props.accessibilityLabel).toBe("Model GPT");
      await write("go");
      await start();
      expect(starts(rig)[0]).toMatchObject({ engine: "codex", model: "gpt" });
    });

    it("offers the models the Mac sent after a relaunch, with no conversation opened and no session running", async () => {
      const rig = await open([]);
      await answerRecent(rig, [{ engine: "claude", workspace: "/w/app", session: "s", title: "t", started: 1 }]);
      await hearModels(rig);
      await press(/^Model/);
      expect(chip(/^Model/).props.accessibilityLabel).toBe("Model Sonnet");
      await press(/^Engine/); // codex, which has no session either
      await press(/^Model/);
      expect(chip(/^Model/).props.accessibilityLabel).toBe("Model GPT");
      await write("go");
      await start();
      expect(starts(rig)[0]).toMatchObject({ engine: "codex", model: "gpt" });
    });

    it("offers what the Mac sent last: a model that has gone is the default again, and an old catalog adds none", async () => {
      const rig = await open();
      await hearCatalog(rig, [{ engine: "claude", selection: "retired", name: "Retired", id: "" }]);
      await hearModels(rig);
      await press(/^Model/); // Sonnet
      await hearModels(rig, [{ engine: "claude", selection: "opus", name: "Opus", id: "" }]);
      const label = () => chip(/^Model/).props.accessibilityLabel;
      const seen = [label()];
      for (let i = 0; i < 2; i++) {
        await press(/^Model/);
        seen.push(label());
      }
      expect(seen).toEqual(["Model default model", "Model Opus", "Model default model"]);
    });

    it("reads the Mac's models as untrusted", async () => {
      const rig = await open();
      await hearModels(rig, [null, 7, {}, { engine: "nobody", selection: "x", name: "X", id: "" }, { engine: "claude", selection: 5 }, { engine: "claude", selection: "ok", name: "Bad\u202ename" }]);
      await press(/^Model/);
      expect(chip(/^Model/).props.accessibilityLabel).toBe("Model Badname");
      await press(/^Model/);
      expect(chip(/^Model/).props.accessibilityLabel).toBe("Model default model");
    });

    describe("with no models to choose from, the model chip stays on the default and says", () => {
      const said = async () => {
        await press(/^Model/);
        expect(chip(/^Model/).props.accessibilityLabel).toBe("Model default model");
        return toastStore.getState().toast?.text;
      };
      it("that the Mac has sent none, when it sent nothing (an older hub)", async () => {
        await open();
        expect(await said()).toBe(NO_MODELS);
      });
      it("the same when its list has none of the engine, though sessions run", async () => {
        const rig = await open();
        await hearModels(rig, [{ engine: "codex", selection: "gpt", name: "GPT", id: "" }]);
        expect(await said()).toBe(NO_MODELS);
      });
      it("the same when its only one is the engine's own default", async () => {
        const rig = await open();
        await hearModels(rig, [{ engine: "claude", selection: "default", name: "Default", id: "" }]);
        expect(await said()).toBe(NO_MODELS);
      });
      it("that the phone is not connected, while it is not", async () => {
        const rig = await open();
        await act(async () => rig.sockets.last.onclose?.(1006));
        await flush();
        expect(await said()).toBe(NO_LINK_MODELS);
      });
    });

    it("sends no model when the catalog has none for the engine", async () => {
      const rig = await open();
      await write("go");
      await start();
      expect(starts(rig)[0]).not.toHaveProperty("model");
      expect(starts(rig)[0]).toMatchObject({ type: "start", engine: "claude", workspace: "/Users/me/Projects/live" });
      expect(starts(rig)[0]).not.toHaveProperty("confirm");
    });

    it("the mode chip starts at default mode and a default Start sends no mode", async () => {
      const rig = await open();
      expect(chip(/^Mode /).props.accessibilityLabel).toBe("Mode default mode");
      await write("go");
      await start();
      expect(starts(rig)[0]).not.toHaveProperty("mode");
      expect(starts(rig)[0]).not.toHaveProperty("confirm");
    });

    it("the mode chip cycles default, ask, accept-edits, auto and back, and Start sends it", async () => {
      const rig = await open();
      const label = () => chip(/^Mode /).props.accessibilityLabel;
      const seen = [label()];
      for (let i = 0; i < 4; i++) {
        await press(/^Mode /);
        seen.push(label());
      }
      expect(seen).toEqual(["Mode default mode", "Mode ask", "Mode accept-edits", "Mode auto", "Mode default mode"]);
      await press(/^Mode /); // ask
      await press(/^Mode /); // accept-edits
      await write("go");
      await start();
      expect(starts(rig)[0]).toMatchObject({ mode: "accept-edits" });
      expect(starts(rig)[0]).not.toHaveProperty("confirm");
    });

    it("a tap never reaches full access, however many cycle", async () => {
      const rig = await open();
      for (let i = 0; i < 9; i++) {
        await press(/^Mode /);
        expect(chip(/^Mode /).props.accessibilityLabel).not.toBe("Mode full access");
      }
      await write("go");
      await start();
      expect(starts(rig)[0]?.mode).not.toBe("full-access");
      expect(auth.authenticateAsync).not.toHaveBeenCalled();
    });
  });

  describe("Start", () => {
    it("with empty text says so and sends nothing", async () => {
      const rig = await open();
      await start();
      expect(screen.getByText("Write a prompt first.")).toBeTruthy();
      expect(starts(rig)).toHaveLength(0);
      await write("   \n ");
      await start();
      expect(starts(rig)).toHaveLength(0);
    });

    it("sends the start, then the prompt when the session appears, and opens the conversation", async () => {
      const rig = await open();
      await write("fix the build");
      await start();
      expect(starts(rig)).toHaveLength(1);
      expect(prompts(rig)).toHaveLength(0); // not before the session exists
      await ack(rig, "start", "Starting octet-0a1b2c in /Users/me/Projects/live");
      expect(screen.getByText("Starting octet-0a1b2c — it will appear in the Inbox")).toBeTruthy();
      expect(prompts(rig)).toHaveLength(0);
      await hear(rig, [info("live"), info("other", { tmux: "octet-ffffff" })]); // not the one waited for
      expect(prompts(rig)).toHaveLength(0);
      expect(rig.view.getPathname()).toBe("/new");
      await hear(rig, [info("live"), info("fresh", { tmux: "octet-0a1b2c", from_phone: true })]);
      await flush();
      expect(prompts(rig)).toEqual([expect.objectContaining({ type: "prompt", session: "fresh", text: "fix the build" })]);
      expect(rig.view.getPathname()).toBe(`/session/${k("fresh")}`);
      // replaced, not pushed: back does not land on New session
      await act(async () => router.back());
      expect(rig.view.getPathname()).toBe("/");
    });

    it("sends the prompt once, however often the list changes", async () => {
      const rig = await open();
      await write("once");
      await start();
      await ack(rig, "start", "Starting octet-0a1b2c in /w");
      await hear(rig, [info("live"), info("fresh", { tmux: "octet-0a1b2c" })]);
      await flush();
      await hear(rig, [info("live"), info("fresh", { tmux: "octet-0a1b2c", phase: "running" })]);
      await flush();
      expect(prompts(rig)).toHaveLength(1);
    });

    it("opens the session at once if it is already listed when the ack comes", async () => {
      const rig = await open();
      await write("hi");
      await start();
      await hear(rig, [info("live"), info("early", { tmux: "octet-0a1b2c" })]);
      await ack(rig, "start", "Starting octet-0a1b2c in /w");
      await flush();
      expect(prompts(rig)).toEqual([expect.objectContaining({ session: "early", text: "hi" })]);
      expect(rig.view.getPathname()).toBe(`/session/${k("early")}`);
    });

    it("still opens the conversation when the prompt is refused, and shows the hub's words", async () => {
      const rig = await open();
      await write("hello");
      await start();
      await ack(rig, "start", "Starting octet-0a1b2c in /w");
      await hear(rig, [info("live"), info("fresh", { tmux: "octet-0a1b2c" })]);
      await flush();
      expect(rig.view.getPathname()).toBe(`/session/${k("fresh")}`);
      await refuse(rig, "prompt", "That session is busy", "busy");
      expect(screen.getByText("That session is busy. Your text is in the prompt.")).toBeTruthy();
      expect(rig.view.getPathname()).toBe(`/session/${k("fresh")}`);
    });

    it("a refused first prompt keeps the text as that session's draft, in its composer", async () => {
      const rig = await open();
      await write("hello there");
      await start();
      await ack(rig, "start", "Starting octet-0a1b2c in /w");
      await hear(rig, [info("live"), info("fresh", { tmux: "octet-0a1b2c" })]);
      await flush();
      expect(rig.view.getPathname()).toBe(`/session/${k("fresh")}`);
      await refuse(rig, "prompt", "That session is busy", "busy");
      expect(screen.getByText("That session is busy. Your text is in the prompt.")).toBeTruthy();
      expect(screen.getByLabelText("Message").props.value).toBe("hello there");
    });

    it("a draft waiting for a conversation fills its composer when it opens", async () => {
      const rig = await open();
      octetStore.getState().setDraft(k("fresh"), "kept words");
      await act(async () => router.push(sessionPath("fresh")));
      await hear(rig, [info("live"), info("fresh")]);
      await flush();
      expect(screen.getByLabelText("Message").props.value).toBe("kept words");
      expect(octetStore.getState().drafts.has(k("fresh"))).toBe(false); // taken
    });

    it("shows a refused start as a toast with the hub's words, and allows another try", async () => {
      const rig = await open();
      await write("go");
      await start();
      await refuse(rig, "start", "Only 3 sessions at a time", "busy");
      expect(screen.getByText("Only 3 sessions at a time")).toBeTruthy();
      expect(prompts(rig)).toHaveLength(0);
      expect(field().props.value).toBe("go"); // the draft stays
      await start();
      expect(starts(rig)).toHaveLength(2);
    });

    it("says a lost start may have reached the Mac", async () => {
      const rig = await open();
      await write("go");
      await start();
      await act(async () => rig.clock.advance(46_000));
      expect(screen.getByText("Not sure this reached the Mac. Check the session before sending again.")).toBeTruthy();
      // never resent for the user
      expect(rig.sockets.all.flatMap((sock) => sock.commandsOf("start"))).toHaveLength(1);
    });

    it("allows one start at a time: Start is off while it is out and while the session is awaited", async () => {
      const rig = await open();
      await write("go");
      await start();
      expect(button("Start session")?.props.accessibilityState.disabled).toBe(true);
      await fireEvent.press(screen.getByRole("button", { name: "Start session" }));
      expect(starts(rig)).toHaveLength(1);
      await ack(rig, "start", "Starting octet-0a1b2c in /w");
      expect(button("Start session")?.props.accessibilityState.disabled).toBe(true);
      await act(async () => void jest.advanceTimersByTime(31_000));
      expect(screen.getByText("octet-0a1b2c hasn't appeared yet. Check tmux on the Mac.")).toBeTruthy();
      expect(button("Start session")?.props.accessibilityState.disabled).toBe(false);
      // it still opens if it comes later
      await hear(rig, [info("late", { tmux: "octet-0a1b2c" })]);
      await flush();
      expect(prompts(rig)).toEqual([expect.objectContaining({ session: "late", text: "go" })]);
      expect(rig.view.getPathname()).toBe(`/session/${k("late")}`);
    });

    it("two presses in one frame send one start", async () => {
      const rig = await open();
      await write("go");
      const button = screen.getByRole("button", { name: "Start session" });
      // both presses reach the handler before React renders in between
      const click = button.props.onClick as (event: object) => void;
      const onPress = () => click({ stopPropagation() {}, nativeEvent: {} });
      await act(async () => {
        onPress();
        onPress();
      });
      await flush();
      expect(starts(rig)).toHaveLength(1);
    });

    it("an ack that names no session keeps Start locked for 10 s while the notice shows", async () => {
      const rig = await open();
      await write("go");
      await start();
      await ack(rig, "start", "ok");
      expect(screen.getByText("Started — it will appear in the Inbox")).toBeTruthy();
      expect(button("Start session")?.props.accessibilityState.disabled).toBe(true);
      await act(async () => void jest.advanceTimersByTime(9_000));
      expect(button("Start session")?.props.accessibilityState.disabled).toBe(true);
      await act(async () => void jest.advanceTimersByTime(2_000));
      expect(button("Start session")?.props.accessibilityState.disabled).toBe(false);
      expect(screen.getByText("Started — it will appear in the Inbox")).toBeTruthy();
    });

    it("tells the user it started when the hub's words name no session, and sends no prompt", async () => {
      const rig = await open();
      await write("go");
      await start();
      await ack(rig, "start", "ok");
      expect(screen.getByText("Started — it will appear in the Inbox")).toBeTruthy();
      await hear(rig, [info("live"), info("x")]);
      expect(prompts(rig)).toHaveLength(0);
    });

    it("leaving the screen cancels the watch: no prompt, no navigation", async () => {
      const rig = await open();
      await write("go");
      await start();
      await ack(rig, "start", "Starting octet-0a1b2c in /w");
      await press("Cancel");
      await hear(rig, [info("live"), info("later", { tmux: "octet-0a1b2c" })]);
      await act(async () => void jest.advanceTimersByTime(60_000));
      expect(prompts(rig)).toHaveLength(0);
      expect(rig.view.getPathname()).toBe("/");
    });

    it("a session listed while another screen covers New leaves that screen: a toast offers it", async () => {
      const rig = await open();
      await write("go");
      await start();
      await ack(rig, "start", "Starting octet-0a1b2c in /w");
      // A toast's View (or a notification) opens another conversation over New meanwhile.
      await act(async () => router.push(sessionPath("live") as never));
      await flush();
      await hear(rig, [info("live"), info("fresh", { tmux: "octet-0a1b2c", from_phone: true })]);
      await flush();
      expect(prompts(rig)).toEqual([expect.objectContaining({ session: "fresh", text: "go" })]);
      expect(rig.view.getPathname()).toBe(`/session/${k("live")}`); // not replaced under the user
      expect(toastStore.getState().toast?.text).toBe(STARTED_TOAST);
      await press("View");
      expect(rig.view.getPathname()).toBe(`/session/${k("fresh")}`);
    });

    it("back on a New that was covered, its start is done: no 'hasn't appeared', no text, Start ready", async () => {
      const rig = await open();
      await write("go");
      await start();
      await ack(rig, "start", "Starting octet-0a1b2c in /w");
      await act(async () => router.push(sessionPath("live") as never));
      await flush();
      await hear(rig, [info("live"), info("fresh", { tmux: "octet-0a1b2c", from_phone: true })]);
      await flush();
      await act(async () => void jest.advanceTimersByTime(60_000)); // past APPEAR_MS
      await act(async () => router.back());
      await flush();
      expect(rig.view.getPathname()).toBe("/new");
      expect(screen.queryByText(/hasn't appeared yet/)).toBeNull();
      expect(field().props.value).toBe("");
      await write("again");
      await start();
      expect(starts(rig)).toHaveLength(2); // not locked by the old launch
      expect(prompts(rig)).toHaveLength(1); // and nothing sent twice
    });

    it("a covered New whose first prompt is refused says so in the toast, and View still opens it", async () => {
      const rig = await open();
      await write("go");
      await start();
      await ack(rig, "start", "Starting octet-0a1b2c in /w");
      await act(async () => router.push(sessionPath("live") as never));
      await flush();
      await hear(rig, [info("live"), info("fresh", { tmux: "octet-0a1b2c", from_phone: true })]);
      await flush();
      await refuse(rig, "prompt", "The session is busy", "busy");
      await flush();
      expect(toastStore.getState().toast?.text).toBe("The session is busy. Your text is in the prompt.");
      await press("View");
      expect(rig.view.getPathname()).toBe(`/session/${k("fresh")}`);
    });

    describe("a session still connecting", () => {
      const fresh = (phase: "connecting" | "idle" | "running" | "stopped") => [info("live"), info("fresh", { tmux: "octet-0a1b2c", phase })];
      const begin = async (text: string) => {
        const rig = await open();
        await write(text);
        await start();
        await ack(rig, "start", "Starting octet-0a1b2c in /w");
        await hear(rig, fresh("connecting"));
        await flush();
        return rig;
      };

      it("the first prompt waits, the conversation says so, and it goes once the session can take a turn", async () => {
        const rig = await begin("fix the build");
        expect(rig.view.getPathname()).toBe(`/session/${k("fresh")}`);
        expect(prompts(rig)).toHaveLength(0); // the desk would refuse it now
        expect(screen.getByText(FIRST_WAITING)).toBeTruthy();
        await act(async () => void jest.advanceTimersByTime(8_000));
        expect(prompts(rig)).toHaveLength(0);
        await hear(rig, fresh("idle"));
        await flush();
        expect(prompts(rig)).toEqual([expect.objectContaining({ type: "prompt", session: "fresh", text: "fix the build" })]);
        expect(screen.queryByText(FIRST_WAITING)).toBeNull();
        expect(screen.getByLabelText("Message").props.value).toBe("");
        // Nothing goes twice, however the phase moves after.
        await hear(rig, fresh("running"));
        await hear(rig, fresh("idle"));
        await act(async () => void jest.advanceTimersByTime(120_000));
        expect(prompts(rig)).toHaveLength(1);
      });

      it("the session's own state frame saying idle is enough", async () => {
        const rig = await begin("go");
        await act(async () => {
          applyM(octetStore, [{ v: 1, type: "state", session: "fresh", state: { phase: "idle", queue: [], queued: 0, now: "Idle", mode: "ask", approvals: [] } }]);
          rig.clock.advance(50);
        });
        await flush();
        expect(prompts(rig)).toHaveLength(1);
      });

      it("one that does not connect in time gets its text back in the prompt, with a note, and nothing is sent", async () => {
        const rig = await begin("never mind");
        await act(async () => void jest.advanceTimersByTime(FIRST_WAIT_MS - 1_000));
        expect(toastStore.getState().toast).toBeNull();
        await act(async () => void jest.advanceTimersByTime(2_000));
        await flush();
        expect(toastStore.getState().toast?.text).toBe("Claude didn't connect within 60 s. Your text is in the prompt.");
        expect(screen.getByLabelText("Message").props.value).toBe("never mind");
        expect(screen.queryByText(FIRST_WAITING)).toBeNull();
        await hear(rig, fresh("idle")); // too late: the user sends it now
        await flush();
        expect(prompts(rig)).toHaveLength(0);
      });

      it("one that stops before it connects gets its text back in the prompt, with a note", async () => {
        const rig = await begin("stop me");
        await hear(rig, fresh("stopped"));
        await flush();
        expect(toastStore.getState().toast?.text).toBe("The session stopped before it took your prompt. Your text is in the prompt.");
        expect(screen.getByLabelText("Message").props.value).toBe("stop me");
        expect(prompts(rig)).toHaveLength(0);
      });

      // The bound counts only time the phone could have seen the session connect: its Mac's link
      // ready and its list current. Away (the app in the background, or the link down), the session
      // may well connect; the past-due wait must not call it late before the Mac lists it again.
      const sentAnywhere = (rig: Rig) => rig.sockets.all.flatMap((s) => requests(s, "prompt"));
      const away = async (rig: Rig, ms: number) => {
        await act(async () => rig.hub.setForeground(false));
        await act(async () => void jest.advanceTimersByTime(ms));
      };
      const back = async (rig: Rig, list: ReturnType<typeof fresh> | ReturnType<typeof info>[]) => {
        await act(async () => rig.hub.setForeground(true));
        await hear(rig, list);
        await flush();
      };

      it("one that connects while the app is in the background goes when the app is back, with no note", async () => {
        const rig = await begin("while I was away");
        await away(rig, 2 * FIRST_WAIT_MS);
        expect(toastStore.getState().toast).toBeNull();
        await back(rig, fresh("idle"));
        expect(sentAnywhere(rig)).toEqual([expect.objectContaining({ type: "prompt", session: "fresh", text: "while I was away" })]);
        expect(toastStore.getState().toast).toBeNull();
        expect(screen.queryByText(FIRST_WAITING)).toBeNull();
        await act(async () => void jest.advanceTimersByTime(2 * FIRST_WAIT_MS));
        expect(sentAnywhere(rig)).toHaveLength(1);
      });

      it("one whose link drops and comes back in the foreground goes once the Mac lists it ready", async () => {
        const rig = await begin("through the drop");
        await act(async () => rig.sockets.last.drop());
        await act(async () => void jest.advanceTimersByTime(2 * FIRST_WAIT_MS));
        expect(toastStore.getState().toast).toBeNull();
        const before = rig.sockets.all.length;
        await act(async () => rig.clock.advance(60_000)); // the link tries again
        expect(rig.sockets.all.length).toBeGreaterThan(before);
        await hear(rig, fresh("idle"));
        await flush();
        expect(sentAnywhere(rig)).toHaveLength(1);
        expect(toastStore.getState().toast).toBeNull();
      });

      it("the time away does not count, but the time linked does: still connecting after 60 s of it is late", async () => {
        const rig = await begin("slow one");
        await act(async () => void jest.advanceTimersByTime(40_000));
        await away(rig, 10 * FIRST_WAIT_MS);
        await back(rig, fresh("connecting"));
        await act(async () => void jest.advanceTimersByTime(19_000));
        expect(toastStore.getState().toast).toBeNull();
        await act(async () => void jest.advanceTimersByTime(2_000));
        await flush();
        expect(toastStore.getState().toast?.text).toBe("Claude didn't connect within 60 s. Your text is in the prompt.");
        expect(screen.getByLabelText("Message").props.value).toBe("slow one");
        expect(sentAnywhere(rig)).toHaveLength(0);
      });

      it("one that ended while the app was away says so when the Mac lists again, and sends nothing", async () => {
        const rig = await begin("gone away");
        await away(rig, 2 * FIRST_WAIT_MS);
        await back(rig, [info("live")]);
        expect(toastStore.getState().toast?.text).toBe("The session ended before it took your prompt.");
        expect(sentAnywhere(rig)).toHaveLength(0);
      });

      it("one that stopped while the app was away gets its text back when the Mac lists again", async () => {
        const rig = await begin("stopped away");
        await away(rig, 2 * FIRST_WAIT_MS);
        await back(rig, fresh("stopped"));
        expect(toastStore.getState().toast?.text).toBe("The session stopped before it took your prompt. Your text is in the prompt.");
        expect(screen.getByLabelText("Message").props.value).toBe("stopped away");
        expect(sentAnywhere(rig)).toHaveLength(0);
      });

      it("one that ends before it connects says so and sends nothing", async () => {
        const rig = await begin("gone");
        await hear(rig, [info("live")]);
        await flush();
        expect(toastStore.getState().toast?.text).toBe("The session ended before it took your prompt.");
        await act(async () => void jest.advanceTimersByTime(FIRST_WAIT_MS));
        expect(prompts(rig)).toHaveLength(0);
      });
    });

    it("refuses a slash command here: it runs only on the desk", async () => {
      const rig = await open();
      await write("/compact");
      await start();
      expect(screen.getByText("Slash commands run on the desk")).toBeTruthy();
      expect(starts(rig)).toHaveLength(0);
    });

    it("sends a path that starts with a slash as a prompt", async () => {
      const rig = await open();
      await write("/usr/lib is broken");
      await start();
      expect(starts(rig)).toHaveLength(1);
    });

    it("refuses a prompt over 64 KiB before starting anything", async () => {
      const rig = await open();
      await write("a".repeat(65_537));
      await start();
      expect(screen.getByText("That's too long to send (64 KB max).")).toBeTruthy();
      expect(starts(rig)).toHaveLength(0);
    });

    it("refuses a first prompt too big for one frame, and starts nothing", async () => {
      const rig = await open();
      const text = "\u0001".repeat(20_000); // under 64 KiB as bytes, over a frame once JSON-escaped
      await write(text);
      await start();
      expect(screen.getByText("That's too long to send (64 KB max).")).toBeTruthy();
      expect(starts(rig)).toHaveLength(0);
    });

    it("is off while the Mac can't be reached, and asks for nothing", async () => {
      const rig = await open();
      await write("go");
      await act(async () => {
        rig.sockets.last.drop();
      });
      expect(button("Start session")?.props.accessibilityState.disabled).toBe(true);
      await fireEvent.press(screen.getByRole("button", { name: "Start session" }));
      expect(rig.sockets.all.flatMap((s) => s.commandsOf("start"))).toEqual([]);
      await fireEvent(chip(FULL), "longPress");
      expect(auth.authenticateAsync).not.toHaveBeenCalled();
      expect(field().props.value).toBe("go"); // the draft is kept
      await act(async () => {
        rig.clock.advance(1_000);
        rig.sockets.last.open();
        rig.sockets.last.receive({ type: "welcome", device: "iPhone" });
        rig.clock.advance(50);
      });
      expect(button("Start session")?.props.accessibilityState.disabled).toBe(false);
    });
  });

  describe("full access", () => {
    const arm = async () => {
      await fireEvent(chip(FULL), "longPress");
      await flush();
    };

    it("a screen reader hears the long press, and can start it from the chip's actions", async () => {
      await open();
      const mode = chip(FULL);
      expect(mode.props.accessibilityHint).toBe("Long-press for full access");
      expect(mode.props.accessibilityActions).toEqual(expect.arrayContaining([{ name: "fullAccess", label: "full access" }]));
      expect(auth.authenticateAsync).not.toHaveBeenCalled();
      await act(async () => mode.props.onAccessibilityAction({ nativeEvent: { actionName: "fullAccess" } }));
      await flush();
      expect(auth.authenticateAsync).toHaveBeenCalledTimes(1);
      expect(chip(FULL).props.accessibilityLabel).toBe("Mode full access");
    });

    it("a long press asks for Face ID, then the exact words, then sends with confirm", async () => {
      const rig = await open();
      await write("clean it up");
      await press(/^Mode /); // a plain tap asks nothing
      expect(auth.authenticateAsync).not.toHaveBeenCalled();
      await arm();
      expect(auth.authenticateAsync).toHaveBeenCalledTimes(1);
      expect(chip(FULL).props.accessibilityLabel).toBe("Mode full access");
      expect(screen.getByText("full access")).toBeTruthy();
      const color = StyleSheet.flatten(screen.getByText("full access").props.style).color;
      expect([dark.amber, light.amber]).toContain(color);
      expect(starts(rig)).toHaveLength(0);
      await fireEvent.changeText(typed() as never, "full acces");
      expect(button("Turn on full access")?.props.accessibilityState.disabled).toBe(true);
      await fireEvent.changeText(typed() as never, "full access");
      await press("Turn on full access");
      expect(starts(rig)).toEqual([
        expect.objectContaining({ type: "start", engine: "claude", mode: "full-access", confirm: "full access" }),
      ]);
      await ack(rig, "start", "Starting octet-0a1b2c in /w");
      await hear(rig, [info("live"), info("fresh", { tmux: "octet-0a1b2c" })]);
      await flush();
      expect(prompts(rig)).toEqual([expect.objectContaining({ session: "fresh", text: "clean it up" })]);
    });

    it("sends nothing and shows no field when Face ID fails", async () => {
      auth.authenticateAsync.mockResolvedValueOnce({ success: false, error: "user_cancel" } as never);
      const rig = await open();
      await arm();
      expect(typed()).toBeNull();
      expect(chip(/^Mode /).props.accessibilityLabel).toBe("Mode default mode");
      expect(starts(rig)).toHaveLength(0);
    });

    it("says it needs Face ID when the phone has none", async () => {
      auth.isEnrolledAsync.mockResolvedValueOnce(false);
      await open();
      await arm();
      // In the phone's own words: Android's say biometric unlock.
      const why = Platform.OS === "ios" ? "Full access needs Face ID set up on this phone." : "Full access needs biometric unlock set up on this phone.";
      expect(screen.getByText(why)).toBeTruthy();
      expect(typed()).toBeNull();
    });

    it("Start while armed sends nothing: the words come first", async () => {
      const rig = await open();
      await write("go");
      await arm();
      await start();
      expect(starts(rig)).toHaveLength(0);
      expect(typed()).toBeTruthy();
    });

    it("Turn on with no prompt written says so and stays armed", async () => {
      const rig = await open();
      await arm();
      await fireEvent.changeText(typed() as never, "full access");
      await press("Turn on full access");
      expect(screen.getByText("Write a prompt first.")).toBeTruthy();
      expect(starts(rig)).toHaveLength(0);
      expect(typed()).toBeTruthy();
    });

    it("can be cancelled; a tap on the mode chip and a change of folder, engine or model disarm it", async () => {
      const rig = await open([info("live"), info("beta")]);
      await hearCatalog(rig);
      await write("go");
      await arm();
      await press("Cancel full access");
      expect(typed()).toBeNull();
      expect(chip(/^Mode /).props.accessibilityLabel).toBe("Mode default mode");
      for (const change of [/^Mode /, /^Folder/, /^Engine/, /^Model/]) {
        await arm();
        expect(typed()).toBeTruthy();
        await press(change);
        expect(typed()).toBeNull();
      }
      expect(starts(rig)).toHaveLength(0);
      expect(auth.authenticateAsync).toHaveBeenCalledTimes(5);
    });

    it("disarms when the armed workspace leaves the list: it never falls back to another one", async () => {
      const rig = await open([info("live"), info("beta")]);
      await press(/^Folder/); // live
      await write("go");
      await arm();
      expect(typed()).toBeTruthy();
      await hear(rig, [info("beta")]);
      await flush();
      expect(typed()).toBeNull();
      expect(starts(rig)).toHaveLength(0);
    });

    it("arms nothing when Face ID answers after the form changed", async () => {
      let finish: (r: LocalAuthentication.LocalAuthenticationResult) => void = () => {};
      auth.authenticateAsync.mockReturnValueOnce(new Promise((resolve) => (finish = resolve)));
      await open([info("live"), info("beta")]);
      await arm();
      await press(/^Folder/); // the approved form changes while the prompt is up
      await act(async () => finish({ success: true }));
      expect(typed()).toBeNull();
    });

    it("a refusal disarms it: the next try asks for Face ID again", async () => {
      const rig = await open();
      await write("go");
      await arm();
      await fireEvent.changeText(typed() as never, "full access");
      await press("Turn on full access");
      await refuse(rig, "start", "Full access is off on this Mac", "not_allowed");
      expect(screen.getByText("Full access is off on this Mac")).toBeTruthy();
      expect(typed()).toBeNull();
      expect(chip(/^Mode /).props.accessibilityLabel).toBe("Mode default mode");
      await arm();
      expect(auth.authenticateAsync).toHaveBeenCalledTimes(2);
      expect((typed() as never as { props: { value: string } }).props.value).toBe("");
    });

    it("a sent start spends the approval: it needs Face ID and the words again", async () => {
      const rig = await open();
      await write("go");
      await arm();
      await fireEvent.changeText(typed() as never, "full access");
      await press("Turn on full access");
      expect(typed()).toBeNull();
      await ack(rig, "start", "Starting octet-0a1b2c in /w");
      await act(async () => void jest.advanceTimersByTime(31_000));
      expect(typed()).toBeNull();
      expect(button("Turn on full access")).toBeNull();
      await start();
      // what Start sends now is an ordinary default start: the words were spent
      expect(starts(rig)).toHaveLength(2);
      expect(starts(rig)[1]).not.toHaveProperty("mode");
      expect(starts(rig)[1]).not.toHaveProperty("confirm");
      expect(auth.authenticateAsync).toHaveBeenCalledTimes(1);
    });
  });
});
