// The store itself (core.ts): the sessions list and its rows, a reset, the answers and replies from
// the phone, the Task strip, the session in front, which sessions have ended, the link's state and
// failures, drafts and the texts sent. A session's view is in views.test.ts, the feed from a client
// in feed.test.ts and the hooks in hooks.test.ts.
import { MAX_SESSION_ROWS, type SessionInfo, type ToPhone } from "../protocol";
import type { BatchItem } from "../client/HubClient";
import { createOctetStore, hasEnded, octetStore, type OctetStore } from ".";
import { initialData } from "./core";
import { cachedBytes, clearParsed, doneBlocks } from "../markdown/blocks";
import { hideToast, showToast, toastStore } from "../toast";
import { M, applyFor, k, keyed } from "../testing/keys";
import { info } from "../testing/builders";
import { sessions, journalEvent, text, user, subscribedFrom, stateFrame, resetSeqs } from "../testing/storeRig";

let store: OctetStore;
/** Mac M's frames, applied as its feed applies them. */
const applyM = (frames: readonly BatchItem[]): string[] => applyFor(store, M, keyed(frames));

beforeEach(() => {
  resetSeqs();
  store = createOctetStore();
});
const view = (id: string) => {
  const v = store.getState().bySession.get(k(id));
  if (!v) throw new Error(`no view for ${id}`);
  return v;
};

describe("reset", () => {
  it("forgets the sessions, their transcripts and the connection state, and keeps working", () => {
    applyM([sessions(info("a")), subscribedFrom("a", "start"), text("a", "hello")]);
    store.getState().setHub(M, "ready");
    store.getState().reset();
    expect(store.getState().sessions).toEqual([]);
    expect(store.getState().bySession.size).toBe(0);
    expect(store.getState().hubs.size).toBe(0);
    applyM([sessions(info("b"))]);
    expect(store.getState().sessions.map((s) => s.id)).toEqual([k("b")]);
  });

  it("a reset puts every data field back as a new store has it", () => {
    applyM([sessions(info("a"))]);
    store.getState().setTaskOpen(true);
    store.getState().reset();
    const fresh = initialData();
    for (const key of Object.keys(fresh) as (keyof typeof fresh)[]) expect([key, store.getState()[key]]).toEqual([key, fresh[key]]);
  });

  it("a store made without onReset touches no cache", () => {
    clearParsed();
    doneBlocks("kept");
    createOctetStore().getState().reset();
    expect(cachedBytes()).toBeGreaterThan(0);
    clearParsed();
  });

  it("calls onReset with the Mac before it forgets that Mac's part", () => {
    const seen: [string | undefined, number][] = [];
    const own = createOctetStore({ onReset: (mac) => seen.push([mac, own.getState().sessions.length]) });
    applyFor(own, M, keyed([sessions(info("a"))]));
    own.getState().reset(M);
    own.getState().reset();
    expect(seen).toEqual([
      [M, 1],
      [undefined, 0],
    ]);
  });

  it("the app's store, reset, forgets the parsed replies and takes down the toast of that Mac", () => {
    clearParsed();
    doneBlocks("kept");
    showToast("1-2 needs approval", () => {}, "View", M);
    octetStore.getState().reset("m00000009");
    expect(toastStore.getState().toast).not.toBeNull();
    expect(cachedBytes()).toBe(0);
    octetStore.getState().reset(M);
    expect(toastStore.getState().toast).toBeNull();
    hideToast();
  });
});

describe("the models a new session may use", () => {
  const models = (...selections: string[]): ToPhone => ({
    v: 1,
    type: "models",
    models: selections.map((selection) => ({ engine: "claude", selection, name: selection, id: "" })),
  });
  const of = (mac: string) => store.getState().models.get(mac)?.map((m) => m.selection);

  it("are each Mac's own, replaced by its next list, and the same object while that says the same", () => {
    applyM([models("opus")]);
    applyFor(store, "m00000009", [models("sonnet")]);
    expect([of(M), of("m00000009")]).toEqual([["opus"], ["sonnet"]]);
    const before = store.getState().models;
    applyM([models("opus")]);
    expect(store.getState().models).toBe(before);
    applyM([models("fable"), models("opus", "haiku")]);
    expect([of(M), of("m00000009")]).toEqual([["opus", "haiku"], ["sonnet"]]);
  });

  it("stay while the link is down, and go with their Mac", () => {
    applyM([models("opus")]);
    applyFor(store, "m00000009", [models("sonnet")]);
    store.getState().setHub(M, "offline");
    expect(of(M)).toEqual(["opus"]);
    store.getState().reset(M);
    expect([of(M), of("m00000009")]).toEqual([undefined, ["sonnet"]]);
  });
});

