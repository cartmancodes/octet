// How iOS lays out and draws a <Text>, as far as its last line goes. Not imported by the app.
//
// React Native measures a text (TextKit, the height rounded up to the pixel grid), then Yoga places
// it and rounds its frame to the pixel grid: the bottom edge and the top edge each from the
// absolute position, in 32-bit floats (`roundLayoutResultsToPixelGrid` in
// yoga/algorithm/PixelGrid.cpp). The text is then drawn in a TextKit box of exactly the frame's
// size less its padding (`RCTParagraphComponentView drawRect`, `RCTTextLayoutManager`), and a line
// that does not fit the box's height is not wrapped but clipped at the right edge
// (`NSLineBreakByClipping`). The two float roundings can leave the frame a float step under the
// measured height, and the last line no longer fits: over this file's sweep, from 0.000002 pt near
// the top of the scroll to 0.002 pt past 32,768 pt down (0.0005 pt at 7,000 pt, where the simulator
// showed it). The sweep flags any shortfall, however small; that TextKit clips at a millionth of a
// point is not shown, only that it clips at 0.0005.

import { StyleSheet } from "react-native";

const f = Math.fround;
/** Yoga's `inexactEquals`. */
const near = (a: number, b: number) => Math.abs(a - b) < 0.0001;

/** Yoga's `roundValueToPixelGrid`: a double in, a float out. */
function roundToPixelGrid(value: number, scale: number, forceCeil: boolean, forceFloor: boolean): number {
  let scaled = value * scale;
  let fraction = scaled % 1;
  if (fraction < 0) fraction += 1;
  if (near(fraction, 0)) scaled -= fraction;
  else if (near(fraction, 1)) scaled += 1 - fraction;
  else if (forceCeil) scaled += 1 - fraction;
  else if (forceFloor) scaled -= fraction;
  else scaled += (fraction > 0.5 || near(fraction, 0.5) ? 1 : 0) - fraction;
  return f(scaled / scale);
}

/** The height of the box a text of `lines` lines is drawn in, placed with its top at `top`
 * (absolute, in points) on a screen of `scale` pixels a point. */
export function drawnBoxHeight(style: { lineHeight?: number; paddingTop?: number; paddingBottom?: number }, lines: number, top: number, scale: number): number {
  const lineHeight = style.lineHeight ?? 0;
  const padding = (style.paddingTop ?? 0) + (style.paddingBottom ?? 0);
  const measured = Math.ceil(lines * lineHeight * scale) / scale;
  const height = f(measured + padding);
  const fractional = !near(Math.round(height * scale), height * scale);
  const frame = f(roundToPixelGrid(top + height, scale, fractional, !fractional) - roundToPixelGrid(top, scale, false, true));
  return f(frame - f(padding));
}

/** The first place, of a sweep down a transcript 40,000 points long, where a text of `lines` lines
 * in `style` is drawn in a box too short for its last line, or null where it never is. The places
 * are on the 3x and the 2x pixel grid, and a float step either side, as row heights that Yoga
 * rounded put them: every pixel of the first 8,192 points, then every 7th. */
export function firstClippedPlace(style: { lineHeight?: number; paddingTop?: number; paddingBottom?: number }, lines: number): { top: number; scale: number; box: number } | null {
  const key = JSON.stringify([style.lineHeight, style.paddingTop, style.paddingBottom, lines]);
  const known = SWEPT.get(key);
  if (known !== undefined) return known;
  const found = sweep(style, lines);
  SWEPT.set(key, found);
  return found;
}

/** The sweeps made, by what they depend on: the line height, the padding and the lines. */
const SWEPT = new Map<string, { top: number; scale: number; box: number } | null>();

function sweep(style: { lineHeight?: number; paddingTop?: number; paddingBottom?: number }, lines: number): { top: number; scale: number; box: number } | null {
  const need = lines * (style.lineHeight ?? 0);
  for (const scale of [3, 2]) {
    for (let k = 0; k < 40_000 * scale; k += k < 8_192 * scale ? 1 : 7) {
      for (const step of [0, 0.000122, -0.000122]) {
        const top = f(k / scale + step);
        const box = drawnBoxHeight(style, lines, top, scale);
        if (box < need) return { top, scale, box };
      }
    }
  }
  return null;
}

type Host = { type: string; props: Record<string, unknown>; parent: Host | null };

/** The look of each text view under `root` (an outer <Text>: a nested one is a span of it), with
 * what it says, for a test to sweep: one per line height and padding. */
export function textViewLooks(root: { queryAll: (match: (node: Host) => boolean) => unknown[] }): { says: string; look: { lineHeight?: number; paddingTop?: number; paddingBottom?: number } }[] {
  const says = (n: Host | string): string => (typeof n === "string" ? n : ((n as unknown as { children: (Host | string)[] }).children ?? []).map(says).join(""));
  const looks = new Map<string, { says: string; look: { lineHeight?: number; paddingTop?: number; paddingBottom?: number } }>();
  for (const n of root.queryAll((x) => x.type === "Text") as Host[]) {
    if (n.parent?.type === "Text") continue;
    const look = StyleSheet.flatten(n.props.style as never) as { lineHeight?: number; paddingTop?: number; paddingBottom?: number };
    const key = JSON.stringify([look.lineHeight, look.paddingTop, look.paddingBottom]);
    if (!looks.has(key)) looks.set(key, { says: says(n).slice(0, 40), look });
  }
  return [...looks.values()];
}
