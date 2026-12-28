//! The state of one game: position, history, clocks, hints and result.

use serde::{Deserialize, Serialize};
use shakmaty::{
    CastlingMode, Chess, Color, EnPassantMode, Move, Position, Square, san::SanPlus, uci::UciMove,
    zobrist::Zobrist64,
};

use super::clock::{Clock, ClockSnap};
use super::config::ResolvedConfig;
use super::{HintKind, Side};

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
pub enum EndReason {
    Checkmate,
    Stalemate,
    InsufficientMaterial,
    ThreefoldRepetition,
    FiftyMoveRule,
    Resignation,
    Timeout,
    Agreement,
    Abandoned,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
pub struct GameResult {
    pub winner: Option<Side>,
    pub reason: EndReason,
}

impl GameResult {
    pub fn pgn(&self) -> &'static str {
        match self.winner {
            Some(Side::White) => "1-0",
            Some(Side::Black) => "0-1",
            None => "1/2-1/2",
        }
    }

    pub fn describe(&self) -> String {
        let how = match self.reason {
            EndReason::Checkmate => "checkmate",
            EndReason::Stalemate => "stalemate",
            EndReason::InsufficientMaterial => "insufficient material",
            EndReason::ThreefoldRepetition => "threefold repetition",
            EndReason::FiftyMoveRule => "the fifty-move rule",
            EndReason::Resignation => "resignation",
            EndReason::Timeout => "timeout",
            EndReason::Agreement => "agreement",
            EndReason::Abandoned => "abandonment",
        };
        match self.winner {
            Some(side) => format!("{} wins by {how}", side.name()),
            None => format!("Draw by {how}"),
        }
    }
}

#[derive(Clone, Debug)]
pub struct PlayedMove {
    pub mv: Move,
    pub uci: String,
    pub san: String,
    /// Hints the mover consulted before playing this move.
    pub hints: Vec<HintKind>,
    pub think_ms: i64,
}

/// Wire form of a played move.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub struct SnapMove {
    pub uci: String,
    pub hints: Vec<HintKind>,
    pub think_ms: i64,
}

/// Full authoritative game state, sent by the host to resynchronize the guest.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct Snapshot {
    pub moves: Vec<SnapMove>,
    pub clocks: ClockSnap,
    pub hints_left: [[u8; 2]; 2],
    pub hints_this_turn: Vec<HintKind>,
    pub result: Option<GameResult>,
    pub draw_offer: Option<Side>,
}

#[derive(Clone)]
pub struct MatchState {
    pub resolved: ResolvedConfig,
    pub start: Chess,
    pub pos: Chess,
    pub moves: Vec<PlayedMove>,
    pub clock: Clock,
    /// `[side][kind]` hints remaining.
    hints_left: [[u8; 2]; 2],
    /// Hints the side to move has consulted this turn.
    pub hints_this_turn: Vec<HintKind>,
    pub result: Option<GameResult>,
    pub draw_offer: Option<Side>,
    hashes: Vec<u64>,
}

fn kind_idx(kind: HintKind) -> usize {
    match kind {
        HintKind::Move => 0,
        HintKind::Piece => 1,
    }
}

fn hash(pos: &Chess) -> u64 {
    let z: Zobrist64 = pos.zobrist_hash(EnPassantMode::Legal);
    z.0
}

impl MatchState {
    pub fn new(resolved: ResolvedConfig) -> Result<Self, String> {
        let start = resolved.start_position()?;
        let w = resolved.handicap(Side::White);
        let b = resolved.handicap(Side::Black);
        let clock = Clock::new(
            resolved.config.timed,
            (w.base_secs, w.increment_secs),
            (b.base_secs, b.increment_secs),
        );
        let hints_left = [[w.move_hints, w.piece_hints], [b.move_hints, b.piece_hints]];
        Ok(MatchState {
            hashes: vec![hash(&start)],
            pos: start.clone(),
            start,
            resolved,
            moves: Vec::new(),
            clock,
            hints_left,
            hints_this_turn: Vec::new(),
            result: None,
            draw_offer: None,
        })
    }

    pub fn ply(&self) -> u32 {
        self.moves.len() as u32
    }

    pub fn turn(&self) -> Side {
        self.pos.turn().into()
    }

    pub fn is_over(&self) -> bool {
        self.result.is_some()
    }

    pub fn hints_left(&self, side: Side, kind: HintKind) -> u8 {
        self.hints_left[side.idx()][kind_idx(kind)]
    }

    /// Whether `side` has an unlimited supply of this kind of hint.
    pub fn unlimited_hints(&self, side: Side, kind: HintKind) -> bool {
        kind == HintKind::Piece && self.resolved.handicap(side).unlimited_piece_hints
    }

