//! Advertises the agent on the LAN via mDNS / DNS-SD (Bonjour), so the phone
//! can list nearby computers without typing an IP.

use mdns_sd::{ServiceDaemon, ServiceInfo};

use crate::config::Config;

/// Keep the returned daemon alive for as long as the agent should be visible.
pub fn advertise(cfg: &Config) -> anyhow::Result<ServiceDaemon> {
    let daemon = ServiceDaemon::new()?;
    let host = format!("rw-{}.local.", cfg.device_id);
    // Also publish the IPs in TXT: some phones can't resolve `.local` names.
    let ips = local_ip_address::list_afinet_netifas()
        .map(|ifs| {
            ifs.into_iter()
                .map(|(_, ip)| ip)
                .filter(|ip| ip.is_ipv4() && !ip.is_loopback())
                .map(|ip| ip.to_string())
                .collect::<Vec<_>>()
                .join(",")
        })
        .unwrap_or_default();
    let proto = protocol::PROTOCOL_VERSION.to_string();
    let props = [
        ("id", cfg.device_id.as_str()),
        ("name", cfg.name.as_str()),
        ("os", std::env::consts::OS),
        ("proto", proto.as_str()),
        ("ips", ips.as_str()),
    ];
    let info = ServiceInfo::new(protocol::MDNS_SERVICE, &cfg.name, &host, "", cfg.port, &props[..])?
        .enable_addr_auto();
    daemon.register(info)?;
    Ok(daemon)
}
