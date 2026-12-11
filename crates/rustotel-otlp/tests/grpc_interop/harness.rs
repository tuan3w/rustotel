//! Python servers, a counting TCP proxy and span builders for the gRPC interop tests.

use rustotel_core::diag::{self, Level};
use rustotel_core::{
    BoundedAttributes, BoundedVec, InstrumentationScope, Resource, SpanContext, SpanData, SpanKind,
    Status, TraceFlags, TraceState, Value,
};
use rustotel_otlp::encode::encode_export_request;
use std::io::{BufRead, BufReader, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant};

/// `$RUSTOTEL_TEST_PYTHON`, else `python3` on `PATH`; the interpreter needs grpcio, python-h2 and
/// the OTLP protos.
fn python() -> String {
    std::env::var("RUSTOTEL_TEST_PYTHON").unwrap_or_else(|_| "python3".to_owned())
}

/// One request a Python server recorded.
#[derive(Debug)]
pub struct Record {
    /// The request body: the OTLP request for grpcio, the length-prefixed message for h2.
    pub body: Vec<u8>,
    pub spans: Vec<String>,
    /// Metadata of the call as grpcio exposes it.
    pub meta: Vec<(String, String)>,
    /// The request headers as python-hpack decoded them, pseudo-headers included.
    pub headers: Vec<(String, String)>,
    /// The deadline the server saw, in seconds.
    pub remaining: Option<f64>,
    /// The client address of the connection grpcio received the call on.
    pub peer: Option<String>,
}

impl Record {
    pub fn meta(&self, name: &str) -> Option<&str> {
        self.meta
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }
}

/// A Python server process: `grpc_server.py` (grpcio) or `h2_server.py` (python-h2).
pub struct PyServer {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    pub port: u16,
    dir: PathBuf,
}

impl PyServer {
    fn spawn(script: &str, dir: PathBuf, args: &[String]) -> PyServer {
        std::fs::create_dir_all(&dir).unwrap();
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/grpc_interop")
            .join(script);
        let mut child = Command::new(python())
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .arg(path)
            .arg(&dir)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("spawn python");
        let stdin = child.stdin.take().unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        stdout.read_line(&mut line).unwrap();
        let port = line
            .strip_prefix("PORT ")
            .unwrap_or_else(|| panic!("{script} did not start: {line:?}"))
            .trim()
            .parse()
            .unwrap();
        PyServer {
            child,
            stdin,
            stdout,
            port,
            dir,
        }
    }

