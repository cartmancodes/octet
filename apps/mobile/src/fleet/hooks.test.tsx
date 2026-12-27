import AsyncStorage from "@react-native-async-storage/async-storage";
import { act, renderHook } from "@testing-library/react-native";
import * as SecureStore from "expo-secure-store";
import type { ReactNode } from "react";

import { saveSettings } from "../persist";
import { octetStore } from "../store";
import { settle } from "../testing/async";
import { TOKEN, info } from "../testing/builders";
import { FakeClock, Sockets, pairingOf, phoneUrlOf, type FakeSocket } from "../testing/fakes";
import { Fleet } from "./fleet";
import { FleetContext, LIVE_PULL_MS, REFRESH_MAX_MS, useFleetRefresh, useMacNames } from "./hooks";
import { tokenKeyOf } from "./keychain";

const RELAY = "relay.example.test";
/** The two Macs, by host, in pairing order, and their pairing ids. */
const MACS = [
  { id: "m00000001", host: "studio" },
  { id: "m00000002", host: "mini" },
] as const;

beforeEach(() => {
  jest.useFakeTimers();
  octetStore.getState().reset();
});
afterEach(() => {
  jest.restoreAllMocks();
  jest.useRealTimers();
});

/** Both Macs paired, their links started (open, not yet ready), feeding the app's store, and
 * `useFleetRefresh` over them. `paired: false` pairs none. */
async function rig({ paired = true }: { paired?: boolean } = {}) {
  await AsyncStorage.clear();
  const macs = paired ? MACS : [];
  for (const m of macs) await SecureStore.setItemAsync(tokenKeyOf(m.id), TOKEN);
  await saveSettings({ deviceName: "iPhone", pairings: macs.map((m) => pairingOf(m.id, m.host, RELAY)) });
  const sockets = new Sockets();
  const clock = new FakeClock();
  const fleet = new Fleet({
    factory: () => sockets.factory,
    store: octetStore,
    platform: "ios",
    clientOptions: { now: clock.now, schedule: clock.schedule, random: () => 1 },
  });
  fleet.setForeground(true);
  await fleet.init();
  const socketsTo = (host: string): FakeSocket[] => sockets.all.filter((s) => s.url === phoneUrlOf(host, RELAY));
  const socketTo = (host: string): FakeSocket => {
    const all = socketsTo(host);
    const socket = all[all.length - 1];
    if (!socket) throw new Error(`no socket to ${host}`);
    return socket;
  };
  /** Mac `host` welcomes the phone: its link is ready. */
  const ready = (host: string) =>
    act(async () => {
      socketTo(host).open();
      socketTo(host).receive({ type: "welcome", device: "iPhone" });
      await settle();
    });
  /** Mac `host`'s link drops: it is asleep, waiting out a backoff. */
  const drop = (host: string) =>
    act(async () => {
      socketTo(host).drop();
      await settle();
    });
  /** Mac `host` lists its sessions; the batch is delivered. */
  const list = (host: string) =>
    act(async () => {
      socketTo(host).receive({ type: "sessions", sessions: [info(`${host}-a`)] });
      clock.advance(50);
      await settle();
    });
  const wrapper = ({ children }: { children: ReactNode }) => <FleetContext.Provider value={fleet}>{children}</FleetContext.Provider>;
  const hook = await renderHook(() => useFleetRefresh(), { wrapper });
  const pull = () => act(async () => hook.result.current.refresh());
  const wait = (ms: number) => act(async () => void jest.advanceTimersByTime(ms));
  return { ...hook, fleet, socketsTo, socketTo, ready, drop, list, pull, wait };
}

