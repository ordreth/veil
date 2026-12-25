use crate::error::VeilError;
use crate::scaling::{Color, Rect, ScaleOptions, SurfaceScale};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub mod image;
pub mod loader;
pub mod media;
#[cfg(feature = "scenes")]
pub mod scene;
// The only module that may contain `unsafe` (see `[lints]` in `Cargo.toml`):
// it subclasses a GStreamer element, and the `glib` macros that do that expand
// to `unsafe` code. Its own is one block in `video::sink`, which borrows the
// file descriptor of a frame's dmabuf from GStreamer.
#[allow(unsafe_code)]
pub mod video;

/// An engine as the daemon holds it. It is `Send`, because engines are built
/// on loader threads and an engine that has been replaced is dropped on
/// another thread.
pub type Engine = Box<dyn WallpaperEngine + Send>;

/// The version of the GStreamer library the process runs with (which may not
/// be the one veil was built against), for the log. It only reads constants of
/// the library: GStreamer is not initialised and starts no thread.
pub fn gstreamer_version() -> String {
    match gstreamer::version() {
        (major, minor, micro, 0) => format!("{major}.{minor}.{micro}"),
        (major, minor, micro, nano) => format!("{major}.{minor}.{micro}.{nano}"),
    }
}

/// A media file that has been checked, and that the engines showing it are
/// built from: one engine per output, because an engine (a video pipeline
/// above all) serves exactly one surface.
///
/// Whether it is a video or an image is decided by the content of the file
/// and not by its name ([`media::detect`]), and a path that cannot be a
/// wallpaper (missing, not a regular file, empty, unreadable, neither an image
/// nor a video) is refused there, before a decoder sees it. An image is decoded
/// once, here, and shared by every engine built from it.
///
/// Opening reads and decodes the file, and building a video engine starts
/// GStreamer, which can take long. The daemon does both through [`loader`],
/// off the event loop; the engines are `Send` for that.
pub struct Source {
    input: String,
    options: ScaleOptions,
    kind: SourceKind,
}

enum SourceKind {
    Video,
    /// The decoded picture, blended over the background colour. Every engine
    /// built from the source holds a share until it has drawn (or prepared)
    /// its first frame.
    Image(Arc<image::Picture>),
    /// Read by the renderer process of each engine, never here.
    #[cfg(feature = "scenes")]
    Scene,
}

impl Source {
    /// Checks the file at `input` and, for an image, decodes it.
    pub fn open(input: &str, options: ScaleOptions) -> Result<Self, VeilError> {
        let kind = match media::detect(Path::new(input))? {
            media::MediaKind::Video => SourceKind::Video,
            media::MediaKind::Image => SourceKind::Image(Arc::new(image::Picture::open(
                Path::new(input),
                options.bg_color,
            )?)),
            #[cfg(feature = "scenes")]
            media::MediaKind::Scene => SourceKind::Scene,
        };
        Ok(Self {
            input: input.to_string(),
            options,
            kind,
        })
    }

    /// Whether the file is played as a video.
    pub fn is_video(&self) -> bool {
        matches!(self.kind, SourceKind::Video)
    }

