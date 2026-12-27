import { MAX_MESSAGE, MAX_SESSION_ROWS } from "../protocol";
import { KEY, deliverBatch, delivered, event, eventSeqs, ready, rig } from "../testing/clientRig";
import { FakeClock, Sockets, TEST_RELAY, channelOf, identityOf } from "../testing/fakes";
import { utf8Length } from "../util/utf8";
import { MAX_FRAME_BYTES } from "./frames";
import { CLOSE_WAIT_MS, HubClient, type BatchItem } from "./HubClient";

// The connection: hello to ready, pairing, reconnecting and unpairing, hostile input, batching, and
// a background connection. Requests, subscriptions and the keepalive have files of their own.

/** The phone socket's address: the relay, then the Mac's channel. */
const URL = `${TEST_RELAY}v1/phone/${channelOf("mac")}`;

describe("connecting", () => {
  it("hello_then_ready", () => {
    const r = rig();
    r.client.start();
    expect(r.states).toEqual(["connecting"]);
    expect(r.sockets.all.map((s) => s.url)).toEqual([URL]);
    expect(r.sockets.last.sent).toEqual([]); // nothing before the socket is open

    r.sockets.last.open();
    expect(r.states).toEqual(["connecting", "authenticating"]);
    expect(r.sockets.last.commands()).toEqual([{ v: 1, type: "hello", req: expect.any(Number) }]);

    r.sockets.last.receive({ type: "welcome", device: "iPhone" });
    expect(r.states).toEqual(["connecting", "authenticating", "ready"]);
    r.sockets.last.receive({ type: "sessions", sessions: [] });
    deliverBatch(r);
    expect(delivered(r).map((f) => f.type)).toEqual(["sessions"]);
  });

  it("hello_carries_no_token: the phone is the key its handshake proved", () => {
    const r = rig();
    r.client.start();
    r.sockets.last.open();
    const [hello] = r.sockets.last.commands();
    expect(Object.keys(hello ?? {}).sort()).toEqual(["req", "type", "v"]);
    expect(r.sockets.last.sent[0]).not.toContain("token");
  });

  it("stopClosed stops, and resolves once the socket's close is over, or at the bound, leaving no timer", async () => {
    const r = rig();
    r.client.start();
    ready(r);
    const socket = r.sockets.last;
    socket.holdClose = true;
    let over = false;
    const closing = r.client.stopClosed().then(() => (over = true));
    expect(socket.closed).toBe(true);
    expect(r.client.state).toBe("offline");
    await Promise.resolve();
    expect(over).toBe(false);
    socket.finishClose();
    await closing;
    expect(r.clock.pending).toBe(0);

    // A close that is never over: the bound ends the wait.
    r.client.start();
    ready(r);
    r.sockets.last.holdClose = true;
    let late = false;
    const waiting = r.client.stopClosed().then(() => (late = true));
    r.clock.advance(CLOSE_WAIT_MS - 1);
    await Promise.resolve();
    expect(late).toBe(false);
    r.clock.advance(1);
    await waiting;
    expect(r.clock.pending).toBe(0);

    // With no socket at all it is over at once.
    await r.client.stopClosed();
  });

  it("start is idempotent and does nothing without a key", () => {
    const r = rig();
    r.client.start();
    r.client.start();
    expect(r.sockets.all).toHaveLength(1);

    const bare = rig({ key: null });
    bare.client.start();
    expect(bare.sockets.all).toHaveLength(0);
  });

  it("gives up on a connection that never says welcome", () => {
    const r = rig();
    r.client.start();
    r.sockets.last.open();
    r.clock.advance(14_999);
    expect(r.sockets.all).toHaveLength(1);
    r.clock.advance(1);
    expect(r.sockets.all[0]?.closed).toBe(true);
    expect(r.states.at(-1)).toBe("offline");
    r.clock.advance(500);
    expect(r.sockets.all).toHaveLength(2);
  });
});

