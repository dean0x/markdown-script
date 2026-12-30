//! What the tests of the live folder share: a server on `127.0.0.1` that counts, and
//! folders in a temporary folder with a given base. Each test file uses a part of it.
#![allow(dead_code)]

pub mod git;
pub mod live;
pub mod pages;
pub mod running;
pub mod site;

use std::ffi::OsString;
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use mds_fetch::CertificateDer;
use mds_runtime::state::{LiveFolder, StateFolder};
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair};
use rustls::pki_types::PrivatePkcs8KeyDer;
use rustls::{ServerConfig, ServerConnection, StreamOwned};

// ── A server that counts ────────────────────────────────────────────────────

/// One whole answer: the status line, `headers`, the length and `body`.
pub fn reply(status: &str, headers: &[(&str, &str)], body: &str) -> String {
    let mut text = format!("HTTP/1.1 {status}\r\n");
    for (name, value) in headers {
        text.push_str(&format!("{name}: {value}\r\n"));
    }
    text.push_str(&format!(
        "content-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    ));
    text
}

pub struct Server {
    pub port: u16,
    connections: Arc<AtomicUsize>,
    heads: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    idle: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Server {
    /// Answers each request with `{"id":"1"}`.
    pub fn start() -> Self {
        Self::replying(reply(
            "200 OK",
            &[("content-type", "application/json")],
            r#"{"id":"1"}"#,
        ))
    }

    /// Answers each request with a redirect to `location`.
    pub fn redirecting(location: &str) -> Self {
        Self::replying(reply("302 Found", &[("location", location)], ""))
    }

    pub fn replying(reply: String) -> Self {
        Self::scripted(move |_| reply.clone())
    }

    /// Answers each request with what `script` gives for its head, in lower case. The
    /// server takes one connection at a time, so a script that waits holds each later one.
    pub fn scripted(script: impl Fn(&str) -> String + Send + 'static) -> Self {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let heads = Arc::clone(&seen);
        Self::serving(heads, move |stream| answer(stream, &script, &seen))
    }

    /// [`Server::scripted`] with TLS, and the root of its certificate, for a request
    /// with a secret.
    pub fn secure(
        script: impl Fn(&str) -> String + Send + 'static,
    ) -> (Self, CertificateDer<'static>) {
        let mut params = CertificateParams::new(vec![]).unwrap();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let root = CertifiedIssuer::self_signed(params, KeyPair::generate().unwrap()).unwrap();
        let key = KeyPair::generate().unwrap();
        let leaf = CertificateParams::new(vec!["127.0.0.1".into()])
            .unwrap()
            .signed_by(&key, &root)
            .unwrap();
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![leaf.der().clone()],
                PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
            )
            .unwrap();
        let config = Arc::new(config);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let heads = Arc::clone(&seen);
        let server = Self::serving(heads, move |stream| {
            if let Ok(connection) = ServerConnection::new(Arc::clone(&config)) {
                answer(StreamOwned::new(connection, stream), &script, &seen);
            }
        });
        (server, root.der().clone())
    }

    /// Give each connection to `serve`, one at a time.
    fn serving(heads: Arc<Mutex<Vec<String>>>, serve: impl Fn(TcpStream) + Send + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let connections = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let (count, flag) = (Arc::clone(&connections), Arc::clone(&stop));
        let idle = Arc::new(AtomicBool::new(false));
        let rests = Arc::clone(&idle);
        let thread = thread::spawn(move || {
            let end = Instant::now() + Duration::from_secs(120);
            while Instant::now() < end && !flag.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        count.fetch_add(1, Ordering::SeqCst);
                        prepare(&stream);
                        serve(stream);
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {
                        let pause = if rests.load(Ordering::SeqCst) { 500 } else { 1 };
                        thread::sleep(Duration::from_millis(pause));
                    }
                    Err(e) => panic!("accept failed: {e}"),
                }
            }
        });
        Self {
            port,
            connections,
            heads,
            stop,
            idle,
            thread: Some(thread),
        }
    }

    /// Look for a connection two times a second from now on, and not each millisecond, so
    /// that a measurement of this process is not one of its server.
    pub fn rest(&self) {
        self.idle.store(true, Ordering::SeqCst);
    }

    pub fn count(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }

    /// The head of each request that was read, in lower case.
    pub fn heads(&self) -> Vec<String> {
        self.heads.lock().unwrap().clone()
    }

    pub fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    /// Wait until `count` connections are here, for at most 8 seconds.
    pub fn wait_for(&self, count: usize) {
        let end = Instant::now() + Duration::from_secs(8);
        while self.count() < count {
            assert!(Instant::now() < end, "no connection {count} in time");
            thread::sleep(Duration::from_millis(1));
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn prepare(stream: &TcpStream) {
    stream.set_nonblocking(false).unwrap();
    let limit = Duration::from_secs(5);
    stream.set_read_timeout(Some(limit)).unwrap();
    stream.set_write_timeout(Some(limit)).unwrap();
}

fn answer(
    mut stream: impl Read + Write,
    script: &dyn Fn(&str) -> String,
    seen: &Mutex<Vec<String>>,
) {
    let mut head = Vec::new();
    let mut chunk = [0; 4096];
    while head.len() < 64 * 1024 && !head.windows(4).any(|end| end == b"\r\n\r\n") {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(read) => head.extend_from_slice(&chunk[..read]),
        }
    }
    let head = String::from_utf8_lossy(&head).to_ascii_lowercase();
    seen.lock().unwrap().push(head.clone());
    let _ = stream.write_all(script(&head).as_bytes());
    let _ = stream.flush();
}

/// A door that a script waits at, and a test opens. It opens by itself after 8 seconds.
#[derive(Clone, Default)]
pub struct Gate(Arc<(Mutex<bool>, Condvar)>);

impl Gate {
    pub fn open(&self) {
        let (open, changed) = &*self.0;
        *open.lock().unwrap() = true;
        changed.notify_all();
    }

    pub fn pass(&self) {
        let (open, changed) = &*self.0;
        let guard = open.lock().unwrap();
        let _ = changed
            .wait_timeout_while(guard, Duration::from_secs(8), |open| !*open)
            .unwrap();
    }
}

// ── Folders ─────────────────────────────────────────────────────────────────

/// Windows gives a folder no number, only the time it was made, and folders of one clock
/// tick share it. So a test waits before and after it makes a folder.
fn settle() {
    if cfg!(windows) {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

pub struct World {
    pub temp: tempfile::TempDir,
}

impl World {
    pub fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir(temp.path().join("base")).unwrap();
        settle();
        Self { temp }
    }

    pub fn state(&self) -> StateFolder {
        let base: OsString = self.temp.path().join("base").into();
        StateFolder::open(|name| {
            matches!(name, "HOME" | "XDG_STATE_HOME" | "LOCALAPPDATA").then(|| base.clone())
        })
        .unwrap()
    }

    pub fn path(&self, name: &str) -> PathBuf {
        let path = self.temp.path().join(name);
        settle();
        fs::create_dir_all(&path).unwrap();
        settle();
        path
    }

    pub fn folder(&self, name: &str) -> LiveFolder {
        self.state().live(&self.path(name)).unwrap()
    }

    /// The yes files of the folders of this world.
    pub fn yes_files(&self) -> Vec<PathBuf> {
        let files = self.state_files().into_iter();
        files.filter(|file| file.ends_with("yes.json")).collect()
    }

    /// Take the right to read each yes, or give it back: a yes that can not be read now.
    #[cfg(unix)]
    pub fn lock_yes(&self, locked: bool) {
        use std::os::unix::fs::PermissionsExt as _;

        let mode = if locked { 0o000 } else { 0o600 };
        let files = self.yes_files();
        assert!(!files.is_empty(), "no yes to lock");
        for file in files {
            fs::set_permissions(file, fs::Permissions::from_mode(mode)).unwrap();
        }
    }

    /// Each file below the base, with its path.
    pub fn state_files(&self) -> Vec<PathBuf> {
        let mut pending = vec![self.temp.path().join("base")];
        let mut files = Vec::new();
        for _ in 0..256 {
            let Some(folder) = pending.pop() else { break };
            for entry in fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    pending.push(path);
                } else {
                    files.push(path);
                }
            }
        }
        assert!(pending.is_empty(), "the base nests too deeply");
        files.sort();
        files
    }
}