    /// What the file is, in a word (`veil config check`).
    pub fn kind_name(&self) -> &'static str {
        match self.kind {
            SourceKind::Video => "video",
            SourceKind::Image(_) => "image",
            #[cfg(feature = "scenes")]
            SourceKind::Scene => "scene",
        }
    }

    #[cfg(feature = "scenes")]
    fn scene_engine(&self) -> Engine {
        let path = PathBuf::from(&self.input);
        Box::new(scene::SceneEngine::new(path, self.options))
    }

    /// One engine, for one output: `VideoEngine` for a video (and for a GIF
    /// that moves), `ImageEngine` for an image.
    pub fn engine(&self) -> Result<Engine, VeilError> {
        match &self.kind {
            SourceKind::Video => Ok(Box::new(video::VideoEngine::new(
                &self.input,
                self.options,
            )?)),
            SourceKind::Image(decoded) => Ok(Box::new(image::ImageEngine::sharing(
                PathBuf::from(&self.input),
                Arc::clone(decoded),
                self.options,
            ))),
            #[cfg(feature = "scenes")]
            SourceKind::Scene => Ok(self.scene_engine()),
        }
    }

    /// One engine per entry of `canvases`, in that order, each prepared for
    /// its canvas (`None`: the output has no surface right now, and nothing is
    /// prepared). An image is composited once per distinct canvas size, and
    /// engines with the same size share that frame.
    pub fn engines(self, canvases: &[Option<(u32, u32)>]) -> Result<Vec<Engine>, VeilError> {
        #[cfg(feature = "scenes")]
        if matches!(self.kind, SourceKind::Scene) {
            return Ok(canvases.iter().map(|_| self.scene_engine()).collect());
        }
        let decoded = match self.kind {
            SourceKind::Image(decoded) => decoded,
            SourceKind::Video => {
                let mut engines = Vec::with_capacity(canvases.len());
                for canvas in canvases {
                    let mut engine = video::VideoEngine::new(&self.input, self.options)?;
                    if let Some(canvas) = canvas {
                        engine.prepare(*canvas)?;
                    }
                    engines.push(Box::new(engine) as Engine);
                }
                return Ok(engines);
            }
            // Returned above.
            #[cfg(feature = "scenes")]
            SourceKind::Scene => return Ok(Vec::new()),
        };

        let path = PathBuf::from(&self.input);
        let mut images: Vec<image::ImageEngine> = canvases
            .iter()
            .map(|_| image::ImageEngine::sharing(path.clone(), Arc::clone(&decoded), self.options))
            .collect();
        // The engines hold the only shares now: the picture is freed when the
        // last of them has composited its first frame.
        drop(decoded);
        let mut frames = Vec::new();
        for (engine, canvas) in images.iter_mut().zip(canvases) {
            if let Some(canvas) = canvas {
                engine.prepare_sharing(*canvas, &mut frames)?;
            }
        }
        Ok(images
            .into_iter()
            .map(|engine| Box::new(engine) as Engine)
            .collect())
    }
}

/// A subsurface of the surface an engine is shown on, with buffers of its
/// own, for an engine that produces frames on threads of its own (a video).
///
/// The Wayland side implements it, so every Wayland request stays there; the
/// engine only writes pixels into the canvases it is given and says which one
/// to show where. It may be used from any thread. Only one thread at a time
/// allocates and shows (the engine's streaming thread, or the event loop while
/// the video stands still), which the engine makes sure of.
pub trait VideoPlane: Send + Sync {
    /// Replaces the plane's buffers by `count` new ones of `size` pixels, and
    /// returns their canvases in that order: `wl_shm` XRGB8888 (memory order
    /// B, G, R, X), rows from the top with no padding, `4 * size.0 * size.1`
    /// bytes each. A buffer on screen stays there until another is shown.
    fn allocate(&self, size: (u32, u32), count: usize) -> Result<Vec<PlaneCanvas>, VeilError>;

    /// Whether buffer `index` of the latest allocation may be written: the
    /// compositor does not hold it.
    fn is_free(&self, index: usize) -> bool;

    /// Whether the compositor has taken the frame shown last (it answered its
    /// frame callback). A frame shown before that would replace one the
    /// compositor has not drawn yet.
    fn ready(&self) -> bool;

    /// Whether the compositor can scale a buffer to any size (`wp_viewporter`).
    /// Without it a buffer must be the physical size of its place on the
    /// surface, at the surface's integer scale.
    fn scales(&self) -> bool;

    /// Shows buffer `index` at `place` (logical pixels of the surface). Returns
    /// whether the plane moved: where a subsurface is placed is state of its
    /// parent, and takes effect only with a commit of that surface.
    fn show(&self, index: usize, place: Rect) -> bool;

    /// The video stops with its last frame on screen, until a new plane above
    /// this one has a frame and this one is closed: the buffers the compositor
    /// does not need for that frame are freed. The Wayland side is told when
    /// the compositor draws the plane again, as by a frame callback of the
    /// surface, which the plane may hide from the compositor (an opaque video
    /// that covers it). Nothing is shown after this.
    fn park(&self);

    /// Takes the plane off the surface. Nothing it does after that reaches the
    /// compositor. It must be called before the surface goes away (`detach`).
    fn close(&self);

    /// The dmabufs the plane can show as they are, with a crop and at any
    /// size: the format and modifier pairs the compositor takes. Empty if it
    /// takes none, or cannot crop and scale them (no `wp_viewporter`); then
    /// frames go through `allocate`.
    fn dmabuf_formats(&self) -> Arc<[DrmFormat]> {
        Arc::from([])
    }

