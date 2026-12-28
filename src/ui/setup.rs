//! Lobby: the host edits the game configuration, the guest reviews it and readies up.

use egui::RichText;
use shakmaty::{Color, Piece, Square};

use super::board;
use super::online::{Online, OnlineAction};
use crate::app::EngineSlot;
use crate::game::Side;
use crate::game::config::{
    ColorChoice, GameConfig, MATERIAL_PRESETS, SearchLimit, SideHandicap, SkillSetting, Strength,
};
use crate::game::state::MatchState;
use crate::net::protocol::EngineSummary;
use crate::settings::Settings;

/// Editor for an engine strength (skill + search limit).
pub fn strength_editor(ui: &mut egui::Ui, s: &mut Strength, id: &str) {
    ui.horizontal(|ui| {
        ui.label("Skill:");
        let label = match s.skill {
            SkillSetting::Full => "Full strength".to_string(),
            SkillSetting::Level(_) => "Skill Level".to_string(),
            SkillSetting::Elo(_) => "Elo limit".to_string(),
        };
        egui::ComboBox::from_id_salt(format!("{id}_skill"))
            .selected_text(label)
            .show_ui(ui, |ui| {
                let full = matches!(s.skill, SkillSetting::Full);
                if ui.selectable_label(full, "Full strength").clicked() {
                    s.skill = SkillSetting::Full;
                }
                let lvl = matches!(s.skill, SkillSetting::Level(_));
                if ui
                    .selectable_label(lvl, "Skill Level (0–20)")
                    .on_hover_text("Stockfish's Skill Level option")
                    .clicked()
                    && !lvl
                {
                    s.skill = SkillSetting::Level(10);
                }
                let elo = matches!(s.skill, SkillSetting::Elo(_));
                if ui
                    .selectable_label(elo, "Elo limit")
                    .on_hover_text("UCI_LimitStrength + UCI_Elo")
                    .clicked()
                    && !elo
                {
                    s.skill = SkillSetting::Elo(1800);
                }
            });
        match &mut s.skill {
            SkillSetting::Full => {}
            SkillSetting::Level(l) => {
                ui.add(egui::DragValue::new(l).range(0..=20));
            }
            SkillSetting::Elo(e) => {
                ui.add(egui::DragValue::new(e).range(500..=3500).speed(10));
            }
        }
    });
    ui.horizontal(|ui| {
        ui.label("Search:");
        let label = match s.limit {
            SearchLimit::MoveTimeMs(_) => "Time",
            SearchLimit::Depth(_) => "Depth",
            SearchLimit::Nodes(_) => "Nodes",
        };
        egui::ComboBox::from_id_salt(format!("{id}_limit"))
            .selected_text(label)
            .show_ui(ui, |ui| {
                if ui
                    .selectable_label(matches!(s.limit, SearchLimit::MoveTimeMs(_)), "Time")
                    .clicked()
                {
                    s.limit = SearchLimit::MoveTimeMs(1000);
                }
                if ui
                    .selectable_label(matches!(s.limit, SearchLimit::Depth(_)), "Depth")
                    .clicked()
                {
                    s.limit = SearchLimit::Depth(18);
                }
                if ui
                    .selectable_label(matches!(s.limit, SearchLimit::Nodes(_)), "Nodes")
                    .on_hover_text("Best for Leela (lc0)")
                    .clicked()
                {
                    s.limit = SearchLimit::Nodes(10_000);
                }
            });
        match &mut s.limit {
            SearchLimit::MoveTimeMs(ms) => {
                ui.add(
                    egui::DragValue::new(ms)
                        .range(50..=60_000)
                        .speed(50)
                        .suffix(" ms"),
                );
            }
            SearchLimit::Depth(d) => {
                ui.add(egui::DragValue::new(d).range(1..=60));
            }
            SearchLimit::Nodes(n) => {
                ui.add(egui::DragValue::new(n).range(1..=100_000_000).speed(100));
            }
        }
    });
}

/// Warning text if `engine` can't honor `skill`.
fn engine_warning(engine: Option<&EngineSummary>, skill: SkillSetting) -> Option<String> {
    let Some(e) = engine else {
        return Some("has no working engine, so their hints won't work".into());
    };
    match skill {
        SkillSetting::Level(_) if !e.skill_level => Some(format!(
            "uses {}, which has no Skill Level option; hints will be full strength",
            e.name
        )),
        SkillSetting::Elo(_) if !e.limit_elo => Some(format!(
            "uses {}, which can't limit its Elo; hints will be full strength",
            e.name
        )),
        _ => None,
    }
}

