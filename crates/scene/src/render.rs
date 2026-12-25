//! Draws a scene with OpenGL ES 3 into an offscreen buffer. A driver can crash
//! on a hostile texture, so this belongs in a process of its own.
#![allow(unsafe_code)] // EGL and OpenGL are C interfaces.

use std::cell::RefCell;
use std::collections::HashMap;

use glow::HasContext;
use khronos_egl as egl;

use crate::effect::{Effect, Pass, Slot};
use crate::particle::{Cloud, Sprite, System};
use crate::pkg::Package;
use crate::scene::{compose, Affine, Blend, Layer, Mesh, Object, Scene, UNMOVED};
use crate::script::{Constant, Script};
use crate::tex::{self, Format, Texture};
use crate::text::Writer;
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
uniform bool atlas;
in vec2 uv;
out vec4 pixel;
void main() {
    // A puppet's mesh may reach past its picture, where there is nothing.
    if (atlas && uv != clamp(uv, 0.0, 1.0)) discard;
    pixel = texture(image, uv) * color;
}";

const PARTICLE_VERTEX: &str = "#version 300 es
uniform mat3 place;
in vec2 position;
in vec2 at;
in vec4 tint;
out vec2 uv;
out vec4 color;
void main() {
    uv = at;
    color = tint;
    gl_Position = vec4((place * vec3(position, 1.0)).xy, 0.0, 1.0);
}";

const PARTICLE_FRAGMENT: &str = "#version 300 es
precision mediump float;
uniform sampler2D image;
in vec2 uv;
in vec4 color;
out vec4 pixel;
void main() { pixel = texture(image, uv) * color; }";

/// The attributes of the effects' shaders, at these locations.
const EFFECT_ATTRIBUTES: [&str; 2] = ["a_Position", "a_TexCoord"];

/// Leaves a mesh's points where they are.
const UNPLACED: [f32; 9] = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];
const WHOLE: [f32; 4] = [0.0, 0.0, 1.0, 1.0];
const WHITE: [f32; 4] = [1.0; 4];

pub(crate) fn graphics(what: impl std::fmt::Display) -> Error {
    Error::Graphics(what.to_string())
}

struct Uploaded {
    texture: Texture,
    names: Vec<glow::Texture>,
}

/// A picture that can be drawn into.
#[derive(Clone, Copy)]
struct Target {
    texture: glow::Texture,
    framebuffer: glow::Framebuffer,
}

type Size = (i32, i32);

/// The buffers effects draw into, shared by all layers: of each size, the two
/// a layer goes back and forth between, then the effects' own.
type Buffers = HashMap<Size, Vec<Target>>;

enum Input {
    Previous,
    Buffer(Size, usize),
    Texture(glow::Texture),
}

/// A uniform of a pass, ready to set.
struct Setting {
    location: glow::UniformLocation,
    kind: u32,
    data: [f32; 16],
    /// The constant a script sets it through.
    scripted: Option<Constant>,
}

struct ReadyPass {
    program: glow::Program,
    settings: Vec<Setting>,
    time: Option<glow::UniformLocation>,
    textures: Vec<(u32, Input)>,
    target: Option<(Size, usize)>,
}

/// A layer's effects, and the size of the buffers it goes through.
struct Chain {
    size: Size,
    effects: Vec<Vec<ReadyPass>>,
}

struct Ready {
    layer: usize,
    chain: Option<Chain>,
    text: Option<RefCell<Writing>>,
}

/// A text layer's picture.
struct Writing {
    writer: Writer,
    texture: glow::Texture,
    /// The text and alignment the picture was drawn with.
    drawn: Option<[String; 3]>,
    max_width: f32,
}