    /// The GPU the compositor draws with, as a device number, if it says
    /// (`zwp_linux_dmabuf_v1` version 4). A renderer of veil's own draws there:
    /// another GPU's buffers may be in no layout the compositor takes.
    fn dmabuf_device(&self) -> Option<u64> {
        None
    }

    /// Makes a dmabuf frame known to the compositor, the first time it comes,
    /// and returns what `show_dmabuf` shows it by. A decoder hands out the
    /// same few dmabufs over and over, and the compositor imports each once.
    /// Waits for the compositor's answer: [`Imported::Refused`] means it
    /// cannot use the frame (nor, most likely, any other of the stream), and
    /// [`Imported::NotYet`] that it did not answer in time.
    fn import(&self, _frame: &DmabufFrame<'_>) -> Imported {
        Imported::Refused
    }

    /// Whether the compositor turns YCbCr dmabufs coded as `coding` into the
    /// right colours: it can be told the coding, or (when it cannot be told
    /// anything) it is the one compositors assume.
    fn shows_coding(&self, _coding: ColorCoding) -> bool {
        false
    }

    /// Shows imported frame `id` at `place` (logical pixels of the surface),
    /// cropped to `source` (pixels of the frame). `coding` is how its colours
    /// are coded, if it is a YCbCr frame (one `shows_coding` accepts). `keep`
    /// holds the frame's memory: the plane drops it once the compositor no
    /// longer reads it, and the decoder can write the next frame into it.
    /// Returns whether the plane moved, as `show` does.
    fn show_dmabuf(
        &self,
        _id: DmabufId,
        _keep: Box<dyn Send>,
        _coding: Option<ColorCoding>,
        _source: Rect,
        _place: Rect,
    ) -> bool {
        false
    }

    /// Forgets the imported frames the compositor does not hold: the stream
    /// changed, and they will not come again.
    fn forget_imports(&self) {}
}

/// A dmabuf format the compositor takes: a DRM fourcc (`drm_fourcc.h`) and a
/// format modifier (the memory layout: linear, or a tiling of one GPU).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DrmFormat {
    pub fourcc: u32,
    pub modifier: u64,
}

impl DrmFormat {
    /// Whether frames of this fourcc are YCbCr (`Some(true)`) or RGB
    /// (`Some(false)`); `None` for one veil does not know. The colours of a
    /// YCbCr frame depend on how they are coded ([`ColorCoding`]).
    pub fn is_ycbcr(&self) -> Option<bool> {
        const YCBCR: [&[u8; 4]; 22] = [
            b"NV12", b"NV21", b"NV16", b"NV61", b"NV24", b"NV42", b"P010", b"P012", b"P016",
            b"P210", b"YUYV", b"YVYU", b"UYVY", b"VYUY", b"AYUV", b"XYUV", b"Y210", b"Y212",
            b"Y216", b"Y410", b"Y412", b"YU12",
        ];
        const RGB: [&[u8; 4]; 12] = [
            b"AR24", b"XR24", b"AB24", b"XB24", b"RA24", b"RX24", b"BA24", b"BX24", b"AR30",
            b"XR30", b"AB30", b"XB30",
        ];
        let fourcc = self.fourcc.to_le_bytes();
        if YCBCR.iter().any(|f| **f == fourcc) {
            Some(true)
        } else if RGB.iter().any(|f| **f == fourcc) {
            Some(false)
        } else {
            None
        }
    }
}

/// How the colours of a YCbCr frame are coded (H.273): which matrix turns
/// them into RGB, and whether they use the full range of values or the
/// limited one of video (16 to 235).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ColorCoding {
    pub matrix: ColorMatrix,
    pub full_range: bool,
}

impl ColorCoding {
    /// What a compositor assumes when it is not told: the default of
    /// `EGL_EXT_image_dma_buf_import`, with which compositors import dmabufs.
    pub const ASSUMED: Self = Self {
        matrix: ColorMatrix::Bt601,
        full_range: false,
    };
}

/// The matrix coefficients of a [`ColorCoding`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ColorMatrix {
    Bt601,
    Bt709,
    Bt2020,
    Smpte240m,
    Fcc,
}

/// One plane of a [`DmabufFrame`]: where it is in which dmabuf.
#[derive(Debug)]
pub struct DmabufPlane<'a> {
    pub fd: std::os::fd::BorrowedFd<'a>,
    /// Bytes from the start of the dmabuf.
    pub offset: u32,
    /// Bytes from one row to the next.
    pub stride: u32,
}

