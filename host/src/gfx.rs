//! Rendering: stereo eye buffers for the stream, plus the tablet screen (preview and spectator view).

use crate::{egl::Egl, launcher, math, models, scene, ui, windows::WindowDraw, xr};
use std::sync::Arc;
use alvr_common::{
    anyhow::{anyhow, Result},
    glam::{Mat4, Quat, Vec3},
    Fov, Pose,
};
use glow::HasContext;
use ndk::asset::AssetManager;

pub const MSAA: i32 = 4;

pub struct StereoFrame {
    pub head: Pose,
    pub eyes: [Pose; 2],
    pub fovs: [Fov; 2],
    pub hands: [Option<Pose>; 2],
    /// An OpenXR app's layers: drawn instead of AstraVR's environment.
    pub xr: Vec<crate::xr::Layer>,
    pub ui: UiFrame,
}

/// Everything interactive drawn on top of the environment.
pub struct UiFrame {
    pub scene: ui::Scene,
    /// Menu panel model matrix (unit quad), when the menu is open.
    pub panel: Option<Mat4>,
    /// Where each hand's laser meets the panel.
    pub hits: [Option<Vec3>; 2],
    pub active_hand: usize,
    pub controllers: [ControllerVisual; 2],
    /// App windows (content + bar), drawn under the launcher panel.
    pub windows: Vec<WindowDraw>,
    /// The VR keyboard: model matrix and texture.
    pub keyboard: Option<(Mat4, glow::Texture)>,
}

/// Live button state, shown on the controller models.
#[derive(Default, Clone, Copy)]
pub struct ControllerVisual {
    pub trigger: f32,
    pub squeeze: f32,
    pub primary: bool,
    pub secondary: bool,
    pub stick: bool,
}

/// An sRGB color target with an MSAA render buffer that resolves into a texture.
pub struct EyeTarget {
    pub width: i32,
    pub height: i32,
    msaa_fb: glow::Framebuffer,
    msaa_color: glow::Renderbuffer,
    msaa_depth: glow::Renderbuffer,
    resolve_fb: glow::Framebuffer,
    pub texture: glow::Texture,
}

impl EyeTarget {
    pub fn new(gl: &glow::Context, width: i32, height: i32) -> Result<Self> {
        unsafe {
            let texture = gl.create_texture().map_err(|e| anyhow!(e))?;
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            gl.tex_storage_2d(glow::TEXTURE_2D, 1, glow::SRGB8_ALPHA8, width, height);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);
            let resolve_fb = gl.create_framebuffer().map_err(|e| anyhow!(e))?;
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(resolve_fb));
            gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(texture), 0);

            let msaa_color = gl.create_renderbuffer().map_err(|e| anyhow!(e))?;
            gl.bind_renderbuffer(glow::RENDERBUFFER, Some(msaa_color));
            gl.renderbuffer_storage_multisample(glow::RENDERBUFFER, MSAA, glow::SRGB8_ALPHA8, width, height);
            let msaa_depth = gl.create_renderbuffer().map_err(|e| anyhow!(e))?;
            gl.bind_renderbuffer(glow::RENDERBUFFER, Some(msaa_depth));
            gl.renderbuffer_storage_multisample(glow::RENDERBUFFER, MSAA, glow::DEPTH_COMPONENT24, width, height);
            let msaa_fb = gl.create_framebuffer().map_err(|e| anyhow!(e))?;
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(msaa_fb));
            gl.framebuffer_renderbuffer(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::RENDERBUFFER, Some(msaa_color));
            gl.framebuffer_renderbuffer(glow::FRAMEBUFFER, glow::DEPTH_ATTACHMENT, glow::RENDERBUFFER, Some(msaa_depth));
            let status = gl.check_framebuffer_status(glow::FRAMEBUFFER);
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            if status != glow::FRAMEBUFFER_COMPLETE {
                return Err(anyhow!("eye framebuffer incomplete: 0x{status:x}"));
            }
            Ok(Self { width, height, msaa_fb, msaa_color, msaa_depth, resolve_fb, texture })
        }
    }

    /// The left eye as it was last rendered, as a PNG (a test hook: see "shot" in lib.rs).
    pub fn save_left_eye(&self, gl: &glow::Context, path: &std::path::Path) -> Result<()> {
        let (w, h) = (self.width / 2, self.height);
        let mut px = vec![0u8; (w * h * 4) as usize];
        unsafe {
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(self.resolve_fb));
            gl.read_pixels(0, 0, w, h, glow::RGBA, glow::UNSIGNED_BYTE, glow::PixelPackData::Slice(Some(&mut px)));
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, None);
        }
        // GL rows run bottom-up.
        let row = (w * 4) as usize;
        let flipped: Vec<u8> = px.chunks(row).rev().flatten().copied().collect();
        let img = image::RgbaImage::from_raw(w as u32, h as u32, flipped).ok_or_else(|| anyhow!("bad size"))?;
        let small = image::imageops::resize(&img, w as u32 / 2, h as u32 / 2, image::imageops::FilterType::Triangle);
        small.save(path).map_err(|e| anyhow!(e))?;
        Ok(())
    }

    pub fn destroy(self, gl: &glow::Context) {
        unsafe {
            gl.delete_framebuffer(self.msaa_fb);
            gl.delete_framebuffer(self.resolve_fb);
            gl.delete_renderbuffer(self.msaa_color);
            gl.delete_renderbuffer(self.msaa_depth);
            gl.delete_texture(self.texture);
        }
    }

    fn begin(&self, gl: &glow::Context) {
        self.begin_with(gl, [0.0, 0.0, 0.0]);
    }

    fn begin_with(&self, gl: &glow::Context, clear: [f32; 3]) {
        unsafe {
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.msaa_fb));
            gl.viewport(0, 0, self.width, self.height);
            gl.disable(glow::SCISSOR_TEST);
            gl.clear_color(clear[0], clear[1], clear[2], 1.0);
            gl.depth_mask(true);
            gl.clear(glow::COLOR_BUFFER_BIT | glow::DEPTH_BUFFER_BIT);
        }
    }

    fn resolve(&self, gl: &glow::Context) {
        unsafe {
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(self.msaa_fb));
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(self.resolve_fb));
            gl.blit_framebuffer(
                0, 0, self.width, self.height, 0, 0, self.width, self.height,
                glow::COLOR_BUFFER_BIT, glow::NEAREST,
            );
            gl.invalidate_framebuffer(glow::READ_FRAMEBUFFER, &[glow::COLOR_ATTACHMENT0, glow::DEPTH_ATTACHMENT]);
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        }
    }
}

