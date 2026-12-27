// The Island's Allow: `octet://approve/<channel id>/<raw session>/<approval>` opens that approval in its
// session, where Allow still asks for Face ID and waits out the arm. A forged, stale or unknown
// link opens the Inbox and sends nothing.
import { act, fireEvent, waitFor } from "@testing-library/react-native";
import * as LocalAuthentication from "expo-local-authentication";
import * as Notifications from "expo-notifications";
import { router } from "expo-router";
import { screen } from "expo-router/testing-library";

import { redirectSystemPath } from "../../app/+native-intent";
import Session from "../../app/session/[id]";
import { channelOf, pairLinkTo } from "../testing/fakes";
import { k } from "../testing/keys";
import { info, journal, waiting } from "../testing/builders";
import { RELAY, hear, launch as launchApp, pairedStorage } from "../testing/screenRig";
import { APPROVE_WAIT_MS } from "../fleet";
import { handOverApproveLink, parseApproveLink, watchApproveLinks } from "../navigation";
import type { SessionInfo } from "../protocol";
import { octetStore } from "../store";

// The app's config as built, with the EAS project id a test gives (none unless it does).
let mockProject: string | undefined;
jest.mock("expo-constants", () => {
  const actual = jest.requireActual<{ default: { expoConfig?: { extra?: object } } & Record<string | symbol, unknown> }>("expo-constants").default;
  const expoConfig = () =>
    mockProject === undefined ? actual.expoConfig : { ...actual.expoConfig, extra: { ...actual.expoConfig?.extra, eas: { projectId: mockProject } } };
  return { __esModule: true, default: new Proxy({}, { get: (_target, prop) => (prop === "expoConfig" ? expoConfig() : actual[prop]) }) };
});

jest.mock("expo-camera", () => ({
  CameraView: () => null,
  useCameraPermissions: () => [{ granted: false, canAskAgain: false, status: "denied" }, jest.fn()],
}));

/** The one Mac's channel id on the relay. */
const CHANNEL = channelOf("mac");
const S = "4821-1790000000";
const auth = LocalAuthentication as jest.Mocked<typeof LocalAuthentication>;
/** An EAS project id: a build with one offers notifications after a pairing. */
const PROJECT = "11111111-2222-3333-4444-555555555555";

const summary = { action: "Run tests", command: "make test", files: [], cwd: "/w", scope: "once" };
/** Session `id` running, with approval `approval` waiting on its row. */
const waitingOn = (id = S, approval = 3) => waiting(id, { id: approval, summary });
const link = (channel: string, raw: string, approval: string | number) => `octet://approve/${channel}/${raw}/${approval}`;

