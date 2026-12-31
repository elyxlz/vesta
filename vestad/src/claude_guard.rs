//! The watch over the agents after a boot. One rule: an agent that should run and does not is tried
//! again until it does, whatever step failed, and `vestad guest-mode show` names it with the reason.
//! In guest mode it also keeps the Claude sign-in out of the containers: each move out of one can
//! fail or stop halfway (`docker.rs` does the parts), so this repeats it until no container, image,
//! or container log of an agent holds the sign-in.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use bollard::Docker;

use crate::agent_status::PublishedOperation;
use crate::claude_credential::{self as credential, Held};
use crate::claude_residue::{self, TokenPlace};
use crate::docker::{self, AgentOperation, Seal};
use crate::settings::{Settings, UserDesired};
use crate::state::{agent_write_guard, SharedState};

const CHECK_INTERVAL: Duration = Duration::from_mins(5);
/// A rebuild stops the agent while it runs, and an agent can cause one by what it writes, so one
/// agent gets at most one in this time.
const REBUILD_INTERVAL: Duration = Duration::from_hours(1);
/// No agent's own file has this name: those all start with the agent's name and a dot.
const UNFINISHED_FILE: &str = "unfinished.json";

/// The agents that are not where they belong, each with the reason.
pub(crate) type Unfinished = BTreeMap<String, String>;

/// When the watch last rebuilt each agent, or tried to.
type LastRebuilds = HashMap<String, Instant>;

/// Check the agents now and then again: in guest mode all of them for the life of the daemon, else
/// the ones the boot left `unfinished`, until none is.
pub(crate) async fn run(state: SharedState, mut unfinished: Unfinished) {
    let guest_mode = state.env_config.guest_mode;
    let agents_dir = &state.env_config.agents_dir;
    let mut last_rebuilds = LastRebuilds::new();
    if !guest_mode {
        forget_sign_outs(agents_dir);
    }
    while guest_mode || !unfinished.is_empty() {
        if guest_mode {
            record(agents_dir, &unfinished);
        }
        let mut names = if guest_mode { claude_residue::agent_names(agents_dir) } else { BTreeSet::new() };
        names.extend(unfinished.keys().cloned());
        for name in names {
            check(&state, &name, &mut unfinished, &mut last_rebuilds).await;
        }
        if guest_mode {
            record(agents_dir, &unfinished);
        }
        tokio::time::sleep(CHECK_INTERVAL).await;
    }
}

/// With the mode off each agent keeps its own sign-in, so an old sign-out must not end a later one.
fn forget_sign_outs(agents_dir: &Path) {
    for name in docker::env_file_names(agents_dir) {
        if credential::held(agents_dir, &name) == Ok(Held::SignedOut) {
            if let Err(err) = credential::store(agents_dir, &name, &Held::Nothing) {
                tracing::warn!(agent = %name, error = %err, "an old sign-out stays on record");
            }
        }
    }
}

fn unfinished_path(agents_dir: &Path) -> PathBuf {
    agents_dir.join(UNFINISHED_FILE)
}

/// Keep the reasons for `vestad guest-mode show`, which is another process.
fn record(agents_dir: &Path, unfinished: &Unfinished) {
    let text = serde_json::json!(unfinished).to_string();
    if let Err(err) = credential::write_host_file(&unfinished_path(agents_dir), &text) {
        tracing::warn!(error = %err, "could not record which agents are down");
    }
}

