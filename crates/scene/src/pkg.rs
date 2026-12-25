//! `scene.pkg`: a version string, a table of (name, offset, length), then the
//! files. Layout as in RePKG (MIT).

use std::collections::HashMap;
use std::ops::Range;

use crate::{malformed, Error, Reader};

pub struct Package {
    data: Vec<u8>,
    files: HashMap<String, Range<usize>>,
}

impl Package {
    pub fn parse(data: Vec<u8>) -> Result<Self, Error> {
        let mut r = Reader::new(&data);
        if !string(&mut r)?.starts_with("PKGV") {
            return Err(malformed("not a scene.pkg"));
        }
        let mut table = Vec::new();
        // No preallocation: the count is not to be believed.
        for _ in 0..r.u32()? {
            table.push((string(&mut r)?, r.u32()? as usize, r.u32()? as usize));
        }
        let base = r.pos;
        let mut files = HashMap::new();
        for (name, offset, len) in table {
            let start = base.checked_add(offset);
            let end = start.and_then(|s| s.checked_add(len));
            match (start, end) {
                (Some(start), Some(end)) if end <= data.len() => files.insert(name, start..end),
                _ => return Err(malformed(format!("{name} is outside the package"))),
            };
        }
        Ok(Self { data, files })
    }

    /// Names are keys of the package only, never paths on disk.
    pub fn get(&self, name: &str) -> Option<&[u8]> {
        self.files.get(name).map(|range| &self.data[range.clone()])
    }
}

fn string(r: &mut Reader<'_>) -> Result<String, Error> {
    let len = r.u32()? as usize;
    Ok(String::from_utf8_lossy(r.take(len)?).into_owned())
}
