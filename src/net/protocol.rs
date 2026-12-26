//! Wire protocol: one JSON object per line over TCP.

use serde::{Deserialize, Serialize};

use crate::game::HintKind;
use crate::game::clock::ClockSnap;
use crate::game::config::{GameConfig, ResolvedConfig};
use crate::game::state::{GameResult, Snapshot};

pub const PROTO_VERSION: u32 = 1;

/// Longest chat message, in characters; longer ones are truncated.
pub const MAX_CHAT_CHARS: usize = 500;

/// What a player's engine supports, so the lobby can warn about hint strength.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug, Default)]
pub struct EngineSummary {
    pub name: String,
    pub skill_level: bool,
    pub limit_elo: bool,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub enum Msg {
    // --- handshake / lobby ---
    Hello {
        proto: u32,
        name: String,
    },
    /// Host → guest whenever the host edits the config.
    Setup {
        config: GameConfig,
    },
    /// Guest → host. `engine` is `None` if the guest has no working engine.
    Ready {
        ready: bool,
        engine: Option<EngineSummary>,
    },
    /// Host → guest: game begins.
    Start {
        resolved: ResolvedConfig,
    },

    // --- game ---
    /// A move. From the host it carries the authoritative clocks after the move.
    Move {
        ply: u32,
        uci: String,
        think_ms: i64,
        clocks: Option<ClockSnap>,
    },
    /// Host → guest: the guest's move at `ply` was accepted.
    MoveAck {
        ply: u32,
        clocks: ClockSnap,
    },
    /// Host → guest: the guest's move was refused; adopt the snapshot.
    MoveReject {
        ply: u32,
        reason: String,
        snapshot: Snapshot,
    },
    /// Either direction: a hint was consulted at `ply`.
    HintUsed {
        ply: u32,
        kind: HintKind,
    },
    /// Host → guest: the guest's hint use was refused (quota or wrong turn).
    HintRejected {
        ply: u32,
        kind: HintKind,
    },
    /// Guest → host: please send a snapshot.
    ResyncRequest,
    /// Host → guest.
    Snapshot {
        snapshot: Snapshot,
    },
    Resign,
    DrawOffer,
    DrawAccept,
    DrawDecline,
    /// Host → guest: authoritative end of game.
    GameOver {
        result: GameResult,
        clocks: ClockSnap,
    },
    /// Either direction: go back to the lobby for another game.
    BackToLobby,
    /// Either direction: a chat message.
    Chat {
        text: String,
    },

    // --- liveness ---
    Ping {
        t: u64,
    },
    Pong {
        t: u64,
    },
}

impl Msg {
    pub fn encode(&self) -> String {
        let mut s = serde_json::to_string(self).expect("Msg always serializes");
        s.push('\n');
        s
    }

    pub fn decode(line: &str) -> Result<Msg, serde_json::Error> {
        serde_json::from_str(line.trim_end_matches(['\r', '\n']))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::Side;
    use crate::game::config::GameConfig;
    use crate::game::state::{EndReason, MatchState};

    #[test]
    fn roundtrip_all_variants() {
        let cfg = GameConfig::default();
        let resolved = cfg.resolve(1);
        let snap = MatchState::new(resolved.clone()).unwrap().snapshot();
        let clocks = snap.clocks;
        let msgs = vec![
            Msg::Hello {
                proto: PROTO_VERSION,
                name: "Alice".into(),
            },
            Msg::Setup {
                config: cfg.clone(),
            },
            Msg::Ready {
                ready: true,
                engine: Some(EngineSummary {
                    name: "Stockfish 17".into(),
                    skill_level: true,
                    limit_elo: true,
                }),
            },
            Msg::Start { resolved },
            Msg::Move {
                ply: 0,
                uci: "e2e4".into(),
                think_ms: 12,
                clocks: Some(clocks),
            },
            Msg::MoveAck { ply: 0, clocks },
            Msg::MoveReject {
                ply: 0,
                reason: "nope".into(),
                snapshot: snap.clone(),
            },
            Msg::HintUsed {
                ply: 3,
                kind: HintKind::Piece,
            },
            Msg::HintRejected {
                ply: 3,
                kind: HintKind::Move,
            },
            Msg::ResyncRequest,
            Msg::Snapshot { snapshot: snap },
            Msg::Resign,
            Msg::DrawOffer,
            Msg::DrawAccept,
            Msg::DrawDecline,
            Msg::GameOver {
                result: GameResult {
                    winner: Some(Side::Black),
                    reason: EndReason::Timeout,
                },
                clocks,
            },
            Msg::BackToLobby,
            Msg::Chat {
                text: "good luck!".into(),
            },
            Msg::Ping { t: 5 },
            Msg::Pong { t: 5 },
        ];
        for m in msgs {
            let line = m.encode();
            assert!(line.ends_with('\n') && !line[..line.len() - 1].contains('\n'));
            assert_eq!(Msg::decode(&line).unwrap(), m);
            // Windows peers may send CRLF.
            assert_eq!(Msg::decode(&line.replace('\n', "\r\n")).unwrap(), m);
        }
    }
}
