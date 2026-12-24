//! Persistent agent settings and the list of paired phones.
//!
//! Stored as JSON in the OS config dir:
//! * Linux:   ~/.config/remote-work/agent.json
//! * macOS:   ~/Library/Application Support/remote-work/agent.json
//! * Windows: %APPDATA%\remote-work\agent.json
//!
//! Only a SHA-256 hash of each client token is stored, so reading this file
//! does not let someone impersonate a paired phone.

use std::path::PathBuf;

use anyhow::Context;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairedClient {
    pub name: String,
    pub token_sha256: String,
    pub paired_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub device_id: String,
    pub name: String,
    pub port: u16,
    #[serde(default)]
    pub clients: Vec<PairedClient>,
    /// When set, this PIN is used for every pairing instead of a random one.
    #[serde(default)]
    pub fixed_pin: Option<String>,
    /// Port the user opened in the firewall through the app. Needed because
    /// firewall rules (e.g. ufw's) can't be read without root.
    #[serde(default)]
    pub firewall_opened_port: Option<u16>,
    /// Save the phone microphone stream to WAV files (for testing).
    #[serde(default)]
    pub record_mic: bool,
    /// Make the phone microphone an input device of this computer.
    #[serde(default = "default_true")]
    pub virtual_mic: bool,
    /// Reachable from the internet through a tunnel service.
    #[serde(default)]
    pub remote_access: bool,
    #[serde(default)]
    pub tunnel_provider: crate::tunnel::Provider,
    /// `None` = the token saved in ngrok's own settings, if any.
    #[serde(default)]
    pub ngrok_authtoken: Option<String>,
    /// `None` = the fixed domain that comes with the ngrok account.
    #[serde(default)]
    pub ngrok_domain: Option<String>,
    /// Last address the tunnel had. Phones are told this one even while the
    /// tunnel is reconnecting.
    #[serde(default)]
    pub public_host: Option<String>,
    /// Keep working after the window is closed. `None` = ask the next time.
    #[serde(default)]
    pub background: Option<bool>,
    /// Don't let the computer fall asleep while this program runs, not only
    /// while a phone is connected.
    #[serde(default)]
    pub stay_awake: bool,
}

fn default_true() -> bool {
    true
}

impl Config {
    pub fn path() -> anyhow::Result<PathBuf> {
        // Override for development/tests, so they never touch the real settings.
        if let Some(dir) = std::env::var_os("REMOTE_WORK_CONFIG_DIR") {
            return Ok(PathBuf::from(dir).join("agent.json"));
        }
        let dir = dirs::config_dir().context("no config dir on this OS")?.join("remote-work");
        Ok(dir.join("agent.json"))
    }

    pub fn load_or_create() -> anyhow::Result<Self> {
        let path = Self::path()?;
        if let Ok(bytes) = std::fs::read(&path) {
            return serde_json::from_slice(&bytes)
                .with_context(|| format!("corrupt config at {}", path.display()));
        }
        let name = hostname::get()
            .ok()
            .and_then(|h| h.into_string().ok())
            .unwrap_or_else(|| "My Computer".into());
        let cfg = Config {
            device_id: random_hex(8),
            name,
            port: protocol::DEFAULT_PORT,
            clients: Vec::new(),
            fixed_pin: None,
            firewall_opened_port: None,
            record_mic: false,
            virtual_mic: true,
            remote_access: false,
            tunnel_provider: Default::default(),
            ngrok_authtoken: None,
            ngrok_domain: None,
            public_host: None,
            background: None,
            stay_awake: false,
        };
        cfg.save()?;
        Ok(cfg)
    }

    pub fn save(&self) -> anyhow::Result<()> {
        let path = Self::path()?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("json.tmp");
        write_private(&tmp, &serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(&tmp, &path)?;
        Ok(())
    }

    /// Registers a new phone and returns the token it must present next time.
    pub fn add_client(&mut self, name: &str) -> String {
        let token = random_hex(32);
        self.clients.push(PairedClient {
            name: name.chars().take(64).collect(),
            token_sha256: sha256_hex(&token),
            paired_at: now_secs(),
        });
        token
    }

    pub fn find_client(&self, token: &str) -> Option<&PairedClient> {
        let h = sha256_hex(token);
        self.clients.iter().find(|c| constant_time_eq(c.token_sha256.as_bytes(), h.as_bytes()))
    }

    /// Unix seconds.
    pub fn paired_at(&self, token_sha256: &str) -> Option<u64> {
        self.clients.iter().find(|c| c.token_sha256 == token_sha256).map(|c| c.paired_at)
    }

    pub fn is_paired(&self, token_sha256: &str) -> bool {
        self.clients.iter().any(|c| c.token_sha256 == token_sha256)
    }

    /// Internet address to give to phones.
    pub fn internet_host(&self) -> Option<String> {
        self.public_host.clone().filter(|_| self.remote_access)
    }
}

pub fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    rand::fill(&mut buf[..]);
    to_hex(&buf)
}

pub fn sha256_hex(s: &str) -> String {
    to_hex(&Sha256::digest(s.as_bytes()))
}

pub fn to_hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// A secret in a file only this user can read. Programs that show it, like
/// `rw`, were started by the same user.
pub fn local_key() -> anyhow::Result<String> {
    let path = Config::path()?.with_file_name("local.key");
    if let Ok(key) = std::fs::read_to_string(&path)
        && key.len() == 64
    {
        return Ok(key);
    }
    let key = random_hex(32);
    write_private(&path, key.as_bytes())?;
    Ok(key)
}

/// Writes a file only this user can read (the ngrok token, messages).
pub fn write_private(path: &std::path::Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    // A leftover file would keep its old permissions.
    let _ = std::fs::remove_file(path);
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    o.open(path)?.write_all(data)
}
