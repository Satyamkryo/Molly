import { Suspense, useEffect, useMemo, useRef } from "react";
import { Canvas, useFrame, useThree } from "@react-three/fiber";
import { Center, OrbitControls, useGLTF } from "@react-three/drei";
import * as THREE from "three";

interface ViewerProps {
  /** Asset-protocol URL of the GLB to show, or null for the empty stage. */
  url: string | null;
  onTriangles: (triangles: number) => void;
  onFps: (fps: number) => void;
}

function Model({ url, onTriangles }: { url: string; onTriangles: (n: number) => void }) {
  const { scene } = useGLTF(url);

  const triangles = useMemo(() => {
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
  }, [scene]);

  useEffect(() => {
    onTriangles(triangles);
  }, [triangles, onTriangles]);

  return (
    <Center>
      <primitive object={scene} />
    </Center>
  );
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

/** Keeps the camera framing fitted to the loaded model. */
function FitCamera({ url }: { url: string | null }) {
  const camera = useThree((state) => state.camera);
  const controls = useThree((state) => state.controls) as unknown as
    | { target: THREE.Vector3; update: () => void }
    | null;
  useEffect(() => {
    if (!url) return;
    camera.position.set(3.4, 2.1, 4.4);
    camera.lookAt(0, 0, 0);
    if (controls) {
      controls.target.set(0, 0, 0);
      controls.update();
    }
  }, [url, camera, controls]);
  return null;
}

export default function Viewer({ url, onTriangles, onFps }: ViewerProps) {
  // Scene background comes from the design token at runtime, not a literal.
  const background = useMemo(() => {
    const value = getComputedStyle(document.documentElement)
      .getPropertyValue("--podium")
      .trim();
    return value || undefined;
  }, []);

  return (
    <Canvas
      camera={{ position: [3.4, 2.1, 4.4], fov: 45, near: 0.1, far: 100 }}
      gl={{ antialias: true }}
      dpr={[1, 2]}
    >
      {background ? <color attach="background" args={[background]} /> : null}
      <ambientLight intensity={0.9} />
      <directionalLight position={[4, 6, 3]} intensity={1.6} />
      <directionalLight position={[-4, 2, -3]} intensity={0.5} />
      <Suspense fallback={null}>
        {url ? <Model url={url} onTriangles={onTriangles} /> : null}
      </Suspense>
      <FitCamera url={url} />
      <OrbitControls makeDefault autoRotate autoRotateSpeed={1.1} enableDamping />
      <FpsMeter onFps={onFps} />
    </Canvas>
  );
}
