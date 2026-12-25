//! `scene.json`: which pictures, texts and particles are drawn where, under
//! which effects, and what moves them. Timelines are not read yet; what this
//! leaves out is listed in [`Scene::skipped`].

use std::collections::HashMap;
use std::rc::Rc;

use serde_json::Value;

use crate::effect::{self, Effect};
use crate::particle;
use crate::pkg::Package;
use crate::puppet::{invert, Playing, Puppet, Rig};
use crate::script::{Source, Target};
use crate::{malformed, mdl, Error};

/// Of animations playing on one puppet; the samples have a tenth of this.
const MOST_PLAYING: usize = 64;

/// Of particles in a scene; the samples' come to a tenth of this.
const MOST_PARTICLES: usize = 100_000;

/// Of scripts in a scene, and the length of one; the samples have 61 and 10k.
const MOST_SCRIPTS: usize = 256;
const MOST_CODE: usize = 64 << 10;

/// The properties of an object that a script may give the value of.
const SCRIPTED: [&str; 8] = [
    "origin", "scale", "angles", "visible", "color", "alpha", "text", "maxwidth",
];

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
    pub(crate) fn rectangle([w, h]: [f32; 2], [x, y]: [f32; 2]) -> Self {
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

/// What of an object a script may change.
#[derive(Debug, Clone)]
pub struct Object {
    pub name: String,
    pub parent: Option<usize>,
    pub origin: [f32; 3],
    pub scale: [f32; 3],
    /// In radians.
    pub angles: [f32; 3],
    pub visible: bool,
    pub color: [f32; 3],
    pub alpha: f32,
    pub size: [f32; 2],
    pub text: String,
    pub maxwidth: f32,
    /// `left`, `right` or `center`; `top`, `bottom` or `center`.
    pub halign: String,
    pub valign: String,
}

impl Object {
    fn read(object: &Value) -> Self {
        let three = |key: &str, or: f32| vector::<3>(value(&object[key])).unwrap_or([or; 3]);
        let word = |key: &str| value(&object[key]).as_str().unwrap_or_default().into();
        Self {
            name: object["name"].as_str().unwrap_or("unnamed").into(),
            parent: None,
            origin: three("origin", 0.0),
            scale: three("scale", 1.0),
            angles: three("angles", 0.0),
            visible: value(&object["visible"]).as_bool() != Some(false),
            color: three("color", 1.0),
            alpha: number(&object["alpha"]).unwrap_or(1.0),
            size: vector(value(&object["size"])).unwrap_or([0.0; 2]),
            text: word("text"),
            maxwidth: number(&object["maxwidth"]).unwrap_or(0.0),
            halign: word("horizontalalign"),
            valign: word("verticalalign"),
        }
    }

    /// The object's move, turn and stretch, within its parent.
    pub fn placement(&self) -> Affine {
        let (sin, cos) = self.angles[2].sin_cos();
        let [x, y, _] = self.scale;
        [
            cos * x,
            sin * x,
            -sin * y,
            cos * y,
            self.origin[0],
            self.origin[1],
        ]
    }

    /// What scripts are told of it; they count angles in degrees.
    pub(crate) fn for_scripts(&self) -> Value {
        serde_json::json!({
            "name": self.name, "parent": self.parent, "origin": self.origin,
            "scale": self.scale, "angles": self.angles.map(f32::to_degrees),
            "visible": self.visible, "color": self.color, "alpha": self.alpha,
            "size": self.size, "text": self.text, "maxwidth": self.maxwidth,
            "horizontalalign": self.halign, "verticalalign": self.valign,
        })
    }

    /// Takes what scripts made of it.
    pub(crate) fn update(&mut self, state: &Value) {
        let three = |key: &str, into: &mut [f32; 3]| {
            for (slot, axis) in into.iter_mut().zip(["x", "y", "z"]) {
                if let Some(n) = state[key][axis].as_f64() {
                    *slot = n as f32;
                }
            }
        };
        three("origin", &mut self.origin);
        three("scale", &mut self.scale);
        three("color", &mut self.color);
        let mut degrees = self.angles.map(f32::to_degrees);
        three("angles", &mut degrees);
        self.angles = degrees.map(f32::to_radians);
        let number = |key: &str, into: &mut f32| {
            if let Some(n) = state[key].as_f64() {
                *into = n as f32;
            }
        };
        number("alpha", &mut self.alpha);
        number("maxwidth", &mut self.maxwidth);
        let word = |key: &str, into: &mut String| {
            if let Some(s) = state[key].as_str() {
                *into = s.into();
            }
        };
        word("text", &mut self.text);
        word("horizontalalign", &mut self.halign);
        word("verticalalign", &mut self.valign);
        if let Some(visible) = state["visible"].as_bool() {
            self.visible = visible;
        }
    }
}

/// How a text layer is written; what it says is its [`Object`]'s.
#[derive(Debug, Clone)]
pub struct TextStyle {
    /// A file of the package, or `systemfont_<family>`.
    pub font: String,
    pub pointsize: f32,
    /// Around the text, for its effects.
    pub padding: f32,
    pub max_rows: usize,
    pub limit_width: bool,
}

#[derive(Debug)]
pub struct Layer {
    pub name: String,
    /// The object and its parents, nearest first, in [`Scene::objects`].
    pub chain: Vec<usize>,
    /// Placed by a puppet's bone or by the canvas: scripts do not move it.
    pub fixed: bool,
    pub brightness: f32,
    /// What it says, if it is text; `mesh` and `size` are then not used.
    pub text: Option<TextStyle>,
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
    /// In `scene.json`'s order.
    pub objects: Vec<Object>,
    pub scripts: Vec<Source>,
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
    let index: HashMap<i64, usize> = (0..)
        .zip(objects)
        .filter_map(|(i, o)| Some((o["id"].as_i64()?, i)))
        .collect();
    let states = objects
        .iter()
        .map(|o| Object {
            parent: o["parent"].as_i64().and_then(|id| index.get(&id).copied()),
            ..Object::read(o)
        })
        .collect();

    let mut layers = Vec::new();
    let mut particles = Vec::new();
    let mut skipped = Vec::new();
    let mut puppets = Puppets::default();
    let mut room = MOST_PARTICLES;
    let mut scripts = Vec::new();
    for (number, object) in objects.iter().enumerate() {
        read_scripts(number, object, &mut scripts, &mut skipped);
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
            .map(|found| {
                layers.extend(found.map(|mut layer| {
                    // The ancestry of a drawn layer is sound: it was walked.
                    let mut chain = vec![number];
                    while let Some(&parent) = chain.last().and_then(|&i| {
                        let id = objects[i]["parent"].as_i64()?;
                        index.get(&id)
                    }) {
                        chain.push(parent);
                    }
                    layer.chain = chain;
                    layer
                }));
            }),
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
        objects: states,
        scripts,
        skipped,
    })
}

