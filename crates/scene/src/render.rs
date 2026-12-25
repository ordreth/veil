//! Draws a scene with OpenGL ES 3 into an offscreen buffer. A driver can crash
//! on a hostile texture, so this belongs in a process of its own.
#![allow(unsafe_code)] // EGL and OpenGL are C interfaces.

use std::collections::HashMap;

use glow::HasContext;
use khronos_egl as egl;

use crate::pkg::Package;
use crate::scene::{Blend, Scene};
use crate::tex::{self, Format, Texture};
use crate::Error;

const VERTEX: &str = "#version 300 es
uniform mat3 place;
uniform vec4 region;
in vec4 vertex;
out vec2 uv;
void main() {
    uv = region.xy + vertex.zw * region.zw;
    gl_Position = vec4((place * vec3(vertex.xy, 1.0)).xy, 0.0, 1.0);
}";

const FRAGMENT: &str = "#version 300 es
precision mediump float;
uniform sampler2D image;
uniform vec4 color;
in vec2 uv;
out vec4 pixel;
void main() { pixel = texture(image, uv) * color; }";

pub(crate) fn graphics(what: impl std::fmt::Display) -> Error {
    Error::Graphics(what.to_string())
}

struct Uploaded {
    texture: Texture,
    names: Vec<glow::Texture>,
}

pub struct Renderer {
    pub(crate) gl: glow::Context,
    // Only `link` reads these two.
    /// Loaded for as long as the process draws.
    #[cfg_attr(not(feature = "screen"), allow(dead_code))]
    pub(crate) lib: egl::DynamicInstance<egl::EGL1_5>,
    #[cfg_attr(not(feature = "screen"), allow(dead_code))]
    pub(crate) display: egl::Display,
}

/// A scene on the GPU, ready to be drawn at any time of it.
pub struct Stage<'a> {
    gl: &'a glow::Context,
    scene: &'a Scene,
    program: glow::Program,
    place: Option<glow::UniformLocation>,
    region: Option<glow::UniformLocation>,
    color: Option<glow::UniformLocation>,
    white: glow::Texture,
    textures: HashMap<&'a str, Uploaded>,
}

impl Renderer {
    /// A context with no window: Mesa's surfaceless platform.
    pub fn new() -> Result<Self, Error> {
        const PLATFORM_SURFACELESS: egl::Enum = 0x31DD;
        // SAFETY: the surfaceless platform takes the null native display.
        unsafe { Self::on_platform(PLATFORM_SURFACELESS, std::ptr::null_mut()) }
    }

    /// # Safety
    /// `native` is the native display `platform` takes, and outlives the renderer.
    pub(crate) unsafe fn on_platform(
        platform: egl::Enum,
        native: *mut std::ffi::c_void,
    ) -> Result<Self, Error> {
        // SAFETY: loads the system's libEGL, which has the standard ABI.
        let lib = unsafe { egl::DynamicInstance::<egl::EGL1_5>::load_required() }
            .map_err(|e| graphics(format!("no libEGL: {e}")))?;
        // SAFETY: the caller's promise.
        let display = unsafe { lib.get_platform_display(platform, native, &[egl::ATTRIB_NONE]) }
            .map_err(graphics)?;
        lib.initialize(display).map_err(graphics)?;
        lib.bind_api(egl::OPENGL_ES_API).map_err(graphics)?;
        let config = lib
            .choose_first_config(
                display,
                &[
                    egl::RENDERABLE_TYPE,
                    egl::OPENGL_ES3_BIT,
                    egl::SURFACE_TYPE,
                    0,
                    egl::NONE,
                ],
            )
            .map_err(graphics)?
            .ok_or_else(|| graphics("no OpenGL ES 3 configuration"))?;
        let context = lib
            .create_context(
                display,
                config,
                None,
                &[egl::CONTEXT_MAJOR_VERSION, 3, egl::NONE],
            )
            .map_err(graphics)?;
        lib.make_current(display, None, None, Some(context))
            .map_err(graphics)?;
        // SAFETY: the context is current on this thread, and `Renderer` is not
        // `Send`, so it stays the thread that makes the calls.
        let gl = unsafe {
            glow::Context::from_loader_function(|name| {
                lib.get_proc_address(name)
                    .map_or(std::ptr::null(), |f| f as *const _)
            })
        };
        Ok(Self { gl, lib, display })
    }

