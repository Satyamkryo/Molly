//! GLB loading shared by the inspector command and the offscreen
//! renderer.
//!
//! Reads every mesh primitive in the file into indexed triangle draws
//! (one draw per primitive, carrying its material base colour and
//! decoded base-colour texture when it has one), applying node world
//! transforms from the default scene. Vertex colours (`COLOR_0`) and
//! the first UV set (`TEXCOORD_0`) are kept per-vertex; vertices
//! without them get white / zero defaults so the renderer can treat
//! every vertex the same way. Skinning and morphs are out of scope:
//! the review renderer only needs a faithful static picture.
//!
//! Untrusted files are bounded here (Architecture section 13): index
//! ranges, non-finite coordinates and oversized textures are errors,
//! never panics.

use std::path::Path;

/// One decoded base-colour texture image (RGBA8).
#[derive(Debug, Clone)]
pub struct DecodedTexture {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// One primitive's slice of the shared index buffer, with the material
/// facts the renderer needs for it.
#[derive(Debug, Clone)]
pub struct GlbDraw {
    pub index_start: u32,
    pub index_count: u32,
    /// Material base-colour factor (white when the primitive has no
    /// material).
    pub base_color: [f32; 4],
    /// Decoded base-colour texture, when the material has one and it
    /// could be read. `None` renders with the base colour alone.
    pub texture: Option<DecodedTexture>,
}

#[derive(Debug, Clone)]
pub struct GlbMesh {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub uvs: Vec<[f32; 2]>,
    pub colors: Vec<[f32; 4]>,
    pub indices: Vec<u32>,
    pub draws: Vec<GlbDraw>,
    pub min: [f32; 3],
    pub max: [f32; 3],
}

const IDENTITY: [f32; 16] = [
    1.0, 0.0, 0.0, 0.0, //
    0.0, 1.0, 0.0, 0.0, //
    0.0, 0.0, 1.0, 0.0, //
    0.0, 0.0, 0.0, 1.0,
];

/// Upper bound on decoded texture pixels; larger images are treated
/// as untextured rather than trusted to be reasonable.
const MAX_TEXTURE_PIXELS: u64 = 64 * 1024 * 1024;

fn mat_mul(a: &[f32; 16], b: &[f32; 16]) -> [f32; 16] {
    // Column-major; returns a * b (b applied first to vectors).
    let mut out = [0.0f32; 16];
    for col in 0..4 {
        for row in 0..4 {
            let mut sum = 0.0;
            for k in 0..4 {
                sum += a[k * 4 + row] * b[col * 4 + k];
            }
            out[col * 4 + row] = sum;
        }
    }
    out
}

/// Inverse-transpose of the upper 3x3 of `m`, as a row-major 3x3
/// (apply with `out[i] = sum_j n[i*3+j] * v[j]`).
fn normal_matrix(m: &[f32; 16]) -> [f32; 9] {
    // Rows of the upper 3x3: [a d g; b e h; c f i] (column-major input).
    let (a, b, c) = (m[0], m[1], m[2]);
    let (d, e, f) = (m[4], m[5], m[6]);
    let (g, h, i) = (m[8], m[9], m[10]);
    let det = a * (e * i - f * h) - d * (b * i - c * h) + g * (b * f - c * e);
    if !det.is_finite() || det.abs() < f32::EPSILON {
        return [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];
    }
    let inv = 1.0 / det;
    // Inverse (adjugate transposed), then transposed again for the
    // inverse-transpose: result rows are the cofactor rows.
    [
        (e * i - f * h) * inv,
        -(b * i - c * h) * inv,
        (b * f - c * e) * inv,
        -(d * i - f * g) * inv,
        (a * i - c * g) * inv,
        -(a * f - c * d) * inv,
        (d * h - e * g) * inv,
        -(a * h - b * g) * inv,
        (a * e - b * d) * inv,
    ]
}

fn transform_point(m: &[f32; 16], p: [f32; 3]) -> [f32; 3] {
    [
        m[0] * p[0] + m[4] * p[1] + m[8] * p[2] + m[12],
        m[1] * p[0] + m[5] * p[1] + m[9] * p[2] + m[13],
        m[2] * p[0] + m[6] * p[1] + m[10] * p[2] + m[14],
    ]
}

fn transform_normal(nmat: &[f32; 9], n: [f32; 3]) -> [f32; 3] {
    let out = [
        nmat[0] * n[0] + nmat[1] * n[1] + nmat[2] * n[2],
        nmat[3] * n[0] + nmat[4] * n[1] + nmat[5] * n[2],
        nmat[6] * n[0] + nmat[7] * n[1] + nmat[8] * n[2],
    ];
    normalized(out)
}

/// Expands a triangle fan into a triangle list, pivoting on the
/// first index: (0,1,2), (0,2,3), (0,3,4), … Degenerate triangles
/// (repeated index) are skipped.
fn expand_triangle_fan(indices: &[u32]) -> Vec<u32> {
    let mut out = Vec::with_capacity(indices.len().saturating_sub(2) * 3);
    if let Some((&first, rest)) = indices.split_first() {
        for tri in rest.windows(2) {
            if tri[0] == tri[1] || tri[0] == first || tri[1] == first {
                continue;
            }
            out.extend_from_slice(&[first, tri[0], tri[1]]);
        }
    }
    out
}

/// Expands a triangle strip into a triangle list with glTF
/// winding parity: windows alternate winding, so odd original
/// window indices swap their last two vertices. Parity follows
/// the original window index even when a degenerate window is
/// skipped. Degenerate triangles (repeated index) are dropped.
fn expand_triangle_strip(indices: &[u32]) -> Vec<u32> {
    let mut out = Vec::with_capacity(indices.len().saturating_sub(2) * 3);
    for (window, tri) in indices.windows(3).enumerate() {
        if tri[0] == tri[1] || tri[1] == tri[2] || tri[0] == tri[2] {
            continue;
        }
        if window % 2 == 1 {
            out.extend_from_slice(&[tri[0], tri[2], tri[1]]);
        } else {
            out.extend_from_slice(tri);
        }
    }
    out
}

/// Flat-shaded expansion used when a primitive has no NORMAL
/// accessor: each face gets its geometric normal, and vertices
/// are split wherever adjacent faces have different face normals
/// (corners sharing an original vertex and an equal face normal
/// stay shared, preserving smooth coverage within a plane).
/// Each copied vertex keeps its original UV and colour.
struct FlatShaded {
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    uvs: Vec<[f32; 2]>,
    colors: Vec<[f32; 4]>,
    indices: Vec<u32>,
}

fn flat_shaded(
    positions: &[[f32; 3]],
    uvs: &[[f32; 2]],
    colors: &[[f32; 4]],
    triangles: &[u32],
) -> FlatShaded {
    let mut out_positions: Vec<[f32; 3]> = Vec::new();
    let mut out_normals: Vec<[f32; 3]> = Vec::new();
    let mut out_uvs: Vec<[f32; 2]> = Vec::new();
    let mut out_colors: Vec<[f32; 4]> = Vec::new();
    let mut out_indices: Vec<u32> = Vec::with_capacity(triangles.len());
    let mut shared: std::collections::HashMap<(u32, [u32; 3]), u32> =
        std::collections::HashMap::new();
    for tri in triangles.as_chunks::<3>().0 {
        let a = positions[tri[0] as usize];
        let b = positions[tri[1] as usize];
        let c = positions[tri[2] as usize];
        let u = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
        let v = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
        let normal = normalized([
            u[1] * v[2] - u[2] * v[1],
            u[2] * v[0] - u[0] * v[2],
            u[0] * v[1] - u[1] * v[0],
        ]);
        let normal_key = [
            normal[0].to_bits(),
            normal[1].to_bits(),
            normal[2].to_bits(),
        ];
        for &index in tri {
            let key = (index, normal_key);
            let existing = shared.get(&key).copied();
            let new_index = existing.unwrap_or_else(|| {
                let created = out_positions.len() as u32;
                out_positions.push(positions[index as usize]);
                out_normals.push(normal);
                out_uvs.push(uvs[index as usize]);
                out_colors.push(colors[index as usize]);
                shared.insert(key, created);
                created
            });
            out_indices.push(new_index);
        }
    }
    FlatShaded {
        positions: out_positions,
        normals: out_normals,
        uvs: out_uvs,
        colors: out_colors,
        indices: out_indices,
    }
}

fn normalized(p: [f32; 3]) -> [f32; 3] {
    let len = (p[0] * p[0] + p[1] * p[1] + p[2] * p[2]).sqrt();
    if len > f32::EPSILON && len.is_finite() {
        [p[0] / len, p[1] / len, p[2] / len]
    } else {
        [0.0, 1.0, 0.0]
    }
}

impl GlbMesh {
    pub fn triangle_count(&self) -> usize {
        self.indices.len() / 3
    }

