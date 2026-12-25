//! A Wallpaper Engine scene: drawn by a child process (`veil_scene::link`)
//! into dmabufs that a video plane shows. A thread per surface talks to the
//! child, so nothing the child or the GPU does can block the event loop. A
//! still scene is drawn once; an animated one while it plays and the
//! compositor takes its frames.

use std::ffi::OsString;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use veil_scene::link::{Host, Stop, FORMAT};

use super::video::{video_layout, FrameSize};
use super::{
    Attached, DmabufFrame, DmabufId, DmabufPlane, DrmFormat, EngineSignal, Imported, RenderContext,
    VideoPlane, WallpaperEngine,
};
use crate::error::VeilError;
use crate::scaling::{Rect, ScaleOptions, SurfaceScale};

/// The argument that makes the veil binary a scene renderer.
pub const RENDERER_ARG: &str = "--scene-renderer";

/// Between two frames of an animated scene (30 a second).
const TICK: Duration = Duration::from_millis(33);
/// Before looking again for a compositor that was not ready for a due frame.
const RETRY: Duration = Duration::from_millis(2);

/// How often an import the compositor did not answer in time is tried.
const IMPORT_TRIES: u32 = 20;

pub struct SceneEngine {
    path: PathBuf,
    options: ScaleOptions,
    paused: bool,
    worker: Option<Worker>,
}

/// The thread and the plane of one surface.
struct Worker {
    shared: Arc<Shared>,
    plane: Arc<dyn VideoPlane>,
    thread: Option<JoinHandle<()>>,
    background_drawn: bool,
}

/// What the event loop tells the thread.
#[derive(Default)]
struct State {
    surface: (u32, u32),
    scale: Option<SurfaceScale>,
    paused: bool,
    relayout: bool,
    stop: bool,
    /// The child's socket: dropping it ends a wait for the child.
    link: Option<Stop>,
    /// For each buffer, how often the plane holds it: it is drawn into only
    /// at zero.
    held: Vec<u32>,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    wake: Condvar,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn tell(&self, change: impl FnOnce(&mut State)) {
        change(&mut self.state());
        self.wake.notify_all();
    }
}

/// A buffer the plane holds, for as long as this lives.
struct Held {
    shared: Arc<Shared>,
    index: usize,
}

impl Held {
    fn new(shared: &Arc<Shared>, index: usize) -> Self {
        if let Some(count) = shared.state().held.get_mut(index) {
            *count += 1;
        }
        Self {
            shared: Arc::clone(shared),
            index,
        }
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        if let Some(count) = self.shared.state().held.get_mut(self.index) {
            *count = count.saturating_sub(1);
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.shared.tell(|state| {
            state.stop = true;
            state.link = None;
        });
        if let Some(thread) = self.thread.take() {
            // A thread that panicked has nothing left to clean up.
            let _ = thread.join();
        }
        self.plane.close();
    }
}

impl SceneEngine {
    /// The file is read by the renderer, when the wallpaper is attached.
    pub fn new(path: PathBuf, options: ScaleOptions) -> Self {
        Self {
            path,
            options,
            paused: false,
            worker: None,
        }
    }

