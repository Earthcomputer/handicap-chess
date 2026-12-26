//! Generic UCI engine wrapper: protocol parsing plus a subprocess driven by its own thread.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, select, unbounded};

use super::profile::EngineProfile;
use crate::game::config::{SearchLimit, SkillSetting};
use crate::net::conn::Waker;
use crate::net::protocol::EngineSummary;

// ------------------------------------------------------------------ parsing

/// Score from the point of view of the side to move.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Score {
    Cp(i32),
    /// Moves to mate; negative means the side to move gets mated.
    Mate(i32),
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct SearchInfo {
    pub depth: u32,
    pub multipv: u32,
    pub score: Option<Score>,
    pub pv: Vec<String>,
    pub nodes: u64,
}

pub fn parse_info(line: &str) -> Option<SearchInfo> {
    let mut it = line.split_whitespace();
    if it.next()? != "info" {
        return None;
    }
    let mut info = SearchInfo {
        multipv: 1,
        ..Default::default()
    };
    let mut any = false;
    while let Some(tok) = it.next() {
        match tok {
            "depth" => info.depth = it.next()?.parse().ok()?,
            "multipv" => info.multipv = it.next()?.parse().ok()?,
            "nodes" => info.nodes = it.next()?.parse().unwrap_or(0),
            "score" => {
                let kind = it.next()?;
                let v: i32 = it.next()?.parse().ok()?;
                info.score = Some(match kind {
                    "cp" => Score::Cp(v),
                    "mate" => Score::Mate(v),
                    _ => return None,
                });
                any = true;
            }
            "pv" => {
                info.pv = it.by_ref().map(str::to_string).collect();
                any = true;
            }
            // `string` swallows the rest of the line.
            "string" => return None,
            _ => {}
        }
    }
    any.then_some(info)
}

/// `Some(None)` for `bestmove (none)` / `bestmove 0000`.
pub fn parse_bestmove(line: &str) -> Option<Option<String>> {
    let mut it = line.split_whitespace();
    if it.next()? != "bestmove" {
        return None;
    }
    Some(match it.next() {
        None | Some("(none)") | Some("0000") => None,
        Some(m) => Some(m.to_string()),
    })
}

#[derive(Clone, Debug, PartialEq)]
pub enum OptionKind {
    Check { default: bool },
    Spin { default: i64, min: i64, max: i64 },
    Combo { default: String, vars: Vec<String> },
    Button,
    Str { default: String },
}

#[derive(Clone, Debug, PartialEq)]
pub struct UciOption {
    pub name: String,
    pub kind: OptionKind,
}

