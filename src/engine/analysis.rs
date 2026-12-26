//! Post-game analysis: per-position evaluation, move judgements and accuracy.

use shakmaty::{Chess, EnPassantMode, Position, fen::Fen, uci::UciMove};

use super::uci::{Engine, EngineEvent, Score, SearchInfo};
use crate::game::Side;
use crate::game::config::Strength;

/// Evaluation of one position, from White's point of view.
#[derive(Clone, Debug, PartialEq)]
pub struct PlyEval {
    pub score: Score,
    /// Best move in UCI, if the position isn't terminal.
    pub best: Option<String>,
    /// Principal variation in UCI.
    pub pv: Vec<String>,
    pub depth: u32,
    /// Set for checkmate/stalemate/etc. positions that weren't searched.
    pub terminal: Option<&'static str>,
}

impl PlyEval {
    pub fn label(&self) -> String {
        if let Some(t) = self.terminal {
            return t.to_string();
        }
        format_score(self.score)
    }
}

pub fn format_score(score: Score) -> String {
    match score {
        Score::Cp(cp) => format!("{:+.2}", cp as f64 / 100.0),
        Score::Mate(n) if n > 0 => format!("#{n}"),
        Score::Mate(n) => format!("#-{}", -n),
    }
}

/// Convert a side-to-move score to White's point of view.
pub fn to_white(score: Score, turn: Side) -> Score {
    match (turn, score) {
        (Side::White, s) => s,
        (Side::Black, Score::Cp(c)) => Score::Cp(-c),
        (Side::Black, Score::Mate(m)) => Score::Mate(-m),
    }
}

/// Centipawns, with mates mapped beyond the cap, clamped to ±1000 like lichess.
fn capped_cp(score: Score) -> f64 {
    let cp = match score {
        Score::Cp(c) => c as f64,
        Score::Mate(m) if m > 0 => 10_000.0,
        Score::Mate(_) => -10_000.0,
    };
    cp.clamp(-1000.0, 1000.0)
}

/// Lichess's win-probability model: White's winning chances in percent.
pub fn win_percent(score_white: Score) -> f64 {
    let cp = capped_cp(score_white);
    50.0 + 50.0 * (2.0 / (1.0 + (-0.00368208 * cp).exp()) - 1.0)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Judgement {
    Inaccuracy,
    Mistake,
    Blunder,
}

impl Judgement {
    pub fn symbol(self) -> &'static str {
        match self {
            Judgement::Inaccuracy => "?!",
            Judgement::Mistake => "?",
            Judgement::Blunder => "??",
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Judgement::Inaccuracy => "Inaccuracy",
            Judgement::Mistake => "Mistake",
            Judgement::Blunder => "Blunder",
        }
    }
}

/// Drop in the mover's win% between the positions before and after their move.
pub fn win_drop(before_white: Score, after_white: Score, mover: Side) -> f64 {
    let (b, a) = (win_percent(before_white), win_percent(after_white));
    let d = match mover {
        Side::White => b - a,
        Side::Black => a - b,
    };
    d.max(0.0)
}

pub fn judge(drop: f64) -> Option<Judgement> {
    if drop >= 30.0 {
        Some(Judgement::Blunder)
    } else if drop >= 20.0 {
        Some(Judgement::Mistake)
    } else if drop >= 10.0 {
        Some(Judgement::Inaccuracy)
    } else {
        None
    }
}

/// Lichess per-move accuracy from the win% drop.
pub fn move_accuracy(drop: f64) -> f64 {
    (103.1668 * (-0.04354 * drop).exp() - 3.1669).clamp(0.0, 100.0)
}

/// Evaluation of a finished position without searching.
pub fn terminal_eval(pos: &Chess) -> Option<PlyEval> {
    let (score, label) = if pos.is_checkmate() {
        let loser: Side = pos.turn().into();
        let cp = if loser == Side::White {
            -100_000
        } else {
            100_000
        };
        (
            Score::Cp(cp),
            if loser == Side::White {
                "0-1 #"
            } else {
                "1-0 #"
            },
        )
    } else if pos.is_stalemate() {
        (Score::Cp(0), "½ stalemate")
    } else if pos.is_insufficient_material() {
        (Score::Cp(0), "½ material")
    } else {
        return None;
    };
    Some(PlyEval {
        score,
        best: None,
        pv: Vec::new(),
        depth: 0,
        terminal: Some(label),
    })
}

