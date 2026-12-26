//! Top-level application: screen state machine, engine ownership, toasts and sound.

use std::sync::Arc;
use std::time::{Duration, Instant};

use crossbeam_channel::Receiver;

use crate::engine::uci::{Engine, EngineEvent};
use crate::net::conn::{Connection, Listener, Waker, local_addresses};
use crate::net::session::{Role, Session};
use crate::settings::Settings;
use crate::sound::{Sfx, Sound};
use crate::ui::online::Online;
use crate::ui::settings_window::SettingsWindow;

pub struct Toasts(Vec<(String, Instant)>);

impl Toasts {
    fn show(&mut self, ui: &egui::Ui) {
        self.0.retain(|(_, t)| t.elapsed() < Duration::from_secs(5));
        if self.0.is_empty() {
            return;
        }
        egui::Area::new(egui::Id::unique("toasts"))
            .anchor(egui::Align2::CENTER_BOTTOM, egui::vec2(0.0, -16.0))
            .order(egui::Order::Foreground)
            .interactable(false)
            .show(ui.ctx(), |ui| {
                for (msg, _) in &self.0 {
                    egui::Frame::popup(ui.style()).show(ui, |ui| {
                        ui.label(msg);
                    });
                }
            });
        ui.ctx().request_repaint_after(Duration::from_millis(500));
    }
}

/// Feedback channels for the screens: pop-up toasts and sound effects.
pub struct Feedback {
    toasts: Toasts,
    sound: Sound,
}

impl Feedback {
    pub fn toast(&mut self, msg: impl Into<String>) {
        self.toasts.0.push((msg.into(), Instant::now()));
    }

    pub fn play(&self, sfx: Sfx) {
        self.sound.play(sfx);
    }
}

/// The local engine process (shared by hints and analysis).
pub struct EngineSlot {
    pub engine: Option<Engine>,
    pub spawn_error: Option<String>,
    key: Option<crate::engine::profile::ProcessKey>,
    waker: Waker,
}

impl EngineSlot {
    /// (Re)start the engine if the profile's process settings changed or it died.
    pub fn ensure(&mut self, settings: &Settings, force: bool) {
        let key = settings.engine.process_key();
        let dead = self.engine.as_ref().is_some_and(|e| e.error.is_some());
        if !force && !dead && self.key.as_ref() == Some(&key) {
            return;
        }
        if dead && !force && self.key.as_ref() == Some(&key) {
            return; // don't respawn a crashing engine every frame
        }
        self.key = Some(key);
        self.engine = None;
        match Engine::spawn(&settings.engine, self.waker.clone()) {
            Ok(e) => {
                self.engine = Some(e);
                self.spawn_error = None;
            }
            Err(e) => self.spawn_error = Some(e),
        }
    }

    pub fn ready(&mut self) -> Option<&mut Engine> {
        self.engine.as_mut().filter(|e| e.is_ready())
    }

    pub fn status(&self) -> String {
        match (&self.engine, &self.spawn_error) {
            (_, Some(e)) => format!("Engine unavailable: {e}"),
            (Some(e), _) => match (&e.info, &e.error) {
                (_, Some(err)) => format!("Engine error: {err}"),
                (Some(info), _) => format!("Engine: {}", info.name),
                (None, _) => "Engine starting…".into(),
            },
            (None, None) => "No engine".into(),
        }
    }

    fn drain(&mut self) -> Vec<EngineEvent> {
        let mut out = Vec::new();
        if let Some(e) = self.engine.as_mut() {
            while let Some(ev) = e.try_recv() {
                out.push(ev);
            }
        }
        out
    }
}

enum Screen {
    Menu,
    Hosting(Listener),
    Connecting(Receiver<Result<Connection, String>>, String),
    Online(Box<Online>),
}

