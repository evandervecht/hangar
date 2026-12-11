//! The Patina module protocol: an app started with `--patina-module` draws inside the Patina
//! window from a process of its own. Patina sends it input and the look, it sends back what to
//! paint, its menus and its links. This file is the same in Patina and in every app that can be
//! a module: change it in all of them at once, and bump `PROTOCOL` when the messages change.
//!
//! The messages go over stdin and stdout (stderr is for logs), each as a little-endian `u32`
//! length followed by that many bytes of postcard, a compact serde format.

use eframe::egui;
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, channel};

/// The version of the messages below. Patina and a module only talk when theirs are equal.
pub const PROTOCOL: u32 = 1;

/// The argument that starts an app as a module instead of a window.
pub const ARG: &str = "--patina-module";

/// A frame larger than this is refused rather than allocated: a full font atlas is far below.
pub const MAX_FRAME: usize = 256 * 1024 * 1024;

/// What one app asks another to show; Patina decides which app answers.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Link {
    /// Disk usage of this folder (RustDU).
    DiskUsage(PathBuf),
    /// The processes using this folder (Redline).
    Processes(PathBuf),
    /// One process (Redline).
    Process(i32),
    /// The project this folder belongs to (Hangar).
    Project(PathBuf),
    /// Whether this folder exists anywhere else (Spare).
    Backup(PathBuf),
}

/// What a jump to a module asks it to show.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Request {
    Folder(PathBuf),
    Pid(i32),
    Search(String),
}

/// A menu as data, the same shape as `menu::Menu`, which has no serde of its own.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Menu {
    pub title: String,
    pub items: Vec<MenuItem>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum MenuItem {
    Action {
        id: String,
        label: String,
        enabled: bool,
        checked: Option<bool>,
        shortcut: Option<egui::KeyboardShortcut>,
    },
    Submenu(Menu),
    Separator,
}

pub fn menus_to_wire(menus: &[crate::menu::Menu]) -> Vec<Menu> {
    fn item(item: &crate::menu::MenuItem) -> MenuItem {
        match item {
            crate::menu::MenuItem::Action {
                id,
                label,
                enabled,
                checked,
                shortcut,
            } => MenuItem::Action {
                id: id.clone(),
                label: label.clone(),
                enabled: *enabled,
                checked: *checked,
                shortcut: *shortcut,
            },
            crate::menu::MenuItem::Submenu(menu) => {
                MenuItem::Submenu(menus_to_wire(std::slice::from_ref(menu)).remove(0))
            }
            crate::menu::MenuItem::Separator => MenuItem::Separator,
        }
    }
    menus
        .iter()
        .map(|menu| Menu {
            title: menu.title.clone(),
            items: menu.items.iter().map(item).collect(),
        })
        .collect()
}

pub fn menus_from_wire(menus: Vec<Menu>) -> Vec<crate::menu::Menu> {
    fn item(item: MenuItem) -> crate::menu::MenuItem {
        match item {
            MenuItem::Action {
                id,
                label,
                enabled,
                checked,
                shortcut,
            } => crate::menu::MenuItem::Action {
                id,
                label,
                enabled,
                checked,
                shortcut,
            },
            MenuItem::Submenu(menu) => {
                crate::menu::MenuItem::Submenu(menus_from_wire(vec![menu]).remove(0))
            }
            MenuItem::Separator => crate::menu::MenuItem::Separator,
        }
    }
    menus
        .into_iter()
        .map(|menu| crate::menu::Menu {
            title: menu.title,
            items: menu.items.into_iter().map(item).collect(),
        })
        .collect()
}

/// Patina to a module.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum ToModule {
    /// Always the first message and always variant 0 with `protocol` first, so that any
    /// version can read the protocol of any other.
    Hello {
        protocol: u32,
        patina: String,
    },
    Frame(Box<Frame>),
    MenuAction(String),
    Open(Request),
    Quit,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Frame {
    /// The module's area at origin 0,0, with the events that belong to it.
    pub input: egui::RawInput,
    pub pixels_per_point: f32,
    /// Patina's look, sent when it changed: a module never sets its own.
    pub visuals: Option<egui::Visuals>,
    /// Its section is on screen. When not, the module only does its background work.
    pub active: bool,
}

