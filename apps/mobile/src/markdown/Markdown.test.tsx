import { render, screen } from "@testing-library/react-native";
import { StyleSheet } from "react-native";

import { TEXT_SIZES, type TextSize } from "../persist";
import { drawnBoxHeight, firstClippedPlace } from "../testing/textBox";
import { dark, light } from "../theme";
import { clearParsed } from "./blocks";
import { earlierBlocks, Markdown } from "./Markdown";
import * as parser from "./parse";

type Node = { props: Record<string, unknown>; parent: Node | null };

/** True when `node` or anything above it would act on a press. */
function pressable(node: Node | null): boolean {
  for (let n = node; n; n = n.parent) {
    const p = n.props;
    if (p.onPress || p.onLongPress || p.onPressIn || p.accessibilityRole === "link" || p.role === "link" || p.href) return true;
  }
  return false;
}

const style = (node: { props: Record<string, unknown> }) => StyleSheet.flatten(node.props.style as never) as Record<string, unknown>;

/** The colour a nested <Text> draws in: its own, else the nearest one above it. */
function colorOf(node: Node | null): unknown {
  for (let n = node; n; n = n.parent) {
    const color = style(n).color;
    if (color !== undefined) return color;
  }
  return undefined;
}

describe("markdown_is_inert (drawn)", () => {
  it("draws a link as its text and the URL in muted text, and nothing about it presses", async () => {
    await render(<Markdown text="Read [the guide](https://evil.example/x?y=1) first." />);
    const label = screen.getByText("the guide");
    const url = screen.getByText(/https:\/\/evil\.example\/x\?y=1/);
    expect([dark.muted, light.muted]).toContain(colorOf(url as unknown as Node));
    expect(pressable(label as unknown as Node)).toBe(false);
    expect(pressable(url as unknown as Node)).toBe(false);
    expect(screen.queryAllByRole("link")).toHaveLength(0);
  });

  it("draws HTML as the characters it is", async () => {
    const html = '<b>bold?</b><script>alert(1)</script><a href="https://x">x</a>';
    await render(<Markdown text={html} />);
    expect(screen.getByText(html)).toBeTruthy();
    expect(screen.queryAllByRole("link")).toHaveLength(0);
  });

  it("draws code blocks and inline code in monospace", async () => {
    await render(<Markdown text={"Run `cargo test` now.\n\n```sh\nmake gate && echo **done**\n```"} />);
    // A family React Native can load (the test platform is iOS), not a CSS list.
    expect(style(screen.getByText("make gate && echo **done**")).fontFamily).toBe("Menlo");
    expect(style(screen.getByText("cargo test")).fontFamily).toBe("Menlo");
  });

  it("draws bold, italic, headings, lists and quotes", async () => {
    await render(<Markdown text={"# Plan\n\nSome **strong** and *soft* words.\n\n- one\n2. two\n\n> said"} />);
    expect(style(screen.getByText("strong")).fontWeight).toBe("700");
    expect(style(screen.getByText("soft")).fontStyle).toBe("italic");
    expect([dark.accent, light.accent]).toContain(colorOf(screen.getByText("Plan") as unknown as Node));
    expect(screen.getByText("•")).toBeTruthy();
    expect(screen.getByText("one")).toBeTruthy();
    expect(screen.getByText("2.")).toBeTruthy();
    expect(screen.getByText("said")).toBeTruthy();
    expect(screen.queryByText(/\*\*/)).toBeNull();
  });

  it("draws the last 400 blocks of a reply, under a line saying the earlier ones are on the Mac", async () => {
    const text = Array.from({ length: 1_000 }, (_, i) => `para ${i}`).join("\n\n");
    for (const streaming of [false, true]) {
      await render(<Markdown text={text} streaming={streaming} />);
      expect(screen.getByText("para 999")).toBeTruthy();
      expect(screen.getByText("para 600")).toBeTruthy();
      expect(screen.queryByText("para 599")).toBeNull();
      const line = screen.getByText("600 earlier blocks of this reply are on the Mac");
      expect([dark.muted, light.muted]).toContain(style(line).color);
      // At the top: before the first block drawn.
      const texts = screen.container.queryAll((n) => n.type === "Text").map((n) => n.props.children as unknown);
      expect(texts.indexOf("600 earlier blocks of this reply are on the Mac")).toBe(0);
    }
    await render(<Markdown text="short" />);
    expect(screen.queryByText(/earlier blocks/)).toBeNull();
  });

  it("says one earlier block in the singular", async () => {
    expect(earlierBlocks(1)).toBe("1 earlier block of this reply is on the Mac");
    expect(earlierBlocks(2)).toBe("2 earlier blocks of this reply are on the Mac");
    const text = Array.from({ length: 401 }, (_, i) => `para ${i}`).join("\n\n");
    await render(<Markdown text={text} />);
    expect(screen.getByText("1 earlier block of this reply is on the Mac")).toBeTruthy();
    expect(screen.queryByText("para 0")).toBeNull();
  });

  it("draws a reply still streaming as Markdown too", async () => {
    await render(<Markdown text={"Some **strong** words\n\n```sh\nmake"} streaming />);
    expect(style(screen.getByText("strong")).fontWeight).toBe("700");
    expect(style(screen.getByText("make")).fontFamily).toBe("Menlo");
  });

  it("parses once per text, not once per render", async () => {
    const parse = jest.spyOn(parser, "parse");
    const view = await render(<Markdown text="**a**" />);
    await view.rerender(<Markdown text="**a**" />);
    expect(parse).toHaveBeenCalledTimes(1);
    parse.mockRestore();
  });

  it("finishing a reply draws none of its earlier blocks again", async () => {
    clearParsed();
    const text = "one\n\ntwo\n\nthree";
    const view = await render(<Markdown text={text} streaming />);
    const [one, two] = [screen.getByText("one"), screen.getByText("two")];
    await view.rerender(<Markdown text={text} streaming={false} />);
    expect(screen.getByText("one")).toBe(one); // the same node: not mounted again
    expect(screen.getByText("two")).toBe(two);
    expect(screen.getByText("three")).toBeTruthy();
  });

  it("finishing a reply parses only what its stream had not", async () => {
    clearParsed();
    const text = "one\n\ntwo\n\nthree";
    const view = await render(<Markdown text={text} streaming />);
    const parse = jest.spyOn(parser, "parse");
    await view.rerender(<Markdown text={text} streaming={false} />);
    expect(parse.mock.calls.map(([t]) => t)).toEqual(["three"]);
    parse.mockRestore();
  });

  it("draws a reply that never streamed with nothing but its blocks under the root", async () => {
    clearParsed();
    await render(<Markdown text={"one\n\ntwo"} />);
    const root = screen.toJSON() as { type: string; children: { type: string }[] };
    expect(root.type).toBe("View");
    expect(root.children).toHaveLength(2);
    expect(root.children.map((c) => c.type)).toEqual(["Text", "Text"]);
  });
});

