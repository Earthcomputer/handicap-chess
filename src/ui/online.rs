//! The online session screen: lobby, live game and post-game analysis.

use std::time::Duration;

use egui::{Color32, RichText};
use shakmaty::{Color, Move, Position, Role, Square, uci::UciMove};

use super::analysis::AnalysisView;
use super::board::{self, ARROW_BLUE, BoardOutput, BoardParams, BoardState};
use super::chat::Chat;
use crate::app::{EngineSlot, Feedback};
use crate::engine::analysis::fen_of;
use crate::engine::uci::EngineEvent;
use crate::game::clock::format_ms;
use crate::game::state::{MatchState, move_squares};
use crate::game::{HintKind, Side};
use crate::net::session::{Session, SessionEvent};
use crate::settings::Settings;
use crate::sound::Sfx;

pub enum HintView {
    None,
    Thinking {
        id: u64,
        kind: HintKind,
        ply: u32,
    },
    Shown {
        kind: HintKind,
        ply: u32,
        mv: Move,
        san: String,
    },
    Failed(String),
}

#[derive(Default)]
pub struct OnlineAction {
    pub leave: bool,
}

pub struct Online {
    pub session: Session,
    pub board: BoardState,
    /// Extra flip on top of the default orientation (own pieces at the bottom).
    pub flip: bool,
    pub premove: Option<(Square, Square)>,
    pub hint: HintView,
    pub analysis: Option<AnalysisView>,
    pub chat: Chat,
    /// What the last frame saw of the game, to detect starts, moves and endings.
    watch: GameWatch,
    /// Notices and sounds raised this frame, flushed to [`Feedback`] at the end of it.
    notices: Vec<String>,
    sounds: Vec<Sfx>,
}

#[derive(Default)]
struct GameWatch {
    active: bool,
    plies: usize,
    over: bool,
}

impl Online {
    pub fn new(session: Session) -> Self {
        Online {
            session,
            board: BoardState::default(),
            flip: false,
            premove: None,
            hint: HintView::None,
            analysis: None,
            chat: Chat::default(),
            watch: GameWatch::default(),
            notices: Vec::new(),
            sounds: Vec::new(),
        }
    }

    pub fn reset_for_new_game(&mut self) {
        self.board.clear();
        self.premove = None;
        self.hint = HintView::None;
        self.analysis = None;
        self.flip = false;
    }

