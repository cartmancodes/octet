// The Fleet with several Macs paired: each Mac's sessions keyed apart, the links, the foreground
// and background, unpairing one Mac, push across Macs, a Mac unpairing the phone, and the last
// pairing going. The rig is src/testing/fleetRig.ts; pairing several Macs is in
// fleet.relay.test.ts.
import AsyncStorage from "@react-native-async-storage/async-storage";
import * as SecureStore from "expo-secure-store";

import { channelOf, type FakeSocket } from "../testing/fakes";
import { info } from "../testing/builders";
import { settle } from "../testing/async";
import { turnOffNotifications } from "../testing/push";
import { TOKEN_KEY, tokenKeyOf, unpairedNotice, type Keychain } from ".";
import { draftOf, forgetDrafts, keepDraft, loadDrafts } from "../drafts";
import { keyOf, macStatus } from "../macs";
import { loadSettings, saveSettings } from "../persist";
import { showToast, toastStore } from "../toast";
import { PUSH, RELAY, acceptFrom as accept, linkOf, linkTo, macsRig as rig, n, pairWith, socketOf, urlOf } from "../testing/fleetRig";

jest.mock("expo-constants", () => ({
  __esModule: true,
  default: { expoConfig: { extra: { eas: { projectId: "11111111-2222-3333-4444-555555555555" } } } },
}));

beforeEach(async () => {
  await AsyncStorage.clear();
  await SecureStore.deleteItemAsync(TOKEN_KEY);
  for (const id of ["m00000001", "m00000002", "m00000003", "m00000004", "m00000005"]) await SecureStore.deleteItemAsync(tokenKeyOf(id));
  jest.clearAllMocks();
});

describe("keyFor", () => {
  it("resolves the channel id a hub sends and a raw id to the phone's key, through the pairings", async () => {
    const r = rig();
    r.fleet.setForeground(true);
    await r.fleet.init();
    await pairWith(r, "studio");
    expect(r.fleet.keyFor(channelOf("studio"), "1-2")).toBe(keyOf("m00000001", "1-2"));
    // No channel names no Mac, even the only one.
    expect(r.fleet.keyFor(null, "1-2")).toBeNull();
    await pairWith(r, "laptop");
    expect(r.fleet.keyFor(channelOf("laptop"), "1-2")).toBe(keyOf("m00000002", "1-2"));
    expect(r.fleet.keyFor(channelOf("air"), "1-2")).toBeNull();
    expect(r.fleet.keyFor(RELAY, "1-2")).toBeNull();
    expect(r.fleet.keyFor(channelOf("studio"), "m00000002/1-2")).toBeNull();
    // A tap resolves the same way, and opens the Inbox for a session its Mac has ended.
    expect(r.fleet.tapKey({ channel: channelOf("laptop"), session: "1-2" })).toBe(keyOf("m00000002", "1-2"));
    socketOf(r, "laptop").receive({ type: "sessions", sessions: [] });
    r.clock.advance(50);
    expect(r.fleet.tapKey({ channel: channelOf("laptop"), session: "1-2" })).toBeNull();
  });

  it("two_macs_on_one_relay_stay_two", async () => {
    const r = rig();
    r.fleet.setForeground(true);
    await r.fleet.init();
    await pairWith(r, "studio", "aa".repeat(32));
    await pairWith(r, "laptop", "bb".repeat(32));
    // One relay, two channels: two pairings, each found by its own channel id.
    expect((await loadSettings()).pairings.map((p) => [p.id, p.relay, p.channel])).toEqual([
      ["m00000001", `wss://${RELAY}/`, channelOf("studio")],
      ["m00000002", `wss://${RELAY}/`, channelOf("laptop")],
    ]);
    expect(r.fleet.snapshot().macs).toEqual([
      { id: "m00000001", macName: "studio", channel: channelOf("studio"), relay: RELAY },
      { id: "m00000002", macName: "laptop", channel: channelOf("laptop"), relay: RELAY },
    ]);
    expect(r.fleet.keyFor(channelOf("studio"), "1-2")).toBe(keyOf("m00000001", "1-2"));
    expect(r.fleet.keyFor(channelOf("laptop"), "1-2")).toBe(keyOf("m00000002", "1-2"));
  });

  describe("two_macs_with_the_same_session_id_stay_apart", () => {
    /** Two Macs through the one relay, each listing session 1-2 with approval `studio` and
     * `laptop` waiting at its front. */
    async function both({ studio, laptop }: { studio: number; laptop: number }) {
      const r = rig();
      r.fleet.setForeground(true);
      await r.fleet.init();
      const a = await pairWith(r, "studio", "aa".repeat(32));
      const b = await pairWith(r, "laptop", "bb".repeat(32));
      const waitingOn = (id: number) => info("1-2", { approvals: 1, approval: { id, summary: { action: "Run", command: "make", files: [], scope: "once" } } });
      a.receive({ type: "sessions", sessions: [waitingOn(studio)] });
      b.receive({ type: "sessions", sessions: [waitingOn(laptop)] });
      r.clock.advance(50);
      return r;
    }

    it("a push tap", async () => {
      const r = await both({ studio: 3, laptop: 4 });
      expect(r.fleet.tapKey({ channel: channelOf("studio"), session: "1-2" })).toBe(keyOf("m00000001", "1-2"));
      expect(r.fleet.tapKey({ channel: channelOf("laptop"), session: "1-2" })).toBe(keyOf("m00000002", "1-2"));
    });

    it("Allow", async () => {
      const r = await both({ studio: 3, laptop: 4 });
      expect(r.fleet.approveNow({ channel: channelOf("laptop"), raw: "1-2", approval: 4 })).toBe(keyOf("m00000002", "1-2"));
      expect(r.fleet.approveNow({ channel: channelOf("studio"), raw: "1-2", approval: 3 })).toBe(keyOf("m00000001", "1-2"));
      // Each approval is its own Mac's: the other's channel with it opens the Inbox.
      expect(r.fleet.approveNow({ channel: channelOf("studio"), raw: "1-2", approval: 4 })).toBeNull();
      expect(r.fleet.approveNow({ channel: channelOf("laptop"), raw: "1-2", approval: 3 })).toBeNull();
    });
  });
});

