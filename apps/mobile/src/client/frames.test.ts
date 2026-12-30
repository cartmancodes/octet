import { MAX_FRAME_BYTES, parseFrame } from "./frames";

const frame = (fields: Record<string, unknown>): string => JSON.stringify({ v: 1, ...fields });

// Each type the hub sends, the smallest frame of it the phone takes, and frames of it with one
// field the client reads of the wrong shape, which it does not.
const CASES: Record<string, { ok: Record<string, unknown>; bad: Record<string, unknown>[] }> = {
  welcome: { ok: { device: "d" }, bad: [{}, { device: 1 }] },
  paired: { ok: { device: "d" }, bad: [{}, { device: null }] },
  pair_code: {
    ok: { req: 1, code: "012345" },
    bad: [{ req: 1, code: "12345" }, { req: 1, code: "1234567" }, { req: 1, code: "12345a" }, { req: 1, code: 123456 }, { req: -1, code: "012345" }, { code: "012345" }],
  },
  sessions: { ok: { sessions: [] }, bad: [{}, { sessions: {} }] },
  subscribed: {
    ok: { session: "s", from: "start", journals: ["a"] },
    bad: [
      { session: "s", from: "sideways", journals: [] },
      { session: "s", from: "cursor", journals: [1] },
      { session: "s", from: "start" },
      { from: "start", journals: [] },
    ],
  },
  event: {
    ok: { session: "s", journal: "j", seq: 0, event: { type: "text" } },
    bad: [
      { session: "s", journal: "j", seq: 1.5, event: { type: "text" } },
      { session: "s", journal: "j", seq: "1", event: { type: "text" } },
      { session: "s", journal: "j", seq: 1, event: { data: "x" } },
      { session: "s", journal: "j", seq: 1, event: "text" },
      { session: "s", seq: 1, event: { type: "text" } },
      { journal: "j", seq: 1, event: { type: "text" } },
    ],
  },
  state: { ok: { session: "s", state: {} }, bad: [{ session: "s" }, { session: "s", state: [] }, { state: {} }] },
  catalog: { ok: { session: "s", catalog: {} }, bad: [{ session: "s" }, { session: "s", catalog: null }, { catalog: {} }] },
  models: { ok: { models: [] }, bad: [{}, { models: {} }, { models: null }] },
  recent: { ok: { req: 1, items: [] }, bad: [{ req: 1 }, { req: 1, items: {} }, { req: "1", items: [] }] },
  changes: { ok: { req: 1, files: [] }, bad: [{ req: 1 }, { req: 1, files: "none" }, { files: [] }] },
  diff: { ok: { req: 1, path: "a", text: "" }, bad: [{ req: 1, path: "a" }, { req: 1, path: "a", text: 5 }, { req: 1, text: "" }, { path: "a", text: "" }] },
  ack: { ok: { req: 0, message: "" }, bad: [{ req: 1 }, { req: "1", message: "x" }, { req: 1, message: 1 }] },
  refused: { ok: { req: 0, reason: "" }, bad: [{ req: 1 }, { req: 1, reason: null }, { reason: "no" }] },
};

describe("parseFrame", () => {
  it.each(Object.entries(CASES))("takes a %s frame of the shape the client reads, and no other", (type, { ok, bad }) => {
    expect(parseFrame(frame({ type, ...ok }))).toEqual({ v: 1, type, ...ok });
    for (const fields of bad) expect(parseFrame(frame({ type, ...fields }))).toBeNull();
  });

  it("takes no frame of a type it does not know, of another version, or not an object", () => {
    for (const text of [frame({ type: "mystery" }), frame({ type: "toString" }), frame({ type: "constructor" }), frame({ type: "__proto__" }), frame({ type: 1 }), frame({})]) {
      expect(parseFrame(text)).toBeNull();
    }
    expect(parseFrame(JSON.stringify({ v: 2, type: "sessions", sessions: [] }))).toBeNull();
    for (const text of ["not json", "null", "[]", '"x"', "1"]) expect(parseFrame(text)).toBeNull();
  });

  it("takes a frame of exactly MAX_FRAME_BYTES, and none larger", () => {
    const head = frame({ type: "ack", req: 1, message: "" });
    const at = frame({ type: "ack", req: 1, message: "x".repeat(MAX_FRAME_BYTES - head.length) });
    expect(at.length).toBe(MAX_FRAME_BYTES);
    expect(parseFrame(at)).not.toBeNull();
    expect(parseFrame(frame({ type: "ack", req: 1, message: "x".repeat(MAX_FRAME_BYTES - head.length + 1) }))).toBeNull();
  });
});
