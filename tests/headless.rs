//! The real daemon in a real compositor: every test starts a headless sway of
//! its own (`tests/sway/`), runs `veil daemon` and the commands in it, and
//! looks at the outputs with `grim`. These are checks that were first made
//! by hand; `docs/testing.md` lists them.
//!
//! They need the tools of the `headless` dev shell, so a plain `cargo test`
//! skips them (ignored). Run them with
//!
//! ```text
//! nix develop .#headless -c cargo test --test headless -- --ignored
//! ```
//!
//! Output changes while a video plays used to crash the daemon, in
//! GStreamer's `waylandsink` (`docs/known-issues.md`, entry 1). veil shows its
//! videos itself since; one test makes those changes and expects the videos
//! to play on.

mod sway;

use rustix::process::Signal;
use std::io::Write;
use std::process::Stdio;
use std::time::Duration;
use sway::hyprland::{self, FakeHyprland};
use sway::{arg, hex, Media, Sway, BLACK, BLUE, CYAN, GREEN, MAGENTA, RED, YELLOW};
use veil::ipc::protocol::{ErrorCode, Outcome, Response};
use veil::ipc::report::{Kind, OutputList, State, Status, Toggled};
use veil::ipc::server::ServerConfig;

/// A clip of 3 s whose picture changes in every frame.
fn ball() -> std::path::PathBuf {
    Media::clip("ball", 320, 180, 90)
}

#[test]
#[ignore = "needs a headless sway: nix develop .#headless -c cargo test --test headless -- --ignored"]
fn an_image_on_every_output_and_another_on_one() {
    let sway = Sway::start("images", &[(640, 480), (800, 600)]);
    let daemon = sway.daemon(&[]);
    // Nothing given, nothing saved: the background colour.
    sway.wait_for_state("HEADLESS-1", State::Shown);
    assert_eq!(sway.centre("HEADLESS-1"), BLACK);

    sway.veil_ok(&["set", "--input", arg(&Media::png(64, 48, RED))]);
    assert_eq!(sway.centre("HEADLESS-1"), RED);
    assert_eq!(sway.centre("HEADLESS-2"), RED);

    // A picture narrower than the output, fitted: bars of the colour given.
    sway.veil_ok(&[
        "set",
        "--input",
        arg(&Media::png(300, 600, BLUE)),
        "--output",
        "HEADLESS-2",
        "--mode",
        "fit",
        "--bg-color",
        &hex(GREEN),
    ]);
    assert_eq!(sway.centre("HEADLESS-2"), BLUE);
    assert_eq!(sway.corner("HEADLESS-2"), GREEN);
    assert_eq!(
        sway.centre("HEADLESS-1"),
        RED,
        "the other output is untouched"
    );

    let status = sway.output_status("HEADLESS-2");
    assert_eq!(status.kind, Kind::Image);
    assert_eq!(status.state, State::Shown);
    assert_eq!(
        status.size.map(|size| (size.width, size.height)),
        Some((800, 600))
    );

    // A still picture costs nothing while it is shown.
    let ticks = daemon.cpu_over(Duration::from_secs(3));
    assert!(ticks <= 2, "{ticks} CPU ticks in 3 s with an image");
    assert_eq!(daemon.stop().code(), Some(0));
}

#[test]
#[ignore = "needs a headless sway: nix develop .#headless -c cargo test --test headless -- --ignored"]
fn outputs_come_and_go_without_touching_the_others() {
    let sway = Sway::start("hotplug", &[(640, 480), (640, 480)]);
    let mut daemon = sway.daemon(&["--input", arg(&Media::quarters(64, 48))]);
    sway.wait_for_state("HEADLESS-2", State::Shown);
    sway.veil_ok(&[
        "set",
        "--input",
        arg(&Media::png(64, 48, BLUE)),
        "--output",
        "HEADLESS-2",
    ]);
    let first = sway.shot("HEADLESS-1");
    assert_eq!(first.get_pixel(10, 10).0, RED);
    assert_eq!(first.get_pixel(630, 470).0, YELLOW);

    // A new output gets the default wallpaper, not the one of HEADLESS-2
    // (first the background colour, while it loads).
    let third = sway.create_output(640, 480, 1280);
    sway.wait_for_picture(&third, &first);

    // Disabled and enabled again: back with its own wallpaper.
    sway.msg(&["output", "HEADLESS-2", "disable"]);
    sway.wait_for_state("HEADLESS-2", State::Disconnected);
    sway.assert_picture("HEADLESS-1", &first);
    sway.msg(&["output", "HEADLESS-2", "enable"]);
    sway.wait_for_centre("HEADLESS-2", BLUE);
    sway.assert_picture("HEADLESS-1", &first);
    sway.assert_picture(&third, &first);

    // Unplugged for good: the daemon keeps its wallpaper for it, and a new
    // output (another name) gets the default.
    sway.msg(&["output", &third, "unplug"]);
    sway.wait_for_state(&third, State::Disconnected);
    sway.assert_picture("HEADLESS-1", &first);
    let fourth = sway.create_output(640, 480, 1280);
    sway.wait_for_picture(&fourth, &first);
    assert_eq!(sway.centre("HEADLESS-2"), BLUE);

    assert!(daemon.try_wait().is_none(), "the daemon is still running");
    assert_eq!(daemon.stop().code(), Some(0));
}

#[test]
#[ignore = "needs a headless sway: nix develop .#headless -c cargo test --test headless -- --ignored"]
fn two_videos_play_side_by_side() {
    let sway = Sway::start("videos", &[(640, 360), (640, 360)]);
    let daemon = sway.daemon(&[]);
    let snow = Media::clip("snow", 256, 144, 90);
    sway.veil_ok(&["set", "--input", arg(&ball()), "--output", "HEADLESS-1"]);
    sway.veil_ok(&["set", "--input", arg(&snow), "--output", "HEADLESS-2"]);

    for (output, size) in [("HEADLESS-1", (320, 180)), ("HEADLESS-2", (256, 144))] {
        let status = sway.wait_for_state(output, State::Playing);
        assert_eq!(status.kind, Kind::Video);
        let video = status.video.expect("a playing video reports its stream");
        assert_eq!(
            video.size.map(|size| (size.width, size.height)),
            Some(size),
            "{output} plays its own clip"
        );
        assert!(sway.moves(output), "the video on {output} moves");
        // Every frame reaches the compositor in time: the clips have 30 a
        // second. (A sink that sent its frames without flushing the
        // connection showed fewer than 3 a second, and moved all the same.)
        let shown = shown_per_second(&sway, output);
        assert!(shown >= 24.0, "{output} shows {shown:.1} frames a second");
    }
    assert_eq!(daemon.stop().code(), Some(0));
}

/// How many frames a second the video on `output` shows, from the sink's own
/// counts over one second without a loop (they start again at every loop).
fn shown_per_second(sway: &Sway, output: &str) -> f64 {
    let rendered = || {
        sway.output_status(output)
            .video
            .and_then(|video| video.rendered)
            .expect("a playing video counts its frames")
    };
    for _ in 0..5 {
        let (before, start) = (rendered(), std::time::Instant::now());
        std::thread::sleep(Duration::from_secs(1));
        let after = rendered();
        if after >= before {
            return (after - before) as f64 / start.elapsed().as_secs_f64();
        }
    }
    panic!("the video on {output} looped in every second of five");
}

