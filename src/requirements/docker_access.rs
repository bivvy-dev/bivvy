//! Tells why a Docker command fails although Docker is installed.

use std::process::{Command, Stdio};

use crate::requirements::status::RequirementStatus;

const JOIN_DOCKER_GROUP: &str =
    "join the docker group (sudo usermod -aG docker $USER), then sign out and in again";
const START_DOCKER: &str = "start Docker Desktop or the docker service";
const NOT_RUNNING_MESSAGES: [&str; 3] = [
    "cannot connect to the docker daemon",
    "failed to connect to the docker api",
    "is the docker daemon running",
];

/// Return whether `command` runs Docker.
pub(super) fn uses_docker(command: &str) -> bool {
    command.split_whitespace().next() == Some("docker")
}

/// Run a failing Docker command again, prepared as `docker`, and return what keeps it
/// from working, or `None` when that is not the daemon.
pub(super) fn daemon_problem(command: &str, mut docker: Command) -> Option<RequirementStatus> {
    let output = docker
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .ok()
        .filter(|output| !output.status.success())?;
    let message = String::from_utf8_lossy(&output.stderr).to_lowercase();
    if message.contains("permission denied while trying to connect") {
        return Some(RequirementStatus::NoAccess {
            hint: JOIN_DOCKER_GROUP.to_string(),
        });
    }
    let only_asks_the_daemon = command.split_whitespace().nth(1) == Some("info");
    let is_not_running = only_asks_the_daemon
        || NOT_RUNNING_MESSAGES
            .iter()
            .any(|text| message.contains(text));
    is_not_running.then(|| RequirementStatus::ServiceDown {
        binary_present: true,
        install_template: None,
        start_command: None,
        start_hint: START_DOCKER.to_string(),
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn problem(command: &str, message: &str, exit_code: i32) -> Option<RequirementStatus> {
        let mut docker = Command::new("/bin/sh");
        docker.args(["-c", &format!("echo '{message}' >&2; exit {exit_code}")]);
        daemon_problem(command, docker)
    }

    #[test]
    fn daemon_that_refuses_the_user_is_recognized() {
        for message in [
            "permission denied while trying to connect to the docker API",
            "Got permission denied while trying to connect to the Docker daemon socket",
        ] {
            assert!(matches!(
                problem("docker info", message, 1),
                Some(RequirementStatus::NoAccess { .. })
            ));
            assert!(problem("docker info", message, 0).is_none());
        }
    }

    #[test]
    fn daemon_that_does_not_run_is_recognized() {
        let stopped = "Cannot connect to the Docker daemon. Is the docker daemon running?";
        for (command, message) in [
            ("docker info", stopped),
            ("docker info", ""),
            ("docker ps", stopped),
        ] {
            assert!(matches!(
                problem(command, message, 1),
                Some(RequirementStatus::ServiceDown { .. })
            ));
        }
        let unknown = "docker: unknown command: docker compose";
        assert!(problem("docker compose version", unknown, 1).is_none());
    }
}
