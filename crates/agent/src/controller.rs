//! Owns the running server and LAN advertisement, and restarts them when the
//! port or the computer name changes.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use mdns_sd::ServiceDaemon;
use tokio::runtime::Runtime;
use tokio::task::JoinHandle;

use crate::diagnostics::Check;
use crate::state::AppState;

#[derive(Debug, Clone)]
pub enum ServerStatus {
    Starting,
    Running { port: u16 },
    Failed { port: u16, error: String, in_use: bool },
}

pub struct Controller {
    pub rt: Runtime,
    pub state: Arc<AppState>,
    server: Mutex<Option<JoinHandle<()>>>,
    mdns: Mutex<Option<ServiceDaemon>>,
    status: Mutex<ServerStatus>,
    pub checks: Mutex<Vec<Check>>,
}

impl Controller {
    pub fn new(rt: Runtime, state: Arc<AppState>) -> Arc<Self> {
        Arc::new(Self {
            rt,
            state,
            server: Mutex::new(None),
            mdns: Mutex::new(None),
            status: Mutex::new(ServerStatus::Starting),
            checks: Mutex::new(Vec::new()),
        })
    }

    pub fn status(&self) -> ServerStatus {
        self.status.lock().unwrap().clone()
    }

    pub fn port(&self) -> u16 {
        self.state.config.lock().unwrap().port
    }

    pub fn mdns_running(&self) -> bool {
        self.mdns.lock().unwrap().is_some()
    }

    /// (Re)starts the server on the configured port.
    pub fn start(&self) {
        self.stop_server();
        let port = self.port();
        *self.status.lock().unwrap() = ServerStatus::Starting;

        let bind = self
            .rt
            .block_on(tokio::net::TcpListener::bind(SocketAddr::from(([0, 0, 0, 0], port))));
        let listener = match bind {
            Ok(l) => l,
            Err(e) => {
                tracing::error!("cannot listen on port {port}: {e}");
                *self.status.lock().unwrap() = ServerStatus::Failed {
                    port,
                    in_use: e.kind() == std::io::ErrorKind::AddrInUse,
                    error: e.to_string(),
                };
                self.stop_mdns();
                return;
            }
        };

        let app = crate::server::router(self.state.clone(), port)
            .into_make_service_with_connect_info::<SocketAddr>();
        let handle = self.rt.spawn(async move {
            if let Err(e) = axum::serve(listener, app).await {
                tracing::error!("server stopped: {e}");
            }
        });
        *self.server.lock().unwrap() = Some(handle);
        *self.status.lock().unwrap() = ServerStatus::Running { port };
        tracing::info!("listening on port {port}");
        self.restart_mdns();
    }

    /// Changes the port, saves it and restarts the server.
    pub fn set_port(&self, port: u16) -> anyhow::Result<()> {
        {
            let mut cfg = self.state.config.lock().unwrap();
            cfg.port = port;
            cfg.save()?;
        }
        self.start();
        Ok(())
    }

    pub fn set_name(&self, name: &str) -> anyhow::Result<()> {
        {
            let mut cfg = self.state.config.lock().unwrap();
            cfg.name = name.trim().chars().take(48).collect();
            cfg.save()?;
        }
        if matches!(self.status(), ServerStatus::Running { .. }) {
            self.restart_mdns();
        }
        Ok(())
    }

    /// `None` = random PIN that changes after each pairing.
    pub fn set_fixed_pin(&self, pin: Option<String>) -> anyhow::Result<()> {
        {
            let mut cfg = self.state.config.lock().unwrap();
            cfg.fixed_pin = pin;
            cfg.save()?;
        }
        self.state.regenerate_pin();
        Ok(())
    }

    pub fn forget_client(&self, token_sha256: &str) -> anyhow::Result<()> {
        let mut cfg = self.state.config.lock().unwrap();
        cfg.clients.retain(|c| c.token_sha256 != token_sha256);
        cfg.save()
    }

    pub fn mark_firewall_opened(&self, port: u16) {
        let mut cfg = self.state.config.lock().unwrap();
        cfg.firewall_opened_port = Some(port);
        let _ = cfg.save();
    }

    fn stop_server(&self) {
        if let Some(h) = self.server.lock().unwrap().take() {
            h.abort();
            // Wait until the listener is dropped so the port can be reused.
            let _ = self.rt.block_on(h);
        }
    }

    fn restart_mdns(&self) {
        self.stop_mdns();
        let cfg = self.state.config.lock().unwrap().clone();
        match crate::discovery::advertise(&cfg) {
            Ok(d) => *self.mdns.lock().unwrap() = Some(d),
            Err(e) => tracing::warn!("LAN discovery disabled: {e}"),
        }
    }

    fn stop_mdns(&self) {
        if let Some(d) = self.mdns.lock().unwrap().take() {
            let _ = d.shutdown();
        }
    }
}
