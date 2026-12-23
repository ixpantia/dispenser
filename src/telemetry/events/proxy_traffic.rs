use serde::{Deserialize, Serialize};

/// Aggregated proxy traffic for a single endpoint/client combination.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProxyTrafficEvent {
    /// Unix timestamp in microseconds (UTC).
    pub timestamp: i64,
    /// Hostname of the machine running dispenser.
    pub hostname: String,
    /// Service name.
    pub service: String,
    /// Configured proxy host. Null for the "other" row.
    pub host: Option<String>,
    /// Normalized request path. Null for the "other" row.
    pub endpoint: Option<String>,
    /// Client IP address. Null when disabled, unavailable, or for the "other" row.
    pub client_ip: Option<String>,
    /// Whether this row aggregates everything outside the top N.
    pub is_other: bool,
    /// Number of completed requests.
    pub requests: u64,
    /// Request body bytes.
    pub request_bytes: u64,
    /// Response body bytes.
    pub response_bytes: u64,
    /// Seconds covered by this aggregate.
    pub interval_seconds: i64,
}
