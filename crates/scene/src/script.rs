//! SceneScript: the scene's JavaScript, run by QuickJS. The code is from a
//! downloaded file, so the engine is given no file or network access and has
//! limits on its memory, its stack and the time it may take.

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use rquickjs::{CatchResultExt, Context, Ctx, Function, Module, Object as JsObject, Runtime};
use serde_json::{json, Value};

use crate::scene::{Object, Scene};
use crate::Error;

const PRELUDE: &str = include_str!("scenescript.js");
/// `import * as WEMath from 'WEMath'`.
const WEMATH: &str = "
export const mix = (a, b, t) => a + (b - a) * t;
export const clamp = (v, low, high) => Math.min(Math.max(v, low), high);
export const smoothStep = (low, high, v) => {
    const t = clamp((v - low) / (high - low), 0, 1);
    return t * t * (3 - 2 * t);
};
export const deg2rad = Math.PI / 180;
export const rad2deg = 180 / Math.PI;
";

const MEMORY: usize = 64 << 20;
const STACK: usize = 512 << 10;
/// What reading and starting all the scripts may take, and a step of them.
const LOAD_TIME: Duration = Duration::from_secs(3);
const STEP_TIME: Duration = Duration::from_millis(200);
/// Between two steps when a time far ahead is asked for, and the most of them.
const STEP: f32 = 1.0 / 30.0;
const MOST_STEPS: u32 = 300;
/// Of failures told: a script can make a new one every frame, for days.
const MOST_REPORTS: usize = 32;

/// What a script gives the value of.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Target {
    /// A property of its object, such as `origin`.
    Property(&'static str),
    /// A constant of a shader: the object's effect and pass, and its name.
    Constant {
        effect: usize,
        pass: usize,
        key: String,
    },
}

#[derive(Debug, Clone)]
pub struct Source {
    /// Index into [`Scene::objects`].
    pub object: usize,
    pub target: Target,
    pub code: String,
    /// The settings the scene chose for the script, by name.
    pub properties: Value,
    /// The value the property has without the script.
    pub value: Value,
}

/// A constant that a script sets: the object, effect, pass and name.
pub type Constant = (usize, usize, usize, String);

/// The scene's scripts in motion, and what they have made of it.
pub struct Script {
    // Before the runtime: it must be dropped first.
    context: Context,
    _runtime: Runtime,
    deadline: Rc<Cell<Instant>>,
    seconds: f32,
    /// By the index scripts report them with.
    names: Vec<Constant>,
    stopped: bool,
    reported: usize,
    pub objects: Vec<Object>,
    pub constants: HashMap<Constant, Vec<f32>>,
}

fn script_error(what: impl std::fmt::Display) -> Error {
    Error::Unsupported(format!("scripts: {what}"))
}

impl Script {
    /// Reads the scripts of `scene` and runs them up to their first values.
    /// Those that fail are added to `skipped`.
    pub fn start(scene: &Scene, skipped: &mut Vec<String>) -> Result<Self, Error> {
        let runtime = Runtime::new().map_err(script_error)?;
        runtime.set_memory_limit(MEMORY);
        runtime.set_max_stack_size(STACK);
        let deadline = Rc::new(Cell::new(Instant::now() + LOAD_TIME));
        let until = Rc::clone(&deadline);
        runtime.set_interrupt_handler(Some(Box::new(move || Instant::now() > until.get())));
        let context = Context::full(&runtime).map_err(script_error)?;

        let mut names = Vec::new();
        context.with(|ctx| load(&ctx, scene, &mut names, skipped))?;
        let mut script = Self {
            context,
            _runtime: runtime,
            deadline,
            seconds: 0.0,
            names,
            stopped: false,
            reported: 0,
            objects: scene.objects.clone(),
            constants: HashMap::new(),
        };
        script.step(0.0, 0.0, LOAD_TIME, skipped);
        Ok(script)
    }

    /// Runs the scripts up to `seconds` after the scene's start. What stops
    /// working is added to `failed`.
    pub fn advance(&mut self, seconds: f32, failed: &mut Vec<String>) {
        // A frame is one step, even a late one: a script may keep its frame
        // time for later, so a step of next to nothing must not follow.
        for steps in 1..=MOST_STEPS {
            let left = seconds - self.seconds;
            if left <= 0.0 {
                break;
            }
            let step = if left < 2.0 * STEP || steps == MOST_STEPS {
                left
            } else {
                STEP
            };
            self.seconds += step;
            self.step(self.seconds, step.min(0.1), STEP_TIME, failed);
        }
    }