#[test]
#[ignore = "needs a headless sway: nix develop .#headless -c cargo test --test headless -- --ignored"]
fn a_video_with_bars_sits_in_the_middle_and_plays() {
    // The parent surface shows around the video, and the daemon does not commit
    // it on every frame: the sink presents its frames by itself, and
    // the place of its subsurface takes effect with the commits veil does make.
    let sway = Sway::start("bars", &[(640, 360)]);
    // 4:3 on 16:9, fitted: 480x360 in the middle, bars of 80 pixels.
    let clip = Media::clip("ball", 240, 180, 90);
    let red = hex(RED);
    let fit = ["--mode", "fit", "--bg-color", &red];
    // On a surface that showed nothing: the bars are drawn before the frame
    // size is known, and the subsurface is moved afterwards.
    let daemon = sway.daemon(&[&["--input", arg(&clip)][..], &fit].concat());
    for after_an_image in [false, true] {
        if after_an_image {
            let image = Media::png(64, 48, BLUE);
            sway.veil_ok(&[&["set", "--input", arg(&image)][..], &fit].concat());
            sway.veil_ok(&[&["set", "--input", arg(&clip)][..], &fit].concat());
        }
        sway.wait_for_state("HEADLESS-1", State::Playing);
        let shot = sway.shot("HEADLESS-1");
        for x in [4, 76, 564, 636] {
            assert_eq!(shot.get_pixel(x, 180).0, RED, "a bar at x {x}");
        }
        for x in [84, 556] {
            assert_ne!(shot.get_pixel(x, 180).0, RED, "the video at x {x}");
        }
        assert!(sway.moves("HEADLESS-1"), "the video plays");
    }
    assert_eq!(daemon.stop().code(), Some(0));
}

#[test]
#[ignore = "needs a headless sway: nix develop .#headless -c cargo test --test headless -- --ignored"]
fn the_latest_set_wins_on_each_output() {
    let sway = Sway::start("latest", &[(640, 480), (640, 480)]);
    let daemon = sway.daemon(&[]);
    sway.wait_for_state("HEADLESS-2", State::Shown);

    // Sent one after the other without waiting for the answers, so they queue
    // up behind the video, which takes longest to load.
    let requests: Vec<Vec<String>> = vec![
        vec!["set".into(), "--input".into(), arg(&ball()).into()],
        set_on(&Media::png(64, 48, RED), "HEADLESS-1"),
        set_on(&Media::png(64, 48, BLUE), "HEADLESS-2"),
        set_on(&Media::png(64, 48, GREEN), "HEADLESS-1"),
    ];
    let clients: Vec<_> = requests
        .iter()
        .map(|args| {
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            let client = sway
                .command(&args)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("start veil set");
            std::thread::sleep(Duration::from_millis(30));
            client
        })
        .collect();
    let answers: Vec<_> = clients
        .into_iter()
        .map(|client| client.wait_with_output().expect("veil set"))
        .collect();

    // The last request for each output succeeded; an earlier one either took
    // effect before the next came or was replaced, which is no failure to
    // raise a desktop notification for.
    for (index, answer) in answers.iter().enumerate() {
        let stderr = String::from_utf8_lossy(&answer.stderr);
        if index >= 2 {
            assert!(answer.status.success(), "request {index}: {stderr}");
        } else {
            assert!(
                answer.status.success() || stderr.contains("replaced by a newer"),
                "request {index}: {stderr}"
            );
        }
        assert!(
            !stderr.contains("desktop notification"),
            "request {index}: {stderr}"
        );
    }
    assert_eq!(sway.centre("HEADLESS-1"), GREEN);
    assert_eq!(sway.centre("HEADLESS-2"), BLUE);
    let status = sway.status();
    for output in &status.outputs {
        assert_eq!(output.kind, Kind::Image, "{output:?}");
        assert_eq!(output.next, None, "nothing is left to load: {output:?}");
    }
    assert_eq!(daemon.stop().code(), Some(0));
}

fn set_on(file: &std::path::Path, output: &str) -> Vec<String> {
    ["set", "--input", arg(file), "--output", output]
        .map(String::from)
        .to_vec()
}

/// `docs/known-issues.md`, entry 1: each of these changes killed a daemon that
/// played a video, while `waylandsink` showed it.
#[test]
#[ignore = "needs a headless sway: nix develop .#headless -c cargo test --test headless -- --ignored"]
fn output_changes_while_videos_play_leave_them_playing() {
    let sway = Sway::start("changes", &[(640, 360), (640, 360)]);
    let mut daemon = sway.daemon(&["--input", arg(&ball())]);
    sway.wait_for_state("HEADLESS-1", State::Playing);
    sway.wait_for_state("HEADLESS-2", State::Playing);

    let changes: [&[&str]; 6] = [
        &["output", "HEADLESS-1", "scale", "2"],
        &["output", "HEADLESS-2", "position", "2000", "0"],
        &["output", "HEADLESS-2", "disable"],
        &["output", "HEADLESS-2", "enable"],
        &["output", "HEADLESS-1", "power", "off"],
        &["output", "HEADLESS-1", "power", "on"],
    ];
    for change in changes {
        sway.msg(change);
        std::thread::sleep(Duration::from_millis(300));
        assert!(
            daemon.try_wait().is_none(),
            "the daemon ended after `swaymsg {}`",
            change.join(" ")
        );
    }
    let third = sway.create_output(640, 360, 4000);

    for output in ["HEADLESS-1", "HEADLESS-2", third.as_str()] {
        sway.wait_for_state(output, State::Playing);
        assert!(sway.moves(output), "the video on {output} stands still");
    }
    assert!(daemon.try_wait().is_none(), "the daemon is still running");
    assert_eq!(daemon.stop().code(), Some(0));
}

#[test]
#[ignore = "needs a headless sway: nix develop .#headless -c cargo test --test headless -- --ignored"]
fn a_video_pauses_behind_a_fullscreen_window() {
    let sway = Sway::start("fullscreen", &[(640, 360)]);
    // Only the pause: a covered video is not released meanwhile.
    let daemon = sway.daemon(&["--input", arg(&ball()), "--release-unseen-after", "0"]);
    sway.wait_for_state("HEADLESS-1", State::Playing);
    daemon.wait_for_log("following sway");
    let playing = daemon.cpu_over(Duration::from_secs(2));

    let window = sway.window("cover");
    sway.msg(&["[app_id=cover]", "fullscreen", "enable"]);
    let status = sway.wait_for_state("HEADLESS-1", State::Paused);
    assert!(status.hidden && !status.paused_by_user, "{status:?}");
    let paused = daemon.cpu_over(Duration::from_secs(2));
    assert!(
        paused * 4 <= playing && paused <= 10,
        "CPU ticks in 2 s: {playing} playing, {paused} paused"
    );

    drop(window);
    sway.wait_for_state("HEADLESS-1", State::Playing);
    assert!(sway.moves("HEADLESS-1"));

    // Toggled faster than the pause delay: never paused.
    let pauses = daemon.logged("pausing it");
    let _window = sway.window("flicker");
    for _ in 0..5 {
        sway.msg(&["[app_id=flicker]", "fullscreen", "enable"]);
        std::thread::sleep(Duration::from_millis(200));
        sway.msg(&["[app_id=flicker]", "fullscreen", "disable"]);
        std::thread::sleep(Duration::from_millis(200));
    }
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(daemon.logged("pausing it"), pauses, "{}", daemon.log());
    assert_eq!(sway.output_status("HEADLESS-1").state, State::Playing);
}

/// Asserts that `output` is still in `state` once a pause or a resume, had
/// one been decided, would have come.
fn stays(sway: &Sway, output: &str, state: State) {
    std::thread::sleep(policy_delay());
    let status = sway.output_status(output);
    assert_eq!(status.state, state, "{output}: {status:?}");
}

/// A pause comes a second after the event; half a second more for the rest.
fn policy_delay() -> Duration {
    veil::policy::PAUSE_DELAY + Duration::from_millis(500)
}

