import { Suspense, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Canvas, useFrame, useThree } from "@react-three/fiber";
import {
  Center,
  GizmoHelper,
  GizmoViewport,
  OrbitControls,
  useAnimations,
  useGLTF,
} from "@react-three/drei";
import * as THREE from "three";
import {
  boundingSphereRadius,
  cameraPositionForView,
  fitDistance,
  type PresetView,
  type ViewCommand,
} from "../podium/camera";

export interface ViewRequest {
  view: PresetView;
  nonce: number;
}

interface ViewerProps {
  /** Asset-protocol URL of the GLB to show, or null for the empty stage. */
  url: string | null;
  /** When false the canvas never draws (podium collapsed). */
  active: boolean;
  /** 0 = uncapped, otherwise the animation frame-rate cap (30 while a generation runs). */
  fpsCap: number;
  /** Preset-view / axis snap request from the podium controls. */
  viewRequest: ViewRequest | null;
  /** Increment to refit the camera to the model (iso view). */
  fitNonce: number;
  /** Keyboard turn / move / zoom request (new nonce each time). */
  command?: { command: ViewCommand; nonce: number } | null;
  onTriangles: (triangles: number) => void;
  onFps: (fps: number) => void;
}

function countTriangles(scene: THREE.Object3D): number {
  let total = 0;
  scene.traverse((object) => {
    const mesh = object as THREE.Mesh;
    if (mesh.isMesh && mesh.geometry) {
      const geometry = mesh.geometry as THREE.BufferGeometry;
      const indexCount = geometry.index
        ? geometry.index.count
        : geometry.attributes.position?.count ?? 0;
      total += Math.floor(indexCount / 3);
    }
  });
  return total;
}

function Model({
  url,
  fpsCap,
  onTriangles,
  onRadius,
  radiusRef,
}: {
  url: string;
  fpsCap: number;
  onTriangles: (n: number) => void;
  onRadius: (radius: number) => void;
  radiusRef: { current: number };
}) {
  const gltf = useGLTF(url);
  const { scene, animations } = gltf;

  const triangles = useMemo(() => countTriangles(scene), [scene]);

  const radius = useMemo(() => {
    const box = new THREE.Box3().setFromObject(scene);
    if (box.isEmpty()) return 1;
    return boundingSphereRadius(
      [box.min.x, box.min.y, box.min.z],
      [box.max.x, box.max.y, box.max.z],
    );
  }, [scene]);

  useEffect(() => {
    radiusRef.current = radius;
    onTriangles(triangles);
    onRadius(radius);
  }, [radius, triangles, onTriangles, onRadius, radiusRef]);

  // Skinned-animation preview through the standard mixer: wired
  // here, but only plays when the asset actually carries clips.
  return (
    <>
      {/* cacheKey = the loaded scene's url: switching assets
          remeasures instead of reusing the previous center. */}
      <Center cacheKey={url}>
        <primitive object={scene} />
      </Center>
      <AnimationPlayer scene={scene} animations={animations} fpsCap={fpsCap} />
    </>
  );
}

function AnimationPlayer({
  scene,
  animations,
  fpsCap,
}: {
  scene: THREE.Object3D;
  animations: THREE.AnimationClip[];
  fpsCap: number;
}) {
  // No mixer handle is kept here: `useAnimations` already updates
  // its mixer every frame internally — a second update here would
  // advance animations twice as fast.
  const { actions } = useAnimations(animations, scene);
  const invalidate = useThree((state) => state.invalidate);
  const hasClips = Object.keys(actions).length > 0;

  useEffect(() => {
    const names = Object.keys(actions);
    if (names.length === 0) return;
    const action = actions[names[0]];
    if (!action) return;
    action.reset().setLoop(THREE.LoopRepeat, Infinity).play();
    return () => {
      action.stop();
    };
  }, [actions]);

  // While a generation runs, animation redraws are capped: a
  // plain ticker requests frames at the cap instead of every
  // vsync. (In demand mode a throttled invalidate from inside
  // useFrame would stall, because no frame runs to retry.) When
  // uncapped the mixer drives frames itself below.
  useEffect(() => {
    if (!hasClips) return;
    if (fpsCap <= 0) {
      // Transitioning to uncapped: request one frame so the
      // uncapped useFrame loop below can take over in demand mode
      // (no frame would otherwise run to start it).
      invalidate();
      return;
    }
    const id = window.setInterval(() => invalidate(), 1000 / fpsCap);
    return () => window.clearInterval(id);
  }, [hasClips, fpsCap, invalidate]);

  useFrame(() => {
    if (!hasClips) return;
    if (fpsCap <= 0) invalidate();
  });

  return null;
}

