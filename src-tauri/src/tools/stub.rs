//! The Milestone 1 `generate` tool: a pluggable provider trait with a
//! deterministic stub implementation. Real generation adapters arrive
//! in Milestone 2 behind the same trait.
//!
//! The stub builds a small cube GLB from scratch (its own writer, no
//! outside code) whose size is a deterministic function of the prompt,
//! so tests can assert byte-for-byte reproducibility.

use std::sync::Arc;

use super::{Result, Tool, ToolContext, ToolError, ToolInput, ToolKind, ToolManifest, ToolOutput};

/// Backend that turns a text prompt into GLB bytes.
pub trait GenerationProvider: Send + Sync {
    fn generate_glb(&self, prompt: &str) -> std::result::Result<Vec<u8>, String>;
}

/// Deterministic stand-in backend used until real adapters land.
#[derive(Debug, Default, Clone, Copy)]
pub struct StubGenerationProvider;

impl GenerationProvider for StubGenerationProvider {
    fn generate_glb(&self, prompt: &str) -> std::result::Result<Vec<u8>, String> {
        Ok(build_cube_glb(scale_for_prompt(prompt)))
    }
}

/// FNV-1a based deterministic scale in [0.8, 1.2].
fn scale_for_prompt(prompt: &str) -> f32 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in prompt.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    let milli = (hash % 401) as f32;
    0.8 + milli / 1000.0
}

/// Builds a one-cube GLB (24 vertices, 12 triangles, named mesh/node,
/// no texture, no UVs, no rig) with half-size `scale`.
pub fn build_cube_glb(scale: f32) -> Vec<u8> {
    // (normal, corners[4]) per face, wound so triangles face outward.
    let faces: [([f32; 3], [[f32; 3]; 4]); 6] = [
        (
            [1.0, 0.0, 0.0],
            [
                [1.0, -1.0, -1.0],
                [1.0, 1.0, -1.0],
                [1.0, 1.0, 1.0],
                [1.0, -1.0, 1.0],
            ],
        ),
        (
            [-1.0, 0.0, 0.0],
            [
                [-1.0, -1.0, 1.0],
                [-1.0, 1.0, 1.0],
                [-1.0, 1.0, -1.0],
                [-1.0, -1.0, -1.0],
            ],
        ),
        (
            [0.0, 1.0, 0.0],
            [
                [-1.0, 1.0, 1.0],
                [1.0, 1.0, 1.0],
                [1.0, 1.0, -1.0],
                [-1.0, 1.0, -1.0],
            ],
        ),
        (
            [0.0, -1.0, 0.0],
            [
                [-1.0, -1.0, -1.0],
                [1.0, -1.0, -1.0],
                [1.0, -1.0, 1.0],
                [-1.0, -1.0, 1.0],
            ],
        ),
        (
            [0.0, 0.0, 1.0],
            [
                [-1.0, -1.0, 1.0],
                [1.0, -1.0, 1.0],
                [1.0, 1.0, 1.0],
                [-1.0, 1.0, 1.0],
            ],
        ),
        (
            [0.0, 0.0, -1.0],
            [
                [1.0, -1.0, -1.0],
                [-1.0, -1.0, -1.0],
                [-1.0, 1.0, -1.0],
                [1.0, 1.0, -1.0],
            ],
        ),
    ];

    let mut positions: Vec<[f32; 3]> = Vec::with_capacity(24);
    let mut normals: Vec<[f32; 3]> = Vec::with_capacity(24);
    let mut indices: Vec<u32> = Vec::with_capacity(36);
    for (normal, corners) in &faces {
        let base = positions.len() as u32;
        for corner in corners {
            positions.push([corner[0] * scale, corner[1] * scale, corner[2] * scale]);
            normals.push(*normal);
        }
        indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }

    let mut bin: Vec<u8> = Vec::new();
    for vertex in &positions {
        for component in vertex {
            bin.extend_from_slice(&component.to_le_bytes());
        }
    }
    for normal in &normals {
        for component in normal {
            bin.extend_from_slice(&component.to_le_bytes());
        }
    }
    let index_offset = bin.len();
    for index in &indices {
        bin.extend_from_slice(&index.to_le_bytes());
    }
    while !bin.len().is_multiple_of(4) {
        bin.push(0);
    }

    let pos_len = positions.len() * 12;
    let norm_len = normals.len() * 12;
    let index_len = indices.len() * 4;
    let lo = -scale;
    let hi = scale;
    let json = serde_json::to_string(&serde_json::json!({
        "asset": {"version": "2.0", "generator": "Molly stub provider"},
        "scene": 0,
        "scenes": [{"nodes": [0]}],
        "nodes": [{"mesh": 0, "name": "Model"}],
        "meshes": [{"name": "Model", "primitives": [{
            "attributes": {"POSITION": 0, "NORMAL": 1},
            "indices": 2,
            "mode": 4,
        }]}],
        "accessors": [
            {"bufferView": 0, "componentType": 5126, "count": positions.len(), "type": "VEC3",
             "min": [lo, lo, lo], "max": [hi, hi, hi]},
            {"bufferView": 1, "componentType": 5126, "count": normals.len(), "type": "VEC3"},
            {"bufferView": 2, "componentType": 5125, "count": indices.len(), "type": "SCALAR"},
        ],
        "bufferViews": [
            {"buffer": 0, "byteOffset": 0, "byteLength": pos_len},
            {"buffer": 0, "byteOffset": pos_len, "byteLength": norm_len},
            {"buffer": 0, "byteOffset": index_offset, "byteLength": index_len},
        ],
        "buffers": [{"byteLength": bin.len()}],
    }))
    .expect("serialize cube glb json");

    let mut json_padded = json.into_bytes();
    while !json_padded.len().is_multiple_of(4) {
        json_padded.push(b' ');
    }
    let total_len = 12 + 8 + json_padded.len() + 8 + bin.len();
    let mut glb: Vec<u8> = Vec::with_capacity(total_len);
    glb.extend_from_slice(b"glTF");
    glb.extend_from_slice(&2u32.to_le_bytes());
    glb.extend_from_slice(&(total_len as u32).to_le_bytes());
    glb.extend_from_slice(&(json_padded.len() as u32).to_le_bytes());
    glb.extend_from_slice(b"JSON");
    glb.extend_from_slice(&json_padded);
    glb.extend_from_slice(&(bin.len() as u32).to_le_bytes());
    glb.extend_from_slice(b"BIN\0");
    glb.extend_from_slice(&bin);
    glb
}

