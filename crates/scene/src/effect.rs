//! An effect on a layer: an `effect.json` of passes, each a material and its
//! shaders, with the scene's own values, textures and switches over them.

use std::collections::{BTreeMap, HashMap};

use serde_json::Value;

use crate::pkg::Package;
use crate::scene::{json, value};
use crate::shader::{self, Stage, Uniform};
use crate::{malformed, Error};

/// Texture units a pass may read.
pub const SLOTS: u32 = 8;
/// Of passes and of buffers in one effect; the real ones have five at most.
const MOST: usize = 16;

#[derive(Debug, PartialEq, Eq)]
pub enum Slot {
    /// The layer as the effects before this one left it.
    Previous,
    /// One of the effect's own buffers.
    Buffer(usize),
    /// A texture file.
    File(String),
    /// A picture the engine keeps, which this renderer does not.
    Engine,
}

#[derive(Debug)]
pub struct Pass {
    pub vertex: String,
    pub fragment: String,
    /// What `g_Texture<n>` reads.
    pub textures: BTreeMap<u32, Slot>,
    /// By uniform name.
    pub values: HashMap<String, Vec<f32>>,
    /// The uniforms that a script sets, with the scene's name for each.
    pub scripted: HashMap<String, String>,
    /// The buffer it draws into; `None` is the layer itself.
    pub target: Option<usize>,
}

#[derive(Debug)]
pub struct Effect {
    pub name: String,
    /// Its place among the object's effects, hidden ones counted.
    pub index: usize,
    /// Each buffer's size is the layer's divided by this.
    pub scales: Vec<u32>,
    pub passes: Vec<Pass>,
}

/// The effect a layer's `instance` entry, number `index`, asks for.
pub fn load(package: &Package, index: usize, instance: &Value) -> Result<Effect, Error> {
    let file = instance["file"]
        .as_str()
        .ok_or_else(|| malformed("an effect without a file"))?;
    let effect = json(package, file)?;
    let list = |key: &str| effect[key].as_array().map_or(&[][..], Vec::as_slice);
    let (passes, buffers) = (list("passes"), list("fbos"));
    if passes.len() > MOST || buffers.len() > MOST {
        return Err(malformed("an effect of too many passes"));
    }
    let buffer = |name: &str| buffers.iter().position(|b| b["name"] == name);
    let scales = buffers
        .iter()
        .map(|b| {
            let scale = b["scale"].as_u64().unwrap_or(1).clamp(1, 16);
            scale as u32
        })
        .collect();

    let passes = passes
        .iter()
        .enumerate()
        .map(|(number, pass)| {
            if !pass["command"].is_null() {
                return Err(Error::Unsupported("a pass that is a command".into()));
            }
            let material = pass["material"]
                .as_str()
                .ok_or_else(|| malformed("a pass without a material"))?;
            let material = json(package, material)?;
            let target = match pass["target"].as_str() {
                Some(name) => Some(buffer(name).ok_or_else(|| malformed("no such buffer"))?),
                None => None,
            };
            let bound = pass["bind"].as_array().into_iter().flatten().map(|bind| {
                let index = bind["index"].as_u64().and_then(|i| u32::try_from(i).ok());
                let name = bind["name"].as_str();
                let slot = match name {
                    Some("previous") => Some(Slot::Previous),
                    Some(name) => buffer(name).map(Slot::Buffer),
                    None => None,
                };
                index
                    .zip(slot)
                    .ok_or_else(|| Error::Unsupported("a buffer of the engine's".into()))
            });
            let pass = load_pass(
                package,
                &material["passes"][0],
                &instance["passes"][number],
                bound.collect::<Result<_, _>>()?,
            )?;
            Ok(Pass { target, ..pass })
        })
        .collect::<Result<Vec<_>, Error>>()?;

    let name = file.rsplit('/').nth(1).unwrap_or(file).into();
    Ok(Effect {
        name,
        index,
        scales,
        passes,
    })
}

