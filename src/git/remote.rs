//! Network operations (fetch / pull / push / clone) with credential handling.
//!
//! Credentials are resolved in this order: SSH agent, configured SSH key,
//! default SSH keys, integration tokens matching the host, git credential
//! helpers and finally an interactive prompt answered by the UI thread.

use super::model::*;
use super::ops::{self, MergeOutcome};
use anyhow::{anyhow, bail, Result};
use base64::Engine as _;
use crossbeam_channel::{bounded, unbounded, Receiver, Sender};
use git2::{Cred, CredentialType, FetchOptions, PushOptions, RemoteCallbacks, Repository};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::OnceLock;

pub enum AuthRequest {
    UserPass { url: String, username: Option<String>, reply: Sender<Option<(String, String, bool)>> },
    Passphrase { key_path: String, reply: Sender<Option<String>> },
    HostKey { host: String, fingerprint: String, reply: Sender<bool> },
}

fn auth_channel() -> &'static (Sender<AuthRequest>, Receiver<AuthRequest>) {
    static CH: OnceLock<(Sender<AuthRequest>, Receiver<AuthRequest>)> = OnceLock::new();
    CH.get_or_init(unbounded)
}

pub fn auth_requests() -> &'static Receiver<AuthRequest> {
    &auth_channel().1
}

static REPAINT: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();
pub fn set_repaint_hook(f: impl Fn() + Send + Sync + 'static) {
    let _ = REPAINT.set(Box::new(f));
}
fn repaint() {
    if let Some(f) = REPAINT.get() {
        f();
    }
}

fn passphrase_cache() -> &'static Mutex<HashMap<String, String>> {
    static C: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

#[derive(Clone, Debug, Default)]
pub struct HostCredential {
    pub host: String,
    pub username: String,
    pub secret: String,
}

#[derive(Clone, Debug, Default)]
pub struct NetConfig {
    pub ssh_private_key: String,
    pub ssh_public_key: String,
    pub use_agent: bool,
    pub use_system_git: bool,
    pub credentials: Vec<HostCredential>,
    /// false for background operations: never prompt the user
    pub interactive: bool,
}

pub fn home_dir() -> PathBuf {
    directories::BaseDirs::new().map(|b| b.home_dir().to_path_buf()).unwrap_or_else(|| PathBuf::from("."))
}

pub fn url_host(url: &str) -> String {
    if let Ok(u) = url::Url::parse(url) {
        return u.host_str().unwrap_or_default().to_string();
    }
    // scp-like: git@github.com:owner/repo.git
    let s = url.split_once('@').map(|x| x.1).unwrap_or(url);
    s.split(':').next().unwrap_or_default().to_string()
}

fn key_is_encrypted(path: &std::path::Path) -> bool {
    let Ok(s) = std::fs::read_to_string(path) else { return false };
    if s.contains("ENCRYPTED") {
        return true;
    }
    if s.contains("BEGIN OPENSSH PRIVATE KEY") {
        let b64: String = s.lines().filter(|l| !l.starts_with("-----")).collect();
        if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(b64.trim()) {
            // "openssh-key-v1\0" + string ciphername
            let magic = b"openssh-key-v1\0";
            if bytes.starts_with(magic) && bytes.len() > magic.len() + 4 {
                let o = magic.len();
                let n = u32::from_be_bytes([bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3]]) as usize;
                if let Some(name) = bytes.get(o + 4..o + 4 + n) {
                    return name != b"none";
                }
            }
        }
    }
    false
}

struct HostKeySeen {
    host: String,
    key_type: String,
    key_b64: String,
    fingerprint: String,
}