/// The particle systems' program, buffer and textures.
struct Particles {
    program: glow::Program,
    place: Option<glow::UniformLocation>,
    array: glow::VertexArray,
    points: glow::Buffer,
    textures: HashMap<String, Uploaded>,
    /// Those of the scene that are drawn, by their index, in motion.
    clouds: Vec<(usize, RefCell<Cloud>)>,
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
    atlas: Option<glow::UniformLocation>,
    /// A mesh of the layers', and the square the effects draw.
    mesh: glow::VertexArray,
    points: glow::Buffer,
    square: glow::VertexArray,
    white: glow::Texture,
    textures: HashMap<&'a str, Uploaded>,
    layers: Vec<Ready>,
    particles: Particles,
    buffers: Buffers,
    /// The scene's scripts, if it has any.
    script: Option<RefCell<Script>>,
    /// The picture, which is copied to where it is wanted.
    canvas: Target,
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
    /// top. What cannot be drawn is added to `skipped`.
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
        stage.compose(seconds)?;
        // SAFETY: the context is current (see `new`), and `pixels` has the
        // size the read writes.
        unsafe {
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(stage.canvas.framebuffer));
            gl.read_pixels(
                0,
                0,
                width,
                height,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut pixels)),
            );
        }
        // GL's first row is the bottom one, and the screen is opaque.
        let mut flipped: Vec<u8> = pixels.chunks_exact(row).rev().flatten().copied().collect();
        flipped.iter_mut().skip(3).step_by(4).for_each(|a| *a = 255);
        Ok(flipped)
    }

    /// Uploads what the scene draws and compiles its effects. What cannot be
    /// drawn is added to `skipped`.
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
        // Rows of one and two channel textures are not padded.
        gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);

        let program = self.program(VERTEX, FRAGMENT, &["vertex"])?;
        let mesh = gl.create_vertex_array().map_err(graphics)?;
        gl.bind_vertex_array(Some(mesh));
        let vertices = gl.create_buffer().map_err(graphics)?;
        let indices = gl.create_buffer().map_err(graphics)?;
        gl.bind_buffer(glow::ARRAY_BUFFER, Some(vertices));
        gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, Some(indices));
        gl.enable_vertex_attrib_array(0);
        gl.vertex_attrib_pointer_f32(0, 4, glow::FLOAT, false, 16, 0);

        // The effects' square: the corners of a buffer and of its texture.
        let square = gl.create_vertex_array().map_err(graphics)?;
        gl.bind_vertex_array(Some(square));
        let corners = gl.create_buffer().map_err(graphics)?;
        gl.bind_buffer(glow::ARRAY_BUFFER, Some(corners));
        #[rustfmt::skip]
        let points: [f32; 16] = [
            -1.0, -1.0, 0.0, 0.0,
            1.0, -1.0, 1.0, 0.0,
            -1.0, 1.0, 0.0, 1.0,
            1.0, 1.0, 1.0, 1.0,
        ];
        let points: Vec<u8> = points.iter().flat_map(|n| n.to_ne_bytes()).collect();
        gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, &points, glow::STATIC_DRAW);
        for (location, offset) in [(0, 0), (1, 8)] {
            gl.enable_vertex_attrib_array(location);
            gl.vertex_attrib_pointer_f32(location, 2, glow::FLOAT, false, 16, offset);
        }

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

        let canvas = self.target((scene.width as i32, scene.height as i32))?;
        let mut particles = self.particles()?;
        for (index, (_, system, _)) in scene.particles.iter().enumerate() {
            match self.particle_textures(package, system, limit, &mut particles.textures) {
                Ok(()) => {
                    let cloud = RefCell::new(Cloud::new(system));
                    particles.clouds.push((index, cloud));
                }
                Err(why) => skipped.push(format!("{}: {why}", system.texture)),
            }
        }
        let mut stage = Stage {
            gl,
            scene,
            program,
            place: gl.get_uniform_location(program, "place"),
            region: gl.get_uniform_location(program, "region"),
            color: gl.get_uniform_location(program, "color"),
            atlas: gl.get_uniform_location(program, "atlas"),
            mesh,
            points: vertices,
            square,
            white,
            textures: HashMap::new(),
            layers: Vec::new(),
            particles,
            buffers: HashMap::new(),
            script: None,
            canvas,
        };
        if !scene.scripts.is_empty() {
            match Script::start(scene, skipped) {
                Ok(script) => stage.script = Some(RefCell::new(script)),
                Err(why) => skipped.push(why.to_string()),
            }
        }
        let mut effects = Effects {
            renderer: self,
            package,
            scene,
            limit,
            white,
            textures: HashMap::new(),
            programs: HashMap::new(),
        };

        for (index, layer) in scene.layers.iter().enumerate() {
            // Scenes use a texture more than once.
            if let Some(file) = &layer.texture {
                if !stage.textures.contains_key(file.as_str()) {
                    match self.upload(package, file, limit, false) {
                        Ok(uploaded) => {
                            stage.textures.insert(file, uploaded);
                        }
                        Err(e) => {
                            skipped.push(format!("{}: {e}", layer.name));
                            continue;
                        }
                    }
                }
            }
            let texture = layer.texture.as_deref();
            let uploaded = texture.and_then(|file| stage.textures.get(file));
            let text = match self.writing(package, &stage, layer, limit) {
                Ok(text) => text,
                Err(why) => {
                    skipped.push(format!("{}: {why}", layer.name));
                    continue;
                }
            };
            let size = match (&text, uploaded) {
                (Some(text), _) => Some((text.writer.width, text.writer.height)),
                // A puppet's mesh reads the whole texture, padding included.
                (None, Some(Uploaded { texture, .. })) if layer.atlas => {
                    texture.images.first().map(|i| (i.width, i.height))
                }
                _ => None,
            };
            let size = size.map_or(layer.size, |(w, h)| [w as f32, h as f32]);
            let picture = uploaded.is_some() || text.is_some();
            match effects.chain(layer, size, picture, &mut stage.buffers, skipped) {
                Ok(chain) => stage.layers.push(Ready {
                    layer: index,
                    chain,
                    text: text.map(RefCell::new),
                }),
                Err(why) => skipped.push(format!("{}: {why}", layer.name)),
            }
        }
        Ok(stage)
    }

    /// The picture that a text layer's words are drawn into.
    unsafe fn writing(
        &self,
        package: &Package,
        stage: &Stage<'_>,
        layer: &Layer,
        limit: i32,
    ) -> Result<Option<Writing>, Error> {
        let Some(style) = &layer.text else {
            return Ok(None);
        };
        // What the scripts have it say now, which the picture has to fit.
        let script = stage.script.as_ref().map(RefCell::borrow);
        let objects = script.as_ref().map_or(&stage.scene.objects, |s| &s.objects);
        let object = layer
            .chain
            .first()
            .and_then(|&i| objects.get(i))
            .ok_or_else(|| Error::Malformed("a text of no object".into()))?;
        let writer = Writer::new(package, style, object)?;
        let (width, height) = (writer.width as i32, writer.height as i32);
        if width > limit || height > limit {
            return Err(Error::Unsupported("a text larger than the GPU's".into()));
        }
        let gl = &self.gl;
        let texture = gl.create_texture().map_err(graphics)?;
        gl.bind_texture(glow::TEXTURE_2D, Some(texture));
        // Text is often shown much smaller than it is drawn.
        let levels = width.max(height).ilog2() as i32 + 1;
        gl.tex_storage_2d(glow::TEXTURE_2D, levels, glow::RGBA8, width, height);
        sampling(gl, glow::LINEAR, glow::CLAMP_TO_EDGE);
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_MIN_FILTER,
            glow::LINEAR_MIPMAP_LINEAR as i32,
        );
        Ok(Some(Writing {
            writer,
            texture,
            drawn: None,
            max_width: 0.0,
        }))
    }

    unsafe fn particles(&self) -> Result<Particles, Error> {
        let gl = &self.gl;
        let attributes = ["position", "at", "tint"];
        let program = self.program(PARTICLE_VERTEX, PARTICLE_FRAGMENT, &attributes)?;
        let array = gl.create_vertex_array().map_err(graphics)?;
        gl.bind_vertex_array(Some(array));
        let points = gl.create_buffer().map_err(graphics)?;
        gl.bind_buffer(glow::ARRAY_BUFFER, Some(points));
        for (location, size, offset) in [(0, 2, 0), (1, 2, 8), (2, 4, 16)] {
            gl.enable_vertex_attrib_array(location);
            gl.vertex_attrib_pointer_f32(location, size, glow::FLOAT, false, 32, offset);
        }
        Ok(Particles {
            program,
            place: gl.get_uniform_location(program, "place"),
            array,
            points,
            textures: HashMap::new(),
            clouds: Vec::new(),
        })
    }

    /// Uploads the textures of `system` and of those under it.
    unsafe fn particle_textures(
        &self,
        package: &Package,
        system: &System,
        limit: i32,
        textures: &mut HashMap<String, Uploaded>,
    ) -> Result<(), Error> {
        if !textures.contains_key(&system.texture) {
            let uploaded = self.upload(package, &system.texture, limit, true)?;
            let gl = &self.gl;
            // One and two channels are white with that opacity, and gray with
            // its own.
            let channels = match uploaded.texture.format {
                Format::R8 => Some([glow::ONE, glow::ONE, glow::ONE, glow::RED]),
                Format::Rg8 => Some([glow::RED, glow::RED, glow::RED, glow::GREEN]),
                _ => None,
            };
            for &name in &uploaded.names {
                gl.bind_texture(glow::TEXTURE_2D, Some(name));
                sampling(gl, glow::LINEAR, glow::CLAMP_TO_EDGE);
                let keys = [
                    glow::TEXTURE_SWIZZLE_R,
                    glow::TEXTURE_SWIZZLE_G,
                    glow::TEXTURE_SWIZZLE_B,
                    glow::TEXTURE_SWIZZLE_A,
                ];
                for (key, channel) in keys.into_iter().zip(channels.into_iter().flatten()) {
                    gl.tex_parameter_i32(glow::TEXTURE_2D, key, channel as i32);
                }
            }
            textures.insert(system.texture.clone(), uploaded);
        }
        for child in &system.children {
            self.particle_textures(package, child, limit, textures)?;
        }
        Ok(())
    }

    unsafe fn target(&self, (width, height): Size) -> Result<Target, Error> {
        let gl = &self.gl;
        let texture = gl.create_texture().map_err(graphics)?;
        gl.bind_texture(glow::TEXTURE_2D, Some(texture));
        gl.tex_storage_2d(glow::TEXTURE_2D, 1, glow::RGBA8, width, height);
        sampling(gl, glow::LINEAR, glow::CLAMP_TO_EDGE);
        let framebuffer = gl.create_framebuffer().map_err(graphics)?;
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
        gl.framebuffer_texture_2d(
            glow::FRAMEBUFFER,
            glow::COLOR_ATTACHMENT0,
            glow::TEXTURE_2D,
            Some(texture),
            0,
        );
        if gl.check_framebuffer_status(glow::FRAMEBUFFER) != glow::FRAMEBUFFER_COMPLETE {
            return Err(graphics("the GPU cannot make a buffer of this size"));
        }
        Ok(Target {
            texture,
            framebuffer,
        })
    }

    unsafe fn program(
        &self,
        vertex: &str,
        fragment: &str,
        attributes: &[&str],
    ) -> Result<glow::Program, Error> {
        let gl = &self.gl;
        let program = gl.create_program().map_err(graphics)?;
        for (kind, source) in [
            (glow::VERTEX_SHADER, vertex),
            (glow::FRAGMENT_SHADER, fragment),
        ] {
            let shader = gl.create_shader(kind).map_err(graphics)?;
            gl.shader_source(shader, source);
            gl.compile_shader(shader);
            if !gl.get_shader_compile_status(shader) {
                return Err(graphics(first_error(&gl.get_shader_info_log(shader))));
            }
            gl.attach_shader(program, shader);
            gl.delete_shader(shader);
        }
        for (location, name) in (0..).zip(attributes) {
            gl.bind_attrib_location(program, location, name);
        }
        gl.link_program(program);
        if !gl.get_program_link_status(program) {
            return Err(graphics(first_error(&gl.get_program_info_log(program))));
        }
        Ok(program)
    }

    unsafe fn upload(
        &self,
        package: &Package,
        file: &str,
        limit: i32,
        for_effect: bool,
    ) -> Result<Uploaded, Error> {
        const DXT1: u32 = 0x83F1;
        const DXT3: u32 = 0x83F2;
        const DXT5: u32 = 0x83F3;
        let gl = &self.gl;
        let bytes = package
            .read(file)
            .ok_or_else(|| Error::Malformed(format!("{file} is not in the package")))?;
        let mut texture = tex::parse(&bytes)?;
        let compressed = match texture.format {
            Format::Rgba8 => None,
            Format::Dxt1 => Some(DXT1),
            Format::Dxt3 => Some(DXT3),
            Format::Dxt5 => Some(DXT5),
            // Masks; as a picture they would need their channels spread.
            Format::Rg8 | Format::R8 if for_effect => None,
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
        let wrap = if for_effect && !texture.clamp {
            glow::REPEAT
        } else {
            glow::CLAMP_TO_EDGE
        };
        let (internal, channels) = match texture.format {
            Format::Rg8 => (glow::RG8, glow::RG),
            Format::R8 => (glow::R8, glow::RED),
            _ => (glow::RGBA8, glow::RGBA),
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
                    internal as i32,
                    w,
                    h,
                    0,
                    channels,
                    glow::UNSIGNED_BYTE,
                    glow::PixelUnpackData::Slice(Some(&image.data)),
                ),
            }
            sampling(gl, filter, wrap);
            names.push(name);
        }
        // The GPU has them now; only their sizes are still wanted.
        texture.images.iter_mut().for_each(|i| i.data = Vec::new());
        Ok(Uploaded { texture, names })
    }
}

