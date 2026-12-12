#!/usr/bin/env python3
"""Generate the Milestone 0 test GLB: a torus with over 1M triangles.

The mesh is built from scratch here (no external assets): vertices wrap
around both parametric directions, so the index buffer stays compact.
Output goes to generated/big-test-glb/test-1m.glb, which is git-ignored.

Usage:  py scripts/generate_test_glb.py [--output PATH]
        [--u-segments N] [--v-segments N]
"""

import argparse
import json
import math
import struct
import sys
from array import array
from pathlib import Path


def build_torus(u_segments: int, v_segments: int, major: float, minor: float):
    """Returns (positions, normals, indices, bounds) as flat arrays."""
    positions = array("f")
    normals = array("f")
    lo = [math.inf, math.inf, math.inf]
    hi = [-math.inf, -math.inf, -math.inf]

    for i in range(u_segments):
        u = 2.0 * math.pi * i / u_segments
        cos_u, sin_u = math.cos(u), math.sin(u)
        for j in range(v_segments):
            v = 2.0 * math.pi * j / v_segments
            cos_v, sin_v = math.cos(v), math.sin(v)
            x = (major + minor * cos_v) * cos_u
            y = (major + minor * cos_v) * sin_u
            z = minor * sin_v
            positions.extend((x, y, z))
            # Analytic torus normal: from tube centre to the surface point.
            normals.extend((cos_v * cos_u, cos_v * sin_u, sin_v))
            for axis, value in enumerate((x, y, z)):
                lo[axis] = min(lo[axis], value)
                hi[axis] = max(hi[axis], value)

    indices = array("I")  # unsigned 32-bit, little-endian on x86 Windows
    if sys.byteorder != "little":
        raise SystemExit("this generator assumes a little-endian machine")
    for i in range(u_segments):
        i_next = (i + 1) % u_segments
        for j in range(v_segments):
            j_next = (j + 1) % v_segments
            a = i * v_segments + j
            b = i_next * v_segments + j
            c = i_next * v_segments + j_next
            d = i * v_segments + j_next
            indices.extend((a, b, d, b, c, d))

    return positions, normals, indices, lo, hi


def write_glb(path: Path, u_segments: int, v_segments: int) -> int:
    positions, normals, indices, lo, hi = build_torus(u_segments, v_segments, 1.0, 0.42)
    vertex_count = u_segments * v_segments
    triangle_count = len(indices) // 3

    pos_bytes = positions.tobytes()
    norm_bytes = normals.tobytes()
    idx_bytes = indices.tobytes()
    assert len(pos_bytes) % 4 == 0 and len(idx_bytes) % 4 == 0

    bin_data = pos_bytes + norm_bytes + idx_bytes
    doc = {
        "asset": {"version": "2.0", "generator": "molly milestone-0 generator"},
        "scene": 0,
        "scenes": [{"nodes": [0]}],
        "nodes": [{"mesh": 0, "name": "test-torus"}],
        "meshes": [
            {
                "primitives": [
                    {
                        "attributes": {"POSITION": 0, "NORMAL": 1},
                        "indices": 2,
                        "mode": 4,
                    }
                ]
            }
        ],
        "materials": [
            {
                "name": "neutral",
                "pbrMetallicRoughness": {
                    "baseColorFactor": [0.62, 0.66, 0.64, 1.0],
                    "metallicFactor": 0.0,
                    "roughnessFactor": 0.85,
                },
                "doubleSided": True,
            }
        ],
        "accessors": [
            {
                "bufferView": 0,
                "componentType": 5126,
                "count": vertex_count,
                "type": "VEC3",
                "min": lo,
                "max": hi,
            },
            {
                "bufferView": 1,
                "componentType": 5126,
                "count": vertex_count,
                "type": "VEC3",
            },
            {
                "bufferView": 2,
                "componentType": 5125,
                "count": len(indices),
                "type": "SCALAR",
            },
        ],
        "bufferViews": [
            {"buffer": 0, "byteOffset": 0, "byteLength": len(pos_bytes)},
            {"buffer": 0, "byteOffset": len(pos_bytes), "byteLength": len(norm_bytes)},
            {
                "buffer": 0,
                "byteOffset": len(pos_bytes) + len(norm_bytes),
                "byteLength": len(idx_bytes),
            },
        ],
        "buffers": [{"byteLength": len(bin_data)}],
    }
    # Mesh 0 gets material 0 through its primitive.
    doc["meshes"][0]["primitives"][0]["material"] = 0

    json_bytes = json.dumps(doc, separators=(",", ":")).encode("utf-8")
    json_bytes += b" " * ((4 - len(json_bytes) % 4) % 4)
    bin_padded = bin_data + b"\x00" * ((4 - len(bin_data) % 4) % 4)

    path.parent.mkdir(parents=True, exist_ok=True)
    total = 12 + 8 + len(json_bytes) + 8 + len(bin_padded)
    with path.open("wb") as fh:
        fh.write(b"glTF")
        fh.write(struct.pack("<II", 2, total))
        fh.write(struct.pack("<I", len(json_bytes)))
        fh.write(b"JSON")
        fh.write(json_bytes)
        fh.write(struct.pack("<I", len(bin_padded)))
        fh.write(b"BIN\x00")
        fh.write(bin_padded)
    return triangle_count


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    repo_root = Path(__file__).resolve().parent.parent
    parser.add_argument(
        "--output",
        type=Path,
        default=repo_root / "generated" / "big-test-glb" / "test-1m.glb",
    )
    parser.add_argument("--u-segments", type=int, default=1024)
    parser.add_argument("--v-segments", type=int, default=512)
    args = parser.parse_args()

    triangles = write_glb(args.output, args.u_segments, args.v_segments)
    size_mb = args.output.stat().st_size / (1024 * 1024)
    print(f"wrote {args.output} ({size_mb:.1f} MiB, {triangles} triangles)")
    if triangles <= 1_000_000:
        raise SystemExit("triangle count must exceed 1,000,000 for the spike")


if __name__ == "__main__":
    main()