fn side_editor(ui: &mut egui::Ui, h: &mut SideHandicap, id: &str, timed: bool) {
    ui.horizontal(|ui| {
        ui.label("Material odds:");
        let current = MATERIAL_PRESETS
            .iter()
            .find(|(_, sq)| {
                let mut a: Vec<&str> = sq.to_vec();
                let mut b: Vec<&str> = h.removed.iter().map(String::as_str).collect();
                a.sort();
                b.sort();
                a == b
            })
            .map(|(n, _)| *n)
            .unwrap_or("Custom");
        egui::ComboBox::from_id_salt(format!("{id}_preset"))
            .selected_text(current)
            .show_ui(ui, |ui| {
                for (name, squares) in MATERIAL_PRESETS {
                    if ui.selectable_label(current == *name, *name).clicked() {
                        h.removed = squares.iter().map(|s| s.to_string()).collect();
                    }
                }
            });
    });
    // Two-rank strip of this player's own pieces (from their perspective); click to toggle.
    let size = 28.0;
    let start = shakmaty::Board::default();
    let removed = h.removed_squares();
    for rank in [shakmaty::Rank::Second, shakmaty::Rank::First] {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 1.0;
            for file in shakmaty::File::ALL {
                let sq = Square::from_coords(file, rank);
                let piece = start.piece_at(sq).unwrap_or(Piece {
                    color: Color::White,
                    role: shakmaty::Role::Pawn,
                });
                let is_removed = removed.contains(&sq);
                let king = piece.role == shakmaty::Role::King;
                let (rect, resp) =
                    ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::click());
                let light = (u32::from(file) + u32::from(rank)) % 2 == 1;
                ui.painter().rect_filled(
                    rect,
                    2.0,
                    if light {
                        egui::Color32::from_rgb(240, 217, 181)
                    } else {
                        egui::Color32::from_rgb(181, 136, 99)
                    },
                );
                let tint = if is_removed {
                    egui::Color32::from_white_alpha(50)
                } else {
                    egui::Color32::WHITE
                };
                board::paint_piece(ui, piece, rect, tint);
                if is_removed {
                    let s = egui::Stroke::new(2.0, egui::Color32::from_rgb(200, 30, 30));
                    ui.painter()
                        .line_segment([rect.left_top(), rect.right_bottom()], s);
                    ui.painter()
                        .line_segment([rect.right_top(), rect.left_bottom()], s);
                }
                if !king
                    && resp
                        .on_hover_text(format!("{sq}: click to toggle"))
                        .clicked()
                {
                    h.toggle_removed(sq);
                }
            }
        });
    }
    ui.add_enabled_ui(timed, |ui| {
        ui.horizontal(|ui| {
            ui.label("Time:");
            let mut mins = h.base_secs as f32 / 60.0;
            if ui
                .add(
                    egui::DragValue::new(&mut mins)
                        .range(0.25..=180.0)
                        .speed(0.25)
                        .suffix(" min"),
                )
                .changed()
            {
                h.base_secs = ((mins * 60.0).round() as u32).max(1);
            }
            ui.label("+");
            ui.add(
                egui::DragValue::new(&mut h.increment_secs)
                    .range(0..=180)
                    .suffix(" s"),
            );
        });
    });
    ui.horizontal(|ui| {
        ui.label("🔍 Best-move hints:");
        ui.add(egui::DragValue::new(&mut h.move_hints).range(0..=50));
    });
    ui.horizontal(|ui| {
        ui.label("♟ Piece-type hints:");
        ui.add_enabled(
            !h.unlimited_piece_hints,
            egui::DragValue::new(&mut h.piece_hints).range(0..=50),
        );
        ui.checkbox(&mut h.unlimited_piece_hints, "Unlimited")
            .on_hover_text("Show the piece type automatically every turn");
    });
}

