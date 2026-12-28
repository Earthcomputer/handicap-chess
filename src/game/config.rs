//! Game configuration chosen by the host in the lobby, including per-player handicaps.

use serde::{Deserialize, Serialize};
use shakmaty::{CastlingMode, Chess, Color, Role, Setup, Square};

use super::Side;

/// Who plays White.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
pub enum ColorChoice {
    HostWhite,
    HostBlack,
    Random,
}

/// How strong the engine plays (applied via UCI options when supported).
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
pub enum SkillSetting {
    /// Full strength.
    Full,
    /// Stockfish-style `Skill Level` (0–20).
    Level(u8),
    /// `UCI_LimitStrength` + `UCI_Elo`.
    Elo(u32),
}

/// How long the engine searches.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
pub enum SearchLimit {
    MoveTimeMs(u32),
    Depth(u32),
    Nodes(u64),
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
pub struct Strength {
    pub skill: SkillSetting,
    pub limit: SearchLimit,
}

impl Strength {
    pub fn default_hint() -> Self {
        Strength {
            skill: SkillSetting::Full,
            limit: SearchLimit::MoveTimeMs(1000),
        }
    }
    pub fn default_analysis() -> Self {
        Strength {
            skill: SkillSetting::Full,
            limit: SearchLimit::Depth(18),
        }
    }
}

/// Handicaps (or lack of them) for one player.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub struct SideHandicap {
    /// Squares (from this player's own perspective, i.e. as if they played White)
    /// whose pieces are removed from the starting position. "b1" means the
    /// queen's knight, regardless of the color the player ends up with.
    pub removed: Vec<String>,
    pub base_secs: u32,
    pub increment_secs: u32,
    /// Number of full engine-move hints.
    pub move_hints: u8,
    /// Number of piece-type-only hints.
    pub piece_hints: u8,
    /// Piece-type hints are unlimited and shown automatically every turn
    /// (`piece_hints` is then ignored).
    #[serde(default)]
    pub unlimited_piece_hints: bool,
}

impl Default for SideHandicap {
    fn default() -> Self {
        SideHandicap {
            removed: Vec::new(),
            base_secs: 5 * 60,
            increment_secs: 3,
            move_hints: 0,
            piece_hints: 0,
            unlimited_piece_hints: false,
        }
    }
}

impl SideHandicap {
    pub fn removed_squares(&self) -> Vec<Square> {
        self.removed
            .iter()
            .filter_map(|s| s.parse::<Square>().ok())
            .collect()
    }

    pub fn toggle_removed(&mut self, sq: Square) {
        let name = sq.to_string();
        if let Some(i) = self.removed.iter().position(|s| *s == name) {
            self.removed.remove(i);
        } else {
            self.removed.push(name);
            self.removed.sort();
        }
    }

    pub fn has_hints(&self) -> bool {
        self.move_hints > 0 || self.has_piece_hints()
    }

    pub fn has_piece_hints(&self) -> bool {
        self.unlimited_piece_hints || self.piece_hints > 0
    }
}

/// Material-odds presets, expressed from the odds-giver's own perspective.
pub const MATERIAL_PRESETS: &[(&str, &[&str])] = &[
    ("None", &[]),
    ("f-pawn", &["f2"]),
    ("Queen's knight", &["b1"]),
    ("King's knight", &["g1"]),
    ("Queen's rook", &["a1"]),
    ("King's rook", &["h1"]),
    ("Queen", &["d1"]),
    ("Rook + knight", &["a1", "b1"]),
    ("Two knights", &["b1", "g1"]),
    ("Two rooks", &["a1", "h1"]),
    ("Queen + rook", &["d1", "a1"]),
];

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct GameConfig {
    pub color: ColorChoice,
    pub timed: bool,
    pub host: SideHandicap,
    pub guest: SideHandicap,
    pub hint_strength: Strength,
}

impl Default for GameConfig {
    fn default() -> Self {
        GameConfig {
            color: ColorChoice::Random,
            timed: true,
            host: SideHandicap::default(),
            guest: SideHandicap::default(),
            hint_strength: Strength::default_hint(),
        }
    }
}

