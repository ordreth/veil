//! `scene.json`: which pictures and particles are drawn where, under which
//! effects, and what moves them. Text, scripts and timelines are not read yet;
//! what this leaves out is listed in [`Scene::skipped`].

use std::collections::HashMap;
use std::rc::Rc;

use serde_json::Value;

use crate::effect::{self, Effect};
use crate::particle;
use crate::pkg::Package;
use crate::puppet::{invert, Playing, Puppet, Rig};
use crate::{malformed, mdl, Error};

/// Of animations playing on one puppet; the samples have a tenth of this.
const MOST_PLAYING: usize = 64;

/// Of particles in a scene; the samples' come to a tenth of this.
const MOST_PARTICLES: usize = 100_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Blend {
    Normal,
    Translucent,
    Additive,
}

/// Maps a layer's pixels (x right, y up, from its origin) to the canvas
/// (origin bottom left): `[a, b, c, d, x, y]` for `(a u + c v + x, b u + d v + y)`.
pub type Affine = [f32; 6];

/// Triangles of `[x, y, u, v]`; the texture's top is `v` = 0.
#[derive(Debug, Clone)]
pub struct Mesh {
    pub vertices: Vec<[f32; 4]>,
    pub indices: Vec<u16>,
}

impl Mesh {
    fn rectangle([w, h]: [f32; 2], [x, y]: [f32; 2]) -> Self {
        let (left, right) = (x - w / 2.0, x + w / 2.0);
        let (bottom, top) = (y - h / 2.0, y + h / 2.0);
        Self {
            vertices: vec![
                [left, bottom, 0.0, 1.0],
                [right, bottom, 1.0, 1.0],
                [left, top, 0.0, 0.0],
                [right, top, 1.0, 0.0],
            ],
            indices: vec![0, 1, 2, 2, 1, 3],
        }
    }
}

#[derive(Debug)]
pub struct Layer {
    pub name: String,
    pub transform: Affine,
    pub mesh: Mesh,
    /// The puppet in [`Scene::rigs`] whose bones move the mesh.
    pub rig: Option<usize>,
    /// The bone the layer hangs from, if that moves.
    pub follow: Option<Follow>,
    /// A puppet's mesh picks its parts out of the whole texture; otherwise
    /// `u` and `v` cover the picture (of an animation, its current frame).
    pub atlas: bool,
    /// Multiplies the texture; the last is the opacity.
    pub color: [f32; 4],
    /// A file of the package; `None` is a plain color.
    pub texture: Option<String>,
    pub blend: Blend,
    /// The layer's pixels, for its effects; a puppet's are its texture's.
    pub size: [f32; 2],
    /// What the layer shows is what is under it, for its effects to change.
    pub backdrop: bool,
    /// Applied in this order.
    pub effects: Vec<Effect>,
}

/// What a bone does to an object attached to it.
#[derive(Debug, Clone, Copy)]
pub struct Follow {
    rig: usize,
    bone: usize,
    /// Places the puppet on the canvas, and takes it off again.
    puppet: [Affine; 2],
}

impl Follow {
    /// How the canvas moves from the object's resting place, with `poses` of
    /// each of the scene's rigs.
    pub fn moved(&self, poses: &[Vec<Affine>]) -> Affine {
        let [on, off] = self.puppet;
        let bone = poses.get(self.rig).and_then(|p| p.get(self.bone));
        bone.map_or(UNMOVED, |&bone| compose(on, compose(bone, off)))
    }
}

#[derive(Debug)]
pub struct Scene {
    pub width: u32,
    pub height: u32,
    pub clear: [f32; 3],
    /// Bottom first.
    pub layers: Vec<Layer>,
    /// Bottom first, each over the first `n` layers.
    pub particles: Vec<(usize, particle::System, Option<Follow>)>,
    /// The puppets that move.
    pub rigs: Vec<Rig>,
    pub skipped: Vec<String>,
}

