//! TCP connection plumbing: listener, connector, and per-connection reader/writer/heartbeat threads.
//!
//! The UI never blocks on the network: everything arrives through a channel, and a `Waker`
//! (normally `egui::Context::request_repaint`) is called whenever something arrives.

use std::io::{BufRead, BufReader, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender, unbounded};

use super::protocol::Msg;
use crate::game::now_millis;

pub type Waker = Arc<dyn Fn() + Send + Sync>;

#[cfg(test)]
pub fn noop_waker() -> Waker {
    Arc::new(|| {})
}

#[derive(Debug, Clone, PartialEq)]
pub enum NetEvent {
    Msg(Msg),
    Disconnected(String),
}

const PING_INTERVAL_MS: u64 = 2000;
const TIMEOUT_MS: u64 = 10_000;

struct Shared {
    dead: AtomicBool,
    rtt_ms: AtomicI64,
    last_recv: AtomicU64,
}

pub struct Connection {
    tx: Sender<Msg>,
    rx: Receiver<NetEvent>,
    shared: Arc<Shared>,
    stream: TcpStream,
}

impl Connection {
    pub fn from_stream(stream: TcpStream, waker: Waker) -> std::io::Result<Connection> {
        stream.set_nodelay(true)?;
        let (out_tx, out_rx) = unbounded::<Msg>();
        let (ev_tx, ev_rx) = unbounded::<NetEvent>();
        let shared = Arc::new(Shared {
            dead: AtomicBool::new(false),
            rtt_ms: AtomicI64::new(100),
            last_recv: AtomicU64::new(now_millis()),
        });

        let die = {
            let shared = shared.clone();
            let ev_tx = ev_tx.clone();
            let waker = waker.clone();
            let stream = Arc::new(stream.try_clone()?);
            move |reason: String| {
                if !shared.dead.swap(true, Ordering::SeqCst) {
                    let _ = stream.shutdown(Shutdown::Both);
                    let _ = ev_tx.send(NetEvent::Disconnected(reason));
                    waker();
                }
            }
        };

        // Reader.
        {
            let reader = BufReader::new(stream.try_clone()?);
            let shared = shared.clone();
            let out_tx = out_tx.clone();
            let waker = waker.clone();
            let die = die.clone();
            thread::spawn(move || {
                for line in reader.lines() {
                    let line = match line {
                        Ok(l) => l,
                        Err(e) => return die(format!("connection error: {e}")),
                    };
                    if line.trim().is_empty() {
                        continue;
                    }
                    shared.last_recv.store(now_millis(), Ordering::Relaxed);
                    match Msg::decode(&line) {
                        // Answer pings straight from the reader thread so RTT isn't
                        // inflated by the UI frame rate.
                        Ok(Msg::Ping { t }) => {
                            let _ = out_tx.send(Msg::Pong { t });
                        }
                        Ok(Msg::Pong { t }) => {
                            let sample = now_millis().saturating_sub(t) as i64;
                            let old = shared.rtt_ms.load(Ordering::Relaxed);
                            shared
                                .rtt_ms
                                .store((old * 3 + sample) / 4, Ordering::Relaxed);
                        }
                        Ok(msg) => {
                            if ev_tx.send(NetEvent::Msg(msg)).is_err() {
                                return;
                            }
                            waker();
                        }
                        Err(e) => return die(format!("protocol error: {e}")),
                    }
                }
                die("opponent disconnected".into());
            });
        }

        // Writer.
        {
            let mut writer = stream.try_clone()?;
            let die = die.clone();
            thread::spawn(move || {
                for msg in out_rx {
                    let line = msg.encode();
                    if let Err(e) = writer
                        .write_all(line.as_bytes())
                        .and_then(|_| writer.flush())
                    {
                        return die(format!("send failed: {e}"));
                    }
                }
            });
        }

        // Heartbeat.
        {
            let shared = shared.clone();
            let out_tx = out_tx.clone();
            thread::spawn(move || {
                let mut last_ping = 0u64;
                while !shared.dead.load(Ordering::SeqCst) {
                    let now = now_millis();
                    if now.saturating_sub(last_ping) >= PING_INTERVAL_MS {
                        last_ping = now;
                        if out_tx.send(Msg::Ping { t: now }).is_err() {
                            return;
                        }
                    }
                    if now.saturating_sub(shared.last_recv.load(Ordering::Relaxed)) > TIMEOUT_MS {
                        return die("connection timed out".into());
                    }
                    thread::sleep(Duration::from_millis(250));
                }
            });
        }

        Ok(Connection {
            tx: out_tx,
            rx: ev_rx,
            shared,
            stream,
        })
    }

