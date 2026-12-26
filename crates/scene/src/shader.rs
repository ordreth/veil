//! A scene's shaders are GLSL written as if for HLSL: names of its own
//! for some functions, loose number types, and `#if` switches ("combos") and
//! uniform defaults declared in comments. This turns them into GLSL ES.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use crate::{malformed, Error};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Vertex,
    Fragment,
}

/// What a uniform's comment says about it.
#[derive(Debug, PartialEq)]
pub struct Uniform {
    pub name: String,
    pub sampler: bool,
    /// The annotation: `material` is the scene's name for the value, `default`
    /// its value otherwise, `combo` a switch set when a texture is given.
    pub note: Value,
}

/// Includes of includes, at most.
const DEPTH: u32 = 8;
/// Of an expanded shader; the real ones are a tenth of this.
const MAX_SOURCE: usize = 1 << 20;

/// The implicit conversions are the desktop GLSL ones that the shaders count on.
const PREAMBLE: &str = "#version 310 es
#extension GL_EXT_shader_implicit_conversions : enable
precision highp float;
precision highp int;
precision highp sampler2D;
#define sample veil_sample
#define GLSL 1
#define HLSL 0
#define texSample2D texture
#define texSample2DLod textureLod
#define texture2D texture
#define texture2DLod textureLod
#define mul(x, y) ((y) * (x))
#define frac fract
#define lerp mix
#define atan2 atan
#define fmod(x, y) ((x) - (y) * trunc((x) / (y)))
#define ddx dFdx
#define ddy(x) dFdy(-(x))
#define log10(x) (log2(x) * 0.301029995663981)
#define saturate(x) clamp(x, 0.0, 1.0)
#define CAST2(x) vec2(x)
#define CAST3(x) vec3(x)
#define CAST4(x) vec4(x)
#define CAST3X3(x) mat3(x)
";

/// Puts each `#include "name"` in place; `read` returns a header's text.
pub fn expand(source: &str, read: &dyn Fn(&str) -> Option<String>) -> Result<String, Error> {
    fn walk(
        source: &str,
        read: &dyn Fn(&str) -> Option<String>,
        seen: &mut BTreeSet<String>,
        depth: u32,
        out: &mut String,
    ) -> Result<(), Error> {
        for line in source.lines() {
            let trimmed = line.trim_start();
            if let Some(rest) = trimmed.strip_prefix("#include") {
                let name = rest
                    .split('"')
                    .nth(1)
                    .ok_or_else(|| malformed("an include without a name"))?;
                if seen.insert(name.into()) {
                    let header = read(name).ok_or_else(|| {
                        Error::Unsupported(format!(
                            "{name} is missing (it is in the assets of the program the scene was made for)"
                        ))
                    })?;
                    if depth == DEPTH {
                        return Err(malformed("includes nested too deep"));
                    }
                    walk(&header, read, seen, depth + 1, out)?;
                }
            } else if !trimmed.starts_with("#require") && !trimmed.starts_with("#version") {
                out.push_str(line);
                out.push('\n');
            }
            if out.len() > MAX_SOURCE {
                return Err(malformed("a shader that is too large"));
            }
        }
        Ok(())
    }
    let mut out = String::new();
    walk(source, read, &mut BTreeSet::new(), 0, &mut out)?;
    Ok(out)
}

/// The annotated uniforms of an expanded source.
pub fn uniforms(source: &str) -> Vec<Uniform> {
    source
        .lines()
        .filter_map(|line| {
            let (code, note) = line.split_once("//")?;
            let mut words = code.trim().strip_prefix("uniform ")?.split_whitespace();
            let kind = words.next()?;
            let name = words.next()?.split([';', '[']).next()?;
            Some(Uniform {
                name: name.into(),
                sampler: kind.starts_with("sampler"),
                note: serde_json::from_str(note.trim()).ok()?,
            })
        })
        .collect()
}

/// The defaults of the `// [COMBO]` lines.
pub fn combos(source: &str) -> impl Iterator<Item = (String, i64)> + '_ {
    source.lines().filter_map(|line| {
        let note = line.trim().strip_prefix("//")?.trim_start();
        let note: Value = serde_json::from_str(note.strip_prefix("[COMBO]")?.trim()).ok()?;
        let name = note["combo"].as_str()?;
        Some((name.into(), note["default"].as_i64().unwrap_or(0)))
    })
}

