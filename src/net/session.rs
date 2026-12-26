//! A networked session between host and guest: lobby, game and post-game.
//!
//! The host is authoritative. The guest applies its own actions immediately (client-side
//! prediction), keeps a rollback copy of the last confirmed state, and reconciles when the
//! host acknowledges, rejects or overrides.

#[cfg(test)]
use std::time::Duration;

use shakmaty::Move;

use super::conn::{Connection, NetEvent};
use super::protocol::{EngineSummary, MAX_CHAT_CHARS, Msg, PROTO_VERSION};
use crate::game::clock::{MAX_LAG_COMP_MS, charge_for_remote_move};
use crate::game::config::GameConfig;
use crate::game::state::{EndReason, GameResult, MatchState};
use crate::game::{HintKind, Side, now_millis};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Role {
    Host,
    Guest,
}

#[derive(Clone, Debug, PartialEq)]
pub enum SessionEvent {
    OpponentJoined(String),
    ConfigChanged,
    GameStarted,
    OpponentMoved(Move),
    /// Our predicted move was refused and the state rolled back.
    MoveRejected(String),
    HintRejected(HintKind),
    OpponentUsedHint(HintKind),
    DrawOffered,
    DrawDeclined,
    GameOver(GameResult),
    OpponentInLobby,
    /// A chat message from the opponent.
    Chat(String),
    Disconnected(String),
    Error(String),
}

pub struct Session {
    pub conn: Connection,
    pub role: Role,
    pub my_name: String,
    pub opp_name: Option<String>,
    pub config: GameConfig,
    pub guest_ready: bool,
    pub guest_engine: Option<EngineSummary>,
    pub opponent_in_lobby: bool,
    pub game: Option<MatchState>,
    /// Guest only: confirmed state before an unacknowledged local move.
    rollback: Option<MatchState>,
    pub disconnected: Option<String>,
}

impl Session {
    pub fn new(conn: Connection, role: Role, my_name: String, config: GameConfig) -> Session {
        conn.send(Msg::Hello {
            proto: PROTO_VERSION,
            name: my_name.clone(),
        });
        let s = Session {
            conn,
            role,
            my_name,
            opp_name: None,
            config,
            guest_ready: false,
            guest_engine: None,
            opponent_in_lobby: true,
            game: None,
            rollback: None,
            disconnected: None,
        };
        if role == Role::Host {
            s.conn.send(Msg::Setup {
                config: s.config.clone(),
            });
        }
        s
    }

    pub fn is_host(&self) -> bool {
        self.role == Role::Host
    }

    pub fn my_side(&self) -> Option<Side> {
        let g = self.game.as_ref()?;
        Some(if self.is_host() {
            g.resolved.host_side
        } else {
            g.resolved.host_side.other()
        })
    }

    /// True while a local move awaits the host's confirmation.
    pub fn has_pending_move(&self) -> bool {
        self.rollback.is_some()
    }

    pub fn rtt_ms(&self) -> i64 {
        self.conn.rtt_ms()
    }

    // ---------------------------------------------------------------- lobby

    /// Host: change the config and push it to the guest.
    pub fn set_config(&mut self, config: GameConfig) {
        if self.is_host() && config != self.config {
            self.config = config;
            self.guest_ready = false;
            self.conn.send(Msg::Setup {
                config: self.config.clone(),
            });
        }
    }

    /// Guest: toggle ready.
    pub fn set_ready(&mut self, ready: bool, engine: Option<EngineSummary>) {
        if !self.is_host() {
            self.guest_ready = ready;
            self.conn.send(Msg::Ready { ready, engine });
        }
    }

    /// Host: start the game.
    pub fn start_game(&mut self) -> Result<(), String> {
        if !self.is_host() {
            return Err("only the host can start".into());
        }
        let resolved = self.config.resolve(now_millis() ^ (now_millis() >> 7));
        let game = MatchState::new(resolved.clone())?;
        self.conn.send(Msg::Start { resolved });
        self.game = Some(game);
        self.rollback = None;
        self.opponent_in_lobby = false;
        Ok(())
    }