describe("a question answered from the phone", () => {
  const question = (id: string, extra: Partial<SessionInfo> = {}) => info(id, { question: true, ...extra });

  it("is cleared from the row at once, and the row is a new object", () => {
    applyM([sessions(question("a"), question("b"))]);
    const before = store.getState().sessions;
    store.getState().markAnswered(k("a"));
    const after = store.getState().sessions;
    expect(after[0]?.question).toBeUndefined();
    expect(after[1]).toBe(before[1]);
  });

  it("stays cleared through rows that still say question (the Mac has not caught up), but not through a new question", () => {
    applyM([sessions(question("a"))]);
    store.getState().markAnswered(k("a"));
    applyM([sessions(question("a", { last_activity: 5 }))]);
    expect(store.getState().sessions[0]?.question).toBeUndefined();
    expect(store.getState().sessions[0]?.last_activity).toBe(5);
    // The Mac caught up (its row has no question); the next question is a new one.
    applyM([sessions(info("a", { last_activity: 6 }))]);
    applyM([sessions(question("a", { last_activity: 9 }))]);
    expect(store.getState().sessions[0]?.question).toBe(true);
  });

  it("keeps the row's identity while a stale question row repeats", () => {
    applyM([sessions(question("a"))]);
    store.getState().markAnswered(k("a"));
    const row = store.getState().sessions;
    applyM([sessions(question("a"))]);
    expect(store.getState().sessions).toBe(row);
  });

  it("marks nothing for a session that is not asking: a later question must still show", () => {
    applyM([sessions(info("a"))]);
    store.getState().markAnswered(k("a"));
    store.getState().markAnswered(k("missing"));
    applyM([sessions(question("a"))]);
    expect(store.getState().sessions[0]?.question).toBe(true);
  });

  it("forgets the mark when the link to the Mac is ready again: the fresh list is the truth", () => {
    store.getState().setHub(M, "ready");
    applyM([sessions(question("a"))]);
    store.getState().markAnswered(k("a"));
    store.getState().setHub(M, "connecting");
    // Still marked while the link is down.
    expect(store.getState().answered.has(k("a"))).toBe(true);
    store.getState().setHub(M, "ready");
    expect(store.getState().answered.size).toBe(0);
    applyM([sessions(question("a"))]);
    expect(store.getState().sessions[0]?.question).toBe(true);
    // A ready that was ready already forgets nothing.
    store.getState().markAnswered(k("a"));
    store.getState().setHub(M, "ready");
    expect(store.getState().answered.has(k("a"))).toBe(true);
  });

  it("forgets the mark when the session leaves the list, and on reset", () => {
    applyM([sessions(question("a"))]);
    store.getState().markAnswered(k("a"));
    applyM([sessions(info("b"))]);
    applyM([sessions(question("a"))]);
    expect(store.getState().sessions.find((s) => s.id === k("a"))?.question).toBe(true);
    store.getState().markAnswered(k("a"));
    store.getState().reset();
    applyM([sessions(question("a"))]);
    expect(store.getState().sessions[0]?.question).toBe(true);
  });
});

describe("asking to reply", () => {
  it("is one session at a time, cleared by null and by reset", () => {
    expect(store.getState().replyTo).toBeNull();
    store.getState().setReplyTo("a");
    expect(store.getState().replyTo).toBe("a");
    store.getState().setReplyTo("b");
    expect(store.getState().replyTo).toBe("b");
    store.getState().setReplyTo(null);
    expect(store.getState().replyTo).toBeNull();
    store.getState().setReplyTo("a");
    store.getState().reset();
    expect(store.getState().replyTo).toBeNull();
  });
});