pub fn parse_option(line: &str) -> Option<UciOption> {
    let mut it = line.split_whitespace();
    if it.next()? != "option" {
        return None;
    }
    fn flush(
        key: Option<&'static str>,
        cur: &mut Vec<&str>,
        fields: &mut HashMap<&'static str, Vec<String>>,
        vars: &mut Vec<String>,
    ) {
        if let Some(k) = key {
            let v = cur.join(" ");
            if k == "var" {
                vars.push(v);
            } else {
                fields.entry(k).or_default().push(v);
            }
        }
        cur.clear();
    }
    let mut fields: HashMap<&'static str, Vec<String>> = HashMap::new();
    let mut vars = Vec::new();
    let mut key: Option<&'static str> = None;
    let mut cur: Vec<&str> = Vec::new();
    for tok in it {
        match tok {
            "name" | "type" | "default" | "min" | "max" | "var" => {
                flush(key, &mut cur, &mut fields, &mut vars);
                key = Some(match tok {
                    "name" => "name",
                    "type" => "type",
                    "default" => "default",
                    "min" => "min",
                    "max" => "max",
                    _ => "var",
                });
            }
            t => cur.push(t),
        }
    }
    flush(key, &mut cur, &mut fields, &mut vars);
    let get = |k: &str| fields.get(k).and_then(|v| v.first()).cloned();
    let name = get("name")?;
    let default = get("default").unwrap_or_default();
    let default = if default == "<empty>" {
        String::new()
    } else {
        default
    };
    let num = |k: &str| get(k).and_then(|v| v.parse::<i64>().ok());
    let kind = match get("type")?.as_str() {
        "check" => OptionKind::Check {
            default: default == "true",
        },
        "spin" => OptionKind::Spin {
            default: default.parse().unwrap_or(0),
            min: num("min").unwrap_or(i64::MIN),
            max: num("max").unwrap_or(i64::MAX),
        },
        "combo" => OptionKind::Combo { default, vars },
        "button" => OptionKind::Button,
        "string" => OptionKind::Str { default },
        _ => return None,
    };
    Some(UciOption { name, kind })
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct EngineInfo {
    pub name: String,
    pub options: Vec<UciOption>,
}

impl EngineInfo {
    pub fn option(&self, name: &str) -> Option<&UciOption> {
        self.options
            .iter()
            .find(|o| o.name.eq_ignore_ascii_case(name))
    }

    fn spin_range(&self, name: &str) -> Option<(i64, i64)> {
        match self.option(name)?.kind {
            OptionKind::Spin { min, max, .. } => Some((min, max)),
            _ => None,
        }
    }

    pub fn supports_skill_level(&self) -> bool {
        self.spin_range("Skill Level").is_some()
    }

    pub fn supports_limit_elo(&self) -> bool {
        self.option("UCI_LimitStrength").is_some() && self.spin_range("UCI_Elo").is_some()
    }

    pub fn elo_range(&self) -> Option<(i64, i64)> {
        self.spin_range("UCI_Elo")
    }

    pub fn summary(&self) -> EngineSummary {
        EngineSummary {
            name: self.name.clone(),
            skill_level: self.supports_skill_level(),
            limit_elo: self.supports_limit_elo(),
        }
    }

    /// `setoption` (name, value) pairs that apply `skill` with what this engine supports.
    /// Unsupported settings fall back to full strength.
    pub fn skill_options(&self, skill: SkillSetting) -> Vec<(String, String)> {
        let mut out = Vec::new();
        let level = self.spin_range("Skill Level");
        let elo = self.elo_range().filter(|_| self.supports_limit_elo());
        let set_level = |out: &mut Vec<(String, String)>, v: i64| {
            if let Some((min, max)) = level {
                out.push(("Skill Level".into(), v.clamp(min, max).to_string()));
            }
        };
        match skill {
            SkillSetting::Level(n) if level.is_some() => set_level(&mut out, n as i64),
            SkillSetting::Elo(e) if elo.is_some() => {
                let (min, max) = elo.unwrap();
                set_level(&mut out, i64::MAX);
                out.push(("UCI_LimitStrength".into(), "true".into()));
                out.push(("UCI_Elo".into(), (e as i64).clamp(min, max).to_string()));
                return out;
            }
            _ => set_level(&mut out, i64::MAX),
        }
        if elo.is_some() {
            out.push(("UCI_LimitStrength".into(), "false".into()));
        }
        out
    }
}

// ------------------------------------------------------------------ process

#[derive(Clone, Debug)]
pub struct SearchRequest {
    pub id: u64,
    pub fen: String,
    pub moves: Vec<String>,
    /// `None` = infinite (until stopped).
    pub limit: Option<SearchLimit>,
    pub skill: SkillSetting,
}

#[derive(Clone, Debug)]
pub enum EngineEvent {
    Ready(EngineInfo),
    Info {
        id: u64,
        info: SearchInfo,
    },
    BestMove {
        id: u64,
        best: Option<String>,
        info: Option<SearchInfo>,
    },
    Error(String),
}

enum Cmd {
    Search(SearchRequest),
    Stop,
    Quit,
}

pub struct Engine {
    tx: Sender<Cmd>,
    rx: Receiver<EngineEvent>,
    pub info: Option<EngineInfo>,
    pub error: Option<String>,
    next_id: u64,
}

impl Engine {
    /// Start the engine process. The handshake runs in the background; `Ready` (or `Error`)
    /// arrives as an event.
    pub fn spawn(profile: &EngineProfile, waker: Waker) -> Result<Engine, String> {
        let path = profile
            .resolve_path()
            .ok_or("no engine configured and `stockfish` not found on PATH")?;
        let mut cmd = Command::new(&path);
        cmd.args(profile.args.split_whitespace())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            // Engines like lc0 look for weights next to themselves.
            cmd.current_dir(dir);
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("can't start {}: {e}", path.display()))?;
        let stdin = child.stdin.take().ok_or("no stdin")?;
        let stdout = child.stdout.take().ok_or("no stdout")?;

        let (line_tx, line_rx) = unbounded::<String>();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if line_tx
                    .send(line.trim_end_matches('\r').to_string())
                    .is_err()
                {
                    break;
                }
            }
        });

        let (cmd_tx, cmd_rx) = unbounded::<Cmd>();
        let (ev_tx, ev_rx) = unbounded::<EngineEvent>();
        let custom = profile.options.clone();
        thread::spawn(move || {
            let mut ctl = Controller {
                child,
                stdin,
                lines: line_rx,
                events: ev_tx,
                waker,
                info: EngineInfo::default(),
                sent_options: HashMap::new(),
            };
            if let Err(e) = ctl.handshake(&custom) {
                ctl.emit(EngineEvent::Error(e));
                ctl.kill();
                return;
            }
            ctl.run(cmd_rx);
        });

        Ok(Engine {
            tx: cmd_tx,
            rx: ev_rx,
            info: None,
            error: None,
            next_id: 1,
        })
    }

    pub fn is_ready(&self) -> bool {
        self.info.is_some()
    }

    /// Queue a search. Any running search is stopped and its result discarded.
    pub fn search(
        &mut self,
        fen: String,
        moves: Vec<String>,
        limit: Option<SearchLimit>,
        skill: SkillSetting,
    ) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        let _ = self.tx.send(Cmd::Search(SearchRequest {
            id,
            fen,
            moves,
            limit,
            skill,
        }));
        id
    }

    pub fn stop(&self) {
        let _ = self.tx.send(Cmd::Stop);
    }

    pub fn try_recv(&mut self) -> Option<EngineEvent> {
        let ev = self.rx.try_recv().ok()?;
        match &ev {
            EngineEvent::Ready(info) => self.info = Some(info.clone()),
            EngineEvent::Error(e) => self.error = Some(e.clone()),
            _ => {}
        }
        Some(ev)
    }

    #[cfg(test)]
    pub fn recv_timeout(&mut self, d: Duration) -> Option<EngineEvent> {
        let ev = self.rx.recv_timeout(d).ok()?;
        match &ev {
            EngineEvent::Ready(info) => self.info = Some(info.clone()),
            EngineEvent::Error(e) => self.error = Some(e.clone()),
            _ => {}
        }
        Some(ev)
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        let _ = self.tx.send(Cmd::Quit);
    }
}

