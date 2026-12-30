// The Fleet with several Macs paired, each through the one relay and told apart by its channel id:
// pairing each, pairing one again, the pairings a launch keeps or drops, pairing more than one,
// cancelling a pairing, and each Mac's name. The rig is src/testing/fleetRig.ts; the rest of
// several Macs is in fleet.macs.test.ts, and one Mac in fleet.pairing, fleet.unpair,
// fleet.lifecycle and fleet.push.
import AsyncStorage from "@react-native-async-storage/async-storage";
import * as SecureStore from "expo-secure-store";

import { channelOf, hubKeyOf, pairLinkTo } from "../testing/fakes";
import { TOKEN, info } from "../testing/builders";
import { settle } from "../testing/async";
import { CLOSE_WAIT_MS } from "../client/HubClient";
import { HAND_OVER_MS } from "./handOver";
import { NOT_FROM_THAT_MAC, TOKEN_KEY, tokenKeyOf, unpairedNotice, type Keychain } from ".";
import { MAC_ID, TOO_MANY_MACS, keyOf } from "../macs";
import { SETTINGS_KEY, forgetSettings, loadSettings, saveSettings } from "../persist";
import { RELAY, SECRET, acceptFrom as accept, keyOfHex, linkOf, linkTo, macsRig as rig, pairWith, relayOf, socketOf, stubKeychain, urlOf, type MacsRig as Rig } from "../testing/fleetRig";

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