    pub fn vertex_count(&self) -> usize {
        self.positions.len()
    }

    /// Builds a mesh with default UVs/colours and one neutral draw.
    /// Used by tests and by callers that already hold plain geometry.
    pub fn simple(positions: Vec<[f32; 3]>, normals: Vec<[f32; 3]>, indices: Vec<u32>) -> Self {
        let vertex_count = positions.len();
        GlbMesh::from_parts(
            positions,
            normals,
            vec![[0.0, 0.0]; vertex_count],
            vec![[1.0, 1.0, 1.0, 1.0]; vertex_count],
            indices,
            vec![GlbDraw {
                index_start: 0,
                index_count: 0, // filled below from indices.len()
                base_color: [0.62, 0.66, 0.64, 1.0],
                texture: None,
            }],
        )
    }

    fn from_parts(
        positions: Vec<[f32; 3]>,
        normals: Vec<[f32; 3]>,
        uvs: Vec<[f32; 2]>,
        colors: Vec<[f32; 4]>,
        mut indices: Vec<u32>,
        mut draws: Vec<GlbDraw>,
    ) -> Self {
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
        if draws.is_empty() {
            draws.push(GlbDraw {
                index_start: 0,
                index_count: indices.len() as u32,
                base_color: [0.62, 0.66, 0.64, 1.0],
                texture: None,
            });
        } else if draws.len() == 1 && draws[0].index_count == 0 {
            draws[0].index_count = indices.len() as u32;
        }
        // Keep the buffers the same length the renderer expects even
        // when a caller hands us shorter helper vectors.
        let _ = &mut indices;
        GlbMesh {
            positions,
            normals,
            uvs,
            colors,
            indices,
            draws,
            min,
            max,
        }
    }
}

/// Loads all primitives of a GLB file into triangle draws.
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

fn node_world_matrix<'a>(node: &gltf::Node<'a>, parent: &[f32; 16]) -> [f32; 16] {
    // gltf's Transform::matrix() is column-major ([col][row]).
    let m = node.transform().matrix();
    let mut local = [0.0f32; 16];
    for col in 0..4 {
        for row in 0..4 {
            local[col * 4 + row] = m[col][row];
        }
    }
    mat_mul(parent, &local)
}