/// The scripts of `object`, number `number` of the scene.
fn read_scripts(number: usize, object: &Value, into: &mut Vec<Source>, skipped: &mut Vec<String>) {
    let name = object["name"].as_str().unwrap_or("unnamed");
    let mut add = |target: Target, setting: &Value| {
        let Some(code) = setting["script"].as_str() else {
            return;
        };
        if into.len() >= MOST_SCRIPTS || code.len() > MOST_CODE {
            skipped.push(format!("{name}: too many or too long scripts"));
            return;
        }
        let chosen = setting["scriptproperties"]
            .as_object()
            .into_iter()
            .flatten();
        let properties = chosen.map(|(k, v)| (k.clone(), value(v).clone()));
        into.push(Source {
            object: number,
            target,
            code: code.into(),
            properties: Value::Object(properties.collect()),
            value: value(setting).clone(),
        });
    };
    if object["particle"].is_string() {
        let instance = object["instanceoverride"].as_object();
        let scripted = instance.into_iter().flatten().map(|(_, v)| v);
        let own = SCRIPTED.iter().map(|&key| &object[key]);
        if own.chain(scripted).any(|v| v["script"].is_string()) {
            skipped.push(format!("{name}: scripts on particles"));
        }
        return;
    }
    for key in SCRIPTED {
        add(Target::Property(key), &object[key]);
    }
    for (effect, instance) in object["effects"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        let passes = instance["passes"].as_array().into_iter().flatten();
        for (pass, settings) in passes.enumerate() {
            let constants = settings["constantshadervalues"].as_object();
            for (key, setting) in constants.into_iter().flatten() {
                let key = key.clone();
                add(Target::Constant { effect, pass, key }, setting);
            }
        }
    }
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
    if chain.iter().any(|o| hidden(o)) {
        return Ok(None);
    }
    let (transform, follow) = puppets.place(package, &chain, skipped)?;
    let instance = &object["instanceoverride"];
    let system = particle::load(package, file, instance, transform, skipped)?;
    Ok(Some((system, follow)))
}