    /// Return to the lobby (after a game).
    pub fn back_to_lobby(&mut self) {
        self.game = None;
        self.rollback = None;
        if !self.is_host() {
            // The guest must ready up again; the host keeps a ready flag the guest
            // may already have sent from the lobby.
            self.guest_ready = false;
        }
        self.conn.send(Msg::BackToLobby);
        if self.is_host() {
            self.conn.send(Msg::Setup {
                config: self.config.clone(),
            });
        }
    }

    // ---------------------------------------------------------------- game actions

    fn my_turn(&self) -> bool {
        match (&self.game, self.my_side()) {
            (Some(g), Some(side)) => !g.is_over() && g.turn() == side,
            _ => false,
        }
    }

    /// Play a local move. Returns an error if it's not our turn or the move is illegal.
    pub fn play_move(&mut self, mv: Move) -> Result<(), String> {
        if !self.my_turn() || self.has_pending_move() {
            return Err("not your turn".into());
        }
        let game = self.game.as_mut().unwrap();
        let ply = game.ply();
        let think_ms = game.clock.elapsed_ms();
        if self.role == Role::Guest {
            self.rollback = Some(game.clone());
        }
        let game = self.game.as_mut().unwrap();
        if let Err(e) = game.apply_move(mv, think_ms) {
            self.rollback = None;
            return Err(e);
        }
        let uci = MatchState::uci_of(mv);
        match self.role {
            Role::Host => {
                let clocks = game.clock.snap();
                let result = game.result;
                self.conn.send(Msg::Move {
                    ply,
                    uci,
                    think_ms,
                    clocks: Some(clocks),
                });
                if let Some(result) = result {
                    self.conn.send(Msg::GameOver { result, clocks });
                }
            }
            Role::Guest => self.conn.send(Msg::Move {
                ply,
                uci,
                think_ms,
                clocks: None,
            }),
        }
        Ok(())
    }

    /// Consult a hint (spends it). The engine search itself is run by the caller.
    pub fn use_hint(&mut self, kind: HintKind) -> bool {
        let Some(side) = self.my_side() else {
            return false;
        };
        if self.has_pending_move() {
            return false;
        }
        let game = self.game.as_mut().unwrap();
        if !game.try_use_hint(side, kind) {
            return false;
        }
        self.conn.send(Msg::HintUsed {
            ply: game.ply(),
            kind,
        });
        true
    }

    pub fn resign(&mut self) {
        let Some(side) = self.my_side() else { return };
        let game = self.game.as_mut().unwrap();
        if game.is_over() {
            return;
        }
        let result = GameResult {
            winner: Some(side.other()),
            reason: EndReason::Resignation,
        };
        match self.role {
            Role::Host => self.host_finish(result),
            Role::Guest => {
                // Predict; the host's GameOver will confirm (or override).
                if let Some(rb) = self.rollback.take() {
                    *game = rb;
                }
                game.finish(result);
                self.conn.send(Msg::Resign);
            }
        }
    }

    pub fn send_chat(&mut self, text: &str) {
        let text = text.chars().take(MAX_CHAT_CHARS).collect();
        self.conn.send(Msg::Chat { text });
    }

    pub fn offer_draw(&mut self) {
        let Some(side) = self.my_side() else { return };
        let game = self.game.as_mut().unwrap();
        if game.is_over() || game.draw_offer.is_some() {
            return;
        }
        game.draw_offer = Some(side);
        self.conn.send(Msg::DrawOffer);
    }

    pub fn answer_draw(&mut self, accept: bool) {
        let Some(side) = self.my_side() else { return };
        let game = self.game.as_mut().unwrap();
        if game.is_over() || game.draw_offer != Some(side.other()) {
            return;
        }
        game.draw_offer = None;
        if !accept {
            self.conn.send(Msg::DrawDecline);
            return;
        }
        let result = GameResult {
            winner: None,
            reason: EndReason::Agreement,
        };
        match self.role {
            Role::Host => self.host_finish(result),
            Role::Guest => {
                game.finish(result);
                self.conn.send(Msg::DrawAccept);
            }
        }
    }