struct Controller {
    child: Child,
    stdin: ChildStdin,
    lines: Receiver<String>,
    events: Sender<EngineEvent>,
    waker: Waker,
    info: EngineInfo,
    sent_options: HashMap<String, String>,
}

struct Running {
    id: u64,
    last_info: Option<SearchInfo>,
    /// Superseded by a newer request; drop its result.
    cancelled: bool,
}

impl Controller {
    fn emit(&self, ev: EngineEvent) {
        let _ = self.events.send(ev);
        (self.waker)();
    }

    fn send(&mut self, cmd: &str) -> Result<(), String> {
        writeln!(self.stdin, "{cmd}")
            .and_then(|_| self.stdin.flush())
            .map_err(|e| format!("engine write failed: {e}"))
    }

    fn wait_for(&mut self, token: &str, timeout: Duration) -> Result<(), String> {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.lines.recv_timeout(left) {
                Ok(line) => {
                    if line.trim() == token {
                        return Ok(());
                    }
                    if let Some(name) = line.strip_prefix("id name ") {
                        self.info.name = name.trim().to_string();
                    } else if let Some(opt) = parse_option(&line) {
                        self.info.options.push(opt);
                    }
                }
                Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                    return Err(format!("engine did not answer '{token}' in time"));
                }
                Err(_) => return Err("engine exited during startup".into()),
            }
        }
    }

    fn set_option(&mut self, name: &str, value: &str) -> Result<(), String> {
        if self.sent_options.get(name).map(String::as_str) == Some(value) {
            return Ok(());
        }
        self.send(&format!("setoption name {name} value {value}"))?;
        self.sent_options
            .insert(name.to_string(), value.to_string());
        Ok(())
    }

    fn handshake(&mut self, custom: &[(String, String)]) -> Result<(), String> {
        self.send("uci")?;
        self.wait_for("uciok", Duration::from_secs(15))?;
        if self.info.name.is_empty() {
            self.info.name = "Unknown engine".into();
        }
        for (name, value) in custom {
            if !name.trim().is_empty() {
                self.set_option(name.trim(), value.trim())?;
            }
        }
        self.send("isready")?;
        // lc0 can take a while to load its network.
        self.wait_for("readyok", Duration::from_secs(60))?;
        self.emit(EngineEvent::Ready(self.info.clone()));
        Ok(())
    }

    fn start(&mut self, req: SearchRequest) -> Result<Running, String> {
        for (name, value) in self.info.skill_options(req.skill) {
            self.set_option(&name, &value)?;
        }
        let mut pos = format!("position fen {}", req.fen);
        if !req.moves.is_empty() {
            pos.push_str(" moves ");
            pos.push_str(&req.moves.join(" "));
        }
        self.send(&pos)?;
        let go = match req.limit {
            None => "go infinite".to_string(),
            Some(SearchLimit::MoveTimeMs(ms)) => format!("go movetime {ms}"),
            Some(SearchLimit::Depth(d)) => format!("go depth {d}"),
            Some(SearchLimit::Nodes(n)) => format!("go nodes {n}"),
        };
        self.send(&go)?;
        Ok(Running {
            id: req.id,
            last_info: None,
            cancelled: false,
        })
    }

    fn run(mut self, cmds: Receiver<Cmd>) {
        let mut running: Option<Running> = None;
        let mut queued: Option<SearchRequest> = None;
        let result: Result<(), String> = (|| loop {
            select! {
                recv(cmds) -> cmd => match cmd {
                    Ok(Cmd::Search(req)) => {
                        if let Some(r) = running.as_mut() {
                            if !r.cancelled {
                                r.cancelled = true;
                                self.send("stop")?;
                            }
                            queued = Some(req);
                        } else {
                            running = Some(self.start(req)?);
                        }
                    }
                    Ok(Cmd::Stop) => {
                        queued = None;
                        if running.is_some() {
                            self.send("stop")?;
                        }
                    }
                    Ok(Cmd::Quit) | Err(_) => return Ok(()),
                },
                recv(self.lines) -> line => {
                    let Ok(line) = line else { return Err("engine process exited".into()) };
                    if let Some(info) = parse_info(&line) {
                        if let Some(r) = running.as_mut()
                            && info.multipv <= 1
                        {
                            if !r.cancelled {
                                self.emit(EngineEvent::Info { id: r.id, info: info.clone() });
                            }
                            // Keep the last info that had a score (lc0 sends partial ones).
                            if info.score.is_some() {
                                r.last_info = Some(info);
                            }
                        }
                    } else if let Some(best) = parse_bestmove(&line)
                        && let Some(r) = running.take()
                    {
                        if !r.cancelled {
                            self.emit(EngineEvent::BestMove { id: r.id, best, info: r.last_info });
                        }
                        if let Some(req) = queued.take() {
                            running = Some(self.start(req)?);
                        }
                    }
                }
            }
        })();
        if let Err(e) = result {
            self.emit(EngineEvent::Error(e));
        }
        self.kill();
    }

    fn kill(&mut self) {
        let _ = self.send("quit");
        let deadline = Instant::now() + Duration::from_millis(1000);
        while Instant::now() < deadline {
            if let Ok(Some(_)) = self.child.try_wait() {
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_info_lines() {
        let i = parse_info(
            "info depth 18 seldepth 25 multipv 1 score cp -34 nodes 123456 nps 1000 time 120 pv e7e5 g1f3 b8c6",
        )
        .unwrap();
        assert_eq!(i.depth, 18);
        assert_eq!(i.score, Some(Score::Cp(-34)));
        assert_eq!(i.pv, vec!["e7e5", "g1f3", "b8c6"]);
        assert_eq!(i.nodes, 123456);

        let m = parse_info("info depth 5 score mate -3 upperbound pv h7h8q\r".trim_end()).unwrap();
        assert_eq!(m.score, Some(Score::Mate(-3)));
        assert!(parse_info("info string NNUE evaluation enabled").is_none());
        assert!(parse_info("info depth 3 currmove e2e4 currmovenumber 1").is_none());
    }

    #[test]
    fn parse_bestmove_lines() {
        assert_eq!(
            parse_bestmove("bestmove e2e4 ponder e7e5"),
            Some(Some("e2e4".into()))
        );
        assert_eq!(parse_bestmove("bestmove (none)"), Some(None));
        assert_eq!(parse_bestmove("info depth 1"), None);
    }

    #[test]
    fn parse_options_stockfish_and_lc0() {
        assert_eq!(
            parse_option("option name Skill Level type spin default 20 min 0 max 20"),
            Some(UciOption {
                name: "Skill Level".into(),
                kind: OptionKind::Spin {
                    default: 20,
                    min: 0,
                    max: 20
                }
            })
        );
        assert_eq!(
            parse_option("option name UCI_LimitStrength type check default false")
                .unwrap()
                .kind,
            OptionKind::Check { default: false }
        );
        assert_eq!(
            parse_option("option name Clear Hash type button")
                .unwrap()
                .kind,
            OptionKind::Button
        );
        assert_eq!(
            parse_option("option name SyzygyPath type string default <empty>")
                .unwrap()
                .kind,
            OptionKind::Str {
                default: String::new()
            }
        );
        // lc0
        assert_eq!(
            parse_option("option name WeightsFile type string default <autodiscover>").unwrap(),
            UciOption {
                name: "WeightsFile".into(),
                kind: OptionKind::Str {
                    default: "<autodiscover>".into()
                }
            }
        );
        assert_eq!(
            parse_option(
                "option name Backend type combo default cuda-auto var cuda-auto var cuda var blas"
            )
            .unwrap()
            .kind,
            OptionKind::Combo {
                default: "cuda-auto".into(),
                vars: vec!["cuda-auto".into(), "cuda".into(), "blas".into()]
            }
        );
    }

    fn stockfish_like() -> EngineInfo {
        EngineInfo {
            name: "Stockfish".into(),
            options: [
                "option name Skill Level type spin default 20 min 0 max 20",
                "option name UCI_LimitStrength type check default false",
                "option name UCI_Elo type spin default 1320 min 1320 max 3190",
            ]
            .iter()
            .map(|l| parse_option(l).unwrap())
            .collect(),
        }
    }

    fn opts(v: &[(&str, &str)]) -> Vec<(String, String)> {
        v.iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect()
    }

    #[test]
    fn skill_options_applied_by_capability() {
        let sf = stockfish_like();
        assert_eq!(
            sf.skill_options(SkillSetting::Level(5)),
            opts(&[("Skill Level", "5"), ("UCI_LimitStrength", "false")])
        );
        assert_eq!(
            sf.skill_options(SkillSetting::Elo(1000)),
            opts(&[
                ("Skill Level", "20"),
                ("UCI_LimitStrength", "true"),
                ("UCI_Elo", "1320")
            ])
        );
        assert_eq!(
            sf.skill_options(SkillSetting::Full),
            opts(&[("Skill Level", "20"), ("UCI_LimitStrength", "false")])
        );
        // An engine with neither (e.g. lc0) gets nothing: full strength.
        let lc0 = EngineInfo {
            name: "Lc0".into(),
            options: vec![],
        };
        assert!(lc0.skill_options(SkillSetting::Level(3)).is_empty());
        assert!(!lc0.supports_skill_level() && !lc0.supports_limit_elo());
    }

    fn next_best(engine: &mut Engine) -> (u64, Option<String>) {
        loop {
            match engine
                .recv_timeout(Duration::from_secs(30))
                .expect("engine event")
            {
                EngineEvent::BestMove { id, best, .. } => return (id, best),
                EngineEvent::Error(e) => panic!("{e}"),
                _ => {}
            }
        }
    }

    /// Runs against `stockfish` on PATH (or `HC_ENGINE`); skipped if neither exists.
    #[test]
    fn real_engine_search_supersede_and_stop() {
        let profile = crate::engine::profile::EngineProfile {
            path: std::env::var("HC_ENGINE").unwrap_or_default(),
            options: vec![("Threads".into(), "1".into())],
            ..Default::default()
        };
        if profile.resolve_path().is_none() {
            eprintln!("skipping: no engine found");
            return;
        }
        let mut engine = Engine::spawn(&profile, crate::net::conn::noop_waker()).unwrap();
        match engine.recv_timeout(Duration::from_secs(30)) {
            Some(EngineEvent::Ready(info)) => assert!(!info.name.is_empty()),
            other => panic!("expected Ready, got {other:?}"),
        }
        let fen = "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1".to_string();

        // An infinite search superseded by a new one: only the new result is reported.
        let _old = engine.search(fen.clone(), vec![], None, SkillSetting::Full);
        let new = engine.search(
            fen.clone(),
            vec!["e2e4".into()],
            Some(SearchLimit::Depth(6)),
            SkillSetting::Level(3),
        );
        let (id, best) = next_best(&mut engine);
        assert_eq!(id, new);
        assert!(best.is_some());

        // Stopping an infinite search still reports its best move.
        let inf = engine.search(fen, vec![], None, SkillSetting::Elo(1500));
        std::thread::sleep(Duration::from_millis(200));
        engine.stop();
        let (id, best) = next_best(&mut engine);
        assert_eq!(id, inf);
        assert!(best.is_some());
    }
}