/// Sets how the bound texture is read.
unsafe fn sampling(gl: &glow::Context, filter: u32, wrap: u32) {
    for (key, value) in [
        (glow::TEXTURE_MIN_FILTER, filter),
        (glow::TEXTURE_MAG_FILTER, filter),
        (glow::TEXTURE_WRAP_S, wrap),
        (glow::TEXTURE_WRAP_T, wrap),
    ] {
        gl.tex_parameter_i32(glow::TEXTURE_2D, key, value as i32);
    }
}

/// A compiler's log in one line: its first complaint.
fn first_error(log: &str) -> String {
    let mut lines = log.lines().filter(|l| !l.trim().is_empty());
    let line = lines.find(|l| l.contains("error")).unwrap_or(log);
    line.chars().take(200).collect()
}

/// What preparing the layers' effects needs, and shares between them.
struct Effects<'a, 's> {
    renderer: &'s Renderer,
    package: &'a Package,
    scene: &'s Scene,
    limit: i32,
    white: glow::Texture,
    textures: HashMap<String, Uploaded>,
    programs: HashMap<(&'s str, &'s str), glow::Program>,
}

impl<'s> Effects<'_, 's> {
    /// The effects of `layer` that can be drawn, in buffers of `size`. A
    /// picture is drawn without the others; a layer of a plain color, or of what is under it, is not
    /// drawn at all then, and is an error.
    unsafe fn chain(
        &mut self,
        layer: &'s Layer,
        size: [f32; 2],
        picture: bool,
        buffers: &mut Buffers,
        skipped: &mut Vec<String>,
    ) -> Result<Option<Chain>, Error> {
        if layer.effects.is_empty() {
            return Ok(None);
        }
        let side = |n: f32| (n.round() as i32).clamp(1, self.limit);
        let size = (side(size[0]), side(size[1]));
        let mut effects = Vec::new();
        for effect in &layer.effects {
            let object = layer.chain.first().copied().unwrap_or_default();
            match self.effect(object, effect, size, buffers) {
                Ok(passes) => effects.push(passes),
                Err(why) if !picture => return Err(why),
                Err(why) => {
                    skipped.push(format!("{}: {}: {why}", layer.name, effect.name));
                }
            }
        }
        if effects.is_empty() {
            return Ok(None);
        }
        self.reserve(buffers, size, 1)?;
        Ok(Some(Chain { size, effects }))
    }

    /// Makes sure there are buffers of `size` up to `index`.
    unsafe fn reserve(
        &mut self,
        buffers: &mut Buffers,
        size: Size,
        index: usize,
    ) -> Result<(), Error> {
        let of_size = buffers.entry(size).or_default();
        while of_size.len() <= index {
            of_size.push(self.renderer.target(size)?);
        }
        Ok(())
    }

    unsafe fn effect(
        &mut self,
        object: usize,
        effect: &'s Effect,
        size: Size,
        buffers: &mut Buffers,
    ) -> Result<Vec<ReadyPass>, Error> {
        let sizes: Vec<Size> = effect
            .scales
            .iter()
            .map(|&s| ((size.0 / s as i32).max(1), (size.1 / s as i32).max(1)))
            .collect();
        // An effect's own buffers come after the layer's two.
        for (number, &of) in sizes.iter().enumerate() {
            self.reserve(buffers, of, 2 + number)?;
        }
        let passes = effect.passes.iter().enumerate();
        passes
            .map(|(number, pass)| {
                let at = (object, effect.index, number);
                self.pass(at, pass, size, &sizes)
            })
            .collect()
    }

    unsafe fn pass(
        &mut self,
        (object, effect, number): (usize, usize, usize),
        pass: &'s Pass,
        size: Size,
        sizes: &[Size],
    ) -> Result<ReadyPass, Error> {
        let gl = &self.renderer.gl;
        let source = (pass.vertex.as_str(), pass.fragment.as_str());
        let program = match self.programs.get(&source) {
            Some(&program) => program,
            None => {
                let program = self
                    .renderer
                    .program(source.0, source.1, &EFFECT_ATTRIBUTES)?;
                self.programs.insert(source, program);
                program
            }
        };

        let buffer = |number: usize| {
            let of = sizes.get(number).copied();
            of.map(|of| (of, 2 + number))
                .ok_or_else(|| Error::Malformed("no such buffer".into()))
        };
        // The size a unit's texture takes, and that of the picture in it.
        let mut resolutions = HashMap::new();
        let whole = |(w, h): Size| [w as f32, h as f32, w as f32, h as f32];
        let mut textures = Vec::new();
        let mut absent = Vec::new();
        for (&unit, slot) in &pass.textures {
            let input = match slot {
                Slot::Engine => {
                    absent.push(unit);
                    continue;
                }
                Slot::Previous => {
                    resolutions.insert(unit, whole(size));
                    Input::Previous
                }
                Slot::Buffer(number) => {
                    let (of, index) = buffer(*number)?;
                    resolutions.insert(unit, whole(of));
                    Input::Buffer(of, index)
                }
                Slot::File(file) => {
                    if !self.textures.contains_key(file) {
                        let uploaded =
                            self.renderer.upload(self.package, file, self.limit, true)?;
                        self.textures.insert(file.clone(), uploaded);
                    }
                    let Some(Uploaded { texture, names }) = self.textures.get(file) else {
                        return Err(graphics("a texture that is gone"));
                    };
                    let (Some(image), Some(&name)) = (texture.images.first(), names.first()) else {
                        return Err(graphics("a texture without images"));
                    };
                    let resolution = [image.width, image.height, texture.width, texture.height];
                    resolutions.insert(unit, resolution.map(|n| n as f32));
                    Input::Texture(name)
                }
            };
            textures.push((unit, input));
        }

        let mut settings = Vec::new();
        let mut time = None;
        for index in 0..gl.get_active_uniforms(program) {
            let Some(uniform) = gl.get_active_uniform(program, index) else {
                continue;
            };
            let Some(location) = gl.get_uniform_location(program, &uniform.name) else {
                continue;
            };
            // Arrays are the sound spectrum, which is silent.
            if uniform.size != 1 {
                continue;
            }
            let name = uniform.name.as_str();
            if name == "g_Time" {
                time = Some(location);
                continue;
            }
            let mut data = [0.0; 16];
            let unit = name.strip_prefix("g_Texture").and_then(|n| n.parse().ok());
            if let (glow::SAMPLER_2D, Some(unit)) = (uniform.utype, unit) {
                data[0] = unit as f32;
                if absent.contains(&unit) {
                    return Err(Error::Unsupported("a picture of the engine's".into()));
                }
                // A unit must not keep what the pass before left in it.
                if !pass.textures.contains_key(&unit) {
                    textures.push((unit, Input::Texture(self.white)));
                }
            } else if let Some(value) = pass
                .values
                .get(name)
                .cloned()
                .or_else(|| self.builtin(name, size, &resolutions))
            {
                data = uniform_data(&value);
            } else {
                // The matrices the engine would set; the square needs none.
                let side = match uniform.utype {
                    glow::FLOAT_MAT2 => 2,
                    glow::FLOAT_MAT3 => 3,
                    glow::FLOAT_MAT4 => 4,
                    _ => 0,
                };
                (0..side).for_each(|i| data[i * side + i] = 1.0);
            }
            let scripted = pass.scripted.get(name);
            settings.push(Setting {
                location,
                kind: uniform.utype,
                data,
                scripted: scripted.map(|key| (object, effect, number, key.clone())),
            });
        }

        Ok(ReadyPass {
            program,
            settings,
            time,
            textures,
            target: pass.target.map(buffer).transpose()?,
        })
    }

    /// The values of the uniforms that the engine sets itself.
    fn builtin(
        &self,
        name: &str,
        (w, h): Size,
        resolutions: &HashMap<u32, [f32; 4]>,
    ) -> Option<Vec<f32>> {
        let (w, h) = (w as f32, h as f32);
        let (width, height) = (self.scene.width as f32, self.scene.height as f32);
        if let Some(texture) = name.strip_prefix("g_Texture") {
            if let Some(unit) = texture.strip_suffix("Resolution") {
                return Some(resolutions.get(&unit.parse().ok()?)?.to_vec());
            }
            // An animation's frame, turned and placed: the picture is whole.
            return texture
                .ends_with("Rotation")
                .then(|| vec![1.0, 0.0, 0.0, 1.0]);
        }
        Some(match name {
            "g_TexelSize" => vec![1.0 / w, 1.0 / h],
            "g_TexelSizeHalf" => vec![0.5 / w, 0.5 / h],
            "g_Screen" => vec![width, height, width / height],
            // Nothing points at a wallpaper.
            "g_PointerPosition" | "g_ParallaxPosition" => vec![0.5, 0.5],
            "g_Color4" | "g_Color" | "g_Alpha" | "g_UserAlpha" | "g_Brightness" => vec![1.0],
            _ => return None,
        })
    }
}