describe("links", () => {
  it("are one object for the Fleet's life, resolving each Mac as it is at the call", async () => {
    const r = rig();
    r.fleet.setForeground(true);
    await r.fleet.init();
    const links = r.fleet.links;
    await pairWith(r, "studio");
    const studio = links.client("m00000001");
    await pairWith(r, "laptop");
    await r.fleet.unpair("m00000002");
    expect(r.fleet.links).toBe(links);
    expect(links.client("m00000001")).toBe(studio);
    expect(links.client("m00000002")).toBeNull();
    // Paired again: the same links name the new client.
    await pairWith(r, "studio");
    expect(links.client("m00000001")).not.toBe(studio);
    expect(links.macs()).toEqual(["m00000001"]);
  });
});

describe("foreground and background", () => {
  it("open and close every link", async () => {
    const r = rig();
    r.fleet.setForeground(true);
    await r.fleet.init();
    const a = await pairWith(r, "studio");
    const b = await pairWith(r, "laptop");
    r.fleet.setForeground(false);
    expect([a.closed, b.closed]).toEqual([true, true]);
    expect(r.clock.pending).toBe(0);
    const before = r.sockets.all.length;
    r.fleet.setForeground(true);
    expect(r.sockets.all.slice(before).map((s) => s.url)).toEqual([urlOf("studio"), urlOf("laptop")]);
  });

  it("a background stop does not count as the first attempt ending", async () => {
    const r = rig();
    r.fleet.setForeground(true);
    await r.fleet.init();
    const pending = r.fleet.pair(linkTo("studio"), "iPhone");
    accept(r, "studio");
    await pending;
    expect(linkOf(r, "m00000001")).toEqual({ state: "connecting", tried: false });
    r.fleet.setForeground(false);
    expect(linkOf(r, "m00000001")).toEqual({ state: "offline", tried: false });
    r.fleet.setForeground(true);
    expect(linkOf(r, "m00000001")).toEqual({ state: "connecting", tried: false });
    socketOf(r, "studio").drop();
    expect(linkOf(r, "m00000001")).toEqual({ state: "offline", tried: true });
  });

  it("a Mac back from the background is connecting, not asleep, until its first attempt ends", async () => {
    const r = rig();
    r.fleet.setForeground(true);
    await r.fleet.init();
    await pairWith(r, "studio");
    expect(linkOf(r, "m00000001")).toEqual({ state: "ready", tried: true });
    r.fleet.setForeground(false);
    r.fleet.setForeground(true);
    expect(linkOf(r, "m00000001")).toEqual({ state: "connecting", tried: false });
    expect(macStatus("connecting", false)).toBe("connecting…");
    socketOf(r, "studio").drop();
    expect(linkOf(r, "m00000001")).toEqual({ state: "offline", tried: true });
    // A drop from ready while in front is a Mac asleep, at once.
    r.clock.advance(60_000);
    const again = socketOf(r, "studio");
    again.open();
    again.receive({ type: "welcome", device: "iPhone" });
    expect(linkOf(r, "m00000001")).toEqual({ state: "ready", tried: true });
    again.drop();
    expect(linkOf(r, "m00000001")).toEqual({ state: "offline", tried: true });
  });
});