fn callbacks<'a>(
    cfg: &'a NetConfig,
    repo_config: Option<git2::Config>,
    progress: &'a (dyn Fn(String) + Sync),
    seen: &'a Mutex<Option<HostKeySeen>>,
) -> RemoteCallbacks<'a> {
    let mut cb = RemoteCallbacks::new();
    let mut tried_agent = false;
    let mut key_idx = 0usize;
    let mut token_idx = 0usize;
    let mut helper_step = 0u8;
    let mut prompts = 0;
    let mut keys: Vec<PathBuf> = Vec::new();
    if !cfg.ssh_private_key.is_empty() {
        keys.push(PathBuf::from(&cfg.ssh_private_key));
    }
    let ssh = home_dir().join(".ssh");
    for k in ["id_ed25519", "id_ecdsa", "id_rsa"] {
        let p = ssh.join(k);
        if p.exists() && !keys.contains(&p) {
            keys.push(p);
        }
    }
    let config = repo_config.or_else(|| git2::Config::open_default().ok());
    cb.credentials(move |url, username_from_url, allowed| {
        if allowed.contains(CredentialType::USERNAME) {
            return Cred::username(username_from_url.unwrap_or("git"));
        }
        if allowed.contains(CredentialType::SSH_KEY) {
            let user = username_from_url.unwrap_or("git");
            if cfg.use_agent && !tried_agent {
                tried_agent = true;
                if let Ok(c) = Cred::ssh_key_from_agent(user) {
                    return Ok(c);
                }
            }
            while key_idx < keys.len() {
                let k = keys[key_idx].clone();
                key_idx += 1;
                let pubk = {
                    let mut p = k.clone().into_os_string();
                    p.push(".pub");
                    let p = PathBuf::from(p);
                    if !cfg.ssh_public_key.is_empty() && k == PathBuf::from(&cfg.ssh_private_key) {
                        Some(PathBuf::from(&cfg.ssh_public_key))
                    } else if p.exists() {
                        Some(p)
                    } else {
                        None
                    }
                };
                let mut pass = None;
                if key_is_encrypted(&k) {
                    if !cfg.interactive && !passphrase_cache().lock().contains_key(&*k.to_string_lossy()) {
                        continue;
                    }
                    let key_s = k.to_string_lossy().to_string();
                    let cached = passphrase_cache().lock().get(&key_s).cloned();
                    pass = match cached {
                        Some(p) => Some(p),
                        None => {
                            let (tx, rx) = bounded(1);
                            let _ = auth_channel().0.send(AuthRequest::Passphrase { key_path: key_s.clone(), reply: tx });
                            repaint();
                            match rx.recv().ok().flatten() {
                                Some(p) => {
                                    passphrase_cache().lock().insert(key_s, p.clone());
                                    Some(p)
                                }
                                None => continue,
                            }
                        }
                    };
                }
                return Cred::ssh_key(user, pubk.as_deref(), &k, pass.as_deref());
            }
            return Err(git2::Error::from_str(
                "SSH authentication failed. Add your key to the SSH agent or configure it in Preferences > SSH.",
            ));
        }
        if allowed.contains(CredentialType::USER_PASS_PLAINTEXT) {
            let host = url_host(url);
            let matching: Vec<&HostCredential> = cfg.credentials.iter().filter(|c| c.host.eq_ignore_ascii_case(&host)).collect();
            if token_idx < matching.len() {
                let c = matching[token_idx];
                token_idx += 1;
                return Cred::userpass_plaintext(&c.username, &c.secret);
            }
            // credentials already stored on the system: git helpers (Git Credential Manager...),
            // then the Windows vault, then libgit2's own helper support
            while helper_step < 3 {
                helper_step += 1;
                let found = match helper_step {
                    1 => super::credhelper::git_fill(url, username_from_url, cfg.interactive),
                    2 => super::credhelper::windows_vault(url),
                    _ => None,
                };
                if let Some((u, p)) = found {
                    return Cred::userpass_plaintext(&u, &p);
                }
                if helper_step == 3 {
                    if let Some(conf) = &config {
                        if let Ok(c) = Cred::credential_helper(conf, url, username_from_url) {
                            return Ok(c);
                        }
                    }
                }
            }
            if prompts < 3 && cfg.interactive {
                prompts += 1;
                let (tx, rx) = bounded(1);
                let _ = auth_channel().0.send(AuthRequest::UserPass {
                    url: url.to_string(),
                    username: username_from_url.map(|s| s.to_string()),
                    reply: tx,
                });
                repaint();
                return match rx.recv().ok().flatten() {
                    Some((u, p, _remember)) => Cred::userpass_plaintext(&u, &p),
                    None => Err(git2::Error::from_str("Authentication cancelled")),
                };
            }
            return Err(git2::Error::from_str("Authentication failed"));
        }
        if allowed.contains(CredentialType::DEFAULT) {
            return Cred::default();
        }
        Err(git2::Error::from_str("No supported authentication method"))
    });
    cb.certificate_check(move |cert, host| {
        if let Some(hk) = cert.as_hostkey() {
            if let (Some(raw), Some(t)) = (hk.hostkey(), hk.hostkey_type()) {
                let fp = hk
                    .hash_sha256()
                    .map(|h| format!("SHA256:{}", base64::engine::general_purpose::STANDARD_NO_PAD.encode(h)))
                    .unwrap_or_default();
                *seen.lock() = Some(HostKeySeen {
                    host: host.to_string(),
                    key_type: t.name().to_string(),
                    key_b64: base64::engine::general_purpose::STANDARD.encode(raw),
                    fingerprint: fp,
                });
            }
        }
        Ok(git2::CertificateCheckStatus::CertificatePassthrough)
    });
    cb.transfer_progress(move |p| {
        if p.total_objects() > 0 {
            if p.received_objects() < p.total_objects() {
                progress(format!(
                    "Receiving objects: {}% ({}/{}) {:.1} MiB",
                    p.received_objects() * 100 / p.total_objects(),
                    p.received_objects(),
                    p.total_objects(),
                    p.received_bytes() as f64 / 1048576.0
                ));
            } else if p.total_deltas() > 0 {
                progress(format!("Resolving deltas: {}/{}", p.indexed_deltas(), p.total_deltas()));
            }
        }
        true
    });
    cb.sideband_progress(move |data| {
        let s = String::from_utf8_lossy(data);
        if let Some(l) = s.split(['\r', '\n']).rfind(|l| !l.trim().is_empty()) {
            progress(l.trim().to_string());
        }
        true
    });
    cb.push_transfer_progress(move |cur, total, bytes| {
        if total > 0 {
            progress(format!("Pushing: {}/{} objects ({:.1} KiB)", cur, total, bytes as f64 / 1024.0));
        }
    });
    cb
}