    fn host_finish(&mut self, result: GameResult) {
        if let Some(game) = self.game.as_mut() {
            game.finish(result);
            self.conn.send(Msg::GameOver {
                result,
                clocks: game.clock.snap(),
            });
        }
    }

    fn guest_side(&self) -> Option<Side> {
        self.game.as_ref().map(|g| g.resolved.host_side.other())
    }

    fn host_side(&self) -> Option<Side> {
        self.game.as_ref().map(|g| g.resolved.host_side)
    }

    // ---------------------------------------------------------------- event pump

    /// Process all pending network events and timers. Call every frame.
    pub fn poll(&mut self) -> Vec<SessionEvent> {
        let mut events = Vec::new();
        while let Some(ev) = self.conn.try_recv() {
            self.handle(ev, &mut events);
        }
        self.tick(&mut events);
        events
    }

    /// Blocking variant for tests: wait up to `d` for at least one event.
    #[cfg(test)]
    pub fn poll_wait(&mut self, d: Duration) -> Vec<SessionEvent> {
        let mut events = Vec::new();
        if let Some(ev) = self.conn.recv_timeout(d) {
            self.handle(ev, &mut events);
        }
        events.extend(self.poll());
        events
    }

    fn tick(&mut self, events: &mut Vec<SessionEvent>) {
        if self.role != Role::Host {
            return;
        }
        let rtt = self.rtt_ms();
        let guest = self.guest_side();
        let Some(game) = self.game.as_ref() else {
            return;
        };
        // Allow the guest's in-flight move the same lag allowance it gets on moves.
        let grace = |side: Side| {
            if Some(side) == guest {
                rtt.clamp(0, MAX_LAG_COMP_MS)
            } else {
                0
            }
        };
        if let Some(side) = game.clock.running()
            && let Some(flagged) = game.flagged(grace(side))
        {
            let result = game.timeout_result(flagged);
            self.host_finish(result);
            events.push(SessionEvent::GameOver(result));
        }
    }

    fn handle(&mut self, ev: NetEvent, events: &mut Vec<SessionEvent>) {
        let msg = match ev {
            NetEvent::Msg(m) => m,
            NetEvent::Disconnected(reason) => {
                self.disconnected = Some(reason.clone());
                if let (Some(side), Some(game)) = (self.my_side(), self.game.as_mut())
                    && !game.is_over()
                {
                    if let Some(rb) = self.rollback.take() {
                        *game = rb;
                    }
                    let result = GameResult {
                        winner: Some(side),
                        reason: EndReason::Abandoned,
                    };
                    game.finish(result);
                    events.push(SessionEvent::GameOver(result));
                }
                events.push(SessionEvent::Disconnected(reason));
                return;
            }
        };
        match self.role {
            Role::Host => self.handle_as_host(msg, events),
            Role::Guest => self.handle_as_guest(msg, events),
        }
    }

    fn handle_common(&mut self, msg: &Msg, events: &mut Vec<SessionEvent>) -> bool {
        match msg {
            Msg::Hello { proto, name } => {
                if *proto != PROTO_VERSION {
                    events.push(SessionEvent::Error(format!(
                        "protocol mismatch: opponent v{proto}, us v{PROTO_VERSION}"
                    )));
                    self.disconnected = Some("protocol mismatch".into());
                } else {
                    self.opp_name = Some(name.clone());
                    events.push(SessionEvent::OpponentJoined(name.clone()));
                }
                true
            }
            Msg::DrawOffer => {
                if let (Some(side), Some(game)) = (self.my_side(), self.game.as_mut())
                    && !game.is_over()
                {
                    game.draw_offer = Some(side.other());
                    events.push(SessionEvent::DrawOffered);
                }
                true
            }
            Msg::DrawDecline => {
                if let Some(game) = self.game.as_mut() {
                    game.draw_offer = None;
                }
                events.push(SessionEvent::DrawDeclined);
                true
            }
            Msg::Chat { text } => {
                let text: String = text.chars().take(MAX_CHAT_CHARS).collect();
                events.push(SessionEvent::Chat(text));
                true
            }
            Msg::BackToLobby => {
                self.opponent_in_lobby = true;
                if self.is_host() {
                    self.guest_ready = false;
                }
                events.push(SessionEvent::OpponentInLobby);
                true
            }
            _ => false,
        }
    }