impl Online {
    pub(super) fn lobby_ui(
        &mut self,
        ui: &mut egui::Ui,
        settings: &mut Settings,
        engine: &mut EngineSlot,
        action: &mut OnlineAction,
    ) {
        let is_host = self.session.is_host();
        let me = self.session.my_name.clone();
        let opp = self
            .session
            .opp_name
            .clone()
            .unwrap_or_else(|| "Opponent".into());
        let (host_name, guest_name) = if is_host {
            (me.clone(), opp.clone())
        } else {
            (opp.clone(), me.clone())
        };
        let local_engine = engine
            .engine
            .as_ref()
            .and_then(|e| e.info.as_ref())
            .map(|i| i.summary());
        let mut cfg = self.session.config.clone();

        egui::Panel::right("lobby_side")
            .default_size(320.0)
            .show(ui, |ui| {
                ui.heading("Players");
                ui.label(format!("Host: {host_name}"));
                ui.label(format!("Guest: {guest_name}"));
                if let Some(d) = &self.session.disconnected {
                    ui.colored_label(ui.visuals().error_fg_color, format!("Disconnected: {d}"));
                } else {
                    ui.label(RichText::new(format!("ping {} ms", self.session.rtt_ms())).weak());
                }
                ui.separator();
                ui.heading("Starting position");
                let preview_cfg = GameConfig {
                    color: match cfg.color {
                        ColorChoice::Random => ColorChoice::HostWhite,
                        c => c,
                    },
                    ..cfg.clone()
                };
                let resolved = preview_cfg.resolve(0);
                let my_side = if is_host {
                    resolved.host_side
                } else {
                    resolved.host_side.other()
                };
                match MatchState::new(resolved) {
                    Ok(st) => {
                        let w = ui.available_width().min(300.0);
                        board::mini_board(ui, &st.pos, my_side == Side::Black, w);
                    }
                    Err(e) => {
                        ui.colored_label(ui.visuals().error_fg_color, e);
                    }
                }
                ui.separator();

                // Engine checks for players who get hints.
                let skill = cfg.hint_strength.skill;
                let mut warnings = Vec::new();
                for (h, name, mine) in [
                    (&cfg.host, &host_name, is_host),
                    (&cfg.guest, &guest_name, !is_host),
                ] {
                    if !h.has_hints() {
                        continue;
                    }
                    let summary = if mine {
                        local_engine.clone()
                    } else if is_host {
                        self.session.guest_engine.clone()
                    } else {
                        continue; // the guest doesn't know the host's engine
                    };
                    if !mine && is_host && !self.session.guest_ready {
                        continue; // not reported until the guest readies
                    }
                    if let Some(w) = engine_warning(summary.as_ref(), skill) {
                        warnings.push(format!("{name} {w}"));
                    } else if let Some(s) = summary {
                        ui.label(RichText::new(format!("{name}'s hints: {}", s.name)).weak());
                    }
                }
                for w in warnings {
                    ui.colored_label(ui.visuals().warn_fg_color, format!("⚠ {w}"));
                }

                ui.add_space(8.0);
                let connected = self.session.disconnected.is_none();
                if is_host {
                    let can_start = connected && self.session.guest_ready;
                    ui.label(if self.session.guest_ready {
                        RichText::new(format!("✔ {guest_name} is ready"))
                            .color(egui::Color32::from_rgb(60, 160, 60))
                    } else {
                        RichText::new(format!("Waiting for {guest_name} to press Ready…")).weak()
                    });
                    if ui
                        .add_enabled(
                            can_start,
                            egui::Button::new(RichText::new("▶ Start game").size(18.0)),
                        )
                        .clicked()
                    {
                        match self.session.start_game() {
                            Ok(()) => self.reset_for_new_game(),
                            Err(e) => {
                                ui.colored_label(ui.visuals().error_fg_color, e);
                            }
                        }
                    }
                } else {
                    let ready = self.session.guest_ready;
                    let label = if ready {
                        "✔ Ready (click to cancel)"
                    } else {
                        "Ready"
                    };
                    if ui
                        .add_enabled(
                            connected,
                            egui::Button::new(RichText::new(label).size(18.0)),
                        )
                        .clicked()
                    {
                        self.session.set_ready(!ready, local_engine.clone());
                    }
                    ui.label(RichText::new("The host starts the game once you're ready.").weak());
                }
                ui.add_space(8.0);
                if ui.button("Leave").clicked() {
                    action.leave = true;
                }
            });

        egui::CentralPanel::default_margins().show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.heading("Game setup");
                if !is_host {
                    ui.label(RichText::new("The host chooses the settings; they update live here.").weak());
                }
                ui.add_enabled_ui(is_host, |ui| {
                    ui.horizontal(|ui| {
                        ui.label("Colors:");
                        ui.radio_value(&mut cfg.color, ColorChoice::HostWhite, format!("{host_name} plays White"));
                        ui.radio_value(&mut cfg.color, ColorChoice::HostBlack, format!("{host_name} plays Black"));
                        ui.radio_value(&mut cfg.color, ColorChoice::Random, "Random");
                    });
                    ui.checkbox(&mut cfg.timed, "Use a clock");
                    ui.add_space(8.0);
                    ui.columns(2, |cols| {
                        cols[0].group(|ui| {
                            ui.heading(format!("{host_name} (host)"));
                            side_editor(ui, &mut cfg.host, "host", cfg.timed);
                        });
                        cols[1].group(|ui| {
                            ui.heading(format!("{guest_name} (guest)"));
                            side_editor(ui, &mut cfg.guest, "guest", cfg.timed);
                        });
                    });
                    ui.add_space(8.0);
                    ui.group(|ui| {
                        ui.heading("Hint engine strength");
                        ui.label(
                            RichText::new(
                                "Hints are computed by the hinted player's own engine with these settings.",
                            )
                            .weak(),
                        );
                        strength_editor(ui, &mut cfg.hint_strength, "hint");
                    });
                });
                ui.add_space(8.0);
                ui.label(
                    RichText::new(
                        "Material odds are chosen from each player's own side: the same squares are \
                         removed whichever color they get.",
                    )
                    .small()
                    .weak(),
                );
            });
        });

        if is_host && cfg != self.session.config {
            settings.last_config = cfg.clone();
            self.session.set_config(cfg);
        }
    }
}
