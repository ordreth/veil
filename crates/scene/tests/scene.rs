//! Readers and renderer on small files made here: no real scene is in the
//! repository.

mod common;

use common::{one_channel, package, texture, u32s};
use veil_scene::effect::Slot;
use veil_scene::particle::{Cloud, Sprite, System};
use veil_scene::pkg::{find_assets, Package};
use veil_scene::script::Script;
use veil_scene::{mdl, render::Renderer, scene, tex, Error};

const SCENE: &str = r#"{
  "general": {"clearcolor": "0 0 0", "orthogonalprojection": {"width": 4, "height": 4}},
  "objects": [
    {"id": 1, "name": "group", "origin": "2 2 0"},
    {"id": 2, "name": "picture", "parent": 1, "image": "models/a.json",
     "origin": {"script": "", "value": "-1 1 0"}, "size": "2 2"},
    {"id": 3, "name": "hidden", "image": "models/a.json",
     "visible": {"user": "x", "value": false}},
    {"id": 4, "name": "dust", "particle": "p.json"}
  ]
}"#;
/// The transform that moves nothing.
const UNMOVED: [f32; 6] = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
const MODEL: &str = r#"{"material": "materials/a.json"}"#;
const MATERIAL: &str = r#"{"passes": [{"textures": ["a"], "blending": "normal"}]}"#;

fn sample(scene: &str, texture: &[u8]) -> Package {
    Package::parse(package(&[
        ("scene.json", scene.as_bytes()),
        ("models/a.json", MODEL.as_bytes()),
        ("materials/a.json", MATERIAL.as_bytes()),
        ("materials/a.tex", texture),
    ]))
    .expect("a package")
}

#[test]
fn layers_are_placed_within_their_parents() {
    let package = sample(SCENE, &[]);
    let scene = scene::load(&package).expect("a scene");
    assert_eq!((scene.width, scene.height), (4, 4));
    assert_eq!(scene.layers.len(), 1);
    assert_eq!(scene.layers[0].transform, [1.0, 0.0, 0.0, 1.0, 1.0, 3.0]);
    assert_eq!(scene.layers[0].mesh.vertices[0], [-1.0, -1.0, 0.0, 1.0]);
    // Its file is not in the package.
    assert_eq!(scene.skipped, ["dust: p.json is not in the package"]);
}

