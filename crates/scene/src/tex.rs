//! `.tex` textures. Only the largest mip level is read; the format numbers
//! and the layout are those of RePKG (MIT), checked against real scenes.

use std::io::Cursor;

use image::{ImageReader, Limits};

use crate::{malformed, Error, Reader};

/// Larger than any GPU takes a texture.
const MAX_SIDE: u32 = 16384;
/// Of one texture's pictures together: a small file can unpack to far more.
const MOST_BYTES: usize = 1 << 30;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Rgba8,
    Dxt1,
    Dxt3,
    Dxt5,
    Rg8,
    R8,
}

impl Format {
    fn size(self, width: u32, height: u32) -> usize {
        let (w, h) = (width as usize, height as usize);
        let blocks = w.div_ceil(4) * h.div_ceil(4);
        match self {
            Self::Rgba8 => w * h * 4,
            Self::Dxt1 => blocks * 8,
            Self::Dxt3 | Self::Dxt5 => blocks * 16,
            Self::Rg8 => w * h * 2,
            Self::R8 => w * h,
        }
    }
}

pub struct Image {
    pub width: u32,
    pub height: u32,
    /// Rows from the top.
    pub data: Vec<u8>,
}

/// One frame of an animated (GIF) texture: a rectangle of one of the images.
#[derive(Debug, Clone, Copy)]
pub struct Frame {
    pub image: usize,
    pub seconds: f32,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

pub struct Texture {
    pub format: Format,
    /// The picture's size; the images may be padded beyond it.
    pub width: u32,
    pub height: u32,
    pub nearest: bool,
    /// Whether reading past an edge repeats the edge, not the picture.
    pub clamp: bool,
    pub images: Vec<Image>,
    /// Empty unless the texture is animated.
    pub frames: Vec<Frame>,
}

pub fn parse(data: &[u8]) -> Result<Texture, Error> {
    within(data, MOST_BYTES)
}

fn within(data: &[u8], mut room: usize) -> Result<Texture, Error> {
    let mut r = Reader::new(data);
    r.tag("TEXV")?;
    r.tag("TEXI")?;
    let format = r.u32()?;
    let flags = r.u32()?;
    let (_texture_width, _texture_height) = (r.u32()?, r.u32()?);
    let (width, height) = (r.u32()?, r.u32()?);
    r.u32()?;
    let format = match format {
        0 => Format::Rgba8,
        4 => Format::Dxt5,
        6 => Format::Dxt3,
        7 => Format::Dxt1,
        8 => Format::Rg8,
        9 => Format::R8,
        other => return Err(Error::Unsupported(format!("texture format {other}"))),
    };

    let container = r.tag("TEXB")?;
    if !(1..=4).contains(&container) {
        return Err(Error::Unsupported(format!("texture container {container}")));
    }
    let count = r.u32()?;
    // -1: the mips hold raw pixels; anything else: an image file.
    let encoded = container >= 3 && r.u32()? != u32::MAX;
    if container == 4 && r.u32()? != 0 {
        return Err(Error::Unsupported("video texture".into()));
    }

    let mut images = Vec::new();
    for _ in 0..count {
        let mut largest = None;
        for level in 0..r.u32()? {
            let (w, h) = (r.u32()?, r.u32()?);
            let (lz4, unpacked) = if container >= 2 {
                (r.u32()? != 0, r.u32()? as usize)
            } else {
                (false, 0)
            };
            let len = r.u32()? as usize;
            let bytes = r.take(len)?;
            if level > 0 {
                continue;
            }
            largest = Some(mip(format, encoded, w, h, lz4.then_some(unpacked), bytes)?);
        }
        let image: Image = largest.ok_or_else(|| malformed("a texture image without mips"))?;
        room = room
            .checked_sub(image.data.len())
            .ok_or_else(|| malformed("a texture too large to unpack"))?;
        images.push(image);
    }
    let first = images
        .first()
        .ok_or_else(|| malformed("a texture without images"))?;
    // An encoded image is its own size, whatever the header says.
    let format = if encoded { Format::Rgba8 } else { format };
    let (width, height) = (width.min(first.width), height.min(first.height));

    let mut frames = Vec::new();
    if flags & 4 != 0 {
        let version = r.tag("TEXS")?;
        let count = r.u32()?;
        if version >= 3 {
            r.take(8)?;
        }
        for _ in 0..count {
            let image = r.u32()? as usize;
            let seconds = r.f32()?;
            // Version 1 stores the rectangle as integers.
            let mut rect = [0.0; 6];
            for value in &mut rect {
                *value = if version == 1 {
                    r.u32()? as f32
                } else {
                    r.f32()?
                };
            }
            if image >= images.len() {
                return Err(malformed("a frame of an image that is not there"));
            }
            frames.push(Frame {
                image,
                seconds,
                x: rect[0],
                y: rect[1],
                width: rect[2],
                height: rect[5],
            });
        }
    }

    Ok(Texture {
        format,
        width,
        height,
        nearest: flags & 1 != 0,
        clamp: flags & 2 != 0,
        images,
        frames,
    })
}

fn mip(
    format: Format,
    encoded: bool,
    width: u32,
    height: u32,
    unpacked: Option<usize>,
    bytes: &[u8],
) -> Result<Image, Error> {
    if width == 0 || height == 0 || width > MAX_SIDE || height > MAX_SIDE {
        return Err(malformed(format!("a {width}x{height} texture")));
    }
    // An image file is never much larger than its pixels.
    let largest = Format::Rgba8.size(width, height) + 65536;
    let data = match unpacked {
        Some(size) if size <= largest => lz4_flex::block::decompress(bytes, size)
            .map_err(|e| malformed(format!("texture data: {e}")))?,
        Some(size) => return Err(malformed(format!("{size} bytes for one mip"))),
        None => bytes.to_vec(),
    };
    if encoded {
        return decode(&data);
    }
    if data.len() != format.size(width, height) {
        return Err(malformed("a mip of the wrong size"));
    }
    Ok(Image {
        width,
        height,
        data,
    })
}

fn decode(data: &[u8]) -> Result<Image, Error> {
    let mut reader = ImageReader::new(Cursor::new(data)).with_guessed_format()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    reader.limits(limits);
    let rgba = reader
        .decode()
        .map_err(|e| malformed(format!("embedded image: {e}")))?
        .into_rgba8();
    Ok(Image {
        width: rgba.width(),
        height: rgba.height(),
        data: rgba.into_raw(),
    })
}

#[cfg(test)]
mod tests {
    use super::within;

    #[test]
    fn the_pictures_of_a_texture_share_one_limit() {
        let words = |out: &mut Vec<u8>, values: &[u32]| {
            out.extend(values.iter().flat_map(|v| v.to_le_bytes()));
        };
        let mut texture = b"TEXV0005\0TEXI0001\0".to_vec();
        words(&mut texture, &[0, 0, 1, 1, 1, 1, 0]);
        texture.extend_from_slice(b"TEXB0001\0");
        words(&mut texture, &[2]);
        for _ in 0..2 {
            // One mip of 1x1, four bytes.
            words(&mut texture, &[1, 1, 1, 4, 0]);
        }
        assert!(within(&texture, 8).is_ok());
        assert!(within(&texture, 7).is_err());
    }
}
