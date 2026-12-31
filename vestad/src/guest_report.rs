//! What `vestad guest-mode` tells the operator about the agents: what a change of the mode costs or
//! cannot do, before it changes anything, and what an agent needs from the operator after it.

use std::path::Path;

use bollard::Docker;
use serde_json::Value;

use crate::agent_bundle::human_size;
use crate::claude_credential;
use crate::claude_guard::{recorded, stored_wish};
use crate::docker::{self, ModeRebuild};
use crate::settings::UserDesired;

const CLAUDE: &str = "claude";

/// The provider an agent's own config store names.
#[derive(Debug, PartialEq, Eq)]
enum Provider {
    None,
    Claude,
    Other(String),
    Unreadable,
}

impl Provider {
    fn read(config: Option<&str>) -> Self {
        let Some(config) = config else {
            return Self::None;
        };
        let Ok(config) = serde_json::from_str::<Value>(config) else {
            return Self::Unreadable;
        };
        match (&config["provider"], config["provider"]["kind"].as_str()) {
            (Value::Null, _) => Self::None,
            (_, Some(CLAUDE)) => Self::Claude,
            (_, Some(kind)) => Self::Other(kind.to_string()),
            (_, None) => Self::Unreadable,
        }
    }

    /// Why the agent cannot be in guest mode as it is.
    fn problem(&self) -> Option<String> {
        match self {
            Self::None | Self::Claude => None,
            Self::Other(kind) => Some(format!(
                "it uses the provider {kind:?}, whose key stays in its container, where a guest can get it; sign it out, or sign it in to claude"
            )),
            Self::Unreadable => Some("its config is unreadable, so vestad cannot tell whether it holds the key of a provider".into()),
        }
    }
}

/// The most free space the rebuilds need at one moment. They run one after the other, and each new
/// image is made before the old one goes. The order is not known here, so this is the worst one.
fn space_needed(rebuilds: &[ModeRebuild]) -> u64 {
    let stays: u64 = rebuilds.iter().map(|rebuild| rebuild.stays).sum();
    let peak = rebuilds.iter().map(|rebuild| stays - rebuild.stays + rebuild.size).max();
    peak.map_or(0, docker::room_for)
}

/// The rebuilds as text for the operator, or as the reason why they cannot run.
fn describe_rebuilds(rebuilds: &[ModeRebuild], available: Option<u64>) -> Result<String, String> {
    if rebuilds.is_empty() {
        return Ok("no agent needs a rebuild".into());
    }
    let agents: Vec<String> = rebuilds.iter().map(|rebuild| format!("{} ({})", rebuild.name, human_size(rebuild.size))).collect();
    let needed = space_needed(rebuilds);
    let text = format!(
        "agents to rebuild, one after the other: {}\nfree disk space needed: {}, present: {}",
        agents.join(", "),
        human_size(needed),
        available.map_or_else(|| "unknown".to_string(), human_size),
    );
    if available.is_some_and(|available| available >= needed) {
        Ok(text)
    } else {
        Err(format!("{text}\nthe disk has no room for these rebuilds, so nothing was changed; free disk space, then run this again"))
    }
}

/// Print what turning the mode `on` or off does to the agents, and refuse when it cannot work.
pub(crate) fn before_change(on: bool, agents_dir: &Path) -> Result<(), String> {
    if docker::env_file_names(agents_dir).is_empty() {
        return Ok(());
    }
    let unchecked = |e: docker::DockerError| format!("cannot check the agents, so nothing was changed: {e}");
    let docker = docker::connect().map_err(unchecked)?;
    runtime()?.block_on(async {
        if on {
            refuse_other_providers(&docker, agents_dir).await?;
        }
        let rebuilds = docker::rebuilds_for_mode(&docker, agents_dir, on).await.map_err(unchecked)?;
        let available = docker::docker_storage_available_bytes(&docker).await;
        eprintln!("{}", describe_rebuilds(&rebuilds, available)?);
        for ModeRebuild { name, .. } in rebuilds.iter().filter(|_| on) {
            let credential = docker::container_credential(&docker, &docker::container_name(name)).await.map_err(unchecked)?;
            if let Some(advice) = credential.and_then(|credential| credential.advice(crate::time_utils::now_epoch_millis())) {
                eprintln!("{name}: {advice}");
            }
        }
        Ok(())
    })
}

async fn provider_problem(docker: &Docker, name: &str) -> Result<Option<String>, docker::DockerError> {
    let config = docker::read_agent_config(docker, &docker::container_name(name)).await?;
    Ok(Provider::read(config.as_deref()).problem())
}

async fn refuse_other_providers(docker: &Docker, agents_dir: &Path) -> Result<(), String> {
    let mut problems = Vec::new();
    for name in docker::env_file_names(agents_dir) {
        let problem = provider_problem(docker, &name)
            .await
            .map_err(|e| format!("cannot check '{name}', so nothing was changed: {e}"))?;
        problems.extend(problem.map(|problem| format!("{name}: {problem}")));
    }
    if problems.is_empty() {
        return Ok(());
    }
    Err(format!("guest mode supports only the claude provider, so nothing was changed\n{}", problems.join("\n")))
}

/// For `show`: where the Claude token of each agent is, then what the agent needs.
pub(crate) fn agent_lines(agents_dir: &Path) -> Result<Vec<String>, String> {
    let docker = docker::connect().inspect_err(|e| eprintln!("{e}")).ok();
    let settings = crate::settings::read_settings();
    let wanted = |name: &str| stored_wish(settings.as_ref(), name) == UserDesired::Running;
    Ok(runtime()?.block_on(lines(docker.as_ref(), agents_dir, &wanted)))
}

