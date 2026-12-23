use super::events::{
    ContainerNetworkEvent, ContainerOutputEvent, ContainerStatusEvent, DeploymentEvent,
    DispenserEvent, ProxyTrafficEvent,
};
use super::network::{NetworkCounterSample, NetworkCounters, compute_network_delta};
use super::proxy_traffic::{ProxyCounters, ProxyKey, ProxyTrafficState};
use super::types::{ContainerState, HealthStatus, TriggerType};
use crate::service::instance::ServiceInstance;
use log::{error, warn};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::RwLock;
use std::sync::atomic::{AtomicI64, Ordering};
use tokio::sync::mpsc::Sender;
use tokio::sync::mpsc::error::TrySendError;
use uuid::Uuid;

#[derive(Clone, Debug)]
pub struct TelemetryClient {
    tx: Sender<DispenserEvent>,
    container_output_sequence: Arc<AtomicI64>,
    hostname: String,
    network_enabled: bool,
    network_counters: Arc<Mutex<HashMap<(String, String), NetworkCounters>>>,
    proxy_client_ip: bool,
    proxy_traffic: Arc<RwLock<ProxyTrafficState>>,
}

impl TelemetryClient {
    pub fn new(
        tx: Sender<DispenserEvent>,
        network_monitoring: bool,
        proxy_client_ip: bool,
    ) -> Self {
        Self {
            tx,
            container_output_sequence: Arc::new(AtomicI64::new(0)),
            hostname: sysinfo::System::host_name().unwrap_or_else(|| "unknown".to_string()),
            network_enabled: network_monitoring,
            network_counters: Arc::new(Mutex::new(HashMap::new())),
            proxy_client_ip,
            proxy_traffic: Arc::new(RwLock::new(ProxyTrafficState::default())),
        }
    }

    pub fn wants_network(&self) -> bool {
        self.network_enabled
    }

    pub fn proxy_client_ip_enabled(&self) -> bool {
        self.proxy_client_ip
    }

    pub fn track_deployment(
        &self,
        service: &ServiceInstance,
        container_id: String,
        image_sha: String,
        image_size_mb: i64,
        trigger_type: TriggerType,
        dispenser_version: String,
        container_created_at: i64,
    ) {
        let now = chrono::Utc::now();
        let timestamp = now.timestamp_micros();

        let config = &service.config;
        let svc_entry = &config.service;

        let event = DeploymentEvent {
            event_id: Uuid::now_v7(),
            timestamp,
            service: svc_entry.name.clone(),
            image: svc_entry.image.full_path.clone(),
            image_sha,
            image_size_mb,
            container_id,
            container_created_at,
            trigger_type,
            dispenser_version,
            restart_policy: svc_entry.restart.clone(),
            memory_limit: svc_entry.memory.clone(),
            cpu_limit: svc_entry.cpus.clone(),
            proxy_enabled: config.proxy.is_some(),
            proxy_host: config.proxy.as_ref().map(|p| p.host.clone()),
            port_mappings_count: config.ports.len() as i32,
            volume_count: config.volume.len() as i32,
            network_count: config.network.len() as i32,
        };

        self.send(DispenserEvent::Deployment(Box::new(event)));
    }

    pub fn track_status(
        &self,
        service_name: String,
        container_id: String,
        state: ContainerState,
        health_status: HealthStatus,
        exit_code: Option<i32>,
        restart_count: i32,
        uptime_seconds: i64,
        failing_streak: i32,
        last_health_output: Option<String>,
    ) {
        let now = chrono::Utc::now();
        let timestamp = now.timestamp_micros();

        let event = ContainerStatusEvent {
            event_id: Uuid::now_v7(),
            timestamp,
            service: service_name,
            container_id,
            state,
            health_status,
            exit_code,
            restart_count,
            uptime_seconds,
            failing_streak,
            last_health_output,
        };

        self.send(DispenserEvent::ContainerStatus(Box::new(event)));
    }