describe("the sessions list", () => {
  it("is updated by a sessions frame", () => {
    applyM([sessions(info("a"), info("b", { goal: "ship it" }))]);
    expect(store.getState().sessions.map((s) => s.id)).toEqual([k("a"), k("b")]);
    expect(store.getState().sessions[1]?.goal).toBe("ship it");
  });

  it("keeps identity for sessions that did not change", () => {
    applyM([sessions(info("a"), info("b"))]);
    const before = store.getState().sessions;
    applyM([sessions(info("a"), info("b"))]);
    expect(store.getState().sessions).toBe(before);
    applyM([sessions(info("a"), info("b", { phase: "running" }))]);
    const after = store.getState().sessions;
    expect(after).not.toBe(before);
    expect(after[0]).toBe(before[0]);
    expect(after[1]).not.toBe(before[1]);
  });

  it("keeps a row's usage as clean text, and its question only when it is true", () => {
    const raw = [
      info("a", { usage: "5h \u001b[1m12%\u0007 · week 3%", question: true }),
      info("b", { usage: "é".repeat(5_000) }),
      { ...info("c"), usage: 7, question: "yes" },
      info("d", { question: false }),
    ] as unknown as SessionInfo[];
    applyM([sessions(...raw)]);
    const [a, b, c, d] = store.getState().sessions;
    expect(a).toMatchObject({ usage: "5h 12% · week 3%", question: true });
    expect(b?.usage).toBe("é".repeat(200));
    expect(c?.usage).toBeNull();
    expect(c && "question" in c).toBe(false);
    expect(d && "question" in d).toBe(false);
    // The same usage and question keep the row; a change makes a new one.
    const before = store.getState().sessions;
    applyM([sessions(...raw)]);
    expect(store.getState().sessions).toBe(before);
    applyM([sessions(info("a", { usage: "5h 13% · week 3%", question: true }), ...raw.slice(1))]);
    expect(store.getState().sessions[0]).not.toBe(before[0]);
    expect(store.getState().sessions[1]).toBe(before[1]);
    applyM([sessions(info("a", { usage: "5h 13% · week 3%" }), ...raw.slice(1))]);
    expect(store.getState().sessions[0]?.question).toBeUndefined();
  });

  it("cleans the strings and skips entries without an id", () => {
    const junk = [info("a", { now: "Running \u001b[1mls\u0007", workspace: "/w".repeat(100_000) }), { engine: "claude" }, null, 5] as unknown as SessionInfo[];
    applyM([sessions(...junk)]);
    const [only, ...rest] = store.getState().sessions;
    expect(rest).toEqual([]);
    expect(only?.now).toBe("Running ls");
    expect((only?.workspace ?? "").length).toBeLessThan(10_000);
  });

  it(`keeps at most MAX_SESSION_ROWS (${MAX_SESSION_ROWS}) rows, the protocol's own bound`, () => {
    applyM([sessions(...Array.from({ length: MAX_SESSION_ROWS + 30 }, (_, i) => info(`s${i}`)))]);
    expect(store.getState().sessions).toHaveLength(MAX_SESSION_ROWS);
    expect(store.getState().sessions.at(-1)?.id).toBe(k(`s${MAX_SESSION_ROWS - 1}`));
  });
});