    /// The scene as it looks `seconds` after its start, as RGBA rows from the
    /// top. Layers whose texture cannot be read are added to `skipped`.
    pub fn draw(
        &self,
        package: &Package,
        scene: &Scene,
        seconds: f32,
        skipped: &mut Vec<String>,
    ) -> Result<Vec<u8>, Error> {
        let stage = self.prepare(package, scene, skipped)?;
        let gl = &self.gl;
        let (width, height) = (scene.width as i32, scene.height as i32);
        let row = scene.width as usize * 4;
        let mut pixels = vec![0; row * scene.height as usize];
        // SAFETY: the context is current (see `new`), and `pixels` has the
        // size the read writes.
        unsafe {
            let target = gl.create_texture().map_err(graphics)?;
            gl.bind_texture(glow::TEXTURE_2D, Some(target));
            gl.tex_storage_2d(glow::TEXTURE_2D, 1, glow::RGBA8, width, height);
            let framebuffer = gl.create_framebuffer().map_err(graphics)?;
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
            gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(target),
                0,
            );
            stage.paint(seconds, false)?;
            gl.read_pixels(
                0,
                0,
                width,
                height,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut pixels)),
            );
            gl.delete_texture(target);
            gl.delete_framebuffer(framebuffer);
        }
        // GL's first row is the bottom one, and the screen is opaque.
        let mut flipped: Vec<u8> = pixels.chunks_exact(row).rev().flatten().copied().collect();
        flipped.iter_mut().skip(3).step_by(4).for_each(|a| *a = 255);
        Ok(flipped)
    }

    /// Uploads what the scene draws. Layers whose texture cannot be read are
    /// added to `skipped`.
    pub fn prepare<'a>(
        &'a self,
        package: &Package,
        scene: &'a Scene,
        skipped: &mut Vec<String>,
    ) -> Result<Stage<'a>, Error> {
        // SAFETY: the context is current (see `new`); every buffer passed to
        // GL has the size the call reads, which `tex::parse` checks for
        // textures.
        unsafe { self.prepare_unsafe(package, scene, skipped) }
    }

    unsafe fn prepare_unsafe<'a>(
        &'a self,
        package: &Package,
        scene: &'a Scene,
        skipped: &mut Vec<String>,
    ) -> Result<Stage<'a>, Error> {
        let gl = &self.gl;
        let limit = gl.get_parameter_i32(glow::MAX_TEXTURE_SIZE);
        if scene.width as i32 > limit || scene.height as i32 > limit {
            return Err(Error::Unsupported("a canvas larger than the GPU's".into()));
        }

        let program = self.program()?;
        let array = gl.create_vertex_array().map_err(graphics)?;
        gl.bind_vertex_array(Some(array));
        let vertices = gl.create_buffer().map_err(graphics)?;
        let indices = gl.create_buffer().map_err(graphics)?;
        gl.bind_buffer(glow::ARRAY_BUFFER, Some(vertices));
        gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, Some(indices));
        let vertex = gl
            .get_attrib_location(program, "vertex")
            .ok_or_else(|| graphics("no vertex attribute"))?;
        gl.enable_vertex_attrib_array(vertex);
        gl.vertex_attrib_pointer_f32(vertex, 4, glow::FLOAT, false, 16, 0);

        let white = gl.create_texture().map_err(graphics)?;
        gl.bind_texture(glow::TEXTURE_2D, Some(white));
        gl.tex_storage_2d(glow::TEXTURE_2D, 1, glow::RGBA8, 1, 1);
        gl.tex_sub_image_2d(
            glow::TEXTURE_2D,
            0,
            0,
            0,
            1,
            1,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(Some(&[255; 4])),
        );

        // Scenes repeat their textures.
        let mut textures: HashMap<&str, Uploaded> = HashMap::new();
        for layer in &scene.layers {
            let Some(file) = &layer.texture else { continue };
            if !textures.contains_key(file.as_str()) {
                match self.upload(package, file, limit) {
                    Ok(uploaded) => {
                        textures.insert(file, uploaded);
                    }
                    Err(e) => skipped.push(format!("{}: {e}", layer.name)),
                }
            }
        }
        Ok(Stage {
            gl,
            scene,
            program,
            place: gl.get_uniform_location(program, "place"),
            region: gl.get_uniform_location(program, "region"),
            color: gl.get_uniform_location(program, "color"),
            white,
            textures,
        })
    }

    unsafe fn program(&self) -> Result<glow::Program, Error> {
        let gl = &self.gl;
        let program = gl.create_program().map_err(graphics)?;
        for (kind, source) in [
            (glow::VERTEX_SHADER, VERTEX),
            (glow::FRAGMENT_SHADER, FRAGMENT),
        ] {
            let shader = gl.create_shader(kind).map_err(graphics)?;
            gl.shader_source(shader, source);
            gl.compile_shader(shader);
            gl.attach_shader(program, shader);
            gl.delete_shader(shader);
        }
        gl.link_program(program);
        if !gl.get_program_link_status(program) {
            return Err(graphics(gl.get_program_info_log(program)));
        }
        Ok(program)
    }

    unsafe fn upload(&self, package: &Package, file: &str, limit: i32) -> Result<Uploaded, Error> {
        const DXT1: u32 = 0x83F1;
        const DXT3: u32 = 0x83F2;
        const DXT5: u32 = 0x83F3;
        let gl = &self.gl;
        let bytes = package
            .get(file)
            .ok_or_else(|| Error::Malformed(format!("{file} is not in the package")))?;
        let texture = tex::parse(bytes)?;
        let compressed = match texture.format {
            Format::Rgba8 => None,
            Format::Dxt1 => Some(DXT1),
            Format::Dxt3 => Some(DXT3),
            Format::Dxt5 => Some(DXT5),
            Format::Rg8 | Format::R8 => {
                return Err(Error::Unsupported("a one or two channel picture".into()))
            }
        };
        if compressed.is_some()
            && !gl
                .supported_extensions()
                .contains("GL_EXT_texture_compression_s3tc")
        {
            return Err(Error::Unsupported("no S3TC textures on this GPU".into()));
        }
        let filter = if texture.nearest {
            glow::NEAREST
        } else {
            glow::LINEAR
        };
        let mut names = Vec::new();
        for image in &texture.images {
            let (w, h) = (image.width as i32, image.height as i32);
            if w > limit || h > limit {
                return Err(Error::Unsupported("a texture larger than the GPU's".into()));
            }
            let name = gl.create_texture().map_err(graphics)?;
            gl.bind_texture(glow::TEXTURE_2D, Some(name));
            match compressed {
                Some(format) => gl.compressed_tex_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    format as i32,
                    w,
                    h,
                    0,
                    image.data.len() as i32,
                    &image.data,
                ),
                None => gl.tex_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    glow::RGBA8 as i32,
                    w,
                    h,
                    0,
                    glow::RGBA,
                    glow::UNSIGNED_BYTE,
                    glow::PixelUnpackData::Slice(Some(&image.data)),
                ),
            }
            for (key, value) in [
                (glow::TEXTURE_MIN_FILTER, filter),
                (glow::TEXTURE_MAG_FILTER, filter),
                (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
                (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
            ] {
                gl.tex_parameter_i32(glow::TEXTURE_2D, key, value as i32);
            }
            names.push(name);
        }
        Ok(Uploaded { texture, names })
    }
}