/// Runs a network action, offering to trust unknown SSH hosts (adds them to known_hosts).
fn with_hostkey_retry<T>(mut f: impl FnMut(&Mutex<Option<HostKeySeen>>) -> Result<T>) -> Result<T> {
    let seen = Mutex::new(None);
    match f(&seen) {
        Ok(v) => Ok(v),
        Err(e) => {
            let msg = e.to_string();
            let unknown = msg.contains("unknown remote ssh hostkey") || msg.contains("hostkey");
            let info = seen.lock().take();
            if unknown {
                if let Some(h) = info.filter(|_| INTERACTIVE.with(|c| c.get())) {
                    let (tx, rx) = bounded(1);
                    let _ = auth_channel().0.send(AuthRequest::HostKey {
                        host: h.host.clone(),
                        fingerprint: format!("{} {}", h.key_type, h.fingerprint),
                        reply: tx,
                    });
                    repaint();
                    if rx.recv().unwrap_or(false) {
                        let kh = home_dir().join(".ssh");
                        let _ = std::fs::create_dir_all(&kh);
                        let path = kh.join("known_hosts");
                        let mut content = std::fs::read_to_string(&path).unwrap_or_default();
                        if !content.is_empty() && !content.ends_with('\n') {
                            content.push('\n');
                        }
                        content.push_str(&format!("{} {} {}\n", h.host, h.key_type, h.key_b64));
                        std::fs::write(&path, content)?;
                        let seen2 = Mutex::new(None);
                        return f(&seen2);
                    }
                    bail!("Host key for {} was not trusted", h.host);
                }
            }
            Err(e)
        }
    }
}