    /// Spend a hint if allowed: it must be `side`'s turn, the game must be running and a hint
    /// of that kind must remain.
    pub fn try_use_hint(&mut self, side: Side, kind: HintKind) -> bool {
        let unlimited = self.unlimited_hints(side, kind);
        if self.is_over() || self.turn() != side || (!unlimited && self.hints_left(side, kind) == 0)
        {
            return false;
        }
        if !unlimited {
            self.hints_left[side.idx()][kind_idx(kind)] -= 1;
        }
        self.hints_this_turn.push(kind);
        true
    }

    /// Undo a predicted hint use that the host rejected.
    pub fn refund_hint(&mut self, side: Side, kind: HintKind) {
        if !self.unlimited_hints(side, kind) {
            self.hints_left[side.idx()][kind_idx(kind)] += 1;
        }
        if let Some(i) = self.hints_this_turn.iter().position(|k| *k == kind) {
            self.hints_this_turn.remove(i);
        }
    }

    /// Parse a UCI move string in the current position.
    pub fn parse_uci(&self, uci: &str) -> Result<Move, String> {
        let u: UciMove = uci.parse().map_err(|e| format!("bad uci '{uci}': {e}"))?;
        u.to_move(&self.pos)
            .map_err(|e| format!("illegal move '{uci}': {e}"))
    }

    pub fn uci_of(mv: Move) -> String {
        UciMove::from_move(mv, CastlingMode::Standard).to_string()
    }

    /// Apply a legal move, charge the mover's clock and detect the end of the game.
    pub fn apply_move(&mut self, mv: Move, charged_ms: i64) -> Result<(), String> {
        if self.is_over() {
            return Err("game is over".into());
        }
        if !self.pos.is_legal(mv) {
            return Err(format!("illegal move {}", Self::uci_of(mv)));
        }
        let mover = self.turn();
        let san = SanPlus::from_move_and_play_unchecked(&mut self.pos, mv).to_string();
        self.moves.push(PlayedMove {
            mv,
            uci: Self::uci_of(mv),
            san,
            hints: std::mem::take(&mut self.hints_this_turn),
            think_ms: charged_ms,
        });
        self.hashes.push(hash(&self.pos));
        self.clock.on_move(mover, charged_ms);
        self.draw_offer = None;
        if let Some(r) = self.detect_end() {
            self.finish(r);
        }
        Ok(())
    }

    pub fn apply_uci(&mut self, uci: &str, charged_ms: i64) -> Result<Move, String> {
        let mv = self.parse_uci(uci)?;
        self.apply_move(mv, charged_ms)?;
        Ok(mv)
    }

    /// Results that follow from the position alone.
    pub fn detect_end(&self) -> Option<GameResult> {
        let reason = if self.pos.is_checkmate() {
            return Some(GameResult {
                winner: Some(self.turn().other()),
                reason: EndReason::Checkmate,
            });
        } else if self.pos.is_stalemate() {
            EndReason::Stalemate
        } else if self.pos.is_insufficient_material() {
            EndReason::InsufficientMaterial
        } else if self.repetitions() >= 3 {
            EndReason::ThreefoldRepetition
        } else if self.pos.halfmoves() >= 100 {
            EndReason::FiftyMoveRule
        } else {
            return None;
        };
        Some(GameResult {
            winner: None,
            reason,
        })
    }

    fn repetitions(&self) -> usize {
        let cur = *self.hashes.last().unwrap();
        self.hashes.iter().filter(|h| **h == cur).count()
    }

    pub fn finish(&mut self, result: GameResult) {
        if self.result.is_none() {
            self.result = Some(result);
            self.clock.stop();
            self.draw_offer = None;
        }
    }

    /// Result if `side` ran out of time: a loss, unless the opponent can't possibly mate.
    pub fn timeout_result(&self, side: Side) -> GameResult {
        let opp: Color = side.other().into();
        GameResult {
            winner: if self.pos.has_insufficient_material(opp) {
                None
            } else {
                Some(side.other())
            },
            reason: EndReason::Timeout,
        }
    }

    /// Side whose flag has fallen, allowing `grace_ms` of extra time.
    pub fn flagged(&self, grace_ms: i64) -> Option<Side> {
        if !self.clock.enabled || self.is_over() {
            return None;
        }
        let side = self.clock.running()?;
        (self.clock.remaining_now(side) <= -grace_ms).then_some(side)
    }

    pub fn last_move(&self) -> Option<Move> {
        self.moves.last().map(|m| m.mv)
    }