pub fn load(package: &Package) -> Result<Scene, Error> {
    let scene = json(package, "scene.json")?;
    let general = &scene["general"];
    let canvas = &general["orthogonalprojection"];
    let side = |key| {
        canvas[key]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .filter(|n| (1..=16384).contains(n))
    };
    let (Some(width), Some(height)) = (side("width"), side("height")) else {
        return Err(Error::Unsupported("not a 2D scene of a fixed size".into()));
    };
    let clear = vector(&general["clearcolor"]).unwrap_or([0.0; 3]);

    let objects = scene["objects"]
        .as_array()
        .ok_or_else(|| malformed("scene.json has no objects"))?;
    let by_id: HashMap<i64, &Value> = objects
        .iter()
        .filter_map(|o| Some((o["id"].as_i64()?, o)))
        .collect();

    let mut layers = Vec::new();
    let mut particles = Vec::new();
    let mut skipped = Vec::new();
    let mut puppets = Puppets::default();
    let mut room = MOST_PARTICLES;
    for object in objects {
        let name = object["name"].as_str().unwrap_or("unnamed");
        let drawn = match object["particle"].as_str() {
            Some(file) => system(package, file, object, &by_id, &mut puppets, &mut skipped)
                .and_then(|found| {
                    if let Some((found, follow)) = found {
                        room = room
                            .checked_sub(found.most())
                            .ok_or_else(|| Error::Unsupported("too many particles".into()))?;
                        particles.push((layers.len(), found, follow));
                    }
                    Ok(())
                }),
            None => layer(
                package,
                object,
                &by_id,
                [width, height],
                &mut puppets,
                &mut skipped,
            )
            .map(|found| layers.extend(found)),
        };
        if let Err(why) = drawn {
            skipped.push(format!("{name}: {why}"));
        }
    }
    Ok(Scene {
        width,
        height,
        clear,
        layers,
        particles,
        rigs: puppets.rigs,
        skipped,
    })
}

/// The particle system of `object`; `None` if it is hidden.
fn system(
    package: &Package,
    file: &str,
    object: &Value,
    by_id: &HashMap<i64, &Value>,
    puppets: &mut Puppets,
    skipped: &mut Vec<String>,
) -> Result<Option<(particle::System, Option<Follow>)>, Error> {
    let Some(chain) = ancestry(object, by_id)? else {
        return Ok(None);
    };
    let (transform, follow) = puppets.place(package, &chain, skipped)?;
    let instance = &object["instanceoverride"];
    let system = particle::load(package, file, instance, transform, skipped)?;
    Ok(Some((system, follow)))
}

/// Where an object and its parents, nearest first, put its pixels.
fn placed(chain: &[&Value]) -> Affine {
    chain
        .iter()
        .fold(UNMOVED, |inner, o| compose(placement(o), inner))
}

/// The scene's puppets, each read once however many objects need it.
#[derive(Default)]
struct Puppets {
    /// By the object's id: the file, and its rig if it moves.
    read: HashMap<i64, (Rc<Puppet>, Option<usize>)>,
    rigs: Vec<Rig>,
}

impl Puppets {
    /// The puppet that `object` draws from `file`.
    fn of(
        &mut self,
        package: &Package,
        object: &Value,
        file: &str,
        skipped: &mut Vec<String>,
    ) -> Result<(Rc<Puppet>, Option<usize>), Error> {
        let id = object["id"].as_i64();
        if let Some(found) = id.and_then(|id| self.read.get(&id)) {
            return Ok(found.clone());
        }
        let bytes = package
            .read(file)
            .ok_or_else(|| malformed(format!("{file} is not in the package")))?;
        let puppet = Rc::new(mdl::parse(&bytes)?);

        let name = object["name"].as_str().unwrap_or("unnamed");
        let mut layers = Vec::new();
        let asked = object["animationlayers"].as_array().into_iter().flatten();
        for layer in asked.filter(|l| value(&l["visible"]).as_bool() != Some(false)) {
            let wanted = layer["animation"].as_u64();
            let found = puppet.animations.iter().position(|a| Some(a.id) == wanted);
            match found {
                Some(animation) if layers.len() < MOST_PLAYING => layers.push(Playing {
                    animation,
                    rate: number(&layer["rate"]).unwrap_or(1.0),
                    blend: number(&layer["blend"]).unwrap_or(1.0),
                    additive: value(&layer["additive"]).as_bool() == Some(true),
                }),
                Some(_) => skipped.push(format!("{name}: too many animations")),
                None => skipped.push(format!("{name}: an animation that is not in {file}")),
            }
        }
        let rig = (!layers.is_empty()).then(|| {
            if puppet.morphs {
                skipped.push(format!("{name}: mesh shapes"));
            }
            self.rigs.push(Rig {
                puppet: Rc::clone(&puppet),
                layers,
            });
            self.rigs.len() - 1
        });
        if let Some(id) = id {
            self.read.insert(id, (Rc::clone(&puppet), rig));
        }
        Ok((puppet, rig))
    }

