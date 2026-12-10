//! GLB loading shared by the inspector command and the offscreen renderer.
//!
//! Reads every mesh primitive in the file into one indexed triangle soup:
//! positions, normals and indices, with indices already offset so the whole
//! file renders as a single draw. Skinning, morphs and materials are out of
//! scope for the spike; the renderer shades with fixed neutral lighting.

use std::path::Path;

#[derive(Debug, Clone)]
pub struct GlbMesh {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub indices: Vec<u32>,
    pub min: [f32; 3],
    pub max: [f32; 3],
}

impl GlbMesh {
    pub fn triangle_count(&self) -> usize {
        self.indices.len() / 3
    }

    pub fn vertex_count(&self) -> usize {
        self.positions.len()
    }

    fn from_parts(positions: Vec<[f32; 3]>, normals: Vec<[f32; 3]>, indices: Vec<u32>) -> Self {
        let mut min = [f32::INFINITY; 3];
        let mut max = [f32::NEG_INFINITY; 3];
        for p in &positions {
            for i in 0..3 {
                min[i] = min[i].min(p[i]);
                max[i] = max[i].max(p[i]);
            }
        }
        if positions.is_empty() {
            min = [0.0; 3];
            max = [0.0; 3];
        }
        Self {
            positions,
            normals,
            indices,
            min,
            max,
        }
    }
}

fn normalized(p: [f32; 3]) -> [f32; 3] {
    let len = (p[0] * p[0] + p[1] * p[1] + p[2] * p[2]).sqrt();
    if len > f32::EPSILON {
        [p[0] / len, p[1] / len, p[2] / len]
    } else {
        [0.0, 1.0, 0.0]
    }
}

/// Loads all primitives of a GLB file into one triangle soup.
pub fn load_glb_mesh(path: &Path) -> Result<GlbMesh, String> {
    let (document, buffers, _images) = gltf::import(path)
        .map_err(|e| format!("could not parse {} as GLB: {e}", path.display()))?;
    mesh_from_document(&document, |buffer| match buffer.source() {
        gltf::buffer::Source::Bin => buffers.get(buffer.index()).map(|data| data.0.as_slice()),
        gltf::buffer::Source::Uri(_) => None,
    })
}

pub fn load_glb_mesh_from_reader<R: std::io::Read + std::io::Seek>(
    reader: R,
) -> Result<GlbMesh, String> {
    let parsed = gltf::Gltf::from_reader(reader).map_err(|e| format!("invalid GLB: {e}"))?;
    let blob = parsed.blob.unwrap_or_default();
    mesh_from_document(&parsed.document, |buffer| match buffer.source() {
        gltf::buffer::Source::Bin if buffer.index() == 0 => Some(blob.as_slice()),
        _ => None,
    })
}

