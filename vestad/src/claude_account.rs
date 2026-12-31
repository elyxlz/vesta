//! What the Claude CLI writes about the account behind a sign-in, outside the credentials file: the
//! name, the email, and the organization. It goes when the sign-in leaves the container. Decisions
//! only: Docker lives in `docker.rs`.

use serde_json::{json, Map, Value};

/// The home of the CLI in a container. Every path here is relative to it.
pub(crate) const HOME: &str = "/root";
pub(crate) const CONFIG_FILE: &str = ".claude.json";
/// The copy of an older CLI, beside the file.
const OLD_COPY: &str = ".claude.json.backup";
const COPIES_DIR: &str = ".claude/backups";
/// Reports the CLI could not send, and what it cached for them. Each names the account.
const REPORT_DIRS: [&str; 2] = [".claude/telemetry", ".claude/statsig"];
const ACCOUNT_KEY: &str = "oauthAccount";

/// What an agent can have set in the file itself. The rest is the account, caches, and counters.
const KEPT_KEYS: [&str; 1] = ["mcpServers"];
const KEPT_PROJECT_KEYS: [&str; 6] = [
    "mcpServers",
    "enabledMcpjsonServers",
    "disabledMcpjsonServers",
    "allowedTools",
    "hasTrustDialogAccepted",
    "hasCompletedProjectOnboarding",
];

/// Where the account can be named, as paths in a container.
pub(crate) fn places() -> impl Iterator<Item = String> {
    [CONFIG_FILE, OLD_COPY, COPIES_DIR].into_iter().map(|place| format!("{HOME}/{place}"))
}

/// Whether an archive of one of those places names an account.
pub(crate) fn is_named_in(archive: &[u8]) -> bool {
    archive.windows(ACCOUNT_KEY.len()).any(|part| part == ACCOUNT_KEY.as_bytes())
}

fn kept(from: &Value, keys: &[&str]) -> Map<String, Value> {
    keys.iter()
        .filter_map(|key| Some(((*key).to_string(), from.get(key)?.clone())))
        .collect()
}

/// The CLI's file without the account: what core writes at a sign-in, and the agent's own settings.
pub(crate) fn without_account(config: &str) -> String {
    let config: Value = serde_json::from_str(config).unwrap_or_default();
    let mut clean = kept(&config, &KEPT_KEYS);
    clean.insert("hasCompletedOnboarding".into(), json!(true));
    let projects: Map<String, Value> = config["projects"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(path, project)| (path.clone(), kept(project, &KEPT_PROJECT_KEYS)))
        .filter(|(_, project)| !project.is_empty())
        .map(|(path, project)| (path, Value::Object(project)))
        .collect();
    if !projects.is_empty() {
        clean.insert("projects".into(), Value::Object(projects));
    }
    Value::Object(clean).to_string()
}

/// The archive that takes the account out of a container when Docker unpacks it in `HOME`. Docker
/// replaces a folder with a file of the same name, so a file and then a folder leave it empty.
pub(crate) fn clean_archive(clean_config: &str) -> std::io::Result<Vec<u8>> {
    const FILE_MODE: u32 = 0o600;
    const DIR_MODE: u32 = 0o700;
    let mut archive = tar::Builder::new(Vec::new());
    let mut add = |path: &str, kind: tar::EntryType, content: &str| {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(kind);
        header.set_mode(if kind.is_dir() { DIR_MODE } else { FILE_MODE });
        header.set_size(content.len() as u64);
        archive.append_data(&mut header, path, content.as_bytes())
    };
    for file in [CONFIG_FILE, OLD_COPY] {
        add(file, tar::EntryType::Regular, clean_config)?;
    }
    for dir in std::iter::once(COPIES_DIR).chain(REPORT_DIRS) {
        add(dir, tar::EntryType::Regular, "")?;
        add(dir, tar::EntryType::Directory, "")?;
    }
    archive.into_inner()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_account_goes_and_the_agents_own_settings_stay() {
        let config = json!({
            "hasCompletedOnboarding": true,
            "oauthAccount": {"emailAddress": "someone@example.com", "organizationName": "Acme"},
            "userID": "u-1",
            "cachedGrowthBookFeatures": {"org": "Acme"},
            "mcpServers": {"notes": {"command": "notes-mcp"}},
            "projects": {
                "/root/agent": {"hasTrustDialogAccepted": true, "lastSessionId": "s-1", "allowedTools": ["Bash"]},
                "/tmp": {"lastCost": 1},
            },
        });
        assert_eq!(
            serde_json::from_str::<Value>(&without_account(&config.to_string())).expect("json"),
            json!({
                "hasCompletedOnboarding": true,
                "mcpServers": {"notes": {"command": "notes-mcp"}},
                "projects": {"/root/agent": {"hasTrustDialogAccepted": true, "allowedTools": ["Bash"]}},
            })
        );
        for nothing_to_keep in ["", "not json", "[]", r#"{"projects":[],"oauthAccount":{}}"#] {
            assert_eq!(without_account(nothing_to_keep), r#"{"hasCompletedOnboarding":true}"#);
        }
    }

    #[test]
    fn the_archive_replaces_each_file_and_empties_each_folder() {
        let archive = clean_archive("{}").expect("archive");
        assert!(!is_named_in(&archive));
        let mut opened = tar::Archive::new(archive.as_slice());
        let entries: Vec<(String, bool)> = opened
            .entries()
            .expect("entries")
            .map(|entry| {
                let entry = entry.expect("an entry");
                (entry.path().expect("path").display().to_string(), entry.header().entry_type().is_dir())
            })
            .collect();
        let folder = |path: &str| [(path.to_string(), false), (path.to_string(), true)];
        let expected = [(".claude.json".to_string(), false), (".claude.json.backup".to_string(), false)]
            .into_iter()
            .chain(folder(".claude/backups"))
            .chain(folder(".claude/telemetry"))
            .chain(folder(".claude/statsig"))
            .collect::<Vec<_>>();
        assert_eq!(entries, expected);
    }
}
