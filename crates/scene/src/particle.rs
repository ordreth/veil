//! Particle systems: what their files say, and where their particles are at a
//! time of the scene. Wallpaper Engine's own behaviour is not documented: the
//! defaults and the motions here follow its presets and the samples' previews.

use std::f32::consts::{PI, TAU};

use serde_json::Value;

use crate::pkg::Package;
use crate::scene::{compose, json, number, value, vector, Affine, Blend};
use crate::{malformed, Error};

/// Of particles in one system, of systems under one object, and of their
/// nesting: the files are not trusted to stop.
const MOST_PARTICLES: f32 = 20_000.0;
const MOST_SYSTEMS: usize = 32;
const DEEPEST: usize = 4;
/// Points of a rope's trail, and ropes in one system.
const MOST_POINTS: usize = 64;
const MOST_ROPES: usize = 500;
/// Of the emitters, initializers and operators of one system.
const MOST_PARTS: usize = 16;
/// The longest step of the motion, and the most of it made up at once.
const STEP: f32 = 1.0 / 30.0;
const LONGEST: f32 = 60.0;

/// `[x, y, u, v, r, g, b, a]`, on the canvas; the texture's top is `v` = 0.
pub type Vertex = [f32; 8];

/// One frame of a sprite sheet: the image it is in, its part of that image
/// (x, y, width, height, from 0 to 1), and its height over its width.
#[derive(Debug, Clone, Copy)]
pub struct Sprite {
    pub image: usize,
    pub region: [f32; 4],
    pub ratio: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Follow {
    /// Emits from its own origin.
    Nowhere,
    /// Emits from each particle of its parent, wherever it goes.
    Particle,
    /// Emits from where each particle of its parent was born.
    Birth,
}

#[derive(Debug, Clone, Copy)]
enum Look {
    Sprite,
    /// Stretched along the way it moves, by its speed.
    Trail {
        length: f32,
        longest: f32,
    },
    /// A ribbon over where it was in the last `seconds`.
    Rope {
        seconds: f32,
    },
}

#[derive(Debug)]
struct Emitter {
    boxed: bool,
    origin: [f32; 2],
    near: [f32; 2],
    far: [f32; 2],
    sign: [f32; 2],
    speed: [f32; 2],
    rate: f32,
    burst: f32,
}

#[derive(Debug, Clone, Copy)]
enum Property {
    Alpha,
    Size,
    Position,
}

#[derive(Debug)]
enum Initializer {
    Lifetime([f32; 2]),
    Size([f32; 2], f32),
    Alpha([f32; 2], f32),
    Color([f32; 3], [f32; 3]),
    Velocity([f32; 3], [f32; 3]),
    Angle([f32; 2]),
    Spin([f32; 2]),
    Stream {
        speed: [f32; 2],
        scale: f32,
        timescale: f32,
        offset: f32,
        phase: f32,
    },
}

#[derive(Debug)]
enum Operator {
    Movement {
        gravity: [f32; 2],
        drag: f32,
    },
    Turning {
        force: f32,
        drag: f32,
    },
    Fade {
        until: f32,
        from: f32,
    },
    /// Of the size or the opacity, between two parts of the life.
    Change {
        of: Property,
        time: [f32; 2],
        value: [f32; 2],
    },
    Recolor {
        time: [f32; 2],
        from: [f32; 3],
        to: [f32; 3],
    },
    Oscillate {
        of: Property,
        frequency: [f32; 2],
        scale: [f32; 2],
        phase: [f32; 2],
        mask: [f32; 2],
    },
    Turbulence {
        speed: [f32; 2],
        scale: f32,
        timescale: f32,
        phase: [f32; 2],
        mask: [f32; 2],
    },
    Attract {
        point: [f32; 2],
        force: f32,
        within: f32,
    },
}

#[derive(Debug)]
pub struct System {
    /// Places the system's pixels on the canvas.
    pub transform: Affine,
    /// A file of the package or of the assets.
    pub texture: String,
    pub blend: Blend,
    /// Multiplies the colors.
    bright: f32,
    most: usize,
    /// How long it has already run when the scene starts.
    start: f32,
    look: Look,
    /// Times the sheet is gone through in a life; `None` keeps one frame.
    cycles: Option<f32>,
    follow: Follow,
    emitters: Vec<Emitter>,
    initializers: Vec<Initializer>,
    operators: Vec<Operator>,
    /// The scene's own factors over what the file says.
    over: Override,
    pub children: Vec<System>,
}

#[derive(Debug, Clone, Copy)]
struct Override {
    alpha: f32,
    count: f32,
    rate: f32,
    size: f32,
    speed: f32,
    lifetime: f32,
    color: [f32; 3],
}

/// The system of `file`, placed by `transform`, under the scene's
/// `instanceoverride`. What it leaves out is added to `skipped`.
pub fn load(
    package: &Package,
    file: &str,
    instance: &Value,
    transform: Affine,
    skipped: &mut Vec<String>,
) -> Result<System, Error> {
    let factor = |key: &str| finite(number(&instance[key]).unwrap_or(1.0)).max(0.0);
    let over = Override {
        alpha: factor("alpha"),
        count: factor("count"),
        rate: factor("rate"),
        size: factor("size"),
        speed: factor("speed"),
        lifetime: factor("lifetime"),
        color: three(&instance["colorn"], [1.0; 3]),
    };
    let mut loader = Loader {
        package,
        instance,
        skipped,
        systems: 0,
    };
    loader.system(file, over, transform, DEEPEST)
}

struct Loader<'a> {
    package: &'a Package,
    instance: &'a Value,
    skipped: &'a mut Vec<String>,
    systems: usize,
}