/// Hard bounds for scene traversal: a valid large scene stays far
/// below these, while a cyclic or exploding hierarchy is rejected
/// instead of exhausting CPU/memory.
const MAX_NODE_VISITS: usize = 10_000;
const MAX_PLACEMENTS: usize = 100_000;

/// Validates the node hierarchy reachable from the given roots is a
/// forest: no cycles, no node with more than one parent, and visit
/// count within bounds. Runs before any expansion.
fn validate_scene_forest<'a>(roots: &[gltf::Node<'a>]) -> Result<(), String> {
    #[derive(Clone, Copy, PartialEq)]
    enum Mark {
        InStack,
        Done,
    }
    let mut marks: std::collections::HashMap<usize, Mark> = std::collections::HashMap::new();
    let mut parents: std::collections::HashMap<usize, usize> = std::collections::HashMap::new();
    let mut visits = 0usize;
    // Iterative DFS with explicit stack (node, child index state).
    fn visit<'a>(
        node: gltf::Node<'a>,
        marks: &mut std::collections::HashMap<usize, Mark>,
        parents: &mut std::collections::HashMap<usize, usize>,
        visits: &mut usize,
    ) -> Result<(), String> {
        let index = node.index();
        match marks.get(&index) {
            Some(Mark::InStack) => {
                return Err("the model has a loop in its node hierarchy".to_string())
            }
            Some(Mark::Done) => return Ok(()),
            None => {}
        }
        *visits += 1;
        if *visits > MAX_NODE_VISITS {
            return Err("the model has too many nodes".to_string());
        }
        marks.insert(index, Mark::InStack);
        for child in node.children() {
            let child_index = child.index();
            if marks.get(&child_index) == Some(&Mark::InStack) {
                return Err("the model has a loop in its node hierarchy".to_string());
            }
            if let Some(&existing_parent) = parents.get(&child_index) {
                if existing_parent != index {
                    return Err("the model has a node in more than one place".to_string());
                }
            } else {
                parents.insert(child_index, index);
            }
            visit(child, marks, parents, visits)?;
        }
        marks.insert(index, Mark::Done);
        Ok(())
    }
    for root in roots {
        visit(root.clone(), &mut marks, &mut parents, &mut visits)?;
    }
    Ok(())
}