/// A decoded video frame in GPU memory, as a decoder hands it out.
#[derive(Debug)]
pub struct DmabufFrame<'a> {
    pub format: DrmFormat,
    /// Pixels.
    pub size: (u32, u32),
    pub planes: Vec<DmabufPlane<'a>>,
}

/// A frame a [`VideoPlane`] has imported.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DmabufId(pub u64);

/// The answer of [`VideoPlane::import`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Imported {
    /// The compositor has the frame.
    Ready(DmabufId),
    /// The compositor did not answer in time; the frame cannot be shown now.
    NotYet,
    /// The compositor cannot use the frame.
    Refused,
}

/// The pixels of one buffer of a [`VideoPlane`]. It is `'static`, so a
/// GStreamer buffer can wrap it and a video converter write straight into the
/// memory the compositor reads.
pub struct PlaneCanvas(Box<dyn AsMut<[u8]> + Send>);

impl PlaneCanvas {
    pub fn new(memory: Box<dyn AsMut<[u8]> + Send>) -> Self {
        Self(memory)
    }
}

impl AsMut<[u8]> for PlaneCanvas {
    fn as_mut(&mut self) -> &mut [u8] {
        self.0.as_mut().as_mut()
    }
}

/// Writes one frame: called with the canvas of a [`RenderTarget`] and the canvas
/// size in pixels.
pub type Compose<'a> = dyn FnMut(&mut [u8], (u32, u32)) -> Result<(), VeilError> + 'a;

/// The surface an engine draws on. The Wayland side implements it, so buffers,
/// their sizes and every `wl_surface` request stay there, and an engine only
/// produces pixels.
pub trait RenderTarget {
    /// Shows a single opaque colour on the whole surface.
    fn fill(&mut self, color: Color) -> Result<(), VeilError>;

    /// Shows one opaque frame. `compose` is called once with a canvas that covers
    /// the surface and with the canvas size in pixels (the surface's size in
    /// physical pixels). The canvas is `wl_shm` XRGB8888: four bytes per pixel in
    /// the memory order B, G, R, X, rows from the top with no padding. Its content
    /// is undefined before the call, so `compose` must write every pixel. If
    /// `compose` fails, nothing is shown and its error is returned.
    fn draw(&mut self, compose: &mut Compose<'_>) -> Result<(), VeilError>;

    /// A new [`VideoPlane`] on the surface, for an engine that shows frames
    /// by itself. Every call makes another one; the engine closes it.
    fn video_plane(&mut self) -> Result<Arc<dyn VideoPlane>, VeilError>;
}

/// What an engine reports about itself, from a thread of its own.
#[derive(Debug)]
pub enum EngineReport {
    /// The answer of an engine whose `attach` said [`Attached::Starting`]: its
    /// first frame is on the surface (`Ok`), or it cannot show anything (`Err`).
    Started(Result<(), VeilError>),
    /// An engine that had started cannot show its wallpaper any more, and has
    /// given up trying (a video whose pipeline failed and could not be
    /// restarted). It shows nothing now, and is detached.
    Lost(VeilError),
    /// The engine has moved its picture on the surface by itself (a video
    /// whose frame size became known on its streaming thread, in a mode that
    /// places it by that size). It shows the picture in a subsurface, and where
    /// a subsurface is placed is state of its parent: the surface must be
    /// committed for the move to take effect.
    Moved,
}

/// Receives what an engine reports through an [`EngineSignal`]: the serial of
/// the signal, and the report. It is called on a thread of the engine.
pub type ReportSink = Arc<dyn Fn(u64, EngineReport) + Send + Sync>;

/// How an engine tells the Wayland side what happens to it when that is not
/// the result of a call: that a start which takes time (see
/// [`Attached::Starting`]) is over, that it has stopped working later, or that
/// it has moved its picture by itself. It may be used from any thread.
#[derive(Clone)]
pub struct EngineSignal {
    serial: u64,
    sink: ReportSink,
}

impl std::fmt::Debug for EngineSignal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EngineSignal")
            .field("serial", &self.serial)
            .finish_non_exhaustive()
    }
}

impl EngineSignal {
    /// A signal that delivers to `sink`, together with `serial`.
    pub fn new(serial: u64, sink: ReportSink) -> Self {
        Self { serial, sink }
    }

    /// A signal nobody listens to.
    pub fn unheard() -> Self {
        Self::new(0, Arc::new(|_, _| {}))
    }