impl Loader<'_> {
    fn system(
        &mut self,
        file: &str,
        over: Override,
        transform: Affine,
        depth: usize,
    ) -> Result<System, Error> {
        self.systems += 1;
        if self.systems > MOST_SYSTEMS || depth == 0 {
            return Err(Error::Unsupported("too many particle systems".into()));
        }
        let system = json(self.package, file)?;
        let list = |key: &str| system[key].as_array().map_or(&[][..], Vec::as_slice);
        let parts = |key: &str| list(key).iter().take(MOST_PARTS);

        let material = system["material"]
            .as_str()
            .ok_or_else(|| malformed(format!("{file} names no material")))?;
        let material = json(self.package, material)?;
        let pass = &material["passes"][0];
        if pass["combos"]["REFRACT"].as_i64() == Some(1) {
            return Err(Error::Unsupported("particles that refract".into()));
        }
        let name = pass["textures"][0]
            .as_str()
            .ok_or_else(|| malformed("a material without a texture"))?;
        let texture = format!("materials/{name}.tex");
        if self.package.read(&texture).is_none() {
            return Err(Error::Unsupported(format!(
                "{name} is in neither the package nor the assets"
            )));
        }
        let blend = match pass["blending"].as_str() {
            Some("additive") => Blend::Additive,
            _ => Blend::Translucent,
        };
        let bright = &pass["constantshadervalues"]["ui_editor_properties_overbright"];

        let renderer = &system["renderer"][0];
        let look = match renderer["name"].as_str() {
            Some("spritetrail") => Look::Trail {
                length: or(&renderer["length"], 0.05),
                longest: or(&renderer["maxlength"], 10.0),
            },
            Some("ropetrail" | "rope") => Look::Rope {
                seconds: or(&renderer["length"], 1.0).clamp(STEP, 10.0),
            },
            _ => Look::Sprite,
        };
        let cycles = match system["animationmode"].as_str() {
            Some("randomframe") => None,
            _ => Some(or(&system["sequencemultiplier"], 1.0)),
        };

        // Where the system's points pull from. The pointer's are nowhere.
        let point = |number: u64| {
            let points = list("controlpoint");
            let found = points
                .iter()
                .enumerate()
                .find(|(i, p)| p["id"].as_u64().unwrap_or(*i as u64) == number)?
                .1;
            if found["locktopointer"].as_bool() == Some(true)
                || found["flags"].as_u64().unwrap_or(0) & 1 != 0
            {
                return None;
            }
            let moved = &self.instance[format!("controlpoint{number}")];
            Some(two(moved, two(&found["offset"], [0.0; 2])))
        };

        let emitters = parts("emitter").map(|e| emitter(e, over)).collect();
        let mut initializers = Vec::new();
        for item in parts("initializer") {
            match initializer(item) {
                Some(known) => initializers.push(known),
                None => self.leave_out(file, "initializer", item),
            }
        }
        let mut operators = Vec::new();
        for item in parts("operator") {
            let silent = item["audioprocessingmode"].as_i64().unwrap_or(0) != 0;
            if item["name"] == "controlpointattract" {
                if let Some(at) = point(item["controlpoint"].as_u64().unwrap_or(0)) {
                    let origin = two(&item["origin"], [0.0; 2]);
                    operators.push(Operator::Attract {
                        point: [at[0] + origin[0], at[1] + origin[1]],
                        force: or(&item["scale"], 512.0),
                        within: or(&item["threshold"], 512.0),
                    });
                }
                continue;
            }
            match operator(item) {
                Some(known) if !silent => operators.push(known),
                _ => self.leave_out(file, "operator", item),
            }
        }

        let mut children = Vec::new();
        for child in list("children") {
            let Some(name) = child["name"].as_str() else {
                continue;
            };
            let follow = match child["type"].as_str() {
                Some("eventfollow") => Follow::Particle,
                Some("eventspawn") => Follow::Birth,
                None | Some("static") => Follow::Nowhere,
                Some(other) => {
                    self.skipped.push(format!("{file}: child of kind {other}"));
                    continue;
                }
            };
            let [x, y] = two(&child["origin"], [0.0; 2]);
            let scale = two(&child["scale"], [1.0; 2]);
            let within = compose(transform, [1.0, 0.0, 0.0, 1.0, x, y]);
            let over = Override {
                size: over.size * scale[0],
                ..over
            };
            match self.system(name, over, within, depth - 1) {
                Ok(mut system) => {
                    system.follow = follow;
                    if let Some(most) = child["maxcount"].as_f64() {
                        system.most = system.most.min(most.max(0.0) as usize);
                    }
                    children.push(system);
                }
                Err(why) => self.skipped.push(format!("{name}: {why}")),
            }
        }

        let most = (or(&system["maxcount"], 100.0) * over.count).ceil();
        let limit = match look {
            Look::Rope { .. } => MOST_ROPES,
            _ => MOST_PARTICLES as usize,
        };
        Ok(System {
            transform,
            texture,
            blend,
            bright: or(bright, 1.0),
            most: (most.max(0.0) as usize).min(limit),
            start: or(&system["starttime"], 0.0).clamp(0.0, LONGEST),
            look,
            cycles,
            follow: Follow::Nowhere,
            emitters,
            initializers,
            operators,
            over,
            children,
        })
    }

    fn leave_out(&mut self, file: &str, kind: &str, item: &Value) {
        let name = item["name"].as_str().unwrap_or("unnamed");
        self.skipped.push(format!("{file}: {kind} {name}"));
    }
}

