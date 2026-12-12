use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail};
use tracing::{info, warn};
use wtransport::Identity;

use crate::config::{Config, GatewayConfig};
use crate::session_control::SessionStore;
use crate::session_manager::{
    SessionManager, SessionManagerBrokerConfig, SessionManagerConfig, SessionManagerDockerConfig,
};
use crate::session_registry::SessionRegistry;

use super::{
    load_secret_file, required_string, resolve_optional_secret, RuntimeServices,
    SecretFilePermissions,
};

impl RuntimeServices {
    pub(in crate::app) async fn build(config: &Config) -> anyhow::Result<Self> {
        let (bind_addr, api_bind_addr) = gateway_bind_addresses(&config.gateway)?;
        let identity = build_identity(config).await?;
        let registry = Arc::new(
            SessionRegistry::new(
                config.gateway.max_viewers,
                config.gateway.exclusive_browser_owner,
            )
            .with_hidden_viewer_pause(config.gateway.pause_hidden_viewers),
        );
        let session_manager = Arc::new(SessionManager::new(build_session_manager_config(config)?)?);
        let session_store = build_session_store(config, &session_manager).await?;
        session_manager
            .attach_session_store(session_store.clone())
            .await;
        session_manager.reconcile_persisted_state().await?;

        Ok(Self {
            bind_addr,
            api_bind_addr,
            identity,
            registry,
            session_manager,
            session_store,
        })
    }
}

async fn build_identity(config: &Config) -> anyhow::Result<Identity> {
    match (&config.gateway.cert, &config.gateway.key) {
        (Some(cert_path), Some(key_path)) => Identity::load_pemfiles(cert_path, key_path)
            .await
            .map_err(Into::into),
        _ => {
            info!("generating self-signed certificate for development");
            Identity::self_signed(["localhost", "127.0.0.1"]).map_err(Into::into)
        }
    }
}

fn gateway_bind_addresses(config: &GatewayConfig) -> anyhow::Result<(SocketAddr, SocketAddr)> {
    let transport = parse_socket_addr(&config.bind, config.port, "gateway bind")?;
    let api = parse_socket_addr(
        config.api_bind.as_deref().unwrap_or(&config.bind),
        config.api_port,
        "gateway API bind",
    )?;
    Ok((transport, api))
}

fn parse_socket_addr(bind: &str, port: u16, label: &str) -> anyhow::Result<SocketAddr> {
    format!("{bind}:{port}")
        .parse()
        .map_err(|error| anyhow!("invalid {label} address '{bind}:{port}': {error}"))
}

#[cfg(test)]
mod listener_tests {
    use super::gateway_bind_addresses;
    use crate::config::Config;
    use clap::Parser;

    #[test]
    fn omitted_api_bind_preserves_existing_bind_contract() {
        let config = Config::parse_from(["bpane-gateway", "--bind", "192.0.2.1"]);
        let (transport, api) = gateway_bind_addresses(&config.gateway).unwrap();
        assert_eq!(transport.to_string(), "192.0.2.1:4433");
        assert_eq!(api.to_string(), "192.0.2.1:8932");
    }

    #[test]
    fn private_api_bind_does_not_move_public_transport() {
        let config = Config::parse_from([
            "bpane-gateway",
            "--bind",
            "0.0.0.0",
            "--api-bind",
            "127.0.0.1",
        ]);
        let (transport, api) = gateway_bind_addresses(&config.gateway).unwrap();
        assert_eq!(transport.to_string(), "0.0.0.0:4433");
        assert_eq!(api.to_string(), "127.0.0.1:8932");
    }

    #[test]
    fn invalid_api_bind_fails_without_falling_back_to_public() {
        let config = Config::parse_from(["bpane-gateway", "--api-bind", "not-an-address"]);
        assert!(gateway_bind_addresses(&config.gateway).is_err());
    }
}

pub(in crate::app) fn build_session_manager_config(
    config: &Config,
) -> anyhow::Result<SessionManagerConfig> {
    let agent_socket_path = config.runtime.agent_socket.to_string_lossy().into_owned();
    match config.runtime.backend.as_str() {
        "static_single" => Ok(SessionManagerConfig::StaticSingle {
            agent_socket_path,
            cdp_endpoint: config.runtime.cdp_endpoint.clone(),
            idle_timeout: Duration::from_secs(config.runtime.idle_timeout_secs),
        }),
        "docker_single" => Ok(SessionManagerConfig::DockerSingle(
            build_docker_runtime_config(config, 1, 1)?,
        )),
        "docker_pool" => Ok(SessionManagerConfig::DockerPool(
            build_docker_runtime_config(
                config,
                config.runtime.max_active_runtimes,
                config.runtime.max_starting_runtimes,
            )?,
        )),
        "broker_pool" => Ok(SessionManagerConfig::BrokerPool(
            build_broker_runtime_config(config)?,
        )),
        other => bail!("unknown --runtime-backend value: {other}"),
    }
}

