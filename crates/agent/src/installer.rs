//! Installs what the agent needs, so users never have to open a terminal:
//!
//! * the tunnel programs (ngrok, cloudflared), downloaded from their makers'
//!   own servers into a folder of this app. No admin rights needed.
//! * the `rw` command, made available in every terminal.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use crate::tunnel::Provider;

/// Largest program accepted (cloudflared is about 40 MB).
const MAX_SIZE: u64 = 200_000_000;

/// Where downloaded programs are kept.
pub fn bin_dir() -> Option<PathBuf> {
    // Development and tests keep everything in one folder.
    if let Some(dir) = std::env::var_os("REMOTE_WORK_CONFIG_DIR") {
        return Some(PathBuf::from(dir).join("bin"));
    }
    Some(dirs::data_local_dir()?.join("remote-work").join("bin"))
}

pub fn exe_name(name: &str) -> String {
    format!("{name}{}", std::env::consts::EXE_SUFFIX)
}

/// The official download for this system, or `None` if there is none.
fn download_url(provider: Provider, os: &str, arch: &str) -> Option<String> {
    let arch = match arch {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        _ => return None,
    };
    let os = match os {
        "macos" => "darwin",
        "linux" | "windows" => os,
        _ => return None,
    };
    Some(match provider {
        Provider::Ngrok => {
            let ext = if os == "linux" { "tgz" } else { "zip" };
            format!("https://bin.ngrok.com/c/bNyj1mQVY4c/ngrok-v3-stable-{os}-{arch}.{ext}")
        }
        Provider::Cloudflare => {
            // There is no Windows build for ARM; the usual one runs there too.
            let (arch, ext) = match os {
                "darwin" => (arch, ".tgz"),
                "windows" => ("amd64", ".exe"),
                _ => (arch, ""),
            };
            format!("https://github.com/cloudflare/cloudflared/releases/latest/download/cloudflared-{os}-{arch}{ext}")
        }
    })
}

/// Downloads a tunnel program and puts it in `bin_dir`. `progress` gets the
/// percentage and returns false to cancel.
pub fn install(provider: Provider, progress: impl FnMut(u8) -> bool) -> Result<PathBuf, String> {
    let url = download_url(provider, std::env::consts::OS, std::env::consts::ARCH)
        .ok_or("There is no download for this kind of computer.")?;
    let dir = bin_dir().ok_or("This system has no folder for programs.")?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("Could not create {}: {e}", dir.display()))?;
    tracing::info!("downloading {url}");
    let data = download(&url, progress)?;

    let name = exe_name(provider.name());
    let program = unpack(&url, data, &name)?;
    let (part, target) = (dir.join(format!("new-{name}")), dir.join(&name));
    write_program(&part, &program).map_err(|e| format!("Could not save {}: {e}", part.display()))?;
    // A broken download, or one the antivirus blocks, must not replace anything.
    if let Err(e) = check_runs(&part) {
        let _ = std::fs::remove_file(&part);
        return Err(e);
    }
    std::fs::rename(&part, &target).map_err(|e| format!("Could not save {}: {e}", target.display()))?;
    tracing::info!("installed {}", target.display());
    Ok(target)
}

/// For requests to the internet.
pub fn web_client(patience: Duration) -> ureq::Agent {
    // Post-quantum key exchange would need a C toolchain with CMake to build, and
    // nothing secret is sent. Fails if it is already set, which is fine.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    ureq::Agent::config_builder()
        .https_only(true)
        .timeout_connect(Some(patience / 2))
        .timeout_recv_response(Some(patience))
        .timeout_per_read(Some(patience))
        .build()
        .into()
}

fn download(url: &str, mut progress: impl FnMut(u8) -> bool) -> Result<Vec<u8>, String> {
    let agent = web_client(Duration::from_secs(30));
    let failed = |e: String| format!("The download did not work: {e}");
    let mut res = agent.get(url).call().map_err(|e| failed(e.to_string()))?;
    let total = res.body().content_length();
    let mut body = res.body_mut().with_config().limit(MAX_SIZE).reader();
    let mut data = Vec::new();
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        let n = body.read(&mut chunk).map_err(|e| failed(e.to_string()))?;
        if n == 0 {
            break;
        }
        data.extend_from_slice(&chunk[..n]);
        let percent = total.map_or(0, |t| (data.len() as u64 * 100 / t.max(1)).min(100) as u8);
        if !progress(percent) {
            return Err("Cancelled.".into());
        }
    }
    if total.is_some_and(|t| t != data.len() as u64) {
        return Err(failed("the connection was lost".into()));
    }
    Ok(data)
}