fn emitter(e: &Value, over: Override) -> Emitter {
    // One number stands for both sides.
    let reach = |key: &str, default: f32| {
        number(&e[key]).map_or_else(|| two(&e[key], [default; 2]), |n| [finite(n); 2])
    };
    let boxed = e["name"] == "boxrandom";
    let directions = two(&e["directions"], [1.0, 1.0]);
    let mut near = reach("distancemin", 0.0);
    let mut far = reach("distancemax", 256.0);
    for axis in 0..2 {
        near[axis] *= directions[axis];
        far[axis] *= directions[axis];
    }
    Emitter {
        boxed,
        origin: two(&e["origin"], [0.0; 2]),
        near,
        far,
        sign: two(&e["sign"], [0.0; 2]),
        speed: [or(&e["speedmin"], 0.0), or(&e["speedmax"], 0.0)],
        rate: (or(&e["rate"], 5.0) * over.rate).clamp(0.0, MOST_PARTICLES),
        burst: (or(&e["instantaneous"], 0.0) * over.count).clamp(0.0, MOST_PARTICLES),
    }
}

fn initializer(i: &Value) -> Option<Initializer> {
    let range = |low: f32, high: f32| [or(&i["min"], low), or(&i["max"], high)];
    let vectors = |low: [f32; 3], high: [f32; 3]| (three(&i["min"], low), three(&i["max"], high));
    let exponent = or(&i["exponent"], 1.0);
    Some(match i["name"].as_str()? {
        "lifetimerandom" => Initializer::Lifetime(range(0.0, 1.0)),
        "sizerandom" => Initializer::Size(range(0.0, 20.0), exponent),
        "alpharandom" => Initializer::Alpha(range(0.05, 1.0), exponent),
        "colorrandom" => {
            let (low, high) = vectors([0.0; 3], [255.0; 3]);
            Initializer::Color(low.map(|c| c / 255.0), high.map(|c| c / 255.0))
        }
        "velocityrandom" => {
            let (low, high) = vectors([-32.0, -32.0, 0.0], [32.0, 32.0, 0.0]);
            Initializer::Velocity(low, high)
        }
        // Only the turn in the picture's plane shows.
        "rotationrandom" => {
            let (low, high) = vectors([0.0; 3], [0.0, 0.0, TAU]);
            Initializer::Angle([low[2], high[2]])
        }
        "angularvelocityrandom" => {
            let (low, high) = vectors([0.0, 0.0, -5.0], [0.0, 0.0, 5.0]);
            Initializer::Spin([low[2], high[2]])
        }
        "turbulentvelocityrandom" => Initializer::Stream {
            speed: [or(&i["speedmin"], 100.0), or(&i["speedmax"], 250.0)],
            scale: or(&i["scale"], 1.0),
            timescale: or(&i["timescale"], 1.0),
            offset: or(&i["offset"], 0.0),
            phase: or(&i["phasemax"], 0.1),
        },
        _ => return None,
    })
}