describe("the relay", () => {
  /** A saved pairing of the Mac on `host` under `id`, as this version keeps it. */
  const saved = (id: string, host: string) => ({
    id,
    relay: `wss://${relayOf(host)}/`,
    channel: channelOf(host),
    hubKey: hubKeyOf(host),
    deviceName: "iPhone",
    macName: host,
  });

  it("pairs with the link's hub key and a key of its own, kept in hex under the pairing's item", async () => {
    const r = rig();
    r.fleet.setForeground(true);
    await r.fleet.init();
    await pairWith(r, "studio", "aa".repeat(32));
    const [pairing, link] = r.keys;
    // The pairing's own connection and the link after it are made with the same keys.
    expect(r.keys).toHaveLength(2);
    expect(pairing).toEqual(link);
    expect(Buffer.from(link?.hubKey ?? []).toString("hex")).toBe(hubKeyOf("studio"));
    expect(Buffer.from(link?.device.privateKey ?? []).toString("hex")).toBe("aa".repeat(32));
    expect(await SecureStore.getItemAsync(tokenKeyOf("m00000001"))).toBe("aa".repeat(32));
    expect((await loadSettings()).pairings).toEqual([saved("m00000001", "studio")]);
    // The next launch reaches the Mac with the key it kept.
    r.fleet.setForeground(false);
    const again = rig();
    again.fleet.setForeground(true);
    await again.fleet.init();
    expect(again.sockets.all.map((s) => s.url)).toEqual([urlOf("studio")]);
    expect(Buffer.from(again.keys[0]?.device.privateKey ?? []).toString("hex")).toBe("aa".repeat(32));
    expect(again.keys[0]?.device.publicKey).toEqual(link?.device.publicKey);
  });

  it("a_4404_close_is_offline_and_keeps_the_pairing", async () => {
    const r = rig();
    r.fleet.setForeground(true);
    await r.fleet.init();
    const studio = await pairWith(r, "studio", "aa".repeat(32));
    // The relay has no hub for the channel (the Mac is asleep, or stopped dialling).
    studio.drop(4404);
    await settle(30);
    expect(linkOf(r, "m00000001")).toEqual({ state: "offline", tried: true });
    expect(r.fleet.snapshot()).toMatchObject({ status: "paired", notice: null, macs: [{ id: "m00000001" }] });
    r.clock.advance(r.clock.delays[0] ?? 0);
    socketOf(r, "studio").drop(4404);
    await settle(30);
    expect(await SecureStore.getItemAsync(tokenKeyOf("m00000001"))).toBe("aa".repeat(32));
    expect((await loadSettings()).pairings.map((p) => p.id)).toEqual(["m00000001"]);
  });

  it("a_close_code_from_the_relay_never_forgets_a_pairing", async () => {
    const r = rig();
    r.fleet.setForeground(true);
    await r.fleet.init();
    await pairWith(r, "studio", "aa".repeat(32));
    for (const code of [4401, 4408, 4409, 4429, 4404]) {
      socketOf(r, "studio").drop(code);
      await settle(30);
      expect([code, r.fleet.snapshot().status, r.fleet.snapshot().notice]).toEqual([code, "paired", null]);
      r.clock.advance(r.clock.delays[0] ?? 0);
    }
    expect(r.fleet.links.macs()).toEqual(["m00000001"]);
    expect(await SecureStore.getItemAsync(tokenKeyOf("m00000001"))).toBe("aa".repeat(32));
    expect((await loadSettings()).pairings.map((p) => p.id)).toEqual(["m00000001"]);
  });

  it("a_refused_unpaired_forgets_it", async () => {
    const r = rig();
    r.fleet.setForeground(true);
    await r.fleet.init();
    await pairWith(r, "studio", "aa".repeat(32));
    r.fleet.setForeground(false);
    // A revoked phone: the hub stopped knowing its key, and says so inside the channel.
    const again = rig();
    again.fleet.setForeground(true);
    await again.fleet.init();
    const socket = socketOf(again, "studio");
    socket.open();
    const [hello] = socket.commandsOf("hello");
    socket.receive({ type: "refused", req: hello?.req, code: "unpaired", reason: "Unknown device; pair it again" });
    await settle(30);
    expect(again.fleet.snapshot()).toMatchObject({ status: "unpaired", notice: unpairedNotice("studio"), macs: [] });
    expect(await SecureStore.getItemAsync(tokenKeyOf("m00000001"))).toBeNull();
    expect((await loadSettings()).pairings).toEqual([]);
  });

  it("pairing_a_channel_already_held_replaces_it_and_keeps_its_id_and_cursors", async () => {
    const r = rig();
    r.fleet.setForeground(true);
    await r.fleet.init();
    const old = await pairWith(r, "studio", "aa".repeat(32));
    await pairWith(r, "laptop", "bb".repeat(32));
    expect(await r.fleet.rename("m00000001", "Studio")).toBe(true);
    // A session streamed from the first pairing: the store holds it, and the client its cursor.
    old.receive({ type: "sessions", sessions: [info("1-2")] });
    r.fleet.links.client("m00000001")?.subscribe("1-2");
    old.receive({ type: "subscribed", session: "1-2", from: "start", journals: ["j"] });
    old.receive({ type: "event", session: "1-2", journal: "j", seq: 4, event: { type: "text", data: "kept" } });
    r.clock.advance(200);
    const key = keyOf("m00000001", "1-2");
    expect(JSON.stringify(r.store.getState().bySession.get(key))).toContain("kept");

    // The same channel again (a phone that paired again): the hub's new answer replaces the pairing.
    const again = await pairWith(r, "studio", "ee".repeat(32));
    expect(old.closed).toBe(true);
    expect(r.fleet.snapshot().macs.map((m) => [m.id, m.macName])).toEqual([
      ["m00000001", "Studio"],
      ["m00000002", "laptop"],
    ]);
    expect(await SecureStore.getItemAsync(tokenKeyOf("m00000001"))).toBe("ee".repeat(32));
    expect((await loadSettings()).pairings.map((p) => p.id)).toEqual(["m00000001", "m00000002"]);
    // What the store held of it stays, and the session resumes after its cursor on the new link.
    expect(JSON.stringify(r.store.getState().bySession.get(key))).toContain("kept");
    r.fleet.links.client("m00000001")?.subscribe("1-2");
    expect(again.commandsOf("subscribe")).toEqual([expect.objectContaining({ session: "1-2", after: { journal: "j", seq: 4 } })]);
  });

  it("a_repair_keeps_the_events_still_waiting_to_be_committed", async () => {
    const r = rig();
    r.fleet.setForeground(true);
    await r.fleet.init();
    const old = await pairWith(r, "studio", "aa".repeat(32));
    old.receive({ type: "sessions", sessions: [info("1-2")] });
    r.fleet.links.client("m00000001")?.subscribe("1-2");
    old.receive({ type: "subscribed", session: "1-2", from: "start", journals: ["j"] });
    r.clock.advance(200);
    old.receive({ type: "event", session: "1-2", journal: "j", seq: 5, event: { type: "text", data: "committed" } });
    r.clock.advance(1);
    // One more event, inside the window of that commit: the client holds it, and as the old link
    // stops it hands it to the coalescer, which then holds it for its own 50 ms mark.
    old.receive({ type: "event", session: "1-2", journal: "j", seq: 6, event: { type: "text", data: "waiting" } });
    const key = keyOf("m00000001", "1-2");
    expect(JSON.stringify(r.store.getState().bySession.get(key))).not.toContain("waiting");

    // The old client's cursor counts that event, and the new link resumes after it: the store must
    // hold it by then, or nothing sends it again.
    const again = await pairWith(r, "studio", "ee".repeat(32));
    expect(JSON.stringify(r.store.getState().bySession.get(key))).toContain("waiting");
    r.fleet.links.client("m00000001")?.subscribe("1-2");
    expect(again.commandsOf("subscribe")).toEqual([expect.objectContaining({ session: "1-2", after: { journal: "j", seq: 6 } })]);
  });

  it("a_repair_sends_the_name_already_paired_not_the_one_typed", async () => {
    const r = rig();
    r.fleet.setForeground(true);
    await r.fleet.init();
    await pairWith(r, "studio", "aa".repeat(32));
    // The hub replaces the device of the name it is sent: another name would leave the old key
    // paired there, and the phone would forget it.
    r.next.key = "ee".repeat(32);
    const pending = r.fleet.pair(linkTo("studio"), "Work iPhone");
    await settle(30);
    const pairing = r.sockets.last;
    pairing.open();
    const [command] = pairing.commandsOf("pair");
    expect(command).toMatchObject({ name: "iPhone" });
    pairing.receive({ type: "pair_code", req: command?.req, code: "482913" });
    pairing.receive({ type: "paired", req: command?.req, device: "iPhone", name: "studio" });
    pairing.drop(1000);
    expect(await pending).toEqual({ ok: true, macName: "studio" });
    expect((await loadSettings()).pairings).toEqual([saved("m00000001", "studio")]);
  });

  it("a_re_pair_survives_its_old_link_being_refused_unpaired_while_it_saves", async () => {
    /** Runs once, as the new key is written: between the hub's `paired` and the settings write. */
    let midSave: (() => void) | null = null;
    const hooked: Keychain = {
      get: (key) => SecureStore.getItemAsync(key),
      set: async (key, value) => {
        const run = midSave;
        midSave = null;
        run?.();
        await SecureStore.setItemAsync(key, value);
      },
      delete: (key) => SecureStore.deleteItemAsync(key),
    };
    const r = rig(hooked);
    r.fleet.setForeground(true);
    await r.fleet.init();
    const old = await pairWith(r, "studio", "aa".repeat(32));
    old.receive({ type: "sessions", sessions: [info("1-2")] });
    r.fleet.links.client("m00000001")?.subscribe("1-2");
    old.receive({ type: "subscribed", session: "1-2", from: "start", journals: ["j"] });
    old.receive({ type: "event", session: "1-2", journal: "j", seq: 4, event: { type: "text", data: "kept" } });
    r.clock.advance(200);
    const key = keyOf("m00000001", "1-2");

    // The hub replaced the old key at `paired` and closed its connection; the old link comes back
    // during the saves and is refused `unpaired`, as the hub refuses any key it no longer knows.
    midSave = () => {
      const [hello] = old.commandsOf("hello");
      old.receive({ type: "refused", req: hello?.req, code: "unpaired", reason: "Unknown device; pair it again" });
      const before = r.sockets.all.length;
      old.drop(1000);
      r.clock.advance(r.clock.delays[0] ?? 0);
      for (const back of r.sockets.all.slice(before)) {
        back.open();
        const [again] = back.commandsOf("hello");
        back.receive({ type: "refused", req: again?.req, code: "unpaired", reason: "Unknown device; pair it again" });
      }
    };
    const notices: string[] = [];
    r.fleet.subscribe(() => {
      const { notice } = r.fleet.snapshot();
      if (notice !== null) notices.push(notice);
    });
    const again = await pairWith(r, "studio", "ee".repeat(32));
    await settle(30);
    expect(midSave).toBeNull();
    expect(notices).toEqual([]);
    expect(r.fleet.snapshot()).toMatchObject({ status: "paired", notice: null, macs: [{ id: "m00000001" }] });
    expect(JSON.stringify(r.store.getState().bySession.get(key))).toContain("kept");
    r.fleet.links.client("m00000001")?.subscribe("1-2");
    expect(again.commandsOf("subscribe")).toEqual([expect.objectContaining({ session: "1-2", after: { journal: "j", seq: 4 } })]);
    expect(await SecureStore.getItemAsync(tokenKeyOf("m00000001"))).toBe("ee".repeat(32));
    expect((await loadSettings()).pairings.map((p) => p.id)).toEqual(["m00000001"]);
    expect((await loadSettings()).forget).toEqual([]);
    // The next launch is paired with the new key.
    r.fleet.setForeground(false);
    const next = rig();
    next.fleet.setForeground(true);
    await next.fleet.init();
    expect(next.fleet.snapshot().status).toBe("paired");
    expect(Buffer.from(next.keys[0]?.device.privateKey ?? []).toString("hex")).toBe("ee".repeat(32));
  });

  // The hub refuses a pairing under the name of a phone connected at that moment, so a phone
  // pairing a Mac again closes its own link to that Mac first, and waits for the close to be over.
  it("a_re_pair_closes_the_old_link_first_and_sends_pair_only_once_that_close_is_over", async () => {
    const r = rig();
    r.fleet.setForeground(true);
    await r.fleet.init();
    const old = await pairWith(r, "studio", "aa".repeat(32));
    const other = await pairWith(r, "laptop", "bb".repeat(32));
    old.holdClose = true;
    r.next.key = "ee".repeat(32);
    const pending = r.fleet.pair(linkTo("studio"), "iPhone");
    await settle(30);
    // The old link is closing; no pairing socket is dialled while its close is not over.
    expect(old.closed).toBe(true);
    expect(r.sockets.last).toBe(other);
    // Another Mac's link is left alone.
    expect(other.closed).toBe(false);
    old.finishClose();
    await settle(30);
    const pairing = r.sockets.last;
    expect(pairing).not.toBe(old);
    expect(pairing.url).toBe(urlOf("studio"));
    accept(r, "studio");
    expect(await pending).toEqual({ ok: true, macName: "studio" });
    expect(await SecureStore.getItemAsync(tokenKeyOf("m00000001"))).toBe("ee".repeat(32));
  });

  // A background send (a Deny from the Island, a Live Activity's token) holds a connection of its
  // own to the Mac with the same key: the hub would count the phone connected and refuse.
  it("a_re_pair_closes_a_background_send_to_that_mac_first_and_dials_none_until_it_ends", async () => {
    const r = rig();
    r.fleet.setForeground(true);
    await r.fleet.init();
    await pairWith(r, "studio", "aa".repeat(32));
    const other = await pairWith(r, "laptop", "bb".repeat(32));
    const body = { type: "answer", session: "101-1790000000", approval: 5, allow: false } as const;
    for (const end of ["refused", "cancelled"] as const) {
      const sent = r.fleet.sendInBackground("m00000001", body);
      const handing = r.sockets.last;
      expect([end, handing.url]).toEqual([end, urlOf("studio")]);
      // Another Mac's background send is left alone.
      const elsewhere = r.fleet.sendInBackground("m00000002", body);
      const away = r.sockets.last;
      expect([end, away.url]).toEqual([end, urlOf("laptop")]);
      handing.holdClose = true;
      r.next.key = "ee".repeat(32);
      const pending = r.fleet.pair(linkTo("studio"), "iPhone");
      await settle(30);
      // Closed for the pairing (the send comes back lost, which its caller holds for the link),
      // and no pairing socket is dialled while its close is not over.
      expect([end, handing.closed]).toEqual([end, true]);
      expect([end, await sent]).toEqual([end, "lost"]);
      expect([end, away.closed]).toEqual([end, false]);
      const before = r.sockets.all.length;
      // A send to that Mac while it pairs dials nothing.
      expect([end, await r.fleet.sendInBackground("m00000001", body)]).toEqual([end, "lost"]);
      expect([end, r.sockets.all.length]).toEqual([end, before]);
      handing.finishClose();
      await settle(30);
      const pairing = r.sockets.last;
      expect([end, r.sockets.all.length, pairing.url]).toEqual([end, before + 1, urlOf("studio")]);
      pairing.open();
      const [command] = pairing.commandsOf("pair");
      if (end === "refused") pairing.receive({ type: "refused", req: command?.req, code: "unpaired", reason: "Pairing was refused on the Mac" });
      if (end === "cancelled") r.fleet.cancelPair();
      expect([end, (await pending).ok]).toEqual([end, false]);
      await settle(30);
      // Sends to that Mac are made again once the pairing has ended.
      const dialled = r.sockets.all.length;
      const later = r.fleet.sendInBackground("m00000001", body);
      expect([end, r.sockets.all.length, r.sockets.last.url]).toEqual([end, dialled + 1, urlOf("studio")]);
      r.clock.advance(HAND_OVER_MS);
      expect([end, await later, await elsewhere]).toEqual([end, "lost", "lost"]);
    }
    expect(other.closed).toBe(false);
  });

  it("a_re_pair_waits_no_longer_than_the_bound_for_a_close_that_never_ends", async () => {
    const r = rig();
    r.fleet.setForeground(true);
    await r.fleet.init();
    const old = await pairWith(r, "studio", "aa".repeat(32));
    old.holdClose = true;
    r.next.key = "ee".repeat(32);
    const pending = r.fleet.pair(linkTo("studio"), "iPhone");
    await settle(30);
    expect(r.sockets.last).toBe(old);
    r.clock.advance(CLOSE_WAIT_MS);
    await settle(30);
    expect(r.sockets.last).not.toBe(old);
    accept(r, "studio");
    expect(await pending).toEqual({ ok: true, macName: "studio" });
  });

  it("a_re_pair_cancelled_while_the_old_link_closes_dials_nothing_and_connects_the_old_link_again", async () => {
    const r = rig();
    r.fleet.setForeground(true);
    await r.fleet.init();
    const old = await pairWith(r, "studio", "aa".repeat(32));
    old.holdClose = true;
    const dialled = r.sockets.all.length;
    r.next.key = "ee".repeat(32);
    const pending = r.fleet.pair(linkTo("studio"), "iPhone");
    await settle(30);
    r.fleet.cancelPair();
    // Back in the foreground meanwhile: the link the pairing holds closed stays closed.
    r.fleet.setForeground(true);
    expect(r.sockets.all.length).toBe(dialled);
    old.finishClose();
    expect(await pending).toEqual({ ok: false, message: "", clear: false, cancelled: true });
    await settle(30);
    // No pairing socket was dialled: the one new socket is the old link's, connecting again.
    expect(r.sockets.all.length).toBe(dialled + 1);
    const again = r.sockets.last;
    again.open();
    again.receive({ type: "welcome", device: "iPhone" });
    await settle(30);
    expect(again.commandsOf("pair")).toEqual([]);
    expect(linkOf(r, "m00000001").state).toBe("ready");
  });

  it("a_re_pair_that_fails_or_is_cancelled_connects_the_old_link_again", async () => {
    const r = rig();
    r.fleet.setForeground(true);
    await r.fleet.init();
    await pairWith(r, "studio", "aa".repeat(32));
    for (const end of ["refused", "cut", "cancelled"] as const) {
      const dialled = r.sockets.all.length;
      r.next.key = "ee".repeat(32);
      const pending = r.fleet.pair(linkTo("studio"), "iPhone");
      await settle(30);
      const pairing = r.sockets.last;
      pairing.open();
      const [command] = pairing.commandsOf("pair");
      pairing.receive({ type: "pair_code", req: command?.req, code: "482913" });
      if (end === "refused") pairing.receive({ type: "refused", req: command?.req, code: "unpaired", reason: "Pairing was refused on the Mac" });
      if (end === "cut") pairing.drop(4404);
      if (end === "cancelled") r.fleet.cancelPair();
      expect([end, (await pending).ok]).toEqual([end, false]);
      await settle(30);
      // The old pairing is kept, and its link dials again on a socket of its own and is ready.
      const again = r.sockets.last;
      expect([end, again === pairing, r.sockets.all.length]).toEqual([end, false, dialled + 2]);
      expect([end, again.url]).toEqual([end, urlOf("studio")]);
      again.open();
      again.receive({ type: "welcome", device: "iPhone" });
      await settle(30);
      expect([end, linkOf(r, "m00000001").state]).toEqual([end, "ready"]);
      expect([end, await SecureStore.getItemAsync(tokenKeyOf("m00000001"))]).toEqual([end, "aa".repeat(32)]);
      expect([end, (await loadSettings()).pairings]).toEqual([end, [saved("m00000001", "studio")]]);
    }
  });

  it("a_link_that_names_a_held_mac_with_another_hub_key_is_refused_before_any_network_call", async () => {
    const r = rig();
    r.fleet.setForeground(true);
    await r.fleet.init();
    const old = await pairWith(r, "studio", "aa".repeat(32));
    const sockets = r.sockets.all.length;
    // The studio's channel id, but a key that is not the studio's: no Mac makes such a link.
    const forged = pairLinkTo("studio", SECRET, { relay: RELAY, hubKey: hubKeyOf("intruder") });
    expect(await r.fleet.pair(forged, "iPhone")).toEqual({ ok: false, message: NOT_FROM_THAT_MAC, clear: false });
    expect(r.sockets.all).toHaveLength(sockets);
    // The pairing held is as it was.
    expect(old.closed).toBe(false);
    expect(r.fleet.links.client("m00000001")?.state).toBe("ready");
    expect(r.fleet.snapshot()).toMatchObject({ status: "paired", notice: null, macs: [{ id: "m00000001", macName: "studio" }] });
    expect(await SecureStore.getItemAsync(tokenKeyOf("m00000001"))).toBe("aa".repeat(32));
    expect((await loadSettings()).pairings).toEqual([saved("m00000001", "studio")]);
    // The same Mac's own link still pairs again.
    await pairWith(r, "studio", "ee".repeat(32));
    expect(await SecureStore.getItemAsync(tokenKeyOf("m00000001"))).toBe("ee".repeat(32));
  });

  it("a_pairing_that_fails_leaves_the_one_already_held", async () => {
    const r = rig();
    r.fleet.setForeground(true);
    await r.fleet.init();
    const old = await pairWith(r, "studio", "aa".repeat(32));
    // Refused at the Mac, or cut off on the way: the hub replaced nothing.
    for (const fail of ["refused", "cut"] as const) {
      r.next.key = "ee".repeat(32);
      const pending = r.fleet.pair(linkTo("studio"), "iPhone");
      await settle(30);
      const pairing = r.sockets.last;
      pairing.open();
      const [command] = pairing.commandsOf("pair");
      pairing.receive({ type: "pair_code", req: command?.req, code: "482913" });
      if (fail === "refused") pairing.receive({ type: "refused", req: command?.req, code: "unpaired", reason: "Pairing was refused on the Mac" });
      if (fail === "cut") pairing.drop(4404);
      const result = await pending;
      expect([fail, result.ok]).toEqual([fail, false]);
      await settle(30);
      // The old link closed for the pairing, and connects again on a socket of its own.
      expect([fail, old.closed]).toEqual([fail, true]);
      const again = socketOf(r, "studio");
      expect([fail, again === pairing]).toEqual([fail, false]);
      again.open();
      again.receive({ type: "welcome", device: "iPhone" });
      await settle(30);
      expect([fail, r.fleet.links.client("m00000001")?.state]).toEqual([fail, "ready"]);
      expect([fail, await SecureStore.getItemAsync(tokenKeyOf("m00000001"))]).toEqual([fail, "aa".repeat(32)]);
      expect([fail, (await loadSettings()).pairings]).toEqual([fail, [saved("m00000001", "studio")]]);
    }
  });

  it("a_fifth_channel_is_refused", async () => {
    const r = rig();
    r.fleet.setForeground(true);
    await r.fleet.init();
    for (const host of ["a1", "a2", "a3", "a4"]) await pairWith(r, host);
    const sockets = r.sockets.all.length;
    // Four Macs on one relay, and a fifth channel there too: refused before any network call.
    const fifth = pairLinkTo("a5", SECRET, { relay: relayOf("a1") });
    expect(await r.fleet.pair(fifth, "iPhone")).toEqual({ ok: false, message: TOO_MANY_MACS, clear: false });
    expect(r.sockets.all).toHaveLength(sockets);
    // A channel held already pairs again: that replaces, it does not add.
    await pairWith(r, "a2", "ff".repeat(32));
    expect(r.fleet.snapshot().macs).toHaveLength(4);
  });

  it("pairings_and_tokens_from_before_are_dropped_at_first_launch", async () => {
    const k = stubKeychain();
    // What the app from before keys left: the one-pairing token, a pairing by its hub's address
    // with its token under its id, and settings that still carry the old address.
    k.kept.set(TOKEN_KEY, TOKEN);
    k.kept.set(tokenKeyOf("m0000000a"), TOKEN);
    k.kept.set(tokenKeyOf("m00000001"), "aa".repeat(32));
    await AsyncStorage.setItem(
      SETTINGS_KEY,
      JSON.stringify({
        deviceName: "Shubh's iPhone",
        hubUrl: null,
        pairings: [{ id: "m0000000a", hubUrl: "wss://studio.tail1234.ts.net/", deviceName: "Shubh's iPhone", macName: "studio" }, saved("m00000001", "laptop")],
        forget: [],
      }),
    );
    const r = rig(k.keychain);
    r.fleet.setForeground(true);
    await r.fleet.init();
    // Only this version's pairing is left, connected; the old one and every token are gone.
    expect(r.fleet.snapshot()).toMatchObject({ status: "paired", macs: [{ id: "m00000001", macName: "laptop" }] });
    expect(r.sockets.all.map((s) => s.url)).toEqual([urlOf("laptop")]);
    expect([...k.kept.keys()]).toEqual([tokenKeyOf("m00000001")]);
    const raw = JSON.parse((await AsyncStorage.getItem(SETTINGS_KEY)) ?? "{}") as Record<string, unknown>;
    expect(raw).not.toHaveProperty("hubUrl");
    expect(raw.forget).toEqual([]);
    expect((raw.pairings as { id: string }[]).map((p) => p.id)).toEqual(["m00000001"]);
    expect(raw.deviceName).toBe("Shubh's iPhone");
    // Once: the next launch has nothing from before to drop.
    k.healthy();
    r.fleet.setForeground(false);
    await rig(k.keychain).fleet.init();
    expect(k.calls.filter((c) => c.startsWith("delete"))).toEqual([]);
  });

  it("a key in the keychain that is not 32 bytes of hex reaches nothing, and goes", async () => {
    const k = stubKeychain();
    k.kept.set(tokenKeyOf("m00000001"), "not a key");
    await saveSettings({ pairings: [saved("m00000001", "studio")] });
    const r = rig(k.keychain);
    r.fleet.setForeground(true);
    await r.fleet.init();
    expect(r.fleet.snapshot()).toMatchObject({ status: "unpaired", macs: [] });
    expect(r.sockets.all).toHaveLength(0);
    expect(k.kept.has(tokenKeyOf("m00000001"))).toBe(false);
  });

  it("a pairing dropped at load whose key will not delete is forgotten at the next launch", async () => {
    const k = stubKeychain();
    k.kept.set(tokenKeyOf("m00000001"), TOKEN);
    // A relay that is not one a link gives: the pairing is dropped at load.
    await saveSettings({ pairings: [{ ...saved("m00000001", "studio"), relay: "https://studio.example.test/" }] });
    // At this launch the keychain will not let go of its key, however often it is asked.
    let stuck = true;
    const keychain: Keychain = {
      ...k.keychain,
      delete: (key) => (stuck ? Promise.reject(new Error("keychain: delete")) : k.keychain.delete(key)),
    };
    await rig(keychain).fleet.init();
    const first = await loadSettings();
    expect(first.pairings).toEqual([]);
    expect(first.forget).toEqual(["m00000001"]);
    expect(k.kept.has(tokenKeyOf("m00000001"))).toBe(true);
    // The next launch deletes it, and forgets it then.
    stuck = false;
    await rig(keychain).fleet.init();
    expect((await loadSettings()).forget).toEqual([]);
    expect(k.kept.has(tokenKeyOf("m00000001"))).toBe(false);
  });

  it("a pairing whose key cannot be read is listed, offline and not tried, and can be unpaired", async () => {
    const r = rig();
    r.fleet.setForeground(true);
    await r.fleet.init();
    await pairWith(r, "studio", "aa".repeat(32));
    await pairWith(r, "laptop", "bb".repeat(32));
    r.fleet.setForeground(false);
    const locked: Keychain = {
      get: async (key) => {
        if (key === tokenKeyOf("m00000002")) throw new Error("locked");
        return SecureStore.getItemAsync(key);
      },
      set: (key, value) => SecureStore.setItemAsync(key, value),
      delete: (key) => SecureStore.deleteItemAsync(key),
    };
    const again = rig(locked);
    await again.fleet.init();
    expect(again.fleet.snapshot().macs).toEqual([
      expect.objectContaining({ id: "m00000001" }),
      { id: "m00000002", macName: "laptop", channel: channelOf("laptop"), relay: RELAY },
    ]);
    expect(again.fleet.links.macs()).toEqual(["m00000001"]);
    // The store holds no link of it: offline, and not tried.
    expect(linkOf(again, "m00000002")).toEqual({ state: "offline", tried: false });
    await again.fleet.unpair("m00000002");
    expect(again.fleet.snapshot().macs.map((m) => m.id)).toEqual(["m00000001"]);
    expect((await loadSettings()).pairings.map((p) => p.id)).toEqual(["m00000001"]);
    expect(await SecureStore.getItemAsync(tokenKeyOf("m00000002"))).toBeNull();
  });

  it("a relay address saved as ws:// is taken only by a development build", async () => {
    const plain = { ...saved("m00000001", "studio"), relay: "ws://127.0.0.1:9000/" };
    const dev = globalThis as { __DEV__?: boolean };
    const before = dev.__DEV__;
    try {
      for (const development of [true, false]) {
        dev.__DEV__ = development;
        await AsyncStorage.clear();
        forgetSettings(); // the last pass left its settings held: this one starts from nothing
        await SecureStore.setItemAsync(tokenKeyOf("m00000001"), "aa".repeat(32));
        await saveSettings({ pairings: [plain] });
        const r = rig();
        r.fleet.setForeground(true);
        await r.fleet.init();
        expect([development, r.sockets.all.map((s) => s.url)]).toEqual([
          development,
          development ? [`ws://127.0.0.1:9000/v1/phone/${channelOf("studio")}`] : [],
        ]);
        r.fleet.setForeground(false);
      }
    } finally {
      dev.__DEV__ = before;
    }
  });
});