describe("several sessions frames of a Mac in one batch", () => {
  /** A row whose fields count how often they are read. */
  const counted = (id: string, reads: { n: number }, extra: Partial<SessionInfo> = {}): SessionInfo => {
    const row = info(id, extra) as unknown as Record<string, unknown>;
    for (const key of ["engine", "workspace", "mode", "phase", "goal", "now", "usage"]) {
      const value = row[key];
      Object.defineProperty(row, key, {
        enumerable: true,
        get: () => {
          reads.n += 1;
          return value;
        },
      });
    }
    return row as unknown as SessionInfo;
  };

  it("reconciles only the last: the rows of the frames before it are never cleaned", () => {
    const early = { n: 0 };
    const last = { n: 0 };
    // Keyed already, as the feed hands them over (a spread would read every field).
    const frames = (n: number, reads: { n: number }) => sessions(...Array.from({ length: 50 }, (_, i) => counted(k(`s${i}`), reads, { now: `step ${n}` })));
    applyFor(store, M, [frames(1, early), frames(2, early), stateFrame(k("s0")), frames(3, last)]);
    expect(early.n).toBe(0);
    expect(last.n).toBeGreaterThan(0);
    expect(store.getState().sessions).toHaveLength(50);
    expect(store.getState().sessions[0]?.now).toBe("step 3");
    // The state frame between them still landed.
    expect(view("s0").state?.phase).toBe("idle");
  });

  it("a session listed only in an earlier frame of the batch neither starts nor ends anything", () => {
    applyM([sessions(info("a"))]);
    const ended = applyM([sessions(info("a"), info("b")), sessions(info("a"))]);
    expect(ended).toEqual([]);
    expect(store.getState().sessions.map((s) => s.id)).toEqual([k("a")]);
  });

  it("an answered question still shows again when an earlier frame of the batch caught the Mac up", () => {
    const question = (extra: Partial<SessionInfo> = {}) => info("a", { question: true, ...extra });
    applyM([sessions(question())]);
    store.getState().markAnswered(k("a"));
    // Caught up (no question), then a new question, in one batch: the new one must show.
    applyM([sessions(info("a", { last_activity: 6 })), sessions(question({ last_activity: 9 }))]);
    expect(store.getState().sessions[0]?.question).toBe(true);
    // And one that left the list in an earlier frame of the batch is forgotten too.
    store.getState().markAnswered(k("a"));
    applyM([sessions(info("b")), sessions(question({ last_activity: 12 }), info("b"))]);
    expect(store.getState().sessions[0]?.question).toBe(true);
    // A batch that never catches up keeps the mark.
    store.getState().markAnswered(k("a"));
    applyM([sessions(question({ last_activity: 13 })), sessions(question({ last_activity: 14 }))]);
    expect(store.getState().sessions[0]?.question).toBeUndefined();
  });

  it("each Mac's last frame counts, and one Mac's frames never touch another's rows", () => {
    const other = "m00000002";
    store.getState().applyBatches([
      { mac: M, frames: keyed([sessions(info("a", { now: "1" })), sessions(info("a", { now: "2" }))]) },
      { mac: other, frames: [sessions({ ...info("b"), id: `${other}/b` }), sessions({ ...info("b", { now: "x" }), id: `${other}/b` })] },
    ]);
    expect(store.getState().sessions.map((s) => [s.id, s.now])).toEqual([
      [k("a"), "2"],
      [`${other}/b`, "x"],
    ]);
  });
});

describe("a row the hub shortened to fit the frame", () => {
  const summary = { action: "Run Bash", command: "cargo test", files: [], scope: "this call" };
  const frontApproval = (extra: Partial<SessionInfo> = {}) => info("a", { approvals: 1, approval: { id: 4, summary }, ...extra });

  it("keeps the approval's gist it knew while the count says an approval still waits", () => {
    applyM([sessions(frontApproval())]);
    const before = store.getState().sessions;
    // Under pressure the hub drops the gist and keeps the count: not sent is not cleared.
    applyM([sessions(info("a", { approvals: 1 }))]);
    expect(store.getState().sessions[0]?.approval).toEqual({ id: 4, summary });
    expect(store.getState().sessions).toBe(before);
    // One more behind it: the front is the same one.
    applyM([sessions(info("a", { approvals: 2, last_activity: 3 }))]);
    expect(store.getState().sessions[0]?.approval).toEqual({ id: 4, summary });
    expect(store.getState().sessions[0]?.last_activity).toBe(3);
  });

  it("drops it when the count says none waits, or fell (the front was likely answered)", () => {
    applyM([sessions(frontApproval())]);
    applyM([sessions(info("a"))]);
    expect(store.getState().sessions[0]?.approval).toBeUndefined();
    applyM([sessions(frontApproval({ approvals: 2 }))]);
    applyM([sessions(info("a", { approvals: 1 }))]);
    expect(store.getState().sessions[0]?.approval).toBeUndefined();
  });

  it("takes a gist that is sent, and drops one sent malformed: only an absent field is not sent", () => {
    applyM([sessions(frontApproval())]);
    applyM([sessions(frontApproval({ approval: { id: 5, summary } }))]);
    expect(store.getState().sessions[0]?.approval?.id).toBe(5);
    applyM([sessions(info("a", { approvals: 1, approval: null }))]);
    expect(store.getState().sessions[0]?.approval).toBeUndefined();
    // Nothing known before: nothing to keep.
    applyM([sessions(info("b", { approvals: 1 }))]);
    expect(store.getState().sessions[0]?.approval).toBeUndefined();
  });

  it("shows a usage, NOW or goal line the hub left out as not there: the Mac sends no null for a cleared one", () => {
    applyM([sessions(info("a", { usage: "5h 12%", now: "Running ls", goal: "ship it" }))]);
    applyM([sessions(info("a"))]);
    const [a] = store.getState().sessions;
    expect(a?.usage).toBeUndefined();
    expect(a?.now).toBeUndefined();
    expect(a?.goal).toBeUndefined();
  });
});