    /// Reports that the engine has its first frame on the surface (`Ok`), or
    /// that it cannot show anything (`Err`). Only the first of these reports
    /// counts.
    pub fn started(&self, started: Result<(), VeilError>) {
        (self.sink)(self.serial, EngineReport::Started(started));
    }

    /// Reports that the engine, after it had started, has stopped showing its
    /// wallpaper for good.
    pub fn lost(&self, error: VeilError) {
        (self.sink)(self.serial, EngineReport::Lost(error));
    }

    /// Reports that the engine has moved its picture on the surface, and that
    /// the surface needs a commit for that to take effect.
    pub fn moved(&self) {
        (self.sink)(self.serial, EngineReport::Moved);
    }
}

/// What an engine is told about the surface when it has to show its wallpaper.
pub struct RenderContext<'a> {
    /// Surface size in logical pixels.
    pub size: (u32, u32),
    /// Scale of the surface: its buffers are `scale` times `size`.
    pub scale: SurfaceScale,
    /// Where the pixels go.
    pub target: &'a mut dyn RenderTarget,
    /// Whether the surface shows another wallpaper that must stay as it is for
    /// now. Only an engine whose `attach` answers [`Attached::Starting`] has to
    /// care: it must not draw on the target before `take_over`, neither in
    /// `attach` nor in a `resize` that comes meanwhile. Without it, such an
    /// engine may draw at once (a background colour under a video).
    pub keep_previous: bool,
    /// Where the engine reports what happens to it later: the end of a start
    /// that takes time ([`Attached::Starting`]), or that it has stopped
    /// working. An engine that needs it keeps a clone.
    pub signal: EngineSignal,
}

impl<'a> RenderContext<'a> {
    /// A context for a surface that shows nothing yet, with nobody waiting for a
    /// start report.
    pub fn new(size: (u32, u32), scale: SurfaceScale, target: &'a mut dyn RenderTarget) -> Self {
        Self {
            size,
            scale,
            target,
            keep_previous: false,
            signal: EngineSignal::unheard(),
        }
    }
}

/// What the compositor did with the frames an engine handed it, counted since
/// some start (a counter may go back to zero).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameCounts {
    /// Frames the compositor took.
    pub rendered: u64,
    /// Frames that were replaced by the next one before the compositor took
    /// them: it did not draw the surface in time.
    pub dropped: u64,
}

/// What a video stream is, as far as it has been negotiated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamInfo {
    /// Size of the decoded frames in pixels, once known.
    pub size: Option<(u32, u32)>,
    /// Frames per second as a fraction `(numerator, denominator)`, once known
    /// and if the stream has a fixed rate.
    pub frame_rate: Option<(u32, u32)>,
}

/// How far an `attach` got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Attached {
    /// The wallpaper is on the surface.
    Shown,
    /// The engine is on the surface, but its first frame comes later (a video
    /// that has to be opened and decoded). It reports through
    /// [`RenderContext::signal`] when the frame is there, or that it cannot
    /// be. Until then the previous wallpaper stays; after a success the engine
    /// gets `take_over`, after a failure it is detached or dropped.
    Starting,
}

/// Rendering engine contract. Decouples the Wayland orchestrator
/// (surface lifecycle and visibility state) from media decoding implementations.
///
/// The calls an engine sees, in order: possibly `prepare` (once, right after it
/// was built, on another thread), then `attach` once per surface (and, if that
/// answered `Starting` and the start was reported as a success, `take_over`),
/// then `resize` for every change of that surface, then `detach` before the
/// surface goes away. After `detach` the next call is `attach` again, for a new
/// surface. An `attach` that failed may be repeated without a `detach` in
/// between. `resize` and `detach` may come while the engine is still starting.
///
/// `pause` and `resume` may come at any point of that, also before `attach`
/// and after `detach`: they say whether the wallpaper is to play while it is
/// shown, and the engine keeps the latest of them for every surface it is
/// attached to later. A new engine plays.
pub trait WallpaperEngine {
    /// Does ahead of time what `attach` would otherwise do while it draws, for
    /// a surface whose canvas is `canvas` physical pixels. It is called on a
    /// loader thread, before the engine is handed to the event loop, so slow
    /// work done here does not hold the loop up. It is only a head start:
    /// `attach` must work without it, and for any other size. It may be called
    /// again, for another size, before `attach`.
    fn prepare(&mut self, _canvas: (u32, u32)) -> Result<(), VeilError> {
        Ok(())
    }

