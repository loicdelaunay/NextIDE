//! NextIDE in the operating system: started at login (in the background), and offered in the
//! system's "Open with" for every file type it supports (Windows registry of the current user,
//! a `.desktop` entry on Linux). Nothing here needs administrator rights.

use super::Res;
use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;

/// The file types NextIDE opens (without the dot), offered in "Open with".
pub const EXTENSIONS: &[&str] = &[
    // .NET
    "sln", "slnx", "csproj", "fsproj", "vbproj", "props", "targets", "cs", "csx", "fs", "fsi", "fsx", "vb", "razor", "cshtml", "xaml", "axaml", "resx", "config", "nuspec",
    // Other languages
    "rs", "go", "js", "mjs", "cjs", "jsx", "ts", "mts", "cts", "tsx", "c", "h", "cpp", "cc", "cxx", "hpp", "hh", "hxx", "py", "pyi", "gd", "sql", "proto",
    // Web and data
    "html", "htm", "css", "scss", "less", "vue", "svelte", "json", "jsonc", "xml", "yaml", "yml", "toml", "http", "rest", "md", "markdown", "mdx", "txt", "log", "ini", "csv", "editorconfig",
    // Databases (the Database window)
    "db", "sqlite", "sqlite3",
];

/// The command a launch from the system runs: the executable and the file.
#[cfg_attr(not(windows), allow(dead_code))]
fn open_command(exe: &Path) -> String {
    format!("\"{}\" \"%1\"", exe.display())
}

/// The command a launch at login runs.
#[cfg_attr(not(windows), allow(dead_code))]
fn autostart_command(exe: &Path) -> String {
    format!("\"{}\" --background", exe.display())
}

// ------------------------------------------------------------------------ Windows

#[cfg(windows)]
mod registry {
    use super::Res;
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_REG_SZ, RegCloseKey, RegCreateKeyExW, RegDeleteKeyValueW, RegDeleteTreeW, RegGetValueW, RegSetValueExW,
    };

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// Writes a string value (`name` None: the key's default value) under HKCU.
    pub fn set(subkey: &str, name: Option<&str>, value: &str) -> Res<()> {
        let key_name = wide(subkey);
        let mut key: HKEY = std::ptr::null_mut();
        // SAFETY: the pointers are valid for the call; the key is closed below.
        let status = unsafe { RegCreateKeyExW(HKEY_CURRENT_USER, key_name.as_ptr(), 0, std::ptr::null(), REG_OPTION_NON_VOLATILE, KEY_WRITE | KEY_READ, std::ptr::null(), &mut key, std::ptr::null_mut()) };
        if status != 0 {
            return Err(format!("The registry key {subkey} could not be created (error {status})."));
        }
        let data = wide(value);
        let name = name.map(wide);
        // SAFETY: `data` outlives the call; its size is given in bytes.
        let status = unsafe { RegSetValueExW(key, name.as_ref().map(|n| n.as_ptr()).unwrap_or(std::ptr::null()), 0, REG_SZ, data.as_ptr() as *const u8, (data.len() * 2) as u32) };
        // SAFETY: the key was opened above.
        unsafe { RegCloseKey(key) };
        if status != 0 {
            return Err(format!("The registry value of {subkey} could not be written (error {status})."));
        }
        Ok(())
    }

    /// A string value under HKCU, if there is one.
    pub fn get(subkey: &str, name: Option<&str>) -> Option<String> {
        let key_name = wide(subkey);
        let name = name.map(wide);
        let mut buffer = vec![0u16; 2048];
        let mut size = (buffer.len() * 2) as u32;
        // SAFETY: the buffer and its size in bytes are valid for the call.
        let status = unsafe { RegGetValueW(HKEY_CURRENT_USER, key_name.as_ptr(), name.as_ref().map(|n| n.as_ptr()).unwrap_or(std::ptr::null()), RRF_RT_REG_SZ, std::ptr::null_mut(), buffer.as_mut_ptr() as *mut _, &mut size) };
        if status != 0 {
            return None;
        }
        let length = (size as usize / 2).saturating_sub(1).min(buffer.len());
        Some(String::from_utf16_lossy(&buffer[..length]))
    }

    pub fn delete_value(subkey: &str, name: &str) {
        let (key_name, name) = (wide(subkey), wide(name));
        // SAFETY: valid strings; a missing value is not an error worth reporting.
        unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key_name.as_ptr(), name.as_ptr()) };
    }

    pub fn delete_tree(subkey: &str) {
        let key_name = wide(subkey);
        // SAFETY: a valid string; deletes the key and what it contains.
        unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, key_name.as_ptr()) };
    }
}

