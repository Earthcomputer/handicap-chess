//! Post-game analysis screen and PGN export.

use egui::RichText;
use egui_plot::{Line, Plot, PlotPoints, VLine};
use shakmaty::{Chess, Move, Position, san::SanPlus, uci::UciMove};

use super::board::{self, ARROW_GREEN, BoardOutput, BoardParams, BoardState};
use super::online::{Online, OnlineAction, hint_marker, move_list_annotated};
use crate::app::EngineSlot;
use crate::engine::analysis::{
    GameAnalysis, fen_of, format_score, pv_to_san, to_white, win_percent,
};
use crate::engine::uci::{EngineEvent, SearchInfo};
use crate::game::config::Strength;
use crate::game::state::{MatchState, move_squares};
use crate::game::{HintKind, Side, now_millis};
use crate::settings::Settings;

/// A side line the user is exploring from a game position.
pub struct Explore {
    pub base: usize,
    pub pos: Chess,
    pub sans: Vec<String>,
    pub last: Option<Move>,
    pub search: Option<u64>,
    pub info: Option<SearchInfo>,
}

pub struct AnalysisView {
    pub game: MatchState,
    pub job: GameAnalysis,
    pub cursor: usize,
    pub board: BoardState,
    pub flipped: Option<bool>,
    pub explore: Option<Explore>,
}

impl AnalysisView {
    pub fn new(game: MatchState, strength: Strength) -> Self {
        let positions = game.positions();
        let cursor = positions.len() - 1;
        AnalysisView {
            job: GameAnalysis::new(positions, strength),
            game,
            cursor,
            board: BoardState::default(),
            flipped: None,
            explore: None,
        }
    }

    pub fn on_engine_event(&mut self, ev: &EngineEvent) {
        if self.job.on_event(ev) {
            return;
        }
        if let Some(x) = self.explore.as_mut() {
            match ev {
                EngineEvent::Info { id, info } if Some(*id) == x.search && info.score.is_some() => {
                    x.info = Some(info.clone());
                }
                _ => {}
            }
        }
    }

    fn drive_engine(&mut self, engine: &mut EngineSlot) {
        let Some(eng) = engine.ready() else { return };
        match self.explore.as_mut() {
            Some(x) => {
                if x.search.is_none() && !x.pos.is_game_over() {
                    self.job.pause();
                    x.search = Some(eng.search(
                        fen_of(&x.pos),
                        vec![],
                        None,
                        crate::game::config::SkillSetting::Full,
                    ));
                }
            }
            None => self.job.step(eng),
        }
    }

    fn leave_explore(&mut self, engine: &mut EngineSlot) {
        if self.explore.take().is_some()
            && let Some(e) = engine.engine.as_ref()
        {
            e.stop();
        }
    }

    pub fn pgn(&self, white: &str, black: &str) -> String {
        let g = &self.game;
        let result = g.result.map(|r| r.pgn()).unwrap_or("*");
        let mut out = String::new();
        let (y, m, d) = civil_date(now_millis() / 86_400_000);
        let mut tag = |k: &str, v: &str| {
            out.push_str(&format!(
                "[{k} \"{}\"]\n",
                v.replace('\\', "\\\\").replace('"', "\\\"")
            ));
        };
        tag("Event", "Handicap chess");
        tag("Site", "LAN");
        tag("Date", &format!("{y:04}.{m:02}.{d:02}"));
        tag("White", white);
        tag("Black", black);
        tag("Result", result);
        let start_fen = fen_of(&g.start);
        if g.start != Chess::default() {
            tag("SetUp", "1");
            tag("FEN", &start_fen);
        }
        if let Some(r) = g.result {
            tag("Termination", &r.describe());
        }
        for side in [Side::White, Side::Black] {
            let h = g.resolved.handicap(side);
            let mut bits = Vec::new();
            if !h.removed.is_empty() {
                bits.push(format!("odds {}", h.removed.join(",")));
            }
            if g.resolved.config.timed {
                bits.push(format!("{}+{}", h.base_secs, h.increment_secs));
            }
            if h.move_hints > 0 {
                bits.push(format!("{} move hints", h.move_hints));
            }
            if h.unlimited_piece_hints {
                bits.push("unlimited piece hints".into());
            } else if h.piece_hints > 0 {
                bits.push(format!("{} piece hints", h.piece_hints));
            }
            if !bits.is_empty() {
                tag(&format!("{}Handicap", side.name()), &bits.join("; "));
            }
        }
        out.push('\n');

        let mut body = String::new();
        let first_black = g.start.turn() == shakmaty::Color::Black;
        let mut no = g.start.fullmoves().get();
        for (i, m) in g.moves.iter().enumerate() {
            let white_move = (i % 2 == 0) != first_black;
            if white_move {
                body.push_str(&format!("{no}. "));
            } else if i == 0 {
                body.push_str(&format!("{no}... "));
            }
            body.push_str(&m.san);
            if let Some((_, Some(j))) = self.job.move_judgement(i) {
                body.push_str(j.symbol());
            }
            let mut comment = Vec::new();
            if let Some(Some(e)) = self.job.evals.get(i + 1) {
                let eval = match e.score {
                    crate::engine::uci::Score::Cp(cp) => format!("{:.2}", cp as f64 / 100.0),
                    crate::engine::uci::Score::Mate(n) => format!("#{n}"),
                };
                if e.terminal.is_none() {
                    comment.push(format!("[%eval {eval}]"));
                }
            }
            for h in &m.hints {
                comment.push(
                    match h {
                        HintKind::Move => "used engine move hint",
                        HintKind::Piece => "used piece-type hint",
                    }
                    .into(),
                );
            }
            if !comment.is_empty() {
                body.push_str(&format!(" {{ {} }}", comment.join(" ")));
            }
            body.push(' ');
            if !white_move {
                no += 1;
            }
        }
        body.push_str(result);
        // Wrap at ~80 columns.
        let mut line = String::new();
        for word in body.split(' ') {
            if line.len() + word.len() + 1 > 80 && !line.is_empty() {
                out.push_str(line.trim_end());
                out.push('\n');
                line.clear();
            }
            line.push_str(word);
            line.push(' ');
        }
        out.push_str(line.trim_end());
        out.push('\n');
        out
    }
}

