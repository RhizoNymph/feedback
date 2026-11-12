//! 3D models (ADR-83, W5): glTF 2.0 files (`.glb`, or `.gltf` with its buffers), flattened
//! into parts the world renderer can draw. Each part is a triangle list with the node
//! transforms baked in and its material's base colour.
//!
//! Models live in the project's `models/` folder and are referred to by that relative path, so
//! a project carries its models with it (Save As copies them).

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, anyhow};
use glam::{Mat4, Vec3};

pub const MODELS_DIR: &str = "models";

/// One drawable piece of a model.
pub struct Part {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub indices: Vec<u32>,
    /// The material's base colour (linear RGB).
    pub color: [f32; 3],
    /// Texture coordinates (empty without a texture).
    pub uvs: Vec<[f32; 2]>,
    /// The material's base colour texture, as sRGB RGBA8.
    pub texture: Option<Texture>,
}

pub struct Texture {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// An image from the file as RGBA8 (the formats glTF images decode to).
fn rgba(image: &gltf::image::Data) -> Option<Texture> {
    use gltf::image::Format;
    let px = &image.pixels;
    let rgba: Vec<u8> = match image.format {
        Format::R8G8B8A8 => px.clone(),
        Format::R8G8B8 => px.chunks_exact(3).flat_map(|c| [c[0], c[1], c[2], 255]).collect(),
        Format::R8G8 => px.chunks_exact(2).flat_map(|c| [c[0], c[0], c[0], c[1]]).collect(),
        Format::R8 => px.iter().flat_map(|v| [*v, *v, *v, 255]).collect(),
        _ => return None,
    };
    Some(Texture { width: image.width, height: image.height, rgba })
}

pub struct Model {
    pub parts: Vec<Part>,
    /// Its bounding box in its own space: lowest and highest corners.
    pub bounds: [[f32; 3]; 2],
}

/// Reads a glTF file into parts.
pub fn load(path: &Path) -> Result<Model> {
    let (doc, buffers, images) = gltf::import(path).with_context(|| format!("reading {}", path.display()))?;
    let scene = doc.default_scene().or_else(|| doc.scenes().next()).ok_or_else(|| anyhow!("{} has no scene", path.display()))?;
    let mut parts = Vec::new();
    let mut lo = Vec3::splat(f32::MAX);
    let mut hi = Vec3::splat(f32::MIN);
    fn walk(node: gltf::Node, parent: Mat4, buffers: &[gltf::buffer::Data], images: &[gltf::image::Data], parts: &mut Vec<Part>, lo: &mut Vec3, hi: &mut Vec3) {
        let m = parent * Mat4::from_cols_array_2d(&node.transform().matrix());
        if let Some(mesh) = node.mesh() {
            let normal_m = glam::Mat3::from_mat4(m).inverse().transpose();
            for prim in mesh.primitives() {
                if prim.mode() != gltf::mesh::Mode::Triangles {
                    continue;
                }
                let reader = prim.reader(|b| buffers.get(b.index()).map(|d| &d.0[..]));
                let Some(positions) = reader.read_positions() else { continue };
                let positions: Vec<[f32; 3]> = positions
                    .map(|p| {
                        let w = m.transform_point3(Vec3::from(p));
                        *lo = lo.min(w);
                        *hi = hi.max(w);
                        w.into()
                    })
                    .collect();
                let indices: Vec<u32> = match reader.read_indices() {
                    Some(i) => i.into_u32().collect(),
                    None => (0..positions.len() as u32).collect(),
                };
                let normals: Vec<[f32; 3]> = match reader.read_normals() {
                    Some(n) => n.map(|n| (normal_m * Vec3::from(n)).normalize_or_zero().into()).collect(),
                    None => flat_normals(&positions, &indices),
                };
                let pbr = prim.material().pbr_metallic_roughness();
                let c = pbr.base_color_factor();
                let texture = pbr.base_color_texture().and_then(|t| images.get(t.texture().source().index())).and_then(rgba);
                let uvs: Vec<[f32; 2]> = match (&texture, reader.read_tex_coords(0)) {
                    (Some(_), Some(t)) => t.into_f32().collect(),
                    _ => Vec::new(),
                };
                // A texture without coordinates can't be placed: just the colour then.
                let texture = texture.filter(|_| uvs.len() == positions.len());
                parts.push(Part { positions, normals, indices, color: [c[0], c[1], c[2]], uvs, texture });
            }
        }
        for child in node.children() {
            walk(child, m, buffers, images, parts, lo, hi);
        }
    }
    for node in scene.nodes() {
        walk(node, Mat4::IDENTITY, &buffers, &images, &mut parts, &mut lo, &mut hi);
    }
    if parts.is_empty() {
        return Err(anyhow!("{} has no triangles", path.display()));
    }
    Ok(Model { parts, bounds: [lo.into(), hi.into()] })
}

/// Normals for a mesh that has none: each vertex gets the normal of the last face it's in.
fn flat_normals(positions: &[[f32; 3]], indices: &[u32]) -> Vec<[f32; 3]> {
    let mut normals = vec![[0.0, 1.0, 0.0]; positions.len()];
    for tri in indices.chunks_exact(3) {
        let [a, b, c] = [tri[0], tri[1], tri[2]].map(|i| Vec3::from(positions[i as usize]));
        let n = (b - a).cross(c - a).normalize_or_zero();
        for i in tri {
            normals[*i as usize] = n.into();
        }
    }
    normals
}

/// Copies a model file (and, for `.gltf`, the files it refers to) into the project's
/// `models/` folder. Returns its path relative to the project.
pub fn import(file: &Path, project_dir: &Path) -> Result<PathBuf> {
    // It has to load before it's worth copying.
    load(file)?;
    let dir = project_dir.join(MODELS_DIR);
    std::fs::create_dir_all(&dir)?;
    let name = file.file_name().ok_or_else(|| anyhow!("no file name"))?;
    std::fs::copy(file, dir.join(name))?;
    if file.extension().is_some_and(|e| e.eq_ignore_ascii_case("gltf")) {
        let doc = gltf::Gltf::open(file)?;
        let base = file.parent().unwrap_or(Path::new("."));
        let uris = doc
            .buffers()
            .filter_map(|b| match b.source() {
                gltf::buffer::Source::Uri(u) => Some(u.to_string()),
                _ => None,
            })
            .chain(doc.images().filter_map(|i| match i.source() {
                gltf::image::Source::Uri { uri, .. } => Some(uri.to_string()),
                _ => None,
            }));
        for uri in uris.filter(|u| !u.starts_with("data:")) {
            let to = dir.join(&uri);
            if let Some(parent) = to.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::copy(base.join(&uri), to).with_context(|| format!("copying {uri}"))?;
        }
    }
    Ok(PathBuf::from(MODELS_DIR).join(name))
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A small glTF: a red unit cube under a node moved up 1 m, with its buffer embedded.
    pub fn write_test_model(dir: &Path) -> PathBuf {
        write_cube(dir, false)
    }

    /// The same cube, white, with a 2×1 texture: green on its left (x < 0), blue on its right.
    pub fn write_textured_model(dir: &Path) -> PathBuf {
        write_cube(dir, true)
    }

    fn write_cube(dir: &Path, textured: bool) -> PathBuf {
        let positions: [[f32; 3]; 8] = [
            [-0.5, -0.5, 0.5], [0.5, -0.5, 0.5], [0.5, 0.5, 0.5], [-0.5, 0.5, 0.5],
            [-0.5, -0.5, -0.5], [0.5, -0.5, -0.5], [0.5, 0.5, -0.5], [-0.5, 0.5, -0.5],
        ];
        let indices: [u16; 36] = [0, 1, 2, 0, 2, 3, 1, 5, 6, 1, 6, 2, 5, 4, 7, 5, 7, 6, 4, 0, 3, 4, 3, 7, 3, 2, 6, 3, 6, 7, 4, 5, 1, 4, 1, 0];
        let mut bin: Vec<u8> = positions.iter().flatten().flat_map(|f| f.to_le_bytes()).collect();
        let pos_len = bin.len();
        bin.extend(indices.iter().flat_map(|i| i.to_le_bytes()));
        use base64_engine::encode;
        let uv_at = bin.len();
        // u follows x across the cube, so the left half is the first texel and the right the second.
        bin.extend(positions.iter().flat_map(|p| [p[0] + 0.5, 0.5]).flat_map(|f| f.to_le_bytes()));
        let mut png = Vec::new();
        image::RgbaImage::from_raw(2, 1, vec![0, 255, 0, 255, 0, 0, 255, 255])
            .unwrap()
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let (attributes, material, extra) = if textured {
            (
                r#"{ "POSITION": 0, "TEXCOORD_0": 2 }"#.to_string(),
                r#"{ "pbrMetallicRoughness": { "baseColorFactor": [1, 1, 1, 1], "baseColorTexture": { "index": 0 } } }"#.to_string(),
                format!(
                    r#",
  "textures": [{{ "source": 0 }}],
  "images": [{{ "uri": "data:image/png;base64,{}" }}]"#,
                    encode(&png)
                ),
            )
        } else {
            (r#"{ "POSITION": 0 }"#.to_string(), r#"{ "pbrMetallicRoughness": { "baseColorFactor": [1, 0, 0, 1] } }"#.to_string(), String::new())
        };
        let json = format!(
            r#"{{
  "asset": {{ "version": "2.0" }},
  "scene": 0,
  "scenes": [{{ "nodes": [0] }}],
  "nodes": [{{ "mesh": 0, "translation": [0, 1, 0] }}],
  "meshes": [{{ "primitives": [{{ "attributes": {attributes}, "indices": 1, "material": 0 }}] }}],
  "materials": [{material}]{extra},
  "buffers": [{{ "byteLength": {total}, "uri": "data:application/octet-stream;base64,{data}" }}],
  "bufferViews": [
    {{ "buffer": 0, "byteOffset": 0, "byteLength": {pos_len} }},
    {{ "buffer": 0, "byteOffset": {pos_len}, "byteLength": 72 }},
    {{ "buffer": 0, "byteOffset": {uv_at}, "byteLength": 64 }}
  ],
  "accessors": [
    {{ "bufferView": 0, "componentType": 5126, "count": 8, "type": "VEC3", "min": [-0.5, -0.5, -0.5], "max": [0.5, 0.5, 0.5] }},
    {{ "bufferView": 1, "componentType": 5123, "count": 36, "type": "SCALAR" }},
    {{ "bufferView": 2, "componentType": 5126, "count": 8, "type": "VEC2" }}
  ]
}}"#,
            total = bin.len(),
            data = encode(&bin),
        );
        std::fs::create_dir_all(dir).unwrap();
        let path = dir.join(if textured { "textured-cube.gltf" } else { "cube.gltf" });
        std::fs::write(&path, json).unwrap();
        path
    }

