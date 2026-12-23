use std::net::{Ipv4Addr, SocketAddrV4};
use std::{collections::HashMap, path::PathBuf, sync::Arc, time::Duration};

use bollard::container::LogOutput;
use bollard::models::{
    ContainerCreateBody, EndpointIpamConfig, EndpointSettings, HealthStatusEnum, HostConfig,
    NetworkConnectRequest, NetworkingConfig, PortBinding, RestartPolicy, RestartPolicyNameEnum,
};
use bollard::query_parameters::{
    CreateContainerOptions, CreateContainerOptionsBuilder, CreateImageOptions,
    CreateImageOptionsBuilder, InspectContainerOptions, InspectContainerOptionsBuilder,
    LogsOptions, RemoveContainerOptions, RemoveContainerOptionsBuilder, StartContainerOptions,
    StartContainerOptionsBuilder, StatsOptionsBuilder, StopContainerOptions,
    StopContainerOptionsBuilder,
};
use futures_util::StreamExt;

use crate::service::cron_watcher::CronWatcher;
use crate::service::file::ProxySettings;
use crate::service::vars::ServiceConfigError;
use crate::service::{
    docker::get_docker,
    file::{
        DependsOnCondition, DispenserConfig, ExtraHostEntry, Initialize, Network, PortEntry,
        PullOptions, Restart, ServiceEntry, VolumeEntry,
    },
    manifest::{ImageWatcher, ImageWatcherStatus},
    network::DEFAULT_NETWORK_NAME,
};
use crate::telemetry::types::{ContainerState, HealthStatus as TelemetryHealthStatus, TriggerType};

const NETWORK_SAMPLE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, PartialEq, Eq)]
pub struct ServiceInstanceConfig {
    pub dir: PathBuf,
    pub service: ServiceEntry,
    pub ports: Vec<PortEntry>,
    pub volume: Vec<VolumeEntry>,
    pub env: HashMap<String, String>,
    pub network: Vec<Network>,
    pub dispenser: DispenserConfig,
    pub depends_on: HashMap<String, DependsOnCondition>,
    pub proxy: Option<ProxySettings>,
    /// The static IP address assigned to this service on the dispenser network.
    /// This is managed by dispenser's IPAM to ensure stability across restarts.
    pub assigned_ip: Ipv4Addr,
    pub extra_hosts: Vec<ExtraHostEntry>,
}