#[test]
fn a_scene_without_a_2d_canvas_is_refused() {
    let package = sample(r#"{"general": {}, "objects": []}"#, &[]);
    assert!(matches!(scene::load(&package), Err(Error::Unsupported(_))));
}

#[test]
fn objects_that_are_their_own_parents_are_left_out() {
    let cycle = SCENE.replace(r#""id": 1,"#, r#""id": 1, "parent": 2,"#);
    let scene = scene::load(&sample(&cycle, &[])).expect("a scene");
    assert!(scene.layers.is_empty());
}

#[test]
fn compressed_textures_and_their_frames_are_read() {
    let pixels = [7; 2 * 2 * 4];
    let read = tex::parse(&texture(2, 2, true, &pixels, &[(0.5, 1.0)])).expect("a texture");
    assert_eq!(read.images[0].data, pixels);
    assert_eq!((read.frames[0].x, read.frames[0].height), (1.0, 2.0));
}

#[test]
fn cut_short_files_are_errors() {
    let tex = texture(2, 2, true, &[7; 16], &[(0.5, 0.0)]);
    for len in 0..tex.len() {
        assert!(tex::parse(&tex[..len]).is_err(), "{len} bytes of a texture");
    }
    let pkg = package(&[("a", b"bytes")]);
    for len in 0..pkg.len() {
        assert!(Package::parse(pkg[..len].to_vec()).is_err(), "{len} bytes");
    }
}

/// A right triangle of 2 pixels, all of it at `u` of the picture, on one bone at (1, 0), with a point `hand` a pixel above it and
/// two animations that take the bone's x through 1, 3 and 5.
fn puppet(last: u16, u: f32) -> Vec<u8> {
    let mut out = b"MDLV0017\0".to_vec();
    u32s(&mut out, &[0, 1, 1]);
    out.extend_from_slice(b"materials/a.json\0");
    u32s(&mut out, &[0, 0, 0x0180_000f, 3 * 80]);
    for (x, y) in [(0.0, 0.0), (2.0, 0.0), (0.0, 2.0)] {
        let mut vertex = [0.0f32; 20];
        (vertex[0], vertex[1], vertex[14], vertex[18]) = (x, y, 1.0, u);
        u32s(&mut out, &vertex.map(f32::to_bits));
    }
    u32s(&mut out, &[6]);
    let halves = |out: &mut Vec<u8>, values: &[u16]| {
        values
            .iter()
            .for_each(|v| out.extend_from_slice(&v.to_le_bytes()));
    };
    halves(&mut out, &[0, 1, last]);

    let matrix = |out: &mut Vec<u8>, x: f32, y: f32| {
        let mut m = [0.0f32; 16];
        (m[0], m[5], m[10], m[15], m[12], m[13]) = (1.0, 1.0, 1.0, 1.0, x, y);
        u32s(out, &m.map(f32::to_bits));
    };
    let section = |out: &mut Vec<u8>, tag: &str, body: Vec<u8>| {
        out.extend_from_slice(tag.as_bytes());
        out.push(0);
        let end = out.len() + 4 + body.len();
        u32s(out, &[end as u32]);
        out.extend(body);
    };

    let mut bones = Vec::new();
    u32s(&mut bones, &[1]);
    bones.push(0);
    u32s(&mut bones, &[1, u32::MAX, 64]);
    matrix(&mut bones, 1.0, 0.0);
    bones.push(0);
    section(&mut out, "MDLS0002", bones);

    let mut points = Vec::new();
    halves(&mut points, &[1, 0]);
    points.extend_from_slice(b"hand\0");
    matrix(&mut points, 0.0, 1.0);
    section(&mut out, "MDAT0001", points);

    let mut animations = Vec::new();
    u32s(&mut animations, &[2]);
    for (id, mode) in [(7, "loop"), (8, "mirror")] {
        u32s(&mut animations, &[id, 0]);
        animations.extend_from_slice(b"a\0");
        animations.extend_from_slice(mode.as_bytes());
        animations.push(0);
        u32s(&mut animations, &[1f32.to_bits(), 2, 0, 1, 0, 3 * 36]);
        for x in [1.0f32, 3.0, 5.0] {
            let key = [x, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0];
            u32s(&mut animations, &key.map(f32::to_bits));
        }
        animations.extend_from_slice(&[0; 10]);
    }
    section(&mut out, "MDLA0004", animations);
    out
}

#[test]
fn puppets_are_read_and_checked() {
    let read = mdl::parse(&puppet(2, 0.5)).expect("a puppet");
    assert_eq!(read.mesh.vertices[2], [0.0, 2.0, 0.5, 0.0]);
    assert_eq!(read.mesh.indices, [0, 1, 2]);
    assert_eq!(read.weights[2][0], (0, 1.0));
    assert_eq!(read.bones[0].bind, [1.0, 0.0, 0.0, 1.0, 1.0, 0.0]);
    assert_eq!(read.attachments[0].name, "hand");
    let ids: Vec<u64> = read.animations.iter().map(|a| a.id).collect();
    assert_eq!(ids, [7, 8]);
    assert!(mdl::parse(&puppet(3, 0.5)).is_err());
    // Cut anywhere, it is refused or read in part: never a crash.
    let whole = puppet(2, 0.5);
    for len in 0..whole.len() {
        let _ = mdl::parse(&whole[..len]);
    }
}

fn puppet_scene(animationlayers: &str) -> Package {
    let json = format!(
        r#"{{
      "general": {{"orthogonalprojection": {{"width": 64, "height": 36}}}},
      "objects": [
        {{"id": 2, "name": "held", "parent": 1, "attachment": "hand",
          "image": "models/a.json", "origin": "0 0 0", "size": "2 2"}},
        {{"id": 1, "name": "doll", "image": "models/p.json", "origin": "10 10 0",
          "size": "2 2", "animationlayers": {animationlayers}}}
      ]
    }}"#
    );
    Package::parse(package(&[
        ("scene.json", json.as_bytes()),
        ("models/a.json", MODEL.as_bytes()),
        (
            "models/p.json",
            br#"{"material": "materials/a.json", "puppet": "models/p.mdl"}"#,
        ),
        ("models/p.mdl", &puppet(2, 0.5)),
        ("materials/a.json", MATERIAL.as_bytes()),
        ("materials/a.tex", &[]),
    ]))
    .expect("a package")
}