    fn fresh_dir() -> PathBuf {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        std::env::temp_dir().join(format!(
            "rustotel-grpc-interop-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ))
    }

    /// A grpcio server on `port` (0: any) accepting requests up to `max_recv` bytes.
    pub fn grpcio(port: u16, max_recv: usize) -> PyServer {
        PyServer::spawn(
            "grpc_server.py",
            PyServer::fresh_dir(),
            &[port.to_string(), max_recv.to_string()],
        )
    }

    /// A python-h2 server with the options of `h2_server.py` as JSON.
    pub fn h2(options: &str) -> PyServer {
        PyServer::spawn(
            "h2_server.py",
            PyServer::fresh_dir(),
            &["0".to_owned(), options.to_owned()],
        )
    }

    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// Sends one JSON command line (see `grpc_server.py`).
    pub fn send(&mut self, line: &str) {
        writeln!(self.stdin, "{line}").unwrap();
        self.stdin.flush().unwrap();
    }

    /// `server.stop(grace)`: GOAWAY now, in-flight calls get `grace` seconds. Returns once the
    /// server is down.
    pub fn stop(&mut self, grace: f64) {
        self.send(&format!(r#"{{"stop": {grace}}}"#));
        let mut line = String::new();
        self.stdout.read_line(&mut line).unwrap();
        assert_eq!(line.trim(), "STOPPED");
        self.child.wait().unwrap();
    }

    /// SIGKILL: the connections die without a GOAWAY.
    pub fn kill(&mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
    }

    fn read(&self, index: usize) -> Option<Record> {
        let text = std::fs::read_to_string(self.dir.join(format!("{index}.txt"))).ok()?;
        let body = std::fs::read(self.dir.join(format!("{index}.bin"))).ok()?;
        let mut record = Record {
            body,
            spans: vec![],
            meta: vec![],
            headers: vec![],
            remaining: None,
            peer: None,
        };
        for line in text.lines() {
            let mut parts = line.splitn(3, '\t');
            match (parts.next(), parts.next(), parts.next()) {
                (Some("span"), Some(name), _) => record.spans.push(name.to_owned()),
                (Some("meta"), Some(k), Some(v)) => record.meta.push((k.to_owned(), v.to_owned())),
                (Some("header"), Some(k), Some(v)) => {
                    record.headers.push((k.to_owned(), v.to_owned()))
                }
                (Some("remaining"), Some(r), _) => record.remaining = r.parse().ok(),
                (Some("peer"), Some(p), _) => record.peer = Some(p.to_owned()),
                _ => {}
            }
        }
        Some(record)
    }

    /// Waits until `count` requests are recorded and returns all of them in arrival order.
    pub fn wait_records(&self, count: usize, timeout: Duration) -> Vec<Record> {
        let deadline = Instant::now() + timeout;
        loop {
            let records: Vec<Record> = (0..).map_while(|i| self.read(i)).collect();
            if records.len() >= count || Instant::now() > deadline {
                return records;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    pub fn records(&self) -> Vec<Record> {
        self.wait_records(0, Duration::ZERO)
    }

    /// TCP connections a python-h2 server accepted.
    pub fn connections(&self) -> usize {
        std::fs::read_dir(&self.dir)
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with("conn-")
            })
            .count()
    }

    /// PING acknowledgements a python-h2 server received.
    pub fn ping_acks(&self) -> usize {
        std::fs::read_to_string(self.dir.join("pings")).map_or(0, |s| s.lines().count())
    }

    /// Protocol errors a python-h2 server detected in what the client sent.
    pub fn protocol_errors(&self) -> Vec<String> {
        std::fs::read_dir(&self.dir)
            .unwrap()
            .map(|e| e.unwrap())
            .filter(|e| e.file_name().to_string_lossy().starts_with("error-"))
            .map(|e| std::fs::read_to_string(e.path()).unwrap())
            .collect()
    }
}

impl Drop for PyServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A TCP forwarder that counts the connections it carries and can cut them.
pub struct Proxy {
    pub addr: SocketAddr,
    accepted: Arc<AtomicUsize>,
    live: Arc<Mutex<Vec<TcpStream>>>,
    stop: Arc<AtomicBool>,
}

impl Proxy {
    pub fn to(upstream: SocketAddr) -> Proxy {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (accepted, live, stop) = (
            Arc::new(AtomicUsize::new(0)),
            Arc::new(Mutex::new(Vec::new())),
            Arc::new(AtomicBool::new(false)),
        );
        let (accepted_in, live_in, stop_in) = (accepted.clone(), live.clone(), stop.clone());
        std::thread::spawn(move || {
            for client in listener.incoming() {
                if stop_in.load(Ordering::Relaxed) {
                    break;
                }
                let (Ok(client), Ok(server)) = (client, TcpStream::connect(upstream)) else {
                    continue;
                };
                accepted_in.fetch_add(1, Ordering::Relaxed);
                let _ = (client.set_nodelay(true), server.set_nodelay(true));
                {
                    let mut live = live_in.lock().unwrap();
                    live.push(client.try_clone().unwrap());
                    live.push(server.try_clone().unwrap());
                }
                for (mut from, mut to) in [
                    (client.try_clone().unwrap(), server.try_clone().unwrap()),
                    (server, client),
                ] {
                    std::thread::spawn(move || {
                        let _ = std::io::copy(&mut from, &mut to);
                        let _ = to.shutdown(Shutdown::Both);
                    });
                }
            }
        });
        Proxy {
            addr,
            accepted,
            live,
            stop,
        }
    }

    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub fn accepted(&self) -> usize {
        self.accepted.load(Ordering::Relaxed)
    }

    /// Closes every connection carried so far.
    pub fn sever_all(&self) {
        for stream in self.live.lock().unwrap().drain(..) {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.sever_all();
        let _ = TcpStream::connect(self.addr);
    }
}

/// `count` distinct spans, each with five attributes whose string values are `value_len` long.
pub fn spans(count: usize, value_len: usize) -> Vec<Arc<SpanData>> {
    let resource = Arc::new(Resource::empty());
    let scope = Arc::new(InstrumentationScope::default());
    (0..count)
        .map(|i| {
            let attrs = [
                ("http.method", Value::String("POST".to_owned())),
                ("http.status_code", Value::Int(200 + (i % 5) as i64)),
                ("http.route", Value::String("x".repeat(value_len))),
                ("retry", Value::Bool(i % 2 == 0)),
                ("ratio", Value::Double(i as f64 / 7.0)),
            ];
            Arc::new(SpanData {
                name: format!("span-{i}"),
                context: SpanContext::new(
                    0x3E0C_6325_7DE3_4C92_6F9E_FCD0_3927_272E ^ i as u128,
                    0x34BF_92DE_EFC5_8C92 ^ i as u64,
                    false,
                    TraceFlags::SAMPLED,
                    Arc::new(TraceState::new()),
                ),
                parent: None,
                kind: SpanKind::Server,
                start_time: 1_000 + i as u64,
                end_time: Some(2_000 + i as u64),
                attributes: BoundedAttributes::from_items(
                    None,
                    None,
                    attrs.map(|(k, v)| (k.to_owned(), v)),
                ),
                events: BoundedVec::new(None),
                links: BoundedVec::new(None),
                status: Status::unset(),
                resource: Arc::clone(&resource),
                scope: Arc::clone(&scope),
            })
        })
        .collect()
}

pub fn encoded(spans: &[Arc<SpanData>]) -> Vec<u8> {
    let mut out = Vec::new();
    encode_export_request(spans, &mut out);
    out
}

static LOGS: Mutex<Vec<(Level, String)>> = Mutex::new(Vec::new());

/// Starts capturing `rustotel_core::diag` output (process-wide, once).
pub fn capture_logs() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        diag::set_handler(Box::new(|level, _, message| {
            LOGS.lock().unwrap().push((level, message.to_owned()));
        }));
    });
}

/// Captured messages containing every one of `needles`.
pub fn logs_with(needles: &[&str]) -> Vec<(Level, String)> {
    LOGS.lock()
        .unwrap()
        .iter()
        .filter(|(_, m)| needles.iter().all(|n| m.contains(n)))
        .cloned()
        .collect()
}
