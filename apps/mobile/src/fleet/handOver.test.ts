// Background sends: what each way a send can end comes to. Only the Mac's own no is `refused`; a
// refusal for now, or one whose outcome is unknown, is `lost`, so a Deny is held for the link.
import { CLOSE_WAIT_MS, Refusal, type HubClient, type HubState, type RequestBody } from "../client/HubClient";
import type { RefusalCode } from "../protocol";
import { createOctetStore } from "../store";
import { settle } from "../testing/async";
import { FakeClock } from "../testing/fakes";
import { Fleet } from "./fleet";
import { HAND_OVER_MS, HandOvers, type HandOverResult } from "./handOver";

const BODY: RequestBody = { type: "answer", session: "101-1790000000", approval: 5, allow: false };
const MAC = "m00000001";

/** The parts of a client a background send uses, driven by hand. */
class FakeClient {
  state: HubState = "offline";
  readonly asked: RequestBody[] = [];
  stopped = false;
  private readonly listeners = new Set<(state: HubState) => void>();
  /** What the Mac makes of the request. */
  answer: () => Promise<unknown> = () => new Promise(() => undefined);

  onState(fn: (state: HubState) => void): () => void {
    this.listeners.add(fn);
    return () => this.listeners.delete(fn);
  }

  start(): void {}

  stop(): void {
    this.stopped = true;
  }

  request(body: RequestBody): Promise<unknown> {
    this.asked.push(body);
    return this.answer();
  }

  turn(state: HubState): void {
    this.state = state;
    for (const fn of [...this.listeners]) fn(state);
  }
}

function rig() {
  const clock = new FakeClock();
  const handOvers = new HandOvers(clock.schedule);
  const client = new FakeClient();
  const link = { id: MAC, gone: false };
  let result: HandOverResult | null = null;
  void handOvers.send(link, () => client as unknown as HubClient, BODY).then((r) => (result = r));
  /** What the send came to, once the promises have run. */
  const outcome = async () => {
    await settle();
    return result;
  };
  return { clock, handOvers, client, link, outcome };
}

/** The send of a rig whose Mac answers with `answer`, once its link is ready. */
async function answered(answer: () => Promise<unknown>): Promise<HandOverResult | null> {
  const r = rig();
  r.client.answer = answer;
  r.client.turn("ready");
  const got = await r.outcome();
  expect(r.client.asked).toEqual([BODY]);
  expect(r.client.stopped).toBe(true);
  return got;
}

const refusal = (code: RefusalCode | "unsent" | "lost") => () => Promise.reject(new Refusal(code, "no"));

describe("a background send", () => {
  it("is acked when the Mac acks it", async () => {
    expect(await answered(() => Promise.resolve({ type: "ack" }))).toBe("acked");
  });

  it.each([
    ["sent and no answer, or the link dropped", "lost"],
    ["never written", "unsent"],
    ["too long to write", "too_large"],
    ["the hub gave up waiting for the session", "timeout"],
    ["the session is not keeping up, or the approval just opened", "busy"],
    ["too many commands for now", "rate_limited"],
    ["the session's link is down", "not_connected"],
    ["the session's link dropped with it waiting", "unavailable"],
    ["the phone is unpaired there", "unpaired"],
    ["the phone was revoked there", "revoked"],
    // `refused` frames are not checked for their code: a newer hub's may come as it is.
    ["the refusal is one the phone does not know", "not_yet" as RefusalCode],
  ] as const)("is lost when %s (%s)", async (_why, code) => {
    expect(await answered(refusal(code))).toBe("lost");
  });

  it.each(["invalid", "not_allowed", "turn_open"] as const)("is refused when the Mac says no for good (%s)", async (code) => {
    expect(await answered(refusal(code))).toBe("refused");
  });

  it("is lost for an error that is no refusal", async () => {
    expect(await answered(() => Promise.reject(new Error("boom")))).toBe("lost");
  });

  it("is lost when no link comes up within HAND_OVER_MS, and the client stops", async () => {
    const r = rig();
    r.clock.advance(HAND_OVER_MS);
    expect(await r.outcome()).toBe("lost");
    expect(r.client.asked).toEqual([]);
    expect(r.client.stopped).toBe(true);
  });

  it("is lost when the Mac refuses the phone's key", async () => {
    const r = rig();
    r.client.turn("unpaired");
    expect(await r.outcome()).toBe("lost");
  });

  it("is lost when stopped (the Mac is unpaired), and an ack after it changes nothing", async () => {
    const r = rig();
    let ack: (value: unknown) => void = () => undefined;
    r.client.answer = () => new Promise((resolve) => (ack = resolve));
    r.client.turn("ready");
    r.link.gone = true;
    r.handOvers.stop(MAC);
    ack({ type: "ack" });
    expect(await r.outcome()).toBe("lost");
    expect(r.clock.pending).toBe(0);
  });

  it("stopped closed (the Mac is paired again), is lost, and the stop resolves once its socket has closed, or at CLOSE_WAIT_MS", async () => {
    for (const close of ["closes", "never closes"] as const) {
      const r = rig();
      let closed: (() => void) | undefined;
      r.client.stop = (done?: () => void) => {
        r.client.stopped = true;
        closed = done;
      };
      r.client.turn("ready");
      let over = false;
      void r.handOvers.stopClosed(MAC).then(() => (over = true));
      expect([close, await r.outcome(), r.client.stopped, over]).toEqual([close, "lost", true, false]);
      if (close === "closes") closed?.();
      else r.clock.advance(CLOSE_WAIT_MS);
      await settle();
      expect([close, over]).toEqual([close, true]);
    }
    // With no send under way, at once.
    const idle = new HandOvers(new FakeClock().schedule);
    await expect(idle.stopClosed(MAC)).resolves.toBeUndefined();
  });

  it("is lost when the ack comes after its pairing is gone", async () => {
    const r = rig();
    let ack: (value: unknown) => void = () => undefined;
    r.client.answer = () => new Promise((resolve) => (ack = resolve));
    r.client.turn("ready");
    r.link.gone = true;
    ack({ type: "ack" });
    expect(await r.outcome()).toBe("lost");
  });

  it("is lost for a Mac with no link", async () => {
    const fleet = new Fleet({ store: createOctetStore() });
    expect(await fleet.sendInBackground(MAC, BODY)).toBe("lost");
  });
});