fn mesh_from_document<'buf, F>(document: &gltf::Document, buffer_data: F) -> Result<GlbMesh, String>
where
    F: Clone + for<'a> Fn(gltf::Buffer<'a>) -> Option<&'buf [u8]>,
{
    let mut positions: Vec<[f32; 3]> = Vec::new();
    let mut normals: Vec<[f32; 3]> = Vec::new();
    let mut indices: Vec<u32> = Vec::new();

    for mesh in document.meshes() {
        for primitive in mesh.primitives() {
            let reader = primitive.reader(&buffer_data);
            let prim_positions: Vec<[f32; 3]> = reader
                .read_positions()
                .ok_or_else(|| "mesh primitive without POSITION accessor".to_string())?
                .collect();
            let base = positions.len() as u32;

            let prim_normals: Vec<[f32; 3]> = match reader.read_normals() {
                Some(iter) => iter.collect(),
                None => prim_positions.iter().map(|p| normalized(*p)).collect(),
            };
            if prim_normals.len() != prim_positions.len() {
                return Err("NORMAL accessor count does not match POSITION".to_string());
            }

            let prim_indices: Vec<u32> = match reader.read_indices() {
                Some(index_accessor) => index_accessor.into_u32().collect(),
                None => (0..prim_positions.len() as u32).collect(),
            };

            positions.extend(prim_positions);
            normals.extend(prim_normals);
            indices.extend(prim_indices.into_iter().map(|i| base + i));
        }
    }

    if positions.is_empty() || indices.len() < 3 {
        return Err("GLB contains no triangle mesh".to_string());
    }

    Ok(GlbMesh::from_parts(positions, normals, indices))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::io::Write;

    /// Writes a minimal one-triangle GLB (positions, normals, u32 indices)
    /// and returns its path. Used instead of a committed binary fixture.
    fn write_tiny_glb() -> std::path::PathBuf {
        let positions: [[f32; 3]; 3] = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
        let normals: [[f32; 3]; 3] = [[0.0, 0.0, 1.0]; 3];
        let indices: [u32; 3] = [0, 1, 2];

        let mut bin: Vec<u8> = Vec::new();
        let push_f32s = |bin: &mut Vec<u8>, values: &[[f32; 3]]| {
            for v in values {
                for x in v {
                    bin.extend_from_slice(&x.to_le_bytes());
                }
            }
        };
        push_f32s(&mut bin, &positions);
        push_f32s(&mut bin, &normals);
        for i in indices {
            bin.extend_from_slice(&i.to_le_bytes());
        }

        let json = serde_json::to_string(&serde_json::json!({
            "asset": {"version": "2.0"},
            "scene": 0,
            "scenes": [{"nodes": [0]}],
            "nodes": [{"mesh": 0}],
            "meshes": [{"primitives": [{
                "attributes": {"POSITION": 0, "NORMAL": 1},
                "indices": 2,
                "mode": 4,
            }]}],
            "accessors": [
                {"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3",
                 "min": [0, 0, 0], "max": [1, 1, 0]},
                {"bufferView": 1, "componentType": 5126, "count": 3, "type": "VEC3"},
                {"bufferView": 2, "componentType": 5125, "count": 3, "type": "SCALAR"},
            ],
            "bufferViews": [
                {"buffer": 0, "byteOffset": 0, "byteLength": 36},
                {"buffer": 0, "byteOffset": 36, "byteLength": 36},
                {"buffer": 0, "byteOffset": 72, "byteLength": 12},
            ],
            "buffers": [{"byteLength": bin.len()}],
        }))
        .expect("serialize tiny glb json");

        let mut glb: Vec<u8> = Vec::new();
        let mut json_padded = json.into_bytes();
        while !json_padded.len().is_multiple_of(4) {
            json_padded.push(b' ');
        }
        let mut bin_padded = bin;
        while !bin_padded.len().is_multiple_of(4) {
            bin_padded.push(0);
        }
        let total_len = 12 + 8 + json_padded.len() + 8 + bin_padded.len();
        glb.extend_from_slice(b"glTF");
        glb.extend_from_slice(&2u32.to_le_bytes());
        glb.extend_from_slice(&(total_len as u32).to_le_bytes());
        glb.extend_from_slice(&(json_padded.len() as u32).to_le_bytes());
        glb.extend_from_slice(b"JSON");
        glb.extend_from_slice(&json_padded);
        glb.extend_from_slice(&(bin_padded.len() as u32).to_le_bytes());
        glb.extend_from_slice(b"BIN\0");
        glb.extend_from_slice(&bin_padded);

        let path = std::env::temp_dir().join("molly-tiny-test.glb");
        let mut file = File::create(&path).expect("create tiny glb");
        file.write_all(&glb).expect("write tiny glb");
        path
    }

    #[test]
    fn loads_tiny_glb_and_counts_triangles() {
        let path = write_tiny_glb();
        let mesh = load_glb_mesh(&path).expect("load tiny glb");
        assert_eq!(mesh.vertex_count(), 3);
        assert_eq!(mesh.triangle_count(), 1);
        assert_eq!(mesh.indices, vec![0, 1, 2]);
        assert_eq!(mesh.min, [0.0, 0.0, 0.0]);
        assert_eq!(mesh.max, [1.0, 1.0, 0.0]);
        assert_eq!(mesh.normals.len(), 3);
    }

    #[test]
    fn missing_file_is_an_error_not_a_panic() {
        let path = std::env::temp_dir().join("molly-does-not-exist-12345.glb");
        assert!(load_glb_mesh(&path).is_err());
    }

    #[test]
    fn normalized_handles_zero_vector() {
        assert_eq!(normalized([0.0, 0.0, 0.0]), [0.0, 1.0, 0.0]);
        let n = normalized([3.0, 4.0, 0.0]);
        assert!((n[0] - 0.6).abs() < 1e-6 && (n[1] - 0.8).abs() < 1e-6);
    }
}