// The pairing exchange itself is pairOver's (pairing.test.ts); these are what the client adds:
// the key it pairs with, a socket and a req of its own, the main state left alone, and `stop()`.
describe("pairing", () => {
  it("pairs with its key, and says hello on a connection of its own once paired", async () => {
    const r = rig();
    const codes: string[] = [];
    const pending = r.client.pair("s3cret", "My phone", "ios", (code) => codes.push(code));
    const socket = r.sockets.last;
    expect(socket.url).toBe(URL);
    socket.open();
    expect(socket.commands()).toEqual([
      { v: 1, type: "pair", req: expect.any(Number), secret: "s3cret", name: "My phone", platform: "ios" },
    ]);
    socket.receive({ type: "pair_code", req: socket.commandsOf("pair")[0]?.req, code: "482913" });
    socket.receive({ type: "paired", device: "My phone", name: "studio" });
    await expect(pending).resolves.toEqual({ device: "My phone", name: "studio" });
    expect(codes).toEqual(["482913"]);
    expect(socket.closed).toBe(true);
    // The hub closes the paired connection: that is no failure, and the client is not started by it.
    socket.drop(1000);
    expect(r.states).toEqual([]);
    expect(r.sockets.all).toHaveLength(1);

    // The phone says hello on a new connection, with the same key, and is welcomed.
    r.client.start();
    expect(r.sockets.all).toHaveLength(2);
    r.sockets.last.open();
    expect(r.sockets.last.commands()).toEqual([{ v: 1, type: "hello", req: expect.any(Number) }]);
    r.sockets.last.receive({ type: "welcome", device: "My phone", name: "studio" });
    expect(r.client.state).toBe("ready");
    expect(r.client.key).toBe(KEY);
  });

  it("a refused pairing rejects with the hub's code and leaves the main state alone", async () => {
    const r = rig();
    const pending = r.client.pair("bad", "p", "ios", () => undefined);
    r.sockets.last.open();
    const req = r.sockets.last.commands()[0]?.req;
    r.sockets.last.receive({ type: "refused", req, code: "unpaired", reason: "Pairing was refused on the Mac" });
    await expect(pending).rejects.toMatchObject({ name: "Refusal", code: "unpaired", message: "Pairing was refused on the Mac" });
    expect(r.states).toEqual([]);
    expect(r.client.key).toBe(KEY);
  });

  it("stop ends every pairing out, each on a socket and a req of its own, and leaves no timer", async () => {
    const r = rig();
    const first = r.client.pair("s", "p", "ios", () => undefined);
    const second = r.client.pair("s", "p", "ios", () => undefined);
    const [a, b] = r.sockets.all;
    a?.open();
    b?.open();
    expect(a?.commandsOf("pair")[0]?.req).not.toBe(b?.commandsOf("pair")[0]?.req);
    r.client.stop();
    await expect(first).rejects.toMatchObject({ code: "lost", message: "Can't reach your Mac" });
    await expect(second).rejects.toMatchObject({ code: "lost", message: "Can't reach your Mac" });
    expect(r.sockets.all.map((s) => s.closed)).toEqual([true, true]);
    expect(r.clock.pending).toBe(0);
  });

  it("a socket that cannot be made rejects the pairing; pair never throws", async () => {
    const sockets = new Sockets();
    let broken = true;
    const client = new HubClient({
      ...identityOf("mac", KEY),
      factory: (url) => {
        if (broken) throw new Error("no socket");
        return sockets.factory(url);
      },
      schedule: new FakeClock().schedule,
    });
    let pending: Promise<unknown> = Promise.resolve();
    expect(() => {
      pending = client.pair("s", "p", "ios", () => undefined);
    }).not.toThrow();
    await expect(pending).rejects.toThrow("no socket");
    // No req was spent on it: the next command goes as the first.
    broken = false;
    client.start();
    sockets.last.open();
    expect(sockets.last.commands()).toEqual([{ v: 1, type: "hello", req: 1 }]);
  });

  it("a client with no key cannot pair", async () => {
    const r = rig({ key: null });
    await expect(r.client.pair("s", "p", "ios", () => undefined)).rejects.toMatchObject({ code: "unsent" });
    expect(r.sockets.all).toHaveLength(0);
  });
});