    /// Standard base64 (only for writing the test model).
    mod base64_engine {
        pub fn encode(data: &[u8]) -> String {
            const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
            let mut out = String::new();
            for chunk in data.chunks(3) {
                let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
                let n = (b[0] as u32) << 16 | (b[1] as u32) << 8 | b[2] as u32;
                for i in 0..4 {
                    if i <= chunk.len() {
                        out.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
                    } else {
                        out.push('=');
                    }
                }
            }
            out
        }
    }

    #[test]
    fn a_gltf_loads_with_its_node_transform_colour_and_normals() {
        let dir = std::env::temp_dir().join(format!("feedback-model-{}", std::process::id()));
        let path = write_test_model(&dir);
        let m = load(&path).unwrap();
        assert_eq!(m.parts.len(), 1);
        let p = &m.parts[0];
        assert_eq!((p.positions.len(), p.indices.len()), (8, 36));
        assert_eq!(p.color, [1.0, 0.0, 0.0]);
        // Moved up by its node: from y 0.5 to 1.5.
        assert_eq!(m.bounds, [[-0.5, 0.5, -0.5], [0.5, 1.5, 0.5]]);
        // No normals in the file: worked out, unit length.
        assert!(p.normals.iter().all(|n| (Vec3::from(*n).length() - 1.0).abs() < 1e-4));
        // Importing copies it into the project's models folder.
        let project = dir.join("project");
        let rel = import(&path, &project).unwrap();
        assert_eq!(rel, PathBuf::from("models").join("cube.gltf"));
        assert!(project.join(&rel).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_gltf_base_colour_texture_loads_with_its_coordinates() {
        let dir = std::env::temp_dir().join(format!("feedback-model-tex-{}", std::process::id()));
        let m = load(&write_textured_model(&dir)).unwrap();
        let p = &m.parts[0];
        let t = p.texture.as_ref().expect("the texture");
        assert_eq!((t.width, t.height), (2, 1));
        assert_eq!(&t.rgba[..], &[0, 255, 0, 255, 0, 0, 255, 255]);
        assert_eq!(p.uvs.len(), 8);
        assert_eq!(p.uvs[0], [0.0, 0.5]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
