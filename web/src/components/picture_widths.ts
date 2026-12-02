import { fitScale } from "../panels/apps/shared/zoom.ts";

/** Offer full width if the image can grow and fit uses less than 80% of the available width. */
export function pictureWidths(w: number, h: number, boxW: number, boxH: number, upscale = false) {
  const fit = w * fitScale(w, h, boxW, boxH, upscale);
  const full = upscale ? boxW : Math.min(w, boxW);
  return { fit, full, canZoom: full > fit && fit < boxW * 0.8 };
}
