use std::time::Duration;

use tokio::process::Command;
use tokio::time::{sleep, Instant};

use super::*;

const CONTAINER_REMOVAL_TIMEOUT: Duration = Duration::from_secs(10);
const CONTAINER_REMOVAL_POLL_INTERVAL: Duration = Duration::from_millis(100);

impl DockerRuntimeManager {
    pub(in crate::runtime_manager) async fn stop_container(
        &self,
        container_name: &str,
    ) -> Result<(), RuntimeManagerError> {
        self.stop_container_with_removal_timeout(container_name, CONTAINER_REMOVAL_TIMEOUT)
            .await
    }

    pub(in crate::runtime_manager) async fn stop_container_with_removal_timeout(
        &self,
        container_name: &str,
        removal_timeout: Duration,
    ) -> Result<(), RuntimeManagerError> {
        let stop_output = Command::new(&self.config.docker_bin)
            .args(["stop", "-t", "20", container_name])
            .output()
            .await
            .map_err(|error| {
                RuntimeManagerError::StartupFailed(format!(
                    "failed to stop docker runtime: {error}"
                ))
            })?;
        if stop_output.status.success()
            && self
                .wait_for_container_removal(container_name, removal_timeout)
                .await?
        {
            return Ok(());
        }
        // A successful stop does not guarantee --rm has completed. Fall back to
        // removal of this exact owned container, then independently verify absence.

        let stop_error = String::from_utf8_lossy(&stop_output.stderr);
        if container_is_absent(&stop_error) {
            return Ok(());
        }

        let remove_output = Command::new(&self.config.docker_bin)
            .args(["rm", "-f", container_name])
            .output()
            .await
            .map_err(|error| {
                RuntimeManagerError::StartupFailed(format!(
                    "failed to force-remove docker runtime: {error}"
                ))
            })?;
        let remove_error = String::from_utf8_lossy(&remove_output.stderr);
        if remove_output.status.success() || removal_is_in_progress(&remove_error) {
            if self
                .wait_for_container_removal(container_name, removal_timeout)
                .await?
            {
                return Ok(());
            }
            return Err(RuntimeManagerError::StartupFailed(format!(
                "docker runtime {container_name} remained after removal"
            )));
        }
        if container_is_absent(&remove_error) {
            return Ok(());
        }

        Err(RuntimeManagerError::StartupFailed(format!(
            "docker stop did not remove runtime ({}); docker rm failed: {}",
            stop_error.trim(),
            remove_error.trim()
        )))
    }

    async fn wait_for_container_removal(
        &self,
        container_name: &str,
        removal_timeout: Duration,
    ) -> Result<bool, RuntimeManagerError> {
        let deadline = Instant::now() + removal_timeout;
        loop {
            if !self.container_exists(container_name).await? {
                return Ok(true);
            }
            if Instant::now() >= deadline {
                return Ok(false);
            }
            sleep(CONTAINER_REMOVAL_POLL_INTERVAL).await;
        }
    }

    pub(in crate::runtime_manager) async fn container_exists(
        &self,
        container_name: &str,
    ) -> Result<bool, RuntimeManagerError> {
        let output = Command::new(&self.config.docker_bin)
            .args(["inspect", "--type", "container", container_name])
            .output()
            .await
            .map_err(|error| {
                RuntimeManagerError::StartupFailed(format!(
                    "failed to inspect docker runtime {container_name}: {error}"
                ))
            })?;
        if output.status.success() {
            return Ok(true);
        }
        let error = String::from_utf8_lossy(&output.stderr);
        if container_is_absent(&error) {
            return Ok(false);
        }
        Err(RuntimeManagerError::StartupFailed(format!(
            "docker inspect failed for {container_name}: {}",
            error.trim()
        )))
    }
}

fn container_is_absent(error: &str) -> bool {
    error.contains("No such object") || error.contains("No such container")
}

fn removal_is_in_progress(error: &str) -> bool {
    error.contains("removal of container") && error.contains("is already in progress")
}
