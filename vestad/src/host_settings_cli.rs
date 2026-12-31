//! `vestad backup-dir`, `vestad docker-socket`, and `vestad guest-mode`: the settings in
//! settings.json that only the operator writes, from the host.
//! A change writes the setting while no vestad runs, so one daemon run never sees two values and
//! never saves its old copy of the settings over the new one.

use std::path::{Path, PathBuf};

use crate::guest_mode;

#[derive(clap::Subcommand, Debug)]
pub enum HostSettingAction {
    /// Print the value in effect
    Show,
    /// Store a new value
    Set {
        /// The new value
        value: String,
    },
    /// Go back to the default
    Reset,
}

#[derive(clap::Subcommand, Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuestModeAction {
    /// Print whether guest mode is on
    Show,
    /// Isolate this gateway's agents and clients from the host, and print the guest's link
    On,
    /// Print the guest's link
    Link,
    /// Make a new guest link; the old link, its sessions, and every service key stop working, and the agents restart
    NewLink,
    /// Go back to a gateway its own user operates; the guest's link stops working and host folder grants are dropped
    Off,
}

/// Whether moving the repo root from `current` to `target` can go ahead. Repos already in
/// `current` must be moved by hand first: restic finds a repo only by its path, so leaving them
/// behind would empty every agent's restore list.
fn plan_backup_dir(current: &Path, current_has_repos: bool, target: &Path) -> Result<bool, String> {
    if current == target {
        return Ok(false);
    }
    if current_has_repos {
        return Err(format!(
            "backups exist in {current}; move them first: vestad stop && mkdir -p {target} && mv {current}/* {target}/",
            current = current.display(),
            target = target.display(),
        ));
    }
    Ok(true)
}

/// Whether switching the daemon from `current` to `target` can go ahead. Agents live on the
/// daemon that created them, so a switch with agents present would strand every one of them.
fn plan_docker_socket(current: &str, agent_count: usize, target: &str) -> Result<bool, String> {
    if current == target {
        return Ok(false);
    }
    if agent_count > 0 {
        return Err(format!(
            "{agent_count} agent(s) live on the daemon at {current}; changing the socket would strand them. Export or delete them first."
        ));
    }
    Ok(true)
}

fn has_entries(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|mut entries| entries.next().is_some())
}

/// Apply the change while no vestad runs: a systemd service is stopped and started again, and
/// the `vestad.pid` lock every running vestad holds proves no other one (a `--standalone` run)
/// is up to save its old copy of the settings over the new value.
fn apply_with_vestad_stopped(
    change: impl FnOnce(&mut crate::settings::Settings) -> Result<(), String>,
) -> Result<(), String> {
    let was_active = crate::systemd::is_active();
    if was_active {
        crate::systemd::stop()?;
    }
    let written = write_under_vestad_lock(change);
    if was_active {
        crate::systemd::start()?;
        crate::systemd::wait_for_start()?;
    } else if written.is_ok() {
        eprintln!("vestad is not running; it uses the new value when it starts (run `vestad`).");
    }
    written
}

/// The setting is stored only after `change` succeeds, so files that belong to it change first.
fn write_under_vestad_lock(
    change: impl FnOnce(&mut crate::settings::Settings) -> Result<(), String>,
) -> Result<(), String> {
    let _lock = crate::serve::acquire_pid_lock(&crate::paths::config_dir_or_relative()).map_err(|err| {
        format!("{err}; stop the vestad running outside systemd (`vestad serve --standalone`), then run this again")
    })?;
    let mut settings = crate::settings::load_settings();
    change(&mut settings)?;
    crate::settings::write_settings(&settings)
}

pub fn run_backup_dir(action: HostSettingAction) -> Result<String, String> {
    let current = crate::restic::repo_root();
    let stored = match action {
        HostSettingAction::Show => return Ok(current.display().to_string()),
        HostSettingAction::Reset => None,
        HostSettingAction::Set { value } => {
            let dir = PathBuf::from(value);
            if !dir.is_absolute() {
                return Err(format!("{} is not an absolute path", dir.display()));
            }
            if !dir.is_dir() {
                return Err(format!(
                    "{} is not a directory; create it (and mount its disk) first",
                    dir.display()
                ));
            }
            Some(dir)
        }
    };
    let target = crate::restic::repo_root_for(stored.clone());
    if plan_backup_dir(&current, has_entries(&current), &target)? {
        apply_with_vestad_stopped(|settings| {
            settings.backup.repo_dir = stored;
            Ok(())
        })?;
    }
    Ok(format!("backups go to {}", target.display()))
}