#[derive(Debug)]
pub struct ServiceInstance {
    pub config: Arc<ServiceInstanceConfig>,
    pub cron_watcher: Option<CronWatcher>,
    pub image_watcher: Option<ImageWatcher>,
    pub telemetry: Option<crate::telemetry::TelemetryClient>,
    pub last_log_capture: std::sync::atomic::AtomicI64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HealthStatus {
    Starting,
    Healthy,
    Unhealthy,
    None,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContainerStatus {
    Running { health: HealthStatus },
    Exited(i32),
    NotFound,
}

/// This function queries the status of a container using bollard
/// Returns whether it's up, exited successfully (0 exit status), or failed
async fn get_container_status(container_name: &str) -> Result<ContainerStatus, ServiceConfigError> {
    let docker = get_docker();

    let options: InspectContainerOptions = InspectContainerOptionsBuilder::new().build();

    match docker
        .inspect_container(container_name, Some(options))
        .await
    {
        Ok(info) => {
            if let Some(state) = info.state {
                if state.running.unwrap_or(false) {
                    let health = match state.health.and_then(|h| h.status) {
                        Some(HealthStatusEnum::HEALTHY) => HealthStatus::Healthy,
                        Some(HealthStatusEnum::UNHEALTHY) => HealthStatus::Unhealthy,
                        Some(HealthStatusEnum::STARTING) => HealthStatus::Starting,
                        _ => HealthStatus::None,
                    };
                    return Ok(ContainerStatus::Running { health });
                }
                let exit_code = state.exit_code.unwrap_or(-1) as i32;
                return Ok(ContainerStatus::Exited(exit_code));
            }
            Ok(ContainerStatus::NotFound)
        }
        Err(bollard::errors::Error::DockerResponseServerError {
            status_code: 404, ..
        }) => Ok(ContainerStatus::NotFound),
        Err(e) => Err(ServiceConfigError::DockerApi(e)),
    }
}

impl ServiceInstance {
    pub async fn run_container(&self, trigger_type: TriggerType) -> Result<(), ServiceConfigError> {
        let mut depends_on_conditions = Vec::with_capacity(self.config.depends_on.len());
        loop {
            for (container, condition) in &self.config.depends_on {
                let status = match get_container_status(container).await {
                    Ok(status) => match condition {
                        DependsOnCondition::Started => {
                            matches!(status, ContainerStatus::Running { .. })
                        }
                        DependsOnCondition::Completed => {
                            matches!(status, ContainerStatus::Exited(0))
                        }
                        DependsOnCondition::Healthy => match status {
                            ContainerStatus::Running { health } => {
                                matches!(health, HealthStatus::Healthy | HealthStatus::None)
                            }
                            _ => false,
                        },
                    },
                    Err(_) => false,
                };
                if !status {
                    log::info!(
                        "Service {} is waiting for {} ({:?})",
                        self.config.service.name,
                        container,
                        condition
                    );
                }
                depends_on_conditions.push(status)
            }
            if depends_on_conditions.iter().all(|&c| c) {
                break;
            }
            depends_on_conditions.clear();
            tokio::time::sleep(Duration::from_secs(1)).await;
        }

        if self.config.dispenser.pull == PullOptions::Always
            || self.container_does_not_exist().await
        {
            self.recreate_container(trigger_type).await?;
        }

        let docker = get_docker();

        let options: StartContainerOptions = StartContainerOptionsBuilder::new().build();

        docker
            .start_container(&self.config.service.name, Some(options))
            .await
            .inspect_err(|e| {
                log::error!(
                    "Failed to start container {}: {}",
                    self.config.service.name,
                    e
                );
            })?;

        log::info!(
            "Container {} started successfully",
            self.config.service.name
        );

        Ok(())
    }

    /// Get the socket address for this service if proxy is configured.
    /// The address is computed directly from the static IP and service port.
    async fn log_container_output(&self) {
        let telemetry = match &self.telemetry {
            Some(t) => t.clone(),
            None => return,
        };

        let since_timestamp = self
            .last_log_capture
            .load(std::sync::atomic::Ordering::SeqCst);

        // We remove 1 since we want to get all the logs
        let current_timestamp = chrono::Utc::now().timestamp() - 1;

        let container_name = self.config.service.name.clone();
        let service_name = self.config.service.name.clone();
        let docker = get_docker();

        let options = Some(LogsOptions {
            follow: false,
            stdout: true,
            stderr: true,
            tail: "all".to_string(),
            since: since_timestamp as i32,
            until: current_timestamp as i32,
            timestamps: true,
            ..Default::default()
        });

        let mut stream = docker.logs(&container_name, options);

        let mut any_success = false;

        while let Some(log_result) = stream.next().await {
            match log_result {
                Ok(output) => {
                    any_success = true;
                    let (stream, message) = match output {
                        LogOutput::StdOut { message } => ("stdout", message),
                        LogOutput::StdErr { message } => ("stderr", message),
                        _ => continue,
                    };

                    let text = String::from_utf8_lossy(&message).to_string();
                    for line in text.lines() {
                        if line.is_empty() {
                            continue;
                        }

                        // Cap log messages to 4KB to prevent memory exhaustion
                        let truncated_line = if line.len() > 4096 {
                            let mut end = 4096;
                            while !line.is_char_boundary(end) {
                                end -= 1;
                            }
                            format!("{}...[TRUNCATED]", &line[..end])
                        } else {
                            line.to_string()
                        };

                        // Parse the timestamp. Since timestamp = true
                        // it is the prefix of the line
                        // 2026-05-04T21:11:51.115508805Z <What ever text>
                        let (timestamp_str, message) = truncated_line
                            .split_once(' ')
                            .unwrap_or(("", &truncated_line));
                        let timestamp =
                            if let Ok(ts) = chrono::DateTime::parse_from_rfc3339(timestamp_str) {
                                ts.with_timezone(&chrono::Utc)
                            } else {
                                log::error!("Unable to parse timestamp from Docker logs.");
                                chrono::Utc::now()
                            };

                        telemetry.track_container_output(
                            timestamp,
                            service_name.clone(),
                            container_name.clone(),
                            stream.to_string(),
                            message.to_string(),
                        );
                    }
                }
                Err(e) => {
                    log::debug!("Error reading logs for {}: {}", container_name, e);
                    break;
                }
            }
        }

        if any_success {
            self.last_log_capture
                .store(current_timestamp, std::sync::atomic::Ordering::SeqCst);
        }
    }

    pub fn get_socket_addr(&self) -> Option<SocketAddrV4> {
        self.config.proxy.as_ref().map(|proxy_settings| {
            SocketAddrV4::new(self.config.assigned_ip, proxy_settings.service_port)
        })
    }

    pub async fn pull_image(&self) -> Result<(), ServiceConfigError> {
        use bollard::errors::Error;
        match self.pull_image_internal().await {
            Err(ServiceConfigError::DockerApi(Error::DockerStreamError { error }))
                if error.contains("AlreadyExists") =>
            {
                log::warn!(
                    "Snapshot already exists error for {}, attempting recovery...",
                    self.config.service.image.full_path
                );

                // Check if the image already exists locally
                if self.image_exists_locally().await {
                    log::info!(
                        "Image {} already exists locally, continuing...",
                        self.config.service.image.full_path
                    );
                    return Ok(());
                }

                // Image doesn't exist locally, try to remove old image and retry once
                log::info!(
                    "Attempting to remove and re-pull image {}",
                    self.config.service.image.full_path
                );
                let _ = self.remove_image().await;

                // Retry the pull once
                self.pull_image_internal().await
            }
            Err(e) => Err(e),
            Ok(_) => Ok(()),
        }
    }

    /// Internal pull implementation without the AlreadyExists retry logic
    async fn pull_image_internal(&self) -> Result<(), ServiceConfigError> {
        let docker = get_docker();

        let credentials =
            crate::service::docker::get_credentials(&self.config.service.image.registry).await;

        let options: CreateImageOptions = CreateImageOptionsBuilder::new()
            .from_image(&self.config.service.image.full_path)
            .tag(&self.config.service.image.tag)
            .build();

        let mut stream = docker.create_image(Some(options), None, credentials);

        while let Some(result) = stream.next().await {
            match result {
                Ok(info) => {
                    if let Some(status) = info.status {
                        log::debug!("Pull status: {}", status);
                    }
                }
                Err(e) => {
                    log::error!(
                        "Failed to pull image {}: {}",
                        self.config.service.image.full_path,
                        e
                    );
                    return Err(ServiceConfigError::DockerApi(e));
                }
            }
        }

        log::info!(
            "Image {} pulled successfully",
            self.config.service.image.full_path
        );
        Ok(())
    }

    /// Check if the configured image already exists locally
    async fn image_exists_locally(&self) -> bool {
        let docker = get_docker();
        let image_ref = format!(
            "{}:{}",
            self.config.service.image.full_path, self.config.service.image.tag
        );

        match docker.inspect_image(&image_ref).await {
            Ok(_) => true,
            Err(_) => false,
        }
    }

    /// Remove the configured image from local storage
    async fn remove_image(&self) -> Result<(), ServiceConfigError> {
        let docker = get_docker();
        let image_ref = format!(
            "{}:{}",
            self.config.service.image.full_path, self.config.service.image.tag
        );

        match docker
            .remove_image(
                &image_ref,
                None::<bollard::query_parameters::RemoveImageOptions>,
                None,
            )
            .await
        {
            Ok(_) => {
                log::info!("Removed image {}", image_ref);
                Ok(())
            }
            Err(bollard::errors::Error::DockerResponseServerError {
                status_code: 404, ..
            }) => {
                log::debug!("Image {} not found, nothing to remove", image_ref);
                Ok(())
            }
            Err(e) => {
                log::warn!("Failed to remove image {}: {}", image_ref, e);
                Err(ServiceConfigError::DockerApi(e))
            }
        }
    }

    pub async fn stop_container(&self) -> Result<(), ServiceConfigError> {
        log::info!("Stopping container: {}", self.config.service.name);
        self.sample_network_before_stop().await;
        let docker = get_docker();

        let options: StopContainerOptions = StopContainerOptionsBuilder::new().t(10).build();

        log::info!("Stopping {} container.", self.config.service.name);

        match docker
            .stop_container(&self.config.service.name, Some(options))
            .await
        {
            Ok(_) => {
                log::info!(
                    "Container {} stopped successfully",
                    self.config.service.name
                );
                Ok(())
            }
            Err(bollard::errors::Error::DockerResponseServerError {
                status_code: 404, ..
            }) => {
                log::warn!(
                    "Container {} not found, skipping stop",
                    self.config.service.name
                );
                Ok(())
            }
            Err(bollard::errors::Error::DockerResponseServerError {
                status_code: 304, ..
            }) => {
                log::info!("Container {} already stopped", self.config.service.name);
                Ok(())
            }
            Err(e) => {
                log::warn!(
                    "Failed to stop container {}: {}",
                    self.config.service.name,
                    e
                );
                Err(ServiceConfigError::DockerApi(e))
            }
        }
    }

    pub async fn remove_container(&self) -> Result<(), ServiceConfigError> {
        log::info!("Removing container: {}", self.config.service.name);
        let docker = get_docker();

        let options: RemoveContainerOptions =
            RemoveContainerOptionsBuilder::new().force(true).build();

        self.log_container_output().await;

        match docker
            .remove_container(&self.config.service.name, Some(options))
            .await
        {
            Ok(_) => {
                log::info!(
                    "Container {} removed successfully",
                    self.config.service.name
                );
                if let Some(telemetry) = &self.telemetry {
                    telemetry.clear_network_counters(&self.config.service.name);
                }
                Ok(())
            }
            Err(bollard::errors::Error::DockerResponseServerError {
                status_code: 404, ..
            }) => {
                log::info!(
                    "Container {} not found, skipping removal",
                    self.config.service.name
                );
                if let Some(telemetry) = &self.telemetry {
                    telemetry.clear_network_counters(&self.config.service.name);
                }
                Ok(())
            }
            Err(e) => {
                log::error!(
                    "Failed to remove container {}: {}",
                    self.config.service.name,
                    e
                );
                Err(ServiceConfigError::DockerApi(e))
            }
        }
    }

    pub async fn create_container(
        &self,
        trigger_type: TriggerType,
    ) -> Result<(), ServiceConfigError> {
        log::info!("Creating container: {}", self.config.service.name);
        let docker = get_docker();

        // Build port bindings
        let mut port_bindings: HashMap<String, Option<Vec<PortBinding>>> = HashMap::new();
        let mut exposed_ports = Vec::new();

        for port in &self.config.ports {
            let container_port = format!("{}/tcp", port.container);
            exposed_ports.push(container_port.clone());
            port_bindings.insert(
                container_port,
                Some(vec![PortBinding {
                    host_ip: Some("0.0.0.0".to_string()),
                    host_port: Some(port.host.to_string()),
                }]),
            );
        }

        // Build volume bindings
        let binds: Vec<String> = self
            .config
            .volume
            .iter()
            .map(|v| {
                let source = v.normalized_source(&self.config.dir)?;
                if v.readonly {
                    Ok(format!("{}:{}:ro", source, v.target))
                } else {
                    Ok(format!("{}:{}", source, v.target))
                }
            })
            .collect::<Result<_, ServiceConfigError>>()?;

        // Build environment variables
        let mut env: Vec<String> = self
            .config
            .env
            .iter()
            .map(|(k, v)| format!("{}={}", k, v))
            .collect();

        // Inject telemetry environment variables if enabled and not already provided by user
        if self.telemetry.is_some() {
            if !self.config.env.contains_key("OTEL_EXPORTER_OTLP_ENDPOINT") {
                env.push(format!(
                    "OTEL_EXPORTER_OTLP_ENDPOINT=http://host.docker.internal:{}",
                    crate::telemetry::ingestion::OTLP_HTTP_PORT
                ));
            }
            if !self.config.env.contains_key("OTEL_SERVICE_NAME") {
                env.push(format!("OTEL_SERVICE_NAME={}", self.config.service.name));
            }
            if !self.config.env.contains_key("OTEL_METRICS_EXPORTER") {
                env.push("OTEL_METRICS_EXPORTER=http".to_string());
            }
            if !self.config.env.contains_key("OTEL_EXPORTER_OTLP_PROTOCOL") {
                env.push("OTEL_EXPORTER_OTLP_PROTOCOL=http/protobuf".to_string());
            }
        }

        // Build restart policy
        let restart_policy = match self.config.service.restart {
            Restart::Always => Some(RestartPolicy {
                name: Some(RestartPolicyNameEnum::ALWAYS),
                maximum_retry_count: None,
            }),
            Restart::No => Some(RestartPolicy {
                name: Some(RestartPolicyNameEnum::NO),
                maximum_retry_count: None,
            }),
            Restart::OnFailure => Some(RestartPolicy {
                name: Some(RestartPolicyNameEnum::ON_FAILURE),
                maximum_retry_count: None,
            }),
            Restart::UnlessStopped => Some(RestartPolicy {
                name: Some(RestartPolicyNameEnum::UNLESS_STOPPED),
                maximum_retry_count: None,
            }),
        };

        // Parse memory limit
        let memory = self
            .config
            .service
            .memory
            .as_ref()
            .map(|m| parse_memory_limit(m));

        // Parse CPU limit (convert to nano CPUs)
        let nano_cpus = self.config.service.cpus.as_ref().map(|c| {
            let cpus: f64 = c.parse().unwrap_or(1.0);
            (cpus * 1_000_000_000.0) as i64
        });

        // Build extra hosts: start with the default host.docker.internal, then add user-defined hosts
        let mut extra_hosts_vec = vec!["host.docker.internal:host-gateway".to_string()];
        for host in &self.config.extra_hosts {
            extra_hosts_vec.push(format!("{}:{}", host.hostname, host.ipv4));
        }
        let extra_hosts = Some(extra_hosts_vec);

        // Build host config
        // Always connect to the default dispenser network first
        let host_config = HostConfig {
            binds: if binds.is_empty() { None } else { Some(binds) },
            port_bindings: if port_bindings.is_empty() {
                None
            } else {
                Some(port_bindings)
            },
            restart_policy,
            memory,
            nano_cpus,
            network_mode: Some(DEFAULT_NETWORK_NAME.to_string()),
            extra_hosts,
            ..Default::default()
        };

        // Build networking config to attach to the default dispenser network with static IP
        let mut endpoints_config: HashMap<String, EndpointSettings> = HashMap::new();
        endpoints_config.insert(
            DEFAULT_NETWORK_NAME.to_string(),
            EndpointSettings {
                ipam_config: Some(EndpointIpamConfig {
                    ipv4_address: Some(self.config.assigned_ip.to_string()),
                    ..Default::default()
                }),
                ..Default::default()
            },
        );

        let networking_config = NetworkingConfig {
            endpoints_config: Some(endpoints_config),
        };

        // Build container config
        let config = ContainerCreateBody {
            image: Some(self.config.service.image.full_path.clone()),
            hostname: self.config.service.hostname.clone(),
            user: self.config.service.user.clone(),
            working_dir: self.config.service.working_dir.clone(),
            env: if env.is_empty() { None } else { Some(env) },
            cmd: self.config.service.command.clone(),
            entrypoint: self.config.service.entrypoint.clone(),
            exposed_ports: if exposed_ports.is_empty() {
                None
            } else {
                Some(exposed_ports)
            },
            host_config: Some(host_config),
            networking_config: Some(networking_config),
            ..Default::default()
        };

        let options: CreateContainerOptions = CreateContainerOptionsBuilder::new()
            .name(&self.config.service.name)
            .build();

        let container = docker.create_container(Some(options), config).await?;

        if let Some(telemetry) = &self.telemetry {
            let container_id = container.id.clone();
            let options = InspectContainerOptionsBuilder::new().size(false).build();
            if let Ok(info) = docker.inspect_container(&container_id, Some(options)).await {
                let mut image_sha = info.image.clone().unwrap_or_default();
                let mut image_size = 0;

                if let Ok(img_info) = docker.inspect_image(&image_sha).await {
                    image_size = img_info.size.unwrap_or(0);
                    if let Some(digests) = img_info.repo_digests {
                        if let Some(d) = digests.first() {
                            image_sha = d.clone();
                        }
                    }
                }

                let created_at = info
                    .created
                    .as_ref()
                    .and_then(|c| chrono::DateTime::parse_from_rfc3339(c).ok())
                    .map(|dt| dt.timestamp_micros())
                    .unwrap_or_else(|| chrono::Utc::now().timestamp_micros());

                telemetry.track_deployment(
                    self,
                    container_id,
                    image_sha,
                    image_size / 1_000_000,
                    trigger_type,
                    env!("CARGO_PKG_VERSION").to_string(),
                    created_at,
                );
            }
        }

        // Connect to user-defined networks (default dispenser network is already connected)
        for network in &self.config.network {
            let connect_request = NetworkConnectRequest {
                container: self.config.service.name.clone(),
                endpoint_config: Some(EndpointSettings::default()),
            };

            docker
                .connect_network(&network.name, connect_request)
                .await
                .inspect_err(|e| {
                    log::warn!(
                        "Failed to connect container {} to network {}: {}",
                        self.config.service.name,
                        network.name,
                        e
                    );
                })?;
        }

        log::info!(
            "Container {} created successfully",
            self.config.service.name
        );
        Ok(())
    }

    pub async fn recreate_container(
        &self,
        trigger_type: TriggerType,
    ) -> Result<(), ServiceConfigError> {
        self.pull_image().await?;
        let _ = self.stop_container().await;
        let _ = self.remove_container().await;
        self.create_container(trigger_type).await?;
        Ok(())
    }

    pub async fn container_does_not_exist(&self) -> bool {
        let docker = get_docker();

        let options: InspectContainerOptions = InspectContainerOptionsBuilder::new().build();

        match docker
            .inspect_container(&self.config.service.name, Some(options))
            .await
        {
            Ok(_) => false,
            Err(bollard::errors::Error::DockerResponseServerError {
                status_code: 404, ..
            }) => {
                log::info!(
                    "Container {} does not exist, needs creation",
                    self.config.service.name
                );
                true
            }
            Err(e) => {
                log::warn!(
                    "Failed to inspect container {}: {}",
                    self.config.service.name,
                    e
                );
                true // If we can't inspect, assume recreate is needed
            }
        }
    }

    /// Validate if the current container is different from
    /// this instance or if it does not exist.
    pub async fn requires_recreate(&self, other: &Self) -> bool {
        if self.container_does_not_exist().await {
            return true;
        }
        // If self and other are not equal we need to recreate the
        // container
        self.config != other.config
    }

    pub async fn recreate_if_required(&self, other: &Self) {
        if self.requires_recreate(other).await {
            if let Err(e) = self.recreate_container(TriggerType::ManualReload).await {
                log::error!(
                    "Failed to recreate container {}: {}",
                    self.config.service.name,
                    e
                );
            }
        }
    }

    async fn check_and_report_status(&self) {
        if let Some(telemetry) = &self.telemetry {
            let docker = get_docker();
            let options = InspectContainerOptionsBuilder::new().size(false).build();

            match docker
                .inspect_container(&self.config.service.name, Some(options))
                .await
            {
                Ok(info) => {
                    let state = info.state.as_ref();
                    let container_state = state
                        .and_then(|s| s.status)
                        .map(ContainerState::from)
                        .unwrap_or(ContainerState::Unknown);
                    let health_status = state
                        .and_then(|s| s.health.as_ref())
                        .and_then(|h| h.status)
                        .map(TelemetryHealthStatus::from)
                        .unwrap_or(TelemetryHealthStatus::None);
                    let exit_code = state.and_then(|s| s.exit_code).map(|c| c as i32);
                    let restart_count = info.restart_count.unwrap_or(0) as i32;
                    let started_at_micros = state
                        .and_then(|s| s.started_at.as_ref())
                        .and_then(|started_at| {
                            chrono::DateTime::parse_from_rfc3339(started_at).ok()
                        })
                        .map(|dt| dt.timestamp_micros())
                        .unwrap_or(0);
                    let uptime_seconds = if started_at_micros > 0 {
                        let started_at = chrono::DateTime::from_timestamp_micros(started_at_micros)
                            .unwrap_or_else(chrono::Utc::now);
                        chrono::Utc::now()
                            .signed_duration_since(started_at)
                            .num_seconds()
                    } else {
                        0
                    };
                    let is_running = state.and_then(|s| s.running).unwrap_or(false);
                    let failing_streak = state
                        .and_then(|s| s.health.as_ref())
                        .and_then(|h| h.failing_streak)
                        .unwrap_or(0) as i32;
                    let last_health_output = state
                        .and_then(|s| s.health.as_ref())
                        .and_then(|h| h.log.as_ref())
                        .and_then(|logs| logs.last())
                        .and_then(|l| l.output.clone());
                    let container_id = info.id.unwrap_or_default();

                    telemetry.track_status(
                        self.config.service.name.clone(),
                        container_id.clone(),
                        container_state,
                        health_status,
                        exit_code,
                        restart_count,
                        uptime_seconds,
                        failing_streak,
                        last_health_output,
                    );

                    if is_running {
                        self.sample_container_network(telemetry, &container_id, started_at_micros)
                            .await;
                    }
                }
                Err(bollard::errors::Error::DockerResponseServerError {
                    status_code: 404, ..
                }) => {
                    telemetry.track_status(
                        self.config.service.name.clone(),
                        String::new(),
                        ContainerState::NotFound,
                        TelemetryHealthStatus::None,
                        None,
                        0,
                        0,
                        0,
                        None,
                    );
                }
                Err(e) => {
                    log::warn!(
                        "Failed to inspect container {} for telemetry: {}",
                        self.config.service.name,
                        e
                    );
                }
            }
        }
    }

    async fn sample_container_network(
        &self,
        telemetry: &crate::telemetry::TelemetryClient,
        container_id: &str,
        started_at: i64,
    ) {
        if !telemetry.wants_network() {
            return;
        }

        let docker = get_docker();
        let options = StatsOptionsBuilder::new()
            .stream(false)
            .one_shot(true)
            .build();
        let mut stream = docker.stats(&self.config.service.name, Some(options));

        let stats = match tokio::time::timeout(NETWORK_SAMPLE_TIMEOUT, stream.next()).await {
            Ok(Some(Ok(stats))) => stats,
            Ok(Some(Err(e))) => {
                log::debug!(
                    "Failed to read network stats for {}: {}",
                    self.config.service.name,
                    e
                );
                return;
            }
            Ok(None) => return,
            Err(_) => {
                log::warn!(
                    "Timed out sampling network stats for {}",
                    self.config.service.name
                );
                return;
            }
        };

        let networks = match stats.networks {
            Some(networks) => networks,
            None => return,
        };

        let timestamp = chrono::Utc::now().timestamp_micros();
        for (interface, network) in networks {
            telemetry.track_network_sample(
                self.config.service.name.clone(),
                container_id.to_string(),
                interface,
                network.rx_bytes.unwrap_or(0),
                network.tx_bytes.unwrap_or(0),
                started_at,
                timestamp,
            );
        }
    }

    /// Takes a final network sample before the container is stopped.
    async fn sample_network_before_stop(&self) {
        let telemetry = match &self.telemetry {
            Some(telemetry) if telemetry.wants_network() => telemetry.clone(),
            _ => return,
        };

        let docker = get_docker();
        let options = InspectContainerOptionsBuilder::new().build();
        let info = match docker
            .inspect_container(&self.config.service.name, Some(options))
            .await
        {
            Ok(info) => info,
            Err(e) => {
                log::debug!(
                    "Failed to inspect container {} before stopping for network telemetry: {}",
                    self.config.service.name,
                    e
                );
                return;
            }
        };

        let container_id = info.id.unwrap_or_default();
        let started_at = info
            .state
            .as_ref()
            .and_then(|state| state.started_at.as_ref())
            .and_then(|started_at| chrono::DateTime::parse_from_rfc3339(started_at).ok())
            .map(|dt| dt.timestamp_micros())
            .unwrap_or(0);

        self.sample_container_network(&telemetry, &container_id, started_at)
            .await;
    }

    pub async fn poll(&self, poll_images: bool, poll_status: bool, init: bool) {
        if init && self.config.dispenser.initialize == Initialize::Immediately {
            log::info!("Starting {} immediately", self.config.service.name);
            if let Err(e) = self.run_container(TriggerType::Startup).await {
                log::error!(
                    "Failed to run container {}: {}",
                    self.config.service.name,
                    e
                );
            }
            return;
        }

        // If uses cron
        if let Some(cron_watcher) = &self.cron_watcher {
            if cron_watcher.is_ready() {
                // If the cron matches we can short circuit the function
                if let Err(e) = self.run_container(TriggerType::Cron).await {
                    log::error!(
                        "Failed to run container {} from cron: {}",
                        self.config.service.name,
                        e
                    );
                }

                return;
            }
        }

        if poll_status {
            self.check_and_report_status().await;
            self.log_container_output().await;
        }

        // If its ready to poll images
        if self.config.dispenser.watch && poll_images {
            // try to update the watchers and check
            // if any of them were updated
            if let Some(image_watcher) = &self.image_watcher {
                match image_watcher.update().await {
                    ImageWatcherStatus::Updated => {
                        log::info!(
                            "Image updated for service {}, recreating container...",
                            self.config.service.name
                        );
                        if let Err(e) = self.recreate_container(TriggerType::ImageUpdate).await {
                            log::error!(
                                "Failed to recreate container {}: {}",
                                self.config.service.name,
                                e
                            );
                        }
                        if let Err(e) = self.run_container(TriggerType::ImageUpdate).await {
                            log::error!(
                                "Failed to run container {}: {}",
                                self.config.service.name,
                                e
                            );
                        }
                    }
                    ImageWatcherStatus::Deleted => {
                        log::warn!("Image for service {} was deleted", self.config.service.name);
                    }
                    ImageWatcherStatus::NotUpdated => {}
                }
            }
        }
    }
}

/// Parse memory limit string (e.g., "512m", "2g") to bytes
fn parse_memory_limit(limit: &str) -> i64 {
    let limit = limit.trim().to_lowercase();
    let (num_str, multiplier) = if limit.ends_with("g") {
        (&limit[..limit.len() - 1], 1024 * 1024 * 1024)
    } else if limit.ends_with("m") {
        (&limit[..limit.len() - 1], 1024 * 1024)
    } else if limit.ends_with("k") {
        (&limit[..limit.len() - 1], 1024)
    } else if limit.ends_with("b") {
        (&limit[..limit.len() - 1], 1)
    } else {
        (limit.as_str(), 1)
    };

    num_str.parse::<i64>().unwrap_or(0) * multiplier
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_memory_limit() {
        // Test gigabytes
        assert_eq!(parse_memory_limit("2g"), 2 * 1024 * 1024 * 1024);
        assert_eq!(parse_memory_limit("2G"), 2 * 1024 * 1024 * 1024);

        // Test megabytes
        assert_eq!(parse_memory_limit("512m"), 512 * 1024 * 1024);
        assert_eq!(parse_memory_limit("512M"), 512 * 1024 * 1024);

        // Test kilobytes
        assert_eq!(parse_memory_limit("1024k"), 1024 * 1024);
        assert_eq!(parse_memory_limit("1024K"), 1024 * 1024);

        // Test bytes
        assert_eq!(parse_memory_limit("100b"), 100);
        assert_eq!(parse_memory_limit("100B"), 100);

        // Test without suffix
        assert_eq!(parse_memory_limit("1000"), 1000);

        // Test with spaces
        assert_eq!(parse_memory_limit("  10m  "), 10 * 1024 * 1024);

        // Test invalid input gracefully falls back to 0
        assert_eq!(parse_memory_limit("invalid"), 0);
        assert_eq!(parse_memory_limit(""), 0);
        assert_eq!(parse_memory_limit("g"), 0);
    }
}
