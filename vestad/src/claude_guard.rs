//! The watch over the agents after a boot. It tries each rebuild again that the boot could not do.
//! In guest mode it also keeps the Claude sign-in out of the containers: each move out of one can
//! fail or stop halfway (`docker.rs` does the parts), so this repeats it until no container, image,
//! or container log of an agent holds the sign-in.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::time::{Duration, Instant};

use bollard::Docker;

use crate::agent_status::PublishedOperation;
use crate::claude_residue::{self, TokenPlace};
use crate::docker::{self, AgentOperation, ContainerStatus, Seal};
use crate::state::{agent_write_guard, SharedState};

const CHECK_INTERVAL: Duration = Duration::from_mins(5);
/// A rebuild stops the agent while it runs, and an agent can cause one by what it writes, so one
/// agent gets at most one in this time.
const REBUILD_INTERVAL: Duration = Duration::from_hours(1);

/// When the watch last rebuilt each agent, or tried to.
type LastRebuilds = HashMap<String, Instant>;

/// Check the agents now and then again: in guest mode for the life of the daemon, else until no
/// rebuild of the boot is `outstanding`.
pub(crate) async fn run(state: SharedState, mut outstanding: BTreeSet<String>) {
    let guest_mode = state.env_config.guest_mode;
    let mut last_rebuilds = LastRebuilds::new();
    while guest_mode || !outstanding.is_empty() {
        let sealed = if guest_mode { claude_residue::agent_names(&state.env_config.agents_dir) } else { BTreeSet::new() };
        for name in sealed {
            if is_shutting_down(&state) {
                return;
            }
            check(&state, &name, &mut last_rebuilds).await;
        }
        for name in outstanding.clone() {
            if is_shutting_down(&state) {
                return;
            }
            if finish_rebuild(&state, &name, &mut last_rebuilds).await {
                outstanding.remove(&name);
            }
        }
        tokio::time::sleep(CHECK_INTERVAL).await;
    }
}

/// Shutdown stops the agents, and none may start again after it.
fn is_shutting_down(state: &SharedState) -> bool {
    *state.shutdown_tx.subscribe().borrow()
}

/// Whether an agent is rebuilt now. A running one waits for an idle moment, unless its own process
/// can hold the sign-in.
fn rebuild_is_due(just_sealed: bool, last_rebuild: Option<Instant>, running: bool, idle: bool) -> bool {
    last_rebuild.is_none_or(|at| at.elapsed() >= REBUILD_INTERVAL) && (just_sealed || !running || idle)
}

fn is_busy(state: &SharedState, name: &str) -> bool {
    state.rebuilding.is_rebuilding(name) || state.agent_status_cache.operation(name).is_some()
}

async fn is_running(state: &SharedState, name: &str) -> bool {
    docker::container_status(&state.docker, &docker::container_name(name)).await == ContainerStatus::Running
}

async fn check(state: &SharedState, name: &str, last_rebuilds: &mut LastRebuilds) {
    let _guard = agent_write_guard(state, name).await;
    if is_busy(state, name) {
        return;
    }
    let (docker, agents_dir) = (&state.docker, &state.env_config.agents_dir);
    let running = is_running(state, name).await;
    let just_sealed = match docker::seal_claude_credential(docker, agents_dir, name, &docker::container_name(name)).await {
        Ok(Seal::Unchanged) => false,
        Ok(Seal::Removed) => true,
        // A guest can ask the agent for the token at any moment, and a leak cannot be undone. A
        // stopped agent is visible, and starts again here when the move works.
        Ok(Seal::StillInside(err)) => {
            tracing::error!(agent = %name, error = %err, running, "the claude sign-in is still in the container; the agent stays stopped until it is out");
            if running {
                if let Err(err) = docker::stop_agent(docker, name).await {
                    tracing::error!(agent = %name, error = %err, "failed to stop the agent");
                }
            }
            return;
        }
        Err(err) => {
            tracing::warn!(agent = %name, error = %err, "could not check the container for a claude sign-in");
            return;
        }
    };

    match docker::container_awaits_rebuild(docker, agents_dir, name).await {
        Ok(true) => rebuild_if_due(state, name, just_sealed, last_rebuilds).await,
        Ok(false) => {}
        Err(err) => tracing::warn!(agent = %name, error = %err, "could not read what still holds the claude sign-in"),
    }
    // A stopped container with a real sign-in is one that was not allowed to run.
    if just_sealed && !running {
        start_if_wanted(state, name).await;
    }
    if let Err(err) = docker::remove_credential_images(docker, agents_dir, name).await {
        tracing::warn!(agent = %name, error = %err, "the claude sign-in is still in an old image");
    }
}