/// Where an object and its parents, nearest first, put its pixels.
fn placed(chain: &[&Value]) -> Affine {
    chain.iter().fold(UNMOVED, |inner, o| {
        compose(Object::read(o).placement(), inner)
    })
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
    let text = !object["text"].is_null();
    let model = match object["image"].as_str() {
        Some(model) => model,
        // Like a solid layer, with the letters' shape for its picture.
        None if text => "models/util/solidlayer.json",
        None if object["model"].is_null() => return Ok(None),
        None => return unsupported("model"),
    };
    if value(&object["colorBlendMode"]).as_i64().unwrap_or(0) != 0 {
        return unsupported("color blend mode");
    }
    let name = object["name"].as_str().unwrap_or("unnamed");
    let asked: Vec<(usize, &Value)> = object["effects"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .filter(|(_, e)| value(&e["visible"]).as_bool() != Some(false))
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
    for (index, instance) in asked {
        match effect::load(package, index, instance) {
            Ok(effect) => effects.push(effect),
            // Without its effects a plain layer is often an opaque sheet.
            Err(why) if texture.is_none() && !text => return Err(why),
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

    let text = text.then(|| TextStyle {
        font: object["font"].as_str().unwrap_or("systemfont_arial").into(),
        pointsize: number(&object["pointsize"]).unwrap_or(32.0),
        padding: number(&object["padding"]).unwrap_or(0.0).clamp(0.0, 512.0),
        max_rows: match object["limitrows"].as_bool() {
            Some(true) => object["maxrows"].as_u64().unwrap_or(1).clamp(1, 100) as usize,
            _ => 100,
        },
        limit_width: object["limitwidth"].as_bool() == Some(true),
    });

    let mut color = [1.0; 4];
    let tint = vector::<3>(value(&object["color"])).unwrap_or([1.0; 3]);
    let brightness = number(&object["brightness"]).unwrap_or(1.0);
    for (out, channel) in color.iter_mut().zip(tint) {
        *out = channel * brightness;
    }
    color[3] = number(&object["alpha"]).unwrap_or(1.0);

    let fixed = fullscreen || chain.iter().any(|o| !o["attachment"].is_null());
    Ok(Some(Layer {
        name: name.into(),
        chain: Vec::new(),
        fixed,
        brightness,
        text,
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

/// Hidden as the scene has it.
fn hidden(object: &Value) -> bool {
    value(&object["visible"]).as_bool() == Some(false)
}

/// The object and its parents, nearest first; `None` if any of them is hidden
/// with no script that could show it.
fn ancestry<'a>(
    object: &'a Value,
    by_id: &HashMap<i64, &'a Value>,
) -> Result<Option<Vec<&'a Value>>, Error> {
    let mut chain = vec![object];
    let mut current = object;
    loop {
        if hidden(current) && !current["visible"]["script"].is_string() {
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
