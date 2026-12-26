//! `scene.pkg`: a version string, a table of (name, offset, length), then the
//! files. Layout as in RePKG (MIT).

use std::borrow::Cow;
use std::collections::HashMap;
use std::ops::Range;
use std::path::{Component, Path, PathBuf};

use crate::{malformed, Error, Reader};

pub struct Package {
    data: Vec<u8>,
    files: HashMap<String, Range<usize>>,
    assets: Option<PathBuf>,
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
        Ok(Self {
            data,
            files,
            assets: None,
        })
    }

    /// Looks for what the package does not have in `assets`, Wallpaper
    /// Engine's own directory of that name.
    pub fn with_assets(mut self, assets: Option<PathBuf>) -> Self {
        self.assets = assets;
        self
    }

    /// The file `name` of the package, or else of the assets.
    pub fn read(&self, name: &str) -> Option<Cow<'_, [u8]>> {
        if let Some(range) = self.files.get(name) {
            return Some(Cow::Borrowed(&self.data[range.clone()]));
        }
        // The name is from a downloaded file: it stays inside the assets.
        let inside = Path::new(name)
            .components()
            .all(|part| matches!(part, Component::Normal(_)));
        if !inside {
            return None;
        }
        let file = self.assets.as_ref()?.join(name);
        std::fs::read(file).ok().map(Cow::Owned)
    }
}

/// The original program's `assets`: the directory in `VEIL_WE_ASSETS`, or the one
/// of the Steam library `scene` is in, or of the user's own Steam.
pub fn find_assets(scene: &Path) -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("VEIL_WE_ASSETS") {
        return Some(dir.into());
    }
    let scene = scene.canonicalize().ok();
    let library = scene
        .iter()
        .flat_map(|s| s.ancestors())
        .find(|dir| dir.file_name().is_some_and(|n| n == "steamapps"));
    let own =
        std::env::var_os("HOME").map(|home| Path::new(&home).join(".local/share/Steam/steamapps"));
    library
        .map(Path::to_path_buf)
        .into_iter()
        .chain(own)
        .map(|steamapps| steamapps.join("common/wallpaper_engine/assets"))
        .find(|assets| assets.is_dir())
}

fn string(r: &mut Reader<'_>) -> Result<String, Error> {
    let len = r.u32()? as usize;
    Ok(String::from_utf8_lossy(r.take(len)?).into_owned())
}