pub fn eval_from_info(pos: &Chess, best: Option<String>, info: Option<SearchInfo>) -> PlyEval {
    let info = info.unwrap_or_default();
    let turn: Side = pos.turn().into();
    PlyEval {
        score: to_white(info.score.unwrap_or(Score::Cp(0)), turn),
        best: best.or_else(|| info.pv.first().cloned()),
        pv: info.pv,
        depth: info.depth,
        terminal: None,
    }
}

/// Convert a UCI line to SAN starting from `pos` (stops at the first illegal move).
pub fn pv_to_san(pos: &Chess, pv: &[String]) -> Vec<String> {
    let mut pos = pos.clone();
    let mut out = Vec::new();
    for u in pv {
        let Ok(mv) = u
            .parse::<UciMove>()
            .map_err(|_| ())
            .and_then(|u| u.to_move(&pos).map_err(|_| ()))
        else {
            break;
        };
        out.push(shakmaty::san::SanPlus::from_move_and_play_unchecked(&mut pos, mv).to_string());
    }
    out
}

pub fn fen_of(pos: &Chess) -> String {
    Fen::from_position(pos, EnPassantMode::Legal).to_string()
}

/// Sequential whole-game analysis driven by the UI each frame.
pub struct GameAnalysis {
    pub positions: Vec<Chess>,
    pub evals: Vec<Option<PlyEval>>,
    strength: Strength,
    next: usize,
    pending: Option<(u64, usize)>,
}

impl GameAnalysis {
    pub fn new(positions: Vec<Chess>, strength: Strength) -> Self {
        let n = positions.len();
        GameAnalysis {
            positions,
            evals: vec![None; n],
            strength,
            next: 0,
            pending: None,
        }
    }

    pub fn done(&self) -> bool {
        self.next >= self.positions.len() && self.pending.is_none()
    }

    pub fn progress(&self) -> f32 {
        let done = self.evals.iter().filter(|e| e.is_some()).count();
        done as f32 / self.positions.len().max(1) as f32
    }

    /// Paused (e.g. the user is exploring a variation with the engine).
    pub fn pause(&mut self) {
        self.pending = None;
    }

    /// Start the next search if idle.
    pub fn step(&mut self, engine: &mut Engine) {
        if self.pending.is_some() || !engine.is_ready() {
            return;
        }
        while self.next < self.positions.len() {
            let i = self.next;
            if self.evals[i].is_some() {
                self.next += 1;
                continue;
            }
            if let Some(t) = terminal_eval(&self.positions[i]) {
                self.evals[i] = Some(t);
                self.next += 1;
                continue;
            }
            let id = engine.search(
                fen_of(&self.positions[i]),
                Vec::new(),
                Some(self.strength.limit),
                self.strength.skill,
            );
            self.pending = Some((id, i));
            return;
        }
    }

    /// Feed an engine event. Returns true if it was ours.
    pub fn on_event(&mut self, ev: &EngineEvent) -> bool {
        let EngineEvent::BestMove { id, best, info } = ev else {
            return false;
        };
        let Some((pid, i)) = self.pending else {
            return false;
        };
        if *id != pid {
            return false;
        }
        self.evals[i] = Some(eval_from_info(
            &self.positions[i],
            best.clone(),
            info.clone(),
        ));
        self.pending = None;
        self.next = i + 1;
        true
    }

    /// Judgement and win% drop for move `i` (played from position `i`).
    pub fn move_judgement(&self, i: usize) -> Option<(f64, Option<Judgement>)> {
        let before = self.evals.get(i)?.as_ref()?;
        let after = self.evals.get(i + 1)?.as_ref()?;
        let mover: Side = self.positions[i].turn().into();
        let drop = win_drop(before.score, after.score, mover);
        Some((drop, judge(drop)))
    }

