//! `hangar --patina-module` as Patina starts it: it says hello, draws a first frame when asked,
//! and quits when told to or when Patina goes away. Each run gets a home of its own, so the
//! user's real Hangar database and config are never opened.

use hangar::module::{self, FromModule, ToModule};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn temp_home(name: &str) -> PathBuf {
    let home =
        std::env::temp_dir().join(format!("hangar-module-test-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).unwrap();
    home
}

fn start(home: &Path) -> Child {
    Command::new(env!("CARGO_BIN_EXE_hangar"))
        .arg(module::ARG)
        // Every variable Hangar finds its data folder and the AI tools' logs through.
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("APPDATA", home.join("appdata"))
        .env("LOCALAPPDATA", home.join("localappdata"))
        .env("XDG_DATA_HOME", home.join("share"))
        .env("HERMES_HOME", home.join("hermes"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("hangar starts")
}

fn send(child: &mut Child, message: &ToModule) {
    module::write_frame(child.stdin.as_mut().unwrap(), &module::encode(message)).unwrap();
}

fn hello(child: &mut Child, protocol: u32) {
    send(
        child,
        &ToModule::Hello {
            protocol,
            patina: "0.0.0-test".to_string(),
        },
    );
}

fn next(child: &mut Child) -> (Vec<u8>, FromModule) {
    let bytes = module::read_frame(child.stdout.as_mut().unwrap())
        .unwrap()
        .expect("a message");
    let message = module::decode(&bytes).unwrap();
    (bytes, message)
}

fn next_output(child: &mut Child) -> (Vec<u8>, Box<module::Output>) {
    loop {
        match next(child) {
            (bytes, FromModule::Output(output)) => return (bytes, output),
            // Background work (the launch scan) asking for frames may come first.
            (_, FromModule::Repaint { .. }) => {}
            (_, FromModule::Hello { .. }) => panic!("a second hello"),
            (_, FromModule::Dialog(_)) => panic!("asks for no file panel"),
        }
    }
}

fn ends_within(child: &mut Child, limit: Duration) -> bool {
    let until = Instant::now() + limit;
    while Instant::now() < until {
        if child.try_wait().unwrap().is_some() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = child.kill();
    let _ = child.wait();
    false
}

fn frame(time: f64) -> ToModule {
    ToModule::Frame(Box::new(module::Frame {
        input: eframe::egui::RawInput {
            screen_rect: Some(eframe::egui::Rect::from_min_size(
                eframe::egui::Pos2::ZERO,
                eframe::egui::vec2(1400.0, 860.0),
            )),
            time: Some(time),
            ..Default::default()
        },
        pixels_per_point: 2.0,
        visuals: Some(eframe::egui::Visuals::dark()),
        active: true,
    }))
}

#[test]
fn answers_hello_and_draws_a_first_frame() {
    let home = temp_home("frame");
    let mut child = start(&home);
    hello(&mut child, module::PROTOCOL);
    let (bytes, said) = next(&mut child);
    assert_eq!(module::hello_protocol(&bytes), Some(module::PROTOCOL));
    let FromModule::Hello { name, version, .. } = said else {
        panic!("the first message is a hello")
    };
    assert_eq!(name, "Hangar");
    assert_eq!(version, env!("CARGO_PKG_VERSION"));

    let sent = Instant::now();
    send(&mut child, &frame(0.0));
    let (bytes, mut output) = next_output(&mut child);
    eprintln!(
        "first frame: {} bytes, {} meshes, round trip {:?}",
        bytes.len(),
        output.meshes.len(),
        sent.elapsed()
    );
    assert!(output.drawn);
    assert!(!output.meshes.is_empty());
    // The font atlas comes with the first frame.
    assert!(!output.textures.set.is_empty());
    // Embedded: the Hangar and Project menus, no View; the host owns the theme and the window.
    let menus = output.menus.take().expect("menus with the first frame");
    let titles: Vec<&str> = menus.iter().map(|m| m.title.as_str()).collect();
    assert_eq!(titles, ["Hangar", "Project"]);

    // A second frame with nothing new: no menus again.
    send(&mut child, &frame(0.1));
    let (_, output) = next_output(&mut child);
    assert!(output.menus.is_none());

    // A section that is not on screen does its background work and draws nothing.
    let ToModule::Frame(mut hidden) = frame(0.2) else {
        unreachable!()
    };
    hidden.active = false;
    send(&mut child, &ToModule::Frame(hidden));
    let (_, output) = next_output(&mut child);
    assert!(!output.drawn);
    assert!(output.meshes.is_empty());

    send(&mut child, &ToModule::Quit);
    assert!(ends_within(&mut child, Duration::from_secs(5)));

    // The database was made in the temporary home, wherever this system keeps it.
    let made = [
        home.join("Library/Application Support/hangar"),
        home.join("appdata/hangar"),
        home.join("share/hangar"),
    ]
    .iter()
    .any(|dir| dir.join("hangar.db").exists());
    assert!(made, "no hangar.db under {}", home.display());
    let _ = std::fs::remove_dir_all(home);
}

#[test]
fn quits_when_patina_goes_away() {
    let home = temp_home("gone");
    let mut child = start(&home);
    hello(&mut child, module::PROTOCOL);
    let _ = next(&mut child);
    drop(child.stdin.take());
    assert!(ends_within(&mut child, Duration::from_secs(5)));
    let _ = std::fs::remove_dir_all(home);
}

#[test]
fn leaves_a_patina_of_another_protocol() {
    let home = temp_home("protocol");
    let mut child = start(&home);
    hello(&mut child, module::PROTOCOL + 1);
    // It still says who it is, so that Patina can say which side needs an update.
    let (bytes, _) = next(&mut child);
    assert_eq!(module::hello_protocol(&bytes), Some(module::PROTOCOL));
    assert!(ends_within(&mut child, Duration::from_secs(5)));
    let _ = std::fs::remove_dir_all(home);
}