/// A value as GL takes it; one number for a vector is that number in all of it.
fn uniform_data(value: &[f32]) -> [f32; 16] {
    if let [only] = value[..] {
        return [only; 16];
    }
    let mut data = [0.0; 16];
    let count = value.len().min(16);
    data[..count].copy_from_slice(&value[..count]);
    data
}

unsafe fn set(gl: &glow::Context, setting: &Setting, scripted: Option<&Script>) {
    let value = setting
        .scripted
        .as_ref()
        .and_then(|name| scripted?.constants.get(name));
    let data = value.map_or(setting.data, |v| uniform_data(v));
    let (at, d) = (Some(&setting.location), &data);
    match setting.kind {
        glow::FLOAT => gl.uniform_1_f32(at, d[0]),
        glow::FLOAT_VEC2 => gl.uniform_2_f32(at, d[0], d[1]),
        glow::FLOAT_VEC3 => gl.uniform_3_f32(at, d[0], d[1], d[2]),
        glow::FLOAT_VEC4 => gl.uniform_4_f32(at, d[0], d[1], d[2], d[3]),
        glow::INT | glow::BOOL | glow::SAMPLER_2D => gl.uniform_1_i32(at, d[0] as i32),
        glow::FLOAT_MAT2 => gl.uniform_matrix_2_f32_slice(at, false, &d[..4]),
        glow::FLOAT_MAT3 => gl.uniform_matrix_3_f32_slice(at, false, &d[..9]),
        glow::FLOAT_MAT4 => gl.uniform_matrix_4_f32_slice(at, false, d),
        _ => {}
    }
}