#[cfg(windows)]
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
#[cfg(windows)]
const APPLICATION_KEY: &str = r"Software\Classes\Applications\NextIDE.exe";
#[cfg(windows)]
const PROG_ID: &str = "NextIDE.File";

#[cfg(windows)]
fn refresh_shell() {
    use windows_sys::Win32::UI::Shell::{SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify};
    // SAFETY: tells Explorer that associations changed; no pointer is passed.
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED as i32, SHCNF_IDLIST, std::ptr::null(), std::ptr::null()) };
}

// ------------------------------------------------------------------------ Linux

/// `$XDG_CONFIG_HOME` (or `~/.config`) and `$XDG_DATA_HOME` (or `~/.local/share`).
#[cfg(all(unix, not(target_os = "macos")))]
fn xdg(variable: &str, fallback: &str) -> Option<PathBuf> {
    std::env::var_os(variable).map(PathBuf::from).filter(|p| p.is_absolute()).or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(fallback)))
}

/// The Linux desktop entry of NextIDE: in the menus, in "Open with" for its MIME types.
pub fn desktop_entry(exe: &Path, background: bool) -> String {
    let exec = if background { format!("\"{}\" --background", exe.display()) } else { format!("\"{}\" %F", exe.display()) };
    let mut entry = format!("[Desktop Entry]\nType=Application\nName=NextIDE\nComment=C# / .NET IDE\nExec={exec}\nTerminal=false\nCategories=Development;IDE;TextEditor;\nStartupWMClass=nextide\n");
    if background {
        entry.push_str("X-GNOME-Autostart-enabled=true\n");
    } else {
        entry.push_str(&format!("MimeType={};\n", MIME_TYPES.join(";")));
    }
    entry
}

/// The MIME types of the files NextIDE opens (shared-mime-info names).
pub const MIME_TYPES: &[&str] = &[
    "text/x-csharp", "text/x-vb", "text/x-fsharp", "text/x-rust", "text/x-go", "text/javascript", "application/javascript", "text/x-typescript", "application/x-typescript",
    "text/x-csrc", "text/x-chdr", "text/x-c++src", "text/x-c++hdr", "text/x-python", "text/x-python3", "application/sql", "text/x-sql", "text/html", "text/css", "text/x-scss",
    "application/json", "application/xml", "text/xml", "application/x-yaml", "text/x-yaml", "application/toml", "text/markdown", "text/x-markdown", "text/plain", "text/x-log",
    "application/x-sqlite3", "application/vnd.sqlite3",
];

// ------------------------------------------------------------------------ at login

/// Whether NextIDE starts at login.
pub fn autostart_enabled() -> bool {
    #[cfg(windows)]
    {
        registry::get(RUN_KEY, Some("NextIDE")).is_some()
    }
    #[cfg(target_os = "macos")]
    {
        launch_agent().is_some_and(|p| p.exists())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        xdg("XDG_CONFIG_HOME", ".config").is_some_and(|c| c.join("autostart/nextide.desktop").exists())
    }
    #[cfg(not(any(windows, unix)))]
    {
        false
    }
}

