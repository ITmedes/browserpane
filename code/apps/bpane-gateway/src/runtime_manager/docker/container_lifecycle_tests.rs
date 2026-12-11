use super::*;
use std::os::unix::fs::PermissionsExt;

async fn stop_fixture(inspect: &str, remove: &str) -> (Result<(), RuntimeManagerError>, String) {
    let temp = tempfile::tempdir().unwrap();
    let command = temp.path().join("docker");
    let calls = temp.path().join("calls");
    let removed = temp.path().join("removed");
    std::fs::write(
        &command,
        format!(
            "#!/bin/sh\n\
             echo \"$*\" >> '{}'\n\
             case \"$1\" in\n\
               stop) exit 0 ;;\n\
               inspect) {inspect} ;;\n\
               rm) touch '{}'; {remove} ;;\n\
               *) exit 2 ;;\n\
             esac\n",
            calls.display(),
            removed.display(),
        )
        .replace("REMOVED", &removed.display().to_string()),
    )
    .unwrap();
    std::fs::set_permissions(&command, std::fs::Permissions::from_mode(0o755)).unwrap();
    let manager = DockerRuntimeManager::new(
        DockerRuntimeConfig {
            docker_bin: command.display().to_string(),
            ..docker_config()
        },
        docker_profile(2),
    )
    .unwrap();
    let result = manager
        .stop_container_with_removal_timeout("bpane-runtime-test", Duration::ZERO)
        .await;
    (result, std::fs::read_to_string(calls).unwrap())
}

const UNTIL_REMOVED: &str =
    "if [ -f 'REMOVED' ]; then echo 'No such container' >&2; exit 1; fi; exit 0";

#[tokio::test]
async fn docker_runtime_removes_container_left_after_successful_stop() {
    let (result, calls) = stop_fixture(UNTIL_REMOVED, "exit 0").await;
    result.unwrap();
    assert_eq!(calls, "stop -t 20 bpane-runtime-test\ninspect --type container bpane-runtime-test\nrm -f bpane-runtime-test\ninspect --type container bpane-runtime-test\n");
}

#[tokio::test]
async fn docker_runtime_waits_for_concurrent_removal() {
    let (result, _) = stop_fixture(
        UNTIL_REMOVED,
        "echo 'removal of container is already in progress' >&2; exit 1",
    )
    .await;
    result.unwrap();
}

#[tokio::test]
async fn docker_runtime_does_not_hide_inspection_failure() {
    let (result, calls) = stop_fixture("echo 'permission denied' >&2; exit 1", "exit 0").await;
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("permission denied"));
    assert!(!calls.contains("rm -f"));
}

#[tokio::test]
async fn docker_runtime_does_not_hide_removal_failure() {
    let (result, _) = stop_fixture("exit 0", "echo 'permission denied' >&2; exit 1").await;
    assert!(result.unwrap_err().to_string().contains("docker rm failed"));
}

#[tokio::test]
async fn docker_runtime_requires_absence_after_successful_removal() {
    let (result, _) = stop_fixture("exit 0", "exit 0").await;
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("remained after removal"));
}

#[tokio::test]
async fn docker_runtime_accepts_already_removed_container() {
    let (result, calls) = stop_fixture("echo 'No such object' >&2; exit 1", "exit 2").await;
    result.unwrap();
    assert!(!calls.contains("rm -f"));
}
