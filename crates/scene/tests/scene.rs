//! Readers and renderer on small files made here: no real scene is in the
//! repository.

mod common;

use common::{one_channel, package, texture, u32s};
use veil_scene::effect::Slot;
use veil_scene::particle::{Cloud, Sprite, System};
use veil_scene::pkg::{find_assets, Package};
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

#[test]
fn puppet_meshes_are_read_and_checked() {
    let model = |last: u16| {
        let mut out = b"MDLV0017\0".to_vec();
        u32s(&mut out, &[0, 1, 1]);
        out.extend_from_slice(b"materials/a.json\0");
        u32s(&mut out, &[0, 0, 0x0180_000f, 3 * 80]);
        for i in 0..3 {
            let mut vertex = [0.0f32; 20];
            (vertex[0], vertex[18]) = (i as f32, 0.5);
            u32s(&mut out, &vertex.map(f32::to_bits));
        }
        u32s(&mut out, &[6]);
        [0, 1, last]
            .iter()
            .for_each(|i| out.extend_from_slice(&i.to_le_bytes()));
        out
    };
    let mesh = mdl::parse(&model(2)).expect("a mesh");
    assert_eq!(mesh.vertices[2], [2.0, 0.0, 0.5, 0.0]);
    assert_eq!(mesh.indices, [0, 1, 2]);
    assert!(mdl::parse(&model(3)).is_err());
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
    cloud.triangles(system, &sheet, &mut |_, _, vertices| {
        all.extend_from_slice(vertices);
    });
    all
}

#[test]
fn particles_are_born_move_and_die() {
    let scene = scene::load(&dusty(DUST, "null", &[])).expect("a scene");
    assert_eq!(scene.skipped, ["p.json: operator vortex"]);
    let (below, system) = &scene.particles[0];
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
