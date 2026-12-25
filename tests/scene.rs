//! Wallpaper Engine scenes (the `scenes` feature) in a headless sway on a
//! GPU, with scene files made here. CI has no GPU, so they are ignored:
//!
//! ```text
//! nix develop .#headless -c cargo test --features scenes --test scene -- --ignored --test-threads=1
//! ```
//!
//! They run on the first render node, or the one in `VEIL_TEST_RENDER_NODE`.

#![cfg(feature = "scenes")]

#[path = "../crates/scene/tests/common/mod.rs"]
mod files;
mod sway;

use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;
use sway::{arg, wait_for, Daemon, Media, Renderer, Rgb, Sway, BLUE, GREEN, MAGENTA, RED};
use veil::ipc::report::State;

const OUTPUT: &str = "HEADLESS-1";

/// A 64x36 scene, blue, with `pixels` (one row) over its top left quarter; with
/// `frames`, an animated texture.
fn scene(name: &str, pixels: &[Rgb], frames: &[(f32, f32)]) -> PathBuf {
    scene_where(name, pixels, frames, "true")
}

/// As [`scene`], with `visible` as the layer's setting of that name.
fn scene_where(name: &str, pixels: &[Rgb], frames: &[(f32, f32)], visible: &str) -> PathBuf {
    let bytes: Vec<u8> = pixels
        .iter()
        .flat_map(|&[r, g, b]| [r, g, b, 255])
        .collect();
    let width = pixels.len() as u32;
    let texture = files::texture(width, 1, false, &bytes, frames);
    let json = format!(
        r#"{{
      "general": {{"clearcolor": "0 0 1", "orthogonalprojection": {{"width": 64, "height": 36}}}},
      "objects": [{{"id": 1, "name": "a", "image": "models/a.json",
                   "origin": "16 27 0", "size": "32 18", "visible": {visible}}}]
    }}"#
    );
    let package = files::package(&[
        ("scene.json", json.as_bytes()),
        ("models/a.json", br#"{"material": "materials/a.json"}"#),
        (
            "materials/a.json",
            br#"{"passes": [{"textures": ["a"], "blending": "normal"}]}"#,
        ),
        ("materials/a.tex", &texture),
    ]);
    let path = Media::dir().join(format!("{name}.pkg"));
    std::fs::write(&path, package).expect("write the scene");
    path
}

fn still() -> PathBuf {
    scene("still", &[RED], &[])
}

/// Red that a script shows and hides, a fifth of a second each.
fn flashing() -> PathBuf {
    let visible = r#"{"value": true,
        "script": "export function update() { return engine.runtime % 0.4 < 0.2; }"}"#;
    scene_where("flashing", &[RED], &[], visible)
}

/// Red and green, a fifth of a second each.
fn blinking() -> PathBuf {
    scene("blinking", &[RED, GREEN], &[(0.2, 0.0), (0.2, 1.0)])
}

fn start(name: &str) -> Sway {
    let node = std::env::var_os("VEIL_TEST_RENDER_NODE")
        .map_or_else(|| "/dev/dri/renderD128".into(), PathBuf::from);
    Sway::start_with(
        name,
        &[(640, 360)],
        &Renderer::Gpu {
            name: "gles2",
            node: &node,
        },
    )
}

/// Waits for `colour` at `(x, y)` of the output.
fn shows(sway: &Sway, (x, y): (u32, u32), colour: Rgb) {
    wait_for(&format!("{colour:?} at {x},{y}"), || {
        let found = sway.shot(OUTPUT).get_pixel(x, y).0;
        if found.iter().zip(colour).all(|(a, b)| a.abs_diff(b) <= 2) {
            Ok(())
        } else {
            Err(format!("found {found:?}"))
        }
    });
}

/// The quarter the layer covers, and the opposite one.
const PICTURE: (u32, u32) = (160, 90);
const CLEAR: (u32, u32) = (480, 270);

/// The process ids of the daemon's renderers, zombies included.
fn renderers(daemon: &Daemon) -> Vec<String> {
    let out = Command::new("pgrep")
        .args(["-P", &daemon.pid().to_string()])
        .output()
        .expect("run pgrep");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(String::from)
        .collect()
}