impl Stage<'_> {
    /// Whether the picture changes with time.
    pub fn animated(&self) -> bool {
        self.textures.values().any(|t| t.texture.frames.len() > 1)
    }

    /// Whether any layer of the scene can be drawn.
    pub fn draws_something(&self) -> bool {
        let mut layers = self.scene.layers.iter();
        layers.any(|l| {
            l.texture
                .as_ref()
                .is_none_or(|file| self.textures.contains_key(file.as_str()))
        })
    }

    /// Draws into the bound framebuffer, which has the canvas's size. With
    /// `flip` the top row of the picture is GL's first one, as in a dmabuf.
    pub fn paint(&self, seconds: f32, flip: bool) -> Result<(), Error> {
        // SAFETY: the context is current, and the buffers passed are slices
        // of the lengths given.
        unsafe { self.paint_unsafe(seconds, if flip { -1.0 } else { 1.0 }) }
    }

    unsafe fn paint_unsafe(&self, seconds: f32, up: f32) -> Result<(), Error> {
        let (gl, scene) = (self.gl, self.scene);
        gl.use_program(Some(self.program));
        gl.viewport(0, 0, scene.width as i32, scene.height as i32);
        let [r, g, b] = scene.clear;
        gl.clear_color(r, g, b, 1.0);
        gl.clear(glow::COLOR_BUFFER_BIT);

        for layer in &scene.layers {
            let mut uv = [0.0, 0.0, 1.0, 1.0];
            let name = match &layer.texture {
                None => self.white,
                Some(file) => {
                    let Some(Uploaded { texture, names }) = self.textures.get(file.as_str()) else {
                        continue;
                    };
                    let (image, rect) = region_of(texture, seconds);
                    if !layer.atlas {
                        uv = rect;
                    }
                    names[image]
                }
            };
            gl.bind_texture(glow::TEXTURE_2D, Some(name));

            match layer.blend {
                Blend::Normal => gl.disable(glow::BLEND),
                Blend::Translucent | Blend::Additive => {
                    gl.enable(glow::BLEND);
                    let under = if layer.blend == Blend::Additive {
                        glow::ONE
                    } else {
                        glow::ONE_MINUS_SRC_ALPHA
                    };
                    gl.blend_func_separate(glow::SRC_ALPHA, under, glow::ONE, under);
                }
            }
            // Canvas pixels to clip space.
            let [a, b, c, d, x, y] = layer.transform;
            let (sx, sy) = (2.0 / scene.width as f32, 2.0 / scene.height as f32);
            #[rustfmt::skip]
            let matrix = [
                a * sx, b * sy * up, 0.0,
                c * sx, d * sy * up, 0.0,
                x * sx - 1.0, (y * sy - 1.0) * up, 1.0,
            ];
            gl.uniform_matrix_3_f32_slice(self.place.as_ref(), false, &matrix);
            gl.uniform_4_f32_slice(self.region.as_ref(), &uv);
            gl.uniform_4_f32_slice(self.color.as_ref(), &layer.color);
            let points = layer.mesh.vertices.as_flattened();
            let points: Vec<u8> = points.iter().flat_map(|n| n.to_ne_bytes()).collect();
            gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, &points, glow::STREAM_DRAW);
            let indices = layer.mesh.indices.iter();
            let indices: Vec<u8> = indices.flat_map(|i| i.to_ne_bytes()).collect();
            gl.buffer_data_u8_slice(glow::ELEMENT_ARRAY_BUFFER, &indices, glow::STREAM_DRAW);
            gl.draw_elements(
                glow::TRIANGLES,
                layer.mesh.indices.len() as i32,
                glow::UNSIGNED_SHORT,
                0,
            );
        }
        match gl.get_error() {
            glow::NO_ERROR => Ok(()),
            error => Err(graphics(format!("OpenGL error {error:#x}"))),
        }
    }
}

/// The image and the part of it (x, y, width, height, from 0 to 1) that shows.
fn region_of(texture: &Texture, seconds: f32) -> (usize, [f32; 4]) {
    let total: f32 = texture.frames.iter().map(|f| f.seconds).sum();
    let mut left = if total > 0.0 { seconds % total } else { 0.0 };
    let frame = texture.frames.iter().find(|f| {
        left -= f.seconds;
        left < 0.0
    });
    let index = frame.map_or(0, |f| f.image);
    let image = &texture.images[index];
    let (x, y, w, h) = match frame {
        Some(f) => (f.x, f.y, f.width, f.height),
        None => (0.0, 0.0, texture.width as f32, texture.height as f32),
    };
    let (iw, ih) = (image.width as f32, image.height as f32);
    (index, [x / iw, y / ih, w / iw, h / ih])
}