    pub fn name_of(&self, side: Side) -> String {
        let opp = self.name_of_opponent();
        if Some(side) == self.session.my_side() {
            self.session.my_name.clone()
        } else {
            opp
        }
    }

    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        settings: &mut Settings,
        engine: &mut EngineSlot,
        feedback: &mut Feedback,
        engine_events: Vec<EngineEvent>,
    ) -> OnlineAction {
        let action = self.screen_ui(ui, settings, engine, engine_events);
        self.watch_game();
        for msg in self.notices.drain(..) {
            feedback.toast(msg);
        }
        for sfx in self.sounds.drain(..) {
            feedback.play(sfx);
        }
        action
    }

    /// A system notice: shown in the chat and as a pop-up.
    fn notify(&mut self, msg: impl Into<String>) {
        let msg = msg.into();
        self.chat.system(msg.clone());
        self.notices.push(msg);
    }

    /// Detect game start, new moves and game end, whoever caused them (local action,
    /// network message, prediction rollback or timeout).
    fn watch_game(&mut self) {
        let Some(game) = self.session.game.as_ref() else {
            self.watch.active = false;
            return;
        };
        let plies = game.moves.len();
        let over = game.is_over();
        // A fresh game either appears from the lobby or replaces a finished one.
        if !self.watch.active || (self.watch.over && !over) {
            self.watch = GameWatch {
                active: true,
                plies,
                over,
            };
            self.sounds.push(Sfx::GameStart);
            if let Some(side) = self.session.my_side() {
                self.notify(format!("New game: you play {}", side.name()));
            }
            return;
        }
        if plies > self.watch.plies
            && let Some(last) = game.moves.last()
        {
            self.sounds.push(if last.mv.is_castle() {
                Sfx::Castle
            } else if last.mv.is_capture() {
                Sfx::Capture
            } else {
                Sfx::Move
            });
        }
        let result = game.result;
        self.watch.plies = plies;
        if over && !self.watch.over {
            self.watch.over = true;
            self.sounds.push(Sfx::GameEnd);
            if let Some(r) = result {
                self.notify(r.describe());
            }
        }
    }

    fn screen_ui(
        &mut self,
        ui: &mut egui::Ui,
        settings: &mut Settings,
        engine: &mut EngineSlot,
        engine_events: Vec<EngineEvent>,
    ) -> OnlineAction {
        let mut action = OnlineAction::default();
        for ev in self.session.poll() {
            self.on_session_event(ev);
        }
        for ev in engine_events {
            self.on_engine_event(ev);
        }

        egui::Panel::left("chat")
            .default_size(240.0)
            .min_size(180.0)
            .show(ui, |ui| {
                let can_send =
                    self.session.disconnected.is_none() && self.session.opp_name.is_some();
                if let Some(text) = self.chat.ui(ui, can_send) {
                    self.session.send_chat(&text);
                    let me = self.session.my_name.clone();
                    self.chat.player(&me, true, &text);
                }
            });

        let Some(game) = self.session.game.as_ref() else {
            self.lobby_ui(ui, settings, engine, &mut action);
            return action;
        };
        if game.is_over() {
            if self.analysis.is_none() {
                self.analysis = Some(AnalysisView::new(game.clone(), settings.engine.analysis));
                self.board.clear();
                self.premove = None;
            }
            self.analysis_ui(ui, settings, engine, &mut action);
        } else {
            self.game_ui(ui, engine);
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        }
        action
    }

    fn on_session_event(&mut self, ev: SessionEvent) {
        let opp = self.name_of_opponent();
        match ev {
            SessionEvent::OpponentJoined(name) => self.notify(format!("{name} connected")),
            SessionEvent::GameStarted => self.reset_for_new_game(),
            SessionEvent::OpponentMoved(_) => self.try_premove(),
            SessionEvent::MoveRejected(reason) => {
                self.notify(format!("Move rejected by host ({reason}); resynchronized"));
                self.board.clear();
            }
            SessionEvent::HintRejected(_) => {
                self.notify("Hint refused by host");
                self.hint = HintView::None;
            }
            SessionEvent::OpponentUsedHint(kind) => {
                // Automatic every-turn hints aren't worth announcing.
                let auto = self
                    .session
                    .game
                    .as_ref()
                    .zip(self.session.my_side())
                    .is_some_and(|(g, me)| g.unlimited_hints(me.other(), kind));
                if auto {
                    return;
                }
                self.sounds.push(Sfx::Hint);
                self.notify(match kind {
                    HintKind::Move => format!("{opp} consulted an engine move hint"),
                    HintKind::Piece => format!("{opp} consulted a piece-type hint"),
                });
            }
            SessionEvent::DrawOffered => self.notify(format!("{opp} offers a draw")),
            SessionEvent::DrawDeclined => self.notify("Draw offer declined"),
            // Announced by `watch_game`, which also sees games ended locally.
            SessionEvent::GameOver(_) => {}
            SessionEvent::OpponentInLobby => self.notify(format!("{opp} is back in the lobby")),
            SessionEvent::Chat(text) => self.chat.player(&opp, false, &text),
            SessionEvent::Disconnected(reason) => self.notify(format!("Disconnected: {reason}")),
            SessionEvent::Error(e) => self.notify(format!("Error: {e}")),
            SessionEvent::ConfigChanged => {}
        }
    }

    fn name_of_opponent(&self) -> String {
        self.session
            .opp_name
            .clone()
            .unwrap_or_else(|| "Opponent".into())
    }

    fn try_premove(&mut self) {
        let Some((from, to)) = self.premove.take() else {
            return;
        };
        let Some(game) = self.session.game.as_ref() else {
            return;
        };
        let mv = game.pos.legal_moves().into_iter().find(|m| {
            m.from() == Some(from)
                && (move_squares(*m).map(|(_, t)| t) == Some(to) || m.to() == to)
                && m.promotion().is_none_or(|r| r == Role::Queen)
        });
        match mv {
            Some(mv) => {
                if let Err(e) = self.session.play_move(mv) {
                    self.notify(format!("Premove failed: {e}"));
                }
            }
            None => self.notify("Premove cancelled (illegal)"),
        }
    }

    fn on_engine_event(&mut self, ev: EngineEvent) {
        if let HintView::Thinking { id, kind, ply } = self.hint
            && let EngineEvent::BestMove { id: got, best, .. } = &ev
            && *got == id
        {
            self.hint = match (best, self.session.game.as_ref()) {
                (Some(uci), Some(game)) if game.ply() == ply => {
                    match uci
                        .parse::<UciMove>()
                        .ok()
                        .and_then(|u| u.to_move(&game.pos).ok())
                    {
                        Some(mv) => {
                            let auto = self
                                .session
                                .my_side()
                                .is_some_and(|me| game.unlimited_hints(me, kind));
                            if !auto {
                                self.sounds.push(Sfx::Hint);
                            }
                            HintView::Shown {
                                kind,
                                ply,
                                mv,
                                san: shakmaty::san::San::from_move(&game.pos, mv).to_string(),
                            }
                        }
                        None => HintView::Failed(format!("engine returned an illegal move {uci}")),
                    }
                }
                (None, _) => HintView::Failed("engine found no move".into()),
                _ => HintView::None,
            };
            return;
        }
        if let EngineEvent::Error(e) = &ev
            && matches!(self.hint, HintView::Thinking { .. })
        {
            self.hint = HintView::Failed(e.clone());
        }
        if let Some(a) = self.analysis.as_mut() {
            a.on_engine_event(&ev);
        }
    }

    fn request_hint(&mut self, kind: HintKind, engine: &mut EngineSlot) {
        let Some(eng) = engine.ready() else { return };
        if !self.session.use_hint(kind) {
            return;
        }
        let game = self.session.game.as_ref().unwrap();
        let auto = self
            .session
            .my_side()
            .is_some_and(|me| game.unlimited_hints(me, kind));
        if !auto {
            self.notify(match kind {
                HintKind::Move => "You consulted an engine move hint",
                HintKind::Piece => "You consulted a piece-type hint",
            });
        }
        let game = self.session.game.as_ref().unwrap();
        let strength = game.resolved.config.hint_strength;
        let moves = game.moves.iter().map(|m| m.uci.clone()).collect();
        let id = eng.search(
            fen_of(&game.start),
            moves,
            Some(strength.limit),
            strength.skill,
        );
        self.hint = HintView::Thinking {
            id,
            kind,
            ply: game.ply(),
        };
    }

    // ------------------------------------------------------------------ live game

    fn game_ui(&mut self, ui: &mut egui::Ui, engine: &mut EngineSlot) {
        let Some(me) = self.session.my_side() else {
            return;
        };
        // Hints only make sense for the ply they were requested at.
        let ply = self.session.game.as_ref().unwrap().ply();
        match &self.hint {
            HintView::Shown { ply: p, .. } | HintView::Thinking { ply: p, .. } if *p != ply => {
                self.hint = HintView::None
            }
            _ => {}
        }

        egui::Panel::right("game_side")
            .default_size(320.0)
            .min_size(260.0)
            .show(ui, |ui| self.game_side_panel(ui, me, engine));

        egui::CentralPanel::default_margins().show(ui, |ui| {
            let game = self.session.game.as_ref().unwrap();
            let my_turn = game.turn() == me && !self.session.has_pending_move();
            let mut arrows = Vec::new();
            if let HintView::Shown {
                kind: HintKind::Move,
                mv,
                ..
            } = &self.hint
                && let Some((a, b)) = move_squares(*mv)
            {
                arrows.push((a, b, ARROW_BLUE));
            }
            let pos = game.pos.clone();
            let last_move = game.last_move().and_then(move_squares);
            let params = BoardParams {
                pos: &pos,
                flipped: (me == Side::Black) != self.flip,
                mover: my_turn.then_some(me.into()),
                premover: (!my_turn).then_some(me.into()),
                last_move,
                premove: self.premove,
                arrows,
            };
            let size = ui.available_width().min(ui.available_height()).max(200.0);
            let out = ui
                .vertical_centered(|ui| board::board(ui, &mut self.board, &params, size))
                .inner;
            match out {
                Some(BoardOutput::Move(mv)) => {
                    if let Err(e) = self.session.play_move(mv) {
                        self.notify(e);
                    }
                }
                Some(BoardOutput::Premove(a, b)) => self.premove = Some((a, b)),
                Some(BoardOutput::CancelPremove) => self.premove = None,
                None => {}
            }
        });
    }

    fn clock_row(&self, ui: &mut egui::Ui, game: &MatchState, side: Side) {
        let running = game.clock.running() == Some(side);
        ui.horizontal(|ui| {
            let dot = if side == Side::White { "○" } else { "●" };
            ui.label(RichText::new(format!("{dot} {}", self.name_of(side))).strong());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if game.clock.enabled {
                    let ms = game.clock.remaining_now(side);
                    let mut text = RichText::new(format_ms(ms)).monospace().size(26.0);
                    if running {
                        text = text.strong().background_color(if ms < 10_000 {
                            Color32::from_rgb(140, 30, 30)
                        } else {
                            ui.visuals().selection.bg_fill
                        });
                    }
                    ui.label(text);
                } else if running {
                    ui.label("to move");
                }
            });
        });
        let h = game.resolved.handicap(side);
        let mut bits = Vec::new();
        if !h.removed.is_empty() {
            bits.push(format!("odds: {}", h.removed.join(" ")));
        }
        let (m, p) = (
            game.hints_left(side, HintKind::Move),
            game.hints_left(side, HintKind::Piece),
        );
        if h.move_hints > 0 {
            bits.push(format!("🔍 {m}/{} move hints", h.move_hints));
        }
        if h.unlimited_piece_hints {
            bits.push("♟ unlimited piece hints".into());
        } else if h.piece_hints > 0 {
            bits.push(format!("♟ {p}/{} piece hints", h.piece_hints));
        }
        if !bits.is_empty() {
            ui.label(RichText::new(bits.join(" · ")).small().weak());
        }
    }

    fn game_side_panel(&mut self, ui: &mut egui::Ui, me: Side, engine: &mut EngineSlot) {
        let game = self.session.game.as_ref().unwrap();
        ui.add_space(4.0);
        self.clock_row(ui, game, me.other());
        ui.separator();
        move_list(ui, game, None, &mut |_| {});
        ui.separator();
        self.clock_row(ui, game, me);
        ui.separator();

        // Hints.
        let my_turn = game.turn() == me && !self.session.has_pending_move();
        let left_move = game.hints_left(me, HintKind::Move);
        let left_piece = game.hints_left(me, HintKind::Piece);
        let auto_piece = game.unlimited_hints(me, HintKind::Piece);
        let thinking = matches!(self.hint, HintView::Thinking { .. });
        // Unlimited piece-type hints are fetched automatically once per turn.
        let mut clicked = (auto_piece
            && my_turn
            && !thinking
            && !game.hints_this_turn.contains(&HintKind::Piece)
            && engine.engine.as_ref().is_some_and(|e| e.is_ready()))
        .then_some(HintKind::Piece);
        if game.resolved.handicap(me).has_hints() {
            ui.heading("Engine help");
            let engine_ok = engine.engine.as_ref().is_some_and(|e| e.is_ready());
            ui.horizontal(|ui| {
                let enabled = my_turn && engine_ok && !thinking;
                let tip = if !engine_ok {
                    "No engine available — configure one in Settings"
                } else if !my_turn {
                    "Available on your turn"
                } else {
                    "Spend one hint"
                };
                if ui
                    .add_enabled(
                        enabled && left_move > 0,
                        egui::Button::new(format!("🔍 Best move ({left_move})")),
                    )
                    .on_hover_text(tip)
                    .on_disabled_hover_text(tip)
                    .clicked()
                {
                    clicked = Some(HintKind::Move);
                }
                if !auto_piece
                    && ui
                        .add_enabled(
                            enabled && left_piece > 0,
                            egui::Button::new(format!("♟ Piece type ({left_piece})")),
                        )
                        .on_hover_text(tip)
                        .on_disabled_hover_text(tip)
                        .clicked()
                {
                    clicked = Some(HintKind::Piece);
                }
            });
            match &self.hint {
                HintView::None => {}
                HintView::Thinking { .. } => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Engine thinking…");
                    });
                }
                HintView::Shown {
                    kind: HintKind::Move,
                    san,
                    ..
                } => {
                    ui.label(
                        RichText::new(format!("Engine suggests: {san}"))
                            .size(18.0)
                            .strong(),
                    );
                }
                HintView::Shown {
                    kind: HintKind::Piece,
                    mv,
                    ..
                } => {
                    let role = mv.role();
                    ui.horizontal(|ui| {
                        ui.add(board::piece_widget(
                            shakmaty::Piece {
                                color: me.into(),
                                role,
                            },
                            48.0,
                        ));
                        ui.label(
                            RichText::new(format!(
                                "Move your {}",
                                board::role_name(role).to_lowercase()
                            ))
                            .size(18.0)
                            .strong(),
                        );
                    });
                }
                HintView::Failed(e) => {
                    ui.colored_label(ui.visuals().error_fg_color, e);
                }
            }
            if let Some(kind) = clicked {
                self.request_hint(kind, engine);
            }
            ui.separator();
        }

        // Game controls.
        let game = self.session.game.as_ref().unwrap();
        let offer = game.draw_offer;
        ui.horizontal_wrapped(|ui| {
            if ui.button("🏳 Resign").clicked() {
                self.session.resign();
            }
            match offer {
                Some(s) if s == me => {
                    ui.add_enabled(false, egui::Button::new("½ Draw offered"));
                }
                Some(_) => {
                    ui.label("Draw offered:");
                    if ui.button("Accept").clicked() {
                        self.session.answer_draw(true);
                    }
                    if ui.button("Decline").clicked() {
                        self.session.answer_draw(false);
                    }
                }
                None => {
                    if ui.button("½ Offer draw").clicked() {
                        self.session.offer_draw();
                    }
                }
            }
            if ui.button("⟲ Flip").clicked() {
                self.flip = !self.flip;
            }
        });
        if self.premove.is_some() {
            ui.label(
                RichText::new("Premove set (right-click board to cancel)")
                    .small()
                    .weak(),
            );
        }
        ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
            ui.label(
                RichText::new(format!(
                    "{} · ping {} ms",
                    if self.session.is_host() {
                        "Hosting"
                    } else {
                        "Connected"
                    },
                    self.session.rtt_ms()
                ))
                .small()
                .weak(),
            );
        });
    }
}

