//! Starting together with the computer, and an entry in the applications menu.

use std::path::{Path, PathBuf};

fn this_program() -> Result<PathBuf, String> {
    std::env::current_exe().map_err(|e| e.to_string())
}

pub fn enabled() -> bool {
    imp::enabled()
}

pub fn set(on: bool) -> Result<(), String> {
    if on { imp::enable(&this_program()?) } else { imp::disable() }
}

#[cfg(not(target_os = "windows"))]
fn save(path: &Path, content: &[u8]) -> Result<(), String> {
    let write = || {
        std::fs::create_dir_all(path.parent().unwrap_or(Path::new(".")))?;
        std::fs::write(path, content)
    };
    write().map_err(|e: std::io::Error| format!("{}: {e}", path.display()))
}

#[cfg(not(target_os = "windows"))]
fn remove(path: &Path) -> Result<(), String> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("{}: {e}", path.display())),
        _ => Ok(()),
    }
}

/// So that the window can be opened again after it was closed. Linux only:
/// elsewhere programs are found without that.
pub fn add_to_menu() {
    #[cfg(target_os = "linux")]
    if std::env::var_os("REMOTE_WORK_CONFIG_DIR").is_none()
        && let Err(e) = this_program().and_then(|p| imp::menu_entry(&p))
    {
        tracing::debug!("no entry in the applications menu: {e}");
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use super::*;

    fn file() -> Option<PathBuf> {
        Some(dirs::config_dir()?.join("autostart/remote-work.desktop"))
    }

    pub fn entry(program: &Path, background: bool) -> String {
        // Inside quotes these characters need a backslash, which itself is
        // written twice in this kind of file.
        let mut quoted = String::new();
        for c in program.display().to_string().chars() {
            match c {
                '"' | '`' | '$' => quoted.extend(['\\', '\\', c]),
                '\\' => quoted.push_str("\\\\\\\\"),
                '%' => quoted.push_str("%%"),
                c => quoted.push(c),
            }
        }
        format!(
            "[Desktop Entry]\nType=Application\nName=Remote Work\nComment=Control this computer from your phone\n\
             Exec=\"{quoted}\"{}\nIcon=remote-work\nTerminal=false\nCategories=Network;RemoteAccess;\n",
            if background { " --background" } else { "" }
        )
    }

    pub fn enabled() -> bool {
        file().is_some_and(|f| f.exists())
    }

    pub fn enable(program: &Path) -> Result<(), String> {
        save(&file().ok_or("no settings folder")?, entry(program, true).as_bytes())
    }

    pub fn disable() -> Result<(), String> {
        file().map_or(Ok(()), |f| remove(&f))
    }

    pub fn menu_entry(program: &Path) -> Result<(), String> {
        let data = dirs::data_dir().ok_or("no data folder")?;
        let path = data.join("applications/remote-work.desktop");
        let content = entry(program, false);
        if std::fs::read_to_string(&path).is_ok_and(|c| c == content) {
            return Ok(());
        }
        save(&data.join("icons/hicolor/192x192/apps/remote-work.png"), crate::ui::ICON)?;
        save(&path, content.as_bytes())
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use super::*;

    fn file() -> Option<PathBuf> {
        Some(dirs::home_dir()?.join("Library/LaunchAgents/com.utanium.remote-work.plist"))
    }

    pub fn enabled() -> bool {
        file().is_some_and(|f| f.exists())
    }

    pub fn enable(program: &Path) -> Result<(), String> {
        let path = program.display().to_string().replace('&', "&amp;").replace('<', "&lt;");
        let plist = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>Label</key><string>com.utanium.remote-work</string>
<key>ProgramArguments</key><array><string>{path}</string><string>--background</string></array>
<key>RunAtLoad</key><true/>
</dict></plist>
"#
        );
        save(&file().ok_or("no home folder")?, plist.as_bytes())
    }

    pub fn disable() -> Result<(), String> {
        file().map_or(Ok(()), |f| remove(&f))
    }
}

#[cfg(windows)]
mod imp {
    use super::*;

    const KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";

    fn reg(args: &[&str]) -> Result<(), String> {
        let mut cmd = std::process::Command::new("reg");
        cmd.args(args);
        crate::installer::hide_console(&mut cmd);
        let out = cmd.output().map_err(|e| e.to_string())?;
        if out.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&out.stderr).trim().to_string()) }
    }

    pub fn enabled() -> bool {
        reg(&["query", KEY, "/v", "Remote Work"]).is_ok()
    }

    pub fn enable(program: &Path) -> Result<(), String> {
        let command = format!("\"{}\" --background", program.display());
        reg(&["add", KEY, "/v", "Remote Work", "/t", "REG_SZ", "/d", &command, "/f"])
    }

    pub fn disable() -> Result<(), String> {
        if enabled() { reg(&["delete", KEY, "/v", "Remote Work", "/f"]) } else { Ok(()) }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn unusual_paths_survive() {
        let e = imp::entry(Path::new("/home/me/my $apps/100%/agent"), true);
        assert!(e.contains("\nExec=\"/home/me/my \\\\$apps/100%%/agent\" --background\n"), "{e}");
    }
}