const BLIT_VS: &str = r#"#version 300 es
uniform vec4 u_src; // uv offset (xy) and scale (zw)
out vec2 v_uv;
void main() {
    vec2 p = vec2(float((gl_VertexID << 1) & 2), float(gl_VertexID & 2));
    v_uv = u_src.xy + p * u_src.zw;
    gl_Position = vec4(p * 2.0 - 1.0, 0.0, 1.0);
}
"#;

// Samples the sRGB eye texture (decoded to linear) and re-encodes to sRGB for surfaces
// that do not do it themselves (the encoder input and the tablet window).
const BLIT_FS: &str = r#"#version 300 es
precision mediump float;
in vec2 v_uv;
uniform sampler2D u_tex;
out vec4 o_color;
vec3 to_srgb(vec3 c) {
    return mix(c * 12.92, 1.055 * pow(c, vec3(1.0 / 2.4)) - 0.055, step(0.0031308, c));
}
void main() { o_color = vec4(to_srgb(texture(u_tex, v_uv).rgb), 1.0); }
"#;

const LINE_VS: &str = r#"#version 300 es
layout(location = 0) in vec3 a_pos;
uniform mat4 u_mvp;
void main() { gl_Position = u_mvp * vec4(a_pos, 1.0); }
"#;
const LINE_FS: &str = r#"#version 300 es
precision mediump float;
uniform vec4 u_color;
out vec4 o_color;
void main() { o_color = u_color; }
"#;

const MESH_VS: &str = r#"#version 300 es
layout(location = 0) in vec3 a_pos;
layout(location = 1) in vec3 a_nrm;
uniform mat4 u_vp;
uniform mat4 u_model;
out vec3 v_n;
void main() {
    v_n = mat3(u_model) * a_nrm;
    gl_Position = u_vp * u_model * vec4(a_pos, 1.0);
}
"#;
const MESH_FS: &str = r#"#version 300 es
precision mediump float;
in vec3 v_n;
uniform vec3 u_color;
uniform vec3 u_emit;
out vec4 o_color;
void main() {
    vec3 n = normalize(v_n);
    float l = 0.30 + 0.70 * max(dot(n, normalize(vec3(0.3, 1.0, 0.45))), 0.0);
    float rim = pow(1.0 - abs(n.z), 3.0) * 0.15;
    o_color = vec4(u_color * l + u_emit + rim, 1.0);
}
"#;

// The menu panel: a unit quad from gl_VertexID (triangle strip), textured with the canvas.
const PANEL_VS: &str = r#"#version 300 es
uniform mat4 u_mvp;
out vec2 v_uv;
void main() {
    vec2 p = vec2(float(gl_VertexID & 1), float(gl_VertexID >> 1));
    v_uv = p; // egui_glow draws with the top row at the top of the texture
    gl_Position = u_mvp * vec4(p - 0.5, 0.0, 1.0);
}
"#;
// egui draws premultiplied, gamma-encoded color into an RGBA8 texture. The eye buffer is
// sRGB (blending in linear light), so decode here and keep the alpha premultiplied.
const PANEL_FS: &str = r#"#version 300 es
precision mediump float;
in vec2 v_uv;
uniform sampler2D u_tex;
out vec4 o_color;
vec3 to_linear(vec3 c) {
    return mix(c / 12.92, pow((c + 0.055) / 1.055, vec3(2.4)), step(0.04045, c));
}
void main() {
    vec4 c = texture(u_tex, v_uv);
    vec3 straight = c.a > 0.0 ? c.rgb / c.a : vec3(0.0);
    o_color = vec4(to_linear(straight) * c.a, c.a);
}
"#;