describe("parseApproveLink", () => {
  it("an_allow_link_naming_a_channel_is_taken", () => {
    expect(parseApproveLink(link(CHANNEL, S, 3))).toEqual({ channel: CHANNEL, raw: S, approval: 3 });
    // Each part percent-decoded.
    expect(parseApproveLink(`octet://approve/%${CHANNEL.charCodeAt(0).toString(16)}${CHANNEL.slice(1)}/4821%2D1790000000/%33`)).toEqual({
      channel: CHANNEL,
      raw: S,
      approval: 3,
    });
  });

  it("takes an empty part as naming no Mac", () => {
    expect(parseApproveLink(`octet://approve//${S}/3`)).toEqual({ channel: null, raw: S, approval: 3 });
  });

  it.each([
    ["another scheme", `https://approve/${CHANNEL}/${S}/3`],
    ["another action", `octet://allow/${CHANNEL}/${S}/3`],
    ["a missing part", `octet://approve/${CHANNEL}/${S}`],
    ["an extra part", `octet://approve/${CHANNEL}/${S}/3/4`],
    ["a query", `octet://approve/${CHANNEL}/${S}/3?allow=1`],
    ["a fragment", `octet://approve/${CHANNEL}/${S}/3#x`],
    ["a hostname for the Mac", `octet://approve/mac.tail1234.ts.net/${S}/3`],
    ["a channel id in upper case", `octet://approve/${CHANNEL.toUpperCase()}/${S}/3`],
    ["a channel id of 63 digits", `octet://approve/${CHANNEL.slice(1)}/${S}/3`],
    ["a channel id of 65 digits", `octet://approve/${CHANNEL}0/${S}/3`],
    ["a channel id with a space", `octet://approve/${CHANNEL.slice(1)}%20/${S}/3`],
    ["a channel id with a slash", `octet://approve/${CHANNEL.slice(1)}%2F/${S}/3`],
    ["a path for a session", `octet://approve/${CHANNEL}/..%2Fsettings/3`],
    ["a session id of another shape", `octet://approve/${CHANNEL}/4821/3`],
    ["no session", `octet://approve/${CHANNEL}//3`],
    ["an approval that is no number", `octet://approve/${CHANNEL}/${S}/x`],
    ["a negative approval", `octet://approve/${CHANNEL}/${S}/-1`],
    ["an approval in exponent form", `octet://approve/${CHANNEL}/${S}/1e3`],
    ["an approval past the safe integers", `octet://approve/${CHANNEL}/${S}/99999999999999999999`],
    ["bad percent-encoding", `octet://approve/${CHANNEL}/${S}/%zz`],
    ["nothing", ""],
  ])("refuses %s", (_what, url) => {
    expect(parseApproveLink(url)).toBeNull();
  });
});

describe("the system path of an approve link", () => {
  it("is handed to the shell, and the router is given nothing; any other path becomes the Inbox", () => {
    const got: string[] = [];
    const stop = watchApproveLinks((url) => got.push(url));
    expect(redirectSystemPath({ path: link(CHANNEL, S, 3), initial: false })).toBeNull();
    expect(redirectSystemPath({ path: "octet://approve/garbage", initial: true })).toBeNull();
    stop();
    expect(got).toEqual([link(CHANNEL, S, 3), "octet://approve/garbage"]);
    expect(redirectSystemPath({ path: "octet://", initial: true })).toBe("/");
    expect(redirectSystemPath({ path: "/session/x", initial: false })).toBe("/");
  });
});

beforeEach(async () => {
  await pairedStorage();
  auth.authenticateAsync.mockResolvedValue({ success: true });
  auth.authenticateAsync.mockClear();
});
afterEach(() => jest.restoreAllMocks());

// renderRouter runs on fake timers.
const wait = (ms: number) => act(async () => void jest.advanceTimersByTime(ms));

const ROUTES = { "session/[id]": Session };

/** The app, paired to one Mac; it connects, and lists `list` unless that is null. */
const launch = (list: SessionInfo[] | null) => launchApp("/", ROUTES, list);
type Rig = Awaited<ReturnType<typeof launch>>;

async function feed({ sockets, clock }: Rig, ...frames: object[]) {
  await act(async () => {
    for (const frame of frames) sockets.last.receive(frame);
    clock.advance(50);
  });
}

const open = async (url: string) => act(async () => handOverApproveLink(url));
const answers = (rig: Rig) => rig.sockets.last.commandsOf("answer");
const { ev, subscribed } = journal(S);