    fn step(&mut self, runtime: f32, frametime: f32, limit: Duration, failed: &mut Vec<String>) {
        if self.stopped {
            return;
        }
        self.deadline.set(Instant::now() + limit);
        let report = self.context.with(|ctx| {
            host(&ctx)
                .and_then(|host| host.get::<_, Function>("tick"))
                .and_then(|tick| tick.call::<_, String>((runtime, frametime)))
                .catch(&ctx)
                .map_err(|e| e.to_string())
        });
        match report.and_then(|r| serde_json::from_str::<Value>(&r).map_err(|e| e.to_string())) {
            Ok(report) => self.apply(&report, failed),
            // Out of time or memory: the scene stays as it is.
            Err(why) => {
                self.stopped = true;
                failed.push(format!("scripts stopped: {why}"));
            }
        }
    }

    fn apply(&mut self, report: &Value, failed: &mut Vec<String>) {
        let errors = report["errors"].as_array().into_iter().flatten();
        let room = MOST_REPORTS - self.reported;
        let errors = errors.filter_map(|e| Some(format!("script of {}", e.as_str()?)));
        let before = failed.len();
        failed.extend(errors.take(room));
        self.reported += failed.len() - before;
        for (index, state) in report["objects"].as_object().into_iter().flatten() {
            let index = index.parse::<usize>().ok();
            if let Some(object) = index.and_then(|i| self.objects.get_mut(i)) {
                object.update(state);
            }
        }
        for (index, numbers) in report["constants"].as_object().into_iter().flatten() {
            let name = index.parse::<usize>().ok().and_then(|i| self.names.get(i));
            let numbers = numbers.as_array().into_iter().flatten();
            let numbers: Option<Vec<f32>> = numbers.map(|n| n.as_f64().map(|n| n as f32)).collect();
            if let Some((name, numbers)) = name.zip(numbers) {
                self.constants.insert(name.clone(), numbers);
            }
        }
    }
}

fn host<'js>(ctx: &Ctx<'js>) -> rquickjs::Result<JsObject<'js>> {
    ctx.globals().get("__host")
}

/// Puts the objects and each script's module in the engine.
fn load(
    ctx: &Ctx<'_>,
    scene: &Scene,
    names: &mut Vec<Constant>,
    skipped: &mut Vec<String>,
) -> Result<(), Error> {
    let caught = |e: rquickjs::Result<()>| e.catch(ctx).map_err(script_error);
    caught(ctx.eval::<(), _>(PRELUDE))?;
    caught(module(ctx, "WEMath", WEMATH).map(drop))?;

    let objects: Vec<Value> = scene.objects.iter().map(Object::for_scripts).collect();
    let host = host(ctx).catch(ctx).map_err(script_error)?;
    let function = |name| host.get::<_, Function>(name).map_err(script_error);
    let objects = Value::from(objects).to_string();
    caught(function("setup")?.call((objects, scene.width, scene.height)))?;

    for (index, source) in scene.scripts.iter().enumerate() {
        let name = scene.objects.get(source.object).map_or("", |o| &o.name);
        let (key, constant) = match &source.target {
            Target::Property(key) => (*key, None),
            Target::Constant { effect, pass, key } => {
                names.push((source.object, *effect, *pass, key.clone()));
                (key.as_str(), Some(names.len() - 1))
            }
        };
        let meta = json!({
            "name": format!("{name} ({key})"), "object": source.object, "key": key,
            "constant": constant, "properties": source.properties, "value": source.value,
        });
        caught(function("script")?.call((index, meta.to_string())))?;

        // One line, so the script's own line numbers hold in messages.
        let code = format!(
            "const thisLayer = __host.layer({object}), thisObject = thisLayer, \
             createScriptProperties = () => __host.properties({index});{code}",
            object = source.object,
            code = source.code,
        );
        let added = module(ctx, &format!("script{index}"), &code)
            .and_then(|namespace| {
                host.get::<_, Function>("module")?
                    .call::<_, ()>((index, namespace))
            })
            .catch(ctx);
        if let Err(e) = added {
            skipped.push(format!("script of {name} ({key}): {e}"));
        }
    }
    function("start")?
        .call::<_, ()>(())
        .catch(ctx)
        .map_err(script_error)
}

/// Runs a module's top level: what it exports.
fn module<'js>(ctx: &Ctx<'js>, name: &str, code: &str) -> rquickjs::Result<JsObject<'js>> {
    let (module, done) = Module::declare(ctx.clone(), name, code)?.eval()?;
    done.finish::<()>()?;
    module.namespace()
}