pub fn run_docker_socket(action: HostSettingAction, agents_dir: &Path) -> Result<String, String> {
    let stored_now = crate::settings::read_settings().and_then(|settings| settings.docker_socket);
    let current = crate::docker::socket_or_default(stored_now.as_deref()).to_string();
    let stored = match action {
        HostSettingAction::Show => return Ok(current),
        HostSettingAction::Reset => None,
        HostSettingAction::Set { value } => Some(value),
    };
    let target = crate::docker::socket_for(stored.as_deref()).map_err(|e| e.to_string())?;
    let agent_count = crate::docker::env_file_names(agents_dir).len();
    if plan_docker_socket(&current, agent_count, &target)? {
        let socket_path = crate::docker::socket_file(&target);
        if !socket_path.exists() {
            return Err(format!(
                "no docker socket at {}; start that docker daemon first",
                socket_path.display()
            ));
        }
        apply_with_vestad_stopped(|settings| {
            settings.docker_socket = stored;
            Ok(())
        })?;
    }
    Ok(format!("vestad talks to docker at {target}"))
}

/// Whether the mode is on, then what the operator must know of each agent.
fn guest_mode_report(is_on: bool, agents_dir: &Path) -> Result<String, String> {
    if !is_on {
        return Ok("guest mode is off".into());
    }
    let lines = crate::guest_report::agent_lines(agents_dir)?.into_iter().map(|line| format!("\n{line}"));
    Ok(std::iter::once("guest mode is on".to_string()).chain(lines).collect())
}

/// The stdout of the command, if it has one: `on` before the first start has a link for nobody yet.
pub fn run_guest_mode(action: GuestModeAction, config_dir: &Path) -> Result<Option<String>, String> {
    let is_on = guest_mode::enabled();
    match action {
        GuestModeAction::Show => guest_mode_report(is_on, &config_dir.join("agents")).map(Some),
        GuestModeAction::On => {
            // On with no guest key is a run that never finished, so it does every step again.
            if !is_on || guest_mode::guest_key(config_dir).is_none() {
                refuse_paired_gateway(config_dir)?;
                crate::guest_report::before_change(true, &config_dir.join("agents"))?;
                apply_with_vestad_stopped(|settings| {
                    guest_mode::prepare_on(config_dir)?;
                    settings.guest_mode = true;
                    Ok(())
                })?;
                eprintln!("guest mode is on; every link and session made before it stopped working.");
            }
            let link = guest_link(config_dir)?;
            if link.is_none() {
                eprintln!("no public url yet; run `vestad guest-mode link` when the gateway has one.");
            }
            Ok(link)
        }
        GuestModeAction::Link | GuestModeAction::NewLink => {
            if !is_on {
                return Err("guest mode is off, so there is no guest link".into());
            }
            if action == GuestModeAction::NewLink {
                apply_with_vestad_stopped(|settings| {
                    guest_mode::renew_guest_key(config_dir)?;
                    settings.services.clear();
                    if let Err(err) = stop_agents(&config_dir.join("agents")) {
                        eprintln!("warning: an agent that still runs needs a restart before its services open again: {err}");
                    }
                    Ok(())
                })?;
                eprintln!(
                    "the old guest link, its sessions, and every service key stopped working.\n\
                     every page and service of the agents is closed; each running agent restarts with vestad, and opens its own again when it is up."
                );
            }
            guest_link(config_dir)?.map(Some).ok_or_else(|| {
                "the gateway has no public url; start it with a tunnel or --expose-lan first, then run `vestad guest-mode link`".into()
            })
        }
        GuestModeAction::Off => {
            // A guest key left by a run that stopped halfway is cleared too.
            if is_on || guest_mode::guest_key(config_dir).is_some() {
                crate::guest_report::before_change(false, &config_dir.join("agents"))?;
                let mut dropped = Vec::new();
                let ended = apply_with_vestad_stopped(|settings| {
                    guest_mode::prepare_off(config_dir)?;
                    dropped = settings.end_guest_mode();
                    Ok(())
                });
                if !dropped.is_empty() {
                    eprintln!(
                        "these host folder grants ended, because the guest controlled the agents; give a folder again only to an agent you trust:\n  {}",
                        dropped.join("\n  ")
                    );
                }
                ended?;
            }
            Ok(Some("guest mode is off".into()))
        }
    }
}

