//! The watch that keeps the Claude credential out of the containers of guest mode. Each move out of
//! a container can fail or stop halfway (`docker.rs` does the parts), so this repeats it until no
//! container, image, or container log of an agent holds the credential.

use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

use bollard::Docker;

use crate::agent_status::PublishedOperation;
use crate::claude_residue::{self, TokenPlace};
use crate::docker::{self, AgentOperation, ContainerStatus, Seal};
use crate::state::{agent_write_guard, SharedState};

const CHECK_INTERVAL: Duration = Duration::from_mins(5);
/// A rebuild stops the agent while it runs, so one that fails does not run again at each check.
const REBUILD_RETRY_INTERVAL: Duration = Duration::from_hours(1);

/// Check every agent, now and then again for the life of the daemon.
pub(crate) async fn run(state: SharedState) {
    let mut failed_rebuilds = HashMap::new();
    loop {
        for name in claude_residue::agent_names(&state.env_config.agents_dir) {
            // Shutdown stops the agents, and none may start again after it.
            if *state.shutdown_tx.subscribe().borrow() {
                return;
            }
            check(&state, &name, &mut failed_rebuilds).await;
        }
        tokio::time::sleep(CHECK_INTERVAL).await;
    }
}

/// Whether a sealed container that can still hold the credential in its image and log is rebuilt
/// now. A running agent waits for an idle moment, unless its own process can hold the credential.
fn rebuild_is_due(just_sealed: bool, last_failure: Option<Instant>, running: bool, idle: bool) -> bool {
    just_sealed
        || (last_failure.is_none_or(|at| at.elapsed() >= REBUILD_RETRY_INTERVAL) && (!running || idle))
}

pub(crate) async fn check(state: &SharedState, name: &str, failed_rebuilds: &mut HashMap<String, Instant>) {
    let _guard = agent_write_guard(state, name).await;
    if state.rebuilding.is_rebuilding(name) || state.agent_status_cache.operation(name).is_some() {
        return;
    }
    let (docker, agents_dir) = (&state.docker, &state.env_config.agents_dir);
    let cname = docker::container_name(name);
    let running = docker::container_status(docker, &cname).await == ContainerStatus::Running;
    let just_sealed = match docker::seal_claude_credential(docker, agents_dir, name, &cname).await {
        Ok(Seal::Unchanged) => false,
        Ok(Seal::Removed) => true,
        // A guest can ask the agent for the token at any moment, and a leak cannot be undone. A
        // stopped agent is visible, and starts again here when the move works.
        Ok(Seal::StillInside(err)) => {
            tracing::error!(agent = %name, error = %err, running, "the claude token is still in the container; the agent stays stopped until it is out");
            if running {
                if let Err(err) = docker::stop_agent(docker, name).await {
                    tracing::error!(agent = %name, error = %err, "failed to stop the agent");
                }
            }
            return;
        }
        Err(err) => {
            tracing::warn!(agent = %name, error = %err, "could not check the container for a claude token");
            return;
        }
    };

    match docker::container_awaits_rebuild(docker, agents_dir, name).await {
        Ok(true) if rebuild_is_due(just_sealed, failed_rebuilds.get(name).copied(), running, state.agent_status_cache.is_idle(name)) => {
            if let Err(err) = rebuild(state, name, running).await {
                tracing::error!(agent = %name, error = %err, "the claude token is still in an old image; the rebuild runs again later");
                failed_rebuilds.insert(name.to_string(), Instant::now());
            } else {
                failed_rebuilds.remove(name);
            }
        }
        Ok(_) => {}
        Err(err) => tracing::warn!(agent = %name, error = %err, "could not read what still holds the claude token"),
    }
    // A stopped container with a real token is one that was not allowed to run.
    if just_sealed && !running && wants_running(state, name).await {
        if let Err(err) = docker::start_agent(docker, name, Some(&crate::lifecycle::CONTAINER_UPDATE)).await {
            tracing::error!(agent = %name, error = %err, "failed to start the agent after its claude token moved to the host");
        }
    }
    if let Err(err) = docker::remove_credential_images(docker, agents_dir, name).await {
        tracing::warn!(agent = %name, error = %err, "the claude token is still in an old image");
    }
}

async fn rebuild(state: &SharedState, name: &str, running: bool) -> Result<(), docker::DockerError> {
    let _operation = running
        .then(|| PublishedOperation::new(state.agent_status_cache.clone(), name, AgentOperation::Restarting));
    let user_mounts = state.settings.read().await.agent_mounts(name);
    let rebuilt = docker::replace_sealed_container(&state.docker, name, &state.env_config, &user_mounts, &state.rebuilding).await;
    // A recreated container can come up on a new address.
    state.agent_status_cache.clear_bridge_ip(name);
    rebuilt
}