// App windows: an AHardwareBuffer from the virtual display, bound as an external texture.
// Rows run top-down in the buffer, so v is flipped. The window is minified at reading
// distance and external textures have no mipmaps: four taps smooth the aliasing.
// Drawn as a strip of APP_COLUMNS columns, bent around a vertical cylinder when u_arc > 0
// (u_rw = radius / width; the model matrix scales x by the width, y by the height).
const APP_COLUMNS: i32 = 32;
const APP_VS: &str = r#"#version 300 es
uniform mat4 u_mvp;
uniform float u_arc;
uniform float u_rw;
uniform float u_r;
out vec2 v_uv;
void main() {
    float u = float(gl_VertexID >> 1) / float(COLUMNS);
    float y = float(gl_VertexID & 1);
    v_uv = vec2(u, 1.0 - y);
    vec3 p = vec3(u - 0.5, y - 0.5, 0.0);
    if (u_arc > 0.0001) {
        float a = (u - 0.5) * u_arc;
        p.x = u_rw * sin(a);
        p.z = u_r * (1.0 - cos(a)); // z is not scaled by the model matrix: meters
    }
    gl_Position = u_mvp * vec4(p, 1.0);
}
"#;
const APP_FS: &str = r#"#version 300 es
#extension GL_OES_EGL_image_external_essl3 : require
precision mediump float;
in vec2 v_uv;
uniform samplerExternalOES u_tex;
uniform vec2 u_texel;
uniform float u_ready;
out vec4 o_color;
vec3 to_linear(vec3 c) {
    return mix(c / 12.92, pow((c + 0.055) / 1.055, vec3(2.4)), step(0.04045, c));
}
void main() {
    if (u_ready < 0.5) {
        o_color = vec4(0.006, 0.006, 0.025, 1.0);
        return;
    }
    vec2 o = u_texel * 0.5;
    vec3 c = texture(u_tex, v_uv + vec2(-o.x, -o.y)).rgb + texture(u_tex, v_uv + vec2(o.x, -o.y)).rgb
           + texture(u_tex, v_uv + vec2(-o.x, o.y)).rgb + texture(u_tex, v_uv + vec2(o.x, o.y)).rgb;
    o_color = vec4(to_linear(c * 0.25), 1.0);
}
"#;

// OpenXR app layers: a textured unit square placed by the model matrix. Swapchain images
// are GL textures (v up), sampled at the layer's sub-rectangle.
const LAYER_VS: &str = r#"#version 300 es
uniform mat4 u_mvp;
uniform vec4 u_uv;
out highp vec2 v_uv;
void main() {
    vec2 p = vec2(float(gl_VertexID & 1), float(gl_VertexID >> 1));
    v_uv = u_uv.xy + p * u_uv.zw;
    gl_Position = u_mvp * vec4(p, 0.0, 1.0);
}
"#;
// u_mode: 0 opaque, 1 premultiplied alpha, 2 straight alpha. Output is linear and
// premultiplied, for the sRGB eye buffer.
const LAYER_FS: &str = r#"#version 300 es
precision mediump float;
in highp vec2 v_uv;
uniform sampler2D u_tex;
uniform float u_srgb;
uniform float u_mode;
out vec4 o_color;
vec3 to_linear(vec3 c) {
    return mix(c / 12.92, pow((c + 0.055) / 1.055, vec3(2.4)), step(0.04045, c));
}
void main() {
    vec4 c = texture(u_tex, v_uv);
    vec3 rgb = u_srgb > 0.5 ? to_linear(c.rgb) : c.rgb;
    if (u_mode < 0.5) {
        o_color = vec4(rgb, 1.0);
    } else if (u_mode < 1.5) {
        o_color = vec4(rgb, c.a);
    } else {
        o_color = vec4(rgb * c.a, c.a);
    }
}
"#;

pub struct Mesh {
    vao: glow::VertexArray,
    count: i32,
}

impl Mesh {
    fn upload(gl: &glow::Context, b: &models::MeshBuilder) -> Result<Self> {
        unsafe {
            let vao = gl.create_vertex_array().map_err(|e| anyhow!(e))?;
            let vbo = gl.create_buffer().map_err(|e| anyhow!(e))?;
            gl.bind_vertex_array(Some(vao));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
            gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, scene::as_bytes(&b.v), glow::STATIC_DRAW);
            gl.enable_vertex_attrib_array(0);
            gl.vertex_attrib_pointer_f32(0, 3, glow::FLOAT, false, 24, 0);
            gl.enable_vertex_attrib_array(1);
            gl.vertex_attrib_pointer_f32(1, 3, glow::FLOAT, false, 24, 12);
            gl.bind_vertex_array(None);
            Ok(Self { vao, count: b.vertex_count() })
        }
    }
}

struct Lines {
    vao: glow::VertexArray,
    minor: i32,
    major: i32,
}

pub struct Gfx {
    pub egl: Egl,
    pub gl: Arc<glow::Context>,
    scene: scene::Scene,
    blit: glow::Program,
    blit_src: glow::UniformLocation,
    blit_vao: glow::VertexArray,
    line: glow::Program,
    line_mvp: glow::UniformLocation,
    line_color: glow::UniformLocation,
    line_vao: glow::VertexArray,
    line_vbo: glow::Buffer,
    preview: Option<EyeTarget>,
    /// Smoothed head pose for the tablet's spectator camera.
    spectator: Option<Pose>,
    /// Tablet window size in pixels, as of the last present.
    pub screen: (i32, i32),
    mesh: glow::Program,
    mesh_vp: glow::UniformLocation,
    mesh_model: glow::UniformLocation,
    mesh_color: glow::UniformLocation,
    mesh_emit: glow::UniformLocation,
    controller_body: [Mesh; 2],
    sphere: Mesh,
    panel: glow::Program,
    panel_mvp: glow::UniformLocation,
    app: glow::Program,
    app_mvp: glow::UniformLocation,
    app_texel: glow::UniformLocation,
    app_ready: glow::UniformLocation,
    app_curve: [glow::UniformLocation; 3],
    layer: glow::Program,
    /// u_mvp, u_uv, u_srgb, u_mode
    layer_u: [glow::UniformLocation; 4],
    panel_tex: glow::Texture,
    panel_fb: glow::Framebuffer,
    egui: egui_glow::Painter,
    /// A still of the Harbor for the launcher's Home page (RGBA8, gamma-encoded).
    pub thumb: Option<egui::TextureId>,
    grid: Lines,
    pub renderer: String,
}