describe("unpair_one_mac", () => {
  async function two(notifications: boolean) {
    await saveSettings({ notifications });
    const r = rig();
    r.fleet.setForeground(true);
    await r.fleet.init();
    const studio = await pairWith(r, "studio", "aa".repeat(32));
    const laptop = await pairWith(r, "laptop", "bb".repeat(32));
    // Each answers the registration made at ready.
    for (const s of [studio, laptop]) {
      for (const c of s.commandsOf("register_push")) s.receive({ type: "ack", req: c.req, message: "ok" });
    }
    await settle(30);
    studio.receive({ type: "sessions", sessions: [info("1-2")] });
    laptop.receive({ type: "sessions", sessions: [info("3-4")] });
    r.clock.advance(200);
    r.store.getState().setDraft(keyOf("m00000001", "1-2"), "draft a");
    r.store.getState().setDraft(keyOf("m00000002", "3-4"), "draft b");
    r.store.getState().remember(keyOf("m00000001", "1-2"), "sent a");
    r.store.getState().remember(keyOf("m00000002", "3-4"), "sent b");
    return { r, studio, laptop };
  }

  it("drops that Mac's token, keys, views, drafts and toasts; the other Mac's link, keys and views stay", async () => {
    const { r, studio, laptop } = await two(false);
    const laptopClient = r.fleet.links.client("m00000002");
    showToast("1-2 needs approval", () => {}, "View", "m00000001");
    await r.fleet.unpair("m00000001");
    const s = r.store.getState();
    expect(s.sessions.map((x) => x.id)).toEqual([keyOf("m00000002", "3-4")]);
    expect([...s.drafts.keys()]).toEqual([keyOf("m00000002", "3-4")]);
    expect([...s.sent.keys()]).toEqual([keyOf("m00000002", "3-4")]);
    expect(toastStore.getState().toast).toBeNull();
    expect(r.fleet.snapshot()).toMatchObject({ status: "paired", macs: [{ id: "m00000002" }] });
    expect(r.fleet.links.client("m00000002")).toBe(laptopClient);
    expect(r.fleet.links.client("m00000001")).toBeNull();
    expect(laptop.closed).toBe(false);
    expect(await SecureStore.getItemAsync(tokenKeyOf("m00000001"))).toBeNull();
    expect(await SecureStore.getItemAsync(tokenKeyOf("m00000002"))).toBe("bb".repeat(32));
    expect((await loadSettings()).pairings.map((p) => p.id)).toEqual(["m00000002"]);
    r.clock.advance(2_000);
    expect(studio.closed).toBe(true);
    // The other Mac's sessions still flow in.
    laptop.receive({ type: "sessions", sessions: [info("3-4"), info("5-6")] });
    r.clock.advance(200);
    expect(r.store.getState().sessions.map((x) => x.id)).toEqual([keyOf("m00000002", "3-4"), keyOf("m00000002", "5-6")]);
  });

  it("with notifications on, tells that Mac first, keeps notifications on for the others, and keeps the phone's push registration", async () => {
    const { r, studio, laptop } = await two(true);
    const before = laptop.commandsOf("register_push").length;
    await r.fleet.unpair("m00000001");
    expect(studio.commandsOf("register_push").at(-1)).toMatchObject({ token: null });
    expect(laptop.commandsOf("register_push")).toHaveLength(before);
    expect(studio.closed).toBe(false); // the goodbye is still on its way
    r.clock.advance(2_000);
    await settle(30);
    expect(studio.closed).toBe(true);
    expect((await loadSettings()).notifications).toBe(true);
    // Another Mac still pushes to this phone: its registration must stay.
    expect(n.unregisterForNotificationsAsync).not.toHaveBeenCalled();
  });

  it("unpairing the last Mac shows Pair", async () => {
    const { r } = await two(false);
    await r.fleet.unpair("m00000001");
    await r.fleet.unpair("m00000002");
    expect(r.fleet.snapshot()).toMatchObject({ status: "unpaired", macs: [] });
    expect((await loadSettings()).pairings).toEqual([]);
  });

  it("an unknown Mac is nothing", async () => {
    const { r } = await two(false);
    await r.fleet.unpair("m0000000f");
    expect(r.fleet.snapshot().macs).toHaveLength(2);
  });

  it("an unpair while that Mac pairs again never deletes the key the pairing just saved", async () => {
    const r = rig();
    r.fleet.setForeground(true);
    await r.fleet.init();
    await pairWith(r, "studio", "aa".repeat(32));
    r.next.key = "ee".repeat(32);
    const pending = r.fleet.pair(linkTo("studio"), "iPhone");
    const unpaired = r.fleet.unpair("m00000001");
    // A Mac paired again first closes its own link; the pairing socket comes once that is over.
    await settle(30);
    accept(r, "studio");
    expect(await pending).toEqual({ ok: true, macName: expect.any(String) });
    await unpaired;
    await settle(30);
    expect(r.fleet.snapshot().macs.map((m) => m.id)).toEqual(["m00000001"]);
    expect(await SecureStore.getItemAsync(tokenKeyOf("m00000001"))).toBe("ee".repeat(32));
    expect((await loadSettings()).pairings.map((p) => p.id)).toEqual(["m00000001"]);
    // The next launch is paired with the new key.
    const again = rig();
    again.fleet.setForeground(true);
    await again.fleet.init();
    expect(again.fleet.snapshot().status).toBe("paired");
    expect(Buffer.from(again.keys[0]?.device.privateKey ?? []).toString("hex")).toBe("ee".repeat(32));
  });
});

