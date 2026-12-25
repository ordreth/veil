//! Text layers, drawn into a picture: white, with the letters' coverage as
//! opacity. Fonts are the scene's own, or the system's through fontconfig.

use std::collections::HashSet;
use std::process::Command;

use ab_glyph::{point, Font, FontVec, PxScale, ScaleFont, VariableFont};

use crate::pkg::Package;
use crate::scene::{Object, TextStyle};
use crate::Error;

/// The longest side of a picture of text, in pixels.
const MOST_PIXELS: f32 = 4096.0;
/// A script's next string may be longer than its first: room for it.
const SPARE: f32 = 1.25;
/// Of characters drawn, and of fonts looked up for those the first lacks.
const MOST_CHARACTERS: usize = 2000;
const MOST_FALLBACKS: usize = 4;

/// What one text layer is written with.
pub struct Writer {
    /// The layer's font, then those found for what it lacks.
    fonts: Vec<FontVec>,
    missing: HashSet<char>,
    style: TextStyle,
    pub width: u32,
    pub height: u32,
}

impl Writer {
    /// A writer whose picture has room for `object`'s text.
    pub fn new(package: &Package, style: &TextStyle, object: &Object) -> Result<Self, Error> {
        let font = match style.font.strip_prefix("systemfont_") {
            Some(family) => {
                let generic = match family {
                    "consolas" | "couriernew" => "monospace",
                    _ => "sans-serif",
                };
                system_font(&format!("{family},{generic}"))?
            }
            None => {
                let bytes = package.read(&style.font).ok_or_else(|| {
                    Error::Malformed(format!("{} is not in the package", style.font))
                })?;
                font(bytes.into_owned(), 0)?
            }
        };
        let mut writer = Self {
            fonts: vec![font],
            missing: HashSet::new(),
            style: style.clone(),
            width: 0,
            height: 0,
        };
        let lines = writer.lines(&object.text);
        let (width, height) = writer.extent(&lines, writer.em());
        let padding = 2.0 * style.padding;
        let mut width = (width * SPARE).max(object.size[0]);
        if style.limit_width {
            width = width.min(object.maxwidth.max(1.0));
        }
        let side = |n: f32| (n + padding).ceil().clamp(1.0, MOST_PIXELS) as u32;
        writer.width = side(width);
        writer.height = side(height.max(object.size[1]));
        Ok(writer)
    }

    /// The room around the text, in the picture's pixels.
    pub fn padding(&self) -> f32 {
        self.style.padding
    }

    /// The picture of `object`'s text as RGBA rows from the top.
    pub fn write(&mut self, object: &Object) -> Vec<u8> {
        let (width, height) = (self.width as usize, self.height as usize);
        let mut pixels = [255, 255, 255, 0].repeat(width * height);
        let lines = self.lines(&object.text);
        let padding = self.style.padding;
        let room = [
            (self.width as f32 - 2.0 * padding).max(1.0),
            (self.height as f32 - 2.0 * padding).max(1.0),
        ];
        // Shrunk to fit rather than cut off.
        let mut em = self.em();
        let (wide, tall) = self.extent(&lines, em);
        let room_wide = if self.style.limit_width {
            room[0].min(object.maxwidth.max(1.0))
        } else {
            room[0]
        };
        em *= (room_wide / wide.max(1.0))
            .min(room[1] / tall.max(1.0))
            .min(1.0);
        let (_, tall) = self.extent(&lines, em);

        let (ascent, line_height) = self.heights(em);
        let top = match object.valign.as_str() {
            "top" => padding,
            "bottom" => self.height as f32 - padding - tall,
            _ => (self.height as f32 - tall) / 2.0,
        };
        for (number, line) in lines.iter().enumerate() {
            let wide = self.line_width(line, em);
            let mut x = match object.halign.as_str() {
                "left" => padding,
                "right" => self.width as f32 - padding - wide,
                _ => (self.width as f32 - wide) / 2.0,
            };
            let y = top + ascent + number as f32 * line_height;
            for c in line.chars() {
                let (font, scale) = self.glyph_font(c, em);
                let glyph = font.glyph_id(c).with_scale_and_position(scale, point(x, y));
                x += font.as_scaled(scale).h_advance(glyph.id);
                let Some(outline) = font.outline_glyph(glyph) else {
                    continue;
                };
                let corner = outline.px_bounds().min;
                outline.draw(|dx, dy, coverage| {
                    let column = corner.x as i64 + i64::from(dx);
                    let row = corner.y as i64 + i64::from(dy);
                    let inside =
                        (0..width as i64).contains(&column) && (0..height as i64).contains(&row);
                    if inside {
                        let at = (row as usize * width + column as usize) * 4 + 3;
                        let alpha = (coverage.clamp(0.0, 1.0) * 255.0) as u8;
                        pixels[at] = pixels[at].max(alpha);
                    }
                });
            }
        }
        pixels
    }