thread_local! {
    static INTERACTIVE: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

fn fetch_opts<'a>(cfg: &'a NetConfig, repo: &Repository, progress: &'a (dyn Fn(String) + Sync), seen: &'a Mutex<Option<HostKeySeen>>, prune: bool) -> FetchOptions<'a> {
    let mut fo = FetchOptions::new();
    fo.remote_callbacks(callbacks(cfg, repo.config().ok(), progress, seen));
    fo.download_tags(git2::AutotagOption::All);
    fo.update_fetchhead(true);
    fo.prune(if prune { git2::FetchPrune::On } else { git2::FetchPrune::Unspecified });
    let mut po = git2::ProxyOptions::new();
    po.auto();
    fo.proxy_options(po);
    fo
}

pub fn fetch_remote(repo: &Repository, remote: &str, cfg: &NetConfig, prune: bool, progress: &(dyn Fn(String) + Sync)) -> Result<()> {
    if cfg.use_system_git {
        let wd = workdir_or_gitdir(repo);
        let mut args = vec!["fetch", remote, "--tags", "--progress"];
        if prune {
            args.push("--prune");
        }
        super::cli::git_with_progress(&wd, &args, |l| progress(l.to_string()))?;
        return Ok(());
    }
    progress(format!("Fetching {remote}..."));
    INTERACTIVE.with(|c| c.set(cfg.interactive));
    with_hostkey_retry(|seen| {
        let mut r = repo.find_remote(remote)?;
        let mut fo = fetch_opts(cfg, repo, progress, seen, prune);
        let refspecs: Vec<String> = Vec::new();
        r.fetch(&refspecs, Some(&mut fo), Some("fetch"))?;
        Ok(())
    })
}

pub fn fetch_all(repo: &Repository, cfg: &NetConfig, prune: bool, progress: &(dyn Fn(String) + Sync)) -> Result<()> {
    let remotes = repo.remotes()?;
    let mut errors = Vec::new();
    for name in remotes.iter().flatten().flatten() {
        if let Err(e) = fetch_remote(repo, name, cfg, prune, progress) {
            errors.push(format!("{name}: {e}"));
        }
    }
    if !errors.is_empty() {
        bail!("{}", errors.join("\n"));
    }
    Ok(())
}