describe("approval ids reused by a new vendor process", () => {
  const withJournals = (journals: string[]): ToPhone => ({ v: 1, type: "subscribed", session: "a", from: "cursor", journals });
  const reused = stateFrame("a", { approvals: [{ id: 1, summary: { action: "again", files: [], scope: "once" } }] });
  const idsOf = () => store.getState().bySession.get(k("a"))?.approvals.map((x) => x.id);

  beforeEach(() => {
    applyM([
      sessions(info("a")),
      subscribedFrom("a", "start"),
      journalEvent("a", { type: "approval", data: { id: 1, detail: "{}", summary: { action: "first", files: [], scope: "once" } } }),
      journalEvent("a", { type: "approval_closed", data: 1 }),
    ]);
  });

  it("stays closed across a resume that lists the same journals", () => {
    applyM([withJournals(["j1"]), reused]);
    expect(idsOf()).toEqual([]);
  });

  it("shows again once the session's journal list changed", () => {
    applyM([withJournals(["j1", "j2"]), reused]);
    expect(idsOf()).toEqual([1]);
  });
});

describe("the Task strip's open state", () => {
  it("is closed at first, kept for the run, and closed again by reset", () => {
    expect(store.getState().taskOpen).toBe(false);
    store.getState().setTaskOpen(true);
    expect(store.getState().taskOpen).toBe(true);
    store.getState().reset();
    expect(store.getState().taskOpen).toBe(false);
  });
});

describe("current", () => {
  it("holds a Mac only for a list heard over a ready link, since it was last ready", () => {
    const current = () => store.getState().current.has(M);
    applyM([sessions(info("a"))]);
    expect(current()).toBe(false); // no link yet: a list, but not one heard while ready
    store.getState().setHub(M, "ready");
    expect(current()).toBe(false);
    applyM([sessions(info("a"))]);
    expect(current()).toBe(true);
    // The app goes to the background: the list stays, but it is from before.
    store.getState().setHub(M, "offline");
    expect(current()).toBe(false);
    expect(store.getState().listed.has(M)).toBe(true);
    applyM([sessions(info("a"))]); // flushed as the link stopped
    expect(current()).toBe(false);
    store.getState().setHub(M, "ready");
    expect(current()).toBe(false);
    applyM([user("a", "x")]);
    expect(current()).toBe(false); // only a list counts
    applyM([sessions()]);
    expect(current()).toBe(true);
    store.getState().reset(M);
    expect(current()).toBe(false);
  });
});

describe("hasEnded", () => {
  it("is false before the Mac has listed: not told yet is not ended", () => {
    expect(hasEnded(store.getState(), k("a"))).toBe(false);
  });

  it("is false for a listed session, true for one its Mac's list does not hold", () => {
    applyM([sessions(info("a"))]);
    expect(hasEnded(store.getState(), k("a"))).toBe(false);
    expect(hasEnded(store.getState(), k("b"))).toBe(true);
    // Another Mac's list says nothing of this one's.
    expect(hasEnded(store.getState(), "m00000009/b")).toBe(false);
  });

  it("is true for a session whose view is kept as ended", () => {
    applyM([sessions(info("a")), subscribedFrom("a", "start")]);
    applyM([sessions()]);
    expect(store.getState().bySession.get(k("a"))?.ended).toBe(true);
    expect(hasEnded(store.getState(), k("a"))).toBe(true);
  });

  it("is false for a string that is no key", () => {
    applyM([sessions()]);
    expect(hasEnded(store.getState(), "a")).toBe(false);
  });
});

describe("ids the hub chooses", () => {
  it("cannot reach Object.prototype", () => {
    const ids = ["constructor", "__proto__", "toString", "hasOwnProperty"];
    for (const id of ids) applyM([sessions(info(id)), user(id, `hi ${id}`)]);
    for (const id of ids) {
      expect(view(id).transcript.entries).toMatchObject([{ text: `hi ${id}` }]);
    }
    expect(store.getState().bySession.has(k("valueOf"))).toBe(false);
    expect(({} as Record<string, unknown>).polluted).toBeUndefined();
    expect(Object.prototype.hasOwnProperty.call(Object.prototype, "entries")).toBe(false);
  });

});