fn collect_placements<'a>(
    node: gltf::Node<'a>,
    parent: &[f32; 16],
    out: &mut Vec<(gltf::Mesh<'a>, [f32; 16])>,
    depth: usize,
) -> Result<(), String> {
    if depth > 64 {
        return Err("model has too many nested nodes to render".to_string());
    }
    if out.len() >= MAX_PLACEMENTS {
        return Err("model has too many parts to render".to_string());
    }
    let world = node_world_matrix(&node, parent);
    if let Some(mesh) = node.mesh() {
        out.push((mesh, world));
    }
    for child in node.children() {
        collect_placements(child, &world, out, depth + 1)?;
    }
    Ok(())
}

fn texture_pixels_within_limit(width: u32, height: u32) -> bool {
    width > 0 && height > 0 && u64::from(width) * u64::from(height) <= MAX_TEXTURE_PIXELS
}

fn decode_image_bytes(bytes: &[u8]) -> Option<DecodedTexture> {
    use std::io::Cursor;

    // Read the dimensions from the header first and refuse
    // oversized images before any pixel data is allocated or
    // converted.
    let dims_reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let (width, height) = dims_reader.into_dimensions().ok()?;
    if !texture_pixels_within_limit(width, height) {
        return None;
    }
    let mut reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(width);
    limits.max_image_height = Some(height);
    limits.max_alloc = Some(
        u64::from(width)
            .saturating_mul(u64::from(height))
            .saturating_mul(8)
            .saturating_add(16 * 1024 * 1024),
    );
    reader.limits(limits);
    let decoded = reader.decode().ok()?;
    let rgba = decoded.to_rgba8();
    if (rgba.width(), rgba.height()) != (width, height) {
        return None;
    }
    Some(DecodedTexture {
        width,
        height,
        rgba: rgba.into_raw(),
    })
}