/// A module to Patina.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum FromModule {
    /// Same rule as `ToModule::Hello`.
    Hello {
        protocol: u32,
        name: String,
        version: String,
    },
    Output(Box<Output>),
    /// Background work wants a frame within this many milliseconds.
    Repaint {
        after_ms: u64,
    },
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Output {
    /// False for a frame that was not on screen: keep showing the last one drawn.
    pub drawn: bool,
    /// Tessellated meshes in points, each with its clip rectangle.
    pub meshes: Vec<(egui::Rect, egui::epaint::Mesh)>,
    pub textures: egui::TexturesDelta,
    pub cursor: egui::CursorIcon,
    /// Copied text, links to open and the like.
    pub commands: Vec<egui::OutputCommand>,
    pub ime: Option<egui::output::IMEOutput>,
    /// None: no frame is needed until there is input.
    pub repaint_after_ms: Option<u64>,
    /// Sent when they changed since the last output.
    pub menus: Option<Vec<Menu>>,
    pub links: Vec<Link>,
}

// egui insists that texture changes are applied before they are dropped; an output that is
// only passed on (encoded, or dropped by a side that is going away) has been handled.
impl Drop for Output {
    fn drop(&mut self) {
        self.textures.clear();
    }
}

pub fn encode<T: Serialize>(message: &T) -> Vec<u8> {
    // Every type here serializes; an error would be a bug in this file.
    postcard::to_allocvec(message).expect("protocol messages serialize")
}

pub fn decode<'a, T: Deserialize<'a>>(bytes: &'a [u8]) -> Result<T, String> {
    postcard::from_bytes(bytes).map_err(|e| format!("unreadable message: {e}"))
}

/// The protocol of a hello from either side, whatever version sent it.
pub fn hello_protocol(bytes: &[u8]) -> Option<u32> {
    match postcard::take_from_bytes::<(u32, u32)>(bytes) {
        Ok(((0, protocol), _)) => Some(protocol),
        _ => None,
    }
}

pub fn write_frame(out: &mut impl Write, bytes: &[u8]) -> std::io::Result<()> {
    if bytes.len() > MAX_FRAME {
        return Err(std::io::Error::other("message too large"));
    }
    out.write_all(&(bytes.len() as u32).to_le_bytes())?;
    out.write_all(bytes)?;
    out.flush()
}

/// The next message; None when the other side closed the pipe between two messages.
pub fn read_frame(input: &mut impl Read) -> std::io::Result<Option<Vec<u8>>> {
    let mut len = [0u8; 4];
    let mut got = 0;
    while got < 4 {
        match input.read(&mut len[got..])? {
            0 if got == 0 => return Ok(None),
            0 => return Err(std::io::ErrorKind::UnexpectedEof.into()),
            n => got += n,
        }
    }
    let len = u32::from_le_bytes(len) as usize;
    if len > MAX_FRAME {
        return Err(std::io::Error::other(format!(
            "message of {len} bytes refused"
        )));
    }
    let mut bytes = vec![0u8; len];
    input.read_exact(&mut bytes)?;
    Ok(Some(bytes))
}

/// What Patina needs from an app it runs as a module, as `Part` is for a compiled-in one.
pub trait Module {
    /// Background work for every frame; `active` while its section is on screen.
    fn logic(&mut self, ctx: &egui::Context, active: bool);
    fn ui(&mut self, ui: &mut egui::Ui);
    fn menus(&self) -> Vec<crate::menu::Menu>;
    fn menu_action(&mut self, ctx: &egui::Context, id: &str);
    fn take_links(&mut self) -> Vec<Link>;
    fn open(&mut self, request: Request);
}

enum Pending {
    Menu(String),
    Open(Request),
}