#[test]
#[ignore = "needs a GPU: cargo test --features scenes --test scene -- --ignored"]
fn a_still_scene_is_drawn_once_fitted_and_shown_again_after_a_restart() {
    let sway = start("scene-still");
    let daemon = sway.daemon(&[]);
    sway.veil_ok(&["set", "--input", arg(&still())]);
    shows(&sway, PICTURE, RED);
    shows(&sway, CLEAR, BLUE);
    wait_for("the renderer to be gone", || match renderers(&daemon) {
        left if left.is_empty() => Ok(()),
        left => Err(format!("{left:?}")),
    });

    // Twice as wide as high: bars above and below in `fit` on a 16:9 output
    // would not show, so centre it, at its own 64x36.
    sway.veil_ok(&[
        "set",
        "--input",
        arg(&still()),
        "--mode",
        "center",
        "--bg-color",
        "#ff00ff",
    ]);
    shows(&sway, PICTURE, MAGENTA);
    shows(&sway, (304, 171), RED);
    shows(&sway, (336, 189), BLUE);
    assert_eq!(daemon.stop().code(), Some(0));

    let daemon = sway.daemon(&[]);
    shows(&sway, (304, 171), RED);
    assert_eq!(daemon.stop().code(), Some(0));
}

#[test]
#[ignore = "needs a GPU: cargo test --features scenes --test scene -- --ignored"]
fn an_animated_scene_plays_pauses_and_survives_losing_its_renderer() {
    let sway = start("scene-blinking");
    let daemon = sway.daemon(&[]);
    sway.veil_ok(&["set", "--input", arg(&blinking())]);
    sway.wait_for_state(OUTPUT, State::Playing);
    shows(&sway, PICTURE, RED);
    shows(&sway, PICTURE, GREEN);
    shows(&sway, PICTURE, RED);

    sway.veil_ok(&["pause"]);
    std::thread::sleep(Duration::from_millis(200));
    let held = sway.shot(OUTPUT).get_pixel(PICTURE.0, PICTURE.1).0;
    for _ in 0..5 {
        std::thread::sleep(Duration::from_millis(130));
        assert_eq!(sway.shot(OUTPUT).get_pixel(PICTURE.0, PICTURE.1).0, held);
    }
    sway.veil_ok(&["resume"]);
    shows(&sway, PICTURE, RED);
    shows(&sway, PICTURE, GREEN);

    let [renderer] = &renderers(&daemon)[..] else {
        panic!("one renderer:\n{}", daemon.log());
    };
    let killed = Command::new("kill").args(["-9", renderer]).status();
    assert!(killed.expect("run kill").success());
    sway.wait_for_state(OUTPUT, State::Stopped);
    daemon.wait_for_log("the scene renderer stopped answering");
    assert_eq!(daemon.stop().code(), Some(0));
}

#[test]
#[ignore = "needs a GPU: cargo test --features scenes --test scene -- --ignored"]
fn a_scene_with_a_script_keeps_being_drawn() {
    let sway = start("scene-flashing");
    let daemon = sway.daemon(&[]);
    sway.veil_ok(&["set", "--input", arg(&flashing())]);
    sway.wait_for_state(OUTPUT, State::Playing);
    shows(&sway, PICTURE, RED);
    shows(&sway, PICTURE, BLUE);
    shows(&sway, PICTURE, RED);
    assert_eq!(daemon.stop().code(), Some(0));
}

#[test]
#[ignore = "needs a GPU: cargo test --features scenes --test scene -- --ignored"]
fn a_scene_that_cannot_be_drawn_is_refused_and_the_wallpaper_stays() {
    let sway = start("scene-broken");
    let daemon = sway.daemon(&[]);
    sway.veil_ok(&["set", "--input", arg(&still())]);
    shows(&sway, PICTURE, RED);

    let broken = Media::dir().join("broken.pkg");
    std::fs::write(&broken, b"\x08\0\0\0PKGV0022 and then nothing").expect("write it");
    let refused = sway.veil(&["set", "--input", arg(&broken)]);
    assert!(!refused.status.success());
    let why = String::from_utf8_lossy(&refused.stderr);
    assert!(why.contains("broken.pkg"), "{why}");
    shows(&sway, PICTURE, RED);
    assert_eq!(daemon.stop().code(), Some(0));
}