describe("pairing more than one Mac", () => {
  it("adds a second Mac: both are paired, both connected, each with its own keychain entry", async () => {
    const r = rig();
    r.fleet.setForeground(true);
    await r.fleet.init();
    await pairWith(r, "studio", "aa".repeat(32));
    await pairWith(r, "laptop", "bb".repeat(32));
    expect(r.fleet.snapshot().macs.map((m) => [m.id, m.macName, r.store.getState().hubs.get(m.id)])).toEqual([
      ["m00000001", "studio", "ready"],
      ["m00000002", "laptop", "ready"],
    ]);
    expect(await SecureStore.getItemAsync(tokenKeyOf("m00000001"))).toBe("aa".repeat(32));
    expect(await SecureStore.getItemAsync(tokenKeyOf("m00000002"))).toBe("bb".repeat(32));
    expect((await loadSettings()).pairings.map((p) => [p.id, p.channel, p.macName])).toEqual([
      ["m00000001", channelOf("studio"), "studio"],
      ["m00000002", channelOf("laptop"), "laptop"],
    ]);
    expect(r.fleet.links.macs()).toEqual(["m00000001", "m00000002"]);
    expect(r.fleet.links.client("m00000002")?.channel).toBe(channelOf("laptop"));
  });

  it("refuses a 5th Mac before any network call", async () => {
    const r = rig();
    r.fleet.setForeground(true);
    await r.fleet.init();
    for (const host of ["a1", "a2", "a3", "a4"]) await pairWith(r, host);
    const sockets = r.sockets.all.length;
    expect(await r.fleet.pair(linkTo("a5"), "iPhone")).toEqual({ ok: false, message: TOO_MANY_MACS, clear: false });
    expect(TOO_MANY_MACS).toBe("Unpair a Mac first (4 at most)");
    expect(r.sockets.all).toHaveLength(sockets);
    // A paired host still pairs again: that replaces, it does not add.
    await pairWith(r, "a2", "ff".repeat(32));
    expect(r.fleet.snapshot().macs).toHaveLength(4);
  });

  it("loads every saved pairing at the next launch", async () => {
    const r = rig();
    r.fleet.setForeground(true);
    await r.fleet.init();
    await pairWith(r, "studio", "aa".repeat(32));
    await pairWith(r, "laptop", "bb".repeat(32));
    r.fleet.setForeground(false);
    const again = rig();
    again.fleet.setForeground(true);
    await again.fleet.init();
    expect(again.fleet.snapshot().macs.map((m) => m.id)).toEqual(["m00000001", "m00000002"]);
    expect(again.sockets.all.map((s) => s.url)).toEqual([urlOf("studio"), urlOf("laptop")]);
  });

  it("each Mac's sessions are keyed by its own id", async () => {
    const r = rig();
    r.fleet.setForeground(true);
    await r.fleet.init();
    const studio = await pairWith(r, "studio");
    const laptop = await pairWith(r, "laptop");
    studio.receive({ type: "sessions", sessions: [info("1-2")] });
    laptop.receive({ type: "sessions", sessions: [info("1-2")] });
    r.clock.advance(200);
    expect(r.store.getState().sessions.map((s) => s.id)).toEqual([keyOf("m00000001", "1-2"), keyOf("m00000002", "1-2")]);
  });

  it("tried turns true once a link's first connection attempt ends", async () => {
    const r = rig();
    r.fleet.setForeground(true);
    await r.fleet.init();
    const pending = r.fleet.pair(linkTo("studio"), "iPhone");
    accept(r, "studio");
    await pending;
    expect(linkOf(r, "m00000001")).toEqual({ state: "connecting", tried: false });
    socketOf(r, "studio").drop();
    expect(linkOf(r, "m00000001")).toEqual({ state: "offline", tried: true });
  });

  it("with no random source for ids at all, two pairings both succeed", async () => {
    const g = globalThis as { crypto?: unknown; expo?: { uuidv4?: () => string } };
    const crypto = g.crypto;
    const expo = g.expo;
    // What the pairings need of the random source anyway (the keys, the links) is made first.
    for (const hex of ["aa".repeat(32), "bb".repeat(32)]) keyOfHex(hex);
    for (const host of ["studio", "laptop"]) linkTo(host);
    try {
      Object.defineProperty(globalThis, "crypto", { value: {}, configurable: true });
      g.expo = {};
      const k = stubKeychain();
      const r = rig(k.keychain, null);
      r.fleet.setForeground(true);
      await r.fleet.init();
      await pairWith(r, "studio", "aa".repeat(32));
      await pairWith(r, "laptop", "bb".repeat(32));
      const ids = r.fleet.snapshot().macs.map((m) => m.id);
      expect(ids).toHaveLength(2);
      for (const id of ids) expect(id).toMatch(MAC_ID);
      expect(new Set(ids).size).toBe(2);
      expect(k.kept.get(tokenKeyOf(ids[1]!))).toBe("bb".repeat(32));
    } finally {
      Object.defineProperty(globalThis, "crypto", { value: crypto, configurable: true });
      g.expo = expo;
    }
  });

  it("makes the new pairing's id before the Mac spends its code", async () => {
    let made = 0;
    const r = rig(undefined, () => `m0000000${++made}`);
    await r.fleet.init();
    const pending = r.fleet.pair(linkTo("studio"), "iPhone");
    expect(made).toBe(1); // before any answer from the Mac
    accept(r, "studio");
    expect(await pending).toEqual({ ok: true, macName: expect.any(String) });
    expect(made).toBe(1);
  });
});