describe("reconnecting", () => {
  it("reconnects_with_jittered_backoff_and_stops_in_background", () => {
    const r = rig({ random: () => 1 });
    ready(r);
    r.sockets.last.drop();
    expect(r.states.at(-1)).toBe("offline");
    expect(r.clock.delays).toEqual([500]);

    // Each failed attempt doubles the wait, up to 30 s.
    const waits: number[] = [];
    for (let i = 0; i < 9; i++) {
      const [wait] = r.clock.delays;
      waits.push(wait ?? -1);
      r.clock.advance(wait ?? 0);
      expect(r.states.at(-1)).toBe("connecting");
      r.sockets.last.drop(); // never opened
    }
    expect(waits).toEqual([500, 1000, 2000, 4000, 8000, 16000, 30000, 30000, 30000]);

    // A link that was ready for 10 s starts the climb over.
    r.clock.advance(r.clock.delays[0] ?? 0);
    r.sockets.last.open();
    r.sockets.last.receive({ type: "welcome", device: "iPhone" });
    r.clock.advance(10_000);
    r.sockets.last.drop();
    expect(r.clock.delays).toEqual([500]);

    // Backgrounded: the socket closes and no timer is left.
    const socket = r.sockets.last;
    r.client.stop();
    expect(r.clock.pending).toBe(0);
    r.clock.advance(120_000);
    expect(r.sockets.last).toBe(socket);

    // Foregrounded: it connects again at once.
    const before = r.sockets.all.length;
    r.client.start();
    expect(r.sockets.all).toHaveLength(before + 1);
  });

  it("a hello that cannot be written drops the link and tries again", () => {
    const r = rig();
    r.client.start();
    r.sockets.last.failSend = true;
    expect(() => r.sockets.last.open()).not.toThrow();
    expect(r.client.state).toBe("offline");
    expect(r.sockets.all[0]?.closed).toBe(true);
    // The backoff's first wait, as for a socket that dropped.
    r.clock.advance(499);
    expect(r.sockets.all).toHaveLength(1);
    r.clock.advance(1);
    expect(r.sockets.all).toHaveLength(2);
  });

  it("a welcome that drops within 10 s does not start the climb over", () => {
    const r = rig({ random: () => 1 });
    ready(r);
    r.clock.advance(10_000);
    const waits: number[] = [];
    // A hub that welcomes and then drops the link at once (a flapping network, a crash loop).
    for (let i = 0; i < 4; i++) {
      r.sockets.last.drop();
      const [wait] = r.clock.delays;
      waits.push(wait ?? -1);
      r.clock.advance(wait ?? 0);
      r.sockets.last.open();
      r.sockets.last.receive({ type: "welcome", device: "iPhone" });
      r.clock.advance(9_999);
    }
    expect(waits).toEqual([500, 1000, 2000, 4000]);
    r.sockets.last.drop();
    expect(r.clock.delays).toEqual([8000]);
    // Ready for a full 10 s: the next drop waits the least again.
    r.clock.advance(8000);
    r.sockets.last.open();
    r.sockets.last.receive({ type: "welcome", device: "iPhone" });
    r.clock.advance(10_000);
    r.sockets.last.drop();
    expect(r.clock.delays).toEqual([500]);
  });

  it("retry connects at once when waiting out the backoff, and leaves a live or opening link alone", () => {
    const r = rig({ random: () => 1 });
    ready(r);
    r.client.retry(); // ready: nothing to do
    expect(r.sockets.all).toHaveLength(1);
    for (let i = 0; i < 4; i++) {
      r.sockets.last.drop();
      r.clock.advance(r.clock.delays[0] ?? 0);
    }
    r.sockets.last.drop();
    expect(r.clock.delays).toEqual([8000]);
    r.client.retry();
    expect(r.sockets.all).toHaveLength(6);
    expect(r.states.at(-1)).toBe("connecting");
    expect(r.clock.delays).toEqual([15_000]); // only the new socket's handshake timer
    r.client.retry(); // opening: left to finish
    expect(r.sockets.all).toHaveLength(6);
    // Stopped (backgrounded), a retry is a start.
    r.client.stop();
    r.client.retry();
    expect(r.sockets.all).toHaveLength(7);
  });

  it("jitter spreads the waits", () => {
    const r = rig({ random: () => 0 });
    ready(r);
    r.sockets.last.drop();
    expect(r.clock.delays).toEqual([250]);
  });

  it("stop closes a live socket, cancels every timer and goes offline", () => {
    const r = rig();
    ready(r);
    r.client.subscribe("s1");
    r.sockets.last.receive(event("s1", "a", 1));
    r.client.request({ type: "cancel", session: "s1" }).catch(() => undefined);
    expect(r.clock.pending).toBeGreaterThan(0);
    const socket = r.sockets.last;
    r.client.stop();
    expect(socket.closed).toBe(true);
    expect(r.clock.pending).toBe(0);
    expect(r.states.at(-1)).toBe("offline");
    // Late traffic from the closed socket changes nothing.
    socket.receive(event("s1", "a", 2));
    socket.drop();
    expect(r.clock.pending).toBe(0);
  });

  it("stop hands over the frames still waiting for a batch", () => {
    const r = rig();
    ready(r);
    r.client.subscribe("s1");
    r.sockets.last.receive({ type: "subscribed", session: "s1", from: "start", journals: ["a"] });
    r.sockets.last.receive(event("s1", "a", 1));
    expect(eventSeqs(delivered(r))).toEqual([]);
    r.client.stop();
    expect(eventSeqs(delivered(r))).toEqual(["a:1"]);
    expect(r.client.cursorsNow()).toEqual({ s1: { journal: "a", seq: 1 } });
  });

  it("a stale socket's late close does not disturb the new connection", () => {
    const r = rig();
    ready(r);
    const old = r.sockets.last;
    old.drop();
    r.clock.advance(500);
    r.sockets.last.open();
    r.sockets.last.receive({ type: "welcome", device: "iPhone" });
    old.drop();
    expect(r.states.at(-1)).toBe("ready");
  });
});

