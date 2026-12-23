# Telemetry Configuration

Dispenser includes a built-in, high-performance telemetry system powered by [Delta Lake](https://delta.io/). It allows you to automatically collect deployment events, container health status, container network usage, proxy traffic aggregates, application logs/traces, and raw container output, writing them directly to data lakes (S3, GCS, Azure) or local filesystems in Parquet format.

## Overview

The telemetry system runs in a dedicated, isolated thread to ensure that heavy I/O operations never block the main orchestration loop. It provides:

1.  **Deployment Tracking**: Every time a container is created, updated, or restarted, a detailed event is logged.
2.  **Health Monitoring**: Periodically samples the status of all managed containers (CPU, memory, uptime, health checks).
3.  **Container Network Monitoring**: Periodically records cumulative and per-interval network traffic for each container interface.
4.  **Proxy Traffic Monitoring**: Aggregates request/response body bytes and request counts by endpoint and client IP for traffic handled by the reverse proxy.
5.  **Host CPU Monitoring**: Periodically samples CPU metrics of the host machine (usage, load averages, core count).
6.  **Host Memory Monitoring**: Periodically samples memory metrics of the host machine (RAM and swap usage).
7.  **Application Telemetry (OTLP)**: Ingests structured logs and traces from services using standard OpenTelemetry SDKs.
8.  **Container Output**: Captures raw `stdout` and `stderr` streams from all managed containers with sequence-guaranteed ordering.
9.  **Delta Lake Integration**: Writes data using the Delta Lake protocol, enabling ACID transactions, scalable metadata handling, and direct compatibility with tools like Spark, Trino, Athena, and Databricks.

## Configuration

Telemetry is disabled by default. To enable it, add a `[telemetry]` section to your global `dispenser.toml` configuration file.

```toml
# dispenser.toml

[telemetry]
enabled = true

# The base URI for the Delta tables. Sub-tables (deployments, status, logs, traces, container-output, container-network, proxy-traffic) will be created under this directory.
# Supported schemes: file://, s3://, gs://, az://, adls://
base_uri = "s3://my-data-lake/dispenser"

# Optional: How often to sample container status (default: 60 seconds)
status_interval = 60

# Optional: Record per-container network traffic (default: true).
# Network samples reuse status_interval and require one Docker stats call per container.
network_monitoring = true

# Optional: Seconds between proxy traffic aggregate rows (default: 300).
# Must be greater than 0.
proxy_traffic_interval = 300

# Optional: Include the client IP in proxy traffic rows (default: true).
proxy_client_ip = true

# Optional: Opt-in automated maintenance for Delta tables
[telemetry.maintenance]
enabled = true
# How often to run the maintenance process in seconds (default: 3600 / 1 hour)
interval_seconds = 3600
# Retention period for VACUUM. Files older than this will be removed (default: 168 / 7 days)
retention_hours = 168
```

### Supported Storage Backends

Dispenser uses the `deltalake` Rust crate, which supports multiple storage backends natively. The backend is determined by the URI scheme.

#### 1. Local Filesystem (`file://`)
Writes to a local directory. Useful for development or single-node setups where an external agent (like Fluentbit) ships the logs.

```toml
base_uri = "file:///var/log/dispenser"
```

#### 2. AWS S3 (`s3://`)
Writes directly to Amazon S3.

**Authentication:**
Dispenser automatically looks for credentials in the environment:
*   Environment variables: `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`, `AWS_REGION`.
*   IAM Instance Profiles (if running on EC2).
*   IAM Roles for Service Accounts (IRSA) (if running on EKS).

#### 3. Google Cloud Storage (`gs://`)
Writes directly to Google Cloud Storage.

**Authentication:**
*   Environment variable: `GOOGLE_APPLICATION_CREDENTIALS` pointing to your Service Account JSON key file.
*   Workload Identity (if running on GKE/GCE).

#### 4. Azure Blob Storage / Data Lake Gen2 (`az://` or `adls://`)
Writes directly to Azure Storage.

**Authentication:**
Dispenser supports several authentication methods via environment variables:
*   Storage Account Key: `AZURE_STORAGE_ACCOUNT`, `AZURE_STORAGE_KEY`.
*   Service Principal: `AZURE_CLIENT_ID`, `AZURE_CLIENT_SECRET`, `AZURE_TENANT_ID`.
*   Managed Identity (if running on Azure VMs/AKS).

## OpenTelemetry (OTLP) Ingestion

Dispenser acts as a sidecar host for your services. When telemetry is enabled, Dispenser starts an **Ingestion Service** listening on.

*   **Endpoint**: `http://0.0.0.0:4318`
*   **Protocol**: OTLP/HTTP (Protobuf with JSON fallback)

### Automatic Environment Variables

Dispenser automatically injects the following environment variables into all managed containers to simplify instrumentation:

*   `OTEL_EXPORTER_OTLP_ENDPOINT="http://host.docker.internal:4318"`
*   `OTEL_EXPORTER_OTLP_PROTOCOL="http/protobuf"`
*   `OTEL_SERVICE_NAME="{service_name}"` (The name from your `service.toml`)

Standard OTel SDKs will automatically detect these variables and begin shipping logs and traces to Dispenser without further configuration.

## Data Schemas

Dispenser automatically manages several Delta tables. It will create them if they do not exist.

### Deployments Table (`dispenser-deployments`)

Records every lifecycle event that results in a container change (creation, recreation, update).

| Column | Type | Description |
| :--- | :--- | :--- |
| `date` | `DATE` | Partition column. Derived from timestamp. |
| `timestamp` | `TIMESTAMP (UTC)` | Exact time of the event. |
| `service` | `STRING` | Service name defined in `service.toml`. |
| `image` | `STRING` | Image name and tag (e.g., `nginx:latest`). |
| `image_sha` | `STRING` | SHA256 digest of the image. |
| `image_size_mb` | `LONG` | Size of the image in MB. |
| `container_id` | `STRING` | Docker container ID. |
| `container_created_at` | `TIMESTAMP (UTC)` | Creation time reported by Docker. |
| `trigger_type` | `STRING` | Cause of deployment (`startup`, `cron`, `image_update`, `manual_reload`). |
| `dispenser_version` | `STRING` | Version of the Dispenser binary. |
| `restart_policy` | `STRING` | Configured restart policy. |
| `memory_limit` | `STRING` | Configured memory limit. |
| `cpu_limit` | `STRING` | Configured CPU limit. |
| `proxy_enabled` | `BOOLEAN` | Whether the service uses the reverse proxy. |
| `proxy_host` | `STRING` | Hostname configured for the proxy. |
| `port_mappings_count` | `INTEGER` | Number of exposed ports. |
| `volume_count` | `INTEGER` | Number of mounted volumes. |
| `network_count` | `INTEGER` | Number of connected networks. |

### Container Status Table (`dispenser-container-status`)

Records periodic snapshots of the runtime state of containers.

| Column | Type | Description |
| :--- | :--- | :--- |
| `date` | `DATE` | Partition column. Derived from timestamp. |
| `timestamp` | `TIMESTAMP (UTC)` | Exact time of the sample. |
| `service` | `STRING` | Service name. |
| `container_id` | `STRING` | Short container ID. |
| `state` | `STRING` | Execution state (e.g., `running`, `exited`, `dead`). |
| `health_status` | `STRING` | Docker healthcheck status (`healthy`, `unhealthy`, `starting`, `none`). |
| `exit_code` | `INTEGER` | Exit code (only relevant if state is `exited`). |
| `restart_count` | `INTEGER` | Number of times Docker has restarted this container. |
| `uptime_seconds` | `LONG` | Seconds since the container started. |
| `failing_streak` | `INTEGER` | Consecutive healthcheck failures. |
| `last_health_output` | `STRING` | Output of the last failed healthcheck (truncated). |

### Logs Table (`dispenser-logs`)

Stores structured logs emitted by applications via OTel.

| Column | Type | Description |
| :--- | :--- | :--- |
| `date` | `DATE` | Partition column (UTC). |
| `timestamp` | `TIMESTAMP` | Exact time of the log entry. |
| `service` | `STRING` | Service name. |
| `severity` | `STRING` | INFO, WARN, ERROR, etc. |
| `body` | `STRING` | The log message. |
| `trace_id` | `STRING` | Associated trace ID (hex). |
| `span_id` | `STRING` | Associated span ID (hex). |
| `attributes` | `STRING` | JSON string of log attributes. |
| `resource` | `STRING` | JSON string of resource attributes (pod, node, etc). |

### Traces Table (`dispenser-traces`)

Stores distributed tracing spans.

| Column | Type | Description |
| :--- | :--- | :--- |
| `date` | `DATE` | Partition column. |
| `trace_id` | `STRING` | Trace ID (32-char hex). |
| `span_id` | `STRING` | Span ID (16-char hex). |
| `parent_span_id` | `STRING` | Parent Span ID. |
| `name` | `STRING` | Span name (e.g., "GET /api/users"). |
| `kind` | `STRING` | SERVER, CLIENT, PRODUCER, etc. |
| `start_time` | `TIMESTAMP` | Start time. |
| `end_time` | `TIMESTAMP` | End time. |
| `duration_ms` | `LONG` | Calculated duration. |
| `status_code` | `STRING` | OK, ERROR. |
| `status_message` | `STRING` | Error description. |
| `service` | `STRING` | Service name. |
| `attributes` | `STRING` | JSON string of span attributes. |
| `events` | `ARRAY<STRUCT>` | Span events with `timestamp`, `name`, and `attributes`. |

### Container Output Table (`dispenser-container-output`)

Captures raw `stdout` and `stderr` streams.

| Column | Type | Description |
| :--- | :--- | :--- |
| `date` | `DATE` | Partition column. |
| `timestamp` | `TIMESTAMP` | Exact time of the log line. |
| `service` | `STRING` | Service name. |
| `container_id` | `STRING` | Full container ID. |
| `stream` | `STRING` | `stdout` or `stderr`. |
| `message` | `STRING` | The raw log line. |
| `sequence` | `LONG` | Monotonically increasing counter for perfect ordering. |

### Container Network Table (`dispenser-container-network`)

Records network traffic per container interface, sampled at `status_interval`. Docker only exposes cumulative byte counters per interface; this table does **not** contain remote endpoints or IP addresses. Capturing per-destination traffic would require eBPF/conntrack and is intentionally out of scope.

| Column | Type | Description |
| :--- | :--- | :--- |
| `date` | `DATE` | Partition column. Derived from timestamp. |
| `timestamp` | `TIMESTAMP (UTC)` | Exact time of the sample. |
| `hostname` | `STRING` | Hostname of the machine. |
| `service` | `STRING` | Service name. |
| `container_id` | `STRING` | Docker container ID. |
| `interface` | `STRING` | Interface reported by Docker (e.g. `eth0`, `eth1`). Not the Docker network name. |
| `rx_bytes_total` | `LONG` | Cumulative bytes received since the container started. |
| `tx_bytes_total` | `LONG` | Cumulative bytes transmitted since the container started. |
| `rx_bytes` | `LONG` | Bytes received since the previous sample. |
| `tx_bytes` | `LONG` | Bytes transmitted since the previous sample. |
| `interval_seconds` | `LONG` | Seconds covered by the delta. |

The first sample after a container starts reports the full cumulative counters. Counter resets are detected via a changed container start time or decreasing totals; in that case the delta is the new cumulative value.

### Proxy Traffic Table (`dispenser-proxy-traffic`)

Aggregates request and response body bytes for traffic handled by the built-in reverse proxy. Rows are emitted every `proxy_traffic_interval` seconds. Each row represents one `(service, host, endpoint, client_ip)` combination, except the residual `other` row.

The top **100** combinations per service (by total bytes) are kept individually; everything else is aggregated into a single row per service with `is_other = true`. The residual row is omitted when it would be zero. The table is additive: summing every row for a service preserves the real request and byte totals. When querying Delta, the directory is `proxy-traffic`; the SQL examples below assume it is registered as `proxy_traffic`.

Up to **10,000** combinations are tracked in memory per service. New combinations beyond that limit are folded into `other`, and a warning is logged at most once per service per interval.

| Column | Type | Description |
| :--- | :--- | :--- |
| `date` | `DATE` | Partition column. Derived from timestamp. |
| `timestamp` | `TIMESTAMP (UTC)` | Time the aggregate was emitted. |
| `hostname` | `STRING` | Hostname of the machine. |
| `service` | `STRING` | Service name. |
| `host` | `STRING` | Configured proxy host. `NULL` for the `other` row. |
| `endpoint` | `STRING` | Normalized request path. `NULL` for the `other` row. |
| `client_ip` | `STRING` | Client IP. `NULL` when disabled, unavailable, or for the `other` row. |
| `is_other` | `BOOLEAN` | `true` only for the residual aggregate row. |
| `requests` | `LONG` | Completed proxy requests. |
| `request_bytes` | `LONG` | Request body bytes. |
| `response_bytes` | `LONG` | Response body bytes. |
| `interval_seconds` | `LONG` | Seconds covered by the aggregate. |

`request_bytes` and `response_bytes` only count HTTP body bytes: no headers, no TLS, and no proxy-generated responses (ACME, HTTPS redirects, or 502 without a route). Response bytes are measured before downstream compression. A long-lived connection (for example WebSocket) can contribute bytes for several intervals with `requests = 0` until it closes and the request is counted.

Proxy traffic collection is enabled by `network_monitoring`. When `proxy_client_ip = false`, `client_ip` is always `NULL` and traffic is grouped by `(service, host, endpoint)`. Use `is_other` to distinguish that from the residual row.

The client IP can be personal data. When `trust_forwarded_headers` is enabled, `X-Real-IP` and `X-Forwarded-For` are trusted and therefore can be spoofed by clients. Leave `trust_forwarded_headers = false` unless Dispenser sits behind a trusted proxy or load balancer.

Example queries:

```sql
-- Top endpoints for a service (individual rows only, excludes the "other" residual).
SELECT host, endpoint,
       sum(requests) AS requests,
       sum(request_bytes + response_bytes) AS bytes
FROM proxy_traffic
WHERE service = 'my-service' AND is_other = false
GROUP BY host, endpoint
ORDER BY bytes DESC;

-- Top clients for a service (individual rows only).
SELECT client_ip,
       sum(requests) AS requests,
       sum(request_bytes + response_bytes) AS bytes
FROM proxy_traffic
WHERE service = 'my-service' AND is_other = false AND client_ip IS NOT NULL
GROUP BY client_ip
ORDER BY bytes DESC;

-- Percentage of traffic that fell outside the top 100 combinations.
SELECT service,
       sum(CASE WHEN is_other THEN request_bytes + response_bytes ELSE 0 END) * 100.0
         / sum(request_bytes + response_bytes) AS other_percent
FROM proxy_traffic
GROUP BY service;
```

Do not sum this table with `container-network` or `host-network`; they measure different things and will double-count.

### Host CPU Table (`dispenser-host-cpu`)

Records periodic samples of host machine CPU metrics.

| Column | Type | Description |
| :--- | :--- | :--- |
| `date` | `DATE` | Partition column. Derived from timestamp. |
| `timestamp` | `TIMESTAMP (UTC)` | Exact time of the sample. |
| `hostname` | `STRING` | Hostname of the machine. |
| `load_avg_1m` | `DOUBLE` | System load average over 1 minute. |
| `load_avg_5m` | `DOUBLE` | System load average over 5 minutes. |
| `load_avg_15m` | `DOUBLE` | System load average over 15 minutes. |
| `core_count` | `INTEGER` | Number of CPU cores. |

### Host Memory Table (`dispenser-host-memory`)

Records periodic samples of host machine memory metrics.

| Column | Type | Description |
| :--- | :--- | :--- |
| `date` | `DATE` | Partition column. Derived from timestamp. |
| `timestamp` | `TIMESTAMP (UTC)` | Exact time of the sample. |
| `hostname` | `STRING` | Hostname of the machine. |
| `total_memory` | `LONG` | Total RAM in bytes. |
| `used_memory` | `LONG` | Used RAM in bytes. |
| `available_memory` | `LONG` | Available RAM in bytes. |
| `memory_usage_percent` | `DOUBLE` | Memory usage as a percentage. |
| `total_swap` | `LONG` | Total swap space in bytes. |
| `used_swap` | `LONG` | Used swap space in bytes. |
| `swap_usage_percent` | `DOUBLE` | Swap usage as a percentage. |

## Performance Tuning

### Buffering & Latency

Dispenser enforces a time-based flush every **30 seconds** to ensure data is not held in memory indefinitely during periods of low activity.

### Resource Isolation

The telemetry service runs on a dedicated Tokio runtime spawned in a separate OS thread. This design ensures that network latency when talking to S3/GCS or CPU-intensive compression of Parquet files does not impact the responsiveness of the main Dispenser loop or the reverse proxy.

### Background Flushing

Flushed batches are spooled under `.dispenser/telemetry/pending/` and drained by a dedicated worker subprocess that is handed **all pending batches at once, oldest-first**. The worker processes them sequentially, enforcing the `worker_timeout_secs` budget **per batch**. If a batch fails to write, the worker stops and the failed batch — along with any batches after it — is kept on disk and retried on the next flush cycle, preserving the oldest-first ordering. If the queue grows beyond `max_pending_batches` or `max_pending_size_mb`, the oldest batches are evicted first.

## Data Management

### Partitioning & Optimization

*   **Partitioning**: Data is automatically partitioned by `date`. Query engines should always filter by date (e.g., `WHERE date = CURRENT_DATE`) for optimal performance.
*   **Target File Size**: Dispenser aims for **32MB** Parquet files to balance ingestion latency with query efficiency.
*   **Data Skipping**: Key columns like `service` and `container_id` are indexed in Delta Lake stats to allow engines to skip irrelevant files.

### Retention Policies & Automated Maintenance

To prevent indefinite storage growth, Dispenser applies the following default retention policies during table creation:

*   **Log Retention**: 30 days (Deployments), 7 days (Status, Container Network, Proxy Traffic). Delta log history is kept for time-travel queries.
*   **Deleted Files**: 7 days (Deployments), 1 day (Status), 7 days (Container Network, Proxy Traffic).

> **Note:** These settings control how long Delta keeps **unreferenced data files** and transaction log history, not how long rows remain visible. Rows are not automatically deleted by age; retention only allows `VACUUM` to reclaim Parquet files that are no longer referenced after operations such as `OPTIMIZE` or file rewrites. If you need row-level expiry, implement it with `DELETE` followed by `VACUUM` in a separate maintenance job.

**Automated Maintenance (`OPTIMIZE` and `VACUUM`)**
Dispenser includes an opt-in automated maintenance task that runs periodically to keep your Delta tables optimized and to reclaim storage space from old files and improve query performance. 

When `[telemetry.maintenance]` is enabled:
*   **Auto-Compact (`OPTIMIZE`)**: Compiles small Parquet files into larger, more optimal file sizes to improve query performance.
*   **Auto-Vacuum (`VACUUM`)**: Permanently deletes old, unreferenced data files that exceed the `retention_hours` threshold. To prevent data corruption, it is strongly recommended to use at least 168 hours (7 days) for retention.

Maintenance operations run in the background as part of the periodic telemetry flush worker, ensuring they do not block or impact the main Dispenser service orchestration.
