/**
 * Pure camera math for the podium (Milestone 5): preset views,
 * axis-gizmo snap directions, and fit-to-model distance.
 *
 * The axis gizmo in the corner also acts as a view selector:
 * clicking its X, Y or Z axis snaps the camera to look from that
 * axis. These details follow the owner's description of the
 * recorded example and need owner confirmation (noted here and in
 * docs/milestone-5-report.md).
 */

export type Vec3 = [number, number, number];

export type PresetView =
  | "iso"
  | "front"
  | "back"
  | "right"
  | "left"
  | "top"
  | "bottom";

export const PRESET_VIEWS: PresetView[] = [
  "iso",
  "front",
  "back",
  "right",
  "left",
  "top",
  "bottom",
];

export type Axis = "x" | "y" | "z";

export function normalize(v: Vec3): Vec3 {
  const length = Math.hypot(v[0], v[1], v[2]);
  if (length === 0) return [0, 0, 1];
  return [v[0] / length, v[1] / length, v[2] / length];
}

export function length(v: Vec3): number {
  return Math.hypot(v[0], v[1], v[2]);
}

export function dot(a: Vec3, b: Vec3): number {
  return a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
}

/** Unit direction from the target toward the camera for a view. */
export function viewDirection(view: PresetView): Vec3 {
  switch (view) {
    case "front":
      return [0, 0, 1];
    case "back":
      return [0, 0, -1];
    case "right":
      return [1, 0, 0];
    case "left":
      return [-1, 0, 0];
    case "top":
      return [0, 1, 0];
    case "bottom":
      return [0, -1, 0];
    case "iso":
      return normalize([1, 0.62, 1]);
  }
}

/**
 * Direction the camera snaps to when an axis gizmo is clicked:
 * X looks from the right (+X), Y from above (+Y), Z from the
 * front (+Z, glTF's front). `sign` covers the negative ends.
 */
export function axisViewDirection(axis: Axis, sign: 1 | -1 = 1): Vec3 {
  if (axis === "x") return [sign, 0, 0];
  if (axis === "y") return [0, sign, 0];
  return [0, 0, sign];
}

/** The preset view that an axis click corresponds to. */
export function axisPresetView(axis: Axis, sign: 1 | -1 = 1): PresetView {
  if (axis === "x") return sign > 0 ? "right" : "left";
  if (axis === "y") return sign > 0 ? "top" : "bottom";
  return sign > 0 ? "front" : "back";
}

/** Camera position for looking at `target` from direction `dir`. */
export function cameraPosition(
  dir: Vec3,
  target: Vec3,
  distance: number,
): Vec3 {
  const unit = normalize(dir);
  return [
    target[0] + unit[0] * distance,
    target[1] + unit[1] * distance,
    target[2] + unit[2] * distance,
  ];
}

export function cameraPositionForView(
  view: PresetView,
  target: Vec3,
  distance: number,
): Vec3 {
  return cameraPosition(viewDirection(view), target, distance);
}

/**
 * Distance at which a sphere of `radius` fits the tighter of the
 * vertical/horizontal fields of view (with a small margin).
 */
export function fitDistance(
  radius: number,
  fovDegrees: number,
  aspect = 1,
): number {
  const safeRadius = radius > 0 ? radius : 1;
  const vertical = (fovDegrees * Math.PI) / 180;
  const horizontal = 2 * Math.atan(Math.tan(vertical / 2) * Math.max(aspect, 0.01));
  const half = Math.min(vertical, horizontal) / 2;
  return (safeRadius / Math.sin(half)) * 1.25;
}

/** Bounding-sphere radius from model bounds (half the diagonal). */
export function boundingSphereRadius(min: Vec3, max: Vec3): number {
  const dx = max[0] - min[0];
  const dy = max[1] - min[1];
  const dz = max[2] - min[2];
  return Math.max(Math.hypot(dx, dy, dz) / 2, 0.05);
}

/** A keyboard request for the 3D view. */
export type ViewCommand =
  | { kind: "orbit"; dTheta: number; dPhi: number }
  | { kind: "pan"; dx: number; dy: number }
  | { kind: "zoom"; factor: number }
  | { kind: "view"; view: PresetView }
  | { kind: "reset" };

/** One keyboard step: 15° of turn, a tenth of the view of movement. */
const ORBIT_STEP = Math.PI / 12;
const PAN_STEP = 0.1;
const ZOOM_STEP = 1.2;

/**
 * Keyboard access to the 3D view (the pointer gestures' equivalents):
 * arrows turn the model, Shift+arrows move the view, + and − zoom,
 * F/B/L/R/T show the front, back, left, right and top, and Home or 0
 * resets. `null` for any other key, which is left to the page.
 */
export function keyboardViewCommand(key: string, shift: boolean): ViewCommand | null {
  switch (key) {
    case "ArrowLeft":
      return shift ? { kind: "pan", dx: -PAN_STEP, dy: 0 } : { kind: "orbit", dTheta: -ORBIT_STEP, dPhi: 0 };
    case "ArrowRight":
      return shift ? { kind: "pan", dx: PAN_STEP, dy: 0 } : { kind: "orbit", dTheta: ORBIT_STEP, dPhi: 0 };
    case "ArrowUp":
      return shift ? { kind: "pan", dx: 0, dy: PAN_STEP } : { kind: "orbit", dTheta: 0, dPhi: -ORBIT_STEP };
    case "ArrowDown":
      return shift ? { kind: "pan", dx: 0, dy: -PAN_STEP } : { kind: "orbit", dTheta: 0, dPhi: ORBIT_STEP };
    case "+":
    case "=":
      return { kind: "zoom", factor: 1 / ZOOM_STEP };
    case "-":
    case "_":
      return { kind: "zoom", factor: ZOOM_STEP };
    case "Home":
    case "0":
      return { kind: "reset" };
  }
  switch (key.toLowerCase()) {
    case "f":
      return { kind: "view", view: "front" };
    case "b":
      return { kind: "view", view: "back" };
    case "l":
      return { kind: "view", view: "left" };
    case "r":
      return { kind: "view", view: "right" };
    case "t":
      return { kind: "view", view: "top" };
    default:
      return null;
  }
}