describe("enums and numbers in the sessions list", () => {
  it("replaces a bad mode or phase, drops a bad engine, clamps approvals", () => {
    const bad = [
      info("a", { mode: "yolo" as never, phase: "flying" as never, approvals: -3 }),
      info("b", { engine: "gpt9" as never }),
      info("c", { approvals: 1e12 }),
      info("d", { approvals: 2.7 }),
    ];
    applyM([sessions(...bad)]);
    const list = store.getState().sessions;
    expect(list.map((x) => x.id)).toEqual([k("a"), k("c"), k("d")]);
    expect(list[0]).toMatchObject({ mode: "ask", phase: "idle", approvals: 0 });
    expect(list[1]?.approvals).toBeLessThanOrEqual(1_000_000);
    expect(list[2]?.approvals).toBe(2);
  });
});

describe("hub state and failures", () => {
  it("keeps the hub state", () => {
    expect(store.getState().hubs.get(M)).toBeUndefined();
    store.getState().setHub(M, "ready");
    expect(store.getState().hubs.get(M)).toBe("ready");
  });

  it("clears a failure when the session is listed again, and keeps one still unlisted or listed all along", () => {
    applyM([sessions(info("b"))]);
    store.getState().subscribeFailed(k("a"), "No such session");
    store.getState().subscribeFailed(k("b"), "Not allowed");
    applyM([sessions(info("b"), info("c"))]);
    expect(view("a").failed).toBe("No such session");
    expect(view("b").failed).toBe("Not allowed"); // listed all along: a list frame is not a new start
    applyM([sessions(info("a"), info("b"))]);
    expect(view("a").failed).toBeNull();
    expect(view("b").failed).toBe("Not allowed");
  });

  it("marks a session failed", () => {
    applyM([user("a", "x")]);
    store.getState().subscribeFailed(k("a"), "Not allowed");
    expect(view("a").failed).toBe("Not allowed");
    expect(view("a").transcript.entries).toHaveLength(1);
  });
});

describe("drafts", () => {
  it("keeps a session's unsent first prompt until it is taken, once", () => {
    store.getState().setDraft("a", "hello");
    expect(store.getState().drafts.get("a")).toBe("hello");
    expect(store.getState().takeDraft("a")).toBe("hello");
    expect(store.getState().takeDraft("a")).toBe("");
    expect(store.getState().drafts.has("a")).toBe(false);
  });

  it("holds at most 16, dropping the oldest, and a new draft for a session replaces its old one", () => {
    for (let i = 0; i < 20; i++) store.getState().setDraft(`s${i}`, `t${i}`);
    expect(store.getState().drafts.size).toBe(16);
    expect(store.getState().drafts.has("s3")).toBe(false);
    expect(store.getState().drafts.has("s4")).toBe(true);
    store.getState().setDraft("s4", "again");
    store.getState().setDraft("new", "x");
    expect(store.getState().drafts.size).toBe(16);
    expect(store.getState().drafts.get("s4")).toBe("again");
    expect(store.getState().drafts.has("s5")).toBe(false); // s4 was refreshed, so s5 was the oldest
  });

  it("is cleared by reset", () => {
    store.getState().setDraft("a", "hello");
    store.getState().reset();
    expect(store.getState().drafts.size).toBe(0);
  });
});

describe("the texts sent from this phone, for ↑", () => {
  it("keeps each session's, newest last, at most 20, and skips a repeat of the last", () => {
    for (let i = 0; i < 25; i++) store.getState().remember("a", `t${i}`);
    const a = store.getState().sent.get("a") ?? [];
    expect(a).toHaveLength(20);
    expect(a[0]).toBe("t5");
    expect(a[19]).toBe("t24");
    store.getState().remember("a", "t24");
    expect(store.getState().sent.get("a")).toHaveLength(20);
    expect(store.getState().sent.get("b")).toBeUndefined();
  });

  it("keeps at most 16 sessions', dropping the one sent to longest ago", () => {
    for (let i = 0; i < 20; i++) store.getState().remember(`s${i}`, "x");
    expect(store.getState().sent.size).toBe(16);
    expect(store.getState().sent.has("s3")).toBe(false);
    store.getState().remember("s4", "again");
    store.getState().remember("new", "x");
    expect(store.getState().sent.has("s4")).toBe(true);
    expect(store.getState().sent.has("s5")).toBe(false);
  });

  it("is cleared by reset: an unpaired phone keeps none of them", () => {
    store.getState().remember("a", "hello");
    store.getState().reset();
    expect(store.getState().sent.size).toBe(0);
  });
});