/** Reports frames per second roughly twice a second. */
function FpsMeter({ onFps }: { onFps: (fps: number) => void }) {
  const acc = useRef({ frames: 0, elapsed: 0 });
  useFrame((_, delta) => {
    acc.current.frames += 1;
    acc.current.elapsed += delta;
    if (acc.current.elapsed >= 0.5) {
      onFps(Math.round(acc.current.frames / acc.current.elapsed));
      acc.current = { frames: 0, elapsed: 0 };
    }
  });
  return null;
}

/**
 * Orbit controls with demand-mode redraws: any camera change
 * requests a frame, and idle frames cost nothing because no
 * frames are produced at all. The 30 fps generation cap applies
 * to animation-driven redraws (see AnimationPlayer's ticker);
 * drag frames are user-driven demand frames.
 */
function Controls() {
  const invalidate = useThree((state) => state.invalidate);
  return (
    <OrbitControls
      makeDefault
      enableDamping
      dampingFactor={0.12}
      // Left drag orbits all the way round. Ctrl (or Shift) + left
      // drag, and right drag, move the view across the model in
      // screen space, so a zoomed-in view can travel to another
      // part instead of staying pinned on the centre.
      enablePan
      screenSpacePanning
      mouseButtons={{
        LEFT: THREE.MOUSE.ROTATE,
        MIDDLE: THREE.MOUSE.DOLLY,
        RIGHT: THREE.MOUSE.PAN,
      }}
      // The wheel zooms towards the pointer, so the part under the
      // cursor stays under it while zooming in.
      zoomToCursor
      onChange={() => invalidate()}
    />
  );
}

/** Applies keyboard turn / move / zoom steps around the orbit
 * target, within the same distance limits the pointer has. */
