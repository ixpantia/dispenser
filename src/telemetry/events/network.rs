use serde::{Deserialize, Serialize};

/// Per-interface network counters for a container.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContainerNetworkEvent {
    /// Unix timestamp in microseconds (UTC).
    pub timestamp: i64,
    /// Hostname of the machine running dispenser.
    pub hostname: String,
    /// Service name defined in `service.toml`.
    pub service: String,
    /// Docker container ID.
    pub container_id: String,
    /// Interface name reported by Docker (e.g. `eth0`, `eth1`).
    pub interface: String,
    /// Cumulative bytes received since the container started.
    pub rx_bytes_total: u64,
    /// Cumulative bytes transmitted since the container started.
    pub tx_bytes_total: u64,
    /// Bytes received since the previous sample.
    pub rx_bytes: u64,
    /// Bytes transmitted since the previous sample.
    pub tx_bytes: u64,
    /// Seconds covered by the delta.
    pub interval_seconds: i64,
}
