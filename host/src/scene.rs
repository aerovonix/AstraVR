//! Loads and draws the Harbor glTF (unlit, textured, with one looping animation).
//!
//! Draw order matches the three.js desktop preview: opaque primitives in node
//! traversal order, then blended ones in traversal order, depth writes on, no culling.

use alvr_common::{
    anyhow::{anyhow, Context, Result},
    glam::{Mat4, Quat, Vec3},
};
use glow::HasContext;
use ndk::asset::AssetManager;
use std::{ffi::CString, sync::mpsc};

pub fn read_asset(assets: &AssetManager, path: &str) -> Result<Vec<u8>> {
    let c = CString::new(path)?;
    let mut a = assets.open(&c).ok_or_else(|| anyhow!("missing asset {path}"))?;
    Ok(a.buffer()?.to_vec())
}

struct Primitive {
    vao: glow::VertexArray,
    count: i32,
    material: usize,
}

struct Material {
    /// None while the textures are unloaded (an OpenXR app has the view).
    texture: Option<glow::Texture>,
    /// Index into the scene's images, and the sampler's wrap modes.
    image: usize,
    wrap: (u32, u32),
    blend: bool,
    color: [f32; 4],
}

#[derive(Clone)]
struct Node {
    children: Vec<usize>,
    mesh: Option<usize>,
    t: Vec3,
    r: Quat,
    s: Vec3,
}

enum Track {
    T(Vec<Vec3>),
    R(Vec<Quat>),
}

struct Channel {
    node: usize,
    times: Vec<f32>,
    track: Track,
}

pub struct Scene {
    program: glow::Program,
    u_mvp: glow::UniformLocation,
    u_color: glow::UniformLocation,
    meshes: Vec<Vec<Primitive>>,
    materials: Vec<Material>,
    nodes: Vec<Node>,
    roots: Vec<usize>,
    channels: Vec<Channel>,
    duration: f32,
    /// The texture files, for loading them again after `unload`.
    dir: String,
    image_uris: Vec<String>,
    /// Images being decoded again on a worker thread, uploaded as they arrive.
    pending: Option<mpsc::Receiver<(usize, image::RgbaImage)>>,
}

const VS: &str = r#"#version 300 es
layout(location = 0) in vec3 a_pos;
layout(location = 1) in vec2 a_uv;
uniform mat4 u_mvp;
out vec2 v_uv;
void main() { v_uv = a_uv; gl_Position = u_mvp * vec4(a_pos, 1.0); }
"#;

const FS: &str = r#"#version 300 es
precision mediump float;
in vec2 v_uv;
uniform sampler2D u_tex;
uniform vec4 u_color;
out vec4 o_color;
void main() { o_color = texture(u_tex, v_uv) * u_color; }
"#;

pub fn compile(gl: &glow::Context, vs: &str, fs: &str) -> Result<glow::Program> {
    unsafe {
        let program = gl.create_program().map_err(|e| anyhow!(e))?;
        for (kind, src) in [(glow::VERTEX_SHADER, vs), (glow::FRAGMENT_SHADER, fs)] {
            let sh = gl.create_shader(kind).map_err(|e| anyhow!(e))?;
            gl.shader_source(sh, src);
            gl.compile_shader(sh);
            if !gl.get_shader_compile_status(sh) {
                return Err(anyhow!("shader: {}", gl.get_shader_info_log(sh)));
            }
            gl.attach_shader(program, sh);
        }
        gl.link_program(program);
        if !gl.get_program_link_status(program) {
            return Err(anyhow!("link: {}", gl.get_program_info_log(program)));
        }
        Ok(program)
    }
}