fn operator(o: &Value) -> Option<Operator> {
    let pair = |low: &str, high: &str, default: [f32; 2]| {
        [or(&o[low], default[0]), or(&o[high], default[1])]
    };
    let time = || pair("starttime", "endtime", [0.0, 1.0]);
    let oscillate = |of, scale: [f32; 2]| Operator::Oscillate {
        of,
        frequency: pair("frequencymin", "frequencymax", [0.0, 10.0]),
        scale: pair("scalemin", "scalemax", scale),
        phase: pair("phasemin", "phasemax", [0.0, TAU]),
        mask: two(&o["mask"], [1.0, 1.0]),
    };
    let change = |of| Operator::Change {
        of,
        time: time(),
        value: pair("startvalue", "endvalue", [1.0, 0.0]),
    };
    Some(match o["name"].as_str()? {
        "movement" => Operator::Movement {
            gravity: two(&o["gravity"], [0.0; 2]),
            drag: or(&o["drag"], 0.0),
        },
        "angularmovement" => Operator::Turning {
            force: three(&o["force"], [0.0; 3])[2],
            drag: or(&o["drag"], 0.0),
        },
        "alphafade" => Operator::Fade {
            until: or(&o["fadeintime"], 0.5),
            from: or(&o["fadeouttime"], 0.5),
        },
        "sizechange" => change(Property::Size),
        "alphachange" => change(Property::Alpha),
        "colorchange" => Operator::Recolor {
            time: time(),
            from: three(&o["startvalue"], [1.0; 3]),
            to: three(&o["endvalue"], [1.0; 3]),
        },
        "oscillatealpha" => oscillate(Property::Alpha, [0.0, 1.0]),
        "oscillatesize" => oscillate(Property::Size, [0.8, 1.2]),
        "oscillateposition" => oscillate(Property::Position, [0.0, 1.0]),
        "turbulence" => Operator::Turbulence {
            speed: pair("speedmin", "speedmax", [500.0, 1000.0]),
            scale: or(&o["scale"], 0.005),
            timescale: or(&o["timescale"], 1.0),
            phase: pair("phasemin", "phasemax", [0.0, 0.0]),
            mask: two(&o["mask"], [1.0, 1.0]),
        },
        _ => return None,
    })
}

fn finite(n: f32) -> f32 {
    if n.is_finite() {
        n
    } else {
        0.0
    }
}

fn or(setting: &Value, default: f32) -> f32 {
    number(setting).map_or(default, finite)
}

fn three(setting: &Value, default: [f32; 3]) -> [f32; 3] {
    vector::<3>(value(setting)).map_or(default, |v| v.map(finite))
}

fn two(setting: &Value, default: [f32; 2]) -> [f32; 2] {
    vector::<2>(value(setting)).map_or(default, |v| v.map(finite))
}

/// Xorshift: the same scene moves the same way every time.
#[derive(Debug)]
struct Random(u32);

impl Random {
    fn unit(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        (self.0 >> 8) as f32 / (1 << 24) as f32
    }

    fn between(&mut self, [low, high]: [f32; 2]) -> f32 {
        mix(low, high, self.unit())
    }
}

fn mix(from: f32, to: f32, part: f32) -> f32 {
    from + (to - from) * part
}

/// A number from 0 to 1 that stays a particle's own, one for each `salt`.
fn own(seed: u32, salt: u32) -> f32 {
    let mut n = seed ^ salt.wrapping_mul(0x9e37_79b9);
    n = (n ^ (n >> 16)).wrapping_mul(0x7feb_352d);
    n = (n ^ (n >> 15)).wrapping_mul(0x846c_a68b);
    ((n ^ (n >> 16)) >> 8) as f32 / (1 << 24) as f32
}