describe("unpairing", () => {
  it.each(["unpaired", "revoked"] as const)(
    "unpaired_and_revoked_move_to_unpaired_and_forget_the_key (%s)",
    (code) => {
      const r = rig();
      ready(r);
      r.sockets.last.receive({ type: "refused", req: 0, code, reason: "This phone was unpaired on the Mac" });
      expect(r.states.at(-1)).toBe("unpaired");
      expect(r.sockets.last.closed).toBe(true);
      expect(r.clock.pending).toBe(0);
      expect(r.client.key).toBeNull();

      // The socket closing afterwards does not start a reconnect, and start() has nothing to say.
      r.sockets.last.drop(1008);
      r.clock.advance(120_000);
      r.client.start();
      expect(r.sockets.all).toHaveLength(1);
      expect(r.states.at(-1)).toBe("unpaired");
      // The refusal is also shown to the consumer.
      deliverBatch(r);
      expect(delivered(r).some((f) => f.type === "refused" && f.code === code)).toBe(true);
    },
  );

  it("a refused hello is unpaired too", () => {
    const r = rig();
    r.client.start();
    r.sockets.last.open();
    const req = r.sockets.last.commands()[0]?.req;
    r.sockets.last.receive({ type: "refused", req, code: "unpaired", reason: "Unknown device; pair it again" });
    expect(r.states.at(-1)).toBe("unpaired");
    expect(r.client.key).toBeNull();
  });

  it("a network or relay close never unpairs, and the key is kept", () => {
    const r = rig();
    ready(r);
    for (const code of [1000, 1001, 1006, 1008, 1011, 4401, 4404, 4408, 4409, 4429]) {
      r.sockets.last.drop(code);
      expect(r.states.at(-1)).toBe("offline");
      r.clock.advance(r.clock.delays[0] ?? 0); // the reconnect wait
      r.sockets.last.open();
      expect(r.sockets.last.commands()[0]).toEqual({ v: 1, type: "hello", req: expect.any(Number) });
      r.sockets.last.receive({ type: "welcome", device: "iPhone" });
    }
    expect(r.states).not.toContain("unpaired");
    expect(r.client.key).toBe(KEY);
  });

  it("other refusals, matched or not, leave the connection alone", () => {
    const r = rig();
    ready(r);
    r.sockets.last.receive({ type: "refused", req: 0, code: "rate_limited", reason: "Slow down" });
    expect(r.states.at(-1)).toBe("ready");
    deliverBatch(r);
    expect(delivered(r).some((f) => f.type === "refused" && f.code === "rate_limited")).toBe(true);
  });

  it("an unmatched refusal with a req is dropped; only req 0 is shown", () => {
    const r = rig();
    ready(r);
    r.sockets.last.receive({ type: "refused", req: 4242, code: "busy", reason: "stray" });
    deliverBatch(r);
    expect(delivered(r).map((f) => f.type)).toEqual(["sessions"]);
  });
});