    /// Puts the wallpaper on a surface it is not shown on yet: the first frame
    /// of an image, or the start of a video. If this fails, the surface must
    /// show what it showed before.
    fn attach(&mut self, ctx: &mut RenderContext<'_>) -> Result<Attached, VeilError>;

    /// Called after the engine has reported a successful start: it is the
    /// wallpaper of the surface from now on, and the previous one is removed. A
    /// video draws its background and starts to play. If this fails, the
    /// engine is dropped and the surface must show what it showed before.
    fn take_over(&mut self, _ctx: &mut RenderContext<'_>) -> Result<(), VeilError> {
        Ok(())
    }

    /// Shows the wallpaper again after the size or the scale of the surface it is
    /// attached to has changed.
    fn resize(&mut self, ctx: &mut RenderContext<'_>) -> Result<(), VeilError>;

    /// Releases the surface the engine was attached to, and everything that is
    /// only needed while it is shown (a pipeline, decoded pixels). It is called
    /// before the surface is destroyed (its output was unplugged or the compositor
    /// closed it), and for a wallpaper that is set while there is no surface. The
    /// engine must stop using the surface before this returns, and must work again
    /// after a later `attach` to a new surface. Calling it twice is harmless.
    fn detach(&mut self);

    /// Like `detach`, for a surface whose output went away and may come back
    /// (unplugged, disabled, or turned into another mode). The engine must stop
    /// using the surface before this returns, as with `detach`, but may keep
    /// what it needs to go on where it was on the next surface: a video keeps
    /// its pipeline, paused, and the next `attach` plays on from there. What
    /// it keeps it holds until then, or until `drop_set_aside`.
    fn set_aside(&mut self) {
        self.detach();
    }

    /// When the engine kept something for its next surface (`set_aside`), if
    /// it did.
    fn set_aside_since(&self) -> Option<std::time::Instant> {
        None
    }

    /// Lets go of what `set_aside` kept: the next `attach` starts afresh.
    fn drop_set_aside(&mut self) {}

    /// Like `detach`, for a surface that stays but that the compositor does
    /// not draw (a locked session, a monitor that is off). The engine may keep
    /// its picture on the surface, so the compositor has it to show when it
    /// draws the surface again, until the next `attach` has taken over; a
    /// `detach` removes it. The next call is `attach` to the same surface, or
    /// `detach`.
    fn release_unseen(&mut self) {
        self.detach();
    }

    /// The wallpaper cannot be seen (a fullscreen window is in front of it):
    /// a video stops producing frames, and keeps the one it shows. It may do
    /// that later, for example once it has started, and it reports what goes
    /// wrong in doing so the way it reports any other failure. An engine that
    /// does no work while it is shown has nothing to do.
    fn pause(&mut self) {}

    /// The wallpaper can be seen again: a video plays on from where it was
    /// paused.
    fn resume(&mut self) {}

    /// What the compositor did with the frames of a wallpaper that has taken
    /// over its surface, if the engine knows: `None` for an engine that hands
    /// it no stream of frames (an image), and while there is nothing to count.
    fn frame_counts(&self) -> Option<FrameCounts> {
        None
    }

    /// What the stream of a dynamic engine is (`veil status`): `None` for an
    /// engine without one (an image), and while it has no pipeline.
    fn stream(&self) -> Option<StreamInfo> {
        None
    }

    /// Indicates whether the engine requires continuous repainting (true for video, false for static images).
    fn is_dynamic(&self) -> bool;
}

/// Test doubles shared by the engine tests and the lifecycle tests in
/// `wayland::render`.
#[cfg(test)]
pub(crate) mod testing {
    use super::*;

    /// What a [`FakeTarget`] was asked to show.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub(crate) enum Shown {
        Fill(Color),
        Frame { size: (u32, u32), pixels: Vec<u8> },
    }

    /// A [`RenderTarget`] with no compositor behind it: it hands out a canvas of
    /// a fixed size and records what was shown.
    pub(crate) struct FakeTarget {
        size: (u32, u32),
        pub(crate) shown: Vec<Shown>,
    }

    impl FakeTarget {
        /// A target whose canvas is `size` pixels.
        pub(crate) fn new(size: (u32, u32)) -> Self {
            Self {
                size,
                shown: Vec::new(),
            }
        }
    }

    impl RenderTarget for FakeTarget {
        fn fill(&mut self, color: Color) -> Result<(), VeilError> {
            self.shown.push(Shown::Fill(color));
            Ok(())
        }

        fn draw(&mut self, compose: &mut Compose<'_>) -> Result<(), VeilError> {
            let mut pixels = vec![0u8; self.size.0 as usize * self.size.1 as usize * 4];
            compose(&mut pixels, self.size)?;
            self.shown.push(Shown::Frame {
                size: self.size,
                pixels,
            });
            Ok(())
        }

        /// A test double has no surface to put a subsurface on.
        fn video_plane(&mut self) -> Result<Arc<dyn VideoPlane>, VeilError> {
            Err(VeilError::BufferCreation(
                "a test target has no Wayland surface".into(),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One engine for the file `input`, as the daemon builds it.
    fn from_path(input: &str, options: ScaleOptions) -> Result<Engine, VeilError> {
        Source::open(input, options)?.engine()
    }

    /// `from_path` fails; a `Box<dyn WallpaperEngine>` has no `Debug` for `expect_err`.
    fn error_of(input: &str) -> VeilError {
        match from_path(input, ScaleOptions::default()) {
            Ok(_) => panic!("{input:?} must not give an engine"),
            Err(e) => e,
        }
    }

    #[test]
    fn a_missing_file_is_refused_whatever_its_type() {
        let dir = std::env::temp_dir();
        for name in ["veil-missing.png", "veil-missing.mp4", "veil-missing"] {
            let path = dir.join(format!("{}-{name}", std::process::id()));
            let error = error_of(path.to_str().expect("UTF-8 temp dir"));
            assert!(
                matches!(error, VeilError::PathResolution { .. }),
                "{name}: {error:?}"
            );
        }
        assert!(matches!(error_of(""), VeilError::PathResolution { .. }));
    }

    /// Writes `content` to a file called `name` in the temp directory; the
    /// caller removes it.
    fn temp_file(name: &str, content: &[u8]) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("veil-engine-{}-{name}", std::process::id()));
        std::fs::write(&path, content).expect("write the test file");
        path
    }

    /// A 2x2 PNG of one colour, as the bytes of a file.
    fn png(color: [u8; 4]) -> Vec<u8> {
        let mut bytes = std::io::Cursor::new(Vec::new());
        ::image::RgbaImage::from_pixel(2, 2, ::image::Rgba(color))
            .write_to(&mut bytes, ::image::ImageFormat::Png)
            .expect("encode the PNG");
        bytes.into_inner()
    }

    #[test]
    fn a_png_that_is_named_like_a_video_is_shown_as_the_image_it_is() {
        use crate::scaling::ScaleMode;
        use testing::{FakeTarget, Shown};

        for name in ["picture.mp4", "picture.mkv", "picture.webm", "picture"] {
            let path = temp_file(name, &png([255, 0, 0, 255]));
            let options = ScaleOptions {
                mode: ScaleMode::Stretch,
                ..ScaleOptions::default()
            };
            let engine = from_path(path.to_str().expect("UTF-8 temp dir"), options);
            let mut engine = match engine {
                Ok(engine) => engine,
                Err(e) => panic!("{name}: {e}"),
            };
            assert!(!engine.is_dynamic(), "{name} was taken for a video");

            let mut target = FakeTarget::new((2, 2));
            let attached = engine.attach(&mut RenderContext::new(
                (2, 2),
                SurfaceScale::ONE,
                &mut target,
            ));
            std::fs::remove_file(&path).expect("remove the test file");
            assert!(matches!(attached, Ok(Attached::Shown)), "{name}");
            // Red, in the byte order of the canvas (B, G, R, X).
            assert_eq!(
                target.shown,
                [Shown::Frame {
                    size: (2, 2),
                    pixels: [0, 0, 255, 255].repeat(4),
                }],
                "{name}"
            );
        }
    }

    #[test]
    fn a_video_that_is_named_like_an_image_goes_to_the_video_engine() {
        // The start of a Matroska file is enough: building the engine does not
        // open the file yet.
        let matroska = [0x1A, 0x45, 0xDF, 0xA3, 0x01, 0, 0, 0, 0, 0, 0, 0x23];
        for name in ["clip.png", "clip.jpg", "clip"] {
            let path = temp_file(name, &matroska);
            let engine = from_path(
                path.to_str().expect("UTF-8 temp dir"),
                ScaleOptions::default(),
            );
            std::fs::remove_file(&path).expect("remove the test file");
            match engine {
                Ok(engine) => assert!(engine.is_dynamic(), "{name} was taken for an image"),
                // The image decoder must not have been asked.
                Err(e @ VeilError::Image { .. }) => panic!("{name} was taken for an image: {e}"),
                // No GStreamer, or not the plugins a video needs.
                Err(e) => eprintln!("skipping {name}: no video engine can be built here: {e}"),
            }
        }
    }

    #[test]
    fn what_cannot_be_a_wallpaper_is_refused_before_a_decoder_sees_it() {
        for name in ["empty.png", "empty.mp4"] {
            let path = temp_file(name, b"");
            let error = error_of(path.to_str().expect("UTF-8 temp dir"));
            std::fs::remove_file(&path).expect("remove the test file");
            assert!(
                matches!(error, VeilError::EmptyFile(_)),
                "{name}: {error:?}"
            );
            assert!(error.to_string().ends_with("is empty"), "{error}");
        }

        let path = temp_file("notes.txt", b"just some notes\n");
        let error = error_of(path.to_str().expect("UTF-8 temp dir"));
        std::fs::remove_file(&path).expect("remove the test file");
        assert!(matches!(error, VeilError::UnknownMedia(_)), "{error:?}");
        assert!(
            error.to_string().contains("neither an image nor a video"),
            "{error}"
        );
    }

    #[test]
    fn a_directory_is_refused_even_if_it_is_named_like_a_video() {
        let dir = std::env::temp_dir().join(format!("veil-dir-{}.mp4", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create the directory");
        let error = error_of(dir.to_str().expect("UTF-8 temp dir"));
        std::fs::remove_dir(&dir).expect("remove the directory");

        assert!(matches!(error, VeilError::NotAFile(_)), "{error:?}");
        assert!(
            error.to_string().contains("is not a regular file"),
            "{error}"
        );
    }

    /// What `engine` shows when it is attached to a surface with this canvas.
    fn shown_on(engine: &mut Engine, canvas: (u32, u32)) -> Vec<testing::Shown> {
        let mut target = testing::FakeTarget::new(canvas);
        engine
            .attach(&mut RenderContext::new(
                canvas,
                SurfaceScale::ONE,
                &mut target,
            ))
            .expect("attach");
        target.shown
    }

    #[test]
    fn engines_for_several_outputs_show_what_one_engine_would_show() {
        // Two colours side by side, so that a wrong scaling shows.
        let mut picture = ::image::RgbaImage::from_pixel(4, 2, ::image::Rgba([255, 0, 0, 255]));
        for y in 0..2 {
            picture.put_pixel(3, y, ::image::Rgba([0, 0, 255, 255]));
        }
        let path =
            std::env::temp_dir().join(format!("veil-engine-{}-outputs.png", std::process::id()));
        picture.save(&path).expect("write the PNG");
        let input = path.to_str().expect("UTF-8 temp dir");
        let options = ScaleOptions::default();

        // What a single engine shows on each canvas.
        let canvases = [Some((4, 2)), Some((8, 3)), Some((4, 2)), None];
        let expected: Vec<_> = [(4, 2), (8, 3), (4, 2), (5, 5)]
            .into_iter()
            .map(|canvas| {
                let mut engine = Source::open(input, options)
                    .and_then(|source| source.engine())
                    .expect("one engine");
                shown_on(&mut engine, canvas)
            })
            .collect();

        let source = Source::open(input, options).expect("open");
        assert!(!source.is_video());
        let mut engines = source.engines(&canvases).expect("engines");
        assert_eq!(engines.len(), 4);
        assert!(engines.iter().all(|engine| !engine.is_dynamic()));
        // The prepared ones need the file no more, and the one without a
        // canvas still holds the decoded picture.
        std::fs::remove_file(&path).expect("remove the PNG");

        for (i, (engine, canvas)) in engines
            .iter_mut()
            .zip([(4, 2), (8, 3), (4, 2), (5, 5)])
            .enumerate()
        {
            assert_eq!(shown_on(engine, canvas), expected[i], "engine {i}");
        }
    }

    #[test]
    fn no_canvas_means_no_engine() {
        let path = temp_file("none.png", &png([1, 2, 3, 255]));
        let source = Source::open(
            path.to_str().expect("UTF-8 temp dir"),
            ScaleOptions::default(),
        );
        std::fs::remove_file(&path).expect("remove the test file");
        let engines = source
            .expect("open")
            .engines(&[])
            .expect("nothing to build");
        assert!(engines.is_empty());
    }
}