describe("approve_link_never_allows_alone", () => {
  it("opens the approval in its session; nothing is sent until the arm and Face ID", async () => {
    const rig = await launch([waitingOn()]);
    await open(link(CHANNEL, S, 3));
    expect(rig.view.getPathname()).toBe(`/session/${k(S)}`);
    await wait(2_000);
    expect(answers(rig)).toEqual([]);
    expect(auth.authenticateAsync).not.toHaveBeenCalled();

    // The session streams its approval: the Permission card shows it, armed only 400 ms on.
    await feed(rig, subscribed(), ev({ type: "approval", data: { id: 3, detail: "", summary } }));
    expect(screen.getByText("make test")).toBeTruthy();
    await fireEvent.press(screen.getByRole("button", { name: "Allow" }));
    await act(async () => {});
    expect(answers(rig)).toEqual([]);
    expect(auth.authenticateAsync).not.toHaveBeenCalled();
    await wait(450);

    // Face ID refused: nothing goes.
    auth.authenticateAsync.mockResolvedValueOnce({ success: false, error: "user_cancel" });
    await fireEvent.press(screen.getByRole("button", { name: "Allow" }));
    await act(async () => {});
    expect(auth.authenticateAsync).toHaveBeenCalledTimes(1);
    expect(answers(rig)).toEqual([]);

    // Face ID passed: the one answer.
    await fireEvent.press(screen.getByRole("button", { name: "Allow" }));
    await act(async () => {});
    expect(auth.authenticateAsync).toHaveBeenCalledTimes(2);
    expect(answers(rig)).toEqual([expect.objectContaining({ session: S, approval: 3, allow: true })]);
  });

  it("opens the approval's session from any screen, as a tap does", async () => {
    const rig = await launch([waitingOn()]);
    await act(async () => router.push("/settings"));
    await open(link(CHANNEL, S, 3));
    expect(rig.view.getPathname()).toBe(`/session/${k(S)}`);
    expect(answers(rig)).toEqual([]);
  });

  it("a newer link while one waits for its Mac's list: only the newer one counts", async () => {
    const rig = await launch(null);
    await open(link(CHANNEL, S, 3));
    await open("octet://approve/garbage");
    await feed(rig, { type: "sessions", sessions: [waitingOn()] });
    expect(rig.view.getPathname()).toBe("/");
  });

  it("waits for its Mac's list before it decides", async () => {
    const rig = await launch(null);
    await open(link(CHANNEL, S, 3));
    expect(rig.view.getPathname()).toBe("/");
    await feed(rig, { type: "sessions", sessions: [waitingOn()] });
    expect(rig.view.getPathname()).toBe(`/session/${k(S)}`);
    expect(answers(rig)).toEqual([]);
  });

  it("a cold start from the link opens it once the app knows it is paired", async () => {
    handOverApproveLink(link(CHANNEL, S, 3)); // before the shell listens
    const rig = await launch([waitingOn()]);
    await wait(100);
    expect(rig.view.getPathname()).toBe(`/session/${k(S)}`);
    expect(answers(rig)).toEqual([]);
  });

  it("an_allow_link_naming_a_hostname_only_opens_the_app", async () => {
    // A link from an activity left from before the relay, naming the Mac by its host: not even the
    // only Mac paired, whose session does wait on that approval, takes it.
    const rig = await launch([waitingOn()]);
    await act(async () => router.push("/settings"));
    await open(`octet://approve/mac.tail1234.ts.net/${S}/3`);
    await wait(10_000);
    expect(rig.view.getPathname()).toBe("/");
    expect(answers(rig)).toEqual([]);
    expect(rig.sockets.last.commandsOf("subscribe")).toEqual([]);
  });

  it.each([
    ["forged", "octet://approve/garbage"],
    ["for an unknown Mac", link(channelOf("evil"), S, 3)],
    ["naming no Mac, even with one paired", `octet://approve//${S}/3`],
    ["stale: its approval was answered", link(CHANNEL, S, 9)],
    ["for a session its Mac doesn't list", link(CHANNEL, "4822-1790000000", 3)],
    ["for an approval that waits behind the front one", link(CHANNEL, "4824-1790000000", 4)],
  ])("a link %s opens the Inbox and sends nothing", async (_what, url) => {
    const rig = await launch([waitingOn(), info("4823-1790000000", { phase: "running" }), info("4824-1790000000", { phase: "running", approvals: 2, approval: { id: 3, summary } })]);
    await act(async () => router.push("/settings"));
    expect(rig.view.getPathname()).toBe("/settings");
    await open(url);
    await wait(10_000);
    expect(rig.view.getPathname()).toBe("/");
    expect(answers(rig)).toEqual([]);
    expect(rig.sockets.last.commandsOf("subscribe")).toEqual([]);
  });

  it("a link for an approval behind the front one opens the Inbox, even with the stream holding it", async () => {
    const rig = await launch([info(S, { phase: "running", approvals: 2, approval: { id: 3, summary } })]);
    await open(link(CHANNEL, S, 3));
    expect(rig.view.getPathname()).toBe(`/session/${k(S)}`);
    await feed(rig, subscribed(), ev({ type: "approval", data: { id: 3, detail: "", summary } }), ev({ type: "approval", data: { id: 4, detail: "", summary } }));
    expect(octetStore.getState().bySession.get(k(S))?.approvals.map((a) => a.id)).toEqual([3, 4]);
    await act(async () => router.push("/settings"));
    await open(link(CHANNEL, S, 4));
    await wait(10_000);
    expect(rig.view.getPathname()).toBe("/");
    expect(answers(rig)).toEqual([]);
  });

  it("a link for a session that ended (its view kept, marked ended) opens the Inbox", async () => {
    const rig = await launch([waitingOn()]);
    await open(link(CHANNEL, S, 3));
    expect(rig.view.getPathname()).toBe(`/session/${k(S)}`);
    await feed(rig, subscribed());
    await feed(rig, { type: "sessions", sessions: [] }); // the session ended
    expect(octetStore.getState().bySession.get(k(S))?.ended).toBe(true);
    await act(async () => router.push("/settings"));
    const before = rig.sockets.last.commandsOf("subscribe").length;
    await open(link(CHANNEL, S, 3));
    await wait(10_000);
    expect(rig.view.getPathname()).toBe("/");
    expect(answers(rig)).toEqual([]);
    expect(rig.sockets.last.commandsOf("subscribe")).toHaveLength(before);
  });

  it("a session with nothing waiting opens the Inbox", async () => {
    const rig = await launch([info(S, { phase: "running" })]);
    await open(link(CHANNEL, S, 3));
    await wait(10_000);
    expect(rig.view.getPathname()).toBe("/");
  });

  describe("back from the background, the list from before is not judged", () => {
    /** The app goes away and comes back: a new socket opens, still to say welcome. */
    async function away(rig: Rig) {
      await act(async () => {
        rig.hub.setForeground(false);
        rig.hub.setForeground(true);
      });
      await act(async () => rig.sockets.last.open());
    }
    const relist = async (rig: Rig, list: SessionInfo[]) => {
      await feed(rig, { type: "welcome", device: "iPhone" });
      await feed(rig, { type: "sessions", sessions: list });
    };

    it("a link opened at once, for an approval answered while away, opens the Inbox once the fresh list comes", async () => {
      const rig = await launch([waitingOn(S, 7)]);
      await away(rig);
      await open(link(CHANNEL, S, 7));
      expect(rig.view.getPathname()).toBe("/");
      // The fresh list: 7 was answered at the desk, and 8 waits now.
      await relist(rig, [waitingOn(S, 8)]);
      await wait(10_000);
      expect(rig.view.getPathname()).toBe("/");
      expect(answers(rig)).toEqual([]);
    });

    it("a link opened once the link is ready again, before its list, waits for that list", async () => {
      const rig = await launch([waitingOn(S, 7)]);
      await away(rig);
      await feed(rig, { type: "welcome", device: "iPhone" });
      await open(link(CHANNEL, S, 7));
      expect(rig.view.getPathname()).toBe("/");
      await feed(rig, { type: "sessions", sessions: [waitingOn(S, 8)] });
      await wait(10_000);
      expect(rig.view.getPathname()).toBe("/");
    });

    it("a link for the approval still waiting opens it once the fresh list comes", async () => {
      const rig = await launch([waitingOn(S, 7)]);
      await away(rig);
      await open(link(CHANNEL, S, 7));
      expect(rig.view.getPathname()).toBe("/");
      await relist(rig, [waitingOn(S, 7)]);
      expect(rig.view.getPathname()).toBe(`/session/${k(S)}`);
      expect(answers(rig)).toEqual([]);
    });

    it("with no fresh list within the wait, the Inbox, and nothing opens later", async () => {
      const rig = await launch([waitingOn(S, 7)]);
      await away(rig);
      await open(link(CHANNEL, S, 7));
      await act(async () => rig.clock.advance(APPROVE_WAIT_MS + 1_000));
      await relist(rig, [waitingOn(S, 7)]);
      expect(rig.view.getPathname()).toBe("/");
    });
  });

  it("a Mac that never lists: the Inbox, and nothing opens later", async () => {
    const rig = await launch(null);
    await open(link(CHANNEL, S, 3));
    // The Fleet's clock: past the wait for the list, short of the link's keepalive.
    await act(async () => rig.clock.advance(APPROVE_WAIT_MS + 1_000));
    await feed(rig, { type: "sessions", sessions: [waitingOn()] });
    expect(rig.view.getPathname()).toBe("/");
  });
});