/// Takes the program out of the downloaded archive.
fn unpack(url: &str, data: Vec<u8>, name: &str) -> Result<Vec<u8>, String> {
    let broken = |e: String| format!("The downloaded file is damaged: {e}");
    let mut program = Vec::new();
    if url.ends_with(".tgz") {
        let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(&data[..]));
        for entry in archive.entries().map_err(|e| broken(e.to_string()))? {
            let entry = entry.map_err(|e| broken(e.to_string()))?;
            if entry.path().is_ok_and(|p| p.file_name().is_some_and(|f| f == name)) {
                entry.take(MAX_SIZE).read_to_end(&mut program).map_err(|e| broken(e.to_string()))?;
                return Ok(program);
            }
        }
        return Err(broken(format!("{name} is missing")));
    }
    if url.ends_with(".zip") {
        let mut archive = zip::ZipArchive::new(std::io::Cursor::new(&data)).map_err(|e| broken(e.to_string()))?;
        let file = archive.by_name(name).map_err(|e| broken(e.to_string()))?;
        file.take(MAX_SIZE).read_to_end(&mut program).map_err(|e| broken(e.to_string()))?;
        return Ok(program);
    }
    Ok(data)
}

fn write_program(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let _ = std::fs::remove_file(path);
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o755);
    }
    let mut f = o.open(path)?;
    f.write_all(data)?;
    f.sync_all()
}

fn check_runs(exe: &Path) -> Result<(), String> {
    let mut cmd = Command::new(exe);
    cmd.arg("--version");
    hide_console(&mut cmd);
    match cmd.output() {
        Ok(o) if o.status.success() => Ok(()),
        Ok(o) => Err(format!("The downloaded program does not work ({}).", o.status)),
        Err(e) => Err(format!("This computer refused to run the downloaded program: {e}. An antivirus may have blocked it.")),
    }
}

/// No black window flashing up on Windows.
pub fn hide_console(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = cmd;
}

// ---------------------------------------------------------------- the `rw` command

#[derive(Debug, PartialEq, Eq)]
pub enum RwState {
    /// Typing `rw` works.
    Ready,
    /// Installed, but terminals opened before that don't know it yet.
    NewTerminals,
    Missing,
    /// This build has no `rw` next to it.
    NotShipped,
}

pub fn shipped_rw() -> Option<PathBuf> {
    let p = std::env::current_exe().ok()?.with_file_name(exe_name("rw"));
    p.is_file().then_some(p)
}

fn in_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|d| d.join(name)).find(|p| p.is_file())
}

pub fn rw_state() -> RwState {
    if in_path(&exe_name("rw")).is_some() {
        return RwState::Ready;
    }
    match shipped_rw() {
        None => RwState::NotShipped,
        Some(rw) if rw_link::installed(&rw) => RwState::NewTerminals,
        Some(_) => RwState::Missing,
    }
}

/// Makes `rw` available in terminals. May show the system's password prompt
/// when `may_ask` is set; fails instead when it isn't.
pub fn install_rw(may_ask: bool) -> Result<(), String> {
    let rw = shipped_rw().ok_or("The rw program is missing next to this one.")?;
    rw_link::install(&rw, may_ask)
}

/// At startup: does it silently where that needs no password.
pub fn install_rw_quietly() {
    if std::env::var_os("REMOTE_WORK_CONFIG_DIR").is_some() || rw_state() != RwState::Missing {
        return;
    }
    match install_rw(false) {
        Ok(()) => tracing::info!("the rw command is now available in new terminals"),
        Err(e) => tracing::debug!("rw is not in PATH: {e}"),
    }
}

#[cfg(target_os = "linux")]
mod rw_link {
    use super::*;

    /// In PATH on most distributions (some only add it once it exists).
    fn link() -> Option<PathBuf> {
        Some(dirs::home_dir()?.join(".local/bin/rw"))
    }

    pub fn installed(rw: &Path) -> bool {
        link().is_some_and(|l| std::fs::read_link(l).is_ok_and(|t| t == rw))
    }

    pub fn install(rw: &Path, _may_ask: bool) -> Result<(), String> {
        let link = link().ok_or("no home folder")?;
        replace_link(rw, &link)
    }
}

#[cfg(target_os = "macos")]
mod rw_link {
    use super::*;

    const LINK: &str = "/usr/local/bin/rw";

    pub fn installed(rw: &Path) -> bool {
        std::fs::read_link(LINK).is_ok_and(|t| t == rw)
    }

