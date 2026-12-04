//! Live preview of web pages, as VS Code's Live Server: a small HTTP server on 127.0.0.1 that
//! serves the files of a folder (the editor's unsaved text first), and adds to the pages it
//! serves a script that reloads them as soon as a file changes. Only this machine can reach
//! it, and only files inside the folder are served.

use super::Res;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Where the pages ask whether something changed.
const VERSION_PATH: &str = "/__nextide/version";

/// Added before `</body>`: reloads the page when the version changes.
const RELOAD_SCRIPT: &str = "<script>(function(){var seen=null;function poll(){fetch('/__nextide/version',{cache:'no-store'}).then(function(r){return r.text();}).then(function(v){if(seen===null){seen=v;}else if(v!==seen){location.reload();return;}setTimeout(poll,400);}).catch(function(){setTimeout(poll,1500);});}poll();})();</script>";

struct Shared {
    root: PathBuf,
    version: AtomicU64,
    /// Unsaved text of open documents, by path.
    overlay: Mutex<HashMap<PathBuf, String>>,
    stop: AtomicBool,
}

pub struct PreviewServer {
    pub port: u16,
    shared: Arc<Shared>,
}

impl PreviewServer {
    /// Serves `root` on a free port of 127.0.0.1.
    pub fn start(root: &Path) -> Res<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).map_err(|e| format!("The preview server could not start: {e}"))?;
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();
        let shared = Arc::new(Shared { root: root.to_path_buf(), version: AtomicU64::new(1), overlay: Mutex::new(HashMap::new()), stop: AtomicBool::new(false) });
        let accepting = shared.clone();
        std::thread::Builder::new()
            .name("nextide-preview".into())
            .spawn(move || {
                for stream in listener.incoming() {
                    if accepting.stop.load(Ordering::Relaxed) {
                        break;
                    }
                    if let Ok(stream) = stream {
                        let shared = accepting.clone();
                        let _ = std::thread::Builder::new().name("nextide-preview-request".into()).spawn(move || {
                            let _ = handle(stream, &shared);
                        });
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Self { port, shared })
    }

    pub fn root(&self) -> &Path {
        &self.shared.root
    }

    /// The address of a file of the folder (None outside it).
    pub fn url(&self, file: &Path) -> Option<String> {
        let relative = file.strip_prefix(&self.shared.root).ok()?;
        let path: Vec<String> = relative.components().filter_map(|c| match c {
            Component::Normal(part) => Some(encode(&part.to_string_lossy())),
            _ => None,
        }).collect();
        Some(format!("http://127.0.0.1:{}/{}", self.port, path.join("/")))
    }

    /// The editor's text of a file, served instead of the file on disk; open pages reload.
    pub fn set_text(&self, path: &Path, text: String) {
        let mut overlay = self.shared.overlay.lock().unwrap_or_else(|p| p.into_inner());
        if overlay.get(path) != Some(&text) {
            overlay.insert(path.to_path_buf(), text);
            self.shared.version.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// A file closed: its text comes from the disk again.
    pub fn forget(&self, path: &Path) {
        if self.shared.overlay.lock().unwrap_or_else(|p| p.into_inner()).remove(path).is_some() {
            self.shared.version.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Something changed on disk: open pages reload.
    pub fn changed(&self) {
        self.shared.version.fetch_add(1, Ordering::Relaxed);
    }
}

impl Drop for PreviewServer {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        // Wakes the accepting thread up so that it sees the stop.
        let _ = TcpStream::connect_timeout(&([127, 0, 0, 1], self.port).into(), Duration::from_millis(200));
    }
}

fn handle(mut stream: TcpStream, shared: &Shared) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request = String::new();
    reader.read_line(&mut request)?;
    // The headers are read and ignored.
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 || line == "\r\n" || line == "\n" {
            break;
        }
    }
    let mut parts = request.split_whitespace();
    let (method, target) = (parts.next().unwrap_or(""), parts.next().unwrap_or("/"));
    if method != "GET" && method != "HEAD" {
        return respond(&mut stream, "405 Method Not Allowed", "text/plain", b"Only GET is served.", method == "HEAD");
    }
    let path = decode(target.split(['?', '#']).next().unwrap_or("/"));
    if path == VERSION_PATH {
        let version = shared.version.load(Ordering::Relaxed).to_string();
        return respond(&mut stream, "200 OK", "text/plain", version.as_bytes(), false);
    }
    let Some(file) = resolve(&shared.root, &path) else {
        return respond(&mut stream, "404 Not Found", "text/plain", b"Not found.", method == "HEAD");
    };
    let overlay = shared.overlay.lock().unwrap_or_else(|p| p.into_inner()).get(&file).cloned();
    let body = match overlay {
        Some(text) => text.into_bytes(),
        None => match std::fs::read(&file) {
            Ok(bytes) => bytes,
            Err(_) => return respond(&mut stream, "404 Not Found", "text/plain", b"Not found.", method == "HEAD"),
        },
    };
    let kind = content_type(&file);
    let body = if kind.starts_with("text/html") { with_reload(body) } else { body };
    respond(&mut stream, "200 OK", kind, &body, method == "HEAD")
}

/// The file a request names, inside the folder (an index.html for a folder). None for paths
/// that leave the folder or do not exist.
fn resolve(root: &Path, path: &str) -> Option<PathBuf> {
    let mut file = root.to_path_buf();
    for part in path.split('/').filter(|p| !p.is_empty()) {
        if part == ".." || part == "." || part.contains('\\') || part.contains(':') {
            return None;
        }
        file.push(part);
    }
    if file.is_dir() {
        file.push("index.html");
    }
    (file.starts_with(root) && (file.is_file() || file.parent().is_some_and(Path::is_dir))).then_some(file)
}

fn with_reload(body: Vec<u8>) -> Vec<u8> {
    let text = String::from_utf8_lossy(&body).to_string();
    let at = text.to_ascii_lowercase().rfind("</body>").unwrap_or(text.len());
    let mut out = String::with_capacity(text.len() + RELOAD_SCRIPT.len());
    out.push_str(&text[..at]);
    out.push_str(RELOAD_SCRIPT);
    out.push_str(&text[at..]);
    out.into_bytes()
}

fn respond(stream: &mut TcpStream, status: &str, kind: &str, body: &[u8], head: bool) -> std::io::Result<()> {
    let header = format!("HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n", body.len());
    stream.write_all(header.as_bytes())?;
    if !head {
        stream.write_all(body)?;
    }
    stream.flush()
}

pub fn content_type(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase().as_str() {
        "html" | "htm" | "xhtml" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" | "cjs" => "text/javascript; charset=utf-8",
        "json" | "map" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "avif" => "image/avif",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "wasm" => "application/wasm",
        "txt" | "md" => "text/plain; charset=utf-8",
        "xml" => "application/xml",
        "pdf" => "application/pdf",
        _ => "application/octet-stream",
    }
}

/// `%20` → ` ` (the path of a request).
fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(value) = u8::from_str_radix(&text[i + 1..i + 3], 16) {
                out.push(value);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

/// A path segment in an address.
fn encode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    fn get(port: u16, path: &str) -> String {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        write!(stream, "GET {path} HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        response
    }

    #[test]
    fn pages_are_served_with_live_reload_and_unsaved_text() {
        let dir = std::env::temp_dir().join(format!("nextide-preview-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("css")).unwrap();
        std::fs::write(dir.join("index.html"), "<html><body><h1>Saved</h1></body></html>").unwrap();
        std::fs::write(dir.join("css/my style.css"), "h1 { color: red }").unwrap();
        std::fs::write(dir.parent().unwrap().join("secret.txt"), "no").unwrap();
        let server = PreviewServer::start(&dir).unwrap();

        let page = get(server.port, "/");
        assert!(page.starts_with("HTTP/1.1 200 OK"), "{page}");
        assert!(page.contains("text/html") && page.contains("<h1>Saved</h1>") && page.contains("__nextide/version"));
        assert!(page.find("__nextide").unwrap() < page.find("</body>").unwrap(), "the script goes before </body>");
        assert_eq!(server.url(&dir.join("css/my style.css")).unwrap(), format!("http://127.0.0.1:{}/css/my%20style.css", server.port));
        assert!(get(server.port, "/css/my%20style.css").contains("color: red"));
        assert!(get(server.port, "/../secret.txt").starts_with("HTTP/1.1 404"), "nothing outside the folder");

        let before: u64 = get(server.port, "/__nextide/version").rsplit("\r\n\r\n").next().unwrap().parse().unwrap();
        server.set_text(&dir.join("index.html"), "<html><body><h1>Unsaved</h1></body></html>".into());
        assert!(get(server.port, "/index.html").contains("Unsaved"));
        let after: u64 = get(server.port, "/__nextide/version").rsplit("\r\n\r\n").next().unwrap().parse().unwrap();
        assert!(after > before);
        drop(server);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