    pub fn send(&self, msg: Msg) {
        let _ = self.tx.send(msg);
    }

    pub fn try_recv(&self) -> Option<NetEvent> {
        self.rx.try_recv().ok()
    }

    #[cfg(test)]
    pub fn recv_timeout(&self, d: Duration) -> Option<NetEvent> {
        self.rx.recv_timeout(d).ok()
    }

    /// Smoothed round-trip time in milliseconds.
    pub fn rtt_ms(&self) -> i64 {
        self.shared.rtt_ms.load(Ordering::Relaxed)
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.shared.dead.store(true, Ordering::SeqCst);
        let _ = self.stream.shutdown(Shutdown::Both);
    }
}

/// Waits for a single incoming connection on a background thread.
pub struct Listener {
    rx: Receiver<std::io::Result<Connection>>,
    cancel: Arc<AtomicBool>,
    pub port: u16,
}

impl Listener {
    pub fn bind(port: u16, waker: Waker) -> std::io::Result<Listener> {
        let listener = TcpListener::bind(("0.0.0.0", port))?;
        let port = listener.local_addr()?.port();
        listener.set_nonblocking(true)?;
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = unbounded();
        {
            let cancel = cancel.clone();
            thread::spawn(move || {
                while !cancel.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            let res = stream
                                .set_nonblocking(false)
                                .and_then(|_| Connection::from_stream(stream, waker.clone()));
                            let _ = tx.send(res);
                            waker();
                            return; // one opponent only; the listener closes here
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(50));
                        }
                        Err(e) => {
                            let _ = tx.send(Err(e));
                            waker();
                            return;
                        }
                    }
                }
            });
        }
        Ok(Listener { rx, cancel, port })
    }

    pub fn try_accept(&self) -> Option<std::io::Result<Connection>> {
        self.rx.try_recv().ok()
    }

    #[cfg(test)]
    pub fn accept_timeout(&self, d: Duration) -> Option<std::io::Result<Connection>> {
        self.rx.recv_timeout(d).ok()
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
    }
}

/// Connect on a background thread; the result arrives on the returned channel.
pub fn connect(addr: String, waker: Waker) -> Receiver<Result<Connection, String>> {
    let (tx, rx) = unbounded();
    thread::spawn(move || {
        let res = (|| {
            let addrs: Vec<SocketAddr> = addr
                .to_socket_addrs()
                .map_err(|e| format!("can't resolve '{addr}': {e}"))?
                .collect();
            let mut last_err = format!("no addresses for '{addr}'");
            for a in addrs {
                match TcpStream::connect_timeout(&a, Duration::from_secs(5)) {
                    Ok(s) => {
                        return Connection::from_stream(s, waker.clone())
                            .map_err(|e| format!("connection setup failed: {e}"));
                    }
                    Err(e) => last_err = format!("can't connect to {a}: {e}"),
                }
            }
            Err(last_err)
        })();
        let _ = tx.send(res);
        waker();
    });
    rx
}

/// LAN addresses to show on the hosting screen.
pub fn local_addresses() -> Vec<String> {
    let mut out: Vec<String> = local_ip_address::list_afinet_netifas()
        .map(|list| {
            list.into_iter()
                .filter(|(_, ip)| ip.is_ipv4() && !ip.is_loopback())
                .map(|(_, ip)| ip.to_string())
                .collect()
        })
        .unwrap_or_default();
    out.sort();
    out.dedup();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_exchange_and_disconnect() {
        let listener = Listener::bind(0, noop_waker()).unwrap();
        let rx = connect(format!("127.0.0.1:{}", listener.port), noop_waker());
        let guest = rx.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
        let host = listener
            .accept_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();

        guest.send(Msg::Resign);
        assert_eq!(
            host.recv_timeout(Duration::from_secs(5)),
            Some(NetEvent::Msg(Msg::Resign))
        );
        host.send(Msg::DrawOffer);
        assert_eq!(
            guest.recv_timeout(Duration::from_secs(5)),
            Some(NetEvent::Msg(Msg::DrawOffer))
        );

        drop(guest);
        match host.recv_timeout(Duration::from_secs(5)) {
            Some(NetEvent::Disconnected(_)) => {}
            other => panic!("expected disconnect, got {other:?}"),
        }
    }
}
