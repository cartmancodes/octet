// The transcript's styles at each text size (`Aa`): one table per theme and size, made once when
// the module loads, so a row never builds a style sheet while it draws.
import { TEXT_SIZES, type TextSize } from "./persist";
import { MONO, dark, light, type Theme } from "./theme";

/** The transcript's text at `size`: monospace, 5 points of leading. */
export const transcriptText = (size: TextSize) => ({ fontFamily: MONO, fontSize: size, lineHeight: size + 5 });

/**
 * Room under a text view of the transcript, so that its last line is always drawn whole. iOS draws
 * a text in a box of exactly the size layout gave it, less its padding, and clips at the right
 * edge, rather than wraps, a line that does not fit the box's height. Layout rounds the box to the
 * pixel grid from its absolute place, in 32-bit floats, so at some places the box comes out a
 * float step under the text's measured height (0.0005 pt, 7,000 pt down a transcript), and the
 * last line no longer fits. A sixth of a point makes the height a fraction of a pixel, on a 2x and
 * a 3x screen, and layout then rounds a text's bottom up and its top down: the box always holds
 * the text, with at least a third of a pixel to spare.
 */
export const LAST_LINE_ROOM = { paddingBottom: 1 / 6 } as const;

/** `make`'s styles for each theme and text size, made now; the lookup hands back the same object
 * each time. */
export function sizedStyles<S>(make: (theme: Theme, size: TextSize) => S): (theme: Theme, size: TextSize) => S {
  const table = (theme: Theme) => new Map(TEXT_SIZES.map((size) => [size, make(theme, size)] as const));
  const forDark = table(dark);
  const forLight = table(light);
  return (theme, size) => {
    const styles = (theme === light ? forLight : forDark).get(size);
    // TEXT_SIZES lists every TextSize, so a size is always there.
    if (styles === undefined) throw new Error(`No styles for text size ${size}`);
    return styles;
  };
}
