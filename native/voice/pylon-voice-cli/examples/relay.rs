// A local relay that can break what goes through it, for proving the voice client's recovery
// against the real node without touching it or the network.
//
// TCP, for the voice socket: the client's `--voice-via` sends the voice socket's TCP connection
// here, and this passes the bytes to the node unchanged (TLS goes end to end).
//
//   cargo run --example relay -- --listen 127.0.0.1:0 --to <host:port> --for <seconds>
//       [--cut-at <seconds>[+<seconds>][:refuse|:blackhole|:deaf]]...
//
// `--cut-at 20+30` drops every connection 20 s after the relay started (both ends see their
// connection close), then refuses new ones for 30 s: each is accepted and closed at once, which a
// client sees as a connection that ends before its TLS handshake. `:blackhole` accepts them
// instead and never answers (what they send is read and dropped; they are closed when the 30 s
// are over), as a node that stopped answering: a client's TLS handshake waits for its own
// timeout. `:deaf` does not accept them at all: they wait in the listener's backlog until the
// 30 s are over, as a host whose packets are dropped (the OS completes the TCP handshake; nothing
// above it answers). Lines on stdin do the same at once: `cut`, `cut <seconds> [refuse|blackhole|
// deaf]`, `refuse <seconds>`, `blackhole <seconds>`, `deaf <seconds>`.
//
// UDP, for the media: the client's `--media-via` sends its transports' datagrams here, and this
// forwards them to the node's media address and the node's answers back, as a NAT would: each
// client address gets an upstream socket of its own, whose port is what the node sees.
//
//   cargo run --example relay -- udp --listen 127.0.0.1:0 --to <ip:port> --for <seconds>
//       [--drop <at>+<seconds>[:up|:down]]... [--rebind-at <seconds>]...
//       [--loss <percent>[@<at>+<seconds>]]... [--rate <kbps>[@<at>+<seconds>][:up|:down]]...
//
// `--drop 20+8` loses everything both ways from 20 s after the start for 8 s; `:up` only what
// goes to the node, `:down` only what comes from it. `--rebind-at 30` gives every client a new
// upstream socket at 30 s, so the node sees its packets come from a new port, and what the node
// still sends to the old one is lost, as when a NAT's mapping changes. `--loss 5` loses 5 % of
// the datagrams each way, at random, throughout; `--loss 5@10+30` only from 10 s for 30 s.
// `--rate 2500` makes the link narrow: each way passes 2500 kbit/s (1000 bits each, of the
// datagrams' own bytes, without IP and UDP headers), shared by all clients as one line out of a
// house is. What comes faster waits up to 200 ms in a queue, in order; what would wait longer is
// lost. `:up` or `:down` narrows one way only, `@10+30` only from 10 s for 30 s, and 0 is no
// limit. Lines on stdin do the same at once: `drop <seconds> [up|down]`, `rebind`,
// `loss <percent>`, `rate <kbps> [up|down]`. Every second a line counts what was forwarded and
// lost each way, the bytes forwarded, and how many of the lost found the queue full.
//
// One JSON line on stdout for each thing that happens, the first naming the address it listens
// on; it exits after `--for`. Standard library only, and nothing platform-specific: it runs on
// Linux and Windows alike.

use std::{
    io::{self, BufRead, Read, Write},
    net::{Shutdown, TcpListener, TcpStream, ToSocketAddrs},
    process::ExitCode,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// What becomes of new connections for a while after a cut.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shut {
    /// Accepted and closed at once.
    Refuse,
    /// Accepted, never answered, closed at the end.
    Blackhole,
    /// Not accepted: left in the listener's backlog until the end.
    Deaf,
}

impl Shut {
    fn parse(text: &str) -> Result<Shut, String> {
        match text {
            "refuse" => Ok(Shut::Refuse),
            "blackhole" => Ok(Shut::Blackhole),
            "deaf" => Ok(Shut::Deaf),
            other => Err(format!("refuse, blackhole or deaf, got {other:?}")),
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Shut::Refuse => "refuse",
            Shut::Blackhole => "blackhole",
            Shut::Deaf => "deaf",
        }
    }
}

/// A cut, at a time from the start, and how long and how new connections are shut out after it.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Cut {
    at: Duration,
    refuse: Duration,
    shut: Shut,
}

#[derive(Debug, PartialEq)]
struct Args {
    listen: String,
    to: String,
    stay: Duration,
    cuts: Vec<Cut>,
}

fn seconds(text: &str) -> Result<Duration, String> {
    text.parse::<f64>()
        .ok()
        .filter(|s| s.is_finite() && *s >= 0.0)
        .map(Duration::from_secs_f64)
        .ok_or_else(|| format!("not a number of seconds: {text:?}"))
}

fn parse(args: impl IntoIterator<Item = String>) -> Result<Args, String> {
    let mut args = args.into_iter();
    let (mut listen, mut to, mut stay, mut cuts) = (None, None, None, Vec::new());
    while let Some(flag) = args.next() {
        let mut value = || args.next().ok_or(format!("{flag} needs a value"));
        match flag.as_str() {
            "--listen" => listen = Some(value()?),
            "--to" => to = Some(value()?),
            "--for" => stay = Some(seconds(&value()?)?),
            "--cut-at" => {
                let text = value()?;
                let (span, shut) = match text.split_once(':') {
                    Some((span, shut)) => (span, Shut::parse(shut)?),
                    None => (text.as_str(), Shut::Refuse),
                };
                let (at, refuse) = span.split_once('+').unwrap_or((span, "0"));
                cuts.push(Cut {
                    at: seconds(at)?,
                    refuse: seconds(refuse)?,
                    shut,
                });
            }
            other => return Err(format!("unknown flag {other:?}")),
        }
    }
    cuts.sort_by_key(|cut| cut.at);
    Ok(Args {
        listen: listen.unwrap_or_else(|| "127.0.0.1:0".into()),
        to: to.ok_or("--to is required")?,
        stay: stay.ok_or("--for is required: the relay never runs unbounded")?,
        cuts,
    })
}

fn say(line: String) {
    let t_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis());
    let mut out = io::stdout().lock();
    let _ = writeln!(out, "{{\"t_ms\":{t_ms},{line}}}");
    let _ = out.flush();
}

/// What the threads share: the open connections, both ends of each, and until when and how new
/// ones are shut out.
#[derive(Default)]
struct State {
    open: Vec<(TcpStream, TcpStream)>,
    shut: Option<(Instant, Shut)>,
    accepted: u64,
}

impl State {
    /// How new connections are shut out now, and until when.
    fn shut_now(&self) -> Option<(Instant, Shut)> {
        self.shut.filter(|(until, _)| Instant::now() < *until)
    }
}

