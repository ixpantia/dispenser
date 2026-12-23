use super::client::TelemetryClient;
use super::events::{DispenserEvent, ProxyTrafficEvent};
use log::debug;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::Sender;

/// Number of endpoint/client combinations kept per service and interval.
pub const PROXY_TRAFFIC_TOP_N: usize = 100;

/// Maximum number of in-memory keys tracked per service.
pub const MAX_PROXY_KEYS_PER_SERVICE: usize = 10_000;

#[derive(Debug, Default)]
pub struct ProxyCounters {
    requests: AtomicU64,
    request_bytes: AtomicU64,
    response_bytes: AtomicU64,
}

impl ProxyCounters {
    pub fn add_request(&self) {
        self.requests.fetch_add(1, Ordering::Relaxed);
    }

    pub fn add_request_bytes(&self, bytes: u64) {
        self.request_bytes.fetch_add(bytes, Ordering::Relaxed);
    }

    pub fn add_response_bytes(&self, bytes: u64) {
        self.response_bytes.fetch_add(bytes, Ordering::Relaxed);
    }

    fn is_zero(&self) -> bool {
        self.requests.load(Ordering::Relaxed) == 0
            && self.request_bytes.load(Ordering::Relaxed) == 0
            && self.response_bytes.load(Ordering::Relaxed) == 0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ProxyKey {
    pub host: String,
    pub endpoint: String,
    pub client_ip: Option<String>,
}

#[derive(Debug)]
struct ServiceProxyCounters {
    keys: HashMap<ProxyKey, Arc<ProxyCounters>>,
    other: Arc<ProxyCounters>,
    warned: AtomicBool,
}

impl ServiceProxyCounters {
    fn new() -> Self {
        Self {
            keys: HashMap::new(),
            other: Arc::new(ProxyCounters::default()),
            warned: AtomicBool::new(false),
        }
    }
}

#[derive(Debug, Default)]
pub struct ProxyTrafficState {
    services: HashMap<String, ServiceProxyCounters>,
}

impl ProxyTrafficState {
    pub(crate) fn get_existing(
        &self,
        service: &str,
        key: &ProxyKey,
    ) -> Option<(Arc<ProxyCounters>, bool)> {
        let service_counters = self.services.get(service)?;

        if let Some(counters) = service_counters.keys.get(key) {
            return Some((counters.clone(), false));
        }

        if service_counters.keys.len() >= MAX_PROXY_KEYS_PER_SERVICE {
            let first_warning = !service_counters.warned.swap(true, Ordering::Relaxed);
            return Some((service_counters.other.clone(), first_warning));
        }

        None
    }

    pub(crate) fn get_or_create(
        &mut self,
        service: &str,
        key: ProxyKey,
    ) -> (Arc<ProxyCounters>, bool) {
        let service_counters = self
            .services
            .entry(service.to_string())
            .or_insert_with(ServiceProxyCounters::new);

        if let Some(counters) = service_counters.keys.get(&key) {
            return (counters.clone(), false);
        }

        if service_counters.keys.len() < MAX_PROXY_KEYS_PER_SERVICE {
            let counters = Arc::new(ProxyCounters::default());
            service_counters.keys.insert(key, counters.clone());
            return (counters, false);
        }

        let first_warning = !service_counters.warned.swap(true, Ordering::Relaxed);
        (service_counters.other.clone(), first_warning)
    }

    pub(crate) fn drain(
        &mut self,
        hostname: &str,
        timestamp: i64,
        interval_seconds: i64,
        top_n: usize,
    ) -> Vec<ProxyTrafficEvent> {
        let mut events = Vec::new();

        for (service, service_counters) in self.services.iter_mut() {
            let mut snapshots: Vec<(ProxyKey, Snapshot)> = service_counters
                .keys
                .iter()
                .filter_map(|(key, counters)| {
                    let snapshot = snapshot_and_reset(counters);
                    (!snapshot.is_zero()).then(|| (key.clone(), snapshot))
                })
                .collect();

            let mut other = snapshot_and_reset(&service_counters.other);

            snapshots.sort_by(|(left_key, left), (right_key, right)| {
                right
                    .total_bytes()
                    .cmp(&left.total_bytes())
                    .then_with(|| left_key.cmp(right_key))
            });

            for (index, (key, snapshot)) in snapshots.into_iter().enumerate() {
                if index < top_n {
                    events.push(ProxyTrafficEvent {
                        timestamp,
                        hostname: hostname.to_string(),
                        service: service.clone(),
                        host: Some(key.host),
                        endpoint: Some(key.endpoint),
                        client_ip: key.client_ip,
                        is_other: false,
                        requests: snapshot.requests,
                        request_bytes: snapshot.request_bytes,
                        response_bytes: snapshot.response_bytes,
                        interval_seconds,
                    });
                } else {
                    other.add(&snapshot);
                }
            }

            if !other.is_zero() {
                events.push(ProxyTrafficEvent {
                    timestamp,
                    hostname: hostname.to_string(),
                    service: service.clone(),
                    host: None,
                    endpoint: None,
                    client_ip: None,
                    is_other: true,
                    requests: other.requests,
                    request_bytes: other.request_bytes,
                    response_bytes: other.response_bytes,
                    interval_seconds,
                });
            }

            service_counters
                .keys
                .retain(|_, counters| match Arc::get_mut(counters) {
                    Some(counters) => !counters.is_zero(),
                    None => true,
                });
            service_counters.warned.store(false, Ordering::Relaxed);
        }

        events
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct Snapshot {
    requests: u64,
    request_bytes: u64,
    response_bytes: u64,
}

impl Snapshot {
    fn total_bytes(&self) -> u64 {
        self.request_bytes.saturating_add(self.response_bytes)
    }

    fn is_zero(&self) -> bool {
        self.requests == 0 && self.request_bytes == 0 && self.response_bytes == 0
    }

    fn add(&mut self, other: &Self) {
        self.requests = self.requests.saturating_add(other.requests);
        self.request_bytes = self.request_bytes.saturating_add(other.request_bytes);
        self.response_bytes = self.response_bytes.saturating_add(other.response_bytes);
    }
}

fn snapshot_and_reset(counters: &ProxyCounters) -> Snapshot {
    Snapshot {
        requests: counters.requests.swap(0, Ordering::Relaxed),
        request_bytes: counters.request_bytes.swap(0, Ordering::Relaxed),
        response_bytes: counters.response_bytes.swap(0, Ordering::Relaxed),
    }
}

pub fn spawn_proxy_traffic_reporter(
    tx: Sender<DispenserEvent>,
    client: TelemetryClient,
    interval_seconds: u64,
) {
    if interval_seconds == 0 {
        log::error!("Proxy traffic interval is 0; reporter disabled");
        return;
    }

    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(interval_seconds));
        interval.tick().await;

        let mut last_emission = Instant::now();
        loop {
            interval.tick().await;

            let elapsed_seconds = last_emission.elapsed().as_secs().max(1) as i64;
            last_emission = Instant::now();

            let events = client.drain_proxy_traffic(PROXY_TRAFFIC_TOP_N, elapsed_seconds);
            for event in events {
                if tx
                    .send(DispenserEvent::ProxyTraffic(Box::new(event)))
                    .await
                    .is_err()
                {
                    debug!("Proxy traffic reporter: telemetry channel closed, stopping");
                    return;
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(endpoint: &str, client_ip: Option<&str>) -> ProxyKey {
        ProxyKey {
            host: "example.com".to_string(),
            endpoint: endpoint.to_string(),
            client_ip: client_ip.map(str::to_string),
        }
    }

    fn drain(state: &mut ProxyTrafficState, top_n: usize) -> Vec<ProxyTrafficEvent> {
        state.drain("host", 123, 300, top_n)
    }

    fn totals(events: &[ProxyTrafficEvent]) -> (u64, u64, u64) {
        events
            .iter()
            .fold((0, 0, 0), |(requests, req, resp), event| {
                (
                    requests + event.requests,
                    req + event.request_bytes,
                    resp + event.response_bytes,
                )
            })
    }

    #[test]
    fn top_rows_plus_other_preserve_totals() {
        let mut state = ProxyTrafficState::default();

        for index in 0..150 {
            let (counters, _) =
                state.get_or_create("svc", key(&format!("/api/{index}"), Some("203.0.113.1")));
            counters.add_request();
            counters.add_request_bytes(index + 1);
            counters.add_response_bytes((index + 1) * 2);
        }

        let events = drain(&mut state, 100);

        assert_eq!(events.len(), 101);
        assert_eq!(events.iter().filter(|event| event.is_other).count(), 1);
        assert_eq!(totals(&events), (150, 11325, 22650));
    }

    #[test]
    fn per_service_key_limit_does_not_affect_other_services() {
        let mut state = ProxyTrafficState::default();
        let mut held = Vec::new();

        for index in 0..MAX_PROXY_KEYS_PER_SERVICE {
            let (counters, _) =
                state.get_or_create("full", key(&format!("/api/{index}"), Some("203.0.113.1")));
            counters.add_request_bytes(1);
            held.push(counters);
        }

        let (overflow, warned) = state.get_or_create("full", key("/overflow", None));
        assert!(warned);
        overflow.add_request_bytes(5);

        let (_, second_warning) = state.get_or_create("full", key("/overflow-2", None));
        assert!(!second_warning);

        let (isolated, _) = state.get_or_create("other-service", key("/isolated", None));
        isolated.add_request_bytes(7);

        let events = drain(&mut state, 100);
        let full_events: Vec<_> = events
            .iter()
            .filter(|event| event.service == "full")
            .cloned()
            .collect();
        let isolated_events: Vec<_> = events
            .iter()
            .filter(|event| event.service == "other-service")
            .cloned()
            .collect();

        assert_eq!(
            totals(&full_events),
            (0, MAX_PROXY_KEYS_PER_SERVICE as u64 + 5, 0)
        );
        assert_eq!(isolated_events.len(), 1);
        assert_eq!(isolated_events[0].endpoint.as_deref(), Some("/isolated"));
        assert!(!isolated_events[0].is_other);
        assert_eq!(isolated_events[0].request_bytes, 7);

        let (_, warning_after_reset) = state.get_or_create("full", key("/overflow-3", None));
        assert!(warning_after_reset);
    }

    #[test]
    fn active_request_during_emission_does_not_lose_bytes() {
        let mut state = ProxyTrafficState::default();
        let (counters, _) = state.get_or_create("svc", key("/api", None));
        counters.add_request_bytes(10);

        let first = drain(&mut state, 100);
        assert_eq!(totals(&first), (0, 10, 0));

        counters.add_request_bytes(5);
        let second = drain(&mut state, 100);
        assert_eq!(totals(&second), (0, 5, 0));
    }

    #[tokio::test]
    async fn disabled_client_ip_keeps_client_null() {
        let (tx, _rx) = tokio::sync::mpsc::channel(10);
        let client = TelemetryClient::new(tx, true, false);

        let counters = client
            .proxy_counters(
                "svc".to_string(),
                "example.com".to_string(),
                "/api".to_string(),
                Some("203.0.113.10".to_string()),
            )
            .unwrap();
        counters.add_request_bytes(7);

        let events = client.drain_proxy_traffic(100, 300);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].client_ip, None);
        assert_eq!(events[0].request_bytes, 7);
    }

    #[test]
    fn empty_other_row_is_omitted() {
        let mut state = ProxyTrafficState::default();
        let (counters, _) = state.get_or_create("svc", key("/api", None));
        counters.add_request();

        let events = drain(&mut state, 100);

        assert_eq!(events.len(), 1);
        assert!(!events[0].is_other);
    }
}