impl Stage<'_> {
    /// Whether the picture changes with time.
    pub fn animated(&self) -> bool {
        let mut chains = self.layers.iter().filter_map(|l| l.chain.as_ref());
        !self.particles.clouds.is_empty()
            || !self.scene.rigs.is_empty()
            || self.script.is_some()
            || self.textures.values().any(|t| t.texture.frames.len() > 1)
            || chains.any(|c| c.effects.iter().flatten().any(|p| p.time.is_some()))
    }

    /// Whether any layer of the scene can be drawn.
    pub fn draws_something(&self) -> bool {
        !self.layers.is_empty() || !self.particles.clouds.is_empty()
    }

    /// Draws into `target`, which has the canvas's size. With `flip` the top
    /// row of the picture is GL's first one, as in a dmabuf.
    pub fn paint(&self, target: glow::Framebuffer, seconds: f32, flip: bool) -> Result<(), Error> {
        self.compose(seconds)?;
        let (gl, width, height) = (self.gl, self.scene.width as i32, self.scene.height as i32);
        let (first, last) = if flip { (height, 0) } else { (0, height) };
        // SAFETY: the context is current, and both framebuffers are live.
        unsafe {
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(self.canvas.framebuffer));
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(target));
            gl.blit_framebuffer(
                0,
                0,
                width,
                height,
                0,
                first,
                width,
                last,
                glow::COLOR_BUFFER_BIT,
                glow::NEAREST,
            );
        }
        self.check()
    }

    fn check(&self) -> Result<(), Error> {
        // SAFETY: the context is current.
        match unsafe { self.gl.get_error() } {
            glow::NO_ERROR => Ok(()),
            error => Err(graphics(format!("OpenGL error {error:#x}"))),
        }
    }

    /// Draws the canvas, bottom row first.
    fn compose(&self, seconds: f32) -> Result<(), Error> {
        // SAFETY: the context is current, and the buffers passed are slices
        // of the lengths given.
        unsafe { self.compose_unsafe(seconds) }
        self.check()
    }

    unsafe fn compose_unsafe(&self, seconds: f32) {
        let (gl, scene) = (self.gl, self.scene);
        if let Some(script) = &self.script {
            let mut failed = Vec::new();
            script.borrow_mut().advance(seconds, &mut failed);
            for why in failed {
                eprintln!("scene renderer: {why}");
            }
        }
        let script = self.script.as_ref().map(RefCell::borrow);
        let script = script.as_deref();
        let objects = script.map_or(&scene.objects, |s| &s.objects);
        let canvas_size = (scene.width as i32, scene.height as i32);
        self.into(self.canvas, canvas_size);
        let [r, g, b] = scene.clear;
        gl.clear_color(r, g, b, 1.0);
        gl.clear(glow::COLOR_BUFFER_BIT);

        let rigs = scene.rigs.iter();
        let poses: Vec<Vec<Affine>> = rigs.map(|rig| rig.pose(seconds)).collect();
        let mut clouds = self.particles.clouds.iter().peekable();
        for ready in &self.layers {
            let under = |(index, _): &&(usize, _)| scene.particles[*index].0 <= ready.layer;
            while let Some((index, cloud)) = clouds.next_if(under) {
                self.cloud(*index, cloud, seconds, &poses);
            }
            let Some(layer) = scene.layers.get(ready.layer) else {
                continue;
            };
            let chain = layer.chain.iter().filter_map(|&i| objects.get(i));
            let Some(object) = layer.chain.first().and_then(|&i| objects.get(i)) else {
                continue;
            };
            if chain.clone().any(|o| !o.visible) {
                continue;
            }
            let (mut name, mut region) = (self.white, WHOLE);
            let file = layer.texture.as_deref();
            if let Some(Uploaded { texture, names }) = file.and_then(|f| self.textures.get(f)) {
                let (image, rect) = region_of(texture, seconds);
                if !layer.atlas {
                    region = rect;
                }
                name = names[image];
            }

            let mut written = None;
            if let Some(text) = &ready.text {
                let mut text = text.borrow_mut();
                name = self.write(&mut text, object);
                written = Some(text_mesh(&text.writer, object));
            }

            // Canvas pixels to clip space.
            let moved = layer.follow.map_or(UNMOVED, |f| f.moved(&poses));
            let placed = if script.is_some() && !layer.fixed {
                chain.fold(UNMOVED, |inner, o| compose(o.placement(), inner))
            } else {
                layer.transform
            };
            let transform = compose(moved, placed);
            let [a, b, c, d, x, y] = transform;
            let (sx, sy) = (2.0 / scene.width as f32, 2.0 / scene.height as f32);
            #[rustfmt::skip]
            let place = [
                a * sx, b * sy, 0.0,
                c * sx, d * sy, 0.0,
                x * sx - 1.0, y * sy - 1.0, 1.0,
            ];
            let mut color = layer.color;
            if script.is_some() {
                let [r, g, b] = object.color.map(|c| c * layer.brightness);
                color = [r, g, b, object.alpha];
            }
            let mesh = written.as_ref().unwrap_or(&layer.mesh);
            if let Some(chain) = &ready.chain {
                let inputs = (mesh, transform, name, region, color);
                (name, color) = self.run(layer, chain, inputs, script, seconds);
                region = WHOLE;
                self.into(self.canvas, canvas_size);
            }

            blend(gl, layer.blend);
            let posed = layer.rig.and_then(|index| {
                let rig = scene.rigs.get(index)?;
                Some(Mesh {
                    vertices: rig.skin(poses.get(index)?),
                    indices: layer.mesh.indices.clone(),
                })
            });
            let mesh = posed.as_ref().unwrap_or(mesh);
            self.draw_mesh(mesh, name, &place, region, color, layer.atlas);
        }
        for (index, cloud) in clouds {
            self.cloud(*index, cloud, seconds, &poses);
        }
    }

    /// Moves the scene's particle system `index` to `seconds` and draws it on
    /// the canvas, which is bound.
    unsafe fn cloud(
        &self,
        index: usize,
        cloud: &RefCell<Cloud>,
        seconds: f32,
        poses: &[Vec<Affine>],
    ) {
        let (gl, scene, particles) = (self.gl, self.scene, &self.particles);
        let Some((_, system, follow)) = scene.particles.get(index) else {
            return;
        };
        let mut cloud = cloud.borrow_mut();
        cloud.advance(system, seconds);

        let (sx, sy) = (2.0 / scene.width as f32, 2.0 / scene.height as f32);
        gl.use_program(Some(particles.program));
        #[rustfmt::skip]
        let place = [sx, 0.0, 0.0, 0.0, sy, 0.0, -1.0, -1.0, 1.0];
        gl.uniform_matrix_3_f32_slice(particles.place.as_ref(), false, &place);
        gl.bind_vertex_array(Some(particles.array));
        gl.bind_buffer(glow::ARRAY_BUFFER, Some(particles.points));
        gl.active_texture(glow::TEXTURE0);
        let sheet = |system: &System| {
            let uploaded = particles.textures.get(&system.texture);
            uploaded.map_or_else(Vec::new, |u| sprites(&u.texture))
        };
        let moved = follow.map_or(UNMOVED, |f| f.moved(poses));
        cloud.triangles(system, moved, &sheet, &mut |system, image, vertices| {
            let uploaded = particles.textures.get(&system.texture);
            let Some(&name) = uploaded.and_then(|u| u.names.get(image)) else {
                return;
            };
            gl.bind_texture(glow::TEXTURE_2D, Some(name));
            blend(gl, system.blend);
            let points = vertices.as_flattened();
            let points: Vec<u8> = points.iter().flat_map(|n| n.to_ne_bytes()).collect();
            gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, &points, glow::STREAM_DRAW);
            gl.draw_arrays(glow::TRIANGLES, 0, vertices.len() as i32);
        });
    }

    /// Draws the words again if they are not those in the picture.
    unsafe fn write(&self, text: &mut Writing, object: &Object) -> glow::Texture {
        let wanted = [&object.text, &object.halign, &object.valign];
        let same = text.drawn.as_ref().is_some_and(|d| d.iter().eq(wanted));
        if !same || text.max_width != object.maxwidth {
            let gl = self.gl;
            let pixels = text.writer.write(object);
            gl.bind_texture(glow::TEXTURE_2D, Some(text.texture));
            gl.tex_sub_image_2d(
                glow::TEXTURE_2D,
                0,
                0,
                0,
                text.writer.width as i32,
                text.writer.height as i32,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(&pixels)),
            );
            gl.generate_mipmap(glow::TEXTURE_2D);
            text.drawn = Some(wanted.map(Clone::clone));
            text.max_width = object.maxwidth;
        }
        text.texture
    }

    unsafe fn into(&self, target: Target, (width, height): Size) {
        self.gl
            .bind_framebuffer(glow::FRAMEBUFFER, Some(target.framebuffer));
        self.gl.viewport(0, 0, width, height);
    }

    unsafe fn draw_mesh(
        &self,
        mesh: &Mesh,
        texture: glow::Texture,
        place: &[f32; 9],
        region: [f32; 4],
        color: [f32; 4],
        atlas: bool,
    ) {
        let gl = self.gl;
        gl.use_program(Some(self.program));
        gl.bind_vertex_array(Some(self.mesh));
        // Which buffer is filled is not part of the vertex array.
        gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.points));
        gl.active_texture(glow::TEXTURE0);
        gl.bind_texture(glow::TEXTURE_2D, Some(texture));
        gl.uniform_matrix_3_f32_slice(self.place.as_ref(), false, place);
        gl.uniform_4_f32_slice(self.region.as_ref(), &region);
        gl.uniform_4_f32_slice(self.color.as_ref(), &color);
        gl.uniform_1_i32(self.atlas.as_ref(), i32::from(atlas));
        let points = mesh.vertices.as_flattened();
        let points: Vec<u8> = points.iter().flat_map(|n| n.to_ne_bytes()).collect();
        gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, &points, glow::STREAM_DRAW);
        let indices = mesh.indices.iter();
        let indices: Vec<u8> = indices.flat_map(|i| i.to_ne_bytes()).collect();
        gl.buffer_data_u8_slice(glow::ELEMENT_ARRAY_BUFFER, &indices, glow::STREAM_DRAW);
        gl.draw_elements(
            glow::TRIANGLES,
            mesh.indices.len() as i32,
            glow::UNSIGNED_SHORT,
            0,
        );
    }

    /// Takes a layer through its effects: the texture that holds the result,
    /// and what to multiply it by.
    unsafe fn run(
        &self,
        layer: &Layer,
        chain: &Chain,
        (mesh, transform, picture, region, tint): (
            &Mesh,
            Affine,
            glow::Texture,
            [f32; 4],
            [f32; 4],
        ),
        script: Option<&Script>,
        seconds: f32,
    ) -> (glow::Texture, [f32; 4]) {
        let gl = self.gl;
        let size = chain.size;
        // Reserved when the chain was made.
        let target = |size: Size, index: usize| self.buffers[&size][index];
        gl.disable(glow::BLEND);
        self.into(target(size, 0), size);
        gl.clear_color(0.0, 0.0, 0.0, 0.0);
        gl.clear(glow::COLOR_BUFFER_BIT);

        // A picture is tinted when it is put on the canvas; a plain color has
        // to be there for the effects.
        let [r, g, b, alpha] = tint;
        let pictured = layer.texture.is_some() || layer.text.is_some();
        let after = if pictured {
            tint
        } else {
            [1.0, 1.0, 1.0, alpha]
        };
        if layer.backdrop {
            let under = backdrop(mesh, transform, self.scene);
            self.draw_mesh(&under, self.canvas.texture, &UNPLACED, WHOLE, WHITE, false);
        } else {
            let color = if pictured { WHITE } else { [r, g, b, 1.0] };
            let square = Mesh {
                vertices: vec![
                    [-1.0, -1.0, 0.0, 0.0],
                    [1.0, -1.0, 1.0, 0.0],
                    [-1.0, 1.0, 0.0, 1.0],
                    [1.0, 1.0, 1.0, 1.0],
                ],
                indices: vec![0, 1, 2, 2, 1, 3],
            };
            self.draw_mesh(&square, picture, &UNPLACED, region, color, false);
        }

        let mut current = 0;
        for effect in &chain.effects {
            let input = current;
            for pass in effect {
                let (of, index) = pass.target.unwrap_or((size, 1 - current));
                self.into(target(of, index), of);
                gl.use_program(Some(pass.program));
                pass.settings.iter().for_each(|s| set(gl, s, script));
                gl.uniform_1_f32(pass.time.as_ref(), seconds);
                for (unit, texture) in &pass.textures {
                    gl.active_texture(glow::TEXTURE0 + unit);
                    let name = match texture {
                        Input::Previous => target(size, input).texture,
                        Input::Buffer(of, index) => target(*of, *index).texture,
                        Input::Texture(name) => *name,
                    };
                    gl.bind_texture(glow::TEXTURE_2D, Some(name));
                }
                gl.bind_vertex_array(Some(self.square));
                gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
                if pass.target.is_none() {
                    current = 1 - current;
                }
            }
        }
        (target(size, current).texture, after)
    }
}