/// A config with the colors resolved.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct ResolvedConfig {
    pub config: GameConfig,
    pub host_side: Side,
}

impl ResolvedConfig {
    pub fn handicap(&self, side: Side) -> &SideHandicap {
        if side == self.host_side {
            &self.config.host
        } else {
            &self.config.guest
        }
    }

    /// Build the starting position with all material handicaps applied.
    pub fn start_position(&self) -> Result<Chess, String> {
        let mut setup = Setup::default();
        for side in [Side::White, Side::Black] {
            let color: Color = side.into();
            for sq in self.handicap(side).removed_squares() {
                let sq = if side == Side::Black {
                    sq.flip_vertical()
                } else {
                    sq
                };
                if let Some(piece) = setup.board.piece_at(sq)
                    && piece.color == color
                    && piece.role != Role::King
                {
                    setup.board.discard_piece_at(sq);
                }
            }
        }
        // Castling rights are expressed as rook squares; drop any whose rook is gone.
        setup.castling_rights &= setup.board.rooks();
        setup
            .position::<Chess>(CastlingMode::Standard)
            .map_err(|e| format!("invalid start position: {e}"))
    }

    #[cfg(test)]
    pub fn start_fen(&self) -> Result<String, String> {
        Ok(shakmaty::fen::Fen::from_position(
            &self.start_position()?,
            shakmaty::EnPassantMode::Legal,
        )
        .to_string())
    }
}

impl GameConfig {
    /// Resolve colors. `seed` decides `Random` (lowest bit).
    pub fn resolve(&self, seed: u64) -> ResolvedConfig {
        let host_side = match self.color {
            ColorChoice::HostWhite => Side::White,
            ColorChoice::HostBlack => Side::Black,
            ColorChoice::Random => {
                if seed & 1 == 0 {
                    Side::White
                } else {
                    Side::Black
                }
            }
        };
        ResolvedConfig {
            config: self.clone(),
            host_side,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolved(host: SideHandicap, guest: SideHandicap, color: ColorChoice) -> ResolvedConfig {
        GameConfig {
            color,
            host,
            guest,
            ..Default::default()
        }
        .resolve(0)
    }

    fn removed(squares: &[&str]) -> SideHandicap {
        SideHandicap {
            removed: squares.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn no_handicap_is_standard_start() {
        let r = resolved(
            SideHandicap::default(),
            SideHandicap::default(),
            ColorChoice::HostWhite,
        );
        assert_eq!(
            r.start_fen().unwrap(),
            "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1"
        );
    }

    #[test]
    fn queen_odds_for_white_host() {
        let r = resolved(
            removed(&["d1"]),
            SideHandicap::default(),
            ColorChoice::HostWhite,
        );
        assert_eq!(
            r.start_fen().unwrap(),
            "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNB1KBNR w KQkq - 0 1"
        );
    }

    #[test]
    fn rook_odds_removes_castling_right_and_is_mirrored_for_black() {
        // Host plays Black and gives queen's rook odds: a8 is removed, black loses queenside castling.
        let r = resolved(
            removed(&["a1"]),
            SideHandicap::default(),
            ColorChoice::HostBlack,
        );
        assert_eq!(
            r.start_fen().unwrap(),
            "1nbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQk - 0 1"
        );
    }

    #[test]
    fn king_cannot_be_removed_and_both_sides_can_have_odds() {
        let r = resolved(
            removed(&["e1", "h1", "f2"]),
            removed(&["b1"]),
            ColorChoice::HostWhite,
        );
        assert_eq!(
            r.start_fen().unwrap(),
            "r1bqkbnr/pppppppp/8/8/8/8/PPPPP1PP/RNBQKBN1 w Qkq - 0 1"
        );
    }

    #[test]
    fn handicap_lookup_follows_colors() {
        let host = SideHandicap {
            move_hints: 3,
            ..Default::default()
        };
        let r = resolved(host, SideHandicap::default(), ColorChoice::HostBlack);
        assert_eq!(r.handicap(Side::Black).move_hints, 3);
        assert_eq!(r.handicap(Side::White).move_hints, 0);
    }
}