    pub fn track_network_sample(
        &self,
        service: String,
        container_id: String,
        interface: String,
        rx_total: u64,
        tx_total: u64,
        started_at: i64,
        timestamp: i64,
    ) {
        if !self.network_enabled {
            return;
        }

        let key = (container_id.clone(), interface.clone());
        let sample = NetworkCounterSample {
            service: service.clone(),
            container_id: container_id.clone(),
            interface: interface.clone(),
            rx_total,
            tx_total,
            started_at,
            timestamp,
        };

        let delta = {
            let mut counters = self
                .network_counters
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let (delta, new_counters) = compute_network_delta(counters.get(&key), &sample);
            counters.insert(key, new_counters);
            delta
        };

        let event = ContainerNetworkEvent {
            timestamp,
            hostname: self.hostname.clone(),
            service,
            container_id,
            interface,
            rx_bytes_total: rx_total,
            tx_bytes_total: tx_total,
            rx_bytes: delta.rx_bytes,
            tx_bytes: delta.tx_bytes,
            interval_seconds: delta.interval_seconds,
        };

        self.send(DispenserEvent::ContainerNetwork(Box::new(event)));
    }

    /// Removes the cached counters for every interface of a service's container.
    /// Called when a container is removed so stale entries do not accumulate.
    pub fn clear_network_counters(&self, service: &str) {
        if !self.network_enabled {
            return;
        }

        let mut counters = self
            .network_counters
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        counters.retain(|_, counters| counters.service != service);
    }

    pub fn proxy_counters(
        &self,
        service: String,
        host: String,
        endpoint: String,
        client_ip: Option<String>,
    ) -> Option<Arc<ProxyCounters>> {
        if !self.network_enabled {
            return None;
        }

        let client_ip = self.proxy_client_ip.then_some(client_ip).flatten();
        let key = ProxyKey {
            host,
            endpoint,
            client_ip,
        };

        let existing = {
            let state = self.proxy_traffic.read().unwrap_or_else(|e| e.into_inner());
            state.get_existing(&service, &key)
        };

        let (counters, first_warning) = match existing {
            Some(result) => result,
            None => {
                let mut state = self
                    .proxy_traffic
                    .write()
                    .unwrap_or_else(|e| e.into_inner());
                state.get_or_create(&service, key)
            }
        };

        if first_warning {
            warn!(
                "Proxy traffic key limit reached for service '{}'; new keys will be aggregated as other",
                service
            );
        }

        Some(counters)
    }

    pub fn drain_proxy_traffic(
        &self,
        top_n: usize,
        interval_seconds: i64,
    ) -> Vec<ProxyTrafficEvent> {
        if !self.network_enabled {
            return Vec::new();
        }

        let timestamp = chrono::Utc::now().timestamp_micros();
        let mut state = self
            .proxy_traffic
            .write()
            .unwrap_or_else(|e| e.into_inner());
        state.drain(&self.hostname, timestamp, interval_seconds, top_n)
    }

    pub fn track_container_output(
        &self,
        timestamp: chrono::DateTime<chrono::Utc>,
        service_name: String,
        container_id: String,
        stream: String,
        message: String,
    ) {
        let timestamp = timestamp.timestamp_micros();

        let sequence = self
            .container_output_sequence
            .fetch_add(1, Ordering::SeqCst);

        let event = ContainerOutputEvent {
            timestamp,
            service: service_name,
            container_id,
            stream,
            message,
            sequence,
        };

        self.send(DispenserEvent::ContainerOutput(event));
    }

    fn send(&self, event: DispenserEvent) {
        // Use try_send to avoid blocking the main loop.
        // If the channel is full, we drop the event and log an error.
        if let Err(e) = self.tx.try_send(event) {
            match e {
                TrySendError::Full(_) => {
                    error!("Failed to send telemetry event (channel full)");
                }
                TrySendError::Closed(_) => {
                    error!("Failed to send telemetry event (channel closed)");
                }
            }
        }
    }
}
