//! Wallpaper Engine 2D scenes: the file formats, what a scene draws, and a
//! renderer for it. Every input is a downloaded file and is not trusted.

pub mod effect;
#[cfg(feature = "screen")]
pub mod link;
pub mod mdl;
pub mod particle;
pub mod pkg;
pub mod puppet;
pub mod render;
pub mod scene;
pub mod script;
mod shader;
pub mod tex;
mod text;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A file that does not have the layout it should.
    #[error("{0}")]
    Malformed(String),
    /// A well formed scene that this renderer cannot draw.
    #[error("unsupported: {0}")]
    Unsupported(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("graphics: {0}")]
    Graphics(String),
}

fn malformed(what: impl Into<String>) -> Error {
    Error::Malformed(what.into())
}

/// A cursor over the little-endian binary formats.
struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], Error> {
        let bytes = self
            .pos
            .checked_add(len)
            .and_then(|end| self.data.get(self.pos..end))
            .ok_or_else(|| malformed("the file ends too soon"))?;
        self.pos += len;
        Ok(bytes)
    }

    fn u32(&mut self) -> Result<u32, Error> {
        let mut bytes = [0; 4];
        bytes.copy_from_slice(self.take(4)?);
        Ok(u32::from_le_bytes(bytes))
    }

    fn u16(&mut self) -> Result<u16, Error> {
        let mut bytes = [0; 2];
        bytes.copy_from_slice(self.take(2)?);
        Ok(u16::from_le_bytes(bytes))
    }

    /// A NUL-terminated string.
    fn text(&mut self) -> Result<&'a [u8], Error> {
        let rest = self.data.get(self.pos..).unwrap_or_default();
        let len = rest.iter().position(|&b| b == 0).unwrap_or(rest.len());
        let text = self.take(len + 1)?;
        Ok(&text[..len])
    }

    fn f32(&mut self) -> Result<f32, Error> {
        Ok(f32::from_bits(self.u32()?))
    }

    /// A NUL-terminated tag such as `TEXB0003`.
    fn tag(&mut self, prefix: &str) -> Result<u32, Error> {
        let bytes = self.take(9)?;
        std::str::from_utf8(&bytes[..8])
            .ok()
            .and_then(|t| t.strip_prefix(prefix))
            .and_then(|version| version.parse().ok())
            .ok_or_else(|| malformed(format!("no {prefix} tag")))
    }
}