impl Gfx {
    pub fn new(assets: &AssetManager) -> Result<Self> {
        let egl = Egl::new()?;
        let gl = Arc::new(egl.load_gl());
        unsafe {
            log::info!(
                "GL: {} / {}",
                gl.get_parameter_string(glow::RENDERER),
                gl.get_parameter_string(glow::VERSION)
            );
        }
        let scene = scene::Scene::load(&gl, assets, "harbor")?;
        let blit = scene::compile(&gl, BLIT_VS, BLIT_FS)?;
        let line = scene::compile(&gl, LINE_VS, LINE_FS)?;
        let mesh = scene::compile(&gl, MESH_VS, MESH_FS)?;
        let panel = scene::compile(&gl, PANEL_VS, PANEL_FS)?;
        let app_vs = APP_VS.replacen("#version 300 es", &format!("#version 300 es\n#define COLUMNS {APP_COLUMNS}"), 1);
        let app = scene::compile(&gl, &app_vs, APP_FS)?;
        let layer = scene::compile(&gl, LAYER_VS, LAYER_FS)?;
        let controller_body = [
            Mesh::upload(&gl, &models::controller_body(-1.0))?,
            Mesh::upload(&gl, &models::controller_body(1.0))?,
        ];
        let sphere = Mesh::upload(&gl, &models::unit_sphere())?;
        let renderer = unsafe { gl.get_parameter_string(glow::RENDERER) };
        unsafe {
            let u = |p: glow::Program, n: &str| gl.get_uniform_location(p, n).ok_or_else(|| anyhow!("uniform {n}"));
            let mesh_vp = u(mesh, "u_vp")?;
            let mesh_model = u(mesh, "u_model")?;
            let mesh_color = u(mesh, "u_color")?;
            let mesh_emit = u(mesh, "u_emit")?;
            let panel_mvp = u(panel, "u_mvp")?;
            let app_mvp = u(app, "u_mvp")?;
            let app_texel = u(app, "u_texel")?;
            let app_ready = u(app, "u_ready")?;
            let app_curve = [u(app, "u_arc")?, u(app, "u_rw")?, u(app, "u_r")?];
            let layer_u = [u(layer, "u_mvp")?, u(layer, "u_uv")?, u(layer, "u_srgb")?, u(layer, "u_mode")?];

            // Panel texture: egui renders into it, then it is mipmapped because the panel is
            // minified at reading distance.
            let panel_tex = gl.create_texture().map_err(|e| anyhow!(e))?;
            gl.bind_texture(glow::TEXTURE_2D, Some(panel_tex));
            let levels = (launcher::TEX_W.max(launcher::TEX_H) as f32).log2().floor() as i32 + 1;
            gl.tex_storage_2d(glow::TEXTURE_2D, levels, glow::RGBA8, launcher::TEX_W as i32, launcher::TEX_H as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR_MIPMAP_LINEAR as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);
            gl.tex_parameter_f32(glow::TEXTURE_2D, 0x84FE, 8.0); // TEXTURE_MAX_ANISOTROPY_EXT
            let panel_fb = gl.create_framebuffer().map_err(|e| anyhow!(e))?;
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(panel_fb));
            gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(panel_tex), 0);
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            let egui = egui_glow::Painter::new(Arc::clone(&gl), "", None, false)
                .map_err(|e| anyhow!("egui painter: {e}"))?;

