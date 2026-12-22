//! Owns the running server and LAN advertisement, and restarts them when the
//! port or the computer name changes.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use mdns_sd::ServiceDaemon;
use tokio::runtime::Runtime;
use tokio::task::JoinHandle;

use crate::diagnostics::Check;
use crate::state::AppState;
use crate::traffic::{Conn, CountingListener};
use crate::tunnel::{Options, Problem, Provider, Tunnel, TunnelStatus};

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
    remote: Mutex<Option<Remote>>,
    remote_status: Arc<Mutex<TunnelStatus>>,
}

/// The internet tunnel and the loopback server behind it.
struct Remote {
    server: JoinHandle<()>,
    _tunnel: Tunnel,
}

impl Drop for Remote {
    fn drop(&mut self) {
        self.server.abort();
    }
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
            remote: Mutex::new(None),
            remote_status: Arc::new(Mutex::new(TunnelStatus::Off)),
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
            .into_make_service_with_connect_info::<Conn>();
        let handle = self.rt.spawn(async move {
            if let Err(e) = axum::serve(CountingListener(listener), app).await {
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

    // ------------------------------------------------------------ remote access

    pub fn remote_status(&self) -> TunnelStatus {
        self.remote_status.lock().unwrap().clone()
    }

    /// Turns access from the internet on or off and remembers the choice.
    pub fn set_remote_access(&self, on: bool) -> anyhow::Result<()> {
        {
            let mut cfg = self.state.config.lock().unwrap();
            cfg.remote_access = on;
            cfg.save()?;
        }
        self.apply_remote_access();
        Ok(())
    }

    pub fn set_tunnel_provider(&self, provider: Provider) -> anyhow::Result<()> {
        {
            let mut cfg = self.state.config.lock().unwrap();
            cfg.tunnel_provider = provider;
            cfg.public_host = None; // the address belongs to the other service
            cfg.save()?;
        }
        self.apply_remote_access();
        Ok(())
    }

    pub fn set_ngrok(&self, authtoken: Option<String>, domain: Option<String>) -> anyhow::Result<()> {
        {
            let mut cfg = self.state.config.lock().unwrap();
            cfg.ngrok_authtoken = authtoken;
            cfg.ngrok_domain = domain;
            cfg.save()?;
        }
        self.apply_remote_access();
        Ok(())
    }

    /// (Re)starts the tunnel to match the settings.
    pub fn apply_remote_access(&self) {
        let mut remote = self.remote.lock().unwrap();
        *remote = None; // stops the old one first: the address can't be used twice
        self.state.internet_host_changed();
        let cfg = self.state.config.lock().unwrap().clone();
        if !cfg.remote_access {
            *self.remote_status.lock().unwrap() = TunnelStatus::Off;
            return;
        }
        *self.remote_status.lock().unwrap() = TunnelStatus::Starting;

        let bound = self.rt.block_on(async {
            let l = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
            let port = l.local_addr()?.port();
            std::io::Result::Ok((l, port))
        });
        let (listener, port) = match bound {
            Ok(b) => b,
            Err(e) => {
                *self.remote_status.lock().unwrap() = TunnelStatus::Failed(Problem::Other(e.to_string()));
                return;
            }
        };
        let app = crate::server::internet_router(self.state.clone()).into_make_service_with_connect_info::<Conn>();
        let server = self.rt.spawn(async move {
            if let Err(e) = axum::serve(CountingListener(listener), app).await {
                tracing::error!("internet server stopped: {e}");
            }
        });

        let (state, status) = (self.state.clone(), self.remote_status.clone());
        let opts = Options {
            provider: cfg.tunnel_provider,
            port,
            authtoken: cfg.ngrok_authtoken,
            domain: cfg.ngrok_domain,
        };
        let tunnel = Tunnel::start(opts, move |s| {
            if let TunnelStatus::Online { host } = &s {
                let mut cfg = state.config.lock().unwrap();
                if cfg.public_host.as_ref() != Some(host) {
                    cfg.public_host = Some(host.clone());
                    if let Err(e) = cfg.save() {
                        tracing::warn!("could not save the internet address: {e}");
                    }
                }
                drop(cfg);
                state.internet_host_changed();
            }
            *status.lock().unwrap() = s;
        });
        *remote = Some(Remote { server, _tunnel: tunnel });
    }

    /// Before the program exits: closes the tunnel and saves the data usage.
    pub fn shutdown(&self) {
        *self.remote.lock().unwrap() = None;
        self.state.save_usage();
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