#[test]
fn a_puppets_bones_move_its_mesh_and_what_hangs_from_them() {
    let playing = r#"[{"animation": 8, "rate": 0.5, "blend": 1}]"#;
    let scene = scene::load(&puppet_scene(playing)).expect("a scene");
    assert!(scene.skipped.is_empty(), "{:?}", scene.skipped);
    assert_eq!(scene.rigs.len(), 1);
    let [held, doll] = &scene.layers[..] else {
        panic!("two layers");
    };
    // The point is a pixel right of and above the doll's origin.
    assert_eq!(held.transform, [1.0, 0.0, 0.0, 1.0, 11.0, 11.0]);

    // Two seconds at half the rate is one key on: two pixels to the right.
    let poses = [scene.rigs[0].pose(2.0)];
    let vertices = scene.rigs[0].skin(&poses[0]);
    assert_eq!(vertices[0], [2.0, 0.0, 0.5, 0.0]);
    let follow = held.follow.expect("a bone to hang from");
    assert_eq!(follow.moved(&poses), [1.0, 0.0, 0.0, 1.0, 2.0, 0.0]);
    assert_eq!(doll.rig, Some(0));
}

#[test]
fn a_puppet_with_nothing_playing_rests() {
    let hidden = r#"[{"animation": 8, "visible": false}, {"animation": 9}]"#;
    let scene = scene::load(&puppet_scene(hidden)).expect("a scene");
    assert_eq!(
        scene.skipped,
        ["doll: an animation that is not in models/p.mdl"]
    );
    assert!(scene.rigs.is_empty());
    assert!(scene.layers.iter().all(|l| l.follow.is_none()));
    assert_eq!(scene.layers[0].transform[4..], [11.0, 11.0]);
}

#[test]
#[ignore = "needs EGL: nix shell nixpkgs#libglvnd, then LD_LIBRARY_PATH=<it>/lib cargo test -p veil-scene -- --ignored"]
fn draws_the_current_frame_of_a_layer() {
    // Two frames side by side: red, then green.
    let pixels = [255, 0, 0, 255, 0, 255, 0, 255];
    let package = sample(
        SCENE,
        &texture(2, 1, false, &pixels, &[(1.0, 0.0), (1.0, 1.0)]),
    );
    let scene = scene::load(&package).expect("a scene");
    let renderer = Renderer::new().expect("a renderer");
    for (seconds, color) in [(0.0, [255, 0, 0, 255]), (1.5, [0, 255, 0, 255])] {
        let mut skipped = Vec::new();
        let drawn = renderer
            .draw(&package, &scene, seconds, &mut skipped)
            .expect("a frame");
        assert!(skipped.is_empty(), "{skipped:?}");
        // The layer covers the top left quarter.
        assert_eq!(drawn[..4], color);
        assert_eq!(drawn[drawn.len() - 4..], [0, 0, 0, 255]);
    }
}