/// Drops every open connection, then shuts new ones out for `refuse` as `shut` says.
fn cut(state: &Mutex<State>, refuse: Duration, shut: Shut) {
    let mut state = state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let open = std::mem::take(&mut state.open);
    let count = open.len();
    for (client, node) in open {
        let _ = client.shutdown(Shutdown::Both);
        let _ = node.shutdown(Shutdown::Both);
    }
    state.shut = (!refuse.is_zero()).then(|| (Instant::now() + refuse, shut));
    say(format!(
        "\"event\":\"cut\",\"connections\":{count},\"refuse_ms\":{},\"shut\":\"{}\"",
        refuse.as_millis(),
        shut.as_str()
    ));
}

/// Shuts new connections out for `length` as `shut` says, leaving open ones as they are.
fn shut_out(state: &Mutex<State>, length: Duration, shut: Shut) {
    state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .shut = Some((Instant::now() + length, shut));
    say(format!(
        "\"event\":\"shutting\",\"shut\":\"{}\",\"ms\":{}",
        shut.as_str(),
        length.as_millis()
    ));
}

/// Takes what `client` sends and drops it, answering nothing, until it closes or `until`; then
/// closes it.
fn swallow(mut client: TcpStream, until: Instant) {
    let _ = client.set_read_timeout(Some(Duration::from_millis(100)));
    let mut buffer = [0u8; 4096];
    let mut swallowed = 0usize;
    while Instant::now() < until {
        match client.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => swallowed += n,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) => {}
            Err(_) => break,
        }
    }
    let _ = client.shutdown(Shutdown::Both);
    say(format!("\"event\":\"swallowed\",\"bytes\":{swallowed}"));
}

