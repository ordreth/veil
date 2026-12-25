//! `veil-scene SCENE_PKG OUT.png [SECONDS]`: draws one frame of a scene.

use std::process::ExitCode;

use veil_scene::pkg::{self, Package};
use veil_scene::{render::Renderer, scene, Error};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (input, output, seconds) = match args.as_slice() {
        [input, output] => (input, output, 0.0),
        [input, output, seconds] => match seconds.parse() {
            Ok(seconds) => (input, output, seconds),
            Err(_) => return usage(),
        },
        _ => return usage(),
    };
    match run(input, output, seconds) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("veil-scene: {e}");
            ExitCode::FAILURE
        }
    }
}

fn usage() -> ExitCode {
    eprintln!("usage: veil-scene SCENE_PKG OUT.png [SECONDS]");
    ExitCode::from(2)
}

fn run(input: &str, output: &str, seconds: f32) -> Result<(), Error> {
    let package =
        Package::parse(std::fs::read(input)?)?.with_assets(pkg::find_assets(input.as_ref()));
    let scene = scene::load(&package)?;
    let mut skipped = scene.skipped.clone();
    let pixels = Renderer::new()?.draw(&package, &scene, seconds, &mut skipped)?;
    for why in &skipped {
        eprintln!("left out: {why}");
    }
    image::save_buffer(
        output,
        &pixels,
        scene.width,
        scene.height,
        image::ExtendedColorType::Rgba8,
    )
    .map_err(|e| Error::Io(std::io::Error::other(e)))
}