/// A red layer under an effect of two passes: the first halves the red into a
/// buffer of half the size, the second adds to it what the scene says, where
/// the mask lets it. The header is one of the assets'.
fn effected(dir: &std::path::Path, extra: &str) -> Package {
    std::fs::create_dir_all(dir.join("shaders")).expect("the assets");
    std::fs::write(dir.join("shaders/common.h"), "#define HALF 0.5\n").expect("a header");
    let scene = r#"{
      "general": {"clearcolor": "0 0 0", "orthogonalprojection": {"width": 4, "height": 4}},
      "objects": [{"id": 1, "name": "a", "image": "models/a.json",
        "origin": "2 2 0", "size": "4 4", "effects": [
          {"file": "effects/half/effect.json", "passes": [{}, {
            "constantshadervalues": {"add": "0 0 1"}, "textures": [null, "mask"]}]},
          {"file": "effects/half/effect.json", "visible": {"value": false}}
        ]}]
    }"#;
    let vertex = "attribute vec3 a_Position; attribute vec2 a_TexCoord;\n\
        varying vec2 uv; uniform mat4 g_ModelViewProjectionMatrix;\n\
        void main() { uv = a_TexCoord;\n\
        gl_Position = mul(vec4(a_Position, 1), g_ModelViewProjectionMatrix); }";
    let halve = "#include \"common.h\"\nvarying vec2 uv;\n\
        uniform sampler2D g_Texture0; // {}\n\
        void main() { gl_FragColor = texSample2D(g_Texture0, uv) * vec4(HALF, 1, 1, 1); }";
    let add = format!(
        "varying vec2 uv;\n\
        uniform float g_Time;\n\
        uniform sampler2D g_Texture0; // {{}}\n\
        uniform sampler2D g_Texture1; // {{\"combo\":\"MASK\"}}\n\
        uniform vec3 g_Add; // {{\"material\":\"add\",\"default\":\"0 1 0\"}}\n\
        void main() {{ vec4 sample = texSample2D(g_Texture0, uv);\n\
        #if MASK\n sample.rgb += g_Add * texSample2D(g_Texture1, uv).r;\n#endif\n\
        gl_FragColor = sample; {extra} }}"
    );
    let effect = r#"{"fbos": [{"name": "_rt_half", "scale": 2}], "passes": [
      {"material": "materials/halve.json", "target": "_rt_half"},
      {"material": "materials/add.json", "bind": [{"name": "_rt_half", "index": 0}]}]}"#;
    let shaded = |name: &str| format!(r#"{{"passes": [{{"shader": "{name}"}}]}}"#);
    // The mask's left half is on.
    let red = texture(1, 1, false, &[255, 0, 0, 255], &[]);
    let mask = one_channel(2, 1, &[255, 0]);
    Package::parse(package(&[
        ("scene.json", scene.as_bytes()),
        ("models/a.json", MODEL.as_bytes()),
        ("materials/a.json", MATERIAL.as_bytes()),
        ("materials/a.tex", &red),
        ("materials/mask.tex", &mask),
        ("effects/half/effect.json", effect.as_bytes()),
        ("materials/halve.json", shaded("halve").as_bytes()),
        ("materials/add.json", shaded("add").as_bytes()),
        ("shaders/halve.vert", vertex.as_bytes()),
        ("shaders/halve.frag", halve.as_bytes()),
        ("shaders/add.vert", vertex.as_bytes()),
        ("shaders/add.frag", add.as_bytes()),
    ]))
    .expect("a package")
    .with_assets(Some(dir.into()))
}

fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("veil-scene-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("a directory");
    dir
}

#[test]
fn effects_are_read_with_what_the_scene_sets() {
    let dir = scratch("effects");
    let loaded = scene::load(&effected(&dir, "")).expect("a scene");
    assert!(loaded.skipped.is_empty(), "{:?}", loaded.skipped);
    let effects = &loaded.layers[0].effects;
    assert_eq!(effects.len(), 1, "the hidden one is left out");
    assert_eq!(effects[0].scales, [2]);
    let [halve, add] = &effects[0].passes[..] else {
        panic!("two passes");
    };
    assert_eq!((halve.target, add.target), (Some(0), None));
    assert_eq!(add.textures[&0], Slot::Buffer(0));
    assert_eq!(add.textures[&1], Slot::File("materials/mask.tex".into()));
    assert_eq!(add.values["g_Add"], [0.0, 0.0, 1.0]);
    assert!(add.fragment.contains("#define MASK 1\n"));
    std::fs::remove_dir_all(dir).expect("cleared");
}

#[test]
fn an_effect_without_its_header_is_left_out_and_said() {
    let dir = scratch("headerless");
    let loaded = scene::load(&effected(&dir, "").with_assets(None)).expect("a scene");
    assert!(loaded.layers[0].effects.is_empty());
    assert!(
        loaded.skipped[0].starts_with("a: half: unsupported: common.h is missing"),
        "{:?}",
        loaded.skipped
    );
    std::fs::remove_dir_all(dir).expect("cleared");
}