    fn handle_as_host(&mut self, msg: Msg, events: &mut Vec<SessionEvent>) {
        if self.handle_common(&msg, events) {
            return;
        }
        let rtt = self.rtt_ms();
        let guest = self.guest_side().unwrap_or(Side::Black);
        match msg {
            Msg::Ready { ready, engine } => {
                self.guest_ready = ready;
                self.guest_engine = engine;
                self.opponent_in_lobby = true;
                events.push(SessionEvent::ConfigChanged);
            }
            Msg::Move {
                ply, uci, think_ms, ..
            } => {
                let Some(game) = self.game.as_mut() else {
                    return;
                };
                let reject = |game: &MatchState, reason: String| Msg::MoveReject {
                    ply,
                    reason,
                    snapshot: game.snapshot(),
                };
                if game.is_over() {
                    // The game ended (e.g. on time) while the move was in flight; the
                    // guest already has, or will get, our GameOver.
                    return;
                }
                if ply != game.ply() || game.turn() != guest {
                    let m = reject(game, "out of turn".into());
                    self.conn.send(m);
                    return;
                }
                let mv = match game.parse_uci(&uci) {
                    Ok(mv) => mv,
                    Err(e) => {
                        let m = reject(game, e);
                        self.conn.send(m);
                        return;
                    }
                };
                let observed = game.clock.elapsed_ms();
                let charged = charge_for_remote_move(think_ms, observed, rtt);
                if game.clock.enabled
                    && game.clock.running() == Some(guest)
                    && game.clock.remaining_at_turn_start(guest) - charged < 0
                {
                    let result = game.timeout_result(guest);
                    self.host_finish(result);
                    events.push(SessionEvent::GameOver(result));
                    return;
                }
                game.apply_move(mv, charged).expect("validated above");
                let clocks = game.clock.snap();
                let result = game.result;
                self.conn.send(Msg::MoveAck { ply, clocks });
                events.push(SessionEvent::OpponentMoved(mv));
                if let Some(result) = result {
                    self.conn.send(Msg::GameOver { result, clocks });
                    events.push(SessionEvent::GameOver(result));
                }
            }
            Msg::HintUsed { ply, kind } => {
                let Some(game) = self.game.as_mut() else {
                    return;
                };
                if ply == game.ply() && game.try_use_hint(guest, kind) {
                    events.push(SessionEvent::OpponentUsedHint(kind));
                } else {
                    self.conn.send(Msg::HintRejected { ply, kind });
                }
            }
            Msg::Resign => {
                if self.game.as_ref().is_some_and(|g| !g.is_over()) {
                    let result = GameResult {
                        winner: Some(guest.other()),
                        reason: EndReason::Resignation,
                    };
                    self.host_finish(result);
                    events.push(SessionEvent::GameOver(result));
                }
            }
            Msg::DrawAccept => {
                let host = self.host_side();
                if let Some(game) = self.game.as_ref()
                    && !game.is_over()
                    && game.draw_offer == host
                {
                    let result = GameResult {
                        winner: None,
                        reason: EndReason::Agreement,
                    };
                    self.host_finish(result);
                    events.push(SessionEvent::GameOver(result));
                }
            }
            Msg::ResyncRequest => {
                if let Some(game) = self.game.as_ref() {
                    self.conn.send(Msg::Snapshot {
                        snapshot: game.snapshot(),
                    });
                }
            }
            _ => {}
        }
    }