fn identifier(word: &str) -> bool {
    word.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && word.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// The complete source of one stage.
pub fn assemble(source: &str, stage: Stage, combos: &BTreeMap<String, i64>) -> String {
    let mut out = String::from(PREAMBLE);
    out.push_str(match stage {
        Stage::Vertex => "#define attribute in\n#define varying out\n",
        Stage::Fragment => {
            "#define varying in\nout vec4 veil_color;\n#define gl_FragColor veil_color\n"
        }
    });

    // An `#if` of a name nothing defines is an error in GLSL ES, and false in
    // the compilers these shaders were written for.
    let mut defined: BTreeSet<&str> = PREAMBLE
        .lines()
        .filter_map(|line| line.strip_prefix("#define ")?.split([' ', '(']).next())
        .collect();
    let mut tested = BTreeSet::new();
    let mut asked = BTreeSet::new();
    for line in source.lines() {
        let line = line.trim_start();
        let Some(directive) = line.strip_prefix('#') else {
            continue;
        };
        let directive = directive.split("//").next().unwrap_or_default().trim();
        let mut words = directive
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .filter(|w| !w.is_empty());
        match words.next() {
            Some("define") => defined.extend(words.next()),
            Some("ifdef" | "ifndef") => asked.extend(words),
            Some("if" | "elif") => {
                while let Some(word) = words.next() {
                    if word == "defined" {
                        asked.extend(words.next());
                    } else if identifier(word) {
                        tested.insert(word);
                    }
                }
            }
            _ => {}
        }
    }
    for (name, value) in combos {
        if identifier(name) && !defined.contains(name.as_str()) {
            out.push_str(&format!("#define {name} {value}\n"));
        }
    }
    for name in tested {
        if !defined.contains(name) && !asked.contains(name) && !combos.contains_key(name) {
            out.push_str(&format!("#define {name} 0\n"));
        }
    }
    // Headers read textures that are only declared after them.
    let mut depth = 0u32;
    let (mut samplers, mut rest) = (String::new(), String::new());
    for line in source.lines() {
        let code = line.trim_start();
        if code.starts_with("#if") {
            depth += 1;
        } else if code.starts_with("#endif") {
            depth = depth.saturating_sub(1);
        }
        let to = if depth == 0 && code.starts_with("uniform sampler") {
            &mut samplers
        } else {
            &mut rest
        };
        to.push_str(line);
        to.push('\n');
    }
    out.push_str(&samplers);
    out.push_str(&rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn includes_are_put_in_once_and_must_exist() {
        let read = |name: &str| (name == "a.h").then(|| "#include \"a.h\"\nfloat a;".into());
        let source = "#include \"a.h\"\n#include \"a.h\"\n#require x\nvoid main() {}";
        let expanded = expand(source, &read).expect("a shader");
        assert_eq!(expanded, "float a;\nvoid main() {}\n");
        assert!(expand("#include \"b.h\"", &read).is_err());
    }

    #[test]
    fn switches_that_nothing_sets_are_off() {
        let source = "#define OWN 1\n#ifdef ASKED\n#endif\n\
                      #if MASK == 1 && OWN || defined(ASKED) || UNSET\n#endif\n";
        let combos = [("MASK".into(), 1), ("OWN".into(), 0), ("no; x".into(), 1)].into();
        let out = assemble(source, Stage::Fragment, &combos);
        assert!(out.contains("#define MASK 1\n") && out.contains("#define UNSET 0\n"));
        assert!(!out.contains("#define OWN 0") && !out.contains("#define ASKED"));
        assert!(!out.contains("no; x"));
    }

    #[test]
    fn samplers_are_declared_before_the_headers_that_read_them() {
        let source = "vec4 f();\nuniform sampler2D g_Texture0; // {}\n\
                      #if A\nuniform sampler2D g_Texture1;\n#endif\n";
        let out = assemble(source, Stage::Vertex, &BTreeMap::new());
        let at = |text: &str| out.find(text).expect("kept");
        assert!(at("g_Texture0") < at("vec4 f()"));
        assert!(at("#if A") < at("g_Texture1"));
    }

    #[test]
    fn annotations_are_read() {
        let source = "uniform float g_Speed; // {\"material\":\"speed\",\"default\":5}\n\
                      // [COMBO] {\"combo\":\"DUAL\",\"default\":1}\n";
        let uniforms = uniforms(source);
        assert_eq!(uniforms[0].name, "g_Speed");
        assert_eq!(uniforms[0].note["default"], 5);
        assert_eq!(combos(source).collect::<Vec<_>>(), [("DUAL".into(), 1)]);
    }
}