    fn start(
        &self,
        plane: &Arc<dyn VideoPlane>,
        ctx: &RenderContext<'_>,
    ) -> Result<Worker, VeilError> {
        let modifiers: Vec<u64> = plane
            .dmabuf_formats()
            .iter()
            .filter(|format| format.fourcc == FORMAT)
            .map(|format| format.modifier)
            .collect();
        if modifiers.is_empty() {
            return Err(VeilError::Load(
                "scenes need a compositor that takes dmabufs".into(),
            ));
        }
        let node = render_node(plane.dmabuf_device()).ok_or_else(|| {
            VeilError::Load("the compositor's GPU has no render node in /dev/dri".into())
        })?;

        let shared = Arc::new(Shared::default());
        shared.tell(|state| {
            state.surface = ctx.size;
            state.scale = Some(ctx.scale);
            state.paused = self.paused;
        });
        let job = Job {
            shared: Arc::clone(&shared),
            plane: Arc::clone(plane),
            options: self.options,
            path: self.path.clone(),
            node,
            modifiers,
            signal: ctx.signal.clone(),
        };
        let thread = std::thread::Builder::new()
            .name("veil-scene".into())
            .spawn(move || job.run())
            .map_err(|e| VeilError::Load(format!("cannot start a thread: {e}")))?;
        Ok(Worker {
            shared,
            plane: Arc::clone(plane),
            thread: Some(thread),
            background_drawn: false,
        })
    }
}

/// The render node of the GPU with device number `device` (which may be that
/// of its primary node), or the first one if the compositor did not say.
fn render_node(device: Option<u64>) -> Option<PathBuf> {
    let Some(device) = device else {
        return Some(PathBuf::from("/dev/dri/renderD128"));
    };
    let dir = format!(
        "/sys/dev/char/{}:{}/device/drm",
        rustix::fs::major(device),
        rustix::fs::minor(device)
    );
    std::fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.file_name())
        .find(|name| name.to_string_lossy().starts_with("renderD"))
        .map(|name| Path::new("/dev/dri").join(name))
}

struct Job {
    shared: Arc<Shared>,
    plane: Arc<dyn VideoPlane>,
    options: ScaleOptions,
    path: PathBuf,
    node: PathBuf,
    modifiers: Vec<u64>,
    signal: EngineSignal,
}

impl Job {
    fn run(&self) {
        let mut started = false;
        let result = self.play(&mut started);
        // An engine that is being stopped has nobody to tell.
        if self.shared.state().stop {
            return;
        }
        if let Err(e) = result {
            let error = VeilError::Load(format!("scene '{}': {e}", self.path.display()));
            if started {
                self.signal.lost(error);
            } else {
                self.signal.started(Err(error));
            }
        }
    }

    fn play(&self, started: &mut bool) -> Result<(), veil_scene::Error> {
        // This very program, also when the file was replaced since it started.
        let mut command = Command::new("/proc/self/exe");
        command.arg0("veil-scene").args([
            OsString::from(RENDERER_ARG),
            self.node.clone().into(),
            self.path.clone().into(),
        ]);
        // NVIDIA's driver otherwise spins on a core while a frame is drawn.
        if std::env::var_os("__GL_YIELD").is_none() {
            command.env("__GL_YIELD", "USLEEP");
        }
        let mut host = Host::start(command, &self.modifiers, |socket| {
            // Dropped at once, and with it the connection, if stopped already.
            let link = Stop(socket);
            self.shared.tell(|state| {
                if !state.stop {
                    state.link = Some(link);
                }
            });
        })?;
        let ids = self.import(&host)?;
        self.shared.tell(|state| state.held = vec![0; ids.len()]);
        host.frame(0, 0.0)?;
        self.show(&host, &ids, 0);
        self.signal.started(Ok(()));
        *started = true;

        let mut shown = 0;
        let mut played = Duration::ZERO;
        let mut last = Instant::now();
        let mut asked = last;
        loop {
            let state = self.shared.state();
            let playing = host.animated && !state.paused;
            let asleep = |state: &mut State| {
                !state.stop && !state.relayout && (!host.animated || state.paused)
            };
            let wake = &self.shared.wake;
            let mut state = if playing {
                // What a frame takes is part of its tick. One that is due and
                // not taken is soon tried again, but not for ever: a hidden
                // output answers no frame callbacks.
                let since = asked.elapsed();
                let rest = match TICK.checked_sub(since) {
                    Some(rest) if !rest.is_zero() => rest,
                    _ if since < TICK * 4 => RETRY,
                    _ => TICK,
                };
                let waited = wake.wait_timeout_while(state, rest, |s| !s.stop && !s.relayout);
                waited.unwrap_or_else(PoisonError::into_inner).0
            } else {
                let waited = wake.wait_while(state, asleep);
                waited.unwrap_or_else(PoisonError::into_inner)
            };
            if state.stop {
                return Ok(());
            }
            let relayout = std::mem::take(&mut state.relayout);
            let free = state.held.iter().position(|&count| count == 0);
            let paused = state.paused;
            drop(state);

            // Time a pause took is not time of the scene.
            let now = Instant::now();
            if playing {
                played += now.duration_since(last);
            }
            last = now;

            match free {
                Some(index) if host.animated && !paused && self.plane.ready() => {
                    asked = now;
                    host.frame(index, played.as_secs_f32())?;
                    self.show(&host, &ids, index);
                    shown = index;
                }
                _ if relayout => self.show(&host, &ids, shown),
                _ => {}
            }
        }
    }