            let (minor, major) = models::grid_room();
            let grid_vao = gl.create_vertex_array().map_err(|e| anyhow!(e))?;
            let grid_vbo = gl.create_buffer().map_err(|e| anyhow!(e))?;
            gl.bind_vertex_array(Some(grid_vao));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(grid_vbo));
            let all: Vec<f32> = minor.iter().chain(major.iter()).copied().collect();
            gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, scene::as_bytes(&all), glow::STATIC_DRAW);
            gl.enable_vertex_attrib_array(0);
            gl.vertex_attrib_pointer_f32(0, 3, glow::FLOAT, false, 12, 0);
            gl.bind_vertex_array(None);
            let grid = Lines { vao: grid_vao, minor: (minor.len() / 3) as i32, major: (major.len() / 3) as i32 };

            let blit_src = gl.get_uniform_location(blit, "u_src").ok_or_else(|| anyhow!("u_src"))?;
            let blit_vao = gl.create_vertex_array().map_err(|e| anyhow!(e))?;
            let line_mvp = gl.get_uniform_location(line, "u_mvp").ok_or_else(|| anyhow!("u_mvp"))?;
            let line_color = gl.get_uniform_location(line, "u_color").ok_or_else(|| anyhow!("u_color"))?;
            let line_vao = gl.create_vertex_array().map_err(|e| anyhow!(e))?;
            let line_vbo = gl.create_buffer().map_err(|e| anyhow!(e))?;
            gl.bind_vertex_array(Some(line_vao));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(line_vbo));
            gl.buffer_data_size(glow::ARRAY_BUFFER, 24 * 2, glow::DYNAMIC_DRAW);
            gl.enable_vertex_attrib_array(0);
            gl.vertex_attrib_pointer_f32(0, 3, glow::FLOAT, false, 12, 0);
            gl.bind_vertex_array(None);
            Ok(Self {
                egl, gl, scene, blit, blit_src, blit_vao, line, line_mvp, line_color, line_vao, line_vbo,
                preview: None,
                spectator: None,
                screen: (0, 0),
                mesh, mesh_vp, mesh_model, mesh_color, mesh_emit, controller_body, sphere,
                panel, panel_mvp, app, app_mvp, app_texel, app_ready, app_curve, layer, layer_u, panel_tex, panel_fb, egui, thumb: None, grid, renderer,
            })
        }
    }

    /// Keeps the Harbor's textures on the GPU only while they can be seen: an OpenXR app
    /// that has the view gets the memory, and the scene comes back after it.
    pub fn set_environment(&mut self, wanted: bool, assets: &AssetManager) {
        if wanted {
            self.scene.reload(&self.gl, assets);
        } else {
            self.scene.unload(&self.gl);
        }
    }

    /// Paints the launcher UI into the panel texture.
    pub fn paint_panel(&mut self, out: launcher::PanelOutput) {
        let mut delta = out.textures_delta;
        unsafe {
            self.gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.panel_fb));
            self.gl.viewport(0, 0, launcher::TEX_W as i32, launcher::TEX_H as i32);
            self.gl.disable(glow::SCISSOR_TEST);
            self.gl.clear_color(0.0, 0.0, 0.0, 0.0);
            self.gl.clear(glow::COLOR_BUFFER_BIT);
        }
        self.egui.paint_and_update_textures([launcher::TEX_W, launcher::TEX_H], out.pixels_per_point, &out.primitives, &mut delta);
        unsafe {
            self.gl.disable(glow::SCISSOR_TEST);
            self.gl.bind_texture(glow::TEXTURE_2D, Some(self.panel_tex));
            self.gl.generate_mipmap(glow::TEXTURE_2D);
            self.gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        }
    }

    /// Renders a still of the Harbor for the launcher (once, at startup).
    pub fn make_thumbnail(&mut self, time: f32) -> Result<()> {
        let (w, h) = (960, 540);
        let target = EyeTarget::new(&self.gl, w, h)?;
        target.begin(&self.gl);
        let proj = Mat4::perspective_rh_gl(52f32.to_radians(), w as f32 / h as f32, 0.05, 2000.0);
        let eye = Pose {
            orientation: Quat::from_rotation_y(0.35) * Quat::from_rotation_x(0.05),
            position: Vec3::new(0.0, 1.7, 0.0),
        };
        self.scene.draw(&self.gl, proj * math::pose_matrix(&eye).inverse(), time);
        target.resolve(&self.gl);
        unsafe {
            let gl = &self.gl;
            let tex = gl.create_texture().map_err(|e| anyhow!(e))?;
            gl.bind_texture(glow::TEXTURE_2D, Some(tex));
            gl.tex_storage_2d(glow::TEXTURE_2D, 1, glow::RGBA8, w, h);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
            let fb = gl.create_framebuffer().map_err(|e| anyhow!(e))?;
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fb));
            gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(tex), 0);
            gl.viewport(0, 0, w, h);
            // The blit shader re-encodes the linear eye image to gamma, which egui expects.
            self.blit(target.texture, [0.0, 0.0, 1.0, 1.0]);
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            gl.delete_framebuffer(fb);
            self.thumb = Some(self.egui.register_native_texture(tex));
        }
        target.destroy(&self.gl);
        Ok(())
    }

    /// Renders both eyes side by side into `target` (left half, right half).
    pub fn render_stereo(&self, target: &EyeTarget, frame: &StereoFrame, time: f32) {
        let gl = &self.gl;
        let grid = frame.ui.scene == ui::Scene::Grid && frame.xr.is_empty();
        target.begin_with(gl, if grid { [0.004, 0.005, 0.02] } else { [0.0; 3] });
        let half = target.width / 2;
        for eye in 0..2 {
            unsafe { gl.viewport(eye as i32 * half, 0, half, target.height) };
            let vp = math::projection(&frame.fovs[eye], 0.05, 2000.0) * math::eye_view(&frame.head, &frame.eyes[eye]);
            self.draw_world(vp, frame, 1 << eye, time);
            self.draw_overlay(vp, frame);
        }
        target.resolve(gl);
    }

    /// What is around the user: an OpenXR app's layers (as seen by `eye`, 1 left, 2 right),
    /// or AstraVR's own environment.
    fn draw_world(&self, vp: Mat4, frame: &StereoFrame, eye: u8, time: f32) {
        if !frame.xr.is_empty() {
            self.draw_xr(vp, &frame.xr, eye);
        } else if frame.ui.scene == ui::Scene::Grid {
            self.draw_grid(vp);
        } else {
            self.scene.draw(&self.gl, vp, time);
        }
    }

    fn draw_xr(&self, vp: Mat4, layers: &[xr::Layer], eye: u8) {
        let gl = &self.gl;
        unsafe {
            // Layers are composited in order, back to front, as OpenXR specifies.
            gl.disable(glow::DEPTH_TEST);
            gl.disable(glow::CULL_FACE);
            gl.use_program(Some(self.layer));
            gl.active_texture(glow::TEXTURE0);
            gl.bind_vertex_array(Some(self.blit_vao));
            for l in layers.iter().filter(|l| l.eyes & eye != 0) {
                let mode = match l.blend {
                    xr::Blend::Opaque => {
                        gl.disable(glow::BLEND);
                        0.0
                    }
                    b => {
                        gl.enable(glow::BLEND);
                        gl.blend_func_separate(glow::ONE, glow::ONE_MINUS_SRC_ALPHA, glow::ONE, glow::ONE_MINUS_SRC_ALPHA);
                        if b == xr::Blend::Premultiplied { 1.0 } else { 2.0 }
                    }
                };
                gl.uniform_matrix_4_f32_slice(Some(&self.layer_u[0]), false, &(vp * l.model).to_cols_array());
                gl.uniform_4_f32_slice(Some(&self.layer_u[1]), &l.uv);
                gl.uniform_1_f32(Some(&self.layer_u[2]), if l.srgb { 1.0 } else { 0.0 });
                gl.uniform_1_f32(Some(&self.layer_u[3]), mode);
                gl.bind_texture(glow::TEXTURE_2D, Some(l.texture));
                gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
            }
            gl.disable(glow::BLEND);
            gl.bind_texture(glow::TEXTURE_2D, None);
            gl.bind_vertex_array(None);
            gl.enable(glow::DEPTH_TEST);
        }
    }

    fn draw_grid(&self, vp: Mat4) {
        let gl = &self.gl;
        unsafe {
            gl.enable(glow::DEPTH_TEST);
            gl.disable(glow::BLEND);
            gl.use_program(Some(self.line));
            gl.uniform_matrix_4_f32_slice(Some(&self.line_mvp), false, &vp.to_cols_array());
            gl.bind_vertex_array(Some(self.grid.vao));
            gl.uniform_4_f32_slice(Some(&self.line_color), &[0.03, 0.08, 0.25, 1.0]);
            gl.draw_arrays(glow::LINES, 0, self.grid.minor);
            gl.uniform_4_f32_slice(Some(&self.line_color), &[0.25, 0.55, 1.0, 1.0]);
            gl.draw_arrays(glow::LINES, self.grid.minor, self.grid.major);
            gl.bind_vertex_array(None);
        }
    }

    fn draw_mesh(&self, mesh: &Mesh, model: Mat4, color: [f32; 3], emit: [f32; 3]) {
        let gl = &self.gl;
        unsafe {
            gl.uniform_matrix_4_f32_slice(Some(&self.mesh_model), false, &model.to_cols_array());
            gl.uniform_3_f32_slice(Some(&self.mesh_color), &color);
            gl.uniform_3_f32_slice(Some(&self.mesh_emit), &emit);
            gl.bind_vertex_array(Some(mesh.vao));
            gl.draw_arrays(glow::TRIANGLES, 0, mesh.count);
        }
    }

    /// Controllers, lasers, the menu panel and cursors.
    /// Controllers, lasers, the launcher panel and cursors. Depth is cleared first so the
    /// UI layer is never hidden by the environment (e.g. the floor, when the panel sits low),
    /// while still sorting correctly against itself.
    fn draw_overlay(&self, vp: Mat4, frame: &StereoFrame) {
        let gl = &self.gl;
        let ui = &frame.ui;
        unsafe {
            gl.depth_mask(true);
            gl.clear(glow::DEPTH_BUFFER_BIT);
            gl.enable(glow::DEPTH_TEST);
            gl.disable(glow::CULL_FACE);
        }
        for w in &ui.windows {
            unsafe {
                gl.disable(glow::BLEND);
                gl.use_program(Some(self.app));
                gl.uniform_matrix_4_f32_slice(Some(&self.app_mvp), false, &(vp * w.model).to_cols_array());
                gl.uniform_2_f32_slice(Some(&self.app_texel), &w.texel);
                gl.uniform_1_f32(Some(&self.app_ready), if w.ready { 1.0 } else { 0.0 });
                gl.uniform_1_f32(Some(&self.app_curve[0]), w.arc);
                gl.uniform_1_f32(Some(&self.app_curve[1]), if w.size_m.0 > 0.0 { w.radius / w.size_m.0 } else { 0.0 });
                gl.uniform_1_f32(Some(&self.app_curve[2]), w.radius);
                gl.active_texture(glow::TEXTURE0);
                gl.bind_texture(0x8D65, Some(w.texture)); // TEXTURE_EXTERNAL_OES
                gl.bind_vertex_array(Some(self.blit_vao));
                gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 2 * (APP_COLUMNS + 1));
                gl.enable(glow::BLEND);
                gl.blend_func_separate(glow::ONE, glow::ONE_MINUS_SRC_ALPHA, glow::ONE, glow::ONE_MINUS_SRC_ALPHA);
                gl.use_program(Some(self.panel));
                gl.uniform_matrix_4_f32_slice(Some(&self.panel_mvp), false, &(vp * w.bar_model).to_cols_array());
                gl.bind_texture(glow::TEXTURE_2D, Some(w.bar_texture));
                gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
                gl.disable(glow::BLEND);
            }
            // Resize grip: three short diagonal strokes in the corner, brighter when held.
            if let Some((corner, right, up, hot)) = w.grip {
                let k = if hot { 1.0 } else { 0.45 };
                for i in 1..=3 {
                    let d = 0.012 * i as f32;
                    self.draw_segment(vp, corner - right * d + up * 0.002, corner - right * 0.002 + up * d, [0.7 * k, 0.8 * k, 1.0 * k, 1.0]);
                }
                if hot {
                    unsafe {
                        gl.use_program(Some(self.mesh));
                        gl.uniform_matrix_4_f32_slice(Some(&self.mesh_vp), false, &vp.to_cols_array());
                    }
                    self.draw_mesh(&self.sphere, Mat4::from_scale_rotation_translation(Vec3::splat(0.007), Quat::IDENTITY, corner), [0.0; 3], [0.7, 0.85, 1.0]);
                }
            }
        }
        if let Some((model, tex)) = ui.keyboard {
            unsafe {
                gl.enable(glow::BLEND);
                gl.blend_func_separate(glow::ONE, glow::ONE_MINUS_SRC_ALPHA, glow::ONE, glow::ONE_MINUS_SRC_ALPHA);
                gl.use_program(Some(self.panel));
                gl.uniform_matrix_4_f32_slice(Some(&self.panel_mvp), false, &(vp * model).to_cols_array());
                gl.active_texture(glow::TEXTURE0);
                gl.bind_texture(glow::TEXTURE_2D, Some(tex));
                gl.bind_vertex_array(Some(self.blit_vao));
                gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
                gl.disable(glow::BLEND);
            }
        }
        // The launcher is the system layer: always over app windows and the keyboard.
        if let Some(model) = ui.panel {
            unsafe {
                gl.disable(glow::DEPTH_TEST);
                gl.enable(glow::BLEND);
                gl.blend_func_separate(glow::ONE, glow::ONE_MINUS_SRC_ALPHA, glow::ONE, glow::ONE_MINUS_SRC_ALPHA);
                gl.use_program(Some(self.panel));
                gl.uniform_matrix_4_f32_slice(Some(&self.panel_mvp), false, &(vp * model).to_cols_array());
                gl.active_texture(glow::TEXTURE0);
                gl.bind_texture(glow::TEXTURE_2D, Some(self.panel_tex));
                gl.bind_vertex_array(Some(self.blit_vao));
                gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
                gl.disable(glow::BLEND);
                gl.enable(glow::DEPTH_TEST);
            }
        }
        unsafe {
            gl.use_program(Some(self.mesh));
            gl.uniform_matrix_4_f32_slice(Some(&self.mesh_vp), false, &vp.to_cols_array());
        }
        // No controller models (until a real scanned one exists): just a small glowing
        // point where each laser starts, brighter while the trigger is pulled.
        for (h, hand) in frame.hands.iter().enumerate() {
            let Some(pose) = hand else { continue };
            let tip = pose.position + pose.orientation * models::controller_layout(0.0).tip;
            let k = 0.45 + 0.55 * ui.controllers[h].trigger;
            self.draw_mesh(
                &self.sphere,
                Mat4::from_scale_rotation_translation(Vec3::splat(0.006), Quat::IDENTITY, tip),
                [0.0; 3],
                [0.55 * k, 0.75 * k, 1.0 * k],
            );
        }
        // Cursor dots sit on the panel, drawn over it.
        unsafe { gl.disable(glow::DEPTH_TEST) };
        for (h, hit) in ui.hits.iter().enumerate() {
            if let Some(p) = hit {
                let (r, e) = if h == ui.active_hand { (0.009, [0.9, 0.95, 1.0]) } else { (0.006, [0.3, 0.4, 0.7]) };
                self.draw_mesh(&self.sphere, Mat4::from_scale_rotation_translation(Vec3::splat(r), Quat::IDENTITY, *p), [0.0; 3], e);
            }
        }
        unsafe { gl.enable(glow::DEPTH_TEST) };
        // Lasers end at the panel when they hit it.
        for (h, hand) in frame.hands.iter().enumerate() {
            let Some(pose) = hand else { continue };
            let tip = pose.position + pose.orientation * models::controller_layout(0.0).tip;
            let end = ui.hits[h].unwrap_or(tip + pose.orientation * Vec3::new(0.0, 0.0, -3.0));
            let active = ui.hits[h].is_some() && h == ui.active_hand;
            let k = if active { 0.5 + 0.5 * ui.controllers[h].trigger } else { 0.35 };
            self.draw_segment(vp, tip, end, [0.55 * k, 0.75 * k, 1.0 * k, 1.0]);
        }
        unsafe { gl.bind_vertex_array(None) };
    }

    fn draw_segment(&self, vp: Mat4, a: Vec3, b: Vec3, color: [f32; 4]) {
        let gl = &self.gl;
        let verts = [a.x, a.y, a.z, b.x, b.y, b.z];
        unsafe {
            gl.use_program(Some(self.line));
            gl.uniform_matrix_4_f32_slice(Some(&self.line_mvp), false, &vp.to_cols_array());
            gl.uniform_4_f32_slice(Some(&self.line_color), &color);
            gl.bind_vertex_array(Some(self.line_vao));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.line_vbo));
            gl.buffer_sub_data_u8_slice(glow::ARRAY_BUFFER, 0, scene::as_bytes(&verts));
            gl.draw_arrays(glow::LINES, 0, 2);
            gl.bind_vertex_array(None);
        }
    }

    /// Draws `uv_rect` (x, y, w, h in 0..1) of a texture over the whole current viewport.
    pub fn blit(&self, texture: glow::Texture, uv_rect: [f32; 4]) {
        let gl = &self.gl;
        unsafe {
            gl.disable(glow::DEPTH_TEST);
            gl.disable(glow::BLEND);
            gl.use_program(Some(self.blit));
            gl.uniform_4_f32_slice(Some(&self.blit_src), &uv_rect);
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            gl.bind_vertex_array(Some(self.blit_vao));
            gl.draw_arrays(glow::TRIANGLES, 0, 3);
            gl.bind_vertex_array(None);
        }
    }

    /// Makes sure the tablet-sized render target matches the window; returns its size.
    fn screen_target(&mut self) -> Option<(i32, i32)> {
        let (w, h) = self.egl.make_current_window()?;
        self.screen = (w, h);
        if self.preview.as_ref().is_none_or(|p| p.width != w || p.height != h) {
            if let Some(old) = self.preview.take() {
                old.destroy(&self.gl);
            }
            match EyeTarget::new(&self.gl, w, h) {
                Ok(t) => self.preview = Some(t),
                Err(e) => {
                    log::error!("tablet target: {e:#}");
                    return None;
                }
            }
        }
        Some((w, h))
    }

    /// Tablet screen while streaming: a spectator camera that follows the head (smoothed,
    /// so recordings don't shake), rendered at the screen's own size and shape.
    /// `tablet_panel` is the launcher overlay rect in pixels (x, y, w, h from the top-left).
    pub fn present_spectator(&mut self, frame: &StereoFrame, time: f32, tablet_panel: Option<[f32; 4]>) {
        let Some((w, h)) = self.screen_target() else { return };
        let head = frame.head;
        let cam = match self.spectator {
            Some(p) => Pose {
                orientation: p.orientation.slerp(head.orientation, 0.2).normalize(),
                position: p.position.lerp(head.position, 0.35),
            },
            None => head,
        };
        self.spectator = Some(cam);
        let target = self.preview.as_ref().unwrap();
        let grid = frame.ui.scene == ui::Scene::Grid && frame.xr.is_empty();
        target.begin_with(&self.gl, if grid { [0.004, 0.005, 0.02] } else { [0.0; 3] });
        unsafe { self.gl.viewport(0, 0, w, h) };
        let aspect = w as f32 / h as f32;
        let vfov = if aspect > 1.0 { 62f32 } else { 90f32 };
        let proj = Mat4::perspective_rh_gl(vfov.to_radians(), aspect, 0.05, 2000.0);
        let vp = proj * math::pose_matrix(&cam).inverse();
        self.draw_world(vp, frame, 1, time);
        self.draw_overlay(vp, frame);
        if let Some(r) = tablet_panel {
            self.draw_tablet_panel(r, w, h);
        }
        let target = self.preview.as_ref().unwrap();
        target.resolve(&self.gl);
        unsafe {
            self.gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            self.gl.viewport(0, 0, w, h);
        }
        self.blit(target.texture, [0.0, 0.0, 1.0, 1.0]);
        self.egl.swap_window();
    }

    /// Tablet screen while idle: the environment from the spawn point, slowly turning.
    pub fn present_preview(&mut self, time: f32, yaw: f32, tablet_panel: Option<[f32; 4]>) {
        let Some((w, h)) = self.screen_target() else { return };
        self.spectator = None;
        let target = self.preview.as_ref().unwrap();
        target.begin(&self.gl);
        unsafe { self.gl.viewport(0, 0, w, h) };
        let aspect = w as f32 / h as f32;
        let proj = Mat4::perspective_rh_gl(70f32.to_radians() / aspect.max(1.0), aspect, 0.05, 2000.0);
        let eye = Pose {
            orientation: alvr_common::glam::Quat::from_rotation_y(-yaw)
                * alvr_common::glam::Quat::from_rotation_x(0.12),
            position: Vec3::new(0.0, 1.6, 0.0),
        };
        self.scene.draw(&self.gl, proj * math::pose_matrix(&eye).inverse(), time);
        if let Some(r) = tablet_panel {
            self.draw_tablet_panel(r, w, h);
        }
        let target = self.preview.as_ref().unwrap();
        target.resolve(&self.gl);
        unsafe {
            self.gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            self.gl.viewport(0, 0, w, h);
        }
        self.blit(target.texture, [0.0, 0.0, 1.0, 1.0]);
        self.egl.swap_window();
    }

    /// The launcher drawn flat on the tablet screen, for touch.
    fn draw_tablet_panel(&self, r: [f32; 4], w: i32, h: i32) {
        let (w, h) = (w as f32, h as f32);
        let cx = (r[0] + r[2] * 0.5) / w * 2.0 - 1.0;
        let cy = 1.0 - (r[1] + r[3] * 0.5) / h * 2.0;
        let mvp = Mat4::from_translation(Vec3::new(cx, cy, 0.0))
            * Mat4::from_scale(Vec3::new(r[2] / w * 2.0, r[3] / h * 2.0, 1.0));
        let gl = &self.gl;
        unsafe {
            gl.disable(glow::DEPTH_TEST);
            gl.disable(glow::CULL_FACE);
            gl.enable(glow::BLEND);
            gl.blend_func_separate(glow::ONE, glow::ONE_MINUS_SRC_ALPHA, glow::ONE, glow::ONE_MINUS_SRC_ALPHA);
            gl.use_program(Some(self.panel));
            gl.uniform_matrix_4_f32_slice(Some(&self.panel_mvp), false, &mvp.to_cols_array());
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(self.panel_tex));
            gl.bind_vertex_array(Some(self.blit_vao));
            gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
            gl.bind_vertex_array(None);
            gl.disable(glow::BLEND);
        }
    }
}

/// Where the launcher sits on the tablet screen (x, y, w, h in pixels from the top-left).
pub fn tablet_panel_rect(w: f32, h: f32) -> [f32; 4] {
    let aspect = launcher::SIZE.x / launcher::SIZE.y;
    let mut ph = h * 0.88;
    let mut pw = ph * aspect;
    if pw > w * 0.92 {
        pw = w * 0.92;
        ph = pw / aspect;
    }
    [(w - pw) * 0.5, (h - ph) * 0.5, pw, ph]
}