describe("push across Macs", () => {
  const answerLast = (s: FakeSocket, message = "ok") => {
    const last = s.commandsOf("register_push").at(-1);
    s.receive({ type: "ack", req: last?.req, message });
  };

  /** Two Macs paired, each one's registration at ready (with notifications on) answered. */
  async function two() {
    const r = rig();
    r.fleet.setForeground(true);
    await r.fleet.init();
    const on = (await loadSettings()).notifications;
    const studio = await pairWith(r, "studio");
    if (on) answerLast(studio);
    await settle(30);
    const laptop = await pairWith(r, "laptop");
    if (on) answerLast(laptop);
    await settle(30);
    return { r, studio, laptop };
  }

  it("on reaches every Mac, in turn, and is saved after their acks", async () => {
    const { r, studio, laptop } = await two();
    const done = r.fleet.turnOnNotifications();
    await settle(30);
    expect(studio.commandsOf("register_push")).toEqual([expect.objectContaining({ token: PUSH })]);
    expect(laptop.commandsOf("register_push")).toHaveLength(0); // its turn comes after the first's answer
    answerLast(studio);
    await settle(30);
    expect(laptop.commandsOf("register_push")).toEqual([expect.objectContaining({ token: PUSH })]);
    answerLast(laptop);
    await expect(done).resolves.toEqual({ ok: true });
    expect((await loadSettings()).notifications).toBe(true);
    expect(r.fleet.snapshot().notices).toEqual([]);
  });

  it("one Mac failing gives a notice naming it; the switch follows the Macs that answered", async () => {
    const { r, studio, laptop } = await two();
    const done = r.fleet.turnOnNotifications();
    await settle(30);
    answerLast(studio);
    await settle(30);
    const last = laptop.commandsOf("register_push").at(-1);
    laptop.receive({ type: "refused", req: last?.req, code: "invalid", reason: "No push here" });
    await expect(done).resolves.toEqual({ ok: true });
    expect((await loadSettings()).notifications).toBe(true);
    expect(r.fleet.snapshot().notices).toEqual(["laptop: No push here"]);
  });

  it("every Mac failing fails, naming each, and saves nothing", async () => {
    const { r, studio, laptop } = await two();
    const done = r.fleet.turnOnNotifications();
    await settle(30);
    studio.receive({ type: "refused", req: studio.commandsOf("register_push").at(-1)?.req, code: "invalid", reason: "No" });
    await settle(30);
    laptop.receive({ type: "refused", req: laptop.commandsOf("register_push").at(-1)?.req, code: "invalid", reason: "Nope" });
    await expect(done).resolves.toEqual({ ok: false, message: "studio: No\nlaptop: Nope" });
    expect((await loadSettings()).notifications).toBe(false);
  });

  it("off reaches every Mac; one out of reach is named, and told when it is ready again", async () => {
    await saveSettings({ notifications: true });
    const { r, studio, laptop } = await two();
    laptop.drop();
    const done = turnOffNotifications(r.fleet);
    await settle(30);
    answerLast(studio, "Notifications off");
    await settle(30);
    r.clock.advance(8_000); // the laptop does not come back within the wait
    await expect(done).resolves.toEqual({ ok: true });
    expect((await loadSettings()).notifications).toBe(false);
    expect(r.fleet.snapshot().notices).toEqual(["laptop: Can't reach your Mac"]);
    // Back (its reconnect is under way), it is told "off".
    const back = socketOf(r, "laptop");
    expect(back).not.toBe(laptop);
    back.open();
    back.receive({ type: "welcome", device: "iPhone" });
    await settle(30);
    expect(back.commandsOf("register_push")).toEqual([expect.objectContaining({ token: null })]);
    answerLast(back, "Notifications off");
    await settle(30);
    expect(r.fleet.snapshot().notices).toEqual([]);
  });

  it("a kind reaches every Mac", async () => {
    await saveSettings({ notifications: true });
    const { r, studio, laptop } = await two();
    const done = r.fleet.setPushKind("turns", true);
    await settle(30);
    answerLast(studio);
    await settle(30);
    answerLast(laptop);
    await expect(done).resolves.toEqual({ ok: true });
    for (const s of [studio, laptop]) expect(s.commandsOf("register_push").at(-1)).toMatchObject({ kinds: { approvals: true, errors: true, turns: true } });
    expect((await loadSettings()).pushKinds.turns).toBe(true);
  });

  it("unpairing while turning on is waiting for that Mac ends the wait at once", async () => {
    const r = rig();
    r.fleet.setForeground(true);
    await r.fleet.init();
    const studio = await pairWith(r, "studio");
    studio.drop();
    let result: unknown;
    void r.fleet.turnOnNotifications().then((x) => (result = x));
    await settle(30);
    expect(result).toBeUndefined(); // waiting for the link to come back
    await r.fleet.unpair("m00000001");
    await settle(30);
    expect(result).toEqual({ ok: false, message: "Can't reach your Mac" });
    expect(r.clock.pending).toBe(0);
  });

  it("keeps the Macs list the same object when only a notice changed", async () => {
    const r = rig();
    r.fleet.setForeground(true);
    await r.fleet.init();
    const studio = await pairWith(r, "studio");
    const laptop = await pairWith(r, "laptop");
    const macs = r.fleet.snapshot().macs;
    const done = r.fleet.turnOnNotifications();
    await settle(30);
    studio.receive({ type: "ack", req: studio.commandsOf("register_push").at(-1)?.req, message: "ok" });
    await settle(30);
    laptop.receive({ type: "refused", req: laptop.commandsOf("register_push").at(-1)?.req, code: "invalid", reason: "No" });
    await done;
    expect(r.fleet.snapshot().notices).toEqual(["laptop: No"]);
    expect(r.fleet.snapshot().macs).toBe(macs);
  });
});