impl Scene {
    pub fn load(gl: &glow::Context, assets: &AssetManager, dir: &str) -> Result<Self> {
        let doc = gltf::Gltf::from_slice(&read_asset(assets, &format!("{dir}/Harbor.gltf"))?)
            .context("parse gltf")?;
        let buffers: Vec<Vec<u8>> = doc
            .buffers()
            .map(|b| match b.source() {
                gltf::buffer::Source::Uri(uri) => read_asset(assets, &format!("{dir}/{uri}")),
                gltf::buffer::Source::Bin => doc.blob.clone().ok_or_else(|| anyhow!("no GLB blob")),
            })
            .collect::<Result<_>>()?;
        let get = |b: gltf::Buffer| buffers.get(b.index()).map(|v| v.as_slice());

        let program = compile(gl, VS, FS)?;
        let (u_mvp, u_color) = unsafe {
            (
                gl.get_uniform_location(program, "u_mvp").ok_or_else(|| anyhow!("u_mvp"))?,
                gl.get_uniform_location(program, "u_color").ok_or_else(|| anyhow!("u_color"))?,
            )
        };

        // Textures: decode each image once, upload as sRGB with mipmaps.
        let mut images = Vec::new();
        let mut image_uris = Vec::new();
        for img in doc.images() {
            let gltf::image::Source::Uri { uri, .. } = img.source() else {
                return Err(anyhow!("embedded images are not supported"));
            };
            let bytes = read_asset(assets, &format!("{dir}/{uri}"))?;
            let rgba = image::load_from_memory(&bytes).with_context(|| uri.to_string())?.to_rgba8();
            images.push(rgba);
            image_uris.push(uri.to_string());
        }
        let mut materials = Vec::new();
        for m in doc.materials() {
            let pbr = m.pbr_metallic_roughness();
            let tex_info = pbr.base_color_texture().ok_or_else(|| anyhow!("untextured material"))?;
            let tex = tex_info.texture();
            let image = tex.source().index();
            let sampler = tex.sampler();
            let wrap = |w: gltf::texture::WrappingMode| match w {
                gltf::texture::WrappingMode::ClampToEdge => glow::CLAMP_TO_EDGE,
                gltf::texture::WrappingMode::MirroredRepeat => glow::MIRRORED_REPEAT,
                gltf::texture::WrappingMode::Repeat => glow::REPEAT,
            };
            let wrap = (wrap(sampler.wrap_s()), wrap(sampler.wrap_t()));
            let texture = Some(upload(gl, &images[image], wrap)?);
            materials.push(Material {
                texture,
                image,
                wrap,
                blend: m.alpha_mode() == gltf::material::AlphaMode::Blend,
                color: pbr.base_color_factor(),
            });
        }

        let mut meshes = Vec::new();
        for mesh in doc.meshes() {
            let mut prims = Vec::new();
            for p in mesh.primitives() {
                let r = p.reader(get);
                let pos: Vec<[f32; 3]> = r.read_positions().ok_or_else(|| anyhow!("no positions"))?.collect();
                let uv: Vec<[f32; 2]> = r
                    .read_tex_coords(0)
                    .map(|t| t.into_f32().collect())
                    .unwrap_or_else(|| vec![[0.0; 2]; pos.len()]);
                let idx: Vec<u32> = match r.read_indices() {
                    Some(i) => i.into_u32().collect(),
                    None => (0..pos.len() as u32).collect(),
                };
                let mut interleaved = Vec::with_capacity(pos.len() * 5);
                for (p, t) in pos.iter().zip(&uv) {
                    interleaved.extend_from_slice(&[p[0], p[1], p[2], t[0], t[1]]);
                }
                let vao = unsafe {
                    let vao = gl.create_vertex_array().map_err(|e| anyhow!(e))?;
                    gl.bind_vertex_array(Some(vao));
                    let vb = gl.create_buffer().map_err(|e| anyhow!(e))?;
                    gl.bind_buffer(glow::ARRAY_BUFFER, Some(vb));
                    gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, as_bytes(&interleaved), glow::STATIC_DRAW);
                    let ib = gl.create_buffer().map_err(|e| anyhow!(e))?;
                    gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, Some(ib));
                    gl.buffer_data_u8_slice(glow::ELEMENT_ARRAY_BUFFER, as_bytes(&idx), glow::STATIC_DRAW);
                    gl.enable_vertex_attrib_array(0);
                    gl.vertex_attrib_pointer_f32(0, 3, glow::FLOAT, false, 20, 0);
                    gl.enable_vertex_attrib_array(1);
                    gl.vertex_attrib_pointer_f32(1, 2, glow::FLOAT, false, 20, 12);
                    gl.bind_vertex_array(None);
                    vao
                };
                prims.push(Primitive {
                    vao,
                    count: idx.len() as i32,
                    material: p.material().index().unwrap_or(0),
                });
            }
            meshes.push(prims);
        }

        let nodes = doc
            .nodes()
            .map(|n| {
                let (t, r, s) = n.transform().decomposed();
                Node {
                    children: n.children().map(|c| c.index()).collect(),
                    mesh: n.mesh().map(|m| m.index()),
                    t: Vec3::from(t),
                    r: Quat::from_array(r),
                    s: Vec3::from(s),
                }
            })
            .collect();
        let roots = doc
            .default_scene()
            .or_else(|| doc.scenes().next())
            .ok_or_else(|| anyhow!("no scene"))?
            .nodes()
            .map(|n| n.index())
            .collect();

        let mut channels = Vec::new();
        let mut duration = 0.0f32;
        for anim in doc.animations() {
            for ch in anim.channels() {
                let r = ch.reader(get);
                let times: Vec<f32> = r.read_inputs().ok_or_else(|| anyhow!("anim inputs"))?.collect();
                duration = duration.max(times.last().copied().unwrap_or(0.0));
                let track = match r.read_outputs().ok_or_else(|| anyhow!("anim outputs"))? {
                    gltf::animation::util::ReadOutputs::Translations(t) => Track::T(t.map(Vec3::from).collect()),
                    gltf::animation::util::ReadOutputs::Rotations(q) => {
                        Track::R(q.into_f32().map(Quat::from_array).collect())
                    }
                    _ => continue, // scale / morph targets are not used by this scene
                };
                channels.push(Channel { node: ch.target().node().index(), times, track });
            }
        }
        log::info!(
            "Scene loaded: {} nodes, {} meshes, {} materials, {} channels over {:.0} s",
            doc.nodes().count(),
            meshes.len(),
            materials.len(),
            channels.len(),
            duration
        );

        Ok(Self {
            program,
            u_mvp,
            u_color,
            meshes,
            materials,
            nodes,
            roots,
            channels,
            duration,
            dir: dir.to_string(),
            image_uris,
            pending: None,
        })
    }

    /// Every texture is on the GPU: the scene can be drawn.
    pub fn ready(&self) -> bool {
        self.materials.iter().all(|m| m.texture.is_some())
    }

    /// Frees the textures (most of the scene's memory) for an app that has the view.
    pub fn unload(&mut self, gl: &glow::Context) {
        self.pending = None;
        let mut freed = 0;
        for m in &mut self.materials {
            if let Some(t) = m.texture.take() {
                unsafe { gl.delete_texture(t) };
                freed += 1;
            }
        }
        if freed > 0 {
            log::info!("environment unloaded ({freed} textures freed)");
        }
    }

    /// Brings the textures back: decodes them on a worker thread, then uploads one image per
    /// call so the headset's frames keep coming. Call every frame until `ready`.
    pub fn reload(&mut self, gl: &glow::Context, assets: &AssetManager) {
        if self.ready() {
            return;
        }
        let Some(rx) = &self.pending else {
            // Reading the files is quick; decoding them is the slow part.
            let mut files = Vec::new();
            for (i, uri) in self.image_uris.iter().enumerate() {
                match read_asset(assets, &format!("{}/{uri}", self.dir)) {
                    Ok(b) => files.push((i, uri.clone(), b)),
                    Err(e) => log::warn!("environment: {e:#}"),
                }
            }
            let (tx, rx) = mpsc::channel();
            std::thread::spawn(move || {
                for (i, uri, bytes) in files {
                    match image::load_from_memory(&bytes) {
                        Ok(img) => {
                            if tx.send((i, img.to_rgba8())).is_err() {
                                return; // unloaded again meanwhile
                            }
                        }
                        Err(e) => log::warn!("environment: {uri}: {e}"),
                    }
                }
            });
            self.pending = Some(rx);
            return;
        };
        match rx.try_recv() {
            Ok((i, img)) => {
                for m in self.materials.iter_mut().filter(|m| m.image == i && m.texture.is_none()) {
                    match upload(gl, &img, m.wrap) {
                        Ok(t) => m.texture = Some(t),
                        Err(e) => log::warn!("environment: {e:#}"),
                    }
                }
                if self.ready() {
                    self.pending = None;
                    log::info!("environment loaded again");
                }
            }
            Err(mpsc::TryRecvError::Empty) => {}
            // The worker finished without every image (a decode failed): try again.
            Err(mpsc::TryRecvError::Disconnected) => self.pending = None,
        }
    }

    fn animated_nodes(&self, time: f32) -> Vec<Node> {
        let mut nodes = self.nodes.clone();
        if self.duration <= 0.0 {
            return nodes;
        }
        let t = time.rem_euclid(self.duration);
        for ch in &self.channels {
            let n = ch.times.len();
            if n == 0 {
                continue;
            }
            let i = ch.times.partition_point(|&k| k <= t).clamp(1, n) - 1;
            let j = (i + 1).min(n - 1);
            let span = ch.times[j] - ch.times[i];
            let f = if span > 0.0 { ((t - ch.times[i]) / span).clamp(0.0, 1.0) } else { 0.0 };
            match &ch.track {
                Track::T(v) => nodes[ch.node].t = v[i].lerp(v[j], f),
                Track::R(v) => nodes[ch.node].r = v[i].slerp(v[j], f),
            }
        }
        nodes
    }

    /// Draws the scene for one view. The caller sets the viewport and framebuffer.
    pub fn draw(&self, gl: &glow::Context, view_proj: Mat4, time: f32) {
        if !self.ready() {
            return;
        }
        let nodes = self.animated_nodes(time);
        // Flatten the hierarchy in traversal order.
        let mut draws: Vec<(Mat4, usize)> = Vec::new();
        let mut stack: Vec<(usize, Mat4)> = self.roots.iter().rev().map(|&r| (r, Mat4::IDENTITY)).collect();
        while let Some((idx, parent)) = stack.pop() {
            let n = &nodes[idx];
            let world = parent * Mat4::from_scale_rotation_translation(n.s, n.r, n.t);
            if let Some(m) = n.mesh {
                draws.push((world, m));
            }
            for &c in n.children.iter().rev() {
                stack.push((c, world));
            }
        }

        unsafe {
            gl.use_program(Some(self.program));
            gl.active_texture(glow::TEXTURE0);
            gl.enable(glow::DEPTH_TEST);
            gl.depth_func(glow::LEQUAL);
            gl.depth_mask(true);
            gl.disable(glow::CULL_FACE);
            for blend_pass in [false, true] {
                if blend_pass {
                    gl.enable(glow::BLEND);
                    gl.blend_func_separate(
                        glow::SRC_ALPHA,
                        glow::ONE_MINUS_SRC_ALPHA,
                        glow::ONE,
                        glow::ONE_MINUS_SRC_ALPHA,
                    );
                } else {
                    gl.disable(glow::BLEND);
                }
                for (world, mesh) in &draws {
                    let mvp = view_proj * *world;
                    gl.uniform_matrix_4_f32_slice(Some(&self.u_mvp), false, &mvp.to_cols_array());
                    for p in &self.meshes[*mesh] {
                        let mat = &self.materials[p.material];
                        if mat.blend != blend_pass {
                            continue;
                        }
                        gl.uniform_4_f32_slice(Some(&self.u_color), &mat.color);
                        gl.bind_texture(glow::TEXTURE_2D, mat.texture);
                        gl.bind_vertex_array(Some(p.vao));
                        gl.draw_elements(glow::TRIANGLES, p.count, glow::UNSIGNED_INT, 0);
                    }
                }
            }
            gl.disable(glow::BLEND);
            gl.bind_vertex_array(None);
        }
    }
}

/// Uploads an image as an sRGB texture with mipmaps.
fn upload(gl: &glow::Context, img: &image::RgbaImage, wrap: (u32, u32)) -> Result<glow::Texture> {
    unsafe {
        let t = gl.create_texture().map_err(|e| anyhow!(e))?;
        gl.bind_texture(glow::TEXTURE_2D, Some(t));
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            glow::SRGB8_ALPHA8 as i32,
            img.width() as i32,
            img.height() as i32,
            0,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(Some(img.as_raw())),
        );
        gl.generate_mipmap(glow::TEXTURE_2D);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, wrap.0 as i32);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, wrap.1 as i32);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR_MIPMAP_LINEAR as i32);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
        // 0x84FE = TEXTURE_MAX_ANISOTROPY_EXT; Adreno supports it and the floor needs it.
        gl.tex_parameter_f32(glow::TEXTURE_2D, 0x84FE, 8.0);
        Ok(t)
    }
}

pub fn as_bytes<T: Copy>(v: &[T]) -> &[u8] {
    unsafe { std::slice::from_raw_parts(v.as_ptr() as *const u8, std::mem::size_of_val(v)) }
}
