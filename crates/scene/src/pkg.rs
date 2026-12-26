//! `scene.pkg`: a version string, a table of (name, offset, length), then the
//! files. Layout as in RePKG (MIT).

use std::borrow::Cow;
use std::collections::HashMap;
use std::ffi::OsString;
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

/// Where the extra files of scenes are: the directory in `VEIL_SCENE_ASSETS`,
/// or else `veil/scene-assets` in the user's data directory, if there is one.
pub fn find_assets() -> Option<PathBuf> {
    assets_from(
        std::env::var_os("VEIL_SCENE_ASSETS"),
        std::env::var_os("XDG_DATA_HOME"),
        std::env::var_os("HOME"),
    )
}

fn assets_from(
    named: Option<OsString>,
    data: Option<OsString>,
    home: Option<OsString>,
) -> Option<PathBuf> {
    if let Some(dir) = named.filter(|dir| !dir.is_empty()) {
        return Some(dir.into());
    }
    // A relative directory is ignored, as the XDG specification says.
    let absolute = |dir: Option<OsString>| dir.map(PathBuf::from).filter(|d| d.is_absolute());
    let data = absolute(data).or_else(|| Some(absolute(home)?.join(".local/share")))?;
    Some(data.join("veil/scene-assets")).filter(|dir| dir.is_dir())
}

fn string(r: &mut Reader<'_>) -> Result<String, Error> {
    let len = r.u32()? as usize;
    Ok(String::from_utf8_lossy(r.take(len)?).into_owned())
}

#[cfg(test)]
mod tests {
    use super::assets_from;

    #[test]
    fn scene_assets_are_named_or_in_the_data_directory() {
        let dir = std::env::temp_dir().join(format!("veil-assets-{}", std::process::id()));
        let assets = dir.join(".local/share/veil/scene-assets");
        std::fs::create_dir_all(&assets).expect("the assets");
        let home = Some(dir.clone().into_os_string());

        let named = assets_from(Some("named".into()), None, home.clone());
        assert_eq!(named, Some("named".into()));
        // An empty or relative value is as if unset.
        let found = assets_from(Some("".into()), Some("relative".into()), home.clone());
        assert_eq!(found, Some(assets));
        let elsewhere = Some(dir.join("data").into_os_string());
        assert_eq!(assets_from(None, elsewhere, home), None);
        std::fs::remove_dir_all(dir).expect("cleared");
    }
}
