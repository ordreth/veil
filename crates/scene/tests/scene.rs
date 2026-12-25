//! Readers and renderer on small files made here: no real scene is in the
//! repository.

mod common;

use common::{package, texture, u32s};
use veil_scene::{mdl, pkg::Package, render::Renderer, scene, tex, Error};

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
    assert_eq!(scene.skipped, ["dust: unsupported: particle"]);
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
