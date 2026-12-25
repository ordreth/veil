//! `.mdl` puppets, of which only the mesh in its rest pose is read. The layout
//! was worked out from real scenes (`MDLV0017` to `0023`): a header, the
//! material's name, padding, then the vertex format, the vertices and the
//! triangle indices. Position is at the start of a vertex, the texture
//! coordinate at its end.

use crate::scene::Mesh;
use crate::{malformed, Error, Reader};

pub fn parse(data: &[u8]) -> Result<Mesh, Error> {
    let mut r = Reader::new(data);
    r.tag("MDLV")?;
    r.take(12)?;
    while r.take(1)?[0] != 0 {}
    // Zero words, and in some files a flag, come before the vertex format.
    let mut stride = None;
    for _ in 0..16 {
        stride = match r.u32()? {
            0x0180_000f => Some(80),
            0x0181_000e => Some(84),
            _ => continue,
        };
        break;
    }
    let stride = stride.ok_or_else(|| Error::Unsupported("this puppet's vertex format".into()))?;

    let len = r.u32()? as usize;
    if !len.is_multiple_of(stride) {
        return Err(malformed("puppet vertices of the wrong size"));
    }
    let vertices = r
        .take(len)?
        .chunks_exact(stride)
        .map(|v| {
            let at = |i| Reader { data: v, pos: i }.f32();
            Ok([at(0)?, at(4)?, at(stride - 8)?, at(stride - 4)?])
        })
        .collect::<Result<Vec<_>, Error>>()?;

    let len = r.u32()? as usize;
    let indices: Vec<u16> = r
        .take(len)?
        .as_chunks::<2>()
        .0
        .iter()
        .map(|i| u16::from_le_bytes(*i))
        .collect();
    if !len.is_multiple_of(6) || indices.iter().any(|&i| usize::from(i) >= vertices.len()) {
        return Err(malformed("puppet triangles that point outside it"));
    }
    Ok(Mesh { vertices, indices })
}