/// Smooth noise from -1 to 1.
fn noise(x: f32, y: f32) -> f32 {
    let (left, bottom) = (x.floor(), y.floor());
    let smooth = |t: f32| t * t * (3.0 - 2.0 * t);
    let (u, v) = (smooth(x - left), smooth(y - bottom));
    let corner = |dx: i32, dy: i32| {
        let column = (left as i32).wrapping_add(dx) as u32;
        let row = (bottom as i32).wrapping_add(dy) as u32;
        own(column.wrapping_mul(0x1f12_3bb5), row) * 2.0 - 1.0
    };
    let low = mix(corner(0, 0), corner(1, 0), u);
    let high = mix(corner(0, 1), corner(1, 1), u);
    mix(low, high, v)
}

#[derive(Debug)]
struct Particle {
    at: [f32; 2],
    speed: [f32; 2],
    age: f32,
    life: f32,
    size: f32,
    color: [f32; 3],
    alpha: f32,
    angle: f32,
    spin: f32,
    seed: u32,
    /// Where it was, with its age then; only a rope keeps any.
    past: Vec<(f32, [f32; 2])>,
}

/// Where particles come out of, and what each emitter still owes.
#[derive(Debug)]
struct Source {
    /// The parent particle's seed.
    of: u32,
    at: [f32; 2],
    owed: Vec<f32>,
    burst: bool,
}

#[derive(Debug)]
struct State {
    particles: Vec<Particle>,
    sources: Vec<Source>,
    children: Vec<State>,
    random: Random,
}

impl State {
    fn new(system: &System, seed: u32) -> Self {
        let children = (1..).zip(&system.children);
        Self {
            particles: Vec::new(),
            sources: Vec::new(),
            children: children
                .map(|(n, child)| Self::new(child, seed.wrapping_mul(31).wrapping_add(n)))
                .collect(),
            random: Random(seed | 1),
        }
    }

    /// Moves everything `dt` further. `parent` holds the particles to emit
    /// from, of a system that follows them.
    fn step(&mut self, system: &System, time: f32, dt: f32, parent: &[Particle]) {
        self.feed(system, parent);
        self.particles.retain_mut(|p| {
            p.age += dt;
            p.age < p.life
        });
        for particle in &mut self.particles {
            advance(system, particle, time, dt);
        }
        self.emit(system, time, dt);
        for (state, child) in self.children.iter_mut().zip(&system.children) {
            state.step(child, time, dt, &self.particles);
        }
    }

    /// Keeps one source for each place particles come out of.
    fn feed(&mut self, system: &System, parent: &[Particle]) {
        let new = |of, at| Source {
            of,
            at,
            owed: vec![0.0; system.emitters.len()],
            burst: true,
        };
        if system.follow == Follow::Nowhere {
            if self.sources.is_empty() {
                self.sources.push(new(0, [0.0; 2]));
            }
            return;
        }
        let mut old = std::mem::take(&mut self.sources);
        old.sort_unstable_by_key(|s| s.of);
        for particle in parent {
            let source = match old.binary_search_by_key(&particle.seed, |s| s.of) {
                Ok(found) => {
                    let source = &mut old[found];
                    let mut kept = new(source.of, source.at);
                    std::mem::swap(&mut kept.owed, &mut source.owed);
                    kept.burst = source.burst;
                    if system.follow == Follow::Particle {
                        kept.at = particle.at;
                    }
                    kept
                }
                Err(_) => new(particle.seed, particle.at),
            };
            self.sources.push(source);
        }
    }

    fn emit(&mut self, system: &System, time: f32, dt: f32) {
        for source in &mut self.sources {
            for (emitter, owed) in system.emitters.iter().zip(&mut source.owed) {
                *owed += emitter.rate * dt;
                if source.burst {
                    *owed += emitter.burst;
                }
                while *owed >= 1.0 && self.particles.len() < system.most {
                    *owed -= 1.0;
                    let born = spawn(system, emitter, source.at, time, &mut self.random);
                    self.particles.push(born);
                }
                // A full system does not save up for later.
                *owed = owed.fract();
            }
            source.burst = false;
        }
    }
}

