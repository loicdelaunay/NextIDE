//! One NextIDE per workspace takes the requests of the others: a second launch (the shortcut,
//! a file opened from the system's "Open with", the login) hands what it was asked to open to
//! the running NextIDE, which shows its window at once, and quits. The running instance
//! listens on a local port written, with a secret token, in `instance.json` of the workspace.
//! Every NextIDE (other windows, the one waiting hidden in the background) also leaves a record
//! in `instances/`, so that an update can ask them all to save and quit before the new version
//! starts.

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
    /// Save and quit (an update is about to start the new version).
    #[serde(default)]
    pub quit: bool,
}

#[derive(Serialize, Deserialize)]
struct Record {
    pid: u32,
    port: u16,
    token: String,
    /// What the window shows (its solution), for the notification-area icon's menu.
    #[serde(default)]
    title: String,
}

/// A running NextIDE of the workspace, as the notification-area icon lists them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Window {
    record: PathBuf,
    /// Its solution's name (empty: none open).
    pub title: String,
    /// This process.
    pub own: bool,
}

fn read(file: &Path) -> Option<Record> {
    std::fs::read_to_string(file).ok().and_then(|t| serde_json::from_str::<Record>(&t).ok())
}

/// Writes what this NextIDE's window shows in its records.
pub fn set_title(dir: &Path, title: &str) {
    for file in [own_record(dir), dir.join(FILE)] {
        let Some(mut record) = read(&file).filter(|r| r.pid == std::process::id() && r.title != title) else { continue };
        record.title = title.to_string();
        if let Ok(text) = serde_json::to_string(&record) {
            let _ = std::fs::write(&file, text);
        }
    }
}