    /// Where an object and its parents, nearest first, put its pixels, and the
    /// bone that moves them.
    fn place(
        &mut self,
        package: &Package,
        chain: &[&Value],
        skipped: &mut Vec<String>,
    ) -> Result<(Affine, Option<Follow>), Error> {
        let Some(hung) = chain.iter().position(|o| !o["attachment"].is_null()) else {
            return Ok((placed(chain), None));
        };
        let unsupported = |what: &str| Error::Unsupported(what.into());
        let (below, above) = chain.split_at(hung + 1);
        if above.iter().any(|o| !o["attachment"].is_null()) {
            return Err(unsupported("attached to what is attached itself"));
        }
        let parent = above
            .first()
            .ok_or_else(|| unsupported("attached to nothing"))?;
        let model = parent["image"]
            .as_str()
            .ok_or_else(|| unsupported("attached to what is not a puppet"))?;
        let info = json(package, model)?;
        let file = info["puppet"]
            .as_str()
            .ok_or_else(|| unsupported("attached to what is not a puppet"))?;
        let (puppet, rig) = self.of(package, parent, file, skipped)?;

        let wanted = chain[hung]["attachment"].as_str();
        let point = puppet
            .attachments
            .iter()
            .find(|a| Some(a.name.as_str()) == wanted)
            .ok_or_else(|| unsupported("attached to a point the puppet does not have"))?;
        let bone = puppet.rest().get(point.bone).copied().unwrap_or(UNMOVED);
        let on = placed(above);
        let hook = compose(on, compose(bone, point.local));
        let follow = rig.zip(invert(on)).map(|(rig, off)| Follow {
            rig,
            bone: point.bone,
            puppet: [on, off],
        });
        Ok((compose(hook, placed(below)), follow))
    }
}

pub(crate) const UNMOVED: Affine = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

/// `None` for what is hidden or draws nothing by design.
fn layer(
    package: &Package,
    object: &Value,
    by_id: &HashMap<i64, &Value>,
    canvas: [u32; 2],
    puppets: &mut Puppets,
    skipped: &mut Vec<String>,
) -> Result<Option<Layer>, Error> {
    let unsupported = |what: &str| Err(Error::Unsupported(what.into()));
    let Some(chain) = ancestry(object, by_id)? else {
        return Ok(None);
    };
    let Some(model) = object["image"].as_str() else {
        for kind in ["text", "model"] {
            if !object[kind].is_null() {
                return unsupported(kind);
            }
        }
        return Ok(None);
    };
    if value(&object["colorBlendMode"]).as_i64().unwrap_or(0) != 0 {
        return unsupported("color blend mode");
    }
    let name = object["name"].as_str().unwrap_or("unnamed");
    let asked: Vec<&Value> = object["effects"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|e| value(&e["visible"]).as_bool() != Some(false))
        .collect();

    // The engine's own models, which are not in the package.
    let fullscreen = model == "models/util/fullscreenlayer.json";
    let backdrop = fullscreen || model == "models/util/composelayer.json";
    if backdrop && asked.is_empty() {
        return Ok(None);
    }
    let (info, material) = match model {
        "models/util/composelayer.json"
        | "models/util/fullscreenlayer.json"
        | "models/util/solidlayer.json" => (Value::Null, None),
        _ => {
            let info = json(package, model)?;
            let material = info["material"]
                .as_str()
                .ok_or_else(|| malformed(format!("{model} names no material")))?;
            let material = if info["solidlayer"].as_bool() == Some(true) {
                None
            } else {
                Some(json(package, material)?)
            };
            (info, material)
        }
    };

    let mut texture = None;
    let mut blend = Blend::Translucent;
    if let Some(material) = &material {
        let pass = &material["passes"][0];
        let name = pass["textures"][0]
            .as_str()
            .ok_or_else(|| malformed("a material without a texture"))?;
        let file = format!("materials/{name}.tex");
        if package.read(&file).is_none() {
            return unsupported(&format!("{name} is not in the package"));
        }
        texture = Some(file);
        blend = match pass["blending"].as_str() {
            Some("additive") => Blend::Additive,
            Some("normal") => Blend::Normal,
            _ => Blend::Translucent,
        };
    }

    let mut effects = Vec::new();
    for instance in asked {
        match effect::load(package, instance) {
            Ok(effect) => effects.push(effect),
            // Without its effects a plain layer is often an opaque sheet.
            Err(why) if texture.is_none() => return Err(why),
            Err(why) => {
                let file = instance["file"].as_str().unwrap_or("an effect");
                let effect = file.rsplit('/').nth(1).unwrap_or(file);
                skipped.push(format!("{name}: {effect}: {why}"));
            }
        }
    }

    let size = vector::<2>(value(&object["size"]))
        .or_else(|| {
            let side = |key: &str| info[key].as_f64().map(|n| n as f32);
            Some([side("width")?, side("height")?])
        })
        .ok_or_else(|| Error::Unsupported("a layer of no stated size".into()));
    let canvas = [canvas[0] as f32, canvas[1] as f32];
    let size = if fullscreen { Ok(canvas) } else { size };

    let puppet = info["puppet"].as_str();
    let mut rig = None;
    let mesh = match puppet {
        Some(file) => {
            let (puppet, moves) = puppets.of(package, object, file, skipped)?;
            rig = moves;
            puppet.mesh.clone()
        }
        None if fullscreen => Mesh::rectangle(canvas, [canvas[0] / 2.0, canvas[1] / 2.0]),
        None => {
            // Alignment says which point of the layer sits on its origin.
            let alignment = object["alignment"].as_str().unwrap_or("center");
            let shift = |low, high| {
                if alignment.contains(low) {
                    0.5
                } else if alignment.contains(high) {
                    -0.5
                } else {
                    0.0
                }
            };
            let size = *size
                .as_ref()
                .map_err(|e| Error::Unsupported(e.to_string()))?;
            let offset = [
                shift("left", "right") * size[0],
                shift("bottom", "top") * size[1],
            ];
            Mesh::rectangle(size, offset)
        }
    };
    let (transform, follow) = if fullscreen {
        (UNMOVED, None)
    } else {
        puppets.place(package, &chain, skipped)?
    };

    let mut color = [1.0; 4];
    let tint = vector::<3>(value(&object["color"])).unwrap_or([1.0; 3]);
    let brightness = number(&object["brightness"]).unwrap_or(1.0);
    for (out, channel) in color.iter_mut().zip(tint) {
        *out = channel * brightness;
    }
    color[3] = number(&object["alpha"]).unwrap_or(1.0);

    Ok(Some(Layer {
        name: name.into(),
        transform,
        mesh,
        rig,
        follow,
        atlas: puppet.is_some(),
        color,
        texture,
        blend,
        size: size.unwrap_or(canvas),
        backdrop,
        effects,
    }))
}

