// Draws `parse`'s blocks. Every string is a <Text> child: nothing is interpreted, nothing opens.
// A link is its text and, beside it in muted text, its URL; no part of it can be pressed.
import { memo, useMemo, type ReactNode } from "react";
import { StyleSheet, Text, View } from "react-native";

import { DEFAULT_SETTINGS, type TextSize } from "../persist";
import { LAST_LINE_ROOM, sizedStyles, transcriptText } from "../sizedStyles";
import { radius, spacing, type, useTheme, type Theme } from "../theme";
import { closedPieces, doneBlocks, streamBlocks } from "./blocks";
import type { Block, Span } from "./parse";

/** The transcript's text at `size` (`Aa`): monospace, 5 points of leading. Each text view holds
 * its last line whole (`LAST_LINE_ROOM`); the spans inside one need no room of their own. */
function makeStyles(theme: Theme, size: TextSize) {
  const body = transcriptText(size);
  const view = { ...body, ...LAST_LINE_ROOM };
  return StyleSheet.create({
    root: { gap: spacing.sm },
    text: { ...view, color: theme.fg },
    bold: { fontWeight: "700" },
    italic: { fontStyle: "italic" },
    code: { ...body, color: theme.fg, backgroundColor: theme.panel },
    url: { color: theme.muted },
    h1: { ...type.title, ...LAST_LINE_ROOM, color: theme.accent },
    h2: { fontSize: 18, lineHeight: 24, ...LAST_LINE_ROOM, fontWeight: "700", color: theme.accent },
    h3: { ...view, fontWeight: "700", color: theme.accent },
    block: {
      backgroundColor: theme.panel,
      borderColor: theme.edge,
      borderWidth: StyleSheet.hairlineWidth,
      borderRadius: radius.sm,
      padding: spacing.sm,
    },
    codeText: { ...view, color: theme.fg },
    item: { flexDirection: "row", gap: spacing.sm },
    marker: { ...view, color: theme.muted, minWidth: 16 },
    itemText: { ...view, color: theme.fg, flex: 1 },
    quote: { borderLeftWidth: 3, borderLeftColor: theme.edge, paddingLeft: spacing.md },
    quoteText: { ...view, color: theme.muted },
    rest: { ...type.caption, ...LAST_LINE_ROOM, color: theme.muted },
  });
}

type Styles = ReturnType<typeof makeStyles>;
const stylesFor = sizedStyles(makeStyles);

/** What a reply says, at its top, in place of the earlier blocks it does not draw. */
export const earlierBlocks = (n: number): string =>
  n === 1 ? "1 earlier block of this reply is on the Mac" : `${n} earlier blocks of this reply are on the Mac`;

/** The spans of a block as nested <Text>; a link's URL follows its text, muted. */
function spans(list: readonly Span[], s: Styles): ReactNode[] {
  const out: ReactNode[] = [];
  list.forEach((span, i) => {
    const look = [span.bold ? s.bold : null, span.italic ? s.italic : null, span.code ? s.code : null];
    out.push(
      <Text key={i} style={look}>
        {span.text}
      </Text>,
    );
    if (span.url !== undefined) {
      out.push(
        <Text key={`${i}url`} style={s.url}>
          {` (${span.url})`}
        </Text>,
      );
    }
  });
  return out;
}

const BlockView = memo(function BlockView({ block, s }: { block: Block; s: Styles }) {
  switch (block.type) {
    case "paragraph":
      return <Text style={s.text}>{spans(block.spans, s)}</Text>;
    case "heading":
      return <Text style={block.level === 1 ? s.h1 : block.level === 2 ? s.h2 : s.h3}>{spans(block.spans, s)}</Text>;
    case "code":
      return (
        <View style={s.block}>
          <Text selectable style={s.codeText}>
            {block.text}
          </Text>
        </View>
      );
    case "list":
      return (
        <View>
          {block.items.map((item, i) => (
            <View key={i} style={[s.item, { paddingLeft: item.depth * spacing.lg }]}>
              <Text style={s.marker}>{item.marker}</Text>
              <Text style={s.itemText}>{spans(item.spans, s)}</Text>
            </View>
          ))}
        </View>
      );
    case "quote":
      return (
        <View style={s.quote}>
          <Text style={s.quoteText}>{spans(block.spans, s)}</Text>
        </View>
      );
  }
});

// A streaming reply's newest blocks are parsed again with every chunk. A paragraph, quote or code
// block among them is drawn in pieces (`pieceEnds`), each its own text view, under the same look
// as one: a piece whose text did not change does not draw again, so a chunk draws its last piece,
// not the whole block, however long the block has grown. The pieces before the last are kept
// from chunk to chunk (`closedPieces`), so a chunk cuts only what came since.

/** The spans of `list` over its plain-text range [from, to): a span's URL goes with its end. */
function spansIn(list: readonly Span[], from: number, to: number): Span[] {
  const out: Span[] = [];
  let at = 0;
  for (const span of list) {
    const end = at + span.text.length;
    if (end > from && at < to) {
      const whole = at >= from && end <= to;
      out.push(whole ? span : { ...span, text: span.text.slice(Math.max(0, from - at), to - at), url: end <= to ? span.url : undefined });
    }
    if (end >= to) break;
    at = end;
  }
  return out;
}