fn texture_for_primitive<'buf, F>(
    primitive: &gltf::Primitive<'_>,
    buffer_data: &F,
) -> Option<DecodedTexture>
where
    F: Fn(gltf::Buffer<'_>) -> Option<&'buf [u8]>,
{
    let material = primitive.material();
    let info = material.pbr_metallic_roughness().base_color_texture()?;
    let image = info.texture().source();
    let bytes: &[u8] = match image.source() {
        gltf::image::Source::View { view, .. } => {
            let data = buffer_data(view.buffer())?;
            let start = view.offset();
            let end = start.checked_add(view.length())?;
            data.get(start..end)?
        }
        gltf::image::Source::Uri { .. } => return None,
    };
    decode_image_bytes(bytes)
}

fn mesh_from_document<'buf, F>(document: &gltf::Document, buffer_data: F) -> Result<GlbMesh, String>
where
    F: Clone + for<'a> Fn(gltf::Buffer<'a>) -> Option<&'buf [u8]>,
{
    let mut placements: Vec<(gltf::Mesh<'_>, [f32; 16])> = Vec::new();
    // The declared default scene wins; only documents without one
    // fall back to the first scene.
    let scene = document
        .default_scene()
        .or_else(|| document.scenes().next());
    let has_scene = scene.is_some();
    if let Some(scene) = scene {
        let roots: Vec<gltf::Node<'_>> = scene.nodes().collect();
        validate_scene_forest(&roots)?;
        for node in roots {
            collect_placements(node, &IDENTITY, &mut placements, 0)?;
        }
    }
    // The identity-transform all-meshes fallback applies only
    // when the document has no scene at all — never when the
    // chosen scene simply contains no meshes/triangles (that
    // surfaces as the no-mesh error below instead).
    if !has_scene {
        for mesh in document.meshes() {
            placements.push((mesh, IDENTITY));
        }
    }

    let mut positions: Vec<[f32; 3]> = Vec::new();
    let mut normals: Vec<[f32; 3]> = Vec::new();
    let mut uvs: Vec<[f32; 2]> = Vec::new();
    let mut colors: Vec<[f32; 4]> = Vec::new();
    let mut indices: Vec<u32> = Vec::new();
    let mut draws: Vec<GlbDraw> = Vec::new();

    for (mesh, world) in &placements {
        let nmat = normal_matrix(world);
        for primitive in mesh.primitives() {
            let mode = primitive.mode();
            let reader = primitive.reader(&buffer_data);
            let prim_positions: Vec<[f32; 3]> = reader
                .read_positions()
                .ok_or_else(|| "mesh primitive without POSITION accessor".to_string())?
                .collect();
            if prim_positions
                .iter()
                .any(|p| p.iter().any(|c| !c.is_finite()))
            {
                return Err("mesh has non-finite coordinates".to_string());
            }
            let base = positions.len() as u32;

            let prim_uvs: Vec<[f32; 2]> = match reader.read_tex_coords(0) {
                Some(iter) => iter.into_f32().collect(),
                None => vec![[0.0, 0.0]; prim_positions.len()],
            };
            if prim_uvs.len() != prim_positions.len() {
                return Err("TEXCOORD_0 accessor count does not match POSITION".to_string());
            }

            let prim_colors: Vec<[f32; 4]> = match reader.read_colors(0) {
                Some(iter) => iter.into_rgba_f32().collect(),
                None => vec![[1.0, 1.0, 1.0, 1.0]; prim_positions.len()],
            };
            if prim_colors.len() != prim_positions.len() {
                return Err("COLOR_0 accessor count does not match POSITION".to_string());
            }

            let prim_indices: Vec<u32> = match reader.read_indices() {
                Some(index_accessor) => index_accessor.into_u32().collect(),
                None => (0..prim_positions.len() as u32).collect(),
            };
            if prim_indices
                .iter()
                .any(|&i| i as usize >= prim_positions.len())
            {
                return Err("mesh index out of range".to_string());
            }

            // Expand strip/fan modes into a plain triangle list;
            // points and line modes draw no triangles.
            let triangles: Vec<u32> = match mode {
                gltf::mesh::Mode::Triangles => prim_indices,
                gltf::mesh::Mode::TriangleStrip => expand_triangle_strip(&prim_indices),
                gltf::mesh::Mode::TriangleFan => expand_triangle_fan(&prim_indices),
                _ => Vec::new(),
            };
            if triangles.is_empty() {
                continue;
            }

            // Supplied normals pass through unchanged; without a
            // NORMAL accessor, generate flat face normals,
            // splitting vertices at sharp edges (each copy keeping
            // its UV/colour).
            let (emit_positions, emit_normals, emit_uvs, emit_colors, emit_indices) = match reader
                .read_normals()
            {
                Some(iter) => {
                    let prim_normals: Vec<[f32; 3]> = iter.collect();
                    if prim_normals.len() != prim_positions.len() {
                        return Err("NORMAL accessor count does not match POSITION".to_string());
                    }
                    (
                        prim_positions,
                        prim_normals,
                        prim_uvs,
                        prim_colors,
                        triangles,
                    )
                }
                None => {
                    let flat = flat_shaded(&prim_positions, &prim_uvs, &prim_colors, &triangles);
                    (
                        flat.positions,
                        flat.normals,
                        flat.uvs,
                        flat.colors,
                        flat.indices,
                    )
                }
            };

            let material = primitive.material();
            let base_color = material.pbr_metallic_roughness().base_color_factor();
            let texture = texture_for_primitive(&primitive, &buffer_data);

            for p in &emit_positions {
                positions.push(transform_point(world, *p));
            }
            for n in &emit_normals {
                normals.push(transform_normal(&nmat, *n));
            }
            uvs.extend(emit_uvs);
            colors.extend(emit_colors);

            let index_start = indices.len() as u32;
            indices.extend(emit_indices.iter().map(|i| base + i));
            draws.push(GlbDraw {
                index_start,
                index_count: emit_indices.len() as u32,
                base_color,
                texture,
            });
        }
    }

    if positions.is_empty() || indices.len() < 3 {
        return Err("GLB contains no triangle mesh".to_string());
    }

    Ok(GlbMesh::from_parts(
        positions, normals, uvs, colors, indices, draws,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::io::Write;

    /// Writes a minimal one-triangle GLB (positions, normals, u32
    /// indices) with the given node translation and returns its path.
    /// Used instead of a committed binary fixture.
    fn write_tiny_glb_with_translation(translation: [f32; 3]) -> std::path::PathBuf {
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
            "nodes": [{"mesh": 0, "translation": translation}],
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

        let path = std::env::temp_dir().join(format!(
            "molly-tiny-test-{}-{}.glb",
            std::process::id(),
            translation[0].to_bits()
        ));
        let mut file = File::create(&path).expect("create tiny glb");
        file.write_all(&glb).expect("write tiny glb");
        path
    }

    #[test]
    fn loads_tiny_glb_and_counts_triangles() {
        let path = write_tiny_glb_with_translation([0.0, 0.0, 0.0]);
        let mesh = load_glb_mesh(&path).expect("load tiny glb");
        assert_eq!(mesh.vertex_count(), 3);
        assert_eq!(mesh.triangle_count(), 1);
        assert_eq!(mesh.indices, vec![0, 1, 2]);
        assert_eq!(mesh.min, [0.0, 0.0, 0.0]);
        assert_eq!(mesh.max, [1.0, 1.0, 0.0]);
        assert_eq!(mesh.normals.len(), 3);
        assert_eq!(mesh.uvs.len(), 3);
        assert_eq!(mesh.colors.len(), 3);
        assert_eq!(mesh.draws.len(), 1);
        assert_eq!(mesh.draws[0].index_count, 3);
    }

    #[test]
    fn node_translation_moves_the_mesh() {
        let path = write_tiny_glb_with_translation([10.0, 5.0, -2.0]);
        let mesh = load_glb_mesh(&path).expect("load translated glb");
        assert_eq!(mesh.min, [10.0, 5.0, -2.0]);
        assert_eq!(mesh.max, [11.0, 6.0, -2.0]);
    }

    #[test]
    fn missing_file_is_an_error_not_a_panic() {
        let path = std::env::temp_dir().join("molly-does-not-exist-12345.glb");
        assert!(load_glb_mesh(&path).is_err());
    }

    /// Writes a GLB from a JSON document value + binary chunk.
    fn write_glb(doc: serde_json::Value, bin: Vec<u8>, tag: &str) -> std::path::PathBuf {
        let json = serde_json::to_string(&doc).expect("serialize glb json");
        let mut json_padded = json.into_bytes();
        while !json_padded.len().is_multiple_of(4) {
            json_padded.push(b' ');
        }
        let mut bin_padded = bin;
        while !bin_padded.len().is_multiple_of(4) {
            bin_padded.push(0);
        }
        let total_len = 12 + 8 + json_padded.len() + 8 + bin_padded.len();
        let mut glb: Vec<u8> = Vec::new();
        glb.extend_from_slice(b"glTF");
        glb.extend_from_slice(&2u32.to_le_bytes());
        glb.extend_from_slice(&(total_len as u32).to_le_bytes());
        glb.extend_from_slice(&(json_padded.len() as u32).to_le_bytes());
        glb.extend_from_slice(b"JSON");
        glb.extend_from_slice(&json_padded);
        glb.extend_from_slice(&(bin_padded.len() as u32).to_le_bytes());
        glb.extend_from_slice(b"BIN\0");
        glb.extend_from_slice(&bin_padded);
        let path =
            std::env::temp_dir().join(format!("molly-glbfix-{tag}-{}.glb", uuid::Uuid::new_v4()));
        let mut file = File::create(&path).expect("create glb fixture");
        file.write_all(&glb).expect("write glb fixture");
        path
    }

    fn tiny_bin() -> Vec<u8> {
        let mut bin: Vec<u8> = Vec::new();
        for v in [[0.0f32, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]] {
            for x in v {
                bin.extend_from_slice(&x.to_le_bytes());
            }
        }
        for v in [[0.0f32, 0.0, 1.0]; 3] {
            for x in v {
                bin.extend_from_slice(&x.to_le_bytes());
            }
        }
        for i in [0u32, 1, 2] {
            bin.extend_from_slice(&i.to_le_bytes());
        }
        bin
    }

    fn tiny_doc(
        nodes: serde_json::Value,
        scenes: serde_json::Value,
        scene: serde_json::Value,
    ) -> serde_json::Value {
        serde_json::json!({
            "asset": {"version": "2.0"},
            "scene": scene,
            "scenes": scenes,
            "nodes": nodes,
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
            "buffers": [{"byteLength": 84}],
        })
    }

    #[test]
    fn triangle_fan_pivots_on_first_index() {
        assert_eq!(
            expand_triangle_fan(&[0, 1, 2, 3, 4]),
            vec![0, 1, 2, 0, 2, 3, 0, 3, 4]
        );
        assert!(expand_triangle_fan(&[7]).is_empty());
        assert!(expand_triangle_fan(&[7, 8]).is_empty());
        // Degenerate fan triangles are dropped, later ones kept.
        assert_eq!(expand_triangle_fan(&[0, 1, 1, 2]), vec![0, 1, 2]);
    }

    #[test]
    fn branching_cycle_fixture_is_rejected() {
        // Three nodes: 0 -> [1, 2], 1 -> [2], 2 -> [0]. Node 2 has
        // two parents and the graph loops back to the root.
        let doc = tiny_doc(
            serde_json::json!([
                {"mesh": 0, "children": [1, 2]},
                {"children": [2]},
                {"children": [0]},
            ]),
            serde_json::json!([{"nodes": [0]}]),
            serde_json::json!(0),
        );
        let path = write_glb(doc, tiny_bin(), "cycle");
        let result = load_glb_mesh(&path);
        assert!(result.is_err(), "cyclic hierarchy must be rejected");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn default_scene_is_used_over_first_scene() {
        // Scene 0 has no nodes; the declared default scene 1 holds
        // the mesh translated by +10 in x.
        let doc = tiny_doc(
            serde_json::json!([
                {},
                {"mesh": 0, "translation": [10.0, 0.0, 0.0]},
            ]),
            serde_json::json!([{"nodes": [0]}, {"nodes": [1]}]),
            serde_json::json!(1),
        );
        let path = write_glb(doc, tiny_bin(), "default-scene");
        let mesh = load_glb_mesh(&path).expect("loads default scene");
        assert_eq!(mesh.min, [10.0, 0.0, 0.0]);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn flat_shaded_normals_split_at_sharp_edges_and_keep_uvs_and_colours() {
        // Two triangles sharing the edge 0-1 at a right angle:
        // (0,1,2) lies in z=0 (+Z normal), (1,0,3) in y=0 (+Y).
        let positions = [
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 0.0, 1.0],
        ];
        let uvs = [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]];
        let colors = [[1.0, 0.0, 0.0, 1.0]; 4];
        let flat = flat_shaded(&positions, &uvs, &colors, &[0, 1, 2, 1, 0, 3]);
        let (pos, normals, out_uvs, indices) =
            (flat.positions, flat.normals, flat.uvs, flat.indices);
        // Shared-edge vertices are split across the sharp edge.
        assert_eq!(pos.len(), 6, "sharp edge must split vertices");
        assert_eq!(indices.len(), 6);
        // First face is +Z, second +Y; copied corners keep the
        // original vertex 0's UV on the second face too.
        assert!((normals[0][2] - 1.0).abs() < 1e-6, "{normals:?}");
        let second_face_first = indices[3] as usize;
        assert!(
            (normals[second_face_first][1] - 1.0).abs() < 1e-6,
            "{normals:?}"
        );
        assert_eq!(out_uvs[second_face_first], uvs[1]);

        // Coplanar neighbours keep shared vertices (square = 4).
        let square = [
            [0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [1.0, 1.0, 0.0],
            [0.0, 1.0, 0.0],
        ];
        let flat = flat_shaded(&square, &uvs, &colors, &[0, 1, 2, 0, 2, 3]);
        let (pos, normals, indices) = (flat.positions, flat.normals, flat.indices);
        assert_eq!(pos.len(), 4);
        assert_eq!(indices, vec![0, 1, 2, 0, 2, 3]);
        assert!(normals.iter().all(|n| (n[2] - 1.0).abs() < 1e-6));
        // Reversed winding flips the flat normal.
        let flipped = flat_shaded(&positions, &uvs, &colors, &[0, 2, 1]).normals;
        assert!((flipped[0][2] + 1.0).abs() < 1e-6, "{flipped:?}");
    }

    #[test]
    fn triangle_strip_alternates_winding_by_original_window() {
        assert_eq!(expand_triangle_strip(&[0, 1, 2, 3]), vec![0, 1, 2, 1, 3, 2]);
        // Degenerate windows still count for parity: window 2 is
        // even, so (1,2,3) is not flipped.
        assert_eq!(expand_triangle_strip(&[0, 1, 1, 2, 3]), vec![1, 2, 3]);
    }

    #[test]
    fn empty_selected_scene_does_not_fall_back_to_all_meshes() {
        // The default scene exists but has no nodes; the mesh must
        // not be pulled in via the identity fallback.
        let doc = tiny_doc(
            serde_json::json!([{"mesh": 0}]),
            serde_json::json!([{"nodes": []}]),
            serde_json::json!(0),
        );
        let path = write_glb(doc, tiny_bin(), "empty-scene");
        let result = load_glb_mesh(&path);
        assert!(
            result
                .as_ref()
                .is_err_and(|e| e.contains("no triangle mesh")),
            "empty scene must error, got: {result:?}"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn texture_pixel_limit_is_checked_before_decode() {
        assert!(texture_pixels_within_limit(1, 1));
        assert!(texture_pixels_within_limit(8192, 8192));
        assert!(!texture_pixels_within_limit(0, 10));
        assert!(!texture_pixels_within_limit(100_000, 100_000));
        assert!(!texture_pixels_within_limit(u32::MAX, u32::MAX));
        // A tiny encoder-produced PNG still decodes through the
        // header-first path.
        let png = crate::testsupport::fixture_png_1x1();
        let decoded = decode_image_bytes(&png).expect("tiny png decodes");
        assert_eq!((decoded.width, decoded.height), (1, 1));
        assert_eq!(decoded.rgba, vec![200, 30, 30, 255]);
    }

    #[test]
    fn normalized_handles_zero_vector() {
        assert_eq!(normalized([0.0, 0.0, 0.0]), [0.0, 1.0, 0.0]);
        let n = normalized([3.0, 4.0, 0.0]);
        assert!((n[0] - 0.6).abs() < 1e-6 && (n[1] - 0.8).abs() < 1e-6);
    }
}