/// (year, month, day) from days since the Unix epoch.
fn civil_date(days: u64) -> (i64, u32, u32) {
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    (y, m, d)
}

impl Online {
    pub(super) fn analysis_ui(
        &mut self,
        ui: &mut egui::Ui,
        _settings: &mut Settings,
        engine: &mut EngineSlot,
        action: &mut OnlineAction,
    ) {
        let me = self.session.my_side().unwrap_or(Side::White);
        let white = self.name_of(Side::White);
        let black = self.name_of(Side::Black);
        let connected = self.session.disconnected.is_none();
        let opp_in_lobby = self.session.opponent_in_lobby;
        let mut back_to_lobby = false;

        let a = self.analysis.as_mut().unwrap();
        a.drive_engine(engine);
        if !a.job.done() || a.explore.is_some() {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(200));
        }
        let last = a.job.positions.len() - 1;

        // Keyboard navigation.
        let (left, right, home, end) = ui.input(|i| {
            (
                i.key_pressed(egui::Key::ArrowLeft),
                i.key_pressed(egui::Key::ArrowRight),
                i.key_pressed(egui::Key::Home) || i.key_pressed(egui::Key::ArrowUp),
                i.key_pressed(egui::Key::End) || i.key_pressed(egui::Key::ArrowDown),
            )
        });
        let mut goto: Option<usize> = None;
        if left {
            goto = Some(a.cursor.saturating_sub(1));
        }
        if right {
            goto = Some((a.cursor + 1).min(last));
        }
        if home {
            goto = Some(0);
        }
        if end {
            goto = Some(last);
        }