describe("cancelling a pairing", () => {
  const CANCELLED = { ok: false, message: "", clear: false, cancelled: true };

  /** Starts pairing with `host`; the Mac holds the phone and sends its code. The pairing's socket,
   * its `pair` command and the pairing's answer to come. */
  async function heldBy(r: Rig, host: string) {
    const pending = r.fleet.pair(linkTo(host), "iPhone");
    // A Mac paired again first closes its own link; the pairing socket comes once that is over.
    await settle(30);
    const pairing = r.sockets.last;
    pairing.open();
    const [command] = pairing.commandsOf("pair");
    pairing.receive({ type: "pair_code", req: command?.req, code: "482913" });
    return { pending, pairing, req: command?.req };
  }

  it("cancelPair_racing_a_paired_answer_keeps_nothing", async () => {
    const r = rig();
    r.fleet.setForeground(true);
    await r.fleet.init();
    const { pending, pairing, req } = await heldBy(r, "studio");
    // The Mac's yes and the cancel land together: the cancel wins.
    pairing.receive({ type: "paired", req, device: "iPhone", name: "studio" });
    r.fleet.cancelPair();
    expect(await pending).toEqual(CANCELLED);
    await settle(30);
    expect(pairing.closed).toBe(true);
    expect(r.fleet.snapshot().macs).toEqual([]);
    expect((await loadSettings()).pairings).toEqual([]);
    expect(await SecureStore.getItemAsync(tokenKeyOf("m00000001"))).toBeNull();
    // The next pairing is not refused as one already in flight.
    await pairWith(r, "studio");
    expect(r.fleet.snapshot().macs.map((m) => m.macName)).toEqual(["studio"]);
  });

  it("cancelPair_while_the_pairing_saves_keeps_it_and_offers_no_notifications", async () => {
    // A keychain that holds the key's save until the test lets it go.
    const kept = new Map<string, string>();
    let saving!: () => void;
    const started = new Promise<void>((resolve) => (saving = resolve));
    let release!: () => void;
    const gate = new Promise<void>((resolve) => (release = resolve));
    const keychain: Keychain = {
      get: async (key) => kept.get(key) ?? null,
      set: async (key, value) => {
        saving();
        await gate;
        kept.set(key, value);
      },
      delete: async (key) => {
        kept.delete(key);
      },
    };
    const r = rig(keychain);
    r.fleet.setForeground(true);
    await r.fleet.init();
    const { pending, pairing, req } = await heldBy(r, "studio");
    pairing.receive({ type: "paired", req, device: "iPhone", name: "studio" });
    pairing.drop(1000);
    // The phone heard `paired` and is saving the key: the cancel comes too late to stop it.
    await started;
    r.fleet.cancelPair();
    release();
    expect(await pending).toEqual({ ok: true, macName: "studio" });
    // The Mac holds the device, so the phone keeps it: it works, and it is in the list.
    expect(kept.get(tokenKeyOf("m00000001"))).toBe(TOKEN);
    expect((await loadSettings()).pairings.map((p) => p.id)).toEqual(["m00000001"]);
    expect(r.fleet.snapshot().macs.map((m) => m.macName)).toEqual(["studio"]);
    // But nothing shows for a pairing the user cancelled: no notifications step.
    expect(r.fleet.snapshot().offer).toBe(false);
  });

  it("cancelPair_of_a_re_pair_keeps_the_old_pairing", async () => {
    const r = rig();
    r.fleet.setForeground(true);
    await r.fleet.init();
    const old = await pairWith(r, "studio", "aa".repeat(32));
    const before = await loadSettings();
    r.next.key = "ee".repeat(32);
    const { pending, pairing, req } = await heldBy(r, "studio");
    r.fleet.cancelPair();
    expect(await pending).toEqual(CANCELLED);
    expect(pairing.closed).toBe(true);
    // A yes after the cancel is not heard.
    pairing.receive({ type: "paired", req, device: "iPhone", name: "studio" });
    await settle(30);
    expect(await loadSettings()).toEqual(before);
    expect(await SecureStore.getItemAsync(tokenKeyOf("m00000001"))).toBe("aa".repeat(32));
    expect(r.fleet.snapshot().macs.map((m) => m.id)).toEqual(["m00000001"]);
    // The old link closed for the pairing, and connects again on a socket of its own.
    expect(old.closed).toBe(true);
    const again = socketOf(r, "studio");
    expect(again).not.toBe(pairing);
    again.open();
    again.receive({ type: "welcome", device: "iPhone" });
    await settle(30);
    expect(linkOf(r, "m00000001").state).toBe("ready");
  });
});

