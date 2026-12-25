//! Drawing a scene in a process of its own, into dmabufs the caller shows.
//! The child parses the downloaded file and runs the GPU driver on it, so a
//! crash there takes nothing else down. Both ends are here: [`Host`] in the
//! caller, [`serve`] in the child, with a socket as its stdin.
//!
//! Caller: the number of modifiers it can show, then each (`u64`). Child: a
//! header, then each buffer with its file descriptor, or an error. After that
//! the caller sends a buffer's index and a time, and the child answers with the
//! index once the buffer holds that frame.

#![allow(unsafe_code)] // EGL, OpenGL and GBM are C interfaces.

use std::ffi::{c_void, OsString};
use std::io::{IoSlice, IoSliceMut, Read, Write};
use std::mem::MaybeUninit;
use std::net::Shutdown;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Child, Command, ExitCode, Stdio};
use std::time::Duration;

use gbm::{AsRaw, BufferObject, BufferObjectFlags, Device, Format, Modifier};
use glow::HasContext;
use khronos_egl as egl;
use rustix::net::{
    recvmsg, sendmsg, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer,
    SendAncillaryMessage, SendFlags,
};

use crate::pkg::Package;
use crate::render::{graphics, Renderer};
use crate::{malformed, scene, Error};

/// `DRM_FORMAT_XRGB8888`, the format of every buffer.
pub const FORMAT: u32 = 0x3432_5258;
/// Buffers of an animated scene: one on screen, one the compositor may still
/// read, one to draw. A still scene has one.
const BUFFERS: usize = 3;
/// The longest side of a canvas (as `scene::load` accepts).
const MAX_SIDE: u32 = 16384;
const MAX_MODIFIERS: usize = 4096;
const MAX_MESSAGE: usize = 4096;
/// How long the caller waits for an answer: reading a large scene and
/// compiling on a cold driver take seconds; more means the child hangs.
const PATIENCE: Duration = Duration::from_secs(30);

/// A dmabuf of the child's, one plane of [`FORMAT`].
#[derive(Debug)]
pub struct Buffer {
    pub fd: OwnedFd,
    pub offset: u32,
    pub stride: u32,
}

impl Buffer {
    pub fn fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }
}