/// Starts NextIDE at login (in the background), or no longer.
pub fn set_autostart(enabled: bool, exe: &Path) -> Res<()> {
    #[cfg(windows)]
    {
        if enabled {
            registry::set(RUN_KEY, Some("NextIDE"), &autostart_command(exe))
        } else {
            registry::delete_value(RUN_KEY, "NextIDE");
            Ok(())
        }
    }
    #[cfg(target_os = "macos")]
    {
        let Some(file) = launch_agent() else { return Err("No home folder.".into()) };
        if enabled {
            let plist = format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\"><dict>\n<key>Label</key><string>com.nextide.ide</string>\n<key>ProgramArguments</key><array><string>{}</string><string>--background</string></array>\n<key>RunAtLoad</key><true/>\n</dict></plist>\n",
                exe.display()
            );
            std::fs::create_dir_all(file.parent().unwrap_or(Path::new("."))).map_err(super::err)?;
            std::fs::write(&file, plist).map_err(super::err)
        } else {
            let _ = std::fs::remove_file(file);
            Ok(())
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let Some(config) = xdg("XDG_CONFIG_HOME", ".config") else { return Err("No home folder.".into()) };
        write_autostart(&config, enabled, exe)
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = (enabled, exe);
        Err("Not supported on this system.".into())
    }
}

#[cfg(target_os = "macos")]
fn launch_agent() -> Option<PathBuf> {
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/LaunchAgents/com.nextide.ide.plist"))
}

/// The autostart entry under `config` (`~/.config`).
#[cfg(unix)]
fn write_autostart(config: &Path, enabled: bool, exe: &Path) -> Res<()> {
    let file = config.join("autostart/nextide.desktop");
    if enabled {
        std::fs::create_dir_all(file.parent().unwrap_or(config)).map_err(super::err)?;
        std::fs::write(&file, desktop_entry(exe, true)).map_err(super::err)
    } else {
        let _ = std::fs::remove_file(&file);
        Ok(())
    }
}

// ------------------------------------------------------------------------ open with

/// Offers NextIDE in the system's "Open with" for every type of `EXTENSIONS` (its own file
/// types only; the default application of a type is left as it is).
pub fn register_open_with(exe: &Path) -> Res<()> {
    #[cfg(windows)]
    {
        let command = open_command(exe);
        let icon = format!("\"{}\",0", exe.display());
        registry::set(APPLICATION_KEY, Some("FriendlyAppName"), "NextIDE")?;
        registry::set(&format!(r"{APPLICATION_KEY}\shell\open\command"), None, &command)?;
        registry::set(&format!(r"{APPLICATION_KEY}\DefaultIcon"), None, &icon)?;
        let prog_id = format!(r"Software\Classes\{PROG_ID}");
        registry::set(&prog_id, None, "NextIDE file")?;
        registry::set(&prog_id, Some("FriendlyTypeName"), "NextIDE file")?;
        registry::set(&format!(r"{prog_id}\DefaultIcon"), None, &icon)?;
        registry::set(&format!(r"{prog_id}\shell\open\command"), None, &command)?;
        for extension in EXTENSIONS {
            registry::set(&format!(r"{APPLICATION_KEY}\SupportedTypes"), Some(&format!(".{extension}")), "")?;
            registry::set(&format!(r"Software\Classes\.{extension}\OpenWithProgids"), Some(PROG_ID), "")?;
        }
        refresh_shell();
        Ok(())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let Some(data) = xdg("XDG_DATA_HOME", ".local/share") else { return Err("No home folder.".into()) };
        write_desktop(&data, Some(exe))
    }
    #[cfg(not(any(windows, all(unix, not(target_os = "macos")))))]
    {
        let _ = exe;
        Err("Not supported on this system.".into())
    }
}

/// NextIDE no longer in "Open with".
pub fn unregister_open_with() -> Res<()> {
    #[cfg(windows)]
    {
        registry::delete_tree(APPLICATION_KEY);
        registry::delete_tree(&format!(r"Software\Classes\{PROG_ID}"));
        for extension in EXTENSIONS {
            registry::delete_value(&format!(r"Software\Classes\.{extension}\OpenWithProgids"), PROG_ID);
        }
        refresh_shell();
        Ok(())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let Some(data) = xdg("XDG_DATA_HOME", ".local/share") else { return Ok(()) };
        write_desktop(&data, None)
    }
    #[cfg(not(any(windows, all(unix, not(target_os = "macos")))))]
    {
        Ok(())
    }
}