/// Accepts connections and serves each, until the process ends. While new connections are shut
/// out as deaf, none is accepted: they wait in the backlog.
fn accept(listener: TcpListener, to: &str, state: &Mutex<State>) {
    if listener.set_nonblocking(true).is_err() {
        say("\"event\":\"accept_failed\",\"error\":\"nonblocking\"".into());
        return;
    }
    loop {
        let deaf = state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .shut_now()
            .is_some_and(|(_, shut)| shut == Shut::Deaf);
        if deaf {
            thread::sleep(Duration::from_millis(20));
            continue;
        }
        match listener.accept() {
            Ok((client, _)) => {
                // An accepted socket may take the listener's mode: the pipes block.
                let _ = client.set_nonblocking(false);
                serve(client, to, state);
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(20));
            }
            Err(error) => {
                say(format!(
                    "\"event\":\"accept_failed\",\"error\":{:?}",
                    error.to_string()
                ));
                thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

/// Copies one direction until it ends, then passes the end on.
fn pipe(mut from: TcpStream, mut to: TcpStream) {
    let mut buffer = [0u8; 16 * 1024];
    loop {
        match from.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if to.write_all(&buffer[..n]).is_err() {
                    break;
                }
            }
        }
    }
    let _ = to.shutdown(Shutdown::Write);
}

fn serve(client: TcpStream, to: &str, state: &Mutex<State>) {
    let shut = {
        let mut state = state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.accepted += 1;
        state.shut_now()
    };
    match shut {
        // Accepted while deaf began: refused, as nothing above TCP would answer it.
        Some((_, Shut::Refuse | Shut::Deaf)) => {
            let _ = client.shutdown(Shutdown::Both);
            say("\"event\":\"refused\"".into());
            return;
        }
        Some((until, Shut::Blackhole)) => {
            let peer = client
                .peer_addr()
                .map_or_else(|_| "?".into(), |addr| addr.to_string());
            say(format!("\"event\":\"blackholed\",\"peer\":{peer:?}"));
            thread::spawn(move || swallow(client, until));
            return;
        }
        None => {}
    }
    let node = match to
        .to_socket_addrs()
        .ok()
        .and_then(|mut addrs| addrs.next())
        .map(|addr| TcpStream::connect_timeout(&addr, Duration::from_secs(10)))
    {
        Some(Ok(node)) => node,
        other => {
            let error = match other {
                Some(Err(error)) => error.to_string(),
                _ => "no address".into(),
            };
            say(format!("\"event\":\"upstream_failed\",\"error\":{error:?}"));
            let _ = client.shutdown(Shutdown::Both);
            return;
        }
    };
    let _ = client.set_nodelay(true);
    let _ = node.set_nodelay(true);
    let clones = (
        client.try_clone(),
        node.try_clone(),
        client.try_clone(),
        node.try_clone(),
    );
    let (Ok(client_read), Ok(node_write), Ok(client_keep), Ok(node_keep)) = clones else {
        say("\"event\":\"clone_failed\"".into());
        return;
    };
    state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .open
        .push((client_keep, node_keep));
    let peer = client
        .peer_addr()
        .map_or_else(|_| "?".into(), |addr| addr.to_string());
    say(format!("\"event\":\"accepted\",\"peer\":{peer:?}"));
    thread::spawn(move || pipe(client_read, node_write));
    thread::spawn(move || pipe(node, client));
}

fn main() -> ExitCode {
    let mut given = std::env::args().skip(1).peekable();
    if given.next_if(|first| first == "udp").is_some() {
        return udp::main(given);
    }
    let args = match parse(given) {
        Ok(args) => args,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::from(2);
        }
    };
    let listener = match TcpListener::bind(&args.listen) {
        Ok(listener) => listener,
        Err(error) => {
            eprintln!("cannot listen on {}: {error}", args.listen);
            return ExitCode::FAILURE;
        }
    };
    let addr = listener
        .local_addr()
        .map_or_else(|_| args.listen.clone(), |addr| addr.to_string());
    say(format!(
        "\"event\":\"listening\",\"addr\":{addr:?},\"to\":{:?}",
        args.to
    ));
    let start = Instant::now();
    let state = Arc::new(Mutex::new(State::default()));

    let accepting = state.clone();
    let to = args.to.clone();
    thread::spawn(move || accept(listener, &to, &accepting));

    let scheduled = state.clone();
    let cuts = args.cuts.clone();
    thread::spawn(move || {
        for planned in cuts {
            let at = start + planned.at;
            thread::sleep(at.saturating_duration_since(Instant::now()));
            cut(&scheduled, planned.refuse, planned.shut);
        }
    });

    let commanded = state.clone();
    thread::spawn(move || {
        for line in io::stdin().lock().lines().map_while(Result::ok) {
            let words: Vec<&str> = line.split_whitespace().collect();
            let done = match words.as_slice() {
                ["cut"] => {
                    cut(&commanded, Duration::ZERO, Shut::Refuse);
                    Ok(())
                }
                ["cut", length, rest @ ..] if rest.len() <= 1 => {
                    seconds(length).and_then(|length| {
                        let shut = rest
                            .first()
                            .map_or(Ok(Shut::Refuse), |shut| Shut::parse(shut))?;
                        cut(&commanded, length, shut);
                        Ok(())
                    })
                }
                [shut, length] => Shut::parse(shut).and_then(|shut| {
                    shut_out(&commanded, seconds(length)?, shut);
                    Ok(())
                }),
                [] => Ok(()),
                _ => Err("unknown command".to_string()),
            };
            if let Err(error) = done {
                say(format!(
                    "\"event\":\"unknown_command\",\"line\":{line:?},\"error\":{error:?}"
                ));
            }
        }
    });

    thread::sleep(args.stay);
    let accepted = state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .accepted;
    say(format!("\"event\":\"done\",\"accepted\":{accepted}"));
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(text: &str) -> Vec<String> {
        text.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn cuts_are_read_with_their_refusals_and_sorted() {
        let parsed = parse(args(
            "--to node:443 --for 60 --cut-at 30+5 --cut-at 10 --cut-at 40+30:blackhole --cut-at 50+2:deaf",
        ))
        .unwrap();
        assert_eq!(parsed.listen, "127.0.0.1:0");
        assert_eq!(parsed.stay, Duration::from_secs(60));
        let cut = |at: u64, refuse: u64, shut: Shut| Cut {
            at: Duration::from_secs(at),
            refuse: Duration::from_secs(refuse),
            shut,
        };
        assert_eq!(
            parsed.cuts,
            vec![
                cut(10, 0, Shut::Refuse),
                cut(30, 5, Shut::Refuse),
                cut(40, 30, Shut::Blackhole),
                cut(50, 2, Shut::Deaf),
            ]
        );
        assert!(parse(args("--to node:443")).is_err(), "--for is required");
        assert!(parse(args("--for 5")).is_err(), "--to is required");
        assert!(parse(args("--to n:1 --for 5 --cut-at soon")).is_err());
        assert!(parse(args("--to n:1 --for 5 --cut-at 3+1:sideways")).is_err());
    }

    /// A relay in front of a node that echoes, and the relay's state, its accept loop running.
    fn echoing_relay() -> (std::net::SocketAddr, Arc<Mutex<State>>) {
        let node = TcpListener::bind("127.0.0.1:0").unwrap();
        let node_addr = node.local_addr().unwrap().to_string();
        thread::spawn(move || {
            for stream in node.incoming().flatten() {
                thread::spawn(move || {
                    let mut stream = stream;
                    let mut buffer = [0u8; 64];
                    while let Ok(n) = stream.read(&mut buffer) {
                        if n == 0 || stream.write_all(&buffer[..n]).is_err() {
                            break;
                        }
                    }
                });
            }
        });
        let relay = TcpListener::bind("127.0.0.1:0").unwrap();
        let relay_addr = relay.local_addr().unwrap();
        let state = Arc::new(Mutex::new(State::default()));
        let accepting = state.clone();
        thread::spawn(move || accept(relay, &node_addr, &accepting));
        (relay_addr, state)
    }

    fn echoes(client: &mut TcpStream) -> bool {
        let _ = client.write_all(b"ping");
        let mut echoed = [0u8; 4];
        client.read_exact(&mut echoed).is_ok() && &echoed == b"ping"
    }

    #[test]
    fn a_blackhole_takes_new_connections_and_never_answers_until_it_ends() {
        let (relay, state) = echoing_relay();
        cut(&state, Duration::from_millis(1_500), Shut::Blackhole);
        let mut client = TcpStream::connect(relay).unwrap();
        client
            .set_read_timeout(Some(Duration::from_millis(500)))
            .unwrap();
        client.write_all(b"ping").unwrap();
        let mut buffer = [0u8; 4];
        // Neither an answer nor a close: the read times out.
        let error = client.read(&mut buffer).unwrap_err();
        assert!(matches!(
            error.kind(),
            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
        ));
        // At its end the connection is closed, and a new one goes through.
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        assert_eq!(client.read(&mut buffer).unwrap_or(0), 0);
        let mut after = TcpStream::connect(relay).unwrap();
        after
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        assert!(echoes(&mut after));
    }

    #[test]
    fn a_deaf_relay_accepts_nothing_until_it_ends_and_then_serves_what_waited() {
        let (relay, state) = echoing_relay();
        shut_out(&state, Duration::from_millis(1_000), Shut::Deaf);
        // The OS completes the TCP handshake; nothing answers above it.
        let mut client = TcpStream::connect(relay).unwrap();
        client
            .set_read_timeout(Some(Duration::from_millis(500)))
            .unwrap();
        client.write_all(b"ping").unwrap();
        let mut buffer = [0u8; 4];
        assert!(client.read(&mut buffer).is_err());
        assert_eq!(
            state.lock().unwrap().accepted,
            0,
            "nothing accepted while deaf"
        );
        // Once it ends, the connection that waited is taken and served.
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        client.read_exact(&mut buffer).unwrap();
        assert_eq!(&buffer, b"ping");
    }

    #[test]
    fn a_cut_ends_both_ends_of_a_relayed_connection_and_a_refusal_closes_new_ones_at_once() {
        // A node that echoes.
        let node = TcpListener::bind("127.0.0.1:0").unwrap();
        let node_addr = node.local_addr().unwrap().to_string();
        thread::spawn(move || {
            for stream in node.incoming().flatten() {
                thread::spawn(move || {
                    let mut stream = stream;
                    let mut buffer = [0u8; 64];
                    while let Ok(n) = stream.read(&mut buffer) {
                        if n == 0 || stream.write_all(&buffer[..n]).is_err() {
                            break;
                        }
                    }
                });
            }
        });
        let relay = TcpListener::bind("127.0.0.1:0").unwrap();
        let relay_addr = relay.local_addr().unwrap();
        let state = Arc::new(Mutex::new(State::default()));
        let accepting = state.clone();
        thread::spawn(move || {
            for client in relay.incoming().flatten() {
                serve(client, &node_addr, &accepting);
            }
        });

        let mut client = TcpStream::connect(relay_addr).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        client.write_all(b"ping").unwrap();
        let mut echoed = [0u8; 4];
        client.read_exact(&mut echoed).unwrap();
        assert_eq!(&echoed, b"ping");

        cut(&state, Duration::from_secs(30), Shut::Refuse);
        let mut rest = Vec::new();
        assert_eq!(
            client
                .read_to_end(&mut rest)
                .map(|_| rest.len())
                .unwrap_or(0),
            0
        );

        // Refused: the connection is accepted and closed before anything passes.
        let mut refused = TcpStream::connect(relay_addr).unwrap();
        refused
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let _ = refused.write_all(b"ping");
        let mut nothing = Vec::new();
        assert_eq!(
            refused
                .read_to_end(&mut nothing)
                .map(|_| nothing.len())
                .unwrap_or(0),
            0
        );
    }
}

/// The UDP relay for the media.
mod udp {
    use std::{
        collections::{HashMap, VecDeque},
        io::{self, BufRead},
        net::{SocketAddr, ToSocketAddrs, UdpSocket},
        process::ExitCode,
        sync::{
            Arc, Condvar, Mutex, MutexGuard,
            atomic::{AtomicBool, AtomicU64, Ordering},
        },
        thread,
        time::{Duration, Instant},
    };

    use super::{say, seconds};

    /// Which way a fault acts on.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Way {
        /// Both ways.
        Both,
        /// From the client to the node.
        Up,
        /// From the node to the client.
        Down,
    }

    impl Way {
        fn covers(self, up: bool) -> bool {
            match self {
                Way::Both => true,
                Way::Up => up,
                Way::Down => !up,
            }
        }

        fn as_str(self) -> &'static str {
            match self {
                Way::Both => "both",
                Way::Up => "up",
                Way::Down => "down",
            }
        }

        fn parse(text: &str) -> Result<Way, String> {
            match text {
                "up" => Ok(Way::Up),
                "down" => Ok(Way::Down),
                "both" => Ok(Way::Both),
                other => Err(format!("a way is up, down or both, got {other:?}")),
            }
        }
    }

    /// A stretch of time from the relay's start.
    #[derive(Debug, Clone, Copy, PartialEq)]
    pub struct Window {
        pub from: Duration,
        pub until: Duration,
    }

    impl Window {
        fn contains(&self, at: Duration) -> bool {
            self.from <= at && at < self.until
        }
    }

    /// `<at>+<seconds>`.
    fn window(text: &str) -> Result<Window, String> {
        let (at, length) = text
            .split_once('+')
            .ok_or_else(|| format!("a window is <at>+<seconds>, got {text:?}"))?;
        let from = seconds(at)?;
        Ok(Window {
            from,
            until: from + seconds(length)?,
        })
    }

    #[derive(Debug, PartialEq)]
    pub struct Args {
        pub listen: String,
        pub to: String,
        pub stay: Duration,
        pub drops: Vec<(Window, Way)>,
        pub rebinds: Vec<Duration>,
        /// Loss in percent, and when: always without a window.
        pub losses: Vec<(f64, Option<Window>)>,
        /// Rates in bits a second, which way, and when: always without a window.
        pub rates: Vec<(u64, Way, Option<Window>)>,
    }

    pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Args, String> {
        let mut args = args.into_iter();
        let (mut listen, mut to, mut stay) = (None, None, None);
        let (mut drops, mut rebinds, mut losses) = (Vec::new(), Vec::new(), Vec::new());
        let mut rates = Vec::new();
        while let Some(flag) = args.next() {
            let mut value = || args.next().ok_or(format!("{flag} needs a value"));
            match flag.as_str() {
                "--listen" => listen = Some(value()?),
                "--to" => to = Some(value()?),
                "--for" => stay = Some(seconds(&value()?)?),
                "--drop" => {
                    let text = value()?;
                    let (span, way) = match text.split_once(':') {
                        Some((span, way)) => (span, Way::parse(way)?),
                        None => (text.as_str(), Way::Both),
                    };
                    drops.push((window(span)?, way));
                }
                "--rebind-at" => rebinds.push(seconds(&value()?)?),
                "--loss" => {
                    let text = value()?;
                    let (percent, span) = match text.split_once('@') {
                        Some((percent, span)) => (percent, Some(window(span)?)),
                        None => (text.as_str(), None),
                    };
                    losses.push((percent_of(percent)?, span));
                }
                "--rate" => {
                    let text = value()?;
                    let (rest, way) = match text.split_once(':') {
                        Some((rest, way)) => (rest, Way::parse(way)?),
                        None => (text.as_str(), Way::Both),
                    };
                    let (kbps, span) = match rest.split_once('@') {
                        Some((kbps, span)) => (kbps, Some(window(span)?)),
                        None => (rest, None),
                    };
                    rates.push((rate_of(kbps)?, way, span));
                }
                other => return Err(format!("unknown flag {other:?}")),
            }
        }
        rebinds.sort();
        Ok(Args {
            listen: listen.unwrap_or_else(|| "127.0.0.1:0".into()),
            to: to.ok_or("--to is required")?,
            stay: stay.ok_or("--for is required: the relay never runs unbounded")?,
            drops,
            rebinds,
            losses,
            rates,
        })
    }

    /// Kilobits a second as bits a second.
    fn rate_of(text: &str) -> Result<u64, String> {
        text.parse::<u32>()
            .map(|kbps| u64::from(kbps) * 1_000)
            .map_err(|_| format!("a rate is whole kbit/s, 0 for no limit, got {text:?}"))
    }

    fn percent_of(text: &str) -> Result<f64, String> {
        text.parse::<f64>()
            .ok()
            .filter(|p| (0.0..=100.0).contains(p))
            .ok_or_else(|| format!("a loss is a percent from 0 to 100, got {text:?}"))
    }

    /// What is done to the datagrams now: the faults planned from the start, and those asked for
    /// on stdin.
    #[derive(Debug)]
    pub struct Faults {
        pub start: Instant,
        pub drops: Vec<(Window, Way)>,
        pub losses: Vec<(f64, Option<Window>)>,
        /// xorshift64 state for the loss.
        lottery: u64,
    }

    impl Faults {
        pub fn new(
            start: Instant,
            drops: Vec<(Window, Way)>,
            losses: Vec<(f64, Option<Window>)>,
        ) -> Faults {
            let seed = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0x9e37_79b9, |since| since.as_nanos() as u64);
            Faults {
                start,
                drops,
                losses,
                lottery: seed | 1,
            }
        }

        /// Whether a datagram going `up` (to the node) or down at `now` is lost.
        pub fn lose(&mut self, up: bool, now: Instant) -> bool {
            let at = now.saturating_duration_since(self.start);
            if self
                .drops
                .iter()
                .any(|(window, way)| way.covers(up) && window.contains(at))
            {
                return true;
            }
            let percent: f64 = self
                .losses
                .iter()
                .filter(|(_, window)| window.is_none_or(|window| window.contains(at)))
                .map(|(percent, _)| *percent)
                .fold(0.0, f64::max);
            if percent <= 0.0 {
                return false;
            }
            self.lottery ^= self.lottery << 13;
            self.lottery ^= self.lottery >> 7;
            self.lottery ^= self.lottery << 17;
            (self.lottery % 1_000_000) as f64 / 10_000.0 < percent
        }
    }

    /// How long a datagram may wait for the narrow link before it is lost instead.
    const QUEUE: Duration = Duration::from_millis(200);

    /// What becomes of a datagram that reaches the link.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Passage {
        /// The link is free and unlimited.
        Now,
        /// Through once its last bit has passed.
        At(Instant),
        /// The queue is full.
        Lost,
    }

    /// When a link of `bits_per_s` (0: no limit) is through with what it was given.
    #[derive(Debug, Default)]
    struct Pace {
        bits_per_s: u64,
        free_at: Option<Instant>,
    }

    impl Pace {
        fn admit(&mut self, len: usize, now: Instant) -> Passage {
            if self.bits_per_s == 0 {
                return Passage::Now;
            }
            let starts = self.free_at.map_or(now, |free| free.max(now));
            if starts - now > QUEUE {
                return Passage::Lost;
            }
            let lasts = Duration::from_nanos(len as u64 * 8 * 1_000_000_000 / self.bits_per_s);
            self.free_at = Some(starts + lasts);
            Passage::At(starts + lasts)
        }
    }

    /// A datagram waiting for the link.
    struct Waiting {
        due: Instant,
        data: Vec<u8>,
        client: SocketAddr,
        upstream: Arc<Upstream>,
    }

    /// One way of the link.
    #[derive(Default)]
    struct Line {
        pace: Pace,
        queue: VecDeque<Waiting>,
    }

    /// One way's line, and what wakes the thread that empties its queue.
    #[derive(Default)]
    struct Link {
        line: Mutex<Line>,
        changed: Condvar,
    }

    impl Link {
        fn line(&self) -> MutexGuard<'_, Line> {
            self.line
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
        }

        /// The rate from now on. Without a limit what waited goes at once.
        fn set_rate(&self, bits_per_s: u64) {
            let mut line = self.line();
            line.pace.bits_per_s = bits_per_s;
            if bits_per_s == 0 {
                line.pace.free_at = None;
                let now = Instant::now();
                for waiting in &mut line.queue {
                    waiting.due = now;
                }
            }
            self.changed.notify_one();
        }
    }

    /// The counts of one way.
    #[derive(Default)]
    struct Counts {
        forwarded: AtomicU64,
        bytes: AtomicU64,
        lost: AtomicU64,
        /// Those of `lost` that found the queue full.
        queue_full: AtomicU64,
    }

    /// One client's upstream socket, the port the node sees it on.
    struct Upstream {
        socket: UdpSocket,
        /// Replaced by a newer one: what reaches it is lost.
        stale: AtomicBool,
    }

    /// What the threads share.
    pub struct Relay {
        listen: UdpSocket,
        to: SocketAddr,
        faults: Mutex<Faults>,
        clients: Mutex<HashMap<SocketAddr, Arc<Upstream>>>,
        up: Counts,
        down: Counts,
        up_link: Link,
        down_link: Link,
        stop: AtomicBool,
    }

    const READ_TIMEOUT: Duration = Duration::from_millis(100);

    /// Whether a read error is only the socket's way of saying nothing came, or an ICMP error of
    /// an earlier send (Windows reports a port unreachable on the next read): neither ends it.
    fn passing(error: &io::Error) -> bool {
        matches!(
            error.kind(),
            io::ErrorKind::WouldBlock
                | io::ErrorKind::TimedOut
                | io::ErrorKind::Interrupted
                | io::ErrorKind::ConnectionReset
                | io::ErrorKind::ConnectionRefused
        )
    }

    impl Relay {
        pub fn bind(listen: &str, to: SocketAddr, faults: Faults) -> io::Result<Arc<Relay>> {
            let socket = UdpSocket::bind(listen)?;
            socket.set_read_timeout(Some(READ_TIMEOUT))?;
            let relay = Arc::new(Relay {
                listen: socket,
                to,
                faults: Mutex::new(faults),
                clients: Mutex::new(HashMap::new()),
                up: Counts::default(),
                down: Counts::default(),
                up_link: Link::default(),
                down_link: Link::default(),
                stop: AtomicBool::new(false),
            });
            for up in [true, false] {
                let emptying = relay.clone();
                thread::spawn(move || emptying.empty_queue(up));
            }
            Ok(relay)
        }

        fn link(&self, up: bool) -> &Link {
            if up { &self.up_link } else { &self.down_link }
        }

        /// Narrows the link to `bits_per_s` the ways `way` covers, 0 for no limit.
        fn set_rate(&self, bits_per_s: u64, way: Way) {
            for up in [true, false] {
                if way.covers(up) {
                    self.link(up).set_rate(bits_per_s);
                }
            }
            say(format!(
                "\"event\":\"rate\",\"kbps\":{},\"way\":\"{}\"",
                bits_per_s / 1_000,
                way.as_str()
            ));
        }

        /// Sends a datagram on, at once or when the narrow link lets it.
        fn pass(&self, up: bool, data: &[u8], client: SocketAddr, upstream: &Arc<Upstream>) {
            let counts = if up { &self.up } else { &self.down };
            let link = self.link(up);
            let mut line = link.line();
            let now = Instant::now();
            let due = match line.pace.admit(data.len(), now) {
                // Behind what still waits, so that nothing overtakes.
                Passage::Now if !line.queue.is_empty() => now,
                Passage::Now => {
                    drop(line);
                    self.send(up, data, client, upstream);
                    return;
                }
                Passage::At(due) => due,
                Passage::Lost => {
                    counts.lost.fetch_add(1, Ordering::Relaxed);
                    counts.queue_full.fetch_add(1, Ordering::Relaxed);
                    return;
                }
            };
            line.queue.push_back(Waiting {
                due,
                data: data.to_vec(),
                client,
                upstream: upstream.clone(),
            });
            link.changed.notify_one();
        }

        fn send(&self, up: bool, data: &[u8], client: SocketAddr, upstream: &Upstream) {
            let counts = if up { &self.up } else { &self.down };
            let _ = if up {
                upstream.socket.send_to(data, self.to)
            } else {
                self.listen.send_to(data, client)
            };
            counts.forwarded.fetch_add(1, Ordering::Relaxed);
            counts.bytes.fetch_add(data.len() as u64, Ordering::Relaxed);
        }

        /// Sends one way's waiting datagrams as each comes due, until stopped.
        fn empty_queue(&self, up: bool) {
            let link = self.link(up);
            let mut line = link.line();
            while !self.stop.load(Ordering::Relaxed) {
                let now = Instant::now();
                let wait = match line.queue.front() {
                    Some(first) if first.due <= now => {
                        // Sent while the line is held, so that nothing overtakes it.
                        if let Some(first) = line.queue.pop_front() {
                            self.send(up, &first.data, first.client, &first.upstream);
                        }
                        continue;
                    }
                    Some(first) => first.due - now,
                    None => READ_TIMEOUT,
                };
                line = link
                    .changed
                    .wait_timeout(line, wait)
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .0;
            }
        }

        pub fn local_addr(&self) -> io::Result<SocketAddr> {
            self.listen.local_addr()
        }

        fn lose(&self, up: bool) -> bool {
            self.faults
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .lose(up, Instant::now())
        }

        /// A new upstream socket for `client`, read on a thread of its own.
        fn open_upstream(self: &Arc<Self>, client: SocketAddr) -> io::Result<Arc<Upstream>> {
            let any: SocketAddr = if self.to.is_ipv4() {
                "0.0.0.0:0".parse().expect("an address")
            } else {
                "[::]:0".parse().expect("an address")
            };
            let socket = UdpSocket::bind(any)?;
            socket.set_read_timeout(Some(READ_TIMEOUT))?;
            let upstream = Arc::new(Upstream {
                socket,
                stale: AtomicBool::new(false),
            });
            let (relay, reading) = (self.clone(), upstream.clone());
            thread::spawn(move || relay.down(client, &reading));
            Ok(upstream)
        }

        /// From the clients to the node, until stopped.
        pub fn up(self: &Arc<Self>) {
            let mut buffer = vec![0u8; 2048];
            while !self.stop.load(Ordering::Relaxed) {
                let (len, client) = match self.listen.recv_from(&mut buffer) {
                    Ok(got) => got,
                    Err(error) if passing(&error) => continue,
                    Err(error) => {
                        say(format!(
                            "\"event\":\"read_failed\",\"error\":{:?}",
                            error.to_string()
                        ));
                        return;
                    }
                };
                let upstream = {
                    let mut clients = self
                        .clients
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    match clients.get(&client) {
                        Some(upstream) => upstream.clone(),
                        None => match self.open_upstream(client) {
                            Ok(upstream) => {
                                let port = upstream.socket.local_addr().map_or(0, |a| a.port());
                                say(format!(
                                    "\"event\":\"client\",\"client\":\"{client}\",\"upstream_port\":{port}"
                                ));
                                clients.insert(client, upstream.clone());
                                upstream
                            }
                            Err(error) => {
                                say(format!(
                                    "\"event\":\"upstream_failed\",\"error\":{:?}",
                                    error.to_string()
                                ));
                                continue;
                            }
                        },
                    }
                };
                if self.lose(true) {
                    self.up.lost.fetch_add(1, Ordering::Relaxed);
                    continue;
                }
                self.pass(true, &buffer[..len], client, &upstream);
            }
        }

        /// From the node to `client`, through its upstream socket, until stopped.
        fn down(&self, client: SocketAddr, upstream: &Arc<Upstream>) {
            let mut buffer = vec![0u8; 2048];
            while !self.stop.load(Ordering::Relaxed) {
                let len = match upstream.socket.recv_from(&mut buffer) {
                    Ok((len, from)) if from == self.to => len,
                    Ok(_) => continue,
                    Err(error) if passing(&error) => continue,
                    Err(_) => return,
                };
                // A mapping that changed: the node's answers to the old port go nowhere.
                if upstream.stale.load(Ordering::Relaxed) || self.lose(false) {
                    self.down.lost.fetch_add(1, Ordering::Relaxed);
                    continue;
                }
                self.pass(false, &buffer[..len], client, upstream);
            }
        }

        /// Every client gets a new upstream socket: the node sees its packets come from a new port.
        pub fn rebind(self: &Arc<Self>) {
            let mut clients = self
                .clients
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let addresses: Vec<SocketAddr> = clients.keys().copied().collect();
            for client in addresses {
                let Ok(upstream) = self.open_upstream(client) else {
                    continue;
                };
                let old = clients.insert(client, upstream.clone());
                let old_port = old.as_ref().and_then(|old| {
                    old.stale.store(true, Ordering::Relaxed);
                    old.socket.local_addr().ok().map(|a| a.port())
                });
                let new_port = upstream.socket.local_addr().map_or(0, |a| a.port());
                say(format!(
                    "\"event\":\"rebound\",\"client\":\"{client}\",\"old_port\":{},\"new_port\":{new_port}",
                    old_port.map_or("null".into(), |p| p.to_string())
                ));
            }
        }

        /// The counts since the last call, as a line.
        fn counts(&self) -> String {
            let take = |count: &AtomicU64| count.swap(0, Ordering::Relaxed);
            format!(
                "\"event\":\"counts\",\"up_forwarded\":{},\"up_lost\":{},\"down_forwarded\":{},\"down_lost\":{},\"up_bytes\":{},\"up_queue_full\":{},\"down_bytes\":{},\"down_queue_full\":{}",
                take(&self.up.forwarded),
                take(&self.up.lost),
                take(&self.down.forwarded),
                take(&self.down.lost),
                take(&self.up.bytes),
                take(&self.up.queue_full),
                take(&self.down.bytes),
                take(&self.down.queue_full)
            )
        }

        pub fn stop(&self) {
            self.stop.store(true, Ordering::Relaxed);
        }

        /// Adds a fault from now on.
        fn fault(&self, change: impl FnOnce(&mut Faults, Duration)) {
            let mut faults = self
                .faults
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let now = Instant::now().saturating_duration_since(faults.start);
            change(&mut faults, now);
        }
    }

    pub fn main(args: impl IntoIterator<Item = String>) -> ExitCode {
        let args = match parse(args) {
            Ok(args) => args,
            Err(error) => {
                eprintln!("{error}");
                return ExitCode::from(2);
            }
        };
        let Some(to) = args
            .to
            .to_socket_addrs()
            .ok()
            .and_then(|mut addrs| addrs.next())
        else {
            eprintln!("--to {}: no address", args.to);
            return ExitCode::FAILURE;
        };
        let start = Instant::now();
        let faults = Faults::new(start, args.drops.clone(), args.losses.clone());
        let relay = match Relay::bind(&args.listen, to, faults) {
            Ok(relay) => relay,
            Err(error) => {
                eprintln!("cannot listen on {}: {error}", args.listen);
                return ExitCode::FAILURE;
            }
        };
        let addr = relay
            .local_addr()
            .map_or_else(|_| args.listen.clone(), |addr| addr.to_string());
        say(format!(
            "\"event\":\"listening\",\"protocol\":\"udp\",\"addr\":{addr:?},\"to\":\"{to}\""
        ));
        for (window, way) in &args.drops {
            say(format!(
                "\"event\":\"drop_planned\",\"from_ms\":{},\"until_ms\":{},\"way\":\"{}\"",
                window.from.as_millis(),
                window.until.as_millis(),
                way.as_str()
            ));
        }

        for (rate, way, span) in args.rates.clone() {
            let Some(span) = span else {
                relay.set_rate(rate, way);
                continue;
            };
            let narrowing = relay.clone();
            thread::spawn(move || {
                thread::sleep((start + span.from).saturating_duration_since(Instant::now()));
                narrowing.set_rate(rate, way);
                thread::sleep((start + span.until).saturating_duration_since(Instant::now()));
                narrowing.set_rate(0, way);
            });
        }

        let forwarding = relay.clone();
        thread::spawn(move || forwarding.up());

        // Each planned drop's start and end, said when it happens.
        for (window, way) in args.drops.clone() {
            thread::spawn(move || {
                thread::sleep((start + window.from).saturating_duration_since(Instant::now()));
                say(format!(
                    "\"event\":\"drop_begins\",\"way\":\"{}\"",
                    way.as_str()
                ));
                thread::sleep((start + window.until).saturating_duration_since(Instant::now()));
                say(format!(
                    "\"event\":\"drop_ends\",\"way\":\"{}\"",
                    way.as_str()
                ));
            });
        }
        for (percent, window) in args.losses.clone() {
            if let Some(window) = window {
                thread::spawn(move || {
                    thread::sleep((start + window.from).saturating_duration_since(Instant::now()));
                    say(format!("\"event\":\"loss_begins\",\"percent\":{percent}"));
                    thread::sleep((start + window.until).saturating_duration_since(Instant::now()));
                    say(format!("\"event\":\"loss_ends\",\"percent\":{percent}"));
                });
            }
        }
        let rebinding = relay.clone();
        let rebinds = args.rebinds.clone();
        thread::spawn(move || {
            for at in rebinds {
                thread::sleep((start + at).saturating_duration_since(Instant::now()));
                rebinding.rebind();
            }
        });

        let commanded = relay.clone();
        thread::spawn(move || {
            for line in io::stdin().lock().lines().map_while(Result::ok) {
                let words: Vec<&str> = line.split_whitespace().collect();
                let done = match words.as_slice() {
                    ["rebind"] => {
                        commanded.rebind();
                        Ok(())
                    }
                    ["drop", length, rest @ ..] if rest.len() <= 1 => {
                        seconds(length).and_then(|length| {
                            let way = rest.first().map_or(Ok(Way::Both), |way| Way::parse(way))?;
                            commanded.fault(|faults, now| {
                                faults.drops.push((
                                    Window {
                                        from: now,
                                        until: now + length,
                                    },
                                    way,
                                ))
                            });
                            say(format!(
                                "\"event\":\"drop_begins\",\"way\":\"{}\",\"ms\":{}",
                                way.as_str(),
                                length.as_millis()
                            ));
                            Ok(())
                        })
                    }
                    ["loss", percent] => percent_of(percent).map(|percent| {
                        // From now on; any earlier loss stops.
                        commanded.fault(|faults, now| {
                            for (_, window) in &mut faults.losses {
                                match window {
                                    Some(window) => window.until = window.until.min(now),
                                    None => {
                                        *window = Some(Window {
                                            from: Duration::ZERO,
                                            until: now,
                                        })
                                    }
                                }
                            }
                            faults.losses.push((percent, None));
                        });
                        say(format!("\"event\":\"loss_begins\",\"percent\":{percent}"));
                    }),
                    ["rate", kbps, rest @ ..] if rest.len() <= 1 => {
                        rate_of(kbps).and_then(|rate| {
                            let way = rest.first().map_or(Ok(Way::Both), |way| Way::parse(way))?;
                            commanded.set_rate(rate, way);
                            Ok(())
                        })
                    }
                    [] => Ok(()),
                    _ => Err("unknown command".to_string()),
                };
                if let Err(error) = done {
                    say(format!(
                        "\"event\":\"unknown_command\",\"line\":{line:?},\"error\":{error:?}"
                    ));
                }
            }
        });

        while start.elapsed() < args.stay {
            thread::sleep(Duration::from_secs(1).min(args.stay.saturating_sub(start.elapsed())));
            say(relay.counts());
        }
        relay.stop();
        let clients = relay
            .clients
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len();
        say(format!("\"event\":\"done\",\"clients\":{clients}"));
        ExitCode::SUCCESS
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn args(text: &str) -> Vec<String> {
            text.split_whitespace().map(str::to_owned).collect()
        }

        #[test]
        fn faults_are_read_with_their_windows_and_ways() {
            let parsed = parse(args(
                "--to 10.0.0.1:40000 --for 60 --drop 20+8 --drop 30+2:down --rebind-at 45 --rebind-at 15 --loss 5@10+30 --loss 1",
            ))
            .unwrap();
            let window = |from: u64, until: u64| Window {
                from: Duration::from_secs(from),
                until: Duration::from_secs(until),
            };
            assert_eq!(parsed.listen, "127.0.0.1:0");
            assert_eq!(
                parsed.drops,
                vec![(window(20, 28), Way::Both), (window(30, 32), Way::Down)]
            );
            assert_eq!(
                parsed.rebinds,
                vec![Duration::from_secs(15), Duration::from_secs(45)]
            );
            assert_eq!(
                parsed.losses,
                vec![(5.0, Some(window(10, 40))), (1.0, None)]
            );
            assert!(parse(args("--to n:1")).is_err(), "--for is required");
            assert!(parse(args("--to n:1 --for 5 --drop 3")).is_err());
            assert!(parse(args("--to n:1 --for 5 --drop 3+1:sideways")).is_err());
            assert!(parse(args("--to n:1 --for 5 --loss 101")).is_err());
        }

        #[test]
        fn rates_are_read_with_their_windows_and_ways() {
            let parsed = parse(args(
                "--to n:1 --for 60 --rate 2500 --rate 800:down --rate 1200@10+30:up --rate 0",
            ))
            .unwrap();
            let window = Window {
                from: Duration::from_secs(10),
                until: Duration::from_secs(40),
            };
            assert_eq!(
                parsed.rates,
                vec![
                    (2_500_000, Way::Both, None),
                    (800_000, Way::Down, None),
                    (1_200_000, Way::Up, Some(window)),
                    (0, Way::Both, None),
                ]
            );
            for wrong in ["fast", "-1", "2.5", "100@5", "100:sideways"] {
                let given = format!("--to n:1 --for 5 --rate {wrong}");
                assert!(parse(args(&given)).is_err(), "{wrong}");
            }
        }

        #[test]
        fn a_pace_passes_its_rate_holds_200_ms_and_loses_the_rest() {
            let start = Instant::now();
            let mut pace = Pace::default();
            assert_eq!(pace.admit(1_250, start), Passage::Now, "no limit");
            // 1250 bytes at 1 Mbit/s last 10 ms.
            pace.bits_per_s = 1_000_000;
            let at = |ms: u64| start + Duration::from_millis(ms);
            for n in 1..=21 {
                assert_eq!(pace.admit(1_250, start), Passage::At(at(10 * n)), "{n}");
            }
            assert_eq!(
                pace.admit(1_250, start),
                Passage::Lost,
                "210 ms ahead of it"
            );
            assert_eq!(pace.admit(1_250, at(10)), Passage::At(at(220)));
            // An idle link saves nothing up.
            assert_eq!(pace.admit(1_250, at(1_000)), Passage::At(at(1_010)));
        }

        #[test]
        fn a_drop_loses_only_its_way_and_only_within_its_window_and_loss_is_about_its_percent() {
            let start = Instant::now();
            let at = |ms: u64| start + Duration::from_millis(ms);
            let window = Window {
                from: Duration::from_secs(1),
                until: Duration::from_secs(2),
            };
            let mut faults = Faults::new(start, vec![(window, Way::Up)], Vec::new());
            assert!(!faults.lose(true, at(999)));
            assert!(faults.lose(true, at(1_000)) && faults.lose(true, at(1_999)));
            assert!(!faults.lose(false, at(1_500)), "the other way goes through");
            assert!(!faults.lose(true, at(2_000)));

            let mut lossy = Faults::new(start, Vec::new(), vec![(5.0, None)]);
            let lost = (0..100_000).filter(|_| lossy.lose(true, at(0))).count();
            assert!((4_500..5_500).contains(&lost), "{lost}");
        }

        /// A node that echoes every datagram back to where it came from, and tells the test the
        /// address each came from.
        fn echo_node() -> (SocketAddr, std::sync::mpsc::Receiver<SocketAddr>) {
            let node = UdpSocket::bind("127.0.0.1:0").unwrap();
            let addr = node.local_addr().unwrap();
            let (seen, sources) = std::sync::mpsc::channel();
            thread::spawn(move || {
                let mut buffer = [0u8; 64];
                while let Ok((len, from)) = node.recv_from(&mut buffer) {
                    let _ = seen.send(from);
                    let _ = node.send_to(&buffer[..len], from);
                }
            });
            (addr, sources)
        }

        #[test]
        fn datagrams_go_both_ways_and_a_rebind_moves_the_port_the_node_sees() {
            let (node, sources) = echo_node();
            let relay = Relay::bind(
                "127.0.0.1:0",
                node,
                Faults::new(Instant::now(), Vec::new(), Vec::new()),
            )
            .unwrap();
            let relay_addr = relay.local_addr().unwrap();
            let forwarding = relay.clone();
            thread::spawn(move || forwarding.up());
            let client = UdpSocket::bind("127.0.0.1:0").unwrap();
            client
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut buffer = [0u8; 64];

            client.send_to(b"one", relay_addr).unwrap();
            let (len, from) = client.recv_from(&mut buffer).unwrap();
            assert_eq!((&buffer[..len], from), (&b"one"[..], relay_addr));
            let before = sources.recv_timeout(Duration::from_secs(5)).unwrap();

            relay.rebind();
            client.send_to(b"two", relay_addr).unwrap();
            let (len, _) = client.recv_from(&mut buffer).unwrap();
            assert_eq!(&buffer[..len], b"two");
            let after = sources.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_ne!(before.port(), after.port(), "the node sees a new port");
            assert_eq!(before.ip(), after.ip());

            // Dropped down only: the node hears it, the client gets nothing back.
            relay.fault(|faults, now| {
                faults.drops.push((
                    Window {
                        from: now,
                        until: now + Duration::from_secs(60),
                    },
                    Way::Down,
                ))
            });
            client.send_to(b"three", relay_addr).unwrap();
            assert!(sources.recv_timeout(Duration::from_secs(5)).is_ok());
            client
                .set_read_timeout(Some(Duration::from_millis(300)))
                .unwrap();
            assert!(client.recv_from(&mut buffer).is_err());
            relay.stop();
        }

        /// A relay to a node that only receives, forwarding, and that node.
        fn relay_to_a_sink() -> (Arc<Relay>, UdpSocket) {
            let node = UdpSocket::bind("127.0.0.1:0").unwrap();
            node.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let relay = Relay::bind(
                "127.0.0.1:0",
                node.local_addr().unwrap(),
                Faults::new(Instant::now(), Vec::new(), Vec::new()),
            )
            .unwrap();
            let forwarding = relay.clone();
            thread::spawn(move || forwarding.up());
            (relay, node)
        }

        #[test]
        fn a_narrow_link_passes_its_rate_within_a_tenth_in_order_and_no_more_than_the_queue_late() {
            let (relay, node) = relay_to_a_sink();
            relay.set_rate(2_500_000, Way::Up);
            let to = relay.local_addr().unwrap();
            let start = Instant::now();
            // Two clients offer about 8 Mbit/s together for 2 s.
            thread::spawn(move || {
                let clients = [(); 2].map(|()| UdpSocket::bind("127.0.0.1:0").unwrap());
                let mut datagram = [0u8; 1_000];
                for n in 0u32..2_000 {
                    thread::sleep(
                        (start + Duration::from_millis(u64::from(n)))
                            .saturating_duration_since(Instant::now()),
                    );
                    datagram[..4].copy_from_slice(&n.to_be_bytes());
                    let since = start.elapsed().as_micros() as u64;
                    datagram[4..12].copy_from_slice(&since.to_be_bytes());
                    let _ = clients[n as usize % 2].send_to(&datagram, to);
                }
            });
            let mut buffer = [0u8; 2_048];
            let (mut first, mut last) = (None, start);
            let (mut bytes, mut newest, mut latest) = (0, None, Duration::ZERO);
            node.set_read_timeout(Some(Duration::from_millis(700)))
                .unwrap();
            while let Ok((len, _)) = node.recv_from(&mut buffer) {
                last = Instant::now();
                let n = u32::from_be_bytes(buffer[..4].try_into().unwrap());
                assert!(
                    newest.is_none_or(|newest| n > newest),
                    "{n} after {newest:?}"
                );
                newest = Some(n);
                let sent = u64::from_be_bytes(buffer[4..12].try_into().unwrap());
                latest = latest.max(last - start - Duration::from_micros(sent));
                // What the first one carried passed before the clock started.
                if first.is_none() {
                    first = Some(last);
                } else {
                    bytes += len;
                }
            }
            relay.stop();
            let took = (last - first.expect("something came through")).as_secs_f64();
            let kbps = bytes as f64 * 8.0 / took / 1_000.0;
            assert!(
                (2_250.0..=2_750.0).contains(&kbps),
                "{kbps:.0} kbit/s over {took:.2} s"
            );
            assert!(took > 1.5, "{took:.2} s");
            assert!(
                latest > Duration::from_millis(150),
                "the queue filled: {latest:?}"
            );
            assert!(latest < Duration::from_millis(300), "{latest:?}");
            assert!(relay.up.queue_full.load(Ordering::Relaxed) > 500);
        }

        #[test]
        fn a_rate_narrows_only_its_way_and_its_end_lets_what_waits_go_at_once() {
            let (node, _sources) = echo_node();
            let relay = Relay::bind(
                "127.0.0.1:0",
                node,
                Faults::new(Instant::now(), Vec::new(), Vec::new()),
            )
            .unwrap();
            let forwarding = relay.clone();
            thread::spawn(move || forwarding.up());
            let client = UdpSocket::bind("127.0.0.1:0").unwrap();
            client
                .set_read_timeout(Some(Duration::from_millis(500)))
                .unwrap();
            let to = relay.local_addr().unwrap();
            let mut buffer = [0u8; 64];

            // 50 bytes at 100 bit/s last 4 s.
            relay.set_rate(100, Way::Down);
            client.send_to(&[7; 50], to).unwrap();
            assert!(client.recv_from(&mut buffer).is_err(), "it waits");
            assert_eq!(relay.up.forwarded.load(Ordering::Relaxed), 1);
            assert_eq!(relay.down.forwarded.load(Ordering::Relaxed), 0);
            relay.set_rate(0, Way::Both);
            let (len, _) = client.recv_from(&mut buffer).unwrap();
            assert_eq!(&buffer[..len], &[7; 50]);
            client.send_to(b"free", to).unwrap();
            let (len, _) = client.recv_from(&mut buffer).unwrap();
            assert_eq!(&buffer[..len], b"free");
            relay.stop();
        }
    }
}