describe("a long block while it streams", () => {
  type Host = { type: string; props: Record<string, unknown>; children: (Host | string)[]; parent: Host | null };
  const textOf = (n: Host | string): string => (typeof n === "string" ? n : n.children.map(textOf).join(""));
  /** The outermost <Text> nodes: each is one text view on the phone, laid out and drawn whole. */
  const views = (): Host[] =>
    (screen.container.queryAll((n) => n.type === "Text") as unknown as Host[]).filter((n) => n.parent?.type !== "Text");
  /** The characters of the text views that a re-render gave new props (or made): what draws again. */
  async function drawnAgain(rerender: () => Promise<void>): Promise<number> {
    const before = new Map(views().map((n) => [n, n.props] as const));
    await rerender();
    return views()
      .filter((n) => before.get(n) !== n.props)
      .reduce((sum, n) => sum + textOf(n).length, 0);
  }
  const chunk = (k: number) => `chunk ${String(k).padStart(6, "0")} ${"streamed text ".repeat(6)}`;
  /** 900 chunks: a block past 80 KB, the most the phone keeps of a reply. */
  const CHUNKS = 900;

  it.each([
    ["one paragraph with no line break", (body: string) => body],
    ["one paragraph of short lines", (body: string) => body.replace(/ (chunk)/g, "\n$1")],
    ["one code fence", (body: string) => `\`\`\`text\n${body.replace(/ (chunk)/g, "\n$1")}`],
    ["one code fence of one line", (body: string) => `\`\`\`\n${body}`],
  ])("draws again only a bounded part of %s, whatever its length", async (_, shape) => {
    clearParsed();
    let body = Array.from({ length: CHUNKS }, (_, k) => chunk(k)).join("");
    const view = await render(<Markdown text={shape(body)} streaming />);
    expect(body.length).toBeGreaterThan(80_000);
    let most = 0;
    for (let k = CHUNKS; k < CHUNKS + 30; k++) {
      body += chunk(k);
      most = Math.max(most, await drawnAgain(() => view.rerender(<Markdown text={shape(body)} streaming />)));
    }
    expect(most).toBeLessThanOrEqual(4_096);
    // Not a character lost, nor one added: the text views hold the block's text, in order.
    const shown = views().map(textOf).join("\n").replace(/\s+/g, " ").trim();
    expect(shown).toBe(shape(body).replace(/^```\w*\n/, "").replace(/\s+/g, " ").trim());
  });

  it("keeps every span's look across the pieces, chunk after chunk", async () => {
    clearParsed();
    const marked = (k: number) => (k % 50 === 0 ? `**bold ${k}** and \`code ${k}\` ` : chunk(k));
    let body = Array.from({ length: CHUNKS }, (_, k) => marked(k)).join("");
    const view = await render(<Markdown text={body} streaming />);
    for (let k = CHUNKS; k < CHUNKS + 120; k++) {
      body += marked(k);
      await view.rerender(<Markdown text={body} streaming />);
    }
    expect(views().length).toBeGreaterThan(10);
    expect(screen.queryByText(/\*\*|`/)).toBeNull();
    for (let k = 0; k < CHUNKS + 120; k += 50) {
      expect(style(screen.getByText(`bold ${k}`)).fontWeight).toBe("700");
      expect(style(screen.getByText(`code ${k}`)).fontFamily).toBe("Menlo");
    }
  });

  it("keeps a code block selectable in every piece, and draws it as one text view once the reply is done", async () => {
    clearParsed();
    const text = `\`\`\`\n${Array.from({ length: CHUNKS }, (_, k) => chunk(k)).join("\n")}\n\`\`\``;
    const view = await render(<Markdown text={text} streaming />);
    expect(views().length).toBeGreaterThan(10);
    for (const n of views()) expect(n.props.selectable).toBe(true);
    await view.rerender(<Markdown text={text} streaming={false} />);
    expect(views()).toHaveLength(1);
    expect(views()[0]?.props.selectable).toBe(true);
    expect(textOf(views()[0] as Host)).toBe(text.slice(4, -4));
  });
});

describe("a reply's last line", () => {
  type Host = { type: string; props: Record<string, unknown>; parent: Host | null };
  /** Each text view a reply draws (an outer <Text>), by the look it lays out with. */
  const textViews = () => {
    const looks = new Map<string, Record<string, unknown>>();
    for (const n of screen.container.queryAll((x) => x.type === "Text") as unknown as Host[]) {
      if (n.parent?.type === "Text") continue;
      const look = style(n);
      looks.set(JSON.stringify([look.lineHeight, look.paddingTop, look.paddingBottom]), look);
    }
    return [...looks.values()];
  };
  it("fits a 56-line paragraph whole where the simulator drew it with its last line cut", async () => {
    await render(<Markdown text={"word ".repeat(400)} />);
    const [look, ...more] = textViews();
    expect(more).toHaveLength(0);
    expect(look?.lineHeight).toBe(18);
    // A text 7,184.33 points down a transcript: layout gave it a frame of 1,007.99951 points (the
    // simulator logged that height for the cut reply), and its 56 lines need 1,008.
    const top = Math.fround(21_553 / 3);
    expect(drawnBoxHeight({ lineHeight: 18 }, 56, top, 3)).toBe(1007.99951171875);
    expect(drawnBoxHeight(look ?? {}, 56, top, 3)).toBeGreaterThanOrEqual(56 * 18);
  });

  const every = "# Title\n\n## Part\n\n### Step\n\nSome **strong** words.\n\n- one\n- two\n\n> said\n\n```\ncode\n```";
  const long = (k: number) => `word${k} `.repeat(600);

  it.each([
    ["every block of a finished reply", (size: TextSize) => <Markdown text={every} size={size} cut={1} />],
    ["a long quote while it streams, in pieces", (size: TextSize) => <Markdown text={`> ${long(1)}`} size={size} streaming />],
    ["a long paragraph while it streams, in pieces", (size: TextSize) => <Markdown text={long(2)} size={size} streaming />],
    ["a long code block while it streams, in pieces", (size: TextSize) => <Markdown text={`\`\`\`\n${long(3)}`} size={size} streaming />],
  ])("is drawn whole wherever layout puts it: %s", async (_, reply) => {
    for (const size of TEXT_SIZES) {
      clearParsed();
      await render(reply(size));
      const looks = textViews();
      expect(looks.length).toBeGreaterThan(0);
      for (const look of looks) {
        expect(look.lineHeight).toBeGreaterThan(0);
        // iOS clips, rather than wraps, a last line its box is a float step too short for.
        for (const lines of [1, 56]) expect({ lines, at: firstClippedPlace(look, lines) }).toEqual({ lines, at: null });
      }
    }
  });
});