describe("hostile input", () => {
  it("garbage_frames_are_ignored", () => {
    const r = rig();
    ready(r);
    r.client.subscribe("s1");
    const socket = r.sockets.last;

    const garbage: string[] = [
      "not json",
      "",
      "{",
      "null",
      "42",
      '"text"',
      "[]",
      '{"v":1}',
      '{"v":1,"type":42}',
      '{"v":1,"type":"mystery","x":1}', // an unknown type
      '{"v":2,"type":"sessions","sessions":[]}', // a wrong v
      '{"type":"sessions","sessions":[]}', // no v
      '{"v":"1","type":"sessions","sessions":[]}',
      '{"v":1,"type":"event","session":"s1","journal":"a","seq":"1","event":{"type":"text","data":"x"}}',
      '{"v":1,"type":"event","session":"s1","journal":"a","seq":-1,"event":{"type":"text","data":"x"}}',
      '{"v":1,"type":"event","session":"s1","journal":"a","seq":1.5,"event":{"type":"text","data":"x"}}',
      '{"v":1,"type":"event","session":"s1","journal":"a","seq":1}',
      '{"v":1,"type":"event","session":"s1","journal":"a","seq":1,"event":{"data":"x"}}',
      '{"v":1,"type":"event","session":5,"journal":"a","seq":1,"event":{"type":"text","data":"x"}}',
      '{"v":1,"type":"ack","req":"1","message":"x"}',
      '{"v":1,"type":"refused","req":1}',
      '{"v":1,"type":"subscribed","session":"s1","from":"sideways","journals":[]}',
      '{"v":1,"type":"subscribed","session":"s1","from":"start","journals":[1]}',
      '{"v":1,"type":"sessions","sessions":{}}',
      '{"v":1,"type":"state","session":"s1"}',
      "x".repeat(256 * 1024 + 1), // too big
      JSON.stringify({ v: 1, ...event("s1", "a", 1, "y".repeat(256 * 1024)) }), // big, though valid JSON
      JSON.stringify({ v: 1, ...event("s1", "a", 1, "é".repeat(131_072)) }), // under 256K characters, over 256 KB of UTF-8
    ];
    for (const text of garbage) expect(() => socket.receive(text)).not.toThrow();
    expect(r.states.at(-1)).toBe("ready");
    // None of it got through: nothing was handed on, and the stream has not moved.
    deliverBatch(r);
    expect(delivered(r).map((f) => f.type)).toEqual(["sessions"]);
    expect(r.client.cursorsNow()).toEqual({});

    // Still works, and nothing garbage got through.
    socket.receive(event("s1", "a", 1));
    deliverBatch(r);
    expect(delivered(r).map((f) => f.type)).toEqual(["sessions", "event"]);
  });

  it("takes whole the largest sessions frame the hub sends: MAX_SESSION_ROWS rows of 3-byte text, within MAX_MESSAGE", () => {
    // The hub's bound (crates/octet-hub/src/sessions.rs `frame`) sits well under the phone's.
    expect(MAX_MESSAGE).toBeLessThan(MAX_FRAME_BYTES);
    const r = rig();
    ready(r);
    const row = (i: number, goal: string) => ({
      id: `${100 + i}-1790000000`,
      engine: "claude",
      workspace: `/w/${i}`,
      mode: "ask",
      phase: "idle",
      approvals: 0,
      from_phone: false,
      goal,
    });
    const frame = (goal: string) => JSON.stringify({ v: 1, type: "sessions", sessions: Array.from({ length: MAX_SESSION_ROWS }, (_, i) => row(i, goal)) });
    // As much CJK as a goal can take while the frame still fits the hub's bound.
    let chars = 0;
    while (utf8Length(frame("目".repeat(chars + 1))) <= MAX_MESSAGE) chars += 1;
    const text = frame("目".repeat(chars));
    expect(utf8Length(text)).toBeGreaterThan(MAX_MESSAGE - 3 * MAX_SESSION_ROWS);
    r.sockets.last.receive(text);
    deliverBatch(r);
    const sessions = delivered(r).filter((f) => f.type === "sessions").at(-1);
    expect(sessions?.type === "sessions" ? sessions.sessions.length : -1).toBe(MAX_SESSION_ROWS);
  });

  it("a frame of exactly 256 KB is accepted", () => {
    const r = rig();
    ready(r);
    r.client.subscribe("s1");
    const head = JSON.stringify({ v: 1, ...event("s1", "a", 1, "") });
    const text = JSON.stringify({ v: 1, ...event("s1", "a", 1, "y".repeat(256 * 1024 - head.length)) });
    expect(text.length).toBe(256 * 1024);
    r.sockets.last.receive(text);
    deliverBatch(r);
    expect(eventSeqs(delivered(r))).toEqual(["a:1"]);
  });

  it("hostile keys and values do not reach the client's own state", () => {
    const r = rig();
    ready(r);
    r.client.subscribe("__proto__");
    r.sockets.last.receive('{"v":1,"type":"event","session":"__proto__","journal":"__proto__","seq":1,"event":{"type":"text","data":"x"},"__proto__":{"polluted":1}}');
    deliverBatch(r);
    expect(({} as Record<string, unknown>).polluted).toBeUndefined();
    expect(eventSeqs(delivered(r))).toEqual(["__proto__:1"]);
  });

  it("a listener that throws does not stop the others or the client", () => {
    const r = rig();
    r.client.onBatch(() => {
      throw new Error("boom");
    });
    const seen: BatchItem[][] = [];
    r.client.onBatch((frames) => seen.push(frames));
    ready(r);
    expect(() => deliverBatch(r)).not.toThrow();
    expect(seen).toHaveLength(1);
  });
});