/// Every running NextIDE of the workspace, this one first. Records left by a NextIDE that no
/// longer runs are removed.
pub fn windows(dir: &Path) -> Vec<Window> {
    let me = own_record(dir);
    let mut list: Vec<Window> = read(&me).map(|r| Window { record: me.clone(), title: r.title, own: true }).into_iter().collect();
    let mut others: Vec<PathBuf> = std::fs::read_dir(dir.join(ALL)).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| *p != me && p.extension().is_some_and(|e| e == "json")).collect();
    others.sort();
    for path in others {
        match read(&path) {
            Some(record) if record.pid != std::process::id() && ping(&path) => list.push(Window { record: path, title: record.title, own: false }),
            _ => {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
    list
}

/// Brings the window of another NextIDE to the front (out of the background too).
pub fn show(window: &Window) -> bool {
    !window.own && send(&window.record, Some(&Request::default()))
}

#[derive(Serialize, Deserialize)]
struct Message {
    token: String,
    request: Request,
}

const FILE: &str = "instance.json";
/// The records of every running NextIDE, one per process.
const ALL: &str = "instances";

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

/// A running NextIDE listening for the requests of the others.
pub struct Listener {
    file: PathBuf,
    own: PathBuf,
    primary: bool,
}

impl Listener {
    /// Listens for requests (a quit before an update, at least), and becomes the instance the
    /// next launches hand their requests to unless a running one already is. `on_request` is
    /// called on the listening thread.
    pub fn start(dir: &Path, on_request: impl Fn(Request) + Send + 'static) -> Option<Listener> {
        let file = dir.join(FILE);
        let primary = !ping(&file);
        let listener = TcpListener::bind(("127.0.0.1", 0)).ok()?;
        let port = listener.local_addr().ok()?.port();
        let token = token();
        let record = Record { pid: std::process::id(), port, token: token.clone(), title: String::new() };
        let text = serde_json::to_string(&record).ok()?;
        std::fs::create_dir_all(dir.join(ALL)).ok()?;
        let own = own_record(dir);
        std::fs::write(&own, &text).ok()?;
        if primary {
            std::fs::write(&file, &text).ok()?;
        }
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
        Some(Listener { file, own, primary })
    }

    /// The next launches hand their requests to this one.
    pub fn is_primary(&self) -> bool {
        self.primary
    }
}

fn own_record(dir: &Path) -> PathBuf {
    dir.join(ALL).join(format!("{}.json", std::process::id()))
}

/// Removes this process's records (it quits without its `Listener` being dropped).
pub fn forget(dir: &Path) {
    let _ = std::fs::remove_file(own_record(dir));
    let file = dir.join(FILE);
    if std::fs::read_to_string(&file).ok().and_then(|t| serde_json::from_str::<Record>(&t).ok()).is_some_and(|r| r.pid == std::process::id()) {
        let _ = std::fs::remove_file(file);
    }
}

/// Asks every other running NextIDE of the workspace `dir` to save and quit, and waits (`wait`
/// at most) for them to be gone. Returns how many were asked; records left by a NextIDE that
/// no longer runs are removed.
pub fn quit_others(dir: &Path, wait: Duration) -> usize {
    let me = own_record(dir);
    let records: Vec<PathBuf> = std::fs::read_dir(dir.join(ALL)).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| *p != me && p.extension().is_some_and(|e| e == "json")).collect();
    let mut asked = Vec::new();
    for record in records {
        if send(&record, Some(&Request { quit: true, ..Default::default() })) {
            asked.push(record);
        } else {
            let _ = std::fs::remove_file(&record);
        }
    }
    let deadline = std::time::Instant::now() + wait;
    while std::time::Instant::now() < deadline && asked.iter().any(|record| record.exists() && ping(record)) {
        std::thread::sleep(Duration::from_millis(100));
    }
    asked.len()
}

impl Drop for Listener {
    /// The records go with the instance that wrote them.
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.own);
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

    /// The requests received, once there are `count` of them: the instance answers before it
    /// handles a request, on its own thread.
    fn requests(received: &Mutex<Vec<Request>>, count: usize) -> Vec<Request> {
        for _ in 0..200 {
            if received.lock().unwrap().len() >= count {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        received.lock().unwrap().clone()
    }

    #[test]
    fn a_second_launch_hands_its_request_to_the_running_instance() {
        let dir = std::env::temp_dir().join(format!("nextide-instance-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let received: Arc<Mutex<Vec<Request>>> = Arc::default();
        let sink = received.clone();
        // No instance yet: nothing takes the request.
        let request = Request { open: None, files: vec![PathBuf::from("/src/Program.cs")], goto: Some((12, 0)), quit: false };
        assert!(!forward(&dir, &request));
        let listener = Listener::start(&dir, move |r| sink.lock().unwrap().push(r)).expect("listening");
        // The record names this process: it does not forward to itself.
        assert!(!forward(&dir, &request));
        // As another process would: the same record with another pid.
        let record: Record = serde_json::from_str(&std::fs::read_to_string(dir.join(FILE)).unwrap()).unwrap();
        let other = dir.join("other.json");
        std::fs::write(&other, serde_json::to_string(&Record { pid: record.pid + 1, port: record.port, token: record.token.clone(), title: String::new() }).unwrap()).unwrap();
        assert!(send(&other, Some(&request)));
        assert_eq!(requests(&received, 1), std::slice::from_ref(&request));
        // A wrong token is not obeyed.
        std::fs::write(&other, serde_json::to_string(&Record { pid: record.pid + 1, port: record.port, token: "nope".into(), title: String::new() }).unwrap()).unwrap();
        assert!(!send(&other, Some(&request)));
        assert_eq!(received.lock().unwrap().len(), 1);
        drop(listener);
        assert!(!dir.join(FILE).exists(), "the record goes with its instance");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_update_asks_every_other_instance_to_quit() {
        let dir = std::env::temp_dir().join(format!("nextide-instances-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let received: Arc<Mutex<Vec<Request>>> = Arc::default();
        let sink = received.clone();
        let listener = Listener::start(&dir, move |r| sink.lock().unwrap().push(r)).expect("listening");
        assert!(listener.is_primary());
        assert!(dir.join(ALL).join(format!("{}.json", std::process::id())).exists(), "every instance has its record");
        // Another NextIDE (its record copied with another pid), and one that no longer runs.
        let record: Record = serde_json::from_str(&std::fs::read_to_string(dir.join(FILE)).unwrap()).unwrap();
        std::fs::write(dir.join(ALL).join("1.json"), serde_json::to_string(&Record { pid: record.pid + 1, port: record.port, token: record.token.clone(), title: String::new() }).unwrap()).unwrap();
        std::fs::write(dir.join(ALL).join("2.json"), serde_json::to_string(&Record { pid: record.pid + 2, port: 1, token: "gone".into(), title: String::new() }).unwrap()).unwrap();
        assert_eq!(quit_others(&dir, Duration::from_millis(300)), 1);
        assert_eq!(requests(&received, 1), &[Request { quit: true, ..Default::default() }]);
        assert!(!dir.join(ALL).join("2.json").exists(), "a record left by a NextIDE gone is removed");
        drop(listener);
        assert!(!dir.join(ALL).join(format!("{}.json", std::process::id())).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_icon_lists_every_window_with_its_solution() {
        let dir = std::env::temp_dir().join(format!("nextide-windows-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let received: Arc<Mutex<Vec<Request>>> = Arc::default();
        let sink = received.clone();
        let listener = Listener::start(&dir, move |r| sink.lock().unwrap().push(r)).expect("listening");
        set_title(&dir, "Shop");
        let record: Record = serde_json::from_str(&std::fs::read_to_string(dir.join(FILE)).unwrap()).unwrap();
        assert_eq!(record.title, "Shop", "the shared record follows");
        // Another window (its record copied with another pid) and one that no longer runs.
        std::fs::write(dir.join(ALL).join("1.json"), serde_json::to_string(&Record { pid: record.pid + 1, port: record.port, token: record.token.clone(), title: "Billing".into() }).unwrap()).unwrap();
        std::fs::write(dir.join(ALL).join("2.json"), serde_json::to_string(&Record { pid: record.pid + 2, port: 1, token: "gone".into(), title: "Old".into() }).unwrap()).unwrap();
        let list = windows(&dir);
        assert_eq!(list.iter().map(|w| (w.title.as_str(), w.own)).collect::<Vec<_>>(), [("Shop", true), ("Billing", false)]);
        assert!(!dir.join(ALL).join("2.json").exists(), "a NextIDE gone is forgotten");
        assert!(!show(&list[0]), "this window is shown directly, not through its port");
        assert!(show(&list[1]));
        assert_eq!(requests(&received, 1), &[Request::default()]);
        drop(listener);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