describe("a tap and a link during the notifications step", () => {
  const A = "4821-1790000000";
  const B = "4822-1790000000";
  const n = Notifications as jest.Mocked<typeof Notifications>;
  afterEach(() => {
    mockProject = undefined;
  });

  /** The app, paired to the one Mac and built with a project id, pairs that Mac again from Pair,
   * and the notifications step is up. Its new link lists `A` running and `B` with approval 3
   * waiting. */
  async function onTheStep(): Promise<Rig> {
    mockProject = PROJECT;
    const list = [info(A, { phase: "running" }), waitingOn(B, 3)];
    const rig = await launch(list);
    await act(async () => router.push("/pair?add=1"));
    await fireEvent.changeText(screen.getByLabelText("Pairing link"), pairLinkTo("mac", "ab".repeat(32), { relay: RELAY }));
    await fireEvent.press(screen.getByRole("button", { name: "Pair" }));
    const pairing = rig.sockets.last;
    await act(async () => {
      pairing.open();
      const [command] = pairing.commandsOf("pair");
      pairing.receive({ type: "paired", req: command?.req, device: "iPhone", name: "mac" });
      pairing.drop(1000);
    });
    await screen.findByRole("button", { name: "Not now" });
    // The Mac's new link says welcome and lists.
    await waitFor(() => expect(rig.sockets.last).not.toBe(pairing));
    await hear(rig, list);
    expect(rig.hub.snapshot().offer).toBe(true);
    return rig;
  }
  const tapOn = async (session: string) =>
    act(async () =>
      n.addNotificationResponseReceivedListener.mock.calls[0]?.[0]({
        notification: { request: { identifier: `n-${session}`, content: { data: { session, mac: CHANNEL } } } },
      } as never),
    );

  it("a tap and a link that both came during the notifications step are both handled, the tap first", async () => {
    const rig = await onTheStep();
    await tapOn(A);
    await open(link(CHANNEL, B, 3));
    expect(rig.view.getPathname()).toBe("/pair");
    await fireEvent.press(screen.getByRole("button", { name: "Not now" }));
    await waitFor(() => expect(rig.view.getPathname()).toBe(`/session/${k(B)}`));
    await act(async () => router.back());
    expect(rig.view.getPathname()).toBe(`/session/${k(A)}`);
    expect(answers(rig)).toEqual([]);
  });

  it("the tap first even when the link came first", async () => {
    const rig = await onTheStep();
    await open(link(CHANNEL, B, 3));
    await tapOn(A);
    expect(rig.view.getPathname()).toBe("/pair");
    await fireEvent.press(screen.getByRole("button", { name: "Not now" }));
    await waitFor(() => expect(rig.view.getPathname()).toBe(`/session/${k(B)}`));
    await act(async () => router.back());
    expect(rig.view.getPathname()).toBe(`/session/${k(A)}`);
    expect(answers(rig)).toEqual([]);
  });
});
