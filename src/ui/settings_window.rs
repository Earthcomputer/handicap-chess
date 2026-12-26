//! Settings window: player name, engine selection, engine options and analysis strength.

use egui::RichText;

use super::setup::strength_editor;
use crate::app::EngineSlot;
use crate::engine::profile::EngineProfile;
use crate::engine::uci::{OptionKind, UciOption};
use crate::settings::Settings;

/// Options managed elsewhere (strength) or meaningless to edit here.
const HIDDEN_OPTIONS: &[&str] = &[
    "Skill Level",
    "UCI_LimitStrength",
    "UCI_Elo",
    "UCI_Chess960",
    "UCI_AnalyseMode",
    "Ponder",
    "MultiPV",
];

#[derive(Default)]
pub struct SettingsWindow {
    pub open: bool,
    /// Engine profile being edited; applied (restarting the engine) with the Apply button.
    draft: Option<EngineProfile>,
}

fn option_editor(ui: &mut egui::Ui, opt: &UciOption, draft: &mut EngineProfile) {
    let idx = draft.options.iter().position(|(n, _)| *n == opt.name);
    let default = match &opt.kind {
        OptionKind::Check { default } => default.to_string(),
        OptionKind::Spin { default, .. } => default.to_string(),
        OptionKind::Combo { default, .. } | OptionKind::Str { default } => default.clone(),
        OptionKind::Button => return,
    };
    let mut value = idx
        .map(|i| draft.options[i].1.clone())
        .unwrap_or_else(|| default.clone());
    let before = value.clone();
    ui.label(&opt.name);
    match &opt.kind {
        OptionKind::Check { .. } => {
            let mut b = value == "true";
            ui.checkbox(&mut b, "");
            value = b.to_string();
        }
        OptionKind::Spin { min, max, .. } => {
            let mut v: i64 = value.parse().unwrap_or(0);
            ui.add(egui::DragValue::new(&mut v).range(*min..=*max));
            value = v.to_string();
        }
        OptionKind::Combo { vars, .. } => {
            egui::ComboBox::from_id_salt(&opt.name)
                .selected_text(value.clone())
                .show_ui(ui, |ui| {
                    for v in vars {
                        ui.selectable_value(&mut value, v.clone(), v);
                    }
                });
        }
        OptionKind::Str { .. } => {
            ui.text_edit_singleline(&mut value);
        }
        OptionKind::Button => {}
    }
    let overridden = idx.is_some();
    if ui
        .add_enabled(overridden, egui::Button::new("↺").small())
        .on_hover_text("Reset to engine default")
        .clicked()
    {
        draft.options.retain(|(n, _)| *n != opt.name);
    } else if value != before {
        match idx {
            Some(i) => draft.options[i].1 = value,
            None => draft.options.push((opt.name.clone(), value)),
        }
    }
    ui.end_row();
}

impl SettingsWindow {
    pub fn show(&mut self, ctx: &egui::Context, settings: &mut Settings, engine: &mut EngineSlot) {
        if !self.open {
            self.draft = None;
            return;
        }
        let draft = self.draft.get_or_insert_with(|| settings.engine.clone());
        let mut open = self.open;
        egui::Window::new("Settings")
            .open(&mut open)
            .default_width(460.0)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label("Your name:");
                    ui.text_edit_singleline(&mut settings.name);
                });
                ui.horizontal(|ui| {
                    ui.label("Sound volume:");
                    ui.add(egui::Slider::new(&mut settings.sound_volume, 0.0..=1.0).show_value(false));
                    if settings.sound_volume == 0.0 {
                        ui.label(RichText::new("muted").weak());
                    }
                });
                ui.separator();
                ui.heading("Engine");
                ui.label(
                    RichText::new(
                        "Any UCI engine works (Stockfish, Leela/lc0, …). Leave the path empty to use \
                         `stockfish` from your PATH.",
                    )
                    .weak(),
                );
                ui.horizontal(|ui| {
                    ui.label("Path:");
                    ui.add(egui::TextEdit::singleline(&mut draft.path).hint_text("stockfish (from PATH)"));
                    if ui.button("Browse…").clicked()
                        && let Some(p) = rfd::FileDialog::new().pick_file()
                    {
                        draft.path = p.to_string_lossy().into_owned();
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("Arguments:");
                    ui.text_edit_singleline(&mut draft.args);
                });
                if let Some(p) = draft.resolve_path() {
                    ui.label(RichText::new(format!("Resolved: {}", p.display())).small().weak());
                }
                ui.label(engine.status());

                let info = engine.engine.as_ref().and_then(|e| e.info.clone());
                if let Some(info) = info {
                    egui::CollapsingHeader::new(format!("{} options", info.name))
                        .default_open(false)
                        .show(ui, |ui| {
                            egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                                egui::Grid::new("engine_opts").num_columns(3).striped(true).show(ui, |ui| {
                                    for opt in info.options.iter().filter(|o| {
                                        !HIDDEN_OPTIONS.iter().any(|h| h.eq_ignore_ascii_case(&o.name))
                                    }) {
                                        option_editor(ui, opt, draft);
                                    }
                                });
                            });
                        });
                    let mut caps = Vec::new();
                    if info.supports_skill_level() {
                        caps.push("Skill Level");
                    }
                    if info.supports_limit_elo() {
                        caps.push("Elo limit");
                    }
                    ui.label(
                        RichText::new(if caps.is_empty() {
                            "This engine has no strength-limiting options; it always plays at full strength.".to_string()
                        } else {
                            format!("Strength limiting supported: {}", caps.join(", "))
                        })
                        .small()
                        .weak(),
                    );
                }

                let changed = draft.process_key() != settings.engine.process_key();
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(changed, egui::Button::new("Apply & restart engine"))
                        .clicked()
                    {
                        settings.engine.path = draft.path.clone();
                        settings.engine.args = draft.args.clone();
                        settings.engine.options = draft.options.clone();
                        engine.ensure(settings, true);
                    }
                    if ui.button("Restart engine").clicked() {
                        engine.ensure(settings, true);
                    }
                });

                ui.separator();
                ui.heading("Post-game analysis strength");
                strength_editor(ui, &mut settings.engine.analysis, "analysis");
                draft.analysis = settings.engine.analysis;
            });
        self.open = open;
    }
}