/// Marker shown in move lists for hinted moves.
pub fn hint_marker(hints: &[HintKind]) -> String {
    hints
        .iter()
        .map(|h| match h {
            HintKind::Move => "🔍",
            HintKind::Piece => "♟",
        })
        .collect()
}

/// Scrollable two-column move list. `selected` highlights a ply (index into moves, 1-based
/// position index); clicking calls `on_click(position_index)`.
pub fn move_list(
    ui: &mut egui::Ui,
    game: &MatchState,
    selected: Option<usize>,
    on_click: &mut dyn FnMut(usize),
) {
    move_list_annotated(ui, game, selected, &|_| String::new(), on_click);
}

pub fn move_list_annotated(
    ui: &mut egui::Ui,
    game: &MatchState,
    selected: Option<usize>,
    annotate: &dyn Fn(usize) -> String,
    on_click: &mut dyn FnMut(usize),
) {
    let first_black = game.start.turn() == Color::Black;
    let start_no = game.start.fullmoves().get();
    egui::ScrollArea::vertical()
        .max_height(ui.available_height() * 0.45)
        .auto_shrink([false, false])
        .stick_to_bottom(selected.is_none())
        .show(ui, |ui| {
            egui::Grid::new("moves")
                .num_columns(3)
                .striped(true)
                .show(ui, |ui| {
                    let mut i = 0usize;
                    let mut no = start_no;
                    if first_black && !game.moves.is_empty() {
                        ui.label(format!("{no}."));
                        ui.label("…");
                        cell(ui, game, 0, selected, annotate, on_click);
                        ui.end_row();
                        i = 1;
                        no += 1;
                    }
                    while i < game.moves.len() {
                        ui.label(format!("{no}."));
                        cell(ui, game, i, selected, annotate, on_click);
                        if i + 1 < game.moves.len() {
                            cell(ui, game, i + 1, selected, annotate, on_click);
                        }
                        ui.end_row();
                        i += 2;
                        no += 1;
                    }
                });
        });
}

fn cell(
    ui: &mut egui::Ui,
    game: &MatchState,
    i: usize,
    selected: Option<usize>,
    annotate: &dyn Fn(usize) -> String,
    on_click: &mut dyn FnMut(usize),
) {
    let m = &game.moves[i];
    let text = format!("{}{} {}", m.san, annotate(i), hint_marker(&m.hints));
    let resp = ui.selectable_label(selected == Some(i + 1), text.trim_end());
    if resp.clicked() {
        on_click(i + 1);
    }
    if selected == Some(i + 1) {
        resp.scroll_to_me(None);
    }
}