    pub fn install(rw: &Path, may_ask: bool) -> Result<(), String> {
        let result = replace_link(rw, Path::new(LINK));
        if result.is_ok() || !may_ask {
            return result;
        }
        if Path::new(LINK).symlink_metadata().is_ok_and(|m| !m.is_symlink()) {
            return result; // someone else's program
        }
        let rw = rw.display().to_string().replace('\'', "'\\''");
        crate::firewall::run_as_admin(&format!("mkdir -p /usr/local/bin && ln -sfn '{rw}' {LINK}"))
    }
}

#[cfg(unix)]
fn replace_link(target: &Path, link: &Path) -> Result<(), String> {
    match link.symlink_metadata() {
        // An older link of ours, e.g. from before the program was moved.
        Ok(m) if m.is_symlink() => std::fs::remove_file(link).map_err(|e| e.to_string())?,
        Ok(_) => return Err(format!("{} belongs to another program.", link.display())),
        Err(_) => {}
    }
    if let Some(dir) = link.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    std::os::unix::fs::symlink(target, link).map_err(|e| format!("Could not create {}: {e}", link.display()))
}

#[cfg(windows)]
mod rw_link {
    use super::*;

    fn powershell(script: &str) -> Result<String, String> {
        let mut cmd = Command::new("powershell");
        cmd.args(["-NoProfile", "-NonInteractive", "-Command", script]);
        hide_console(&mut cmd);
        let out = cmd.output().map_err(|e| e.to_string())?;
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    fn folder(rw: &Path) -> String {
        rw.parent().unwrap_or(rw).display().to_string().replace('\'', "''")
    }

    pub fn installed(rw: &Path) -> bool {
        let q = format!("([Environment]::GetEnvironmentVariable('Path','User') -split ';') -contains '{}'", folder(rw));
        powershell(&q).is_ok_and(|o| o.eq_ignore_ascii_case("true"))
    }

    /// Adds this program's folder to the user's own PATH; no admin rights needed.
    pub fn install(rw: &Path, _may_ask: bool) -> Result<(), String> {
        let script = format!(
            "$p = [Environment]::GetEnvironmentVariable('Path','User'); \
             [Environment]::SetEnvironmentVariable('Path', (($p, '{}') -ne '' -join ';'), 'User')",
            folder(rw)
        );
        powershell(&script).map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_supported_system_has_a_download() {
        for os in ["linux", "windows", "macos"] {
            for arch in ["x86_64", "aarch64"] {
                for p in [Provider::Ngrok, Provider::Cloudflare] {
                    let url = download_url(p, os, arch).unwrap();
                    assert!(url.starts_with("https://") && !url.contains("macos"), "{url}");
                }
            }
        }
        assert_eq!(download_url(Provider::Ngrok, "linux", "riscv64"), None);
    }

    #[test]
    fn unpacks_archives() {
        let mut tgz = tar::Builder::new(flate2::write::GzEncoder::new(Vec::new(), Default::default()));
        for (name, data) in [("README", &b"no"[..]), ("ngrok", b"program")] {
            let mut h = tar::Header::new_gnu();
            h.set_size(data.len() as u64);
            tgz.append_data(&mut h, name, data).unwrap();
        }
        let tgz = tgz.into_inner().unwrap().finish().unwrap();
        assert_eq!(unpack("https://x/a.tgz", tgz.clone(), "ngrok").unwrap(), b"program");
        assert!(unpack("https://x/a.tgz", tgz.clone(), "other").is_err());
        assert!(unpack("https://x/a.tgz", tgz[..tgz.len() / 2].to_vec(), "ngrok").is_err(), "cut off");

        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        zip.start_file("ngrok.exe", zip::write::SimpleFileOptions::default()).unwrap();
        zip.write_all(b"program").unwrap();
        let zip = zip.finish().unwrap().into_inner();
        assert_eq!(unpack("https://x/a.zip", zip, "ngrok.exe").unwrap(), b"program");
        assert_eq!(unpack("https://x/a.exe", b"program".to_vec(), "a.exe").unwrap(), b"program");
    }

    #[cfg(unix)]
    #[test]
    fn links_never_replace_a_real_file() {
        let dir = std::env::temp_dir().join(format!("rw-link-{}", std::process::id()));
        let (link, target) = (dir.join("bin/rw"), dir.join("app/rw"));
        replace_link(&target, &link).unwrap();
        replace_link(&dir.join("moved/rw"), &link).unwrap();
        assert_eq!(std::fs::read_link(&link).unwrap(), dir.join("moved/rw"));
        std::fs::remove_file(&link).unwrap();
        std::fs::write(&link, "something else").unwrap();
        assert!(replace_link(&target, &link).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