#[test]
#[ignore = "needs a headless sway: nix develop .#headless -c cargo test --test headless -- --ignored"]
fn windows_that_cover_the_output_pause_its_video() {
    let sway = Sway::start("covered", &[(640, 360)]);
    let daemon = sway.daemon(&[
        "--input",
        arg(&ball()),
        "--pause-on",
        "covered",
        "--release-unseen-after",
        "0",
    ]);
    sway.wait_for_state("HEADLESS-1", State::Playing);
    daemon.wait_for_log("following sway");

    // One tiled window fills the workspace, title bar included.
    let _left = sway.window("left");
    let status = sway.wait_for_state("HEADLESS-1", State::Paused);
    assert!(status.hidden && !status.paused_by_user, "{status:?}");

    // Two tiled windows, then one of them small and floating: the other one
    // fills the workspace alone. Never played in between.
    //
    // Each window is made floating, resized and moved by one `swaymsg`: sway
    // sends an event for `floating` but none for the resize or the move, so
    // with three the daemon could read the tree between them (it does 30 ms
    // after an event) and see the floating window at its first size, as a
    // slow CI runner did. One message runs whole before sway answers anyone.
    let _right = sway.window("right");
    let plays = daemon.logged("playing it");
    sway.msg(&["[app_id=left] floating enable, resize set 200 100, move position 0 0"]);
    stays(&sway, "HEADLESS-1", State::Paused);
    assert_eq!(daemon.logged("playing it"), plays, "{}", daemon.log());

    // Both floating and small: most of the output is seen.
    sway.msg(&["[app_id=right] floating enable, resize set 200 100, move position 400 250"]);
    sway.wait_for_state("HEADLESS-1", State::Playing);
    assert!(sway.moves("HEADLESS-1"));

    sway.msg(&["[app_id=right]", "floating", "disable"]);
    sway.wait_for_state("HEADLESS-1", State::Paused);

    // An empty workspace shows the wallpaper; the covered one hides it again.
    sway.msg(&["workspace", "2"]);
    sway.wait_for_state("HEADLESS-1", State::Playing);
    assert!(sway.moves("HEADLESS-1"));
    sway.msg(&["workspace", "1"]);
    sway.wait_for_state("HEADLESS-1", State::Paused);

    // A tabbed layout: the tab bar and the window still fill the output.
    sway.msg(&["[app_id=right]", "layout", "tabbed"]);
    stays(&sway, "HEADLESS-1", State::Paused);
    assert_eq!(daemon.stop().code(), Some(0));
}

/// The name of the workspace `output` shows.
fn workspace_of(sway: &Sway, output: &str) -> String {
    let outputs = sway.msg(&["-t", "get_outputs"]);
    outputs
        .as_array()
        .into_iter()
        .flatten()
        .find(|o| o["name"] == output)
        .and_then(|o| o["current_workspace"].as_str())
        .unwrap_or_else(|| panic!("no workspace on {output}: {outputs}"))
        .to_owned()
}

#[test]
#[ignore = "needs a headless sway: nix develop .#headless -c cargo test --test headless -- --ignored"]
fn the_pause_follows_workspaces_across_outputs() {
    let sway = Sway::start("workspaces", &[(640, 360), (640, 360)]);
    let daemon = sway.daemon(&["--input", arg(&ball()), "--release-unseen-after", "0"]);
    for output in ["HEADLESS-1", "HEADLESS-2"] {
        sway.wait_for_state(output, State::Playing);
    }
    daemon.wait_for_log("following sway");
    // sway numbers the workspaces in the order it set the outputs up, which
    // varies: take whichever HEADLESS-1 shows.
    sway.msg(&["focus", "output", "HEADLESS-1"]);
    let home = workspace_of(&sway, "HEADLESS-1");

    // `--pause-on fullscreen`, the default: a tiled window pauses nothing.
    let _window = sway.window("cover");
    stays(&sway, "HEADLESS-1", State::Playing);
    assert_eq!(daemon.logged("pausing it"), 0, "{}", daemon.log());

    sway.msg(&["[app_id=cover]", "fullscreen", "enable"]);
    sway.wait_for_state("HEADLESS-1", State::Paused);
    stays(&sway, "HEADLESS-2", State::Playing);

    // Another workspace on the same output, and back.
    sway.msg(&["workspace", "empty"]);
    sway.wait_for_state("HEADLESS-1", State::Playing);
    assert!(sway.moves("HEADLESS-1"));
    sway.msg(&["workspace", &home]);
    sway.wait_for_state("HEADLESS-1", State::Paused);

    // The workspace moves to the other output, and the pause with it.
    sway.msg(&["move", "workspace", "to", "output", "HEADLESS-2"]);
    sway.wait_for_state("HEADLESS-2", State::Paused);
    sway.wait_for_state("HEADLESS-1", State::Playing);
    assert!(sway.moves("HEADLESS-1"));

    // Fullscreen over every output.
    sway.msg(&["[app_id=cover]", "fullscreen", "disable"]);
    sway.wait_for_state("HEADLESS-2", State::Playing);
    sway.msg(&["[app_id=cover]", "fullscreen", "enable", "global"]);
    for output in ["HEADLESS-1", "HEADLESS-2"] {
        let status = sway.wait_for_state(output, State::Paused);
        assert!(status.hidden, "{output}: {status:?}");
    }
    // The window is tiled again on HEADLESS-2, and hides the video playing
    // there from the screenshots.
    sway.msg(&["[app_id=cover]", "fullscreen", "disable"]);
    for output in ["HEADLESS-1", "HEADLESS-2"] {
        sway.wait_for_state(output, State::Playing);
    }
    assert!(sway.moves("HEADLESS-1"));
    assert_eq!(daemon.stop().code(), Some(0));
}

#[test]
#[ignore = "needs a headless sway: nix develop .#headless -c cargo test --test headless -- --ignored"]
fn a_video_pauses_behind_a_fullscreen_window_on_hyprland() {
    let sway = Sway::start("hyprland", &[(640, 360)]);
    let hyprland = FakeHyprland::start(
        sway.dir(),
        format!("[{}]", hyprland::monitor("HEADLESS-1", 0, 640, 360)),
    );
    let daemon = sway.daemon_with(&["--input", arg(&ball())], FakeHyprland::env);
    sway.wait_for_state("HEADLESS-1", State::Playing);
    daemon.wait_for_log("following Hyprland");
    sway::wait_until("the daemon to follow the events", || {
        hyprland.followed().then_some(())
    });

    hyprland.set_clients(format!("[{}]", hyprland::fullscreen_window(0, 640, 360)));
    hyprland.event("fullscreen>>1");
    let status = sway.wait_for_state("HEADLESS-1", State::Paused);
    assert!(status.hidden, "{status:?}");

    hyprland.set_clients("[]".into());
    hyprland.event("fullscreen>>0");
    sway.wait_for_state("HEADLESS-1", State::Playing);
    assert!(sway.moves("HEADLESS-1"));
}

#[test]
#[ignore = "needs a headless sway: nix develop .#headless -c cargo test --test headless -- --ignored"]
fn a_locked_screen_and_a_powered_off_output_release_the_video() {
    let sway = Sway::start("unseen", &[(640, 360)]);
    let mut daemon = sway.daemon(&["--input", arg(&ball())]);
    sway.wait_for_state("HEADLESS-1", State::Playing);
    let fds = daemon.fds();

    let lock = sway.client("swaylock", &["--color", "000000"]);
    sway.wait_for_state("HEADLESS-1", State::Released);
    daemon.wait_for_log("has not been shown");
    let released = daemon.cpu_over(Duration::from_secs(2));
    assert!(released <= 2, "{released} CPU ticks in 2 s, released");
    // The pipeline is gone. Its streaming threads may stay a while, idle in
    // GLib's thread pool (under the names of their last task); its bus thread
    // and its descriptors (the plane's buffers among them) do not.
    let threads = daemon.thread_names();
    assert!(
        !threads.iter().any(|name| name == "veil-bus") && daemon.fds() < fds,
        "the pipeline is gone: threads {threads:?}, {} descriptors (playing: {fds})",
        daemon.fds()
    );

    // swaylock unlocks on SIGUSR1.
    lock.signal(Signal::USR1);
    assert!(lock.wait().success());
    sway.wait_for_state("HEADLESS-1", State::Playing);
    assert!(sway.moves("HEADLESS-1"));

    // Off for longer than the release delay: released, and started again at
    // power on. (A shorter power cycle is in
    // `output_changes_while_videos_play_leave_them_playing`.)
    sway.msg(&["output", "HEADLESS-1", "power", "off"]);
    sway.wait_for_state("HEADLESS-1", State::Released);
    sway.msg(&["output", "HEADLESS-1", "power", "on"]);
    sway.wait_for_state("HEADLESS-1", State::Playing);
    assert!(sway.moves("HEADLESS-1"));
    assert!(daemon.try_wait().is_none(), "the daemon survived power on");
}