fn spawn(
    system: &System,
    emitter: &Emitter,
    from: [f32; 2],
    time: f32,
    random: &mut Random,
) -> Particle {
    let Emitter { near, far, .. } = *emitter;
    let mut offset = if emitter.boxed {
        [0, 1].map(|axis| {
            let side = if random.unit() < 0.5 { -1.0 } else { 1.0 };
            side * random.between([near[axis], far[axis]])
        })
    } else {
        let angle = random.unit() * TAU;
        let reach = random.unit();
        [
            angle.cos() * mix(near[0], far[0], reach),
            angle.sin() * mix(near[1], far[1], reach),
        ]
    };
    for (axis, sign) in offset.iter_mut().zip(emitter.sign) {
        if sign != 0.0 {
            *axis = axis.abs().copysign(sign);
        }
    }
    let outward = random.between(emitter.speed);
    let length = offset[0].hypot(offset[1]).max(f32::EPSILON);
    let mut particle = Particle {
        at: [0, 1].map(|i| from[i] + emitter.origin[i] + offset[i]),
        speed: [0, 1].map(|i| offset[i] / length * outward),
        age: 0.0,
        life: 1.0,
        size: 20.0,
        color: [1.0; 3],
        alpha: 1.0,
        angle: 0.0,
        spin: 0.0,
        // Never 0, which is the origin's source.
        seed: random.0 | 1,
        past: Vec::new(),
    };
    random.unit();
    let p = &mut particle;
    for initializer in &system.initializers {
        match *initializer {
            Initializer::Lifetime(range) => p.life = random.between(range),
            Initializer::Size(range, exponent) => {
                p.size = mix(range[0], range[1], random.unit().powf(exponent));
            }
            Initializer::Alpha(range, exponent) => {
                p.alpha = mix(range[0], range[1], random.unit().powf(exponent));
            }
            Initializer::Color(low, high) => {
                let part = random.unit();
                p.color = [0, 1, 2].map(|i| mix(low[i], high[i], part));
            }
            Initializer::Velocity(low, high) => {
                for axis in 0..2 {
                    p.speed[axis] += random.between([low[axis], high[axis]]);
                }
            }
            Initializer::Angle(range) => p.angle = random.between(range),
            Initializer::Spin(range) => p.spin = random.between(range),
            // A stream that goes up, and wavers with time.
            Initializer::Stream {
                speed,
                scale,
                timescale,
                offset,
                phase,
            } => {
                let along = time * timescale + random.unit() * phase;
                let angle = PI / 2.0 + offset + noise(along, 0.5) * scale * PI;
                let speed = random.between(speed);
                p.speed[0] += angle.cos() * speed;
                p.speed[1] += angle.sin() * speed;
            }
        }
    }
    let over = &system.over;
    p.life = (p.life * over.lifetime).max(0.001);
    p.size *= over.size;
    p.alpha *= over.alpha;
    p.speed = p.speed.map(|s| s * over.speed);
    for (channel, tint) in p.color.iter_mut().zip(over.color) {
        *channel *= tint;
    }
    particle
}

fn advance(system: &System, p: &mut Particle, time: f32, dt: f32) {
    for (salt, operator) in (0..).zip(&system.operators) {
        match *operator {
            Operator::Movement { gravity, drag } => {
                let keep = (1.0 - drag * dt).clamp(0.0, 1.0);
                for (speed, pull) in p.speed.iter_mut().zip(gravity) {
                    *speed = (*speed + pull * dt) * keep;
                }
            }
            Operator::Turning { force, drag } => {
                p.spin = (p.spin + force * dt) * (1.0 - drag * dt).clamp(0.0, 1.0);
            }
            Operator::Turbulence {
                speed,
                scale,
                timescale,
                phase,
                mask,
            } => {
                let strength = mix(speed[0], speed[1], own(p.seed, salt));
                let shift = mix(phase[0], phase[1], own(p.seed, salt + 100)) + time * timescale;
                let (x, y) = (p.at[0] * scale + shift, p.at[1] * scale + shift);
                p.speed[0] += noise(x, y) * strength * mask[0] * dt;
                p.speed[1] += noise(x + 31.7, y + 11.3) * strength * mask[1] * dt;
            }
            Operator::Attract {
                point,
                force,
                within,
            } => {
                let (x, y) = (point[0] - p.at[0], point[1] - p.at[1]);
                let distance = x.hypot(y);
                if distance > f32::EPSILON && distance < within {
                    p.speed[0] += x / distance * force * dt;
                    p.speed[1] += y / distance * force * dt;
                }
            }
            // These change what is seen, not the motion: see `seen`.
            Operator::Fade { .. }
            | Operator::Change { .. }
            | Operator::Recolor { .. }
            | Operator::Oscillate { .. } => {}
        }
    }
    p.at[0] += p.speed[0] * dt;
    p.at[1] += p.speed[1] * dt;
    p.angle += p.spin * dt;
    if let Look::Rope { seconds } = system.look {
        let oldest = p.age - seconds;
        p.past.retain(|&(age, _)| age >= oldest);
        // Spaced so that the points cover all of the trail.
        let spacing = seconds / MOST_POINTS as f32;
        if p.past.last().is_none_or(|&(age, _)| p.age - age >= spacing) {
            p.past.push((p.age, p.at));
        }
    }
}