    fn import(&self, host: &Host) -> Result<Vec<DmabufId>, veil_scene::Error> {
        let refused = || veil_scene::Error::Graphics("the compositor refused the buffers".into());
        host.buffers
            .iter()
            .map(|buffer| {
                let frame = DmabufFrame {
                    format: DrmFormat {
                        fourcc: FORMAT,
                        modifier: host.modifier,
                    },
                    size: host.size,
                    planes: vec![DmabufPlane {
                        fd: buffer.fd(),
                        offset: buffer.offset,
                        stride: buffer.stride,
                    }],
                };
                for _ in 0..IMPORT_TRIES {
                    match self.plane.import(&frame) {
                        Imported::Ready(id) => return Ok(id),
                        Imported::NotYet if !self.shared.state().stop => {}
                        Imported::NotYet | Imported::Refused => break,
                    }
                }
                Err(refused())
            })
            .collect()
    }

    /// Puts buffer `index` on the surface, laid out as a video of its size.
    fn show(&self, host: &Host, ids: &[DmabufId], index: usize) {
        let (surface, scale) = {
            let state = self.shared.state();
            (state.surface, state.scale.unwrap_or(SurfaceScale::ONE))
        };
        let (width, height) = host.size;
        let frame = FrameSize {
            width,
            height,
            par: (1, 1),
        };
        let (Some(layout), Some(&id)) = (
            video_layout(self.options.mode, Some(frame), surface, scale),
            ids.get(index),
        ) else {
            return;
        };
        let crop = layout.crop;
        let source = Rect::new(
            crop.left,
            crop.top,
            width.saturating_sub(crop.left.saturating_add(crop.right)),
            height.saturating_sub(crop.top.saturating_add(crop.bottom)),
        );
        // A still picture is never drawn into again.
        let keep: Box<dyn Send> = if host.animated {
            Box::new(Held::new(&self.shared, index))
        } else {
            Box::new(())
        };
        if self
            .plane
            .show_dmabuf(id, keep, None, source, layout.render)
        {
            self.signal.moved();
        }
    }
}

impl WallpaperEngine for SceneEngine {
    fn attach(&mut self, ctx: &mut RenderContext<'_>) -> Result<Attached, VeilError> {
        self.worker = None;
        let plane = ctx.target.video_plane()?;
        match self.start(&plane, ctx) {
            Ok(worker) => {
                self.worker = Some(worker);
                Ok(Attached::Starting)
            }
            Err(e) => {
                plane.close();
                Err(e)
            }
        }
    }

    fn take_over(&mut self, ctx: &mut RenderContext<'_>) -> Result<(), VeilError> {
        if let Some(worker) = &mut self.worker {
            ctx.target.fill(self.options.bg_color)?;
            worker.background_drawn = true;
        }
        Ok(())
    }

    fn resize(&mut self, ctx: &mut RenderContext<'_>) -> Result<(), VeilError> {
        let Some(worker) = &self.worker else {
            return Ok(());
        };
        worker.shared.tell(|state| {
            state.surface = ctx.size;
            state.scale = Some(ctx.scale);
            state.relayout = true;
        });
        if worker.background_drawn {
            ctx.target.fill(self.options.bg_color)?;
        }
        Ok(())
    }

    fn detach(&mut self) {
        self.worker = None;
    }

    fn pause(&mut self) {
        self.paused = true;
        if let Some(worker) = &self.worker {
            worker.shared.tell(|state| state.paused = true);
        }
    }

    fn resume(&mut self) {
        self.paused = false;
        if let Some(worker) = &self.worker {
            worker.shared.tell(|state| state.paused = false);
        }
    }

    fn is_dynamic(&self) -> bool {
        true
    }
}