#[test]
fn names_do_not_lead_out_of_the_assets() {
    let dir = scratch("assets");
    std::fs::create_dir_all(dir.join("in")).expect("a directory");
    std::fs::write(dir.join("secret"), "x").expect("a file");
    let package = sample(SCENE, &[]).with_assets(Some(dir.join("in")));
    let absolute = dir.join("secret").display().to_string();
    assert!(package.read("../secret").is_none());
    assert!(package.read(&absolute).is_none());
    std::fs::remove_dir_all(dir).expect("cleared");
}

#[test]
fn assets_are_found_in_the_steam_library_of_the_scene() {
    if std::env::var_os("VEIL_WE_ASSETS").is_some() {
        return;
    }
    let dir = scratch("library");
    let content = dir.join("steamapps/workshop/content/431960/1");
    let assets = dir.join("steamapps/common/wallpaper_engine/assets");
    std::fs::create_dir_all(&content).expect("a scene's directory");
    std::fs::create_dir_all(&assets).expect("the assets");
    std::fs::write(content.join("scene.pkg"), "").expect("a scene");
    let found = find_assets(&content.join("scene.pkg")).expect("assets");
    assert_eq!(found, assets.canonicalize().expect("a path"));
    std::fs::remove_dir_all(dir).expect("cleared");
}

#[test]
#[ignore = "needs EGL: nix shell nixpkgs#libglvnd, then LD_LIBRARY_PATH=<it>/lib cargo test -p veil-scene -- --ignored"]
fn draws_a_layer_through_its_effects() {
    let dir = scratch("drawn");
    let renderer = Renderer::new().expect("a renderer");
    // Red halved, then blue added on the left only; the pass that reads the
    // time makes the picture one that moves.
    for animated in [false, true] {
        let extra = if animated {
            "gl_FragColor.g += g_Time * 0.001;"
        } else {
            ""
        };
        let package = effected(&dir, extra);
        let loaded = scene::load(&package).expect("a scene");
        let mut skipped = Vec::new();
        let drawn = renderer
            .draw(&package, &loaded, 0.0, &mut skipped)
            .expect("a frame");
        assert!(skipped.is_empty(), "{skipped:?}");
        let stage = renderer.prepare(&package, &loaded, &mut skipped);
        assert_eq!(stage.expect("a stage").animated(), animated);
        let pixel = |x: usize| <[u8; 4]>::try_from(&drawn[x * 4..][..4]).expect("a pixel");
        assert!(
            pixel(0)[0].abs_diff(128) <= 1 && pixel(0)[2] == 255,
            "{:?}",
            pixel(0)
        );
        assert!(
            pixel(3)[0].abs_diff(128) <= 1 && pixel(3)[2] == 0,
            "{:?}",
            pixel(3)
        );
    }
    std::fs::remove_dir_all(dir).expect("cleared");
}

/// A scene of one particle system at its bottom left corner, with `system`
/// and `over` what the object says over it.
fn dusty(system: &str, over: &str, texture: &[u8]) -> Package {
    let scene = format!(
        r#"{{
      "general": {{"clearcolor": "0 0 0", "orthogonalprojection": {{"width": 4, "height": 4}}}},
      "objects": [{{"id": 1, "name": "dust", "particle": "p.json", "origin": "1 3 0",
        "instanceoverride": {over}}}]
    }}"#
    );
    Package::parse(package(&[
        ("scene.json", scene.as_bytes()),
        ("p.json", system.as_bytes()),
        ("materials/a.json", MATERIAL.as_bytes()),
        ("materials/a.tex", texture),
    ]))
    .expect("a package")
}

/// Two particles a second that live for two, rising a pixel a second.
const DUST: &str = r#"{
  "material": "materials/a.json", "maxcount": 3,
  "emitter": [{"name": "sphererandom", "distancemax": 0, "rate": 2}],
  "initializer": [
    {"name": "lifetimerandom", "min": 2, "max": 2},
    {"name": "sizerandom", "min": 2, "max": 2},
    {"name": "velocityrandom", "min": "0 1 0", "max": "0 1 0"}],
  "operator": [{"name": "movement"}, {"name": "vortex", "audioprocessingmode": 3}]
}"#;