/// Sets how what is drawn next lands on what is there.
unsafe fn blend(gl: &glow::Context, how: Blend) {
    let under = match how {
        Blend::Normal => return gl.disable(glow::BLEND),
        Blend::Translucent => glow::ONE_MINUS_SRC_ALPHA,
        Blend::Additive => glow::ONE,
    };
    gl.enable(glow::BLEND);
    gl.blend_func_separate(glow::SRC_ALPHA, under, glow::ONE, under);
}

/// A texture's frames, or all of it if it has none.
fn sprites(texture: &Texture) -> Vec<Sprite> {
    let sprite = |image: usize, x: f32, y: f32, w: f32, h: f32| {
        let size = texture.images.get(image)?;
        let (width, height) = (size.width as f32, size.height as f32);
        Some(Sprite {
            image,
            region: [x / width, y / height, w / width, h / height],
            ratio: if w > 0.0 { h / w } else { 1.0 },
        })
    };
    if texture.frames.is_empty() {
        let (w, h) = (texture.width as f32, texture.height as f32);
        return sprite(0, 0.0, 0.0, w, h).into_iter().collect();
    }
    let frames = texture.frames.iter();
    frames
        .filter_map(|f| sprite(f.image, f.x, f.y, f.width, f.height))
        .collect()
}

/// Where a text's picture goes: its box, without the padding, has the origin
/// on the side the alignment names.
fn text_mesh(writer: &Writer, object: &Object) -> Mesh {
    let size = [writer.width as f32, writer.height as f32];
    let inset = |length: f32| length / 2.0 - writer.padding();
    let x = match object.halign.as_str() {
        "left" => inset(size[0]),
        "right" => -inset(size[0]),
        _ => 0.0,
    };
    let y = match object.valign.as_str() {
        "top" => -inset(size[1]),
        "bottom" => inset(size[1]),
        _ => 0.0,
    };
    Mesh::rectangle(size, [x, y])
}

/// `mesh` as it fills a buffer, reading the canvas where the layer covers it.
fn backdrop(mesh: &Mesh, [a, b, c, d, x, y]: Affine, scene: &Scene) -> Mesh {
    let (width, height) = (scene.width as f32, scene.height as f32);
    let vertices = mesh.vertices.iter().map(|&[px, py, u, v]| {
        [
            u * 2.0 - 1.0,
            v * 2.0 - 1.0,
            (a * px + c * py + x) / width,
            (b * px + d * py + y) / height,
        ]
    });
    Mesh {
        vertices: vertices.collect(),
        indices: mesh.indices.clone(),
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