describe("the Mac unpairs this phone", () => {
  it("removes only that pairing, and the notice names the Mac", async () => {
    await saveSettings({ notifications: true });
    const r = rig();
    r.fleet.setForeground(true);
    await r.fleet.init();
    const studio = await pairWith(r, "studio", "aa".repeat(32));
    const laptop = await pairWith(r, "laptop", "bb".repeat(32));
    studio.receive({ type: "sessions", sessions: [info("1-2")] });
    laptop.receive({ type: "sessions", sessions: [info("3-4")] });
    r.clock.advance(200);
    laptop.receive({ type: "refused", req: 0, reason: "This device was revoked", code: "revoked" });
    await settle(30);
    expect(r.fleet.snapshot()).toMatchObject({ status: "paired", macs: [{ id: "m00000001" }], notice: unpairedNotice("laptop") });
    expect(unpairedNotice("laptop")).toBe("This phone was unpaired on laptop");
    expect(r.store.getState().sessions.map((x) => x.id)).toEqual([keyOf("m00000001", "1-2")]);
    expect(await SecureStore.getItemAsync(tokenKeyOf("m00000002"))).toBeNull();
    expect(await SecureStore.getItemAsync(tokenKeyOf("m00000001"))).toBe("aa".repeat(32));
    const s = await loadSettings();
    expect(s.pairings.map((p) => p.id)).toEqual(["m00000001"]);
    expect(s.notifications).toBe(true); // the studio still pushes
    expect(studio.closed).toBe(false);
  });

  it("the last one shows Pair, naming it", async () => {
    const r = rig();
    r.fleet.setForeground(true);
    await r.fleet.init();
    const studio = await pairWith(r, "studio");
    studio.receive({ type: "refused", req: 0, reason: "revoked", code: "unpaired" });
    await settle(30);
    expect(r.fleet.snapshot()).toMatchObject({ status: "unpaired", notice: unpairedNotice("studio"), macs: [] });
  });
});