function CommandApplier({
  command,
}: {
  command: { command: ViewCommand; nonce: number } | null;
}) {
  const camera = useThree((state) => state.camera);
  const invalidate = useThree((state) => state.invalidate);
  const controls = useThree((state) => state.controls) as unknown as
    | {
        target: THREE.Vector3;
        update: () => void;
        minDistance?: number;
        maxDistance?: number;
      }
    | null;
  const nonce = command?.nonce ?? 0;
  useEffect(() => {
    if (!command || !controls) return;
    const cmd = command.command;
    const target = controls.target;
    const offset = camera.position.clone().sub(target);
    if (cmd.kind === "orbit") {
      const spherical = new THREE.Spherical().setFromVector3(offset);
      spherical.theta += cmd.dTheta;
      spherical.phi = Math.min(Math.PI - 0.01, Math.max(0.01, spherical.phi + cmd.dPhi));
      offset.setFromSpherical(spherical);
      camera.position.copy(target).add(offset);
    } else if (cmd.kind === "pan") {
      const distance = offset.length();
      const right = new THREE.Vector3().setFromMatrixColumn(camera.matrix, 0);
      const up = new THREE.Vector3().setFromMatrixColumn(camera.matrix, 1);
      const move = right
        .multiplyScalar(cmd.dx * distance)
        .add(up.multiplyScalar(cmd.dy * distance));
      camera.position.add(move);
      target.add(move);
    } else if (cmd.kind === "zoom") {
      const min = controls.minDistance ?? 0;
      const max = controls.maxDistance ?? Infinity;
      const next = Math.min(max, Math.max(min, offset.length() * cmd.factor));
      offset.setLength(next);
      camera.position.copy(target).add(offset);
    }
    camera.lookAt(target);
    controls.update();
    invalidate();
    // The nonce stands in for the request identity.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [nonce]);
  return null;
}

/** Applies preset-view, axis-snap and fit requests to the camera.
 * Distance and clipping planes derive from the loaded scene's
 * bounding radius (`radius`, reported by Model once its bounds are
 * measured) — not from the fixed initial camera — so models of any
 * size are framed and neither plane clips them. */
function CameraRig({
  url,
  viewRequest,
  fitNonce,
  radius,
  radiusRef,
}: {
  url: string | null;
  viewRequest: ViewRequest | null;
  fitNonce: number;
  radius: number;
  radiusRef: { current: number };
}) {
  const camera = useThree((state) => state.camera);
  const size = useThree((state) => state.size);
  const invalidate = useThree((state) => state.invalidate);
  const controls = useThree((state) => state.controls) as unknown as
    | {
        target: THREE.Vector3;
        update: () => void;
        minDistance?: number;
        maxDistance?: number;
      }
    | null;

  const viewNonce = viewRequest?.nonce ?? 0;
  useEffect(() => {
    if (!url) return;
    const view: PresetView = viewRequest?.view ?? "iso";
    const perspective = camera as THREE.PerspectiveCamera;
    const fov = perspective.fov ?? 45;
    const aspect = size.width > 0 ? size.width / size.height : 1;
    const effectiveRadius = radius > 0 ? radius : radiusRef.current;
    const distance = fitDistance(effectiveRadius, fov, aspect);
    // Zoom limits first: the farthest zoom-out plus the model's own
    // radius sets the far plane, so the model never clips out when
    // zooming away. Near stays well inside the closest permitted
    // zoom below, so a front-facing surface (even one at the
    // model's centre plane) remains visible on close-up instead of
    // being clipped away long before touching it.
    const maxDistance = Math.max(distance * 2, effectiveRadius * 4);
    perspective.near = Math.max(effectiveRadius * 0.01, 0.001);
    perspective.far = maxDistance + effectiveRadius * 4;
    perspective.updateProjectionMatrix();
    const position = cameraPositionForView(view, [0, 0, 0], distance);
    camera.position.set(position[0], position[1], position[2]);
    camera.lookAt(0, 0, 0);
    if (controls) {
      // Zoom limits paired with the planes above: closest approach
      // stays outside `near` (front faces remain visible), and
      // farthest zoom stays inside `far` (the model never clips
      // out when zooming away).
      controls.minDistance = effectiveRadius * 0.05;
      controls.maxDistance = maxDistance;
      controls.target.set(0, 0, 0);
      controls.update();
    }
    invalidate();
    // fitNonce/viewNonce/url/radius stand in for the request identity;
    // viewport size is a dependency too, so resizing the mounted
    // viewer refits the camera for the new aspect ratio.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [url, viewNonce, fitNonce, radius, size.width, size.height]);

  return null;
}

function tokenColor(name: string, fallback: string): string {
  const value = getComputedStyle(document.documentElement)
    .getPropertyValue(name)
    .trim();
  return value || fallback;
}

export default function Viewer({
  url,
  active,
  fpsCap,
  viewRequest,
  fitNonce,
  command = null,
  onTriangles,
  onFps,
}: ViewerProps) {
  const radiusRef = useRef(1.6);
  const [modelRadius, setModelRadius] = useState(0);
  const handleRadius = useCallback((radius: number) => setModelRadius(radius), []);

  // Scene background and gizmo axis colours come from the design
  // tokens at runtime, not literals. Gizmo details follow the
  // owner's description of the recorded example; owner to confirm.
  const palette = useMemo(
    () => ({
      background: tokenColor("--podium", ""),
      axisX: tokenColor("--danger", ""),
      axisY: tokenColor("--success", ""),
      axisZ: tokenColor("--running", ""),
      label: tokenColor("--ink", ""),
    }),
    [],
  );
  const axisColors = useMemo(
    () =>
      [
        palette.axisX || undefined,
        palette.axisY || undefined,
        palette.axisZ || undefined,
      ] as [string, string, string],
    [palette],
  );
  const hasAxisColors = axisColors.every((c) => typeof c === "string" && c.length > 0);

  return (
    <Canvas
      camera={{ position: [3.4, 2.1, 4.4], fov: 45, near: 0.05, far: 500 }}
      gl={{ antialias: true }}
      dpr={[1, 2]}
      frameloop={active ? "demand" : "never"}
    >
      {palette.background ? (
        <color attach="background" args={[palette.background]} />
      ) : null}
      <ambientLight intensity={0.9} />
      <directionalLight position={[4, 6, 3]} intensity={1.6} />
      <directionalLight position={[-4, 2, -3]} intensity={0.5} />
      <Suspense fallback={null}>
        {url ? (
          <Model
            url={url}
            fpsCap={fpsCap}
            onTriangles={onTriangles}
            onRadius={handleRadius}
            radiusRef={radiusRef}
          />
        ) : null}
      </Suspense>
      <CameraRig
        url={url}
        viewRequest={viewRequest}
        fitNonce={fitNonce}
        radius={modelRadius}
        radiusRef={radiusRef}
      />
      <Controls />
      <CommandApplier command={command} />
      <FpsMeter onFps={onFps} />
      <GizmoHelper alignment="bottom-right" margin={[64, 196]}>
        <GizmoViewport
          {...(hasAxisColors ? { axisColors } : {})}
          {...(palette.label ? { labelColor: palette.label } : {})}
        />
      </GizmoHelper>
    </Canvas>
  );
}