/// The corners of the particles at `seconds`, six a particle.
fn corners(cloud: &mut Cloud, system: &System, seconds: f32) -> Vec<[f32; 8]> {
    cloud.advance(system, seconds);
    let sheet = |_: &System| {
        vec![Sprite {
            image: 0,
            region: [0.0, 0.0, 1.0, 1.0],
            ratio: 1.0,
        }]
    };
    let mut all = Vec::new();
    cloud.triangles(system, UNMOVED, &sheet, &mut |_, _, vertices| {
        all.extend_from_slice(vertices);
    });
    all
}

#[test]
fn particles_are_born_move_and_die() {
    let scene = scene::load(&dusty(DUST, "null", &[])).expect("a scene");
    assert_eq!(scene.skipped, ["p.json: operator vortex"]);
    let (below, system, _) = &scene.particles[0];
    assert_eq!(*below, 0);

    let mut cloud = Cloud::new(system);
    assert!(corners(&mut cloud, system, 0.0).is_empty());
    let one = corners(&mut cloud, system, 0.75);
    assert_eq!(one.len(), 6);
    // Its top left corner: a side of 2 about a point that has risen from (1, 3).
    let [x, y, u, v, ..] = one[0];
    assert_eq!((x, u, v), (0.0, 0.0, 0.0));
    assert!(y > 4.0 && y < 4.5, "{y}");
    // Never more than the system holds, however long it plays.
    for seconds in [3.0, 10.0, 2_000_000.0] {
        assert_eq!(
            corners(&mut cloud, system, seconds).len(),
            3 * 6,
            "{seconds}"
        );
    }
    // The same time is the same picture.
    let again = corners(&mut Cloud::new(system), system, 10.0);
    assert_eq!(corners(&mut Cloud::new(system), system, 10.0), again);
}

#[test]
fn what_the_scene_says_over_a_system_applies() {
    let over = r#"{"count": 0.5, "size": 2, "alpha": 0.25, "colorn": "1 0 0"}"#;
    let scene = scene::load(&dusty(DUST, over, &[])).expect("a scene");
    let system = &scene.particles[0].1;
    assert_eq!(system.most(), 2);
    let all = corners(&mut Cloud::new(system), system, 1.6);
    assert_eq!(all.len(), 2 * 6);
    // Twice as wide, red, and a quarter there.
    assert_eq!(all[1][0] - all[0][0], 4.0);
    assert_eq!(all[0][4..], [1.0, 0.0, 0.0, 0.25]);
}

#[test]
fn children_emit_from_their_parents_particles() {
    let parent = DUST.replace(
        r#""maxcount": 3,"#,
        r#""maxcount": 1, "children": [
            {"name": "c.json", "type": "eventfollow"}, {"name": "p.json"}],"#,
    );
    // `p.json` under itself stops at the depth that is allowed.
    let scene = dusty(&parent, "null", &[]);
    let loaded = scene::load(&scene).expect("a scene");
    assert!(
        loaded.skipped.iter().any(|s| s.contains("too many")),
        "{:?}",
        loaded.skipped
    );
    assert!(loaded.particles[0].1.most() <= 32);
}