/// One pass: the `material`'s, under what the `instance` of the scene says.
fn load_pass(
    package: &Package,
    material: &Value,
    instance: &Value,
    bound: Vec<(u32, Slot)>,
) -> Result<Pass, Error> {
    let name = material["shader"]
        .as_str()
        .ok_or_else(|| malformed("a material without a shader"))?;
    let header = |name: &str| {
        let bytes = package.read(&format!("shaders/{name}"))?;
        Some(String::from_utf8_lossy(&bytes).into_owned())
    };
    let source = |extension: &str| {
        let file = format!("{name}.{extension}");
        let source = header(&file).ok_or_else(|| {
            Error::Unsupported(format!(
                "{file} is missing (it is in the assets of the program the scene was made for)"
            ))
        })?;
        shader::expand(&source, &header)
    };
    let (vertex, fragment) = (source("vert")?, source("frag")?);
    let uniforms: Vec<Uniform> = [&vertex, &fragment]
        .into_iter()
        .flat_map(|s| shader::uniforms(s))
        .collect();

    // Each of these wins over the ones before it.
    let mut textures = BTreeMap::new();
    let mut given = BTreeMap::new();
    for uniform in &uniforms {
        let Some(slot) = sampler(uniform) else {
            continue;
        };
        if let Some(name) = uniform.note["default"].as_str() {
            // Often behind a switch that is off: an error only if it is read.
            let default = if name.starts_with("_rt_") {
                Slot::Engine
            } else {
                texture(package, name)?
            };
            textures.insert(slot, default);
        }
    }
    for source in [material, instance] {
        let names = source["textures"].as_array().into_iter().flatten();
        for (slot, name) in (0..SLOTS).zip(names) {
            if let Some(name) = name.as_str() {
                given.insert(slot, texture(package, name)?);
            }
        }
    }
    given.extend(bound.into_iter().filter(|(slot, _)| *slot < SLOTS));

    let mut combos: BTreeMap<String, i64> = [&vertex, &fragment]
        .into_iter()
        .flat_map(|s| shader::combos(s))
        .collect();
    for uniform in &uniforms {
        if let (Some(slot), Some(combo)) = (sampler(uniform), uniform.note["combo"].as_str()) {
            combos.insert(combo.into(), i64::from(given.contains_key(&slot)));
        }
    }
    for source in [material, instance] {
        for (name, set) in source["combos"].as_object().into_iter().flatten() {
            if let Some(set) = set.as_i64() {
                combos.insert(name.clone(), set);
            }
        }
    }
    textures.extend(given);
    textures.entry(0).or_insert(Slot::Previous);

    let values = uniforms
        .iter()
        .filter(|u| !u.sampler)
        .filter_map(|u| {
            let key = u.note["material"].as_str()?;
            let set = [instance, material]
                .into_iter()
                .find_map(|s| floats(value(&s["constantshadervalues"][key])));
            Some((u.name.clone(), set.or_else(|| floats(&u.note["default"]))?))
        })
        .collect();

    let scripted = uniforms
        .iter()
        .filter_map(|u| {
            let key = u.note["material"].as_str()?;
            let script = &instance["constantshadervalues"][key]["script"];
            script.is_string().then(|| (u.name.clone(), key.into()))
        })
        .collect();

    Ok(Pass {
        scripted,
        vertex: shader::assemble(&vertex, Stage::Vertex, &combos),
        fragment: shader::assemble(&fragment, Stage::Fragment, &combos),
        textures,
        values,
        target: None,
    })
}

/// The unit of a sampler named `g_Texture<n>`.
fn sampler(uniform: &Uniform) -> Option<u32> {
    let number = uniform.name.strip_prefix("g_Texture")?.parse().ok();
    number.filter(|&n| uniform.sampler && n < SLOTS)
}

fn texture(package: &Package, name: &str) -> Result<Slot, Error> {
    if name.starts_with("_rt_") {
        return Err(Error::Unsupported("another layer as a texture".into()));
    }
    let file = format!("materials/{name}.tex");
    if package.read(&file).is_none() {
        return Err(Error::Unsupported(format!(
            "{name} is in neither the package nor the assets"
        )));
    }
    Ok(Slot::File(file))
}

/// A number, a switch, or numbers in a string: `"1 0.5"`.
fn floats(setting: &Value) -> Option<Vec<f32>> {
    match setting {
        Value::Bool(on) => Some(vec![f32::from(u8::from(*on))]),
        Value::Number(n) => Some(vec![n.as_f64()? as f32]),
        Value::String(s) => s.split_whitespace().map(|n| n.parse().ok()).collect(),
        _ => None,
    }
}
