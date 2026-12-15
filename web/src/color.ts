/** Colour helpers for user-chosen colours (tag chips). */

const DARK_TEXT = "#1d1a0a";
const LIGHT_TEXT = "#fff";

/** Relative luminance above which dark text reads better than white. The
 *  desktop app uses the same threshold for its tag chips and accent buttons. */
const LIGHT_FILL_LUMINANCE = 0.4;

/** sRGB channel (0-255) to linear light, per the WCAG luminance formula. */
function linear(channel: number): number {
  const value = channel / 255;
  return value <= 0.03928 ? value / 12.92 : ((value + 0.055) / 1.055) ** 2.4;
}

/** Dark or white text for a `#rrggbb` fill, whichever stays readable. Any
 *  other colour syntax keeps white, the chips' original text colour. */
export function readableTextOn(fill: string): string {
  const match = /^#([0-9a-f]{2})([0-9a-f]{2})([0-9a-f]{2})$/i.exec(fill.trim());
  if (!match) return LIGHT_TEXT;
  const [red, green, blue] = match.slice(1).map(hex => linear(parseInt(hex, 16)));
  const luminance = 0.2126 * red + 0.7152 * green + 0.0722 * blue;
  return luminance > LIGHT_FILL_LUMINANCE ? DARK_TEXT : LIGHT_TEXT;
}