        egui::Panel::right("analysis_side")
            .default_size(360.0)
            .min_size(280.0)
            .show(ui, |ui| {
                if let Some(r) = a.game.result {
                    ui.heading(r.describe());
                }
                ui.label(format!("{white} (White) vs {black} (Black)"));
                ui.horizontal(|ui| {
                    for (side, name) in [(Side::White, &white), (Side::Black, &black)] {
                        let acc = a
                            .job
                            .accuracy(side)
                            .map(|x| format!("{x:.0}%"))
                            .unwrap_or_else(|| "–".into());
                        ui.label(RichText::new(format!("{name}: {acc} accuracy")).strong());
                    }
                });
                if !a.job.done() {
                    ui.add(
                        egui::ProgressBar::new(a.job.progress()).text(if a.explore.is_some() {
                            "Analysis paused while exploring"
                        } else {
                            "Analyzing…"
                        }),
                    );
                }

                // Eval graph (White's win %).
                let points: Vec<[f64; 2]> = a
                    .job
                    .evals
                    .iter()
                    .enumerate()
                    .filter_map(|(i, e)| {
                        e.as_ref().map(|e| [i as f64, win_percent(e.score) - 50.0])
                    })
                    .collect();
                let cursor = a.cursor as f64;
                let resp = Plot::new("eval_graph")
                    .height(110.0)
                    .include_y(-50.0)
                    .include_y(50.0)
                    .include_x(0.0)
                    .include_x(last.max(1) as f64)
                    .allow_zoom(false)
                    .allow_drag(false)
                    .allow_scroll(false)
                    .allow_boxed_zoom(false)
                    .allow_double_click_reset(false)
                    .show_axes([false, false])
                    .show_grid([false, false])
                    .y_axis_formatter(|_, _| String::new())
                    .show(ui, |p| {
                        p.line(Line::new("White win %", PlotPoints::from(points)).fill(0.0));
                        p.vline(VLine::new("cursor", cursor));
                        p.pointer_coordinate()
                    });
                if resp.response.clicked()
                    && let Some(pt) = resp.inner
                {
                    goto = Some((pt.x.round().max(0.0) as usize).min(last));
                }

                ui.separator();
                let job = &a.job;
                let annotate = |i: usize| {
                    job.move_judgement(i)
                        .and_then(|(_, j)| j)
                        .map(|j| j.symbol().to_string())
                        .unwrap_or_default()
                };
                let selected = if a.explore.is_some() {
                    None
                } else {
                    Some(a.cursor)
                };
                move_list_annotated(ui, &a.game, selected, &annotate, &mut |i| goto = Some(i));
                ui.separator();

                ui.horizontal(|ui| {
                    if ui.button("⏮").clicked() {
                        goto = Some(0);
                    }
                    if ui.button("◀").clicked() {
                        goto = Some(a.cursor.saturating_sub(1));
                    }
                    if ui.button("▶").clicked() {
                        goto = Some((a.cursor + 1).min(last));
                    }
                    if ui.button("⏭").clicked() {
                        goto = Some(last);
                    }
                    if ui.button("⟲ Flip").clicked() {
                        a.flipped = Some(!a.flipped.unwrap_or(me == Side::Black));
                    }
                });

                // Details for the current position.
                if let Some(x) = &a.explore {
                    ui.label(RichText::new("Exploring a variation").strong());
                    ui.label(x.sans.join(" "));
                    match &x.info {
                        Some(info) => {
                            let turn: Side = x.pos.turn().into();
                            let score = to_white(info.score.unwrap(), turn);
                            let pv = pv_to_san(&x.pos, &info.pv);
                            ui.label(format!("{}  (depth {})", format_score(score), info.depth));
                            ui.label(RichText::new(pv.join(" ")).weak());
                        }
                        None if x.pos.is_game_over() => {
                            ui.label("Game over in this line");
                        }
                        None => {
                            ui.spinner();
                        }
                    }
                } else {
                    let i = a.cursor;
                    if i > 0 {
                        let m = &a.game.moves[i - 1];
                        let mut line = format!("{} {}", m.san, hint_marker(&m.hints));
                        if let Some((drop, Some(j))) = a.job.move_judgement(i - 1) {
                            line.push_str(&format!(" — {} (−{drop:.0}% win chance)", j.name()));
                        }
                        ui.label(RichText::new(line).strong());
                        if let Some(Some(before)) = a.job.evals.get(i - 1)
                            && let Some(best) = &before.best
                            && *best != m.uci
                        {
                            let san =
                                pv_to_san(&a.job.positions[i - 1], std::slice::from_ref(best));
                            if let Some(s) = san.first() {
                                ui.label(format!("Engine preferred {s}"));
                            }
                        }
                    }
                    if let Some(Some(e)) = a.job.evals.get(i) {
                        ui.label(format!("Eval: {}  (depth {})", e.label(), e.depth));
                        if !e.pv.is_empty() {
                            let pv = pv_to_san(&a.job.positions[i], &e.pv);
                            ui.label(RichText::new(format!("Best line: {}", pv.join(" "))).weak());
                        }
                    }
                    ui.label(
                        RichText::new("Make a move on the board to explore a variation.")
                            .small()
                            .weak(),
                    );
                }
                if let Some(x) = &a.explore
                    && ui.button("↩ Back to game").clicked()
                {
                    goto = Some(x.base);
                }

                ui.separator();
                ui.horizontal_wrapped(|ui| {
                    if ui.button("📋 Copy PGN").clicked() {
                        ui.ctx().copy_text(a.pgn(&white, &black));
                    }
                    if ui.button("💾 Save PGN…").clicked()
                        && let Some(path) = rfd::FileDialog::new()
                            .add_filter("PGN", &["pgn"])
                            .set_file_name("game.pgn")
                            .save_file()
                        && let Err(e) = std::fs::write(&path, a.pgn(&white, &black))
                    {
                        ui.colored_label(ui.visuals().error_fg_color, format!("Save failed: {e}"));
                    }
                });
                ui.horizontal_wrapped(|ui| {
                    if connected {
                        let label = if opp_in_lobby {
                            "↻ Back to lobby (opponent waiting)"
                        } else {
                            "↻ Back to lobby"
                        };
                        if ui.button(label).clicked() {
                            back_to_lobby = true;
                        }
                    }
                    if ui.button("Main menu").clicked() {
                        action.leave = true;
                    }
                });
            });