/** A piece's spans without the line break it ends with: the next piece starts a line anyway. */
function trimBreak(spans: Span[]): Span[] {
  const last = spans[spans.length - 1];
  if (!last?.text.endsWith("\n")) return spans;
  return [...spans.slice(0, -1), { ...last, text: last.text.slice(0, -1) }];
}

const sameSpans = (a: readonly Span[], b: readonly Span[]): boolean =>
  a === b ||
  (a.length === b.length &&
    a.every((x, i) => {
      const y = b[i];
      return y !== undefined && x.text === y.text && x.bold === y.bold && x.italic === y.italic && x.code === y.code && x.url === y.url;
    }));

/** One piece of a block's text: drawn again only when its text or its look changed. */
const SpansPiece = memo(
  function SpansPiece({ list, style, s }: { list: Span[]; style: Styles["text"]; s: Styles }) {
    return <Text style={style}>{spans(list, s)}</Text>;
  },
  (a, b) => a.style === b.style && a.s === b.s && sameSpans(a.list, b.list),
);

const CodePiece = memo(function CodePiece({ text, s }: { text: string; s: Styles }) {
  return (
    <Text selectable style={s.codeText}>
      {text}
    </Text>
  );
});

/** A growing paragraph or quote, in pieces. */
function SpansPieces({ block, s }: { block: Block & { type: "paragraph" | "quote" }; s: Styles }) {
  const list = block.spans;
  const plain = list.length === 1 ? (list[0]?.text ?? "") : list.map((x) => x.text).join("");
  const { parts, end } = closedPieces("spans", plain, (from, to) => trimBreak(spansIn(list, from, to)));
  const style = block.type === "quote" ? s.quoteText : s.text;
  if (parts.length === 0) return <BlockView block={block} s={s} />;
  return (
    <View style={block.type === "quote" ? s.quote : null}>
      {parts.map((p, i) => (
        <SpansPiece key={i} list={p} style={style} s={s} />
      ))}
      <SpansPiece key={parts.length} list={spansIn(list, end, plain.length)} style={style} s={s} />
    </View>
  );
}

/** A growing code block, in pieces. */
function CodePieces({ block, s }: { block: Block & { type: "code" }; s: Styles }) {
  const text = block.text;
  const { parts, end } = closedPieces("code", text, (from, to) => text.slice(from, text[to - 1] === "\n" ? to - 1 : to));
  if (parts.length === 0) return <BlockView block={block} s={s} />;
  return (
    <View style={s.block}>
      {parts.map((p, i) => (
        <CodePiece key={i} text={p} s={s} />
      ))}
      <CodePiece key={parts.length} text={text.slice(end)} s={s} />
    </View>
  );
}

/** A block of a streaming reply's newest part: a paragraph, quote or code block in pieces, any
 * other block as it is drawn when done. */
const GrowingBlockView = memo(function GrowingBlockView({ block, s }: { block: Block; s: Styles }) {
  switch (block.type) {
    case "paragraph":
    case "quote":
      return <SpansPieces block={block} s={s} />;
    case "code":
      return <CodePieces block={block} s={s} />;
    default:
      return <BlockView block={block} s={s} />;
  }
});

/** The drawn blocks, keyed by their place in the whole reply (`first` is the first one's): as
 * the newest blocks move the window on, those still in it keep their key and their object, and
 * do not draw again. `growing`: a streaming reply's newest blocks, parsed again with each chunk. */
const Blocks = memo(function Blocks({ blocks, first, s, growing = false }: { blocks: Block[]; first: number; s: Styles; growing?: boolean }) {
  return blocks.map((block, i) =>
    growing ? <GrowingBlockView key={first + i} block={block} s={s} /> : <BlockView key={first + i} block={block} s={s} />,
  );
});

/**
 * A reply, drawn as the Markdown subset: its newest `MAX_BLOCKS` blocks, under a line saying how
 * many earlier ones are on the Mac (those not drawn, and the `cut` ones the phone no longer has). A finished reply is parsed once per text; one `streaming` parses only
 * what came since its last whole block, so a chunk costs the same however long the reply is.
 */
export const Markdown = memo(function Markdown({
  text,
  streaming = false,
  size = DEFAULT_SETTINGS.textSize,
  cut = 0,
}: {
  text: string;
  streaming?: boolean;
  /** The transcript's text size. */
  size?: TextSize;
  /** Blocks before `text` that the phone let go of: counted with the ones not drawn. */
  cut?: number;
}) {
  const theme = useTheme();
  const s = stylesFor(theme, size);
  const shown = useMemo(() => (streaming ? streamBlocks(text) : doneBlocks(text)), [text, streaming]);
  const earlier = shown.more + cut;
  return (
    <View style={s.root}>
      {earlier > 0 ? <Text style={s.rest}>{earlierBlocks(earlier)}</Text> : null}
      {/* The start's part is the same array while the start does not move, and the one a stream
          hands to its finished reply: it does not draw again. The second is empty for a reply
          that never streamed, and an empty list draws nothing. */}
      <Blocks blocks={shown.parts[0]} first={shown.more} s={s} />
      <Blocks blocks={shown.parts[1]} first={shown.more + shown.parts[0].length} s={s} growing={streaming} />
    </View>
  );
});
