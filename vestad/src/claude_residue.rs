//! What still holds an agent's Claude credential after it left the container's file: the image the
//! container came from and the container's own log. The record is one host file for each agent, from
//! before the credential leaves until the last copy is gone. File IO and decisions only.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::claude_credential::{read_host_file, remove_host_file, write_host_file, CredentialError};

const RESIDUE_FILE_SUFFIX: &str = ".claude-residue.json";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Residue {
    /// The id of the container that held the credential. A rebuild replaces it, and its log with it.
    pub(crate) container: String,
    /// The images that can hold the credential, by id or tag.
    pub(crate) images: BTreeSet<String>,
}

fn residue_path(agents_dir: &Path, agent: &str) -> PathBuf {
    agents_dir.join(format!("{agent}{RESIDUE_FILE_SUFFIX}"))
}

pub(crate) fn load(agents_dir: &Path, agent: &str) -> Result<Option<Residue>, CredentialError> {
    let path = residue_path(agents_dir, agent);
    let Some(text) = read_host_file(&path)? else {
        return Ok(None);
    };
    serde_json::from_str(&text)
        .map(Some)
        .map_err(|err| CredentialError::new(format!("{} is unreadable: {err}", path.display())))
}

/// Keep what of `residue` is left. A record with no image left is done.
pub(crate) fn store(agents_dir: &Path, agent: &str, residue: &Residue) -> Result<(), CredentialError> {
    let path = residue_path(agents_dir, agent);
    if residue.images.is_empty() {
        return remove_host_file(&path);
    }
    write_host_file(&path, &serde_json::json!(residue).to_string())
}

/// Record that `container` and `images` can hold the credential, beside what an earlier one left.
pub(crate) fn add(
    agents_dir: &Path,
    agent: &str,
    container: &str,
    images: impl IntoIterator<Item = String>,
) -> Result<(), CredentialError> {
    let mut residue = load(agents_dir, agent)?.unwrap_or_default();
    residue.container = container.to_string();
    residue.images.extend(images);
    store(agents_dir, agent, &residue)
}

/// Every agent that this host knows, and every deleted one whose credential is still in an image.
pub(crate) fn agent_names(agents_dir: &Path) -> BTreeSet<String> {
    let mut names: BTreeSet<String> = crate::docker::env_file_names(agents_dir).into_iter().collect();
    let files = std::fs::read_dir(agents_dir).into_iter().flatten().flatten();
    names.extend(files.filter_map(|file| {
        file.file_name().to_str()?.strip_suffix(RESIDUE_FILE_SUFFIX).map(str::to_string)
    }));
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    fn images(names: &[&str]) -> Vec<String> {
        names.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn a_record_grows_until_its_last_image_is_gone() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert_eq!(load(dir.path(), "scout").expect("load"), None);
        add(dir.path(), "scout", "c1", images(&["a"])).expect("add");
        add(dir.path(), "scout", "c2", images(&["b", "a"])).expect("add");
        let mut residue = load(dir.path(), "scout").expect("load").expect("a record");
        assert_eq!(residue, Residue { container: "c2".into(), images: images(&["a", "b"]).into_iter().collect() });

        residue.images.clear();
        store(dir.path(), "scout", &residue).expect("store");
        assert_eq!(load(dir.path(), "scout").expect("load"), None);
    }

    #[test]
    fn a_deleted_agent_is_known_while_its_record_stands() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("scout.env"), "").expect("env file");
        add(dir.path(), "gone", "c", images(&["a"])).expect("add");
        assert_eq!(agent_names(dir.path()).into_iter().collect::<Vec<_>>(), ["gone", "scout"]);
        assert!(agent_names(&dir.path().join("missing")).is_empty());
    }
}