fn build_broker_runtime_config(config: &Config) -> anyhow::Result<SessionManagerBrokerConfig> {
    let secret_path = config
        .runtime
        .runtime_broker_client_secret_file
        .as_ref()
        .ok_or_else(|| {
            anyhow!("--runtime-broker-client-secret-file is required for broker_pool")
        })?;
    let secret = load_secret_file(
        secret_path,
        "--runtime-broker-client-secret-file",
        SecretFilePermissions::Compatibility,
    )?;
    let secret = bpane_runtime_contract::SecretValue::new(secret)
        .map_err(|_| anyhow!("--runtime-broker-client-secret-file is invalid"))?;
    Ok(SessionManagerBrokerConfig {
        docker: build_docker_runtime_config(
            config,
            config.runtime.max_active_runtimes,
            config.runtime.max_starting_runtimes,
        )?,
        base_url: required_string(
            &config.runtime.runtime_broker_url,
            "--runtime-broker-url",
            &config.runtime.backend,
        )?,
        token_url: required_string(
            &config.runtime.runtime_broker_token_url,
            "--runtime-broker-token-url",
            &config.runtime.backend,
        )?,
        client_id: required_string(
            &config.runtime.runtime_broker_client_id,
            "--runtime-broker-client-id",
            &config.runtime.backend,
        )?,
        client_secret: secret,
        request_timeout: Duration::from_secs(config.runtime.runtime_broker_request_timeout_secs),
        max_response_bytes: config.runtime.runtime_broker_max_response_bytes,
    })
}

fn build_docker_runtime_config(
    config: &Config,
    max_active_runtimes: usize,
    max_starting_runtimes: usize,
) -> anyhow::Result<SessionManagerDockerConfig> {
    Ok(SessionManagerDockerConfig {
        docker_bin: config.runtime.docker_bin.clone(),
        image: required_string(
            &config.runtime.docker_image,
            "--docker-runtime-image",
            &config.runtime.backend,
        )?,
        network: required_string(
            &config.runtime.docker_network,
            "--docker-runtime-network",
            &config.runtime.backend,
        )?,
        socket_volume: required_string(
            &config.runtime.docker_socket_volume,
            "--docker-runtime-socket-volume",
            &config.runtime.backend,
        )?,
        session_data_volume_prefix: config.runtime.docker_session_data_volume_prefix.clone(),
        container_name_prefix: config.runtime.docker_container_name_prefix.clone(),
        socket_root: config.runtime.docker_socket_root.clone(),
        session_data_root: config.runtime.docker_session_data_root.clone(),
        cdp_proxy_port: config.runtime.docker_cdp_proxy_port,
        shm_size: config.runtime.docker_shm_size.clone(),
        start_timeout: Duration::from_secs(config.runtime.docker_start_timeout_secs),
        idle_timeout: Duration::from_secs(config.runtime.idle_timeout_secs),
        max_active_runtimes,
        max_starting_runtimes,
        seccomp_unconfined: config.runtime.docker_seccomp_unconfined,
        env_file: config.runtime.docker_env_file.clone(),
    })
}

async fn build_session_store(
    config: &Config,
    session_manager: &SessionManager,
) -> anyhow::Result<SessionStore> {
    let database_url = resolve_database_url(config)?;
    if let Some(database_url) = database_url {
        info!("using postgres-backed session control store");
        SessionStore::from_database_url_with_config(
            &database_url,
            session_manager.profile().clone(),
        )
        .await
        .map_err(Into::into)
    } else {
        warn!("no --database-url configured; /api/v1 sessions will use an in-memory store");
        Ok(SessionStore::in_memory_with_config(
            session_manager.profile().clone(),
        ))
    }
}

pub(in crate::app) fn resolve_database_url(config: &Config) -> anyhow::Result<Option<String>> {
    resolve_optional_secret(
        config.storage.database_url.as_deref(),
        config.storage.database_url_file.as_deref(),
        "--database-url",
        "--database-url-file",
        SecretFilePermissions::OwnerOnly,
    )
}
