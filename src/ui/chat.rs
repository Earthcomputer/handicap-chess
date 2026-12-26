//! Chat panel: messages between the players, interleaved with system notifications.

use egui::RichText;

use crate::net::protocol::MAX_CHAT_CHARS;

enum Line {
    Player {
        name: String,
        mine: bool,
        text: String,
    },
    System(String),
}

#[derive(Default)]
pub struct Chat {
    lines: Vec<Line>,
    input: String,
}

impl Chat {
    pub fn system(&mut self, text: impl Into<String>) {
        self.lines.push(Line::System(text.into()));
    }

    pub fn player(&mut self, name: &str, mine: bool, text: &str) {
        self.lines.push(Line::Player {
            name: name.to_string(),
            mine,
            text: text.to_string(),
        });
    }

    /// Draws the chat; returns a message the local player just sent.
    pub fn ui(&mut self, ui: &mut egui::Ui, can_send: bool) -> Option<String> {
        ui.add_space(4.0);
        ui.heading("Chat");
        ui.separator();
        let input_height = 34.0;
        egui::ScrollArea::vertical()
            .max_height((ui.available_height() - input_height).max(40.0))
            .auto_shrink([false, false])
            .stick_to_bottom(true)
            .show(ui, |ui| {
                for line in &self.lines {
                    match line {
                        Line::System(text) => {
                            ui.label(RichText::new(text).italics().weak());
                        }
                        Line::Player { name, mine, text } => {
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing.x = 0.0;
                                let color = if *mine {
                                    ui.visuals().hyperlink_color
                                } else {
                                    ui.visuals().warn_fg_color
                                };
                                ui.label(RichText::new(name).strong().color(color));
                                ui.label(format!(": {text}"));
                            });
                        }
                    }
                }
            });
        ui.separator();
        let mut sent = None;
        ui.add_enabled_ui(can_send, |ui| {
            let resp = ui.add(
                egui::TextEdit::singleline(&mut self.input)
                    .hint_text("Message… (Enter to send)")
                    .char_limit(MAX_CHAT_CHARS)
                    .desired_width(f32::INFINITY),
            );
            if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                let text = self.input.trim().to_string();
                if !text.is_empty() {
                    sent = Some(text);
                    self.input.clear();
                }
                resp.request_focus();
            }
        });
        sent
    }
}
