//! Guest mode: the operator of a host runs this gateway for someone else, so neither its agents nor
//! its clients may reach into the host. `Settings.guest_mode` holds it, and only the host CLI
//! (`vestad guest-mode`) writes it while no vestad runs, so one run never sees two values.

use std::path::Path;

const API_KEY_FILE: &str = "api-key";
const GUEST_KEY_FILE: &str = "guest-key";
/// Random bytes per client key, rendered as 64 hex chars.
const CLIENT_KEY_BYTES: usize = 32;
const OWNER_ONLY_FILE_MODE: u32 = 0o600;

/// The machine name an agent reads in guest mode, in place of the host's own.
const GUEST_HOSTNAME: &str = "vesta";
/// Docker's spelling of "no search domain", in place of the one copied from the host's resolver.
const NO_SEARCH_DOMAIN: &str = ".";

/// The stored value, for the paths that carry no `AgentEnvConfig`.
pub fn enabled() -> bool {
    crate::settings::read_settings().is_some_and(|settings| settings.guest_mode)
}

/// The `VESTAD_HOSTNAME` an agent gets.
pub fn agent_hostname(guest_mode: bool) -> String {
    if guest_mode {
        GUEST_HOSTNAME.to_string()
    } else {
        crate::tunnel::gethostname()
    }
}

/// The `dns_search` of the container that owns an agent's network namespace.
pub fn dns_search(guest_mode: bool) -> Option<Vec<String>> {
    guest_mode.then(|| vec![NO_SEARCH_DOMAIN.to_string()])
}

/// What a client credential proves, by the key that verifies it. Ordered, so the strongest of
/// several presented credentials is the maximum.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Role {
    Guest,
    Operator,
}

/// The keys that prove a client credential. `guest` is set only while guest mode is on.
#[derive(Clone)]
pub(crate) struct ClientKeys {
    pub(crate) operator: String,
    pub(crate) guest: Option<String>,
}

impl ClientKeys {
    /// The keys one vestad run accepts. A guest key left on disk with the mode off opens nothing.
    pub(crate) fn load(config_dir: &Path, operator: String, guest_mode: bool) -> Self {
        let guest = guest_mode.then(|| guest_key(config_dir)).flatten();
        if guest_mode && guest.is_none() {
            tracing::error!("guest mode is on with no guest key; run `vestad guest-mode on` to repair it");
        }
        Self { operator, guest }
    }

    /// Each key with the role it proves, the strongest first.
    pub(crate) fn by_role(&self) -> impl Iterator<Item = (Role, &str)> {
        std::iter::once((Role::Operator, self.operator.as_str()))
            .chain(self.guest.as_deref().map(|key| (Role::Guest, key)))
    }
}

fn read_key(path: &Path) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|key| key.trim().to_string())
        .filter(|key| !key.is_empty())
}

pub(crate) fn api_key(config_dir: &Path) -> Option<String> {
    read_key(&config_dir.join(API_KEY_FILE))
}

pub(crate) fn guest_key(config_dir: &Path) -> Option<String> {
    read_key(&config_dir.join(GUEST_KEY_FILE))
}

/// Replace the operator's key, which ends every session and link made with the old one.
pub(crate) fn write_new_api_key(config_dir: &Path) -> Result<String, String> {
    write_new_key(&config_dir.join(API_KEY_FILE))
}

/// Write a new random key in one step: the file is owner-only before it holds the key, and a
/// failure leaves the old file whole.
fn write_new_key(path: &Path) -> Result<String, String> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    let failed = |err: std::io::Error| format!("failed to write {}: {err}", path.display());
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(failed)?;
    }
    let key = hex::encode(rand::random::<[u8; CLIENT_KEY_BYTES]>());
    let tmp = path.with_extension("tmp");
    remove_file(&tmp)?;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(OWNER_ONLY_FILE_MODE)
        .open(&tmp)
        .map_err(failed)?;
    file.write_all(key.as_bytes()).map_err(failed)?;
    std::fs::rename(&tmp, path).map_err(failed)?;
    Ok(key)
}

/// Delete a file that may not exist. Any other failure is an error: a file that stays would keep
/// what the mode change must end.
fn remove_file(path: &Path) -> Result<(), String> {
    match std::fs::remove_file(path) {
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
            Err(format!("failed to delete {}: {err}", path.display()))
        }
        _ => Ok(()),
    }
}

/// The file steps of turning the mode on, before the caller stores the setting: that write is
/// last, so a run that stops halfway leaves the mode off and the next run does every step again.
/// Each link made before holds the operator's old key, so both keys are new, and what the
/// operator's own use left behind is deleted before a guest can read it.
pub(crate) fn prepare_on(config_dir: &Path) -> Result<(), String> {
    write_new_key(&config_dir.join(GUEST_KEY_FILE))?;
    write_new_api_key(config_dir)?;
    let traces = crate::device_registry::store_files(config_dir)
        .into_iter()
        .chain(crate::user_notification_log::store_files(config_dir))
        .chain([crate::service_keys::store_file(config_dir)]);
    for path in traces {
        remove_file(&path)?;
    }
    Ok(())
}

/// The file steps of turning the mode off, before the caller stores the setting. The guest key
/// goes first, so a run that stops halfway leaves the guest with no access.
pub(crate) fn prepare_off(config_dir: &Path) -> Result<(), String> {
    remove_file(&config_dir.join(GUEST_KEY_FILE))?;
    forget_guest(config_dir)
}