#[test]
fn a_system_that_cannot_be_drawn_is_said() {
    let refracting = r#"{"passes": [{"textures": ["a"], "combos": {"REFRACT": 1}}]}"#;
    let package = Package::parse(package(&[
        ("scene.json", SCENE.replace("p.json", "q.json").as_bytes()),
        ("models/a.json", MODEL.as_bytes()),
        ("materials/a.json", MATERIAL.as_bytes()),
        ("materials/r.json", refracting.as_bytes()),
        ("q.json", br#"{"material": "materials/r.json"}"#),
    ]))
    .expect("a package");
    let scene = scene::load(&package).expect("a scene");
    assert!(scene.particles.is_empty());
    let why = "dust: unsupported: particles that refract";
    assert!(
        scene.skipped.iter().any(|s| s == why),
        "{:?}",
        scene.skipped
    );
}

#[test]
#[ignore = "needs EGL: nix shell nixpkgs#libglvnd, then LD_LIBRARY_PATH=<it>/lib cargo test -p veil-scene -- --ignored"]
fn draws_particles_of_a_one_channel_texture() {
    // One big particle that stays where it is born, over all of the canvas.
    let system = DUST.replace(
        r#""min": 2, "max": 2},
    {"name": "velocityrandom", "min": "0 1 0", "max": "0 1 0"}"#,
        r#""min": 16, "max": 16}"#,
    );
    let package = dusty(
        &system,
        r#"{"colorn": "0 1 0"}"#,
        &one_channel(1, 1, &[255]),
    );
    let scene = scene::load(&package).expect("a scene");
    let renderer = Renderer::new().expect("a renderer");
    let mut skipped = scene.skipped.clone();
    let drawn = renderer
        .draw(&package, &scene, 1.0, &mut skipped)
        .expect("a frame");
    assert_eq!(skipped, ["p.json: operator vortex"]);
    assert_eq!(drawn[..4], [0, 255, 0, 255]);
}

#[test]
#[ignore = "needs EGL: nix shell nixpkgs#libglvnd, then LD_LIBRARY_PATH=<it>/lib cargo test -p veil-scene -- --ignored"]
fn draws_a_puppet_where_its_bones_are() {
    let json = r#"{
      "general": {"clearcolor": "0 0 0", "orthogonalprojection": {"width": 8, "height": 4}},
      "objects": [{"id": 1, "name": "doll", "image": "models/p.json",
                   "origin": "0 0 0", "size": "2 2",
                   "animationlayers": [{"animation": 8}]}]
    }"#;
    let sample = |u| {
        Package::parse(package(&[
            ("scene.json", json.as_bytes()),
            (
                "models/p.json",
                br#"{"material": "materials/a.json", "puppet": "models/p.mdl"}"#,
            ),
            ("models/p.mdl", &puppet(2, u)),
            ("materials/a.json", MATERIAL.as_bytes()),
            (
                "materials/a.tex",
                &texture(1, 1, false, &[255, 0, 0, 255], &[]),
            ),
        ]))
        .expect("a package")
    };
    let renderer = Renderer::new().expect("a renderer");
    // The bottom row, a column at a time, as whether it is red.
    let row = |u: f32, seconds| {
        let package = sample(u);
        let scene = scene::load(&package).expect("a scene");
        let drawn = renderer
            .draw(&package, &scene, seconds, &mut Vec::new())
            .expect("a frame");
        let bottom = drawn[3 * 8 * 4..].as_chunks::<4>().0.iter();
        bottom.map(|p| u8::from(p[0] == 255)).collect::<Vec<_>>()
    };
    assert_eq!(row(0.5, 0.0), [1, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(row(0.5, 1.0), [0, 0, 1, 0, 0, 0, 0, 0]);
    // Past the picture's edge there is nothing.
    assert_eq!(row(1.5, 0.0), [0; 8]);
}

/// A scene of one hidden group, with `script` on its `property`.
fn scripted(property: &str, value: &str, script: &str) -> scene::Scene {
    let script = serde_json::to_string(script).expect("a string");
    let json = format!(
        r#"{{"general": {{"orthogonalprojection": {{"width": 4, "height": 4}}}},
            "objects": [{{"id": 1, "name": "a",
              "{property}": {{"value": {value}, "script": {script},
                "scriptproperties": {{"step": {{"user": "x", "value": 3}}}}}}}}]}}"#
    );
    scene::load(&sample(&json, &[])).expect("a scene")
}

fn run(scene: &scene::Scene, seconds: f32) -> (Script, Vec<String>) {
    let mut failed = Vec::new();
    let mut script = Script::start(scene, &mut failed).expect("scripts");
    script.advance(seconds, &mut failed);
    (script, failed)
}