describe("useFleetRefresh", () => {
  it("keeps a ready Mac's link as it is, and tries every other one now", async () => {
    const r = await rig();
    await r.ready("studio");
    await r.drop("mini");
    const studio = r.socketsTo("studio").length;
    const mini = r.socketsTo("mini").length;
    expect(r.result.current.refreshing).toBe(false);
    await r.pull();
    expect(r.result.current.refreshing).toBe(true);
    expect(r.socketsTo("studio")).toHaveLength(studio);
    expect(r.socketTo("studio").closed).toBe(false);
    expect(r.socketsTo("mini")).toHaveLength(mini + 1);
  });

  it("waits for each ready Mac's next list, at most LIVE_PULL_MS", async () => {
    const r = await rig();
    await r.ready("studio");
    await r.ready("mini");
    await r.pull();
    await r.list("studio");
    expect(r.result.current.refreshing).toBe(true);
    await r.list("mini");
    expect(r.result.current.refreshing).toBe(false);
    await r.pull();
    await r.list("studio");
    await r.wait(LIVE_PULL_MS - 1);
    expect(r.result.current.refreshing).toBe(true);
    await r.wait(1);
    expect(r.result.current.refreshing).toBe(false);
  });

  it("waits for a Mac it tried until it is ready, and a later drop does not bring the spinner back", async () => {
    const r = await rig();
    await r.ready("studio");
    await r.drop("mini");
    await r.pull();
    await r.list("studio");
    expect(r.result.current.refreshing).toBe(true);
    await r.ready("mini");
    expect(r.result.current.refreshing).toBe(false);
    await r.drop("mini");
    expect(r.result.current.refreshing).toBe(false);
  });

  it("with no Mac ready tries them all, and stops by itself after REFRESH_MAX_MS", async () => {
    const r = await rig();
    await r.drop("studio");
    await r.drop("mini");
    const before = r.socketsTo("studio").length + r.socketsTo("mini").length;
    await r.pull();
    expect(r.socketsTo("studio").length + r.socketsTo("mini").length).toBe(before + 2);
    await r.wait(LIVE_PULL_MS);
    expect(r.result.current.refreshing).toBe(true);
    await r.wait(REFRESH_MAX_MS - LIVE_PULL_MS - 1);
    expect(r.result.current.refreshing).toBe(true);
    await r.wait(1);
    expect(r.result.current.refreshing).toBe(false);
  });

  it("does nothing with no Mac paired", async () => {
    const r = await rig({ paired: false });
    const set = jest.spyOn(global, "setTimeout");
    await r.pull();
    expect(r.result.current.refreshing).toBe(false);
    expect(set).not.toHaveBeenCalled();
  });

  it("a second pull starts the wait again", async () => {
    const r = await rig();
    await r.ready("studio");
    await r.ready("mini");
    await r.pull();
    await r.wait(600);
    await r.pull();
    await r.wait(LIVE_PULL_MS - 600);
    expect(r.result.current.refreshing).toBe(true);
    await r.wait(599);
    expect(r.result.current.refreshing).toBe(true);
    await r.wait(1);
    expect(r.result.current.refreshing).toBe(false);
  });

  it("leaves no timer and no listener once it is gone mid-pull", async () => {
    const r = await rig();
    await r.ready("studio");
    await r.drop("mini");
    const listen = r.fleet.onListed.bind(r.fleet);
    const offs: jest.Mock[] = [];
    jest.spyOn(r.fleet, "onListed").mockImplementation((mac, fn) => {
      const off = jest.fn(listen(mac, fn));
      offs.push(off);
      return off;
    });
    const set = jest.spyOn(global, "setTimeout");
    const cleared = jest.spyOn(global, "clearTimeout");
    await r.pull();
    const timers = set.mock.results.map((t) => t.value as unknown);
    expect(timers).toHaveLength(2);
    expect(offs).toHaveLength(1);
    await r.unmount();
    expect(cleared.mock.calls.map(([t]) => t as unknown)).toEqual(expect.arrayContaining(timers));
    expect(offs[0]).toHaveBeenCalledTimes(1);
  });

  it("is the same refresh on every render", async () => {
    const r = await rig();
    const first = r.result.current.refresh;
    await r.rerender({});
    expect(r.result.current.refresh).toBe(first);
  });
});

describe("useMacNames", () => {
  it("names each of two Macs that share a name with its relay, and a Mac whose name is its own as it is", async () => {
    await AsyncStorage.clear();
    const pairings = [
      pairingOf("m00000001", "studio", RELAY, { macName: "Desk" }),
      pairingOf("m00000002", "copy", "10.0.0.7:8443", { macName: "desk" }),
      pairingOf("m00000003", "mini", RELAY, { macName: "Mini" }),
    ];
    for (const p of pairings) await SecureStore.setItemAsync(tokenKeyOf(p.id), TOKEN);
    await saveSettings({ deviceName: "iPhone", pairings });
    const fleet = new Fleet({ factory: () => new Sockets().factory, store: octetStore, platform: "ios" });
    await fleet.init();
    const wrapper = ({ children }: { children: ReactNode }) => <FleetContext.Provider value={fleet}>{children}</FleetContext.Provider>;
    const { result } = await renderHook(() => useMacNames(), { wrapper });
    expect([...result.current]).toEqual([
      ["m00000001", "Desk (relay.example.test)"],
      ["m00000002", "desk (10.0.0.7:8443)"],
      ["m00000003", "Mini"],
    ]);
  });
});