/// A particle as it shows.
struct Seen {
    at: [f32; 2],
    size: f32,
    color: [f32; 4],
}

fn seen(system: &System, p: &Particle) -> Seen {
    let life = (p.age / p.life).clamp(0.0, 1.0);
    let part = |[start, end]: [f32; 2]| ((life - start) / (end - start).max(1e-4)).clamp(0.0, 1.0);
    let mut at = p.at;
    let mut size = p.size;
    let mut alpha = p.alpha;
    let mut color = p.color;
    for (salt, operator) in (0..).zip(&system.operators) {
        match *operator {
            Operator::Fade { until, from } => {
                if life < until {
                    alpha *= life / until;
                } else if life > from && from < 1.0 {
                    alpha *= (1.0 - life) / (1.0 - from);
                }
            }
            Operator::Change { of, time, value } => {
                let factor = mix(value[0], value[1], part(time));
                match of {
                    Property::Alpha => alpha *= factor,
                    Property::Size => size *= factor,
                    Property::Position => {}
                }
            }
            Operator::Recolor { time, from, to } => {
                let part = part(time);
                for (channel, (from, to)) in color.iter_mut().zip(from.into_iter().zip(to)) {
                    *channel *= mix(from, to, part);
                }
            }
            Operator::Oscillate {
                of,
                frequency,
                scale,
                phase,
                mask,
            } => {
                let frequency = mix(frequency[0], frequency[1], own(p.seed, salt));
                let phase = mix(phase[0], phase[1], own(p.seed, salt + 100));
                let wave = (TAU * frequency * p.age + phase).sin();
                let factor = mix(scale[0], scale[1], wave * 0.5 + 0.5);
                match of {
                    Property::Alpha => alpha *= factor,
                    Property::Size => size *= factor,
                    Property::Position => {
                        let reach = mix(scale[0], scale[1], own(p.seed, salt + 200));
                        at[0] += wave * reach * mask[0];
                        at[1] += wave * reach * mask[1];
                    }
                }
            }
            _ => {}
        }
    }
    let [r, g, b] = color.map(|c| c * system.bright);
    Seen {
        at,
        size,
        color: [r, g, b, alpha.clamp(0.0, 1.0)],
    }
}

impl System {
    /// How many particles it and those under it may hold.
    pub fn most(&self) -> usize {
        self.most + self.children.iter().map(System::most).sum::<usize>()
    }
}

/// A system in motion.
#[derive(Debug)]
pub struct Cloud {
    state: State,
    /// Of the scene, since the system's start before it. An `f32` would stop
    /// counting single steps after some days.
    time: f64,
}

impl Cloud {
    pub fn new(system: &System) -> Self {
        Self {
            state: State::new(system, 0x2545_f491),
            time: 0.0,
        }
    }

    /// Moves it to where it is `seconds` after the scene's start.
    pub fn advance(&mut self, system: &System, seconds: f32) {
        let until = f64::from(seconds.max(0.0)) + f64::from(longest_start(system));
        if until < self.time - 1.0 {
            *self = Self::new(system);
        }
        // After a gap, only its end is worth making up.
        self.time = self.time.max(until - f64::from(LONGEST));
        while until - self.time > 1e-3 {
            let dt = (until - self.time).min(f64::from(STEP));
            self.time += dt;
            let (time, dt) = (self.time as f32, dt as f32);
            self.state.step(system, time, dt, &[]);
        }
    }

    /// Calls `draw` for `system` and each under it, with its triangles for
    /// each image of its texture, all carried by `moved` on the canvas. `sheet`
    /// gives a system's frames.
    pub fn triangles<'a>(
        &self,
        system: &'a System,
        moved: Affine,
        sheet: &impl Fn(&System) -> Vec<Sprite>,
        draw: &mut impl FnMut(&'a System, usize, &[Vertex]),
    ) {
        triangles(&self.state, system, moved, sheet, draw);
    }
}

fn longest_start(system: &System) -> f32 {
    let children = system.children.iter().map(longest_start);
    children.fold(system.start, f32::max)
}