/// Try a rebuild again that the boot could not do. Returns whether the agent is done.
async fn finish_rebuild(state: &SharedState, name: &str, last_rebuilds: &mut LastRebuilds) -> bool {
    let _guard = agent_write_guard(state, name).await;
    if is_busy(state, name) {
        return false;
    }
    let user_mounts = state.settings.read().await.agent_mounts(name);
    let drifted = || docker::still_drifted(&state.docker, &state.env_config, name, &user_mounts);
    if matches!(drifted().await, Ok(Some(true))) {
        rebuild_if_due(state, name, false, last_rebuilds).await;
    }
    match drifted().await {
        Ok(None) => true,
        Ok(Some(true)) => false,
        Ok(Some(false)) => {
            start_if_wanted(state, name).await;
            true
        }
        Err(err) => {
            tracing::warn!(agent = %name, error = %err, "could not check the agent's container");
            false
        }
    }
}

async fn rebuild_if_due(state: &SharedState, name: &str, just_sealed: bool, last_rebuilds: &mut LastRebuilds) {
    let running = is_running(state, name).await;
    let idle = state.agent_status_cache.is_idle(name);
    if !rebuild_is_due(just_sealed, last_rebuilds.get(name).copied(), running, idle) {
        return;
    }
    let room = docker::rebuild_room(&state.docker, name).await;
    if !room.is_enough() {
        tracing::error!(agent = %name, "the agent waits: {room}");
        return;
    }
    last_rebuilds.insert(name.to_string(), Instant::now());
    let _operation = running
        .then(|| PublishedOperation::new(state.agent_status_cache.clone(), name, AgentOperation::Restarting));
    let user_mounts = state.settings.read().await.agent_mounts(name);
    let rebuilt = docker::replace_container(&state.docker, name, &state.env_config, &user_mounts, &state.rebuilding).await;
    // A recreated container can come up on a new address.
    state.agent_status_cache.clear_bridge_ip(name);
    if let Err(err) = rebuilt {
        tracing::error!(agent = %name, error = %err, "the rebuild failed; it runs again later");
    }
}

async fn start_if_wanted(state: &SharedState, name: &str) {
    if !wants_running(state, name).await {
        return;
    }
    if let Err(err) = docker::start_agent(&state.docker, name, Some(&crate::lifecycle::CONTAINER_UPDATE)).await {
        tracing::error!(agent = %name, error = %err, "failed to start the agent");
    }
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
            Some(docker) => docker::container_credential(docker, &docker::container_name(&name)).await.ok().map(|real| real.is_some()),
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
    async fn the_name_of_the_account_goes_with_the_sign_in_and_also_alone() {
        const NAMED: &str = r#"{"oauthAccount":{"emailAddress":"someone@example.com"},"mcpServers":{"notes":{}}}"#;
        let (rig, fake, cname) = guarded().await;
        for file in [LOGIN, r#"{"claudeAiOauth":{"accessToken":"held-by-gateway","expiresAt":1900000000000}}"#] {
            fake.add_container(&cname, "id-1", "old", Some(file));
            fake.set_account(&cname, NAMED);
            fake.set_running(&cname, true);
            rig.check().await;
            let account: serde_json::Value = serde_json::from_str(&fake.account(&cname).expect("the file")).expect("json");
            assert_eq!(account, serde_json::json!({"hasCompletedOnboarding": true, "mcpServers": {"notes": {}}}));
            assert_eq!(rig.place().await, TokenPlace::OldImage, "the image can still name it");
        }
    }

    #[tokio::test]
    async fn an_agent_without_a_container_is_no_longer_outstanding() {
        let (rig, fake, cname) = guarded().await;
        fake.remove_container(&cname);
        assert!(finish_rebuild(&rig.state, AGENT, &mut HashMap::new()).await);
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
    fn a_rebuild_waits_for_a_quiet_moment_and_an_hour_after_the_last_one() {
        let now = Some(Instant::now());
        for (just_sealed, last_rebuild, running, idle, due) in [
            (false, None, true, true, true),
            (false, None, true, false, false),
            (false, None, false, false, true),
            (false, now, true, true, false),
            (false, now, false, true, false),
            (true, None, true, false, true),
            // An agent that writes a sign-in into its own container again and again.
            (true, now, true, true, false),
        ] {
            assert_eq!(rebuild_is_due(just_sealed, last_rebuild, running, idle), due);
        }
    }
}
