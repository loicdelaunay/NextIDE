//! One NextIDE per workspace takes the requests of the others: a second launch (the shortcut,
//! a file opened from the system's "Open with", the login) hands what it was asked to open to
//! the running NextIDE, which shows its window at once, and quits. The running instance
//! listens on a local port written, with a secret token, in `instance.json` of the workspace.

use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// What a launch asks for.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    /// A solution, project or folder to open.
    #[serde(default)]
    pub open: Option<PathBuf>,
    /// Files to open in tabs.
    #[serde(default)]
    pub files: Vec<PathBuf>,
    /// 1-based line and 0-based column of the first file.
    #[serde(default)]
    pub goto: Option<(usize, usize)>,
}

#[derive(Serialize, Deserialize)]
struct Record {
    pid: u32,
    port: u16,
    token: String,
}

#[derive(Serialize, Deserialize)]
struct Message {
    token: String,
    request: Request,
}

const FILE: &str = "instance.json";

fn token() -> String {
    use std::hash::{BuildHasher, Hasher};
    // `RandomState` is seeded randomly for each process.
    (0..2)
        .map(|i| {
            let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
            hasher.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
            hasher.write_u32(std::process::id() + i);
            format!("{:016x}", hasher.finish())
        })
        .collect()
}

/// The running instance that takes the requests of the others.
pub struct Listener {
    file: PathBuf,
}

impl Listener {
    /// Becomes the instance the others hand their requests to, unless a running one already is
    /// (None then). `on_request` is called on the listening thread.
    pub fn start(dir: &Path, on_request: impl Fn(Request) + Send + 'static) -> Option<Listener> {
        let file = dir.join(FILE);
        if ping(&file) {
            return None;
        }
        let listener = TcpListener::bind(("127.0.0.1", 0)).ok()?;
        let port = listener.local_addr().ok()?.port();
        let token = token();
        let record = Record { pid: std::process::id(), port, token: token.clone() };
        std::fs::create_dir_all(dir).ok()?;
        std::fs::write(&file, serde_json::to_string(&record).ok()?).ok()?;
        std::thread::Builder::new()
            .name("nextide-instance".into())
            .spawn(move || {
                for stream in listener.incoming().flatten() {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    let mut reader = BufReader::new(&stream);
                    let mut line = String::new();
                    if reader.read_line(&mut line).is_err() {
                        continue;
                    }
                    let Ok(message) = serde_json::from_str::<Message>(line.trim()) else { continue };
                    if message.token != token {
                        continue;
                    }
                    let _ = (&stream).write_all(b"ok\n");
                    on_request(message.request);
                }
            })
            .ok()?;
        Some(Listener { file })
    }
}

impl Drop for Listener {
    /// The record goes with the instance that wrote it.
    fn drop(&mut self) {
        let ours = std::fs::read_to_string(&self.file).ok().and_then(|t| serde_json::from_str::<Record>(&t).ok()).is_some_and(|r| r.pid == std::process::id());
        if ours {
            let _ = std::fs::remove_file(&self.file);
        }
    }
}

/// Sends a message to the instance of the record; true when it answered.
fn send(file: &Path, request: Option<&Request>) -> bool {
    let Some(record) = std::fs::read_to_string(file).ok().and_then(|t| serde_json::from_str::<Record>(&t).ok()) else { return false };
    if record.pid == std::process::id() {
        return false;
    }
    let Ok(mut stream) = TcpStream::connect_timeout(&std::net::SocketAddr::from(([127, 0, 0, 1], record.port)), Duration::from_millis(400)) else { return false };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(1500)));
    let Some(request) = request else {
        // A ping: the connection alone says the instance runs (an empty line is ignored).
        let _ = stream.write_all(b"\n");
        return true;
    };
    let message = Message { token: record.token, request: request.clone() };
    let Ok(text) = serde_json::to_string(&message) else { return false };
    if stream.write_all(format!("{text}\n").as_bytes()).is_err() {
        return false;
    }
    let mut answer = String::new();
    BufReader::new(&stream).read_line(&mut answer).is_ok() && answer.trim() == "ok"
}

fn ping(file: &Path) -> bool {
    send(file, None)
}

/// Hands a request to the running instance of the workspace `dir`; true when it took it (this
/// process can quit).
pub fn forward(dir: &Path, request: &Request) -> bool {
    send(&dir.join(FILE), Some(request))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn a_second_launch_hands_its_request_to_the_running_instance() {
        let dir = std::env::temp_dir().join(format!("nextide-instance-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let received: Arc<Mutex<Vec<Request>>> = Arc::default();
        let sink = received.clone();
        // No instance yet: nothing takes the request.
        let request = Request { open: None, files: vec![PathBuf::from("/src/Program.cs")], goto: Some((12, 0)) };
        assert!(!forward(&dir, &request));
        let listener = Listener::start(&dir, move |r| sink.lock().unwrap().push(r)).expect("listening");
        // The record names this process: it does not forward to itself.
        assert!(!forward(&dir, &request));
        // As another process would: the same record with another pid.
        let record: Record = serde_json::from_str(&std::fs::read_to_string(dir.join(FILE)).unwrap()).unwrap();
        let other = dir.join("other.json");
        std::fs::write(&other, serde_json::to_string(&Record { pid: record.pid + 1, port: record.port, token: record.token.clone() }).unwrap()).unwrap();
        assert!(send(&other, Some(&request)));
        assert_eq!(received.lock().unwrap().as_slice(), &[request.clone()]);
        // A wrong token is not obeyed.
        std::fs::write(&other, serde_json::to_string(&Record { pid: record.pid + 1, port: record.port, token: "nope".into() }).unwrap()).unwrap();
        assert!(!send(&other, Some(&request)));
        assert_eq!(received.lock().unwrap().len(), 1);
        drop(listener);
        assert!(!dir.join(FILE).exists(), "the record goes with its instance");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
