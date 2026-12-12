//! GLB inspector: computes the asset traits defined in Architecture
//! section 6.1 (triangle count, texture/UV/rig presence, named parts,
//! bounds). Traits are stored with the asset version and are what tool
//! manifests declare against.
//!
//! Built on the Milestone 0 GLB loader (`render::glb`) for mesh geometry;
//! flag-style traits come from a second lightweight parse of the glTF
//! document.

use std::io::Cursor;
use std::path::Path;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetTraits {
    pub triangle_count: u64,
    pub vertex_count: u64,
    pub has_texture: bool,
    pub has_uv: bool,
    pub has_rig_or_skin: bool,
    pub has_named_parts: bool,
    pub named_parts: Vec<String>,
    pub bounds_min: [f32; 3],
    pub bounds_max: [f32; 3],
}

impl AssetTraits {
    /// Whether this version carries the named trait (e.g. `"has_uv"`).
    /// Unknown trait names report `false` so a manifest cannot be
    /// satisfied by a typo.
    pub fn has_trait(&self, name: &str) -> bool {
        match name {
            "has_texture" => self.has_texture,
            "has_uv" => self.has_uv,
            "has_rig_or_skin" | "has_rig" => self.has_rig_or_skin,
            "has_named_parts" => self.has_named_parts,
            "mesh" => self.triangle_count > 0,
            _ => false,
        }
    }
}

/// Computes traits for GLB bytes held in memory.
pub fn inspect_glb_bytes(bytes: &[u8]) -> Result<AssetTraits, String> {
    let mesh = crate::render::glb::load_glb_mesh_from_reader(Cursor::new(bytes))?;
    let mut traits = AssetTraits {
        triangle_count: mesh.triangle_count() as u64,
        vertex_count: mesh.vertex_count() as u64,
        bounds_min: mesh.min,
        bounds_max: mesh.max,
        ..Default::default()
    };

    let parsed = gltf::Gltf::from_slice(bytes).map_err(|e| format!("invalid GLB document: {e}"))?;
    let document = &parsed.document;

    traits.has_texture = document.textures().next().is_some()
        || document.materials().any(|m| {
            m.pbr_metallic_roughness().base_color_texture().is_some()
                || m.normal_texture().is_some()
                || m.emissive_texture().is_some()
        });

    traits.has_uv = document.meshes().any(|mesh| {
        mesh.primitives().any(|p| {
            p.attributes()
                .any(|(semantic, _)| semantic == gltf::Semantic::TexCoords(0))
        })
    });

    traits.has_rig_or_skin =
        document.skins().next().is_some() || document.nodes().any(|node| node.skin().is_some());

    let mut names: Vec<String> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut push_name = |name: Option<&str>| {
        if let Some(name) = name {
            let trimmed = name.trim();
            if !trimmed.is_empty() && !seen.contains(trimmed) {
                seen.insert(trimmed.to_string());
                names.push(trimmed.to_string());
            }
        }
    };
    for mesh in document.meshes() {
        push_name(mesh.name());
    }
    for node in document.nodes() {
        push_name(node.name());
    }
    traits.has_named_parts = !names.is_empty();
    traits.named_parts = names;

    Ok(traits)
}

/// Computes traits for a GLB file on disk.
pub fn inspect_glb_file(path: &Path) -> Result<AssetTraits, String> {
    let bytes =
        std::fs::read(path).map_err(|e| format!("could not read {}: {e}", path.display()))?;
    inspect_glb_bytes(&bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// Writes a tiny GLB exercising every flag: a mesh with TEXCOORD_0, a
    /// material with a texture slot, a named node, and one triangle.
    fn write_flagged_glb(path: &Path) {
        let positions: [[f32; 3]; 3] = [[0.0, 0.0, 0.0], [2.0, 0.0, 0.0], [0.0, 3.0, 0.0]];
        let uvs: [[f32; 2]; 3] = [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]];
        let indices: [u32; 3] = [0, 1, 2];
        let mut bin: Vec<u8> = Vec::new();
        for v in &positions {
            for x in v {
                bin.extend_from_slice(&x.to_le_bytes());
            }
        }
        for uv in &uvs {
            for x in uv {
                bin.extend_from_slice(&x.to_le_bytes());
            }
        }
        for i in indices {
            bin.extend_from_slice(&i.to_le_bytes());
        }
        let json = serde_json::to_string(&serde_json::json!({
            "asset": {"version": "2.0"},
            "scene": 0,
            "scenes": [{"nodes": [0]}],
            "nodes": [{"mesh": 0, "name": "Body"}],
            "meshes": [{"name": "BodyMesh", "primitives": [{
                "attributes": {"POSITION": 0, "TEXCOORD_0": 1},
                "indices": 2, "mode": 4, "material": 0,
            }]}],
            "materials": [{"pbrMetallicRoughness": {"baseColorTexture": {"index": 0}}}],
            "textures": [{"source": 0}],
            "images": [{"bufferView": 3, "mimeType": "image/png"}],
            "accessors": [
                {"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3",
                 "min": [0, 0, 0], "max": [2, 3, 0]},
                {"bufferView": 1, "componentType": 5126, "count": 3, "type": "VEC2"},
                {"bufferView": 2, "componentType": 5125, "count": 3, "type": "SCALAR"},
            ],
            "bufferViews": [
                {"buffer": 0, "byteOffset": 0, "byteLength": 36},
                {"buffer": 0, "byteOffset": 36, "byteLength": 24},
                {"buffer": 0, "byteOffset": 60, "byteLength": 12},
                {"buffer": 0, "byteOffset": 72, "byteLength": 4},
            ],
            "buffers": [{"byteLength": bin.len() + 4}],
        }))
        .expect("serialize flagged glb json");
        bin.extend_from_slice(&[0u8; 4]);
        let mut json_bytes = json.into_bytes();
        while !json_bytes.len().is_multiple_of(4) {
            json_bytes.push(b' ');
        }
        let total = 12 + 8 + json_bytes.len() + 8 + bin.len();
        let mut glb: Vec<u8> = Vec::new();
        glb.extend_from_slice(b"glTF");
        glb.extend_from_slice(&2u32.to_le_bytes());
        glb.extend_from_slice(&(total as u32).to_le_bytes());
        glb.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
        glb.extend_from_slice(b"JSON");
        glb.extend_from_slice(&json_bytes);
        glb.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        glb.extend_from_slice(b"BIN\0");
        glb.extend_from_slice(&bin);
        std::fs::File::create(path)
            .expect("create flagged glb")
            .write_all(&glb)
            .expect("write flagged glb");
    }

    #[test]
    fn computes_flags_bounds_and_names() {
        let path = std::env::temp_dir().join("molly-inspector-flagged.glb");
        write_flagged_glb(&path);
        let traits = inspect_glb_file(&path).expect("inspect flagged glb");
        assert_eq!(traits.triangle_count, 1);
        assert!(traits.has_uv);
        assert!(traits.has_texture);
        assert!(!traits.has_rig_or_skin);
        assert!(traits.has_named_parts);
        assert!(traits.named_parts.iter().any(|n| n == "Body"));
        assert_eq!(traits.bounds_max, [2.0, 3.0, 0.0]);
    }

    #[test]
    fn garbage_bytes_are_an_error() {
        assert!(inspect_glb_bytes(b"not a glb").is_err());
    }

    #[test]
    fn unknown_trait_names_never_match() {
        let traits = AssetTraits::default();
        assert!(!traits.has_trait("has_wings"));
        assert!(!traits.has_trait("has_uv"));
    }
}