async fn wants_running(state: &SharedState, name: &str) -> bool {
    let settings = state.settings.read().await;
    settings.agents.get(name).is_none_or(|agent| agent.user_desired == crate::settings::UserDesired::Running)
}

/// Where the credential of each agent is now. It changes nothing. With no Docker, the place is
/// unknown.
pub(crate) async fn token_places(docker: Option<&Docker>, agents_dir: &Path) -> Vec<(String, TokenPlace)> {
    let mut places = Vec::new();
    for name in claude_residue::agent_names(agents_dir) {
        let in_container = match docker {
            Some(docker) => docker::container_holds_credential(docker, &docker::container_name(&name)).await.ok(),
            None => None,
        };
        let place = claude_residue::token_place(
            in_container,
            claude_residue::load(agents_dir, &name).ok().map(|residue| residue.is_some()),
            crate::claude_credential::load(agents_dir, &name).ok().map(|held| held.is_some()),
        );
        places.push((name, place));
    }
    places
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake_docker::FakeDocker;
    use crate::guest_access_tests::{rig_with, Rig, AGENT};

    const LOGIN: &str = r#"{"claudeAiOauth":{"accessToken":"real-token","expiresAt":1900000000000}}"#;

    /// A gateway of guest mode with one running agent whose container holds a real token.
    async fn guarded() -> (Rig, FakeDocker, String) {
        let fake = FakeDocker::default();
        let cname = docker::container_name(AGENT);
        fake.add_image("old", Some(LOGIN));
        fake.add_container(&cname, "id-1", "old", Some(LOGIN));
        fake.set_running(&cname, true);
        let client = fake.client().await;
        (rig_with(true, |state| state.docker = client).await, fake, cname)
    }

    impl Rig {
        async fn check(&self) {
            check(&self.state, AGENT, &mut HashMap::new()).await;
        }

        async fn place(&self) -> TokenPlace {
            let places = token_places(Some(&self.state.docker), &self.state.env_config.agents_dir).await;
            assert_eq!(places.len(), 1);
            assert_eq!(places[0].0, AGENT);
            places[0].1
        }
    }

    #[tokio::test]
    async fn an_agent_that_keeps_its_token_stops_and_starts_again_when_the_move_works() {
        let (rig, fake, cname) = guarded().await;
        fake.set_writable(false);
        assert_eq!(rig.place().await, TokenPlace::Container);
        rig.check().await;
        assert!(!fake.is_running(&cname));
        assert_eq!(rig.place().await, TokenPlace::Container);
        rig.check().await;
        assert!(!fake.is_running(&cname), "it stays stopped");

        fake.set_writable(true);
        rig.check().await;
        assert!(fake.is_running(&cname));
        // The fake daemon does not tell its free disk space, so no rebuild ran.
        assert_eq!(rig.place().await, TokenPlace::OldImage);
        assert_eq!(fake.images(), ["old"]);

        // The container of a later rebuild.
        fake.add_image("new", None);
        fake.add_container(&cname, "id-2", "new", fake.file(&cname).as_deref());
        rig.check().await;
        assert_eq!((rig.place().await, fake.images()), (TokenPlace::Host, vec!["new".to_string()]));
    }

    #[tokio::test]
    async fn an_agent_the_operator_stopped_stays_stopped() {
        let (rig, fake, cname) = guarded().await;
        fake.set_running(&cname, false);
        let stopped = crate::settings::AgentSettings {
            user_desired: crate::settings::UserDesired::Stopped,
            ..crate::settings::AgentSettings::default()
        };
        rig.state.settings.write().await.agents.insert(AGENT.to_string(), stopped);
        rig.check().await;
        assert!(!fake.is_running(&cname));
        assert_eq!(rig.place().await, TokenPlace::OldImage);
    }

    #[tokio::test]
    async fn a_container_that_cannot_be_checked_is_unknown_and_keeps_running() {
        let (rig, fake, cname) = guarded().await;
        let dead = std::net::TcpListener::bind("127.0.0.1:0").expect("bind").local_addr().expect("address");
        let no_docker = Docker::connect_with_http(&format!("http://{dead}"), 5, bollard::API_DEFAULT_VERSION).expect("client");
        let places = token_places(Some(&no_docker), &rig.state.env_config.agents_dir).await;
        assert_eq!(places, [(AGENT.to_string(), TokenPlace::Unknown)]);
        assert!(fake.is_running(&cname));
    }

    #[test]
    fn a_rebuild_waits_for_a_quiet_moment_and_not_at_each_check_after_a_failure() {
        let now = Some(Instant::now());
        for (just_sealed, last_failure, running, idle, due) in [
            (false, None, true, true, true),
            (false, None, true, false, false),
            (false, None, false, false, true),
            (false, now, true, true, false),
            (false, now, false, true, false),
            (true, None, true, false, true),
        ] {
            assert_eq!(rebuild_is_due(just_sealed, last_failure, running, idle), due);
        }
    }
}