    fn adopt_snapshot(&mut self, snapshot: &crate::game::state::Snapshot) -> Result<(), String> {
        let resolved = self
            .game
            .as_ref()
            .map(|g| g.resolved.clone())
            .ok_or("no game")?;
        self.game = Some(MatchState::from_snapshot(resolved, snapshot)?);
        self.rollback = None;
        Ok(())
    }

    fn handle_as_guest(&mut self, msg: Msg, events: &mut Vec<SessionEvent>) {
        if self.handle_common(&msg, events) {
            return;
        }
        match msg {
            Msg::Setup { config } => {
                if config != self.config {
                    self.config = config;
                    self.guest_ready = false;
                }
                events.push(SessionEvent::ConfigChanged);
            }
            Msg::Start { resolved } => match MatchState::new(resolved) {
                Ok(g) => {
                    self.config = g.resolved.config.clone();
                    self.game = Some(g);
                    self.rollback = None;
                    self.opponent_in_lobby = false;
                    events.push(SessionEvent::GameStarted);
                }
                Err(e) => events.push(SessionEvent::Error(e)),
            },
            Msg::MoveAck { ply, clocks } => {
                if let Some(rb) = &self.rollback
                    && rb.ply() == ply
                {
                    self.rollback = None;
                    if let Some(g) = self.game.as_mut()
                        && !g.is_over()
                    {
                        g.clock.apply_snap(clocks);
                    }
                }
            }
            Msg::MoveReject {
                reason, snapshot, ..
            } => {
                if let Err(e) = self.adopt_snapshot(&snapshot) {
                    events.push(SessionEvent::Error(e));
                }
                events.push(SessionEvent::MoveRejected(reason));
            }
            Msg::Snapshot { snapshot } => {
                if let Err(e) = self.adopt_snapshot(&snapshot) {
                    events.push(SessionEvent::Error(e));
                }
            }
            Msg::Move {
                ply,
                uci,
                think_ms,
                clocks,
            } => {
                let in_sync =
                    self.rollback.is_none() && self.game.as_ref().is_some_and(|g| g.ply() == ply);
                if !in_sync {
                    self.conn.send(Msg::ResyncRequest);
                    return;
                }
                let game = self.game.as_mut().unwrap();
                match game.apply_uci(&uci, think_ms) {
                    Ok(mv) => {
                        if let Some(c) = clocks
                            && !game.is_over()
                        {
                            // Starts our clock from the moment we display the move.
                            game.clock.apply_snap(c);
                        }
                        events.push(SessionEvent::OpponentMoved(mv));
                    }
                    Err(_) => self.conn.send(Msg::ResyncRequest),
                }
            }
            Msg::HintUsed { ply, kind } => {
                let host = self.host_side();
                if let (Some(game), Some(host)) = (self.game.as_mut(), host)
                    && ply == game.ply()
                    && game.try_use_hint(host, kind)
                {
                    events.push(SessionEvent::OpponentUsedHint(kind));
                }
            }
            Msg::HintRejected { kind, .. } => {
                let me = self.my_side();
                if let (Some(game), Some(me)) = (self.game.as_mut(), me) {
                    game.refund_hint(me, kind);
                    if let Some(rb) = self.rollback.as_mut() {
                        rb.refund_hint(me, kind);
                    }
                }
                events.push(SessionEvent::HintRejected(kind));
            }
            Msg::GameOver { result, clocks } => {
                let Some(game) = self.game.as_mut() else {
                    return;
                };
                if let Some(rb) = self.rollback.take() {
                    // Keep our predicted move only if it is what ended the game.
                    if game.result != Some(result) {
                        *game = rb;
                    }
                }
                game.result = None;
                game.clock.apply_snap(clocks);
                game.finish(result);
                events.push(SessionEvent::GameOver(result));
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::config::ColorChoice;
    use crate::net::conn::{Listener, connect, noop_waker};

    const T: Duration = Duration::from_secs(5);

    fn pair(config: GameConfig) -> (Session, Session) {
        let listener = Listener::bind(0, noop_waker()).unwrap();
        let rx = connect(format!("127.0.0.1:{}", listener.port), noop_waker());
        let gconn = rx.recv_timeout(T).unwrap().unwrap();
        let hconn = listener.accept_timeout(T).unwrap().unwrap();
        let mut host = Session::new(hconn, Role::Host, "host".into(), config);
        let mut guest = Session::new(gconn, Role::Guest, "guest".into(), GameConfig::default());
        wait_until(&mut guest, |s| {
            s.opp_name.is_some() && s.config == host.config
        });
        guest.set_ready(true, None);
        wait_until(&mut host, |s| s.guest_ready && s.opp_name.is_some());
        host.start_game().unwrap();
        wait_until(&mut guest, |s| s.game.is_some());
        (host, guest)
    }

    fn wait_until(s: &mut Session, mut cond: impl FnMut(&Session) -> bool) {
        let deadline = std::time::Instant::now() + T;
        while !cond(s) {
            assert!(std::time::Instant::now() < deadline, "timed out waiting");
            s.poll_wait(Duration::from_millis(20));
        }
    }

    fn uci(s: &Session, m: &str) -> Move {
        s.game.as_ref().unwrap().parse_uci(m).unwrap()
    }

    fn host_white(mut cfg: GameConfig) -> GameConfig {
        cfg.color = ColorChoice::HostWhite;
        cfg
    }

    #[test]
    fn scholars_mate_with_guest_hint() {
        let mut cfg = host_white(GameConfig::default());
        cfg.guest.move_hints = 1;
        let (mut host, mut guest) = pair(cfg);
        let moves = ["e2e4", "e7e5", "f1c4", "b8c6", "d1h5", "g8f6", "h5f7"];
        for (i, m) in moves.iter().enumerate() {
            if i % 2 == 0 {
                host.play_move(uci(&host, m)).unwrap();
                wait_until(&mut guest, |s| {
                    s.game.as_ref().unwrap().ply() == i as u32 + 1
                });
            } else {
                if i == 3 {
                    assert!(guest.use_hint(HintKind::Move));
                    assert!(!guest.use_hint(HintKind::Move), "quota of one");
                }
                guest.play_move(uci(&guest, m)).unwrap();
                assert!(guest.has_pending_move());
                wait_until(&mut host, |s| {
                    s.game.as_ref().unwrap().ply() == i as u32 + 1
                });
                wait_until(&mut guest, |s| !s.has_pending_move());
            }
        }
        wait_until(&mut guest, |s| s.game.as_ref().unwrap().is_over());
        let (hg, gg) = (host.game.as_ref().unwrap(), guest.game.as_ref().unwrap());
        assert_eq!(hg.result.unwrap().reason, EndReason::Checkmate);
        assert_eq!(hg.result, gg.result);
        assert_eq!(hg.pos, gg.pos);
        assert_eq!(hg.moves[3].hints, vec![HintKind::Move]);
        assert_eq!(gg.moves[3].hints, vec![HintKind::Move]);
        assert_eq!(hg.hints_left(Side::Black, HintKind::Move), 0);
    }

    #[test]
    fn guest_resignation_and_rejected_move() {
        let (mut host, mut guest) = pair(host_white(GameConfig::default()));
        host.play_move(uci(&host, "d2d4")).unwrap();
        wait_until(&mut guest, |s| s.game.as_ref().unwrap().ply() == 1);

        // A desynced move (wrong ply) is rejected and the guest adopts the host snapshot.
        guest.conn.send(Msg::Move {
            ply: 7,
            uci: "d7d5".into(),
            think_ms: 0,
            clocks: None,
        });
        let mut rejected = false;
        let deadline = std::time::Instant::now() + T;
        while !rejected {
            assert!(std::time::Instant::now() < deadline);
            host.poll();
            rejected = guest
                .poll_wait(Duration::from_millis(20))
                .iter()
                .any(|e| matches!(e, SessionEvent::MoveRejected(_)));
        }
        assert_eq!(guest.game.as_ref().unwrap().ply(), 1);

        guest.resign();
        assert!(guest.game.as_ref().unwrap().is_over(), "predicted locally");
        wait_until(&mut host, |s| s.game.as_ref().unwrap().is_over());
        let r = host.game.as_ref().unwrap().result.unwrap();
        assert_eq!(
            r,
            GameResult {
                winner: Some(Side::White),
                reason: EndReason::Resignation
            }
        );
        wait_until(&mut guest, |s| s.game.as_ref().unwrap().result == Some(r));
    }

    #[test]
    fn guest_flag_falls() {
        let mut cfg = host_white(GameConfig::default());
        cfg.guest.base_secs = 1;
        cfg.guest.increment_secs = 0;
        let (mut host, mut guest) = pair(cfg);
        host.play_move(uci(&host, "e2e4")).unwrap();
        wait_until(&mut guest, |s| s.game.as_ref().unwrap().ply() == 1);
        // Guest never moves: the host flags it after 1 s plus the lag grace.
        wait_until(&mut host, |s| s.game.as_ref().unwrap().is_over());
        let r = host.game.as_ref().unwrap().result.unwrap();
        assert_eq!(
            r,
            GameResult {
                winner: Some(Side::White),
                reason: EndReason::Timeout
            }
        );
        wait_until(&mut guest, |s| s.game.as_ref().unwrap().result == Some(r));
    }

    #[test]
    fn chat_both_ways() {
        let (mut host, mut guest) = pair(host_white(GameConfig::default()));
        let recv = |s: &mut Session| {
            let deadline = std::time::Instant::now() + T;
            loop {
                assert!(std::time::Instant::now() < deadline, "timed out waiting");
                for e in s.poll_wait(Duration::from_millis(20)) {
                    if let SessionEvent::Chat(text) = e {
                        return text;
                    }
                }
            }
        };
        host.send_chat("good luck");
        assert_eq!(recv(&mut guest), "good luck");
        guest.send_chat(&"x".repeat(MAX_CHAT_CHARS + 50));
        assert_eq!(recv(&mut host).chars().count(), MAX_CHAT_CHARS);
    }

    #[test]
    fn draw_by_agreement() {
        let (mut host, mut guest) = pair(host_white(GameConfig::default()));
        guest.offer_draw();
        wait_until(&mut host, |s| {
            s.game.as_ref().unwrap().draw_offer == Some(Side::Black)
        });
        host.answer_draw(true);
        wait_until(&mut guest, |s| s.game.as_ref().unwrap().is_over());
        assert_eq!(
            guest.game.as_ref().unwrap().result.unwrap().reason,
            EndReason::Agreement
        );
    }

    #[test]
    fn rematch_when_guest_readies_before_host_returns() {
        let (mut host, mut guest) = pair(host_white(GameConfig::default()));
        guest.resign();
        wait_until(&mut host, |s| s.game.as_ref().unwrap().is_over());
        wait_until(&mut guest, |s| {
            s.game.as_ref().unwrap().result.unwrap().reason == EndReason::Resignation
        });

        guest.back_to_lobby();
        guest.set_ready(true, None);
        wait_until(&mut host, |s| s.guest_ready);
        host.back_to_lobby();
        // The host's return must not clear either side's ready state.
        wait_until(&mut guest, |s| s.opponent_in_lobby);
        std::thread::sleep(Duration::from_millis(100));
        guest.poll();
        host.poll();
        assert!(host.guest_ready && guest.guest_ready);
        host.start_game().unwrap();
        wait_until(&mut guest, |s| {
            s.game
                .as_ref()
                .is_some_and(|g| g.ply() == 0 && !g.is_over())
        });
    }
}