pub struct App {
    settings: Settings,
    screen: Screen,
    engine: EngineSlot,
    settings_window: SettingsWindow,
    feedback: Feedback,
    menu_error: Option<String>,
    waker: Waker,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        egui_extras::install_image_loaders(&cc.egui_ctx);
        let settings: Settings = cc
            .storage
            .and_then(|s| eframe::get_value(s, eframe::APP_KEY))
            .unwrap_or_default();
        let ctx = cc.egui_ctx.clone();
        let waker: Waker = Arc::new(move || ctx.request_repaint());
        let mut engine = EngineSlot {
            engine: None,
            spawn_error: None,
            key: None,
            waker: waker.clone(),
        };
        engine.ensure(&settings, true);
        App {
            settings,
            screen: Screen::Menu,
            engine,
            settings_window: SettingsWindow::default(),
            feedback: Feedback {
                toasts: Toasts(Vec::new()),
                sound: Sound::new(),
            },
            menu_error: None,
            waker,
        }
    }

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        egui::Panel::top("top").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.heading("♞ Handicap Chess");
                ui.separator();
                if ui.button("⚙ Settings").clicked() {
                    self.settings_window.open = true;
                }
                ui.separator();
                let status = self.engine.status();
                let ok = self.engine.engine.as_ref().is_some_and(|e| e.is_ready());
                ui.label(egui::RichText::new(status).color(if ok {
                    ui.visuals().weak_text_color()
                } else {
                    ui.visuals().warn_fg_color
                }));
            });
        });
    }

    fn menu(&mut self, ui: &mut egui::Ui) {
        let mut next = None;
        egui::CentralPanel::default_margins().show(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(24.0);
                ui.heading("Play a friend over the network");
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.label("Your name:");
                    ui.text_edit_singleline(&mut self.settings.name);
                });
            });
            ui.add_space(16.0);
            ui.columns(2, |cols| {
                cols[0].group(|ui| {
                    ui.heading("Host a game");
                    ui.label("Open a port and wait for your opponent to connect.");
                    ui.horizontal(|ui| {
                        ui.label("Port:");
                        ui.add(egui::DragValue::new(&mut self.settings.host_port).range(1..=65535));
                    });
                    if ui.button("Host").clicked() {
                        match Listener::bind(self.settings.host_port, self.waker.clone()) {
                            Ok(l) => next = Some(Screen::Hosting(l)),
                            Err(e) => {
                                self.menu_error = Some(format!(
                                    "Can't listen on port {}: {e}",
                                    self.settings.host_port
                                ))
                            }
                        }
                    }
                });
                cols[1].group(|ui| {
                    ui.heading("Join a game");
                    ui.label("Enter the host's IP address and port.");
                    ui.horizontal(|ui| {
                        ui.label("Address:");
                        ui.text_edit_singleline(&mut self.settings.join_addr);
                    });
                    if ui.button("Join").clicked() {
                        let addr = self.settings.join_addr.trim().to_string();
                        let rx = crate::net::conn::connect(addr.clone(), self.waker.clone());
                        next = Some(Screen::Connecting(rx, addr));
                    }
                });
            });
            if let Some(e) = &self.menu_error {
                ui.add_space(8.0);
                ui.colored_label(ui.visuals().error_fg_color, e);
            }
        });
        if let Some(s) = next {
            self.menu_error = None;
            self.screen = s;
        }
    }

    fn start_online(&mut self, conn: Connection, role: Role) {
        let session = Session::new(
            conn,
            role,
            self.settings.name.clone(),
            self.settings.last_config.clone(),
        );
        self.screen = Screen::Online(Box::new(Online::new(session)));
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.engine.ensure(&self.settings, false);
        let engine_events = self.engine.drain();
        self.feedback.sound.volume = self.settings.sound_volume;

        self.top_bar(ui);
        self.settings_window
            .show(ui.ctx(), &mut self.settings, &mut self.engine);

        let mut go_menu = false;
        match &mut self.screen {
            Screen::Menu => self.menu(ui),
            Screen::Hosting(listener) => {
                let port = listener.port;
                match listener.try_accept() {
                    Some(Ok(conn)) => {
                        self.start_online(conn, Role::Host);
                        return;
                    }
                    Some(Err(e)) => {
                        self.menu_error = Some(format!("Accept failed: {e}"));
                        go_menu = true;
                    }
                    None => {}
                }
                egui::CentralPanel::default_margins().show(ui, |ui| {
                    ui.vertical_centered(|ui| {
                        ui.add_space(40.0);
                        ui.heading(format!("Waiting for an opponent on port {port}…"));
                        ui.spinner();
                        ui.add_space(8.0);
                        ui.label("Your opponent should join one of these addresses:");
                        for ip in local_addresses() {
                            ui.monospace(format!("{ip}:{port}"));
                        }
                        ui.add_space(8.0);
                        ui.label(
                            egui::RichText::new(
                                "Playing over the internet needs this port forwarded on your router. \
                                 Your OS firewall may ask to allow incoming connections.",
                            )
                            .weak(),
                        );
                        ui.add_space(8.0);
                        if ui.button("Cancel").clicked() {
                            go_menu = true;
                        }
                    });
                });
            }
            Screen::Connecting(rx, addr) => {
                match rx.try_recv() {
                    Ok(Ok(conn)) => {
                        self.start_online(conn, Role::Guest);
                        return;
                    }
                    Ok(Err(e)) => {
                        self.menu_error = Some(e);
                        go_menu = true;
                    }
                    Err(_) => {}
                }
                let addr = addr.clone();
                egui::CentralPanel::default_margins().show(ui, |ui| {
                    ui.vertical_centered(|ui| {
                        ui.add_space(40.0);
                        ui.heading(format!("Connecting to {addr}…"));
                        ui.spinner();
                        if ui.button("Cancel").clicked() {
                            go_menu = true;
                        }
                    });
                });
            }
            Screen::Online(online) => {
                let action = online.ui(
                    ui,
                    &mut self.settings,
                    &mut self.engine,
                    &mut self.feedback,
                    engine_events,
                );
                if action.leave {
                    go_menu = true;
                }
            }
        }
        if go_menu {
            self.screen = Screen::Menu;
        }
        self.feedback.toasts.show(ui);
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, eframe::APP_KEY, &self.settings);
    }
}