fn triangles<'a>(
    state: &State,
    system: &'a System,
    moved: Affine,
    sheet: &impl Fn(&System) -> Vec<Sprite>,
    draw: &mut impl FnMut(&'a System, usize, &[Vertex]),
) {
    let transform = compose(moved, system.transform);
    let sprites = sheet(system);
    let mut images: Vec<Vec<Vertex>> = Vec::new();
    for p in &state.particles {
        let count = sprites.len();
        let frame = match system.cycles {
            Some(cycles) => (p.age / p.life * cycles * count as f32) as usize,
            None => (own(p.seed, 999) * count as f32) as usize,
        };
        let Some(&sprite) = sprites.get(frame % count.max(1)) else {
            continue;
        };
        if images.len() <= sprite.image {
            images.resize_with(sprite.image + 1, Vec::new);
        }
        quads(system, transform, p, sprite, &mut images[sprite.image]);
    }
    for (image, vertices) in images.iter().enumerate() {
        if !vertices.is_empty() {
            draw(system, image, vertices);
        }
    }
    for (state, child) in state.children.iter().zip(&system.children) {
        triangles(state, child, moved, sheet, draw);
    }
}

/// Adds the triangles of one particle.
fn quads(system: &System, transform: Affine, p: &Particle, sprite: Sprite, out: &mut Vec<Vertex>) {
    let Seen { at, size, color } = seen(system, p);
    if size <= 0.0 || color[3] <= 0.0 {
        return;
    }
    let [a, b, c, d, x, y] = transform;
    let [left, top, width, height] = sprite.region;
    let [red, green, blue, alpha] = color;
    let vertex = |[px, py]: [f32; 2], u: f32, v: f32| {
        [
            a * px + c * py + x,
            b * px + d * py + y,
            left + u * width,
            top + v * height,
            red,
            green,
            blue,
            alpha,
        ]
    };
    // Corners in the order top left, top right, bottom left, bottom right.
    let mut quad = |corners: [[f32; 2]; 4], [from, to]: [f32; 2]| {
        let [tl, tr, bl, br] = corners;
        let (tl, tr) = (vertex(tl, 0.0, from), vertex(tr, 1.0, from));
        let (bl, br) = (vertex(bl, 0.0, to), vertex(br, 1.0, to));
        out.extend([tl, tr, bl, bl, tr, br]);
    };
    // Half a side along `right` and half along `up`, about a center.
    let square = |right: [f32; 2], up: [f32; 2]| {
        [[-1.0, 1.0], [1.0, 1.0], [-1.0, -1.0], [1.0, -1.0]]
            .map(|[h, v]| [0, 1].map(|i| at[i] + h * right[i] + v * up[i]))
    };
    let half = size / 2.0;
    let moving = p.speed[0].hypot(p.speed[1]);
    match system.look {
        Look::Sprite => {
            let (sin, cos) = p.angle.sin_cos();
            let tall = half * sprite.ratio;
            let right = [cos * half, sin * half];
            quad(square(right, [-sin * tall, cos * tall]), [0.0, 1.0]);
        }
        Look::Trail { length, longest } => {
            if moving <= f32::EPSILON {
                return;
            }
            let [dx, dy] = p.speed.map(|s| s / moving);
            let tall = half * sprite.ratio * (moving * length).clamp(0.0, longest.max(0.0));
            let right = [dy * half, -dx * half];
            quad(square(right, [dx * tall, dy * tall]), [0.0, 1.0]);
        }
        Look::Rope { .. } => {
            let points: Vec<[f32; 2]> = p.past.iter().map(|&(_, at)| at).chain([at]).collect();
            let last = (points.len() - 1) as f32;
            for (i, pair) in points.windows(2).enumerate() {
                let (from, to) = (pair[0], pair[1]);
                let (dx, dy) = (to[0] - from[0], to[1] - from[1]);
                let long = dx.hypot(dy);
                if long <= f32::EPSILON {
                    continue;
                }
                let side = [dy / long * half, -dx / long * half];
                let beside = |at: [f32; 2], way: f32| [0, 1].map(|j| at[j] + way * side[j]);
                let corners = [
                    beside(to, -1.0),
                    beside(to, 1.0),
                    beside(from, -1.0),
                    beside(from, 1.0),
                ];
                // The texture's top is the head of the trail.
                let v = |point: usize| 1.0 - point as f32 / last;
                quad(corners, [v(i + 1), v(i)]);
            }
        }
    }
}