/// The caller's end: a child that draws one scene. Dropping it kills the child.
#[derive(Debug)]
pub struct Host {
    child: Child,
    socket: UnixStream,
    pub size: (u32, u32),
    /// Whether later frames differ. A still scene's child exits after one.
    pub animated: bool,
    pub modifier: u64,
    pub buffers: Vec<Buffer>,
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Host {
    /// Runs `command`, which must end in [`serve`], and receives its buffers.
    /// `stop` gets a socket that, shut down from another thread, makes this
    /// and later calls return.
    pub fn start(
        mut command: Command,
        modifiers: &[u64],
        stop: impl FnOnce(UnixStream),
    ) -> Result<Self, Error> {
        let (mut socket, theirs) = UnixStream::pair()?;
        socket.set_read_timeout(Some(PATIENCE))?;
        stop(socket.try_clone()?);
        let child = command
            .stdin(Stdio::from(OwnedFd::from(theirs)))
            .stdout(Stdio::null())
            .spawn()?;
        // The command holds the other copy of the child's end: without this a
        // dead child would not end the stream.
        drop(command);
        let mut host = Self {
            child,
            socket: socket.try_clone()?,
            size: (0, 0),
            animated: false,
            modifier: 0,
            buffers: Vec::new(),
        };

        let count = modifiers.len().min(MAX_MODIFIERS);
        let mut hello = (count as u32).to_le_bytes().to_vec();
        hello.extend(modifiers[..count].iter().flat_map(|m| m.to_le_bytes()));
        socket.write_all(&hello)?;

        let mut tag = [0];
        socket.read_exact(&mut tag).map_err(gone)?;
        if tag[0] != 0 {
            let len = read_u32(&mut socket)? as usize;
            let mut message = vec![0; len.min(MAX_MESSAGE)];
            socket.read_exact(&mut message)?;
            return Err(Error::Unsupported(
                String::from_utf8_lossy(&message).into_owned(),
            ));
        }
        let mut flag = [0];
        socket.read_exact(&mut flag)?;
        host.animated = flag[0] != 0;
        host.size = (read_u32(&mut socket)?, read_u32(&mut socket)?);
        let mut modifier = [0; 8];
        socket.read_exact(&mut modifier)?;
        host.modifier = u64::from_le_bytes(modifier);
        let (width, height) = host.size;
        let sides = 1..=MAX_SIDE;
        if !sides.contains(&width)
            || !sides.contains(&height)
            || !modifiers.contains(&host.modifier)
        {
            return Err(malformed("the renderer answered nonsense"));
        }
        for _ in 0..if host.animated { BUFFERS } else { 1 } {
            let buffer = receive(&socket)?;
            if buffer.stride < width * 4 {
                return Err(malformed("the renderer answered nonsense"));
            }
            host.buffers.push(buffer);
        }
        Ok(host)
    }

    /// Draws the scene as it looks at `seconds` into buffer `index`.
    pub fn frame(&mut self, index: usize, seconds: f32) -> Result<(), Error> {
        let mut request = [0; 5];
        request[0] = index as u8;
        request[1..].copy_from_slice(&seconds.to_le_bytes());
        self.socket.write_all(&request).map_err(gone)?;
        let mut done = [0];
        self.socket.read_exact(&mut done).map_err(gone)?;
        // A still scene's child has nothing left to do and is exiting.
        if !self.animated {
            let _ = self.child.wait();
        }
        Ok(())
    }
}

impl Drop for Stop {
    fn drop(&mut self) {
        let _ = self.0.shutdown(Shutdown::Both);
    }
}

/// Ends the conversation with a child when dropped.
#[derive(Debug)]
pub struct Stop(pub UnixStream);

fn gone(error: std::io::Error) -> Error {
    Error::Graphics(format!("the scene renderer stopped answering ({error})"))
}

fn read_u32(socket: &mut UnixStream) -> Result<u32, Error> {
    let mut bytes = [0; 4];
    socket.read_exact(&mut bytes)?;
    Ok(u32::from_le_bytes(bytes))
}

fn receive(socket: &UnixStream) -> Result<Buffer, Error> {
    let mut bytes = [0; 8];
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut control = RecvAncillaryBuffer::new(&mut space);
    let got = recvmsg(
        socket,
        &mut [IoSliceMut::new(&mut bytes)],
        &mut control,
        RecvFlags::CMSG_CLOEXEC,
    )
    .map_err(|e| gone(e.into()))?;
    let fd = control.drain().find_map(|message| match message {
        RecvAncillaryMessage::ScmRights(mut fds) => fds.next(),
        _ => None,
    });
    let (Some(fd), true) = (fd, got.bytes == bytes.len()) else {
        return Err(malformed("the renderer sent no buffer"));
    };
    let [a, b, c, d, e, f, g, h] = bytes;
    Ok(Buffer {
        fd,
        offset: u32::from_le_bytes([a, b, c, d]),
        stride: u32::from_le_bytes([e, f, g, h]),
    })
}

/// The child: `serve(&[render node, scene.pkg])`, talking on stdin.
pub fn serve(args: &[OsString]) -> ExitCode {
    let ([node, package], Ok(socket)) = (args, std::io::stdin().as_fd().try_clone_to_owned())
    else {
        eprintln!("scene renderer: started by veil, not by hand");
        return ExitCode::from(2);
    };
    let mut socket = UnixStream::from(socket);
    match draw_for(&mut socket, Path::new(node), Path::new(package)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            let message = e.to_string();
            let message = &message.as_bytes()[..message.len().min(MAX_MESSAGE)];
            let mut reply = vec![1];
            reply.extend((message.len() as u32).to_le_bytes());
            reply.extend(message);
            // Nobody may be listening any more.
            let _ = socket.write_all(&reply);
            ExitCode::FAILURE
        }
    }
}

