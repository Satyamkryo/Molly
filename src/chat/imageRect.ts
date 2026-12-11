/**
 * Geometry for the reference-picture modal: the picture is shown
 * with `object-fit: contain`, so its visible rectangle can be
 * smaller than the element box (letterboxing). Region coordinates
 * must be normalized against the visible picture rectangle, never
 * the full element box.
 */

export interface RectSize {
  width: number;
  height: number;
}

export interface PlacedRect {
  x: number;
  y: number;
  width: number;
  height: number;
}

/** The centered visible rectangle of a `contain`-fitted picture
 * with the given natural size inside a box. Falls back to the full
 * box when either size is unknown. */
export function containRect(box: RectSize, natural: RectSize): PlacedRect {
  if (box.width <= 0 || box.height <= 0) {
    return { x: 0, y: 0, width: 0, height: 0 };
  }
  if (natural.width <= 0 || natural.height <= 0) {
    return { x: 0, y: 0, width: box.width, height: box.height };
  }
  const scale = Math.min(box.width / natural.width, box.height / natural.height);
  const width = natural.width * scale;
  const height = natural.height * scale;
  return {
    x: (box.width - width) / 2,
    y: (box.height - height) / 2,
    width,
    height,
  };
}

/** Normalized 0..1 point for a client position over a rect placed
 * at (originX, originY), clamped to the rect. */
export function fractionFromPoint(
  clientX: number,
  clientY: number,
  originX: number,
  originY: number,
  rect: RectSize,
): { x: number; y: number } | null {
  if (rect.width <= 0 || rect.height <= 0) return null;
  return {
    x: Math.min(1, Math.max(0, (clientX - originX) / rect.width)),
    y: Math.min(1, Math.max(0, (clientY - originY) / rect.height)),
  };
}