describe("a Mac's name", () => {
  /** Pairs with the Mac on `host`, whose hub answers `paired` with `extra` (its name, or none). */
  async function pairNamed(extra: object) {
    const r = rig();
    r.fleet.setForeground(true);
    await r.fleet.init();
    const pending = r.fleet.pair(linkTo("studio"), "iPhone");
    const pairing = r.sockets.last;
    pairing.open();
    const [command] = pairing.commandsOf("pair");
    pairing.receive({ type: "paired", req: command?.req, device: "iPhone", ...extra });
    pairing.drop(1000);
    return { r, result: await pending };
  }

  it("the_macs_name_is_the_hubs_cleaned", async () => {
    const { r, result } = await pairNamed({ name: "  Studio\u0007 \n  Mac\u202e " });
    expect(result).toEqual({ ok: true, macName: "Studio Mac" });
    expect(r.fleet.snapshot().macs.map((m) => m.macName)).toEqual(["Studio Mac"]);
    expect((await loadSettings()).pairings.map((p) => p.macName)).toEqual(["Studio Mac"]);
  });

  it.each([
    ["no name", {}],
    ["an empty name", { name: "" }],
    ["a name of spaces and controls", { name: " \u0007\u202e " }],
  ])("a_missing_name_falls_back_to_Mac: %s", async (_what, extra) => {
    const { r, result } = await pairNamed(extra);
    expect(result).toEqual({ ok: true, macName: "Mac" });
    expect(r.fleet.snapshot().macs.map((m) => m.macName)).toEqual(["Mac"]);
    // Never the relay's host, which every Mac on it shares.
    expect((await loadSettings()).pairings.map((p) => p.macName)).toEqual(["Mac"]);
  });
});

describe("rename", () => {
  it("is cleaned and persisted", async () => {
    const r = rig();
    r.fleet.setForeground(true);
    await r.fleet.init();
    await pairWith(r, "studio");
    expect(await r.fleet.rename("m00000001", "  Home\u0007  studio\n ")).toBe(true);
    expect(r.fleet.snapshot().macs[0]?.macName).toBe("Home studio");
    expect((await loadSettings()).pairings[0]?.macName).toBe("Home studio");
    expect(await r.fleet.rename("m00000001", "   ")).toBe(false);
    expect(await r.fleet.rename("m00000001", "x".repeat(60))).toBe(true);
    expect(r.fleet.snapshot().macs[0]?.macName).toBe("x".repeat(40));
    expect(await r.fleet.rename("m0000000f", "Other")).toBe(false);
    const again = rig();
    await again.fleet.init();
    expect(again.fleet.snapshot().macs[0]?.macName).toBe("x".repeat(40));
  });
});