    /// Wallpaper Engine's point size is at 300 dots an inch.
    fn em(&self) -> f32 {
        (self.style.pointsize * 300.0 / 72.0).clamp(1.0, 1000.0)
    }

    /// The text's lines, as many as the layer shows.
    fn lines(&mut self, text: &str) -> Vec<String> {
        let text: String = text.chars().take(MOST_CHARACTERS).collect();
        let lines = text.split('\n').take(self.style.max_rows);
        let lines: Vec<String> = lines.map(str::to_owned).collect();
        for c in lines.iter().flat_map(|l| l.chars()) {
            self.look_for(c);
        }
        lines
    }

    /// Finds a font with `c` if none at hand has it.
    fn look_for(&mut self, c: char) {
        let has = |f: &FontVec| f.glyph_id(c).0 != 0;
        if c.is_control() || self.fonts.iter().any(has) || self.fonts.len() > MOST_FALLBACKS {
            return;
        }
        if self.missing.insert(c) {
            let found = system_font(&format!(":charset={:x}", u32::from(c)));
            if let Ok(found) = found {
                if has(&found) {
                    self.fonts.push(found);
                }
            }
        }
    }

    /// The font that has `c`, and its scale for an em of `em` pixels.
    fn glyph_font(&self, c: char, em: f32) -> (&FontVec, PxScale) {
        let found = self.fonts.iter().find(|f| f.glyph_id(c).0 != 0);
        let font = found.unwrap_or(&self.fonts[0]);
        (font, scale(font, em))
    }

    fn line_width(&self, line: &str, em: f32) -> f32 {
        line.chars()
            .map(|c| {
                let (font, scale) = self.glyph_font(c, em);
                font.as_scaled(scale).h_advance(font.glyph_id(c))
            })
            .sum()
    }

    /// The first baseline below the top, and from one baseline to the next.
    fn heights(&self, em: f32) -> (f32, f32) {
        let font = &self.fonts[0];
        let scaled = font.as_scaled(scale(font, em));
        (scaled.ascent(), scaled.height() + scaled.line_gap())
    }

    fn extent(&self, lines: &[String], em: f32) -> (f32, f32) {
        let widths = lines.iter().map(|l| self.line_width(l, em));
        (
            widths.fold(0.0, f32::max),
            self.heights(em).1 * lines.len() as f32,
        )
    }
}

/// `ab_glyph` scales by the height of a line, not by the em.
fn scale(font: &FontVec, em: f32) -> PxScale {
    let units = font.units_per_em().unwrap_or(1000.0);
    PxScale::from(em * font.height_unscaled() / units)
}

fn font(bytes: Vec<u8>, index: u32) -> Result<FontVec, Error> {
    let mut font = FontVec::try_from_vec_and_index(bytes, index)
        .map_err(|_| Error::Unsupported("a font that cannot be read".into()))?;
    // A variable font's default may be its thinnest; others ignore this.
    font.set_variation(b"wght", 400.0);
    Ok(font)
}

/// The system's font that best matches the fontconfig `pattern`.
fn system_font(pattern: &str) -> Result<FontVec, Error> {
    let none = |why: String| Error::Unsupported(format!("no system font (fc-match): {why}"));
    let output = Command::new("fc-match")
        .args(["--format=%{index}\n%{file}", "--", pattern])
        .output()
        .map_err(|e| none(e.to_string()))?;
    let answer = String::from_utf8_lossy(&output.stdout);
    let found = answer
        .split_once('\n')
        .and_then(|(index, file)| Some((index.parse().ok()?, file)));
    let (index, file): (u32, &str) = found.ok_or_else(|| none(format!("nothing for {pattern}")))?;
    // The high bits name an instance of a variable font; the face is below.
    font(
        std::fs::read(file).map_err(|e| none(e.to_string()))?,
        index & 0xffff,
    )
}