/// The reasons of the last check. A caller checks first that the agent is still down.
pub(crate) fn recorded(agents_dir: &Path) -> Unfinished {
    let text = credential::read_host_file(&unfinished_path(agents_dir)).ok().flatten();
    text.and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default()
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

/// Bring one agent to where it belongs, and keep in `unfinished` why it is not there yet.
async fn check(state: &SharedState, name: &str, unfinished: &mut Unfinished, last_rebuilds: &mut LastRebuilds) {
    let _guard = agent_write_guard(state, name).await;
    if is_busy(state, name) || is_shutting_down(state) {
        return;
    }
    let before = unfinished.remove(name);
    if let Err(reason) = converge(state, name, before.as_deref(), last_rebuilds).await {
        if before.as_ref() != Some(&reason) {
            tracing::error!(agent = %name, %reason, "the agent is not where it belongs; vestad tries again");
        }
        unfinished.insert(name.to_string(), reason);
    }
}

/// The steps of `check`. An error is the reason why the agent is not where it belongs. `before` is
/// the reason of the last time, if there was one.
async fn converge(state: &SharedState, name: &str, before: Option<&str>, last_rebuilds: &mut LastRebuilds) -> Result<(), String> {
    let (docker, env_config) = (&state.docker, &state.env_config);
    let agents_dir = &env_config.agents_dir;
    let user_mounts = state.settings.read().await.agent_mounts(name);
    let wanted = wants_running(state, name).await;
    let found = match docker::find_container(docker, name).await.map_err(|err| err.to_string())? {
        // One with a reason is the boot's own: it was made, and its start failed.
        Some(found) if found.in_the_making && before.is_none() => return Ok(()),
        Some(found) => Some(found),
        // No env file: a deleted agent, of which only an old image can be left.
        None if !docker::env_file_names(agents_dir).iter().any(|known| known == name) => None,
        None => {
            Box::pin(docker::resume_rebuild(docker, env_config, name, &user_mounts)).await.map_err(|err| err.to_string())?;
            docker::find_container(docker, name).await.map_err(|err| err.to_string())?
        }
    };

    let mut rebuild_problem = None;
    if let Some(found) = found {
        let just_sealed = env_config.guest_mode && seal(state, name, found.running).await?;
        // A running agent is rebuilt for a wrong container only when the boot could not do it.
        let drifted = (before.is_some() || (wanted && !found.running))
            && docker::still_drifted(docker, env_config, name, &user_mounts).await.map_err(|err| err.to_string())? == Some(true);
        let holds_residue = env_config.guest_mode
            && docker::container_awaits_rebuild(docker, agents_dir, name).await.map_err(|err| err.to_string())?;
        if drifted || holds_residue {
            let rebuilt = rebuild_if_due(state, name, just_sealed, last_rebuilds).await;
            rebuild_problem = rebuilt.err().map(|wait| wait.unwrap_or_else(|| before.unwrap_or("it waits for its rebuild").to_string()));
        }
        if wanted && !is_running(state, name).await {
            let started = docker::start_agent(docker, name, Some(&crate::lifecycle::CONTAINER_UPDATE)).await;
            started.map_err(|err| rebuild_problem.clone().unwrap_or_else(|| err.to_string()))?;
        }
        rebuild_problem = rebuild_problem.filter(|_| drifted);
    }
    if env_config.guest_mode {
        if let Err(err) = docker::remove_credential_images(docker, agents_dir, name).await {
            tracing::warn!(agent = %name, error = %err, "the claude sign-in is still in an old image");
        }
    }
    rebuild_problem.map_or(Ok(()), Err)
}

/// Take a Claude sign-in out of the container. Returns whether there was one.
async fn seal(state: &SharedState, name: &str, running: bool) -> Result<bool, String> {
    let sealed =
        docker::seal_claude_credential(&state.docker, &state.env_config.agents_dir, name, &docker::container_name(name)).await;
    match sealed {
        Ok(Seal::Unchanged) => Ok(false),
        Ok(Seal::Removed) => Ok(true),
        // A guest can ask the agent for the token at any moment, and a leak cannot be undone. A
        // stopped agent is visible, and starts again when the move works.
        Ok(Seal::StillInside(err)) => {
            if running {
                if let Err(err) = docker::stop_agent(&state.docker, name).await {
                    tracing::error!(agent = %name, error = %err, "failed to stop the agent");
                }
            }
            Err(format!("its container still holds a claude sign-in, and the move to the gateway failed: {err}"))
        }
        Err(err) => Err(format!("vestad could not check its container for a claude sign-in: {err}")),
    }
}

async fn is_running(state: &SharedState, name: &str) -> bool {
    docker::container_status(&state.docker, &docker::container_name(name)).await == docker::ContainerStatus::Running
}

/// An error is a rebuild that did not happen, with the reason when it is a new one.
async fn rebuild_if_due(
    state: &SharedState,
    name: &str,
    just_sealed: bool,
    last_rebuilds: &mut LastRebuilds,
) -> Result<(), Option<String>> {
    let running = is_running(state, name).await;
    let idle = state.agent_status_cache.is_idle(name);
    if !rebuild_is_due(just_sealed, last_rebuilds.get(name).copied(), running, idle) {
        return Err(None);
    }
    let room = docker::rebuild_room(&state.docker, name).await;
    if !room.is_enough() {
        return Err(Some(room.to_string()));
    }
    last_rebuilds.insert(name.to_string(), Instant::now());
    let _operation = running
        .then(|| PublishedOperation::new(state.agent_status_cache.clone(), name, AgentOperation::Restarting));
    let user_mounts = state.settings.read().await.agent_mounts(name);
    let rebuilt = docker::replace_container(&state.docker, name, &state.env_config, &user_mounts, &state.rebuilding).await;
    // A recreated container can come up on a new address.
    state.agent_status_cache.clear_bridge_ip(name);
    rebuilt.map_err(|err| Some(format!("its rebuild failed: {err}")))
}

async fn wants_running(state: &SharedState, name: &str) -> bool {
    stored_wish(Some(&*state.settings.read().await), name) == UserDesired::Running
}

/// Whether the user wants an agent to run. One that no setting names runs.
pub(crate) fn stored_wish(settings: Option<&Settings>, name: &str) -> UserDesired {
    settings.and_then(|settings| settings.agents.get(name)).map_or(UserDesired::Running, |agent| agent.user_desired)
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
            credential::load(agents_dir, &name).ok().map(|held| held.is_some()),
        );
        places.push((name, place));
    }
    places
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake_docker::FakeDocker;
    use crate::guest_access_tests::{rig_with, Rig, AGENT, OPERATOR_KEY};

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
            self.check_again(&mut Unfinished::new()).await;
        }

        async fn check_again(&self, unfinished: &mut Unfinished) {
            check(&self.state, AGENT, unfinished, &mut HashMap::new()).await;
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
    async fn a_start_that_fails_is_tried_again_and_its_reason_is_kept() {
        let (rig, fake, cname) = guarded().await;
        fake.set_running(&cname, false);
        fake.refuse_starts(true);
        let mut unfinished = Unfinished::new();
        for _ in 0..2 {
            rig.check_again(&mut unfinished).await;
            assert!(!fake.is_running(&cname));
            assert!(unfinished.contains_key(AGENT));
        }
        record(&rig.state.env_config.agents_dir, &unfinished);
        assert_eq!(recorded(&rig.state.env_config.agents_dir), unfinished);

        fake.refuse_starts(false);
        rig.check_again(&mut unfinished).await;
        assert!(fake.is_running(&cname));
    }

    #[tokio::test]
    async fn a_new_container_whose_first_start_failed_is_not_forgotten() {
        let (rig, fake, cname) = guarded().await;
        fake.set_running(&cname, false);
        fake.set_created_now(&cname);
        rig.check().await;
        assert!(!fake.is_running(&cname), "what makes it starts it");
        rig.check_again(&mut Unfinished::from([(AGENT.to_string(), "the start failed".to_string())])).await;
        assert!(fake.is_running(&cname));
    }

    #[tokio::test]
    async fn an_image_from_before_a_restore_never_comes_back() {
        let fake = FakeDocker::default();
        let cname = docker::container_name(AGENT);
        fake.add_image(&format!("vesta-rebuild-{}:{AGENT}_1785000000", crate::paths::current_user()), None);
        let client = fake.client().await;
        let rig = rig_with(false, |state| state.docker = client).await;
        docker::outdate_snapshots(&rig.state.env_config.agents_dir, AGENT).expect("a restore begins");
        let mut unfinished = Unfinished::from([(AGENT.to_string(), "the restore failed".to_string())]);
        rig.check_again(&mut unfinished).await;
        assert!(unfinished[AGENT].contains("restore a backup"), "{unfinished:?}");

        let later = crate::time_utils::now_epoch_secs() + 10;
        fake.add_image(&format!("vesta-rebuild-{}:{AGENT}_{later}", crate::paths::current_user()), None);
        rig.check_again(&mut unfinished).await;
        assert!(fake.is_running(&cname), "a rebuild after the restore is finished as before");
    }

    #[tokio::test]
    async fn an_agent_with_no_container_can_be_deleted() {
        let fake = FakeDocker::default();
        fake.add_image(&format!("vesta-rebuild-{}:{AGENT}_1785000000", crate::paths::current_user()), None);
        let client = fake.client().await;
        let rig = rig_with(true, |state| state.docker = client).await;
        let agents_dir = &rig.state.env_config.agents_dir;
        docker::outdate_snapshots(agents_dir, AGENT).expect("a restore begins");
        docker::destroy_agent(&rig.state.docker, AGENT, agents_dir).await.expect("delete");
        assert_eq!((fake.images().len(), std::fs::read_dir(agents_dir).expect("dir").count()), (0, 0));
        let again = docker::destroy_agent(&rig.state.docker, AGENT, agents_dir).await;
        assert!(matches!(again, Err(docker::DockerError::NotFound(_))));
    }

    #[tokio::test]
    async fn a_rebuild_that_left_no_container_is_finished_without_a_boot() {
        let fake = FakeDocker::default();
        let cname = docker::container_name(AGENT);
        let snapshot = format!("vesta-rebuild-{}:{AGENT}_1785000000", crate::paths::current_user());
        fake.add_image(&snapshot, None);
        fake.refuse_creates(true);
        let client = fake.client().await;
        let rig = rig_with(false, |state| state.docker = client).await;

        let mut unfinished = Unfinished::from([(AGENT.to_string(), "the boot failed".to_string())]);
        rig.check_again(&mut unfinished).await;
        assert!(unfinished[AGENT].contains("its rebuild stopped halfway"), "{unfinished:?}");
        assert_eq!(fake.images(), [snapshot.as_str()], "the only copy of the agent stays");

        fake.refuse_creates(false);
        rig.check_again(&mut unfinished).await;
        assert!(fake.is_running(&cname));
    }

    #[tokio::test]
    async fn an_agent_with_no_container_and_no_image_is_named_until_it_is_deleted() {
        let (rig, fake, cname) = guarded().await;
        fake.remove_container(&cname);
        let mut unfinished = Unfinished::new();
        rig.check_again(&mut unfinished).await;
        assert!(unfinished[AGENT].contains("restore a backup"), "{unfinished:?}");

        std::fs::remove_file(rig.state.env_config.agents_dir.join(format!("{AGENT}.env"))).expect("delete");
        rig.check_again(&mut unfinished).await;
        assert!(unfinished.is_empty());
    }

    #[tokio::test]
    async fn a_sign_out_wins_over_a_sign_in_that_is_still_in_the_container() {
        let (rig, fake, cname) = guarded().await;
        fake.set_writable(false);
        rig.check().await;
        assert!(!fake.is_running(&cname));
        let (_, reply) = rig.send("DELETE", &format!("/agents/{AGENT}/provider"), OPERATOR_KEY, serde_json::Value::Null).await;
        assert!(reply["error"].as_str().is_some_and(|error| error.starts_with("the gateway deleted the claude token")), "{reply}");

        fake.set_writable(true);
        rig.check().await;
        assert_eq!(fake.file(&cname).as_deref(), Some("{}"));
        assert_eq!(credential::held(&rig.state.env_config.agents_dir, AGENT), Ok(Held::SignedOut));
        assert!(fake.is_running(&cname));

        forget_sign_outs(&rig.state.env_config.agents_dir);
        assert_eq!(credential::held(&rig.state.env_config.agents_dir, AGENT), Ok(Held::Nothing));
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
