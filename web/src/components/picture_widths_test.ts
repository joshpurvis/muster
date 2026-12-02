import { pictureWidths } from "./picture_widths.ts";

for (const [name, w, h, upscale, fit, full, canZoom] of [
  ["width-limited", 1600, 900, false, 960, 960, false],
  ["tall capture", 900, 2500, false, 216, 900, true],
  ["natural size", 300, 400, false, 300, 300, false],
  ["small height difference", 960, 610, false, 960 * (600 / 610), 960, false],
  ["wide capture at 92% of the area", 1472, 1000, false, 1472 * 0.6, 960, false],
  ["at 80% of the area", 1280, 1000, false, 768, 960, false],
  ["just below 80% of the area", 1279, 1000, false, 1279 * 0.6, 960, true],
  ["viewBox only", 100, 250, true, 240, 960, true],
] as const) {
  Deno.test(`card picture widths: ${name}`, () => {
    const actual = pictureWidths(w, h, 960, 600, upscale);
    if (actual.fit !== fit || actual.full !== full || actual.canZoom !== canZoom) {
      throw new Error(JSON.stringify(actual));
    }
  });
}