fn draw_for(socket: &mut UnixStream, node: &Path, path: &Path) -> Result<(), Error> {
    let count = read_u32(socket)? as usize;
    if count > MAX_MODIFIERS {
        return Err(malformed("too many modifiers"));
    }
    let mut offered = vec![0; count * 8];
    socket.read_exact(&mut offered)?;
    let offered: Vec<u64> = offered
        .as_chunks()
        .0
        .iter()
        .map(|m| u64::from_le_bytes(*m))
        .collect();

    let package = Package::parse(std::fs::read(path)?)?;
    let scene = scene::load(&package)?;
    let file = std::fs::File::options().read(true).write(true).open(node)?;
    let device = Device::new(file)?;
    const PLATFORM_GBM: egl::Enum = 0x31D7;
    // SAFETY: a GBM device is the platform's native display, and `device`
    // lives until the renderer is gone.
    let renderer = unsafe {
        Renderer::on_platform(PLATFORM_GBM, device.as_raw().cast::<c_void>().cast_mut())
    }?;
    let mut skipped = scene.skipped.clone();
    let stage = renderer.prepare(&package, &scene, &mut skipped)?;
    for why in &skipped {
        eprintln!("scene renderer: left out: {why}");
    }
    if !stage.draws_something() {
        return Err(Error::Unsupported(
            "nothing in this scene can be drawn yet".into(),
        ));
    }

    let size = (scene.width, scene.height);
    let animated = stage.animated();
    let modifiers = renderable(&renderer, &device, &offered)?;
    let mut targets = Vec::new();
    for _ in 0..if animated { BUFFERS } else { 1 } {
        targets.push(Target::new(&renderer, &device, size, &modifiers)?);
    }

    let Some(first) = targets.first() else {
        return Err(graphics("no buffer"));
    };
    let mut header = vec![0, u8::from(animated)];
    header.extend(size.0.to_le_bytes());
    header.extend(size.1.to_le_bytes());
    header.extend(u64::from(first.object.modifier()).to_le_bytes());
    socket.write_all(&header)?;
    for target in &targets {
        target.send(socket)?;
    }

    let mut request = [0; 5];
    // The caller going away ends the loop.
    while socket.read_exact(&mut request).is_ok() {
        let [index, seconds @ ..] = request;
        let target = targets
            .get(usize::from(index))
            .ok_or_else(|| malformed("no such buffer"))?;
        let gl = &renderer.gl;
        // SAFETY: the context is current.
        unsafe { gl.bind_framebuffer(glow::FRAMEBUFFER, Some(target.framebuffer)) };
        stage.paint(f32::from_le_bytes(seconds), true)?;
        // The compositor reads the buffer next: the drawing must be over.
        // SAFETY: the context is current.
        unsafe { gl.finish() };
        socket.write_all(&[index])?;
        if !animated {
            break;
        }
    }
    Ok(())
}

/// The modifiers of `offered` that this GPU can draw into with one plane.
fn renderable(
    renderer: &Renderer,
    device: &Device<std::fs::File>,
    offered: &[u64],
) -> Result<Vec<Modifier>, Error> {
    type Query =
        unsafe extern "system" fn(*mut c_void, i32, i32, *mut u64, *mut u32, *mut i32) -> u32;
    let query = renderer
        .lib
        .get_proc_address("eglQueryDmaBufModifiersEXT")
        .ok_or_else(|| graphics("the GPU cannot say which layouts it takes"))?;
    // SAFETY: the address is that of the function of this name, whose type
    // `Query` is (EGL_EXT_image_dma_buf_import_modifiers).
    let query: Query = unsafe { std::mem::transmute::<extern "system" fn(), Query>(query) };
    let (mut modifiers, mut external) = (vec![0u64; 256], vec![0u32; 256]);
    let mut count = 0;
    // SAFETY: both arrays hold the 256 entries that are asked for.
    let answered = unsafe {
        query(
            renderer.display.as_ptr(),
            FORMAT as i32,
            256,
            modifiers.as_mut_ptr(),
            external.as_mut_ptr(),
            &mut count,
        )
    };
    if answered == 0 {
        return Err(graphics("the GPU cannot say which layouts it takes"));
    }
    let drawable = |modifier: u64| {
        // "External only" ones can be sampled, not drawn into.
        let mut known = modifiers.iter().zip(&external).take(count.max(0) as usize);
        known.any(|(m, external)| *m == modifier && *external == 0)
    };
    let usable: Vec<Modifier> = offered
        .iter()
        .copied()
        .filter(|&m| drawable(m))
        .map(Modifier::from)
        .filter(|&m| device.format_modifier_plane_count(Format::Xrgb8888, m) == Some(1))
        .collect();
    if usable.is_empty() {
        return Err(Error::Unsupported(
            "the GPU cannot draw into any layout the compositor takes".into(),
        ));
    }
    Ok(usable)
}

