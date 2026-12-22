/// A single network counter observation for one container interface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkCounterSample {
    pub service: String,
    pub container_id: String,
    pub interface: String,
    /// Cumulative bytes received since the container started.
    pub rx_total: u64,
    /// Cumulative bytes transmitted since the container started.
    pub tx_total: u64,
    /// Container start time in microseconds since the Unix epoch.
    pub started_at: i64,
    /// Observation time in microseconds since the Unix epoch.
    pub timestamp: i64,
}

/// The last observed counters for a given `(container_id, interface)` pair.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkCounters {
    /// Service that owns the container. Kept here so counters can be cleared by
    /// service name when a container is removed.
    pub service: String,
    pub rx_total: u64,
    pub tx_total: u64,
    pub started_at: i64,
    pub timestamp: i64,
}

/// Traffic observed between two samples.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NetworkDelta {
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub interval_seconds: i64,
}

fn elapsed_seconds(now: i64, then: i64) -> i64 {
    if then <= 0 {
        return 0;
    }

    ((now - then) / 1_000_000).max(0)
}

/// Computes the traffic delta between a previous counter snapshot and a new
/// observation.
///
/// Docker reports cumulative counters since the container started, so they
/// reset whenever the container restarts. A restart is detected either when
/// `started_at` changes or when the cumulative counters go backwards.
///
/// When there is no previous sample (or the container restarted), the delta is
/// the full cumulative value and the interval is measured from `started_at`.
/// Otherwise the delta is the difference between both observations and the
/// interval is measured from the previous sample.
pub fn compute_network_delta(
    prev: Option<&NetworkCounters>,
    current: &NetworkCounterSample,
) -> (NetworkDelta, NetworkCounters) {
    let restarted = prev.is_some_and(|prev| {
        prev.started_at != current.started_at
            || current.rx_total < prev.rx_total
            || current.tx_total < prev.tx_total
    });

    let delta = match prev {
        Some(prev) if !restarted => NetworkDelta {
            rx_bytes: current.rx_total - prev.rx_total,
            tx_bytes: current.tx_total - prev.tx_total,
            interval_seconds: elapsed_seconds(current.timestamp, prev.timestamp),
        },
        _ => NetworkDelta {
            rx_bytes: current.rx_total,
            tx_bytes: current.tx_total,
            interval_seconds: elapsed_seconds(current.timestamp, current.started_at),
        },
    };

    let counters = NetworkCounters {
        service: current.service.clone(),
        rx_total: current.rx_total,
        tx_total: current.tx_total,
        started_at: current.started_at,
        timestamp: current.timestamp,
    };

    (delta, counters)
}

#[cfg(test)]
mod tests {
    use super::*;

    const START: i64 = 1_000_000_000;
    const T0: i64 = 1_100_000_000;
    const T1: i64 = 1_160_000_000;

    fn sample(
        started_at: i64,
        timestamp: i64,
        rx_total: u64,
        tx_total: u64,
    ) -> NetworkCounterSample {
        NetworkCounterSample {
            service: "svc".to_string(),
            container_id: "abc".to_string(),
            interface: "eth0".to_string(),
            rx_total,
            tx_total,
            started_at,
            timestamp,
        }
    }

    #[test]
    fn first_sample_uses_cumulative() {
        let current = sample(START, T0, 500, 300);

        let (delta, counters) = compute_network_delta(None, &current);

        assert_eq!(delta.rx_bytes, 500);
        assert_eq!(delta.tx_bytes, 300);
        assert_eq!(delta.interval_seconds, 100);
        assert_eq!(counters.rx_total, 500);
        assert_eq!(counters.tx_total, 300);
        assert_eq!(counters.started_at, START);
        assert_eq!(counters.timestamp, T0);
    }

    #[test]
    fn normal_sample_subtracts_previous() {
        let prev = NetworkCounters {
            service: "svc".to_string(),
            rx_total: 500,
            tx_total: 300,
            started_at: START,
            timestamp: T0,
        };
        let current = sample(START, T1, 900, 700);

        let (delta, counters) = compute_network_delta(Some(&prev), &current);

        assert_eq!(delta.rx_bytes, 400);
        assert_eq!(delta.tx_bytes, 400);
        assert_eq!(delta.interval_seconds, 60);
        assert_eq!(counters.rx_total, 900);
        assert_eq!(counters.tx_total, 700);
    }

    #[test]
    fn restart_with_smaller_counters_resets() {
        let prev = NetworkCounters {
            service: "svc".to_string(),
            rx_total: 10_000,
            tx_total: 8_000,
            started_at: START,
            timestamp: T0,
        };
        let restarted_at = T1;
        let current = sample(restarted_at, T1 + 30_000_000, 200, 100);

        let (delta, counters) = compute_network_delta(Some(&prev), &current);

        assert_eq!(delta.rx_bytes, 200);
        assert_eq!(delta.tx_bytes, 100);
        assert_eq!(delta.interval_seconds, 30);
        assert_eq!(counters.started_at, restarted_at);
    }

    #[test]
    fn restart_with_larger_counters_uses_started_at() {
        let prev = NetworkCounters {
            service: "svc".to_string(),
            rx_total: 100,
            tx_total: 50,
            started_at: START,
            timestamp: T0,
        };
        let restarted_at = T1;
        let current = sample(restarted_at, T1 + 45_000_000, 5_000, 4_000);

        let (delta, _) = compute_network_delta(Some(&prev), &current);

        assert_eq!(delta.rx_bytes, 5_000);
        assert_eq!(delta.tx_bytes, 4_000);
        assert_eq!(delta.interval_seconds, 45);
    }

    #[test]
    fn reload_without_double_count() {
        let prev = NetworkCounters {
            service: "svc".to_string(),
            rx_total: 2_000,
            tx_total: 1_000,
            started_at: START,
            timestamp: T0,
        };
        let current = sample(START, T1, 2_500, 1_300);

        let (delta, _) = compute_network_delta(Some(&prev), &current);

        assert_eq!(delta.rx_bytes, 500);
        assert_eq!(delta.tx_bytes, 300);
        assert_eq!(delta.interval_seconds, 60);
    }
}
