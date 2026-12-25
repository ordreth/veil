//! `.mdl` puppets. The layout was worked out from real scenes (`MDLV0017` to
//! `0023`): a header, the material's name, padding, the vertex format, the
//! vertices and the triangle indices, in newer files more about the mesh, then
//! tagged sections that each say where the next one starts: bones (`MDLS`),
//! attachment points (`MDAT`), animations (`MDLA`), mesh shapes (`MDMP`).
//! Position is at the start of a vertex; its four bones, their weights and the
//! texture coordinate are at its end.

use crate::puppet::{Animation, Attachment, Bone, Key, Mode, Puppet};
use crate::scene::{Affine, Mesh};
use crate::{malformed, Error, Reader};

/// Far more than a puppet has; each is worked out for every frame.
const MOST_BONES: usize = 1024;

pub fn parse(data: &[u8]) -> Result<Puppet, Error> {
    let mut r = Reader::new(data);
    r.tag("MDLV")?;
    r.take(12)?;
    r.text()?;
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
    let raw = r.take(len)?;
    let vertices = raw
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
    let mut puppet = Puppet {
        mesh: Mesh { vertices, indices },
        weights: Vec::new(),
        bones: Vec::new(),
        animations: Vec::new(),
        attachments: Vec::new(),
        morphs: false,
    };

    let Some(skip) = data[r.pos..].windows(4).position(|w| w == b"MDLS") else {
        return Ok(puppet);
    };
    r.pos += skip;
    puppet.bones = bones(&mut r)?;
    puppet.weights = raw
        .chunks_exact(stride)
        .map(|v| {
            let mut weights = [(0, 0.0); 4];
            for (i, (bone, weight)) in weights.iter_mut().enumerate() {
                let word = |from| {
                    Reader {
                        data: v,
                        pos: from + i * 4,
                    }
                    .u32()
                };
                *bone = word(stride - 40)? as usize;
                *weight = f32::from_bits(word(stride - 24)?);
                if *weight != 0.0 && *bone >= puppet.bones.len() {
                    return Err(malformed("a puppet vertex on a bone that is not there"));
                }
            }
            Ok(weights)
        })
        .collect::<Result<Vec<_>, Error>>()?;

    loop {
        match data.get(r.pos..r.pos + 4) {
            Some(b"MDAT") => puppet.attachments = attachments(&mut r, puppet.bones.len())?,
            Some(b"MDLA") => puppet.animations = animations(&mut r)?,
            Some(b"MDMP") => {
                puppet.morphs = true;
                break;
            }
            _ => break,
        }
    }
    Ok(puppet)
}

/// The start of a section: its tag and where it ends, which is further on.
fn section(r: &mut Reader, tag: &str) -> Result<usize, Error> {
    r.tag(tag)?;
    let end = r.u32()? as usize;
    if end < r.pos || end > r.data.len() {
        return Err(malformed("a puppet section that ends outside the file"));
    }
    Ok(end)
}

/// A column-major 4x4 matrix, of which the plane is kept.
fn matrix(r: &mut Reader) -> Result<Affine, Error> {
    let mut m = [0.0; 16];
    for value in &mut m {
        *value = r.f32()?;
    }
    Ok([m[0], m[1], m[4], m[5], m[12], m[13]])
}

fn bones(r: &mut Reader) -> Result<Vec<Bone>, Error> {
    let end = section(r, "MDLS")?;
    let count = r.u32()? as usize;
    if count > MOST_BONES {
        return Err(Error::Unsupported("a puppet of that many bones".into()));
    }
    let mut bones = Vec::with_capacity(count);
    for index in 0..count {
        r.text()?;
        r.u32()?;
        // -1 is none.
        let parent = Some(r.u32()?).filter(|&p| p != u32::MAX);
        let parent = parent.map(|p| p as usize);
        if parent.is_some_and(|p| p >= index) {
            return Err(malformed("a puppet bone before its parent"));
        }
        if r.u32()? != 64 {
            return Err(malformed("a puppet bone without a matrix"));
        }
        let bind = matrix(r)?;
        r.text()?;
        bones.push(Bone { parent, bind });
    }
    r.pos = end;
    Ok(bones)
}

fn attachments(r: &mut Reader, bones: usize) -> Result<Vec<Attachment>, Error> {
    let end = section(r, "MDAT")?;
    let mut attachments = Vec::new();
    for _ in 0..r.u16()? {
        let bone = usize::from(r.u16()?);
        let name = String::from_utf8_lossy(r.text()?).into_owned();
        let local = matrix(r)?;
        if bone >= bones {
            return Err(malformed("an attachment on a bone that is not there"));
        }
        attachments.push(Attachment { name, bone, local });
    }
    r.pos = end;
    Ok(attachments)
}

fn animations(r: &mut Reader) -> Result<Vec<Animation>, Error> {
    let end = section(r, "MDLA")?;
    let count = r.u32()?;
    let mut animations = Vec::new();
    for index in 0..count {
        if index > 0 {
            next_animation(r, end)?;
        }
        let id = u64::from(r.u32()?);
        r.u32()?;
        r.text()?;
        let mode = match r.text()? {
            b"mirror" => Mode::Mirror,
            b"single" => Mode::Single,
            _ => Mode::Loop,
        };
        let fps = r.f32()?;
        let length = r.u32()? as usize;
        r.u32()?;
        let bones = r.u32()? as usize;
        if bones > MOST_BONES {
            return Err(Error::Unsupported("a puppet of that many bones".into()));
        }
        let mut tracks = Vec::with_capacity(bones);
        for _ in 0..bones {
            r.u32()?;
            let size = r.u32()? as usize;
            if size != (length + 1) * 36 {
                return Err(malformed("an animation track of the wrong size"));
            }
            let keys = r.take(size)?.as_chunks::<36>().0.iter().map(|data| {
                let mut from = Reader::new(data);
                let mut key: Key = [0.0; 9];
                for value in &mut key {
                    *value = from.f32()?;
                }
                Ok(key)
            });
            tracks.push(keys.collect::<Result<Vec<_>, Error>>()?);
        }
        animations.push(Animation {
            id,
            mode,
            fps,
            tracks,
        });
    }
    r.pos = end;
    Ok(animations)
}

/// Skips what follows an animation's tracks, whose layout is not known, by
/// looking for the next one's mode: it comes after an id, a zero and a name.
fn next_animation(r: &mut Reader, end: usize) -> Result<(), Error> {
    let rest = r.data.get(r.pos..end).unwrap_or_default();
    let found = (0..rest.len()).find_map(|at| {
        let mode: &[u8] = &rest[at..];
        let modes: [&[u8]; 3] = [b"\0loop\0", b"\0mirror\0", b"\0single\0"];
        if !modes.iter().any(|m| mode.starts_with(m)) {
            return None;
        }
        let name = rest[..at].iter().rposition(|&b| b == 0)? + 1;
        name.checked_sub(8)
            .filter(|_| rest[name - 4..name] == [0; 4])
    });
    r.pos += found.ok_or_else(|| malformed("an animation that is not there"))?;
    Ok(())
}