async fn lines(docker: Option<&Docker>, agents_dir: &Path, wanted: &dyn Fn(&str) -> bool) -> Vec<String> {
    let mut lines = Vec::new();
    let reasons = recorded(agents_dir);
    let known = docker::env_file_names(agents_dir);
    for (name, place) in crate::claude_guard::token_places(docker, agents_dir).await {
        lines.push(format!("{name}: {place}"));
        let held = claude_credential::load(agents_dir, &name).ok().flatten();
        if let Some(advice) = held.and_then(|held| held.advice(crate::time_utils::now_epoch_millis())) {
            lines.push(format!("{name}: {advice}"));
        }
        let Some(docker) = docker else { continue };
        if let Ok(Some(problem)) = provider_problem(docker, &name).await {
            lines.push(format!("{name}: {problem}"));
        }
        let is_down = docker::find_container(docker, &name).await.is_ok_and(|found| !found.is_some_and(|found| found.running));
        if is_down && known.contains(&name) && wanted(&name) {
            let reason = reasons.get(&name).map_or("vestad has recorded no reason yet", String::as_str);
            lines.push(format!("{name}: it should run but does not, and vestad tries again; {reason}"));
        }
    }
    lines
}

pub(crate) fn runtime() -> Result<tokio::runtime::Runtime, String> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("failed to start the runtime: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake_docker::FakeDocker;

    const GB: u64 = 1024 * 1024 * 1024;

    fn rebuild(name: &str, size: u64, stays: u64) -> ModeRebuild {
        ModeRebuild { name: name.into(), size, stays }
    }

    #[test]
    fn the_space_needed_is_the_worst_moment_of_the_rebuilds() {
        assert_eq!(space_needed(&[]), 0);
        // Each old image goes, so only the largest agent counts.
        assert_eq!(space_needed(&[rebuild("a", 6 * GB, 0), rebuild("b", 2 * GB, 0)]), docker::room_for(6 * GB));
        // The base image of `a` stays, so it is still there when `b` is made last.
        assert_eq!(space_needed(&[rebuild("a", 6 * GB, 5 * GB), rebuild("b", 4 * GB, 0)]), docker::room_for(9 * GB));
    }

    #[test]
    fn a_change_that_does_not_fit_is_refused_with_its_numbers() {
        let rebuilds = [rebuild("scout", 6 * GB, 0), rebuild("nova", 2 * GB, 0)];
        let fits = describe_rebuilds(&rebuilds, Some(7 * GB)).expect("it fits");
        assert!(fits.contains("scout (6.0 GB), nova (2.0 GB)") && fits.contains("needed: 6.5 GB, present: 7.0 GB"), "{fits}");
        for available in [Some(6 * GB), None] {
            let refused = describe_rebuilds(&rebuilds, available).expect_err("it does not fit");
            assert!(refused.contains("nothing was changed") && refused.contains("scout"), "{refused}");
        }
        assert!(describe_rebuilds(&[], None).is_ok());
    }

    #[test]
    fn only_claude_or_no_provider_can_be_in_guest_mode() {
        for (config, provider) in [
            (None, Provider::None),
            (Some("{}"), Provider::None),
            (Some(r#"{"provider":null}"#), Provider::None),
            (Some(r#"{"provider":{"kind":"claude"}}"#), Provider::Claude),
            (Some(r#"{"provider":{"kind":"openrouter","key":"secret"}}"#), Provider::Other("openrouter".into())),
            (Some(r#"{"provider":{}}"#), Provider::Unreadable),
            (Some(""), Provider::Unreadable),
        ] {
            assert_eq!(Provider::read(config), provider, "{config:?}");
        }
        assert_eq!(Provider::Claude.problem().or(Provider::None.problem()), None);
        assert!(Provider::Unreadable.problem().is_some());
    }

    #[tokio::test]
    async fn an_agent_on_another_provider_refuses_the_mode_and_shows_in_the_report() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("scout.env"), "").expect("env file");
        let fake = FakeDocker::default();
        let cname = docker::container_name("scout");
        fake.add_container(&cname, "id-1", "image", None);
        let docker = fake.client().await;
        assert_eq!(refuse_other_providers(&docker, dir.path()).await, Ok(()), "no config yet");

        fake.set_config(&cname, r#"{"provider":{"kind":"zai","key":"secret"}}"#);
        let refused = refuse_other_providers(&docker, dir.path()).await.expect_err("refused");
        assert!(refused.contains("scout: it uses the provider \"zai\"") && !refused.contains("secret"), "{refused}");

        let login = r#"{"claudeAiOauth":{"accessToken":"a","refreshToken":"r","expiresAt":1}}"#;
        std::fs::write(dir.path().join("scout.claude.json"), login).expect("a held login");
        std::fs::write(dir.path().join("unfinished.json"), r#"{"scout":"no room"}"#).expect("a reason");
        let report = lines(Some(&docker), dir.path(), &|_| true).await.join("\n");
        for part in ["on the host", "has expired", "\"zai\"", "scout: it should run but does not, and vestad tries again; no room"] {
            assert!(report.contains(part), "{part}: {report}");
        }
        assert!(!lines(Some(&docker), dir.path(), &|_| false).await.join("\n").contains("should run"), "the user stopped it");
        fake.set_running(&cname, true);
        assert!(!lines(Some(&docker), dir.path(), &|_| true).await.join("\n").contains("should run"));
    }
}