/// A buffer the child draws into.
struct Target {
    object: BufferObject<()>,
    framebuffer: glow::Framebuffer,
}

impl Target {
    fn new(
        renderer: &Renderer,
        device: &Device<std::fs::File>,
        (width, height): (u32, u32),
        modifiers: &[Modifier],
    ) -> Result<Self, Error> {
        let object = device.create_buffer_object_with_modifiers2::<()>(
            width,
            height,
            Format::Xrgb8888,
            modifiers.iter().copied(),
            BufferObjectFlags::RENDERING,
        )?;
        let fd = object.fd().map_err(graphics)?;
        let modifier = u64::from(object.modifier());
        // EGL_EXT_image_dma_buf_import(_modifiers): width, height, fourcc,
        // then the plane's fd, offset, pitch and modifier.
        #[rustfmt::skip]
        let attributes = [
            0x3057, width as egl::Attrib,
            0x3056, height as egl::Attrib,
            0x3271, FORMAT as egl::Attrib,
            0x3272, fd.as_raw_fd() as egl::Attrib,
            0x3273, object.offset(0) as egl::Attrib,
            0x3274, object.stride() as egl::Attrib,
            0x3443, (modifier & 0xffff_ffff) as egl::Attrib,
            0x3444, (modifier >> 32) as egl::Attrib,
            egl::ATTRIB_NONE,
        ];
        const LINUX_DMA_BUF: egl::Enum = 0x3270;
        // SAFETY: this target takes no context and no client buffer.
        let (context, client) = unsafe {
            (
                egl::Context::from_ptr(egl::NO_CONTEXT),
                egl::ClientBuffer::from_ptr(std::ptr::null_mut()),
            )
        };
        let image = renderer
            .lib
            .create_image(
                renderer.display,
                context,
                LINUX_DMA_BUF,
                client,
                &attributes,
            )
            .map_err(graphics)?;
        type Attach = unsafe extern "system" fn(u32, *const c_void);
        let attach = renderer
            .lib
            .get_proc_address("glEGLImageTargetTexture2DOES")
            .ok_or_else(|| graphics("no GL_OES_EGL_image"))?;
        // SAFETY: the address is that of the function of this name.
        let attach: Attach = unsafe { std::mem::transmute::<extern "system" fn(), Attach>(attach) };
        let gl = &renderer.gl;
        // SAFETY: the context is current, and the image is a live one.
        let framebuffer = unsafe {
            let texture = gl.create_texture().map_err(graphics)?;
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            attach(glow::TEXTURE_2D, image.as_ptr());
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
                return Err(graphics("the GPU cannot draw into the buffer"));
            }
            framebuffer
        };
        Ok(Self {
            object,
            framebuffer,
        })
    }

    fn send(&self, socket: &UnixStream) -> Result<(), Error> {
        let fd = self.object.fd().map_err(graphics)?;
        let mut bytes = [0; 8];
        bytes[..4].copy_from_slice(&self.object.offset(0).to_le_bytes());
        bytes[4..].copy_from_slice(&self.object.stride().to_le_bytes());
        let fds = [fd.as_fd()];
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
        let mut control = SendAncillaryBuffer::new(&mut space);
        if !control.push(SendAncillaryMessage::ScmRights(&fds)) {
            return Err(graphics("no room for a file descriptor"));
        }
        sendmsg(
            socket,
            &[IoSlice::new(&bytes)],
            &mut control,
            SendFlags::empty(),
        )
        .map_err(std::io::Error::from)?;
        Ok(())
    }
}