/// Stop what a vestad that did not end cleanly left running. A daemon of an agent registers its
/// service when it starts, so an agent that kept running would never open its services again; the
/// next vestad starts each agent that should run.
fn stop_agents(agents_dir: &Path) -> Result<(), String> {
    if crate::docker::env_file_names(agents_dir).is_empty() {
        return Ok(());
    }
    let docker = crate::docker::connect().map_err(|e| e.to_string())?;
    crate::guest_report::runtime()?.block_on(crate::docker::stop_all_agents(&docker));
    Ok(())
}

/// The pairing with Vesta Cloud is made with the api key, which turning guest mode on replaces.
fn refuse_paired_gateway(config_dir: &Path) -> Result<(), String> {
    if crate::is_cloud_managed() || crate::vesta_cloud::load_vesta_cloud_account(config_dir).is_some() {
        return Err("this gateway is paired with Vesta Cloud; guest mode would break the pairing. Run `vestad vesta-cloud logout` first".into());
    }
    Ok(())
}

/// The connect link with the guest's key, `None` while the gateway has no public url. It warns of a
/// link on the LAN: its certificate is self-signed, which the mobile app refuses.
fn guest_link(config_dir: &Path) -> Result<Option<String>, String> {
    let key = guest_mode::guest_key(config_dir)
        .ok_or("the guest key is missing; run `vestad guest-mode on` to make a new one")?;
    let tunnel_url = crate::tunnel::get_tunnel_config(config_dir).map(|tunnel| tunnel.url());
    let lan_url = crate::status::Status::load(config_dir).and_then(|status| status.lan_url);
    if tunnel_url.is_none() && lan_url.is_some() {
        eprintln!("warning: this link works only on your local network, and the mobile app refuses it; run `vestad connect`, then `vestad guest-mode link`, for one that works everywhere.");
    }
    Ok(crate::docker::vestad_public_url(tunnel_url.as_deref(), lan_url.as_deref())
        .map(|base_url| crate::status::connect_link(base_url, &key)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_running_vestads_pid_lock_blocks_the_setter() {
        let dir = tempfile::tempdir().unwrap();
        let _running = crate::serve::acquire_pid_lock(dir.path()).unwrap();
        assert!(crate::serve::acquire_pid_lock(dir.path()).is_err());
    }

    #[test]
    fn backup_dir_moves_when_the_current_root_holds_no_repos() {
        assert_eq!(
            plan_backup_dir(Path::new("/a"), false, Path::new("/b")),
            Ok(true)
        );
    }

    #[test]
    fn backup_dir_refuses_to_leave_repos_behind_and_names_the_move() {
        let err = plan_backup_dir(Path::new("/a"), true, Path::new("/b")).unwrap_err();
        assert!(err.contains("mv /a/* /b/"));
    }

    #[test]
    fn backup_dir_to_the_same_root_is_a_no_op_even_with_repos() {
        assert_eq!(
            plan_backup_dir(Path::new("/a"), true, Path::new("/a")),
            Ok(false)
        );
    }

    #[test]
    fn docker_socket_switches_when_no_agents_exist() {
        assert_eq!(
            plan_docker_socket("unix:///a.sock", 0, "unix:///b.sock"),
            Ok(true)
        );
    }

    #[test]
    fn docker_socket_refuses_to_strand_agents() {
        let err = plan_docker_socket("unix:///a.sock", 2, "unix:///b.sock").unwrap_err();
        assert!(err.contains("2 agent(s)"));
    }

    #[test]
    fn docker_socket_to_the_same_daemon_is_a_no_op_even_with_agents() {
        assert_eq!(
            plan_docker_socket("unix:///a.sock", 2, "unix:///a.sock"),
            Ok(false)
        );
    }
}