#[test]
fn scripts_move_their_objects() {
    let scene = scripted(
        "origin",
        r#""1 2 0""#,
        "'use strict';
         import * as WEMath from 'WEMath';
         export var scriptProperties = createScriptProperties()
             .addSlider({ name: 'step', value: 1 }).finish();
         export function update(value) {
             value.x = WEMath.mix(0, scriptProperties.step, 2);
             return value;
         }",
    );
    let (script, failed) = run(&scene, 0.1);
    assert_eq!(failed, Vec::<String>::new());
    assert_eq!(script.objects[0].origin, [6.0, 2.0, 0.0]);
}

#[test]
fn scripts_wait_with_timers_and_hear_that_nothing_plays() {
    let scene = scripted(
        "text",
        r#""-""#,
        "let text = 'start';
         export function init() { engine.setTimeout(() => { text += ' later'; }, 500); }
         export function mediaPlaybackChanged(e) { text += ' ' + e.state; }
         export function update() { return text; }",
    );
    assert_eq!(run(&scene, 0.2).0.objects[0].text, "start 0");
    assert_eq!(run(&scene, 1.0).0.objects[0].text, "start 0 later");
}

#[test]
fn a_script_that_fails_changes_nothing() {
    for code in [
        "export function update() { throw new Error('no'); }",
        "import * as os from 'os'; export function update() { return true; }",
        "export function update( {",
    ] {
        let (script, failed) = run(&scripted("visible", "false", code), 0.1);
        assert!(!script.objects[0].visible, "{code}");
        assert_eq!(failed.len(), 1, "{code}: {failed:?}");
    }
}

#[test]
fn failures_are_not_told_for_ever() {
    let code = "export function update() {
        engine.setTimeout(() => { throw new Error('again'); }, 0);
    }";
    let (_, failed) = run(&scripted("alpha", "1", code), 5.0);
    assert_eq!(failed.len(), 32);
}

#[test]
fn a_script_cannot_take_all_the_time_or_memory() {
    // Stopped mid-tick, and nothing after it runs.
    let forever = scripted(
        "alpha",
        "1",
        "let n = 0; export function update() { if (n++) for (;;) {} return 0.5; }",
    );
    let (script, failed) = run(&forever, 1.0);
    assert_eq!(script.objects[0].alpha, 0.5);
    assert!(
        matches!(&failed[..], [why] if why.starts_with("scripts stopped")),
        "{failed:?}"
    );

    let greedy = scripted(
        "alpha",
        "1",
        "export function update() { const a = []; for (;;) a.push(new Array(1e6).fill(0)); }",
    );
    let (script, failed) = run(&greedy, 0.1);
    assert_eq!(script.objects[0].alpha, 1.0);
    assert!(!failed.is_empty());
}

#[test]
#[ignore = "needs a GPU and a system font"]
fn text_is_drawn_and_follows_its_script() {
    let json = r#"{
      "general": {"clearcolor": "0 0 0", "orthogonalprojection": {"width": 64, "height": 32}},
      "objects": [{"id": 1, "name": "t", "font": "systemfont_arial", "pointsize": 4,
        "origin": "32 16 0", "size": "20 20", "horizontalalign": "left",
        "text": {"value": "", "script": "export function update() { return engine.runtime < 1 ? '' : 'WW'; }"}}]
    }"#;
    let package = sample(json, &[]);
    let scene = scene::load(&package).expect("a scene");
    let renderer = Renderer::new().expect("a renderer");
    let mut skipped = scene.skipped.clone();
    // Lit pixels left and right of the origin, where the text starts.
    let mut lit = |seconds| {
        let pixels = renderer
            .draw(&package, &scene, seconds, &mut skipped)
            .expect("a picture");
        let mut sides = [0; 2];
        for (i, pixel) in pixels.as_chunks::<4>().0.iter().enumerate() {
            if pixel[0] > 128 {
                sides[usize::from(i % 64 >= 32)] += 1;
            }
        }
        sides
    };
    assert_eq!(lit(0.0), [0, 0]);
    let [left, right] = lit(2.0);
    assert!(left == 0 && right > 20, "{left} {right}");
    assert_eq!(skipped, Vec::<String>::new());
}