/// Whether NextIDE is in "Open with", for this executable.
pub fn open_with_registered(exe: &Path) -> bool {
    #[cfg(windows)]
    {
        registry::get(&format!(r"{APPLICATION_KEY}\shell\open\command"), None).is_some_and(|c| c == open_command(exe))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        xdg("XDG_DATA_HOME", ".local/share").and_then(|d| std::fs::read_to_string(d.join("applications/nextide.desktop")).ok()).is_some_and(|t| t == desktop_entry(exe, false))
    }
    #[cfg(not(any(windows, all(unix, not(target_os = "macos")))))]
    {
        let _ = exe;
        false
    }
}

/// The desktop entry under `data` (`~/.local/share`): written for `exe`, or removed.
#[cfg(unix)]
fn write_desktop(data: &Path, exe: Option<&Path>) -> Res<()> {
    let file = data.join("applications/nextide.desktop");
    match exe {
        Some(exe) => {
            std::fs::create_dir_all(file.parent().unwrap_or(data)).map_err(super::err)?;
            std::fs::write(&file, desktop_entry(exe, false)).map_err(super::err)?;
        }
        None => {
            let _ = std::fs::remove_file(&file);
        }
    }
    // The menus read the new entry at once where the tool is installed.
    let _ = std::process::Command::new("update-desktop-database").arg(data.join("applications")).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status();
    Ok(())
}

/// Puts a file in the system's recent documents: on Windows, the "Recent" list of NextIDE's
/// taskbar icon (right click on the pinned icon), for the file types NextIDE is registered for
/// in "Open with". Elsewhere nothing.
pub fn add_to_recent(path: &Path) {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::Shell::{SHARD_PATHW, SHAddToRecentDocs};
        let wide: Vec<u16> = path.as_os_str().to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect();
        // Off the interface's thread: the shell writes a shortcut on disk.
        std::thread::spawn(move || {
            // SAFETY: a valid, nul-terminated path for the duration of the call.
            unsafe { SHAddToRecentDocs(SHARD_PATHW as u32, wide.as_ptr() as *const _) };
        });
    }
    #[cfg(not(windows))]
    let _ = path;
}

/// Whether the system offers this: start at login, "Open with" (Windows and Linux; macOS needs
/// an application bundle for "Open with").
pub fn supports_open_with() -> bool {
    cfg!(any(windows, all(unix, not(target_os = "macos"))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_and_desktop_entries() {
        let exe = Path::new("/opt/NextIDE/NextIDE");
        assert_eq!(open_command(exe), "\"/opt/NextIDE/NextIDE\" \"%1\"");
        assert_eq!(autostart_command(exe), "\"/opt/NextIDE/NextIDE\" --background");
        let entry = desktop_entry(exe, false);
        assert!(entry.contains("Exec=\"/opt/NextIDE/NextIDE\" %F") && entry.contains("MimeType=text/x-csharp;"));
        assert!(desktop_entry(exe, true).contains("--background") && !desktop_entry(exe, true).contains("MimeType"));
        for extension in ["cs", "sln", "slnx", "csproj", "md", "json", "rs", "cpp", "py", "http"] {
            assert!(EXTENSIONS.contains(&extension), "{extension}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn linux_entries_are_written_and_removed() {
        let dir = std::env::temp_dir().join(format!("nextide-system-{}", std::process::id()));
        let exe = Path::new("/opt/NextIDE/NextIDE");
        write_autostart(&dir, true, exe).unwrap();
        assert!(std::fs::read_to_string(dir.join("autostart/nextide.desktop")).unwrap().contains("--background"));
        write_autostart(&dir, false, exe).unwrap();
        assert!(!dir.join("autostart/nextide.desktop").exists());
        write_desktop(&dir, Some(exe)).unwrap();
        assert!(std::fs::read_to_string(dir.join("applications/nextide.desktop")).unwrap().contains("MimeType="));
        write_desktop(&dir, None).unwrap();
        assert!(!dir.join("applications/nextide.desktop").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