/// Runs an app as a module over stdin and stdout until Patina says Quit or goes away.
/// `start` makes the app once Patina has said hello.
pub fn serve<M: Module>(
    name: &str,
    version: &str,
    start: impl FnOnce(&egui::Context) -> M,
) -> std::io::Result<()> {
    let ctx = egui::Context::default();
    // The fonts a window of eframe falls back on, so a module draws the same glyphs (the sort
    // arrows among them) as the app on its own.
    ctx.add_font_provider(std::sync::Arc::new(
        egui_system_font_provider::SystemFontProvider::new(),
    ));
    let (tx, rx) = channel::<FromModule>();
    // Writing on a thread of its own: a repaint asked for by background work is sent while
    // the main thread waits for the next frame.
    std::thread::spawn(move || {
        let mut out = std::io::stdout().lock();
        for message in rx {
            if write_frame(&mut out, &encode(&message)).is_err() {
                break;
            }
        }
    });
    let send = |tx: &Sender<FromModule>, message| {
        let _ = tx.send(message);
    };
    send(
        &tx,
        FromModule::Hello {
            protocol: PROTOCOL,
            name: name.to_string(),
            version: version.to_string(),
        },
    );
    let mut input = std::io::stdin().lock();
    let Some(hello) = read_frame(&mut input)? else {
        return Ok(());
    };
    if hello_protocol(&hello) != Some(PROTOCOL) {
        // Patina reads our hello and says which side needs an update.
        return Ok(());
    }

    // The output of a frame carries its own repaint delay; between frames a request from
    // background work is passed on.
    let in_frame = Arc::new(AtomicBool::new(false));
    {
        let in_frame = in_frame.clone();
        let tx = tx.clone();
        ctx.set_request_repaint_callback(move |info| {
            if !in_frame.load(Ordering::Relaxed) {
                let after_ms = info.delay.as_millis().min(u64::MAX as u128) as u64;
                let _ = tx.send(FromModule::Repaint { after_ms });
            }
        });
    }
    let mut app = start(&ctx);
    let mut pending: Vec<Pending> = Vec::new();
    let mut menus_sent: Option<Vec<Menu>> = None;
    while let Some(bytes) = read_frame(&mut input)? {
        match decode::<ToModule>(&bytes) {
            Ok(ToModule::Frame(frame)) => {
                let Frame {
                    mut input,
                    pixels_per_point,
                    visuals,
                    active,
                } = *frame;
                if let Some(visuals) = visuals {
                    let theme = if visuals.dark_mode {
                        egui::Theme::Dark
                    } else {
                        egui::Theme::Light
                    };
                    ctx.set_visuals_of(theme, visuals);
                    ctx.set_theme(theme);
                }
                input
                    .viewports
                    .entry(egui::ViewportId::ROOT)
                    .or_default()
                    .native_pixels_per_point = Some(pixels_per_point);
                in_frame.store(true, Ordering::Relaxed);
                let full = ctx.run_ui(input, |ui| {
                    let ctx = ui.ctx().clone();
                    for p in pending.drain(..) {
                        match p {
                            Pending::Menu(id) => app.menu_action(&ctx, &id),
                            Pending::Open(request) => app.open(request),
                        }
                    }
                    app.logic(&ctx, active);
                    if active {
                        app.ui(ui);
                    }
                });
                in_frame.store(false, Ordering::Relaxed);
                let meshes = if active {
                    ctx.tessellate(full.shapes, full.pixels_per_point)
                        .into_iter()
                        .filter_map(|p| match p.primitive {
                            egui::epaint::Primitive::Mesh(mesh) => Some((p.clip_rect, mesh)),
                            _ => None,
                        })
                        .collect()
                } else {
                    Vec::new()
                };
                let delay = full
                    .viewport_output
                    .get(&egui::ViewportId::ROOT)
                    .map(|v| v.repaint_delay)
                    .unwrap_or(std::time::Duration::MAX);
                let menus = menus_to_wire(&app.menus());
                let menus = (menus_sent.as_ref() != Some(&menus)).then(|| {
                    menus_sent = Some(menus.clone());
                    menus
                });
                let platform = full.platform_output;
                send(
                    &tx,
                    FromModule::Output(Box::new(Output {
                        drawn: active,
                        meshes,
                        textures: full.textures_delta,
                        cursor: platform.cursor_icon,
                        commands: platform.commands,
                        ime: platform.ime,
                        repaint_after_ms: (delay < std::time::Duration::from_secs(3600))
                            .then_some(delay.as_millis() as u64),
                        menus,
                        links: app.take_links(),
                    })),
                );
            }
            Ok(ToModule::MenuAction(id)) => {
                pending.push(Pending::Menu(id));
                send(&tx, FromModule::Repaint { after_ms: 0 });
            }
            Ok(ToModule::Open(request)) => {
                pending.push(Pending::Open(request));
                send(&tx, FromModule::Repaint { after_ms: 0 });
            }
            Ok(ToModule::Quit) => break,
            Ok(ToModule::Hello { .. }) => {}
            Err(why) => eprintln!("patina module: {why}"),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_survive_the_round_trip() {
        let mut input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(800.0, 600.0),
            )),
            ..Default::default()
        };
        input
            .events
            .push(egui::Event::PointerMoved(egui::pos2(3.0, 4.0)));
        input.events.push(egui::Event::Text("é".to_string()));
        let frame = ToModule::Frame(Box::new(Frame {
            input,
            pixels_per_point: 2.0,
            visuals: Some(egui::Visuals::light()),
            active: true,
        }));
        let back: ToModule = decode(&encode(&frame)).unwrap();
        let ToModule::Frame(back) = back else {
            panic!("not a frame")
        };
        assert_eq!(back.input.events.len(), 2);
        assert_eq!(back.visuals, Some(egui::Visuals::light()));

        let mut mesh = egui::epaint::Mesh::default();
        mesh.add_colored_rect(
            egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(10.0, 10.0)),
            egui::Color32::RED,
        );
        let menus = vec![Menu {
            title: "File".to_string(),
            items: vec![
                MenuItem::Separator,
                MenuItem::Submenu(Menu {
                    title: "More".to_string(),
                    items: vec![],
                }),
            ],
        }];
        let output = FromModule::Output(Box::new(Output {
            drawn: true,
            meshes: vec![(egui::Rect::EVERYTHING, mesh.clone())],
            commands: vec![egui::OutputCommand::CopyText("x".to_string())],
            menus: Some(menus.clone()),
            links: vec![Link::Process(7), Link::Backup(PathBuf::from("/a"))],
            repaint_after_ms: Some(16),
            textures: Default::default(),
            cursor: egui::CursorIcon::Text,
            ime: None,
        }));
        let FromModule::Output(back) = decode(&encode(&output)).unwrap() else {
            panic!("not an output")
        };
        assert_eq!(back.meshes[0].1, mesh);
        assert_eq!(back.menus, Some(menus));
        assert_eq!(back.links.len(), 2);
    }

    #[test]
    fn frames_are_length_prefixed() {
        let mut pipe = Vec::new();
        write_frame(&mut pipe, b"one").unwrap();
        write_frame(&mut pipe, b"").unwrap();
        let mut reader = pipe.as_slice();
        assert_eq!(read_frame(&mut reader).unwrap(), Some(b"one".to_vec()));
        assert_eq!(read_frame(&mut reader).unwrap(), Some(Vec::new()));
        assert_eq!(read_frame(&mut reader).unwrap(), None);

        // Cut off in the length or in the body: an error, not a quiet end.
        assert!(read_frame(&mut &pipe[..2]).is_err());
        assert!(read_frame(&mut &pipe[..5]).is_err());
    }

    #[test]
    fn an_oversize_frame_is_refused() {
        let len = (MAX_FRAME as u32 + 1).to_le_bytes();
        let err = read_frame(&mut &len[..]).unwrap_err();
        assert!(err.to_string().contains("refused"));
        let mut sink = Vec::new();
        assert!(write_frame(&mut sink, &vec![0u8; MAX_FRAME + 1]).is_err());
        assert!(sink.is_empty());
    }

    #[test]
    fn a_hello_tells_its_protocol_whatever_the_version() {
        let ours = encode(&FromModule::Hello {
            protocol: PROTOCOL,
            name: "Spare".to_string(),
            version: "0.1.0".to_string(),
        });
        assert_eq!(hello_protocol(&ours), Some(PROTOCOL));
        let shell = encode(&ToModule::Hello {
            protocol: 900,
            patina: "9.0.0".to_string(),
        });
        assert_eq!(hello_protocol(&shell), Some(900));
        // Anything else is not a hello.
        assert_eq!(hello_protocol(&encode(&ToModule::Quit)), None);
        assert_eq!(hello_protocol(&[]), None);
    }

    #[test]
    fn menus_keep_their_shape_on_the_wire() {
        let menus = vec![crate::menu::Menu {
            title: "View".to_string(),
            items: vec![
                crate::menu::MenuItem::action("view.all", "All")
                    .checked(true)
                    .shortcut(egui::KeyboardShortcut::new(
                        egui::Modifiers::COMMAND,
                        egui::Key::F,
                    )),
                crate::menu::MenuItem::Separator,
                crate::menu::MenuItem::Submenu(crate::menu::Menu {
                    title: "Sort".to_string(),
                    items: vec![crate::menu::MenuItem::action("sort.name", "Name").enabled(false)],
                }),
            ],
        }];
        let wire = menus_to_wire(&menus);
        let back: Vec<Menu> = decode(&encode(&wire)).unwrap();
        assert_eq!(menus_from_wire(back), menus);
    }
}