fn workdir_or_gitdir(repo: &Repository) -> String {
    repo.workdir().unwrap_or(repo.path()).to_string_lossy().to_string()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PullMode {
    /// fast-forward if possible, else merge
    Merge,
    FastForwardOnly,
    Rebase,
}

pub fn pull(repo: &Repository, cfg: &NetConfig, mode: PullMode, identity: Option<(&str, &str)>, progress: &(dyn Fn(String) + Sync)) -> Result<MergeOutcome> {
    let head = repo.head().map_err(|_| anyhow!("No branch checked out"))?;
    if !head.is_branch() {
        bail!("Cannot pull with a detached HEAD");
    }
    let branch_full = head.name().unwrap_or_default().to_string();
    let branch_short = head.shorthand().unwrap_or_default().to_string();
    let up = repo
        .branch_upstream_name(&branch_full)
        .map_err(|_| anyhow!("Branch '{branch_short}' has no upstream. Push it or set an upstream first."))?;
    let up = up.as_str().unwrap_or_default().to_string();
    let remote = repo.branch_upstream_remote(&branch_full)?;
    let remote = remote.as_str().unwrap_or("origin").to_string();
    fetch_remote(repo, &remote, cfg, false, progress)?;
    progress("Integrating changes...".into());
    match mode {
        PullMode::Rebase => {
            let up_short = up.trim_start_matches("refs/remotes/");
            let upc = repo.find_reference(&up)?.peel_to_commit()?;
            let headc = repo.head()?.peel_to_commit()?;
            if repo.graph_descendant_of(upc.id(), headc.id()).unwrap_or(false) || upc.id() == headc.id() {
                return ops::merge(repo, &up, false, true, identity);
            }
            ops::rebase_onto(repo, up_short, identity)
        }
        PullMode::FastForwardOnly => ops::merge(repo, &up, false, true, identity),
        PullMode::Merge => ops::merge(repo, &up, false, false, identity),
    }
}

pub fn push(
    repo: &Repository,
    cfg: &NetConfig,
    remote: &str,
    local_branch: &str,
    remote_branch: &str,
    force: bool,
    set_upstream: bool,
    progress: &(dyn Fn(String) + Sync),
) -> Result<()> {
    let spec = format!("{}refs/heads/{local_branch}:refs/heads/{remote_branch}", if force { "+" } else { "" });
    push_refspecs(repo, cfg, remote, &[spec], progress)?;
    if set_upstream {
        let mut b = repo.find_branch(local_branch, git2::BranchType::Local)?;
        // the remote-tracking ref may not exist yet if fetch refspec is unusual
        let _ = b.set_upstream(Some(&format!("{remote}/{remote_branch}")));
        if b.upstream().is_err() {
            let mut c = repo.config()?;
            c.set_str(&format!("branch.{local_branch}.remote"), remote)?;
            c.set_str(&format!("branch.{local_branch}.merge"), &format!("refs/heads/{remote_branch}"))?;
        }
    }
    // update remote tracking ref locally
    if let Ok(local) = repo.find_branch(local_branch, git2::BranchType::Local) {
        if let Some(oid) = local.get().target() {
            let _ = repo.reference(&format!("refs/remotes/{remote}/{remote_branch}"), oid, true, "push");
        }
    }
    Ok(())
}

pub fn push_refspecs(repo: &Repository, cfg: &NetConfig, remote: &str, specs: &[String], progress: &(dyn Fn(String) + Sync)) -> Result<()> {
    if cfg.use_system_git {
        let wd = workdir_or_gitdir(repo);
        let mut args: Vec<&str> = vec!["push", "--progress", remote];
        args.extend(specs.iter().map(|s| s.as_str()));
        super::cli::git_with_progress(&wd, &args, |l| progress(l.to_string()))?;
        return Ok(());
    }
    progress(format!("Pushing to {remote}..."));
    with_hostkey_retry(|seen| {
        let mut r = repo.find_remote(remote)?;
        let rejected: Mutex<Vec<String>> = Mutex::new(Vec::new());
        let mut cb = callbacks(cfg, repo.config().ok(), progress, seen);
        cb.push_update_reference(|refname, status| {
            if let Some(s) = status {
                rejected.lock().push(format!("{refname}: {s}"));
            }
            Ok(())
        });
        let mut po = PushOptions::new();
        po.remote_callbacks(cb);
        let mut px = git2::ProxyOptions::new();
        px.auto();
        po.proxy_options(px);
        r.push(specs, Some(&mut po))?;
        let rej = rejected.lock();
        if !rej.is_empty() {
            bail!("Push rejected:\n{}\n(the remote contains work you do not have locally — pull first, or force push)", rej.join("\n"));
        }
        Ok(())
    })
}

pub fn delete_remote_branch(repo: &Repository, cfg: &NetConfig, remote: &str, branch: &str, progress: &(dyn Fn(String) + Sync)) -> Result<()> {
    push_refspecs(repo, cfg, remote, &[format!(":refs/heads/{branch}")], progress)?;
    if let Ok(mut r) = repo.find_reference(&format!("refs/remotes/{remote}/{branch}")) {
        let _ = r.delete();
    }
    Ok(())
}

pub fn push_tag(repo: &Repository, cfg: &NetConfig, remote: &str, tag: &str, delete: bool, progress: &(dyn Fn(String) + Sync)) -> Result<()> {
    let spec = if delete { format!(":refs/tags/{tag}") } else { format!("refs/tags/{tag}:refs/tags/{tag}") };
    push_refspecs(repo, cfg, remote, &[spec], progress)
}

pub fn clone(url: &str, path: &str, cfg: &NetConfig, recurse_submodules: bool, progress: &(dyn Fn(String) + Sync)) -> Result<()> {
    if cfg.use_system_git {
        let parent = std::path::Path::new(path).parent().map(|p| p.to_string_lossy().to_string()).unwrap_or(".".into());
        std::fs::create_dir_all(&parent)?;
        let mut args = vec!["clone", "--progress", url, path];
        if recurse_submodules {
            args.push("--recurse-submodules");
        }
        super::cli::git_with_progress(&parent, &args, |l| progress(l.to_string()))?;
        return Ok(());
    }
    progress(format!("Cloning {url}..."));
    with_hostkey_retry(|seen| {
        let mut fo = FetchOptions::new();
        fo.remote_callbacks(callbacks(cfg, None, progress, seen));
        let mut px = git2::ProxyOptions::new();
        px.auto();
        fo.proxy_options(px);
        let mut co = git2::build::CheckoutBuilder::new();
        co.progress(|p, cur, total| {
            if total > 0 && cur % 50 == 0 {
                progress(format!("Checking out files: {cur}/{total} {}", p.map(|p| p.display().to_string()).unwrap_or_default()));
            }
        });
        let mut b = git2::build::RepoBuilder::new();
        b.fetch_options(fo).with_checkout(co);
        let repo = b.clone(url, std::path::Path::new(path))?;
        if recurse_submodules {
            for mut sm in repo.submodules()? {
                progress(format!("Updating submodule {}", sm.name().unwrap_or_default()));
                let seen2 = Mutex::new(None);
                let mut opts = git2::SubmoduleUpdateOptions::new();
                let mut fo = FetchOptions::new();
                fo.remote_callbacks(callbacks(cfg, None, progress, &seen2));
                opts.fetch(fo);
                sm.update(true, Some(&mut opts))?;
            }
        }
        Ok(())
    })
}

pub fn submodule_update_net(repo: &Repository, name: &str, cfg: &NetConfig, progress: &(dyn Fn(String) + Sync)) -> Result<()> {
    with_hostkey_retry(|seen| {
        let mut sm = repo.find_submodule(name)?;
        let mut opts = git2::SubmoduleUpdateOptions::new();
        let mut fo = FetchOptions::new();
        fo.remote_callbacks(callbacks(cfg, repo.config().ok(), progress, seen));
        opts.fetch(fo);
        sm.update(true, Some(&mut opts))?;
        Ok(())
    })
}

/// Lists remote heads (ls-remote) – used to validate URLs.
pub fn ls_remote(url: &str, cfg: &NetConfig) -> Result<Vec<String>> {
    let progress = |_s: String| {};
    with_hostkey_retry(|seen| {
        let mut r = git2::Remote::create_detached(url)?;
        let cb = callbacks(cfg, None, &progress, seen);
        let conn = r.connect_auth(git2::Direction::Fetch, Some(cb), None)?;
        Ok(conn.list()?.iter().map(|h| h.name().to_string()).collect())
    })
}

/// Ahead/behind info for each local branch with upstream, used by the toolbar.
pub fn branch_tracking(info: &RepoInfo) -> Option<(usize, usize)> {
    info.head_branch_info().filter(|b| b.upstream.is_some()).map(|b| (b.ahead, b.behind))
}