/// The object and its parents, nearest first; `None` if any of them is hidden.
fn ancestry<'a>(
    object: &'a Value,
    by_id: &HashMap<i64, &'a Value>,
) -> Result<Option<Vec<&'a Value>>, Error> {
    let mut chain = vec![object];
    let mut current = object;
    loop {
        if value(&current["visible"]).as_bool() == Some(false) {
            return Ok(None);
        }
        let Some(id) = current["parent"].as_i64() else {
            return Ok(Some(chain));
        };
        current = by_id
            .get(&id)
            .ok_or_else(|| malformed("a parent that is not there"))?;
        if chain.len() > by_id.len() {
            return Err(malformed("objects that are their own parents"));
        }
        chain.push(current);
    }
}

/// An object's move, turn and stretch, within its parent.
fn placement(object: &Value) -> Affine {
    let origin = vector::<3>(value(&object["origin"])).unwrap_or([0.0; 3]);
    let angle = vector::<3>(value(&object["angles"])).unwrap_or([0.0; 3])[2];
    let scale = vector::<3>(value(&object["scale"])).unwrap_or([1.0; 3]);
    let (sin, cos) = angle.sin_cos();
    [
        cos * scale[0],
        sin * scale[0],
        -sin * scale[1],
        cos * scale[1],
        origin[0],
        origin[1],
    ]
}

/// `inner`, then `outer`.
pub(crate) fn compose(outer: Affine, inner: Affine) -> Affine {
    let [a, b, c, d, x, y] = outer;
    let turn = |u: f32, v: f32| (a * u + c * v, b * u + d * v);
    let (ia, ib) = turn(inner[0], inner[1]);
    let (ic, id) = turn(inner[2], inner[3]);
    let (ix, iy) = turn(inner[4], inner[5]);
    [ia, ib, ic, id, ix + x, iy + y]
}

/// A setting tied to a user property, a script or a timeline is an object that
/// holds its resting value.
pub(crate) fn value(setting: &Value) -> &Value {
    setting.get("value").unwrap_or(setting)
}

pub(crate) fn number(setting: &Value) -> Option<f32> {
    value(setting).as_f64().map(|n| n as f32)
}

/// Vectors are strings of numbers: `"1920.00000 1080.00000 0.00000"`.
pub(crate) fn vector<const N: usize>(setting: &Value) -> Option<[f32; N]> {
    let mut parts = setting.as_str()?.split_whitespace();
    let mut out = [0.0; N];
    for slot in &mut out {
        *slot = parts.next()?.parse().ok()?;
    }
    Some(out)
}

pub(crate) fn json(package: &Package, name: &str) -> Result<Value, Error> {
    let bytes = package
        .read(name)
        .ok_or_else(|| malformed(format!("{name} is not in the package")))?;
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
    serde_json::from_slice(bytes).map_err(|e| malformed(format!("{name}: {e}")))
}