describe("batching", () => {
  it("batches_flush_at_most_every_50ms", () => {
    const r = rig();
    const calls: number[] = [];
    r.client.onBatch(() => calls.push(r.clock.now()));
    ready(r);
    r.client.subscribe("s1");
    r.sockets.last.receive({ type: "subscribed", session: "s1", from: "start", journals: ["a"] });
    deliverBatch(r);
    r.batches.length = 0;
    calls.length = 0;

    // A burst in one tick is one call, not one per frame.
    for (let seq = 1; seq <= 100; seq++) r.sockets.last.receive(event("s1", "a", seq));
    expect(r.batches).toHaveLength(0); // nothing synchronous
    r.clock.advance(0);
    expect(r.batches).toHaveLength(1);
    expect(r.batches[0]).toHaveLength(100);

    // A stream of one frame every 10 ms flushes about every 50 ms, never faster.
    let seq = 101;
    for (let t = 0; t < 500; t += 10) {
      r.sockets.last.receive(event("s1", "a", seq++));
      r.clock.advance(10);
    }
    r.clock.advance(50);
    for (let i = 1; i < calls.length; i++) {
      expect((calls[i] ?? 0) - (calls[i - 1] ?? 0)).toBeGreaterThanOrEqual(50);
    }
    expect(calls.length).toBeGreaterThan(5);
    expect(calls.length).toBeLessThanOrEqual(11);
    expect(eventSeqs(delivered(r))).toHaveLength(100 + 50);
    // In order, with nothing lost.
    expect(eventSeqs(delivered(r))).toEqual(Array.from({ length: 150 }, (_, i) => `a:${i + 1}`));
  });

  it("with no window of its own (batchMs 0), each frame is handed on as it is taken, in order, with no timer", () => {
    const r = rig({ batchMs: 0 });
    ready(r);
    r.client.subscribe("s1");
    r.sockets.last.receive({ type: "subscribed", session: "s1", from: "start", journals: ["a"] });
    expect(r.batches.at(-1)).toEqual([{ v: 1, type: "subscribed", session: "s1", from: "start", journals: ["a"] }]);
    r.batches.length = 0;
    for (let seq = 1; seq <= 3; seq++) {
      r.sockets.last.receive(event("s1", "a", seq));
      expect(r.batches).toHaveLength(seq); // synchronous: no wait for a window
    }
    r.sockets.last.receive(event("s1", "a", 2)); // seen already: not handed on
    expect(eventSeqs(delivered(r))).toEqual(["a:1", "a:2", "a:3"]);
    expect(r.clock.pending).toBe(1); // only the keepalive
  });

  it("an idle ready client has only the keepalive timer", () => {
    const r = rig();
    ready(r);
    deliverBatch(r);
    expect(r.clock.pending).toBe(1); // only the keepalive
  });

  it("unsubscribing from the batch stream stops the calls", () => {
    const r = rig();
    const seen: number[] = [];
    const off = r.client.onBatch((f) => seen.push(f.length));
    off();
    ready(r);
    deliverBatch(r);
    expect(seen).toEqual([]);
  });
});

describe("a background connection", () => {
  it("says so in its hello, and is otherwise the same client", () => {
    const r = rig({ background: true });
    r.client.start();
    r.sockets.last.open();
    expect(r.sockets.last.commands()).toEqual([{ v: 1, type: "hello", req: expect.any(Number), background: true }]);
    r.sockets.last.receive({ type: "welcome", device: "iPhone" });
    expect(r.client.state).toBe("ready");
  });

  it("a client that is not one sends no background field at all", () => {
    for (const background of [undefined, false]) {
      const r = rig(background === undefined ? {} : { background });
      r.client.start();
      r.sockets.last.open();
      expect(r.sockets.last.commandsOf("hello")[0]).not.toHaveProperty("background");
    }
  });
});