    /// Mean per-move accuracy for `side`, if any of its moves have been analyzed.
    pub fn accuracy(&self, side: Side) -> Option<f64> {
        let accs: Vec<f64> = (0..self.positions.len().saturating_sub(1))
            .filter(|&i| Side::from(self.positions[i].turn()) == side)
            .filter_map(|i| self.move_judgement(i).map(|(d, _)| move_accuracy(d)))
            .collect();
        (!accs.is_empty()).then(|| accs.iter().sum::<f64>() / accs.len() as f64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn win_percent_model() {
        assert!((win_percent(Score::Cp(0)) - 50.0).abs() < 1e-9);
        assert!(win_percent(Score::Cp(300)) > 75.0);
        assert!(win_percent(Score::Mate(3)) > 97.0);
        assert!(win_percent(Score::Mate(-3)) < 3.0);
        // Symmetric.
        assert!((win_percent(Score::Cp(150)) + win_percent(Score::Cp(-150)) - 100.0).abs() < 1e-9);
    }

    #[test]
    fn judgements() {
        // White drops from +1.0 to -3.0: a blunder.
        let d = win_drop(Score::Cp(100), Score::Cp(-300), Side::White);
        assert_eq!(judge(d), Some(Judgement::Blunder));
        // The same eval change is an improvement for Black.
        assert_eq!(win_drop(Score::Cp(100), Score::Cp(-300), Side::Black), 0.0);
        assert_eq!(judge(5.0), None);
        assert_eq!(judge(12.0), Some(Judgement::Inaccuracy));
        assert_eq!(judge(25.0), Some(Judgement::Mistake));
        assert!((move_accuracy(0.0) - 100.0).abs() < 0.01);
        assert!(move_accuracy(50.0) < 15.0);
    }

    #[test]
    fn to_white_flips_for_black() {
        assert_eq!(to_white(Score::Cp(50), Side::Black), Score::Cp(-50));
        assert_eq!(to_white(Score::Mate(2), Side::Black), Score::Mate(-2));
        assert_eq!(format_score(Score::Cp(-34)), "-0.34");
        assert_eq!(format_score(Score::Mate(-2)), "#-2");
    }

    #[test]
    fn pv_san_conversion() {
        let pos = Chess::default();
        let san = pv_to_san(
            &pos,
            &["e2e4".into(), "e7e5".into(), "g1f3".into(), "zzzz".into()],
        );
        assert_eq!(san, vec!["e4", "e5", "Nf3"]);
    }

    /// Runs only when a UCI engine is available (`stockfish` on PATH or `HC_ENGINE`).
    #[test]
    fn engine_hint_and_short_analysis() {
        use crate::engine::profile::EngineProfile;
        use crate::game::config::{SearchLimit, SkillSetting};
        use crate::net::conn::noop_waker;
        use std::time::Duration;

        let profile = EngineProfile {
            path: std::env::var("HC_ENGINE").unwrap_or_default(),
            ..Default::default()
        };
        if profile.resolve_path().is_none() {
            eprintln!("skipping: no engine found");
            return;
        }
        let mut engine = Engine::spawn(&profile, noop_waker()).unwrap();
        let t = Duration::from_secs(30);
        while !engine.is_ready() {
            match engine.recv_timeout(t) {
                Some(EngineEvent::Error(e)) => panic!("{e}"),
                None => panic!("engine never became ready"),
                _ => {}
            }
        }

        // Hint: a legal move from a position.
        let pos = Chess::default();
        let id = engine.search(
            fen_of(&pos),
            vec!["e2e4".into()],
            Some(SearchLimit::MoveTimeMs(200)),
            SkillSetting::Level(5),
        );
        let best = loop {
            if let Some(EngineEvent::BestMove { id: got, best, .. }) = engine.recv_timeout(t)
                && got == id
            {
                break best.unwrap();
            }
        };
        let after_e4 = pos
            .clone()
            .play(UciMove::from_ascii(b"e2e4").unwrap().to_move(&pos).unwrap())
            .unwrap();
        assert!(
            best.parse::<UciMove>().unwrap().to_move(&after_e4).is_ok(),
            "{best} legal"
        );

        // Four-ply analysis.
        let mut positions = vec![pos.clone()];
        let mut p = pos;
        for m in ["e2e4", "e7e5", "g1f3", "b8c6"] {
            let mv = m.parse::<UciMove>().unwrap().to_move(&p).unwrap();
            p = p.play(mv).unwrap();
            positions.push(p.clone());
        }
        let mut a = GameAnalysis::new(
            positions,
            Strength {
                skill: SkillSetting::Full,
                limit: SearchLimit::Depth(8),
            },
        );
        let deadline = std::time::Instant::now() + t;
        while !a.done() {
            assert!(std::time::Instant::now() < deadline);
            a.step(&mut engine);
            if let Some(ev) = engine.recv_timeout(Duration::from_millis(100)) {
                a.on_event(&ev);
            }
        }
        assert!(a.evals.iter().all(|e| e.is_some()));
        assert!(a.accuracy(Side::White).is_some());
    }
}