/// The `generate` built-in tool.
pub struct GenerateTool {
    provider: Arc<dyn GenerationProvider>,
}

impl GenerateTool {
    pub fn new(provider: Arc<dyn GenerationProvider>) -> Self {
        GenerateTool { provider }
    }
}

impl Tool for GenerateTool {
    fn manifest(&self) -> ToolManifest {
        ToolManifest {
            id: "generate".to_string(),
            label: "Make a model".to_string(),
            user_summary: "Create a new 3D model from a description.".to_string(),
            internal: false,
            version: "1".to_string(),
            kind: ToolKind::Builtin,
            input_kind: None,
            required_traits: Vec::new(),
            output_kind: Some("glb".to_string()),
            output_traits: vec!["mesh".to_string(), "has_named_parts".to_string()],
            cancellable: true,
        }
    }

    fn run(&self, ctx: &ToolContext, input: &ToolInput) -> Result<ToolOutput> {
        if ctx.is_cancelled() {
            return Err(ToolError::Cancelled);
        }
        let prompt = input
            .params
            .get("prompt")
            .and_then(|value| value.as_str())
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .ok_or_else(|| {
                ToolError::Message("describe the model you would like to make".to_string())
            })?;
        let bytes = self
            .provider
            .generate_glb(prompt)
            .map_err(ToolError::Message)?;
        if ctx.is_cancelled() {
            return Err(ToolError::Cancelled);
        }
        Ok(ToolOutput::blob(bytes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inspector::inspect_glb_bytes;

    #[test]
    fn cube_glb_inspects_as_expected() {
        let traits = inspect_glb_bytes(&build_cube_glb(1.0)).expect("inspect cube");
        assert_eq!(traits.triangle_count, 12);
        assert_eq!(traits.vertex_count, 24);
        assert!(traits.has_named_parts);
        assert!(!traits.has_texture);
        assert!(!traits.has_uv);
        assert!(!traits.has_rig_or_skin);
        assert_eq!(traits.bounds_min, [-1.0, -1.0, -1.0]);
        assert_eq!(traits.bounds_max, [1.0, 1.0, 1.0]);
    }

    #[test]
    fn stub_provider_is_deterministic() {
        let provider = StubGenerationProvider;
        let a = provider.generate_glb("a little house").expect("gen a");
        let b = provider.generate_glb("a little house").expect("gen b");
        assert_eq!(a, b);
    }
}