#[test]
#[ignore = "needs a headless sway: nix develop .#headless -c cargo test --test headless -- --ignored"]
fn the_daemon_answers_every_command_and_error_code() {
    let sway = Sway::start("ipc", &[(640, 360)]);
    let mut daemon = sway.daemon(&[]);
    sway.wait_for_state("HEADLESS-1", State::Shown);
    let red = Media::png(64, 48, RED);
    let broken = Media::file("broken.png", b"\x89PNG\r\n\x1a\nthis is no picture");
    let empty = Media::file("empty.png", b"");

    let ok = |line: String| {
        let answer = sway.request(format!("{line}\n").as_bytes());
        assert_eq!(answer.outcome, Outcome::Ok, "{line}: {answer:?}");
        answer
    };
    let refused = |line: String, code: ErrorCode| {
        let answer = sway.request(format!("{line}\n").as_bytes());
        assert!(
            matches!(&answer.outcome, Outcome::Error { code: found, .. } if *found == code),
            "{line}: expected {code:?}, got {answer:?}"
        );
    };
    let quoted = |path: &std::path::Path| serde_json::to_string(arg(path)).expect("JSON string");

    ok(r#"{"cmd":"ping"}"#.into());
    let status: Status = result(ok(r#"{"cmd":"status"}"#.into()));
    assert_eq!(status.outputs.len(), 1);
    let outputs: OutputList = result(ok(r#"{"cmd":"outputs"}"#.into()));
    assert!(outputs
        .outputs
        .iter()
        .any(|output| output.name.as_deref() == Some("HEADLESS-1")));

    ok(format!(r#"{{"cmd":"set","input":{}}}"#, quoted(&red)));
    ok(format!(
        r##"{{"cmd":"set","input":{},"output":"HEADLESS-1","mode":"fit","bg_color":"#00ffff","persist":false}}"##,
        quoted(&red)
    ));
    assert_eq!(sway.corner("HEADLESS-1"), CYAN);
    refused(
        format!(
            r#"{{"cmd":"set","input":{},"output":"NOPE"}}"#,
            quoted(&red)
        ),
        ErrorCode::UnknownOutput,
    );
    refused(
        r#"{"cmd":"set","input":"/nonexistent/a.png"}"#.into(),
        ErrorCode::NotFound,
    );
    refused(
        r#"{"cmd":"set","input":"/tmp"}"#.into(),
        ErrorCode::UnsupportedMedia,
    );
    refused(
        format!(r#"{{"cmd":"set","input":{}}}"#, quoted(&empty)),
        ErrorCode::UnsupportedMedia,
    );
    refused(
        format!(r#"{{"cmd":"set","input":{}}}"#, quoted(&broken)),
        ErrorCode::Failed,
    );
    refused(
        r#"{"cmd":"set","input":"relative.png"}"#.into(),
        ErrorCode::InvalidRequest,
    );

    ok(format!(
        r#"{{"cmd":"clear","output":"HEADLESS-1","bg_color":"{}"}}"#,
        hex(MAGENTA)
    ));
    assert_eq!(sway.centre("HEADLESS-1"), MAGENTA);
    refused(
        r#"{"cmd":"clear","output":"NOPE"}"#.into(),
        ErrorCode::UnknownOutput,
    );

    ok(r#"{"cmd":"pause"}"#.into());
    assert!(sway.output_status("HEADLESS-1").paused_by_user);
    ok(r#"{"cmd":"resume","output":"HEADLESS-1"}"#.into());
    assert!(!sway.output_status("HEADLESS-1").paused_by_user);
    let toggled: Toggled = result(ok(r#"{"cmd":"toggle"}"#.into()));
    assert!(toggled.paused);
    let toggled: Toggled = result(ok(r#"{"cmd":"toggle","output":"HEADLESS-1"}"#.into()));
    assert!(!toggled.paused);
    for command in ["pause", "resume", "toggle"] {
        refused(
            format!(r#"{{"cmd":"{command}","output":"NOPE"}}"#),
            ErrorCode::UnknownOutput,
        );
    }

    refused("this is not JSON".into(), ErrorCode::InvalidRequest);
    refused(r#"{"cmd":"dance"}"#.into(), ErrorCode::InvalidRequest);
    refused(
        r#"{"cmd":"ping","loud":true}"#.into(),
        ErrorCode::InvalidRequest,
    );

    // Requests that queue behind a video: the second loses its only output
    // to the third before it is loaded, and the video loses it too.
    let mut first = sway.connect_to_daemon();
    let mut second = sway.connect_to_daemon();
    let mut third = sway.connect_to_daemon();
    for (stream, input) in [
        (&mut first, quoted(&ball())),
        (&mut second, quoted(&red)),
        (&mut third, quoted(&Media::png(64, 48, BLUE))),
    ] {
        stream
            .write_all(format!("{{\"cmd\":\"set\",\"input\":{input}}}\n").as_bytes())
            .expect("send a set");
    }
    assert_eq!(
        code(sway::read_response(&mut second)),
        Some(ErrorCode::Superseded)
    );
    assert_eq!(
        code(sway::read_response(&mut first)),
        Some(ErrorCode::Superseded)
    );
    assert_eq!(sway::read_response(&mut third).outcome, Outcome::Ok);
    assert_eq!(sway.centre("HEADLESS-1"), BLUE);

    let limits = ServerConfig::default();
    let mut long = vec![b'x'; limits.max_request_len + 1];
    long.push(b'\n');
    let answer = sway.request(&long);
    assert_eq!(code(answer), Some(ErrorCode::TooLarge));

    // A client that says nothing is sent away after the read timeout.
    let mut silent = sway.connect_to_daemon();
    assert_eq!(
        code(sway::read_response(&mut silent)),
        Some(ErrorCode::Timeout)
    );

    // Every place taken by a client that says nothing: the next is turned away.
    let idle: Vec<_> = (0..limits.max_connections)
        .map(|_| sway.connect_to_daemon())
        .collect();
    std::thread::sleep(Duration::from_millis(200));
    let mut one_too_many = sway.connect_to_daemon();
    assert_eq!(
        code(sway::read_response(&mut one_too_many)),
        Some(ErrorCode::Busy)
    );
    drop(idle);

    // `forbidden` needs a client of another user, which a test cannot be.
    ok(r#"{"cmd":"quit"}"#.into());
    assert_eq!(daemon.wait().code(), Some(0));
}

fn result<T: serde::de::DeserializeOwned>(answer: Response) -> T {
    serde_json::from_value(answer.result.expect("a result")).expect("the result's type")
}

fn code(answer: Response) -> Option<ErrorCode> {
    match answer.outcome {
        Outcome::Ok => None,
        Outcome::Error { code, .. } => Some(code),
    }
}

#[test]
#[ignore = "needs a headless sway: nix develop .#headless -c cargo test --test headless -- --ignored"]
fn saved_and_configured_wallpapers_come_back_after_a_restart() {
    let sway = Sway::start("restart", &[(640, 480), (640, 480)]);
    let mut daemon = sway.daemon(&[]);
    sway.wait_for_state("HEADLESS-2", State::Shown);
    sway.veil_ok(&["set", "--input", arg(&Media::png(64, 48, RED))]);
    sway.veil_ok(&[
        "set",
        "--input",
        arg(&Media::png(64, 48, BLUE)),
        "--output",
        "HEADLESS-2",
    ]);
    sway.veil_ok(&["quit"]);
    assert_eq!(daemon.wait().code(), Some(0));

    let daemon = sway.daemon(&[]);
    sway.wait_for_state("HEADLESS-2", State::Shown);
    assert_eq!(sway.centre("HEADLESS-1"), RED);
    assert_eq!(sway.centre("HEADLESS-2"), BLUE);

    // Killed: what was saved is all there is.
    daemon.signal(Signal::KILL);
    drop(daemon);
    let daemon = sway.daemon(&[]);
    sway.wait_for_state("HEADLESS-2", State::Shown);
    assert_eq!(sway.centre("HEADLESS-1"), RED);
    assert_eq!(sway.centre("HEADLESS-2"), BLUE);
    assert_eq!(daemon.stop().code(), Some(0));

    // The configuration file wins for the outputs it names.
    std::fs::create_dir_all(sway.config_file().parent().expect("a directory"))
        .expect("create the configuration directory");
    std::fs::write(
        sway.config_file(),
        format!(
            "[output.HEADLESS-1]\ninput = {}\n",
            serde_json::to_string(arg(&Media::png(64, 48, GREEN))).expect("a TOML string")
        ),
    )
    .expect("write the configuration file");
    let check = sway.veil(&["config", "check"]);
    assert!(
        check.status.success(),
        "{}",
        String::from_utf8_lossy(&check.stderr)
    );
    let daemon = sway.daemon(&[]);
    sway.wait_for_state("HEADLESS-2", State::Shown);
    assert_eq!(sway.centre("HEADLESS-1"), GREEN);
    assert_eq!(sway.centre("HEADLESS-2"), BLUE);
    assert_eq!(daemon.stop().code(), Some(0));
}

#[test]
#[ignore = "needs a headless sway: nix develop .#headless -c cargo test --test headless -- --ignored"]
fn a_video_that_cannot_start_does_not_become_the_default() {
    let sway = Sway::start("default", &[(640, 480)]);
    let mut daemon = sway.daemon(&[]);
    sway.wait_for_state("HEADLESS-1", State::Shown);
    let red = Media::png(64, 48, RED);
    sway.veil_ok(&["set", "--input", arg(&red)]);
    let default = || sway.status().default.and_then(|wallpaper| wallpaper.input);

    // Named like a video and nothing GStreamer can play: it loads, and fails
    // to start (it must not become the default).
    let broken = Media::file("cannot-play.webm", &[0x5a; 4096]);
    let refused = sway.veil(&["set", "--input", arg(&broken)]);
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    assert_eq!(sway.centre("HEADLESS-1"), RED);
    assert_eq!(default().as_deref(), Some(arg(&red)));
    // An output connected later gets the default: the picture.
    let added = sway.create_output(640, 480, 640);
    sway.wait_for_centre(&added, RED);

    // A video that plays is the default once it is shown.
    let clip = ball();
    sway.veil_ok(&["set", "--input", arg(&clip)]);
    assert_eq!(default().as_deref(), Some(arg(&clip)));
    sway.veil_ok(&["quit"]);
    assert_eq!(daemon.wait().code(), Some(0));
    let saved = std::fs::read_to_string(sway.state_file()).expect("read the state file");
    assert!(saved.contains(arg(&clip)), "{saved}");
    assert!(!saved.contains(arg(&broken)), "{saved}");
}

/// Writes the daemon's configuration file (the default one, in the test's
/// own `XDG_CONFIG_HOME`).
fn write_config(sway: &Sway, text: &str) {
    let file = sway.config_file();
    std::fs::create_dir_all(file.parent().expect("a directory"))
        .expect("create the configuration directory");
    std::fs::write(file, text).expect("write the configuration file");
}

/// A path or a colour as a TOML string.
fn toml(text: &str) -> String {
    serde_json::to_string(text).expect("a TOML string")
}

/// The colour a few pixels in from the left edge, half way down: the
/// picture with `fit` and a wide picture, the background with `center`.
fn left_middle(sway: &Sway, output: &str) -> sway::Rgb {
    let shot = sway.shot(output);
    shot.get_pixel(8, shot.height() / 2).0
}

#[test]
#[ignore = "needs a headless sway: nix develop .#headless -c cargo test --test headless -- --ignored"]
fn flags_the_configuration_file_and_set_each_decide_their_part() {
    let sway = Sway::start("config", &[(640, 480), (640, 480), (640, 480)]);
    // Wide pictures: `fit` leaves bars above and below, `fill` does not, and
    // `center` shows them small in the middle.
    let red = Media::png(64, 16, RED);
    let green = Media::png(64, 16, GREEN);
    let missing = sway.dir().join("missing.png");
    write_config(
        &sway,
        &format!(
            "[defaults]\nmode = \"fit\"\nbg_color = {}\n\n\
             [output.HEADLESS-1]\ninput = {}\n\n\
             [output.HEADLESS-2]\ninput = {}\nmode = \"fill\"\n\n\
             [output.HEADLESS-3]\ninput = {}\nbg_color = {}\n",
            toml(&hex(BLUE)),
            toml(arg(&red)),
            toml(arg(&green)),
            toml(arg(&missing)),
            toml(&hex(MAGENTA)),
        ),
    );

    // The file alone: its defaults, a section's own mode, and a picture that
    // is not there, which leaves its output in the section's colour.
    let mut daemon = sway.daemon(&[]);
    sway.wait_for_state("HEADLESS-1", State::Shown);
    sway.wait_for_state("HEADLESS-2", State::Shown);
    sway.wait_for_centre("HEADLESS-3", MAGENTA);
    assert_eq!(sway.centre("HEADLESS-1"), RED);
    assert_eq!(left_middle(&sway, "HEADLESS-1"), RED, "fit");
    assert_eq!(sway.corner("HEADLESS-1"), BLUE, "the file's bg_color");
    assert_eq!(sway.corner("HEADLESS-2"), GREEN, "the section's fill");
    assert_eq!(sway.corner("HEADLESS-3"), MAGENTA);
    assert!(daemon.log().contains(arg(&missing)), "{}", daemon.log());
    assert!(daemon.try_wait().is_none(), "the daemon runs on");

    // `veil set` for one output, then for all: the file's defaults are its
    // defaults too.
    sway.veil_ok(&[
        "set",
        "--input",
        arg(&Media::png(64, 48, YELLOW)),
        "--output",
        "HEADLESS-1",
    ]);
    assert_eq!(sway.corner("HEADLESS-1"), YELLOW);
    assert_eq!(
        sway.corner("HEADLESS-2"),
        GREEN,
        "another output keeps its own"
    );
    sway.veil_ok(&["set", "--input", arg(&Media::png(64, 16, YELLOW))]);
    for output in ["HEADLESS-1", "HEADLESS-2", "HEADLESS-3"] {
        assert_eq!(left_middle(&sway, output), YELLOW, "{output}: fit");
        assert_eq!(sway.corner(output), BLUE, "{output}: the file's bg_color");
    }
    sway.veil_ok(&["quit"]);
    assert_eq!(daemon.wait().code(), Some(0));

    // Flags win over the file's defaults, a section's own keys over flags,
    // and the file over what `veil set` saved.
    let daemon = sway.daemon(&["--mode", "center", "--bg-color", &hex(CYAN)]);
    sway.wait_for_state("HEADLESS-1", State::Shown);
    sway.wait_for_state("HEADLESS-2", State::Shown);
    sway.wait_for_centre("HEADLESS-3", MAGENTA);
    assert_eq!(sway.centre("HEADLESS-1"), RED);
    assert_eq!(left_middle(&sway, "HEADLESS-1"), CYAN, "center, --bg-color");
    assert_eq!(sway.corner("HEADLESS-2"), GREEN, "the section's fill");
    assert_eq!(sway.corner("HEADLESS-3"), MAGENTA, "the section's bg_color");
    assert_eq!(daemon.stop().code(), Some(0));
}

#[test]
#[ignore = "needs a headless sway: nix develop .#headless -c cargo test --test headless -- --ignored"]
fn the_outputs_of_the_file_and_of_the_flags() {
    let sway = Sway::start("outputs", &[(640, 480), (640, 480)]);
    let red = Media::png(64, 48, RED);
    write_config(
        &sway,
        &format!(
            "[defaults]\noutputs = [\"HEADLESS-1\", \"HEADLESS-3\"]\n\n\
             [output.\"*\"]\ninput = {}\n",
            toml(arg(&red)),
        ),
    );
    let drawn_on = || -> Vec<(String, bool, bool)> {
        let list: OutputList = result(sway.request(b"{\"cmd\":\"outputs\"}\n"));
        list.outputs
            .into_iter()
            .map(|o| (o.name.unwrap_or_default(), o.connected, o.wallpaper))
            .collect()
    };

    // The file's list: one output now, one awaited, and not the other.
    let mut daemon = sway.daemon(&[]);
    sway.wait_for_state("HEADLESS-1", State::Shown);
    assert_eq!(sway.centre("HEADLESS-1"), RED);
    assert_ne!(sway.centre("HEADLESS-2"), RED);
    let mut found = drawn_on();
    found.sort();
    assert_eq!(
        found,
        [
            ("HEADLESS-1".into(), true, true),
            ("HEADLESS-2".into(), true, false),
            ("HEADLESS-3".into(), false, true),
        ]
    );
    let refused = sway.veil(&["set", "--input", arg(&red), "--output", "HEADLESS-2"]);
    assert!(!refused.status.success(), "{refused:?}");
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("HEADLESS-2"),
        "{refused:?}"
    );

    // The awaited output, once connected, gets the file's wallpaper.
    let third = sway.create_output(640, 480, 1280);
    assert_eq!(third, "HEADLESS-3");
    sway.wait_for_centre(&third, RED);
    sway.veil_ok(&["quit"]);
    assert_eq!(daemon.wait().code(), Some(0));

    // `--output` replaces the file's list.
    let daemon = sway.daemon(&["--output", "HEADLESS-2"]);
    sway.wait_for_state("HEADLESS-2", State::Shown);
    assert_eq!(sway.centre("HEADLESS-2"), RED);
    for output in ["HEADLESS-1", "HEADLESS-3"] {
        assert_ne!(sway.centre(output), RED, "{output} is not drawn on");
    }
    let drawn: Vec<String> = drawn_on()
        .into_iter()
        .filter(|(_, _, wallpaper)| *wallpaper)
        .map(|(name, _, _)| name)
        .collect();
    assert_eq!(drawn, ["HEADLESS-2"]);
    assert_eq!(daemon.stop().code(), Some(0));
}

/// A service manager, as far as the daemon can tell: the socket of
/// `NOTIFY_SOCKET`. A thread reads what the daemon sends; when it reads
/// `READY=1` it asks the daemon for its status at once, so that the answer
/// shows the outputs as they were when the daemon said it was ready.
struct FakeManager {
    path: std::path::PathBuf,
    heard: std::sync::Arc<std::sync::Mutex<Vec<(std::time::Instant, String)>>>,
    at_ready: std::sync::mpsc::Receiver<Status>,
}

impl FakeManager {
    fn start(sway: &Sway) -> Self {
        let path = sway.dir().join("notify.sock");
        let socket = std::os::unix::net::UnixDatagram::bind(&path).expect("bind NOTIFY_SOCKET");
        let heard = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let (ready, at_ready) = std::sync::mpsc::channel();
        let control = sway.socket();
        let log = heard.clone();
        std::thread::spawn(move || {
            let mut buffer = [0u8; 4096];
            while let Ok(length) = socket.recv(&mut buffer) {
                let message = String::from_utf8_lossy(&buffer[..length]).into_owned();
                // Logged first: whoever gets the status counts this message.
                log.lock()
                    .expect("the log")
                    .push((std::time::Instant::now(), message.clone()));
                if message.lines().any(|line| line == "READY=1") {
                    let mut stream = std::os::unix::net::UnixStream::connect(&control)
                        .expect("connect to the daemon");
                    stream
                        .write_all(b"{\"cmd\":\"status\"}\n")
                        .expect("ask for the status");
                    let _ = ready.send(result(sway::read_response(&mut stream)));
                }
            }
        });
        Self {
            path,
            heard,
            at_ready,
        }
    }

    /// How many messages had a line `line`, since `since`.
    fn count(&self, line: &str, since: std::time::Instant) -> usize {
        self.heard
            .lock()
            .expect("the log")
            .iter()
            .filter(|(at, message)| *at >= since && message.lines().any(|l| l == line))
            .count()
    }

    fn messages(&self) -> String {
        let heard = self.heard.lock().expect("the log");
        heard
            .iter()
            .map(|(_, message)| message.replace('\n', " | "))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

#[test]
#[ignore = "needs a headless sway: nix develop .#headless -c cargo test --test headless -- --ignored"]
fn the_service_manager_hears_ready_the_watchdog_and_the_end() {
    let mut sway = Sway::start("systemd", &[(640, 360), (640, 360)]);
    let manager = FakeManager::start(&sway);
    // A watchdog of 400 ms: a ping every 200 ms.
    let notify = |command: &mut std::process::Command| {
        command
            .env("NOTIFY_SOCKET", &manager.path)
            .env("WATCHDOG_USEC", "400000");
    };

    // Ready once both outputs show their first frame, not before.
    let start = std::time::Instant::now();
    let mut daemon = sway.daemon_with(&["--input", arg(&ball())], notify);
    let status = manager
        .at_ready
        .recv_timeout(sway::PATIENCE)
        .unwrap_or_else(|_| panic!("no READY=1:\n{}", manager.messages()));
    for output in ["HEADLESS-1", "HEADLESS-2"] {
        let at_ready = sway::output_of(&status, output);
        assert_eq!(at_ready.state, State::Playing, "{output}: {at_ready:?}");
    }
    assert_eq!(manager.count("READY=1", start), 1);

    // The event loop pings the watchdog at half its timeout.
    let since = std::time::Instant::now();
    std::thread::sleep(Duration::from_secs(2));
    let pings = manager.count("WATCHDOG=1", since);
    assert!((6..=14).contains(&pings), "{pings} pings in 2 s");
    // A stopped loop pings no more (systemd then kills and restarts it).
    daemon.signal(Signal::STOP);
    let since = std::time::Instant::now();
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(manager.count("WATCHDOG=1", since), 0);
    daemon.signal(Signal::CONT);

    // `veil quit`: STOPPING=1, and status 0, which the unit does not restart.
    sway.veil_ok(&["quit"]);
    assert_eq!(daemon.wait().code(), Some(0));
    assert_eq!(
        manager.count("STOPPING=1", since),
        1,
        "{}",
        manager.messages()
    );

    // A compositor that is gone: status 5, which the unit does not restart
    // either (a crash, a status 1 or a signal, it does).
    let red = Media::png(64, 36, RED);
    let mut daemon = sway.daemon_with(&["--input", arg(&red)], notify);
    sway.wait_for_state("HEADLESS-1", State::Shown);
    sway.kill();
    assert_eq!(
        daemon.wait().code(),
        Some(i32::from(veil::error::EXIT_COMPOSITOR_GONE)),
        "{}",
        daemon.log()
    );
}

/// The environment of a daemon whose GStreamer has the dev shell's plugin
/// sets but those whose directory names contain one of `without`
/// (`gst-plugins-good-`), and a registry of its own named `registry`, so
/// that what it finds stays out of the other tests' registry.
fn plugins_without(sway: &Sway, registry: &str, without: &[&str]) -> Vec<(String, String)> {
    let path = std::env::var("GST_PLUGIN_SYSTEM_PATH_1_0")
        .expect("GST_PLUGIN_SYSTEM_PATH_1_0 (run the tests in the dev shell)");
    let all: Vec<&str> = path.split(':').collect();
    let kept: Vec<&str> = all
        .iter()
        .copied()
        .filter(|dir| !without.iter().any(|name| dir.contains(name)))
        .collect();
    assert_eq!(
        kept.len() + without.len(),
        all.len(),
        "{without:?} in {path}"
    );
    plugin_env(sway, registry, &kept.join(":"))
}

/// GStreamer's plugin path `path` and a registry of its own named
/// `registry`, in the test's directory.
fn plugin_env(sway: &Sway, registry: &str, path: &str) -> Vec<(String, String)> {
    let registry = sway.dir().join(registry).display().to_string();
    vec![
        ("GST_PLUGIN_SYSTEM_PATH_1_0".into(), path.into()),
        ("GST_REGISTRY_1_0".into(), registry.clone()),
        ("GST_REGISTRY".into(), registry),
    ]
}

/// Gives `command` the variables of `env`, and no other plugin path.
fn with_env(env: &[(String, String)]) -> impl FnOnce(&mut std::process::Command) + '_ {
    move |command| {
        command
            .env_remove("GST_PLUGIN_PATH")
            .env_remove("GST_PLUGIN_PATH_1_0")
            .env_remove("GST_PLUGIN_SYSTEM_PATH")
            .envs(env.iter().map(|(name, value)| (name, value)));
    }
}

fn stderr_of(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
#[ignore = "needs a headless sway: nix develop .#headless -c cargo test --test headless -- --ignored"]
fn a_missing_plugin_set_fails_as_the_guide_says() {
    let sway = Sway::start("plugins", &[(640, 360)]);
    let clip = ball();
    let red = Media::png(64, 36, RED);

    // Without gst-plugins-base there is no player: the daemon stops (1).
    let env = plugins_without(&sway, "no-base.bin", &["gst-plugins-base-"]);
    let mut daemon = sway.spawn_daemon(&["--input", arg(&clip)], with_env(&env));
    assert_eq!(daemon.wait().code(), Some(1), "{}", daemon.log());
    assert!(
        daemon
            .log()
            .contains("Failed to find element factory with name 'playbin'"),
        "{}",
        daemon.log()
    );

    // Without gst-plugins-good there is no WebM demuxer: a picture shows,
    // `veil set` of the clip fails and the picture stays.
    let env = plugins_without(&sway, "no-good.bin", &["gst-plugins-good-"]);
    let daemon = sway.daemon_with(&["--input", arg(&red)], with_env(&env));
    sway.wait_for_centre("HEADLESS-1", RED);
    let refused = sway.veil(&["set", "--input", arg(&clip)]);
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    assert!(
        stderr_of(&refused).contains("Your GStreamer installation is missing a plug-in."),
        "{refused:?}"
    );
    assert!(
        daemon
            .log()
            .contains("No decoder available for type 'video/webm'"),
        "{}",
        daemon.log()
    );
    assert_eq!(sway.centre("HEADLESS-1"), RED);
    assert_eq!(daemon.stop().code(), Some(0));
    // Started with the clip, the daemon runs on, in the background colour.
    let daemon = sway.daemon_with(
        &["--input", arg(&clip), "--bg-color", &hex(BLUE)],
        with_env(&env),
    );
    sway.wait_for_state("HEADLESS-1", State::Stopped);
    assert_eq!(sway.centre("HEADLESS-1"), BLUE);
    assert_eq!(daemon.stop().code(), Some(0));

    // Without gst-plugins-bad: pictures, and VP8 decoded in software.
    let env = plugins_without(&sway, "no-bad.bin", &["gst-plugins-bad-"]);
    let daemon = sway.daemon_with(&["--input", arg(&red)], with_env(&env));
    sway.wait_for_centre("HEADLESS-1", RED);
    sway.veil_ok(&["set", "--input", arg(&clip)]);
    sway.wait_for_state("HEADLESS-1", State::Playing);
    assert!(sway.moves("HEADLESS-1"));
    assert!(daemon.log().contains("(software)"), "{}", daemon.log());
    assert_eq!(daemon.stop().code(), Some(0));

    // Every set, and every VP8 decoder ranked out: the type in the warning
    // names what is missing.
    let mut env = plugins_without(&sway, "no-vp8.bin", &[]);
    env.push((
        "GST_PLUGIN_FEATURE_RANK".into(),
        "vp8dec:0,vavp8dec:0,nvvp8dec:0,avdec_vp8:0".into(),
    ));
    let daemon = sway.daemon_with(&["--input", arg(&red)], with_env(&env));
    sway.wait_for_centre("HEADLESS-1", RED);
    let refused = sway.veil(&["set", "--input", arg(&clip)]);
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    assert!(
        daemon
            .log()
            .contains("No decoder available for type 'video/x-vp8"),
        "{}",
        daemon.log()
    );
    assert_eq!(daemon.stop().code(), Some(0));
}

#[test]
#[ignore = "needs a headless sway: nix develop .#headless -c cargo test --test headless -- --ignored"]
fn a_stale_registry_keeps_a_plugin_out_until_it_is_deleted() {
    let sway = Sway::start("registry", &[(640, 360)]);
    let clip = ball();
    let red = Media::png(64, 36, RED);

    // gst-plugins-base copied, with its files' times, and the plugin of
    // `playbin` damaged without changing its size or time.
    let path = std::env::var("GST_PLUGIN_SYSTEM_PATH_1_0").expect("the dev shell's plugin path");
    let base = path
        .split(':')
        .find(|dir| dir.contains("gst-plugins-base-"))
        .expect("gst-plugins-base on the plugin path");
    let copy = sway.dir().join("base");
    let copied = std::process::Command::new("cp")
        .args(["-rp", base])
        .arg(&copy)
        .status()
        .expect("run cp");
    assert!(copied.success());
    // Files from the Nix store are read-only, and so is their copy.
    let writable = std::process::Command::new("chmod")
        .args(["-R", "u+w"])
        .arg(&copy)
        .status()
        .expect("run chmod");
    assert!(writable.success());
    let plugin = copy.join("libgstplayback.so");
    let original = std::path::Path::new(base).join("libgstplayback.so");
    let size = std::fs::metadata(&original).expect("the plugin").len();
    let replace = |with: &dyn Fn(&std::path::Path)| {
        let _ = std::fs::remove_file(&plugin);
        with(&plugin);
        let touched = std::process::Command::new("touch")
            .arg("-r")
            .arg(&original)
            .arg(&plugin)
            .status()
            .expect("run touch");
        assert!(touched.success());
    };
    replace(&|file| {
        std::fs::write(file, vec![0x5a; usize::try_from(size).expect("a size")])
            .expect("write the damaged plugin");
    });
    let kept: Vec<String> = path
        .split(':')
        .map(|dir| {
            if dir == base {
                copy.display().to_string()
            } else {
                dir.to_owned()
            }
        })
        .collect();
    let env = plugin_env(&sway, "stale.bin", &kept.join(":"));
    let refuses_the_clip = |what: &str| {
        let daemon = sway.daemon_with(&["--input", arg(&red)], with_env(&env));
        sway.wait_for_centre("HEADLESS-1", RED);
        let refused = sway.veil(&["set", "--input", arg(&clip)]);
        assert_eq!(refused.status.code(), Some(1), "{what}: {refused:?}");
        assert!(
            stderr_of(&refused).contains("Failed to find element factory with name 'playbin'"),
            "{what}: {refused:?}\n{}",
            daemon.log()
        );
        assert_eq!(sway.centre("HEADLESS-1"), RED);
        assert_eq!(daemon.stop().code(), Some(0));
    };
    refuses_the_clip("damaged");

    // Repaired byte for byte: the registry still has it as failed.
    replace(&|file| {
        std::fs::copy(&original, file).expect("copy the plugin back");
    });
    refuses_the_clip("repaired, with the old registry");

    // The registry deleted: the next start scans the plugin again.
    std::fs::remove_file(sway.dir().join("stale.bin")).expect("delete the registry");
    let daemon = sway.daemon_with(&["--input", arg(&clip)], with_env(&env));
    sway.wait_for_state("HEADLESS-1", State::Playing);
    assert!(sway.moves("HEADLESS-1"));
    assert_eq!(daemon.stop().code(), Some(0));
}

#[test]
#[ignore = "needs a headless sway: nix develop .#headless -c cargo test --test headless -- --ignored"]
fn another_wallpaper_program_started_later_stays_on_top() {
    let sway = Sway::start("another", &[(640, 360)]);
    let daemon = sway.daemon(&["--input", arg(&Media::png(64, 36, RED))]);
    sway.wait_for_centre("HEADLESS-1", RED);

    // Another program on the background layer, started later: here a second
    // veil, with a runtime directory and a state of its own.
    let other_dir = sway.dir().join("other");
    std::fs::create_dir_all(&other_dir).expect("create the other runtime directory");
    let socket = sway.wayland_socket();
    let other = sway.spawn_daemon(&["--input", arg(&Media::png(64, 36, BLUE))], |command| {
        command
            .env("XDG_RUNTIME_DIR", &other_dir)
            .env("XDG_STATE_HOME", other_dir.join("state"))
            .env("WAYLAND_DISPLAY", &socket)
            .env_remove("SWAYSOCK");
    });
    sway.wait_for_centre("HEADLESS-1", BLUE);

    // `veil set` succeeds and veil says it shows the picture, which stays
    // under the other program's.
    let green = Media::png(64, 36, GREEN);
    sway.veil_ok(&["set", "--input", arg(&green)]);
    let status = sway.wait_for_state("HEADLESS-1", State::Shown);
    assert_eq!(status.wallpaper.input.as_deref(), Some(arg(&green)));
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(sway.centre("HEADLESS-1"), BLUE);

    // With the other program gone, veil's picture is seen.
    assert_eq!(other.stop().code(), Some(0));
    sway.wait_for_centre("HEADLESS-1", GREEN);
    assert_eq!(daemon.stop().code(), Some(0));
}

#[test]
#[ignore = "needs a headless sway: nix develop .#headless -c cargo test --test headless -- --ignored"]
fn output_names_that_are_not_there_fail_as_the_guide_says() {
    let sway = Sway::start("names", &[(640, 360)]);

    // An output that is not there, or a name in the wrong case: no start.
    for name in ["DP-9", "headless-1"] {
        let mut daemon = sway.spawn_daemon(&["--output", name], |_| {});
        assert_eq!(daemon.wait().code(), Some(1), "{}", daemon.log());
        let message = format!("Output '{name}' was not found; available outputs: HEADLESS-1");
        assert!(daemon.log().contains(&message), "{}", daemon.log());
    }

    // One that is there and one that is not: the daemon waits for it.
    let daemon = sway.daemon(&["--output", "DP-9", "--output", "HEADLESS-1"]);
    daemon.wait_for_log("output DP-9 not connected; waiting for it (connected: HEADLESS-1)");
    assert_eq!(daemon.stop().code(), Some(0));

    // A command for an output the daemon does not draw on.
    let daemon = sway.daemon(&[]);
    for command in [
        &[
            "set",
            "--input",
            arg(&Media::png(64, 36, RED)),
            "--output",
            "DP-9",
        ][..],
        &["clear", "--output", "DP-9"],
        &["pause", "--output", "DP-9"],
    ] {
        let refused = sway.veil(command);
        assert_eq!(refused.status.code(), Some(1), "{command:?}: {refused:?}");
        assert!(
            stderr_of(&refused)
                .contains("output 'DP-9' is not driven by this daemon; it draws on HEADLESS-1"),
            "{command:?}: {refused:?}"
        );
    }
    assert_eq!(daemon.stop().code(), Some(0));
}

/// The centre of the bright pixels of `shot`: where the ball of
/// `videotestsrc pattern=ball` is.
fn ball_centre(shot: &image::RgbImage) -> (f64, f64) {
    let (mut sum_x, mut sum_y, mut count) = (0.0, 0.0, 0.0);
    for (x, y, pixel) in shot.enumerate_pixels() {
        if pixel.0.iter().all(|&channel| channel > 128) {
            sum_x += f64::from(x);
            sum_y += f64::from(y);
            count += 1.0;
        }
    }
    assert!(count > 0.0, "no ball on screen");
    (sum_x / count, sum_y / count)
}

#[test]
#[ignore = "needs a headless sway: nix develop .#headless -c cargo test --test headless -- --ignored"]
fn a_video_goes_on_where_it_was_when_its_output_comes_back() {
    let sway = Sway::start("comeback", &[(640, 360)]);
    let daemon = sway.daemon(&["--input", arg(&ball()), "--release-unseen-after", "2"]);
    sway.wait_for_state("HEADLESS-1", State::Playing);
    std::thread::sleep(Duration::from_millis(1500));
    // Paused by hand: the frame on screen is the one the video is at.
    sway.veil_ok(&["pause"]);
    sway.wait_for_state("HEADLESS-1", State::Paused);
    std::thread::sleep(Duration::from_millis(300));
    let before = sway.shot("HEADLESS-1");

    // Away for a moment: the same frame when it is back, not the first one.
    sway.msg(&["output", "HEADLESS-1", "disable"]);
    sway.wait_for_state("HEADLESS-1", State::Disconnected);
    sway.msg(&["output", "HEADLESS-1", "enable"]);
    sway.wait_for_state("HEADLESS-1", State::Paused);
    // The ball where it was, give or take the one frame that the compositor
    // may not have drawn while the video paused; from the start it is a
    // ball's width away.
    let (was, is) = (ball_centre(&before), ball_centre(&sway.shot("HEADLESS-1")));
    let moved = ((was.0 - is.0).powi(2) + (was.1 - is.1).powi(2)).sqrt();
    assert!(moved <= 8.0, "the ball was at {was:?} and is at {is:?}");
    assert_eq!(daemon.logged("the video goes on at"), 1, "{}", daemon.log());
    sway.veil_ok(&["resume"]);
    sway.wait_for_state("HEADLESS-1", State::Playing);
    assert!(sway.moves("HEADLESS-1"));

    // Away for longer than an unseen video is kept: let go, and started
    // again when the output is back.
    sway.msg(&["output", "HEADLESS-1", "disable"]);
    sway.wait_for_state("HEADLESS-1", State::Disconnected);
    daemon.wait_for_log("starts again from the beginning when the output is back");
    sway.msg(&["output", "HEADLESS-1", "enable"]);
    sway.wait_for_state("HEADLESS-1", State::Playing);
    assert!(sway.moves("HEADLESS-1"));
    assert_eq!(daemon.logged("the video goes on at"), 1, "{}", daemon.log());
    assert_eq!(daemon.stop().code(), Some(0));
}