    /// Positions before each move, plus the final position (`moves.len() + 1` entries).
    pub fn positions(&self) -> Vec<Chess> {
        let mut out = Vec::with_capacity(self.moves.len() + 1);
        let mut pos = self.start.clone();
        out.push(pos.clone());
        for m in &self.moves {
            pos.play_unchecked(m.mv);
            out.push(pos.clone());
        }
        out
    }

    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            moves: self
                .moves
                .iter()
                .map(|m| SnapMove {
                    uci: m.uci.clone(),
                    hints: m.hints.clone(),
                    think_ms: m.think_ms,
                })
                .collect(),
            clocks: self.clock.snap(),
            hints_left: self.hints_left,
            hints_this_turn: self.hints_this_turn.clone(),
            result: self.result,
            draw_offer: self.draw_offer,
        }
    }

    pub fn from_snapshot(resolved: ResolvedConfig, snap: &Snapshot) -> Result<Self, String> {
        let mut st = MatchState::new(resolved)?;
        for m in &snap.moves {
            st.hints_this_turn = m.hints.clone();
            let mv = st.parse_uci(&m.uci)?;
            // Replay without end detection side effects on the clock; result comes from the snap.
            st.result = None;
            st.apply_move(mv, m.think_ms)?;
        }
        st.hints_left = snap.hints_left;
        st.hints_this_turn = snap.hints_this_turn.clone();
        st.result = snap.result;
        st.draw_offer = snap.draw_offer;
        st.clock.apply_snap(snap.clocks);
        Ok(st)
    }
}

/// Squares involved in a move for highlighting: (from, to), with castling shown as king → king's destination.
pub fn move_squares(mv: Move) -> Option<(Square, Square)> {
    match mv {
        Move::Castle { king, rook } => {
            let file = if rook.file() > king.file() {
                shakmaty::File::G
            } else {
                shakmaty::File::C
            };
            Some((king, Square::from_coords(file, king.rank())))
        }
        _ => Some((mv.from()?, mv.to())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::config::{ColorChoice, GameConfig};

    fn new_state(cfg: GameConfig) -> MatchState {
        MatchState::new(cfg.resolve(0)).unwrap()
    }

    fn std_state() -> MatchState {
        new_state(GameConfig {
            color: ColorChoice::HostWhite,
            ..Default::default()
        })
    }

    #[test]
    fn scholars_mate() {
        let mut st = std_state();
        for m in ["e2e4", "e7e5", "f1c4", "b8c6", "d1h5", "g8f6", "h5f7"] {
            st.apply_uci(m, 100).unwrap();
        }
        assert_eq!(
            st.result,
            Some(GameResult {
                winner: Some(Side::White),
                reason: EndReason::Checkmate
            })
        );
        assert_eq!(st.moves.last().unwrap().san, "Qxf7#");
        assert!(st.apply_uci("a7a6", 0).is_err());
    }

    #[test]
    fn threefold_repetition() {
        let mut st = std_state();
        for m in [
            "g1f3", "g8f6", "f3g1", "f6g8", "g1f3", "g8f6", "f3g1", "f6g8",
        ] {
            st.apply_uci(m, 0).unwrap();
        }
        assert_eq!(st.result.unwrap().reason, EndReason::ThreefoldRepetition);
    }

    #[test]
    fn hints_are_tagged_and_limited() {
        let mut cfg = GameConfig {
            color: ColorChoice::HostWhite,
            ..Default::default()
        };
        cfg.host.move_hints = 1;
        cfg.host.piece_hints = 1;
        let mut st = new_state(cfg);
        assert!(
            !st.try_use_hint(Side::Black, HintKind::Move),
            "not black's turn / no hints"
        );
        assert!(st.try_use_hint(Side::White, HintKind::Move));
        assert!(!st.try_use_hint(Side::White, HintKind::Move), "only one");
        assert!(st.try_use_hint(Side::White, HintKind::Piece));
        st.apply_uci("e2e4", 0).unwrap();
        assert_eq!(st.moves[0].hints, vec![HintKind::Move, HintKind::Piece]);
        assert!(st.hints_this_turn.is_empty());
    }

    #[test]
    fn unlimited_piece_hints_never_run_out() {
        let mut cfg = GameConfig {
            color: ColorChoice::HostWhite,
            ..Default::default()
        };
        cfg.host.unlimited_piece_hints = true;
        let mut st = new_state(cfg);
        for m in ["e2e4", "e7e5", "g1f3", "b8c6"] {
            if st.turn() == Side::White {
                assert!(st.try_use_hint(Side::White, HintKind::Piece));
            } else {
                assert!(!st.try_use_hint(Side::Black, HintKind::Piece));
            }
            st.apply_uci(m, 0).unwrap();
        }
        assert!(!st.try_use_hint(Side::White, HintKind::Move));
        assert_eq!(st.moves[2].hints, vec![HintKind::Piece]);
    }

    #[test]
    fn snapshot_roundtrip() {
        let mut st = std_state();
        st.apply_uci("e2e4", 0).unwrap();
        st.apply_uci("c7c5", 1234).unwrap();
        let snap = st.snapshot();
        let st2 = MatchState::from_snapshot(st.resolved.clone(), &snap).unwrap();
        assert_eq!(st2.pos, st.pos);
        assert_eq!(st2.snapshot().moves, snap.moves);
    }

    #[test]
    fn timeout_vs_bare_king_is_draw() {
        let st = std_state();
        assert_eq!(st.timeout_result(Side::White).winner, Some(Side::Black));
    }
}