describe("unpairing the last pairing, one with no link", () => {
  afterEach(() => forgetDrafts());

  /** studio and laptop paired, then a launch whose keychain will not give the tokens of `locked`. */
  async function relaunch(...locked: string[]) {
    const r = rig();
    r.fleet.setForeground(true);
    await r.fleet.init();
    await pairWith(r, "studio", "aa".repeat(32));
    await pairWith(r, "laptop", "bb".repeat(32));
    r.fleet.setForeground(false);
    const keychain: Keychain = {
      get: async (key) => {
        if (locked.some((id) => key === tokenKeyOf(id))) throw new Error("locked");
        return SecureStore.getItemAsync(key);
      },
      set: (key, value) => SecureStore.setItemAsync(key, value),
      delete: (key) => SecureStore.deleteItemAsync(key),
    };
    const again = rig(keychain);
    again.fleet.setForeground(true);
    await again.fleet.init();
    n.unregisterForNotificationsAsync.mockClear();
    return again;
  }

  it("drops the phone's push registration: no Mac is left to say notifications off to", async () => {
    const r = await relaunch("m00000001", "m00000002");
    expect(r.fleet.snapshot().status).toBe("unpaired");
    await r.fleet.unpair("m00000001");
    await settle(30);
    expect(n.unregisterForNotificationsAsync).not.toHaveBeenCalled(); // laptop's pairing is still kept
    await r.fleet.unpair("m00000002");
    await settle(30);
    expect(n.unregisterForNotificationsAsync).toHaveBeenCalledTimes(1);
  });

  it("forgets the drafts of a Mac with no link, as of one with a link", async () => {
    const r = await relaunch("m00000001");
    await loadDrafts(r.store);
    keepDraft(keyOf("m00000001", "s1"), "for studio");
    keepDraft(keyOf("m00000002", "s1"), "for laptop");
    await r.fleet.unpair("m00000001");
    expect(draftOf(keyOf("m00000001", "s1"))).toBe("");
    expect(draftOf(keyOf("m00000002", "s1"))).toBe("for laptop");
    await r.fleet.unpair("m00000002");
    expect(draftOf(keyOf("m00000002", "s1"))).toBe("");
  });

  it("drops it once when all go at once and none has a link", async () => {
    const r = await relaunch("m00000001", "m00000002");
    await r.fleet.unpair();
    await settle(30);
    expect(n.unregisterForNotificationsAsync).toHaveBeenCalledTimes(1);
  });

  it("leaves it to the linked Mac's goodbye when one goes with it: once if unheard, none if heard", async () => {
    const r = await relaunch("m00000002");
    const studio = socketOf(r, "studio");
    studio.open();
    studio.receive({ type: "welcome", device: "iPhone" });
    await settle(30);
    await r.fleet.unpair();
    await settle(30);
    expect(n.unregisterForNotificationsAsync).not.toHaveBeenCalled(); // the goodbye is out
    const [bye] = studio.commandsOf("register_push").filter((c) => c.token === null);
    studio.receive({ type: "ack", req: bye?.req, message: "Notifications off" });
    await settle(30);
    expect(n.unregisterForNotificationsAsync).not.toHaveBeenCalled();

    const other = await relaunch("m00000002");
    await other.fleet.unpair(); // studio is not ready: its goodbye drops the registration
    await settle(30);
    expect(n.unregisterForNotificationsAsync).toHaveBeenCalledTimes(1);
  });
});