/// End everything the guest's old link opened, and give them a new key.
pub(crate) fn renew_guest_key(config_dir: &Path) -> Result<(), String> {
    write_new_key(&config_dir.join(GUEST_KEY_FILE))?;
    forget_guest(config_dir)
}

/// What stays open after the guest's key ends: the service keys, since a guest can make one that
/// never expires, and the devices, since each phone on the list still receives the messages.
fn forget_guest(config_dir: &Path) -> Result<(), String> {
    let stores = crate::device_registry::store_files(config_dir)
        .into_iter()
        .chain([crate::service_keys::store_file(config_dir)]);
    for path in stores {
        remove_file(&path)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_agent_reads_the_neutral_name_only_in_guest_mode() {
        assert_eq!(agent_hostname(true), "vesta");
        assert_eq!(agent_hostname(false), crate::tunnel::gethostname());
    }

    #[test]
    fn the_host_search_domain_is_overridden_only_in_guest_mode() {
        assert_eq!(dns_search(true), Some(vec![".".to_string()]));
        assert_eq!(dns_search(false), None);
    }

    const TRACE_FILES: [&str; 5] = [
        "devices.json",
        "mobile-devices.json",
        "user-notifications.jsonl",
        "user-notifications-seen",
        "service-keys.json",
    ];

    fn gateway_with_history() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        for name in TRACE_FILES {
            std::fs::write(dir.path().join(name), "{}").expect("write trace");
        }
        std::fs::write(dir.path().join("api-key"), "old-key").expect("write key");
        dir
    }

    fn remaining_traces(config_dir: &Path) -> Vec<&'static str> {
        TRACE_FILES.into_iter().filter(|name| config_dir.join(name).exists()).collect()
    }

    fn mode_of(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).expect("metadata").permissions().mode() & 0o777
    }

    #[test]
    fn turning_on_makes_both_keys_new_and_deletes_every_trace() {
        let dir = gateway_with_history();
        prepare_on(dir.path()).expect("on");

        let (operator, guest) = (api_key(dir.path()).expect("api key"), guest_key(dir.path()).expect("guest key"));
        assert_ne!(operator, "old-key");
        assert_ne!(operator, guest);
        for (name, key) in [("api-key", operator), ("guest-key", guest)] {
            assert_eq!(key.len(), 64, "{name}");
            assert!(key.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)), "{name}");
            assert_eq!(mode_of(&dir.path().join(name)), 0o600, "{name}");
        }
        assert_eq!(remaining_traces(dir.path()), Vec::<&str>::new());
    }

    #[test]
    fn a_run_that_stopped_halfway_is_finished_by_the_next_one() {
        let dir = gateway_with_history();
        // A directory where a file belongs stops the run in the middle.
        let blocked = dir.path().join("user-notifications.jsonl");
        std::fs::remove_file(&blocked).expect("clear");
        std::fs::create_dir(&blocked).expect("block");
        assert!(prepare_on(dir.path()).is_err());
        assert!(dir.path().join("service-keys.json").exists(), "the run stopped before the end");

        std::fs::remove_dir(&blocked).expect("unblock");
        std::fs::write(dir.path().join("guest-key.tmp"), "half").expect("leftover");
        prepare_on(dir.path()).expect("second run");
        assert_eq!(remaining_traces(dir.path()), Vec::<&str>::new());
        assert_eq!(guest_key(dir.path()).expect("guest key").len(), 64);
    }

    #[test]
    fn turning_off_ends_the_guest_with_their_service_keys_and_devices_and_keeps_the_rest() {
        let dir = gateway_with_history();
        std::fs::write(dir.path().join("guest-key"), "guest").expect("write key");
        for _ in 0..2 {
            prepare_off(dir.path()).expect("off");
            assert_eq!(guest_key(dir.path()), None);
            assert_eq!(api_key(dir.path()).as_deref(), Some("old-key"));
            assert_eq!(remaining_traces(dir.path()), &TRACE_FILES[2..4]);
        }
    }

    #[test]
    fn a_new_guest_key_ends_what_the_old_one_opened_and_leaves_the_operator_alone() {
        let dir = gateway_with_history();
        std::fs::write(dir.path().join("guest-key"), "guest").expect("write key");
        renew_guest_key(dir.path()).expect("renew");
        assert_eq!(guest_key(dir.path()).expect("guest key").len(), 64);
        assert_eq!(api_key(dir.path()).as_deref(), Some("old-key"));
        assert_eq!(remaining_traces(dir.path()), &TRACE_FILES[2..4]);
    }

    #[test]
    fn a_guest_key_counts_only_while_the_mode_is_on() {
        let dir = tempfile::tempdir().expect("tempdir");
        let load = |on| ClientKeys::load(dir.path(), "operator".into(), on).guest;
        assert_eq!(load(true), None);
        std::fs::write(dir.path().join("guest-key"), " \n").expect("write key");
        assert_eq!(load(true), None, "an empty key opens nothing");
        std::fs::write(dir.path().join("guest-key"), "guest\n").expect("write key");
        assert_eq!(load(true).as_deref(), Some("guest"));
        assert_eq!(load(false), None);
    }
}