        if let Some(i) = goto {
            a.leave_explore(engine);
            a.cursor = i;
            a.board.clear();
        }

        egui::CentralPanel::default_margins().show(ui, |ui| {
            let flipped = a.flipped.unwrap_or(me == Side::Black);
            let (pos, last_move, arrows) = match &a.explore {
                Some(x) => {
                    let mut arrows = vec![];
                    if let Some(info) = &x.info
                        && let Some(u) = info.pv.first()
                        && let Ok(m) = u
                            .parse::<UciMove>()
                            .map_err(|_| ())
                            .and_then(|u| u.to_move(&x.pos).map_err(|_| ()))
                        && let Some((f, t)) = move_squares(m)
                    {
                        arrows.push((f, t, ARROW_GREEN));
                    }
                    (x.pos.clone(), x.last.and_then(move_squares), arrows)
                }
                None => {
                    let pos = a.job.positions[a.cursor].clone();
                    let last_move = (a.cursor > 0)
                        .then(|| a.game.moves[a.cursor - 1].mv)
                        .and_then(move_squares);
                    let mut arrows = vec![];
                    if let Some(Some(e)) = a.job.evals.get(a.cursor)
                        && let Some(best) = &e.best
                        && let Ok(m) = best
                            .parse::<UciMove>()
                            .map_err(|_| ())
                            .and_then(|u| u.to_move(&pos).map_err(|_| ()))
                        && let Some((f, t)) = move_squares(m)
                    {
                        arrows.push((f, t, ARROW_GREEN));
                    }
                    (pos, last_move, arrows)
                }
            };
            let params = BoardParams {
                pos: &pos,
                flipped,
                mover: (!pos.is_game_over()).then_some(pos.turn()),
                premover: None,
                last_move,
                premove: None,
                arrows,
            };
            let size = ui.available_width().min(ui.available_height()).max(200.0);
            ui.vertical_centered(|ui| {
                if let Some(BoardOutput::Move(mv)) = board::board(ui, &mut a.board, &params, size) {
                    // Start or extend an exploration line.
                    let x = a.explore.get_or_insert_with(|| Explore {
                        base: a.cursor,
                        pos: pos.clone(),
                        sans: vec![],
                        last: None,
                        search: None,
                        info: None,
                    });
                    x.sans
                        .push(SanPlus::from_move_and_play_unchecked(&mut x.pos, mv).to_string());
                    x.last = Some(mv);
                    x.search = None;
                    x.info = None;
                }
            });
        });

        if back_to_lobby {
            self.analysis = None;
            self.session.back_to_lobby();
            self.reset_for_new_game();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::config::{ColorChoice, GameConfig, SideHandicap};

    #[test]
    fn civil_dates() {
        assert_eq!(civil_date(0), (1970, 1, 1));
        assert_eq!(civil_date(20_449), (2025, 12, 27));
    }

    #[test]
    fn pgn_has_fen_hints_and_result() {
        let cfg = GameConfig {
            color: ColorChoice::HostWhite,
            host: SideHandicap {
                removed: vec!["b1".into()],
                move_hints: 1,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut st = MatchState::new(cfg.resolve(0)).unwrap();
        assert!(st.try_use_hint(Side::White, HintKind::Move));
        st.apply_uci("e2e4", 0).unwrap();
        st.apply_uci("e7e5", 0).unwrap();
        st.finish(crate::game::state::GameResult {
            winner: Some(Side::Black),
            reason: crate::game::state::EndReason::Resignation,
        });
        let view = AnalysisView::new(st, Strength::default_analysis());
        let pgn = view.pgn("Alice", "Bob");
        assert!(pgn.contains("[SetUp \"1\"]"));
        assert!(pgn.contains("[FEN \"rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/R1BQKBNR w KQkq - 0 1\"]"));
        assert!(pgn.contains("[WhiteHandicap \"odds b1; 300+3; 1 move hints\"]"));
        assert!(
            pgn.contains("1. e4 { used engine move hint } e5 0-1"),
            "{pgn}"
        );
    }
}
