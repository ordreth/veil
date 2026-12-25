//! Builders of the file formats, for this crate's tests and veil's.

pub fn u32s(out: &mut Vec<u8>, values: &[u32]) {
    values
        .iter()
        .for_each(|v| out.extend_from_slice(&v.to_le_bytes()));
}

pub fn package(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    let string = |out: &mut Vec<u8>, s: &str| {
        u32s(out, &[s.len() as u32]);
        out.extend_from_slice(s.as_bytes());
    };
    string(&mut out, "PKGV0022");
    u32s(&mut out, &[files.len() as u32]);
    let mut offset = 0;
    for (name, data) in files {
        string(&mut out, name);
        u32s(&mut out, &[offset, data.len() as u32]);
        offset += data.len() as u32;
    }
    files
        .iter()
        .for_each(|(_, data)| out.extend_from_slice(data));
    out
}

/// An RGBA texture of one mip; `frames` of `(seconds, x)` make it animated.
pub fn texture(
    width: u32,
    height: u32,
    lz4: bool,
    pixels: &[u8],
    frames: &[(f32, f32)],
) -> Vec<u8> {
    let mut out = b"TEXV0005\0TEXI0001\0".to_vec();
    // Animated ones here are not smoothed, so a frame does not bleed into the next.
    let gif = if frames.is_empty() { 0 } else { 4 | 1 };
    u32s(&mut out, &[0, gif, width, height, width, height, 0]);
    out.extend_from_slice(b"TEXB0003\0");
    let data = if lz4 {
        lz4_flex::block::compress(pixels)
    } else {
        pixels.to_vec()
    };
    let unpacked = pixels.len() as u32;
    u32s(&mut out, &[1, u32::MAX, 1, width, height, u32::from(lz4)]);
    u32s(&mut out, &[unpacked, data.len() as u32]);
    out.extend(data);
    if !frames.is_empty() {
        out.extend_from_slice(b"TEXS0003\0");
        u32s(&mut out, &[frames.len() as u32, 1, height]);
        for (seconds, x) in frames {
            u32s(&mut out, &[0]);
            let rect = [*seconds, *x, 0.0, 1.0, 0.0, 0.0, height as f32];
            u32s(&mut out, &rect.map(f32::to_bits));
        }
    }
    out
}

/// A texture of one channel, a byte a pixel.
#[allow(dead_code)] // veil's own tests make no masks.
pub fn one_channel(width: u32, height: u32, pixels: &[u8]) -> Vec<u8> {
    let mut out = b"TEXV0005\0TEXI0001\0".to_vec();
    u32s(&mut out, &[9, 2, width, height, width, height, 0]);
    out.extend_from_slice(b"TEXB0003\0");
    let len = pixels.len() as u32;
    u32s(&mut out, &[1, u32::MAX, 1, width, height, 0, len, len]);
    out.extend_from_slice(pixels);
    out
}
