//! The Claude sign-in that the gateway holds for an agent of guest mode, so that the agent's
//! container never does: the owner-only host file, the placeholder the container gets in its place,
//! and the decision that moves a credential out of a container. File IO and decisions only: Docker
//! lives in `docker.rs`, and `claude_relay.rs` is the one user of the token.

use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use serde_json::Value;

const CREDENTIAL_FILE_SUFFIX: &str = "claude.json";
const OWNER_ONLY_FILE_MODE: u32 = 0o600;
/// The access token a container gets in place of the real one. Core starts its relay when it reads
/// this value.
const HELD_BY_GATEWAY: &str = "held-by-gateway";
const PLACEHOLDER_SCOPE: &str = "user:inference";

/// Where the Claude CLI keeps its sign-in inside a container.
pub(crate) const CONTAINER_CREDENTIAL_DIR: &str = "/root/.claude";
pub(crate) const CONTAINER_CREDENTIAL_FILE: &str = ".credentials.json";

/// Its text never holds a part of a credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CredentialError(String);

impl CredentialError {
    pub(crate) fn new(text: String) -> Self {
        Self(text)
    }
}

impl std::fmt::Display for CredentialError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for CredentialError {}

/// A real Claude sign-in: the blob as it was given, and the two facts the gateway reads from it.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ClaudeCredential {
    blob: String,
    access_token: String,
    expires_at: Option<i64>,
    refreshable: bool,
}

impl std::fmt::Debug for ClaudeCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClaudeCredential")
            .field("expires_at", &self.expires_at)
            .field("refreshable", &self.refreshable)
            .finish_non_exhaustive()
    }
}

/// What a credentials file holds.
enum Contents {
    Real(ClaudeCredential),
    Placeholder { expires_at: Option<i64> },
    Unusable,
}

fn read_contents(blob: &str) -> Contents {
    let Ok(parsed) = serde_json::from_str::<Value>(blob) else {
        return Contents::Unusable;
    };
    let oauth = &parsed["claudeAiOauth"];
    let text = |key: &str| oauth[key].as_str().map(str::trim).filter(|value| !value.is_empty());
    let expires_at = oauth["expiresAt"].as_i64();
    let refreshable = text("refreshToken").is_some();
    match text("accessToken") {
        Some(HELD_BY_GATEWAY) => Contents::Placeholder { expires_at },
        None if !refreshable => Contents::Unusable,
        access_token => Contents::Real(ClaudeCredential {
            blob: blob.to_string(),
            access_token: access_token.unwrap_or_default().to_string(),
            expires_at,
            refreshable,
        }),
    }
}

impl ClaudeCredential {
    pub(crate) fn access_token(&self) -> &str {
        &self.access_token
    }

    /// The sign-in a container's credentials file holds, `None` for anything else.
    pub(crate) fn in_container(file: &str) -> Option<Self> {
        match read_contents(file) {
            Contents::Real(credential) => Some(credential),
            _ => None,
        }
    }

    /// What the operator must do about it, if anything. The gateway never refreshes a token, so a
    /// login that lives on refreshes ends within hours.
    pub(crate) fn advice(&self, now_epoch_ms: u128) -> Option<&'static str> {
        if self.expires_at.is_some_and(|at| u128::try_from(at).unwrap_or(0) <= now_epoch_ms) {
            return Some("its claude sign-in has expired; sign it in with a token from `claude setup-token`");
        }
        self.refreshable.then_some(
            "its claude sign-in stops at its expiry, because the gateway does not refresh it; sign it in with a token from `claude setup-token`",
        )
    }

    /// The credentials file the container gets. Its expiry is the real one, from which core derives
    /// whether the agent is signed in.
    pub(crate) fn placeholder(&self) -> String {
        serde_json::json!({
            "claudeAiOauth": {
                "accessToken": HELD_BY_GATEWAY,
                "expiresAt": self.expires_at,
                "scopes": [PLACEHOLDER_SCOPE],
            }
        })
        .to_string()
    }
}

/// Take the credential out of a Claude sign-in body and leave the placeholder in its place.
pub(crate) fn take_from_sign_in(body: &mut Value) -> Result<ClaudeCredential, CredentialError> {
    let refused = |text: &str| Err(CredentialError(text.to_string()));
    let Some(blob) = body.get("credentials").and_then(Value::as_str) else {
        return refused("a claude sign-in needs credentials");
    };
    let Contents::Real(credential) = read_contents(blob) else {
        return refused("the claude credentials hold no usable access token");
    };
    if credential.refreshable {
        return refused("guest mode needs a long-lived token; make one with `claude setup-token`");
    }
    if credential.expires_at.is_none() {
        return refused("the claude credentials have no expiresAt");
    }
    body["credentials"] = credential.placeholder().into();
    Ok(credential)
}

// --- The host file ---

fn credential_path(agents_dir: &Path, agent: &str) -> PathBuf {
    agents_dir.join(format!("{agent}.{CREDENTIAL_FILE_SUFFIX}"))
}

pub(crate) fn load(agents_dir: &Path, agent: &str) -> Result<Option<ClaudeCredential>, CredentialError> {
    let path = credential_path(agents_dir, agent);
    let Some(blob) = read_host_file(&path)? else {
        return Ok(None);
    };
    match read_contents(&blob) {
        Contents::Real(credential) => Ok(Some(credential)),
        _ => Err(CredentialError(format!("{} holds no usable credential", path.display()))),
    }
}

/// Make `credential` the one the gateway holds for `agent`, or hold none.
pub(crate) fn store(
    agents_dir: &Path,
    agent: &str,
    credential: Option<&ClaudeCredential>,
) -> Result<(), CredentialError> {
    let path = credential_path(agents_dir, agent);
    match credential {
        Some(credential) => write_host_file(&path, &credential.blob),
        None => remove_host_file(&path),
    }
}

/// The text of one of the gateway's own files about an agent, `None` when there is none.
pub(crate) fn read_host_file(path: &Path) -> Result<Option<String>, CredentialError> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(CredentialError(format!("failed to read {}: {err}", path.display()))),
    }
}

/// Replace such a file. It is owner-only before it has content, and it is on the disk when this
/// returns, since the caller then changes the container.
pub(crate) fn write_host_file(path: &Path, text: &str) -> Result<(), CredentialError> {
    let failed = |err: std::io::Error| CredentialError(format!("failed to write {}: {err}", path.display()));
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir).map_err(failed)?;
    let tmp = path.with_extension("json.tmp");
    remove_file(&tmp).map_err(failed)?;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(OWNER_ONLY_FILE_MODE)
        .open(&tmp)
        .map_err(failed)?;
    file.write_all(text.as_bytes()).map_err(failed)?;
    file.sync_all().map_err(failed)?;
    std::fs::rename(&tmp, path).map_err(failed)?;
    sync_dir(dir).map_err(failed)
}

pub(crate) fn remove_host_file(path: &Path) -> Result<(), CredentialError> {
    remove_file(path).map_err(|err| CredentialError(format!("failed to delete {}: {err}", path.display())))
}

fn remove_file(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => Err(err),
        _ => Ok(()),
    }
}

fn sync_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::File::open(dir)?.sync_all()
}

/// Carry the credential across a rename. One left behind by an earlier agent of the new name goes.
pub(crate) fn rename(agents_dir: &Path, old: &str, new: &str) -> Result<(), CredentialError> {
    let (from, to) = (credential_path(agents_dir, old), credential_path(agents_dir, new));
    let moved = if from.exists() { std::fs::rename(&from, &to) } else { remove_file(&to) };
    moved.map_err(|err| CredentialError(format!("failed to move {}: {err}", from.display())))
}

/// Make the gateway hold `credential`, or none, and then have the agent follow through `tell_agent`,
/// whose answer comes back inside. The host decides alone: an agent that refuses or cannot start
/// neither keeps an old credential nor loses a new one. The start of an agent moves a credential
/// that is still in its container to the host, so a sign-out clears the host again after it.
pub(crate) async fn swap<Told>(
    agents_dir: &Path,
    agent: &str,
    credential: Option<&ClaudeCredential>,
    tell_agent: impl std::future::Future<Output = Told>,
) -> Result<Told, CredentialError> {
    store(agents_dir, agent, credential)?;
    let told = tell_agent.await;
    if credential.is_none() {
        store(agents_dir, agent, None)?;
    }
    Ok(told)
}

// --- The move out of a container ---

/// What takes a container's credentials file to the state guest mode asks for.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SealPlan {
    Nothing,
    /// Store the container's credential on the host, then write its placeholder.
    Move(ClaudeCredential),
    /// Write the placeholder of the credential the host already holds. `removes_credential` says
    /// whether the file held a real one.
    Replace { placeholder: String, removes_credential: bool },
}

/// `in_container` is the credentials file, `None` when there is none. The host's credential wins
/// over the container's: the operator gave it, while the container's can be from an old backup, a
/// move that stopped halfway, or the agent itself.
pub(crate) fn plan_seal(in_container: Option<&str>, held: Option<&ClaudeCredential>) -> SealPlan {
    let Some(contents) = in_container.map(read_contents) else {
        return SealPlan::Nothing;
    };
    let replace = |held: &ClaudeCredential, removes_credential| SealPlan::Replace {
        placeholder: held.placeholder(),
        removes_credential,
    };
    match (contents, held) {
        (Contents::Real(credential), None) => SealPlan::Move(credential),
        (Contents::Real(_) | Contents::Unusable, Some(held)) => replace(held, true),
        (Contents::Placeholder { expires_at }, Some(held)) if expires_at != held.expires_at => {
            replace(held, false)
        }
        (Contents::Placeholder { .. } | Contents::Unusable, _) => SealPlan::Nothing,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    const EXPIRES_AT: i64 = 1_900_000_000_000;

    fn blob(token: &str) -> String {
        serde_json::json!({"claudeAiOauth": {"accessToken": token, "expiresAt": EXPIRES_AT, "scopes": ["user:inference"]}})
            .to_string()
    }

    fn credential(token: &str) -> ClaudeCredential {
        let Contents::Real(credential) = read_contents(&blob(token)) else {
            panic!("a real credential");
        };
        credential
    }

    fn held_token(dir: &Path, agent: &str) -> Option<String> {
        load(dir, agent).expect("load").map(|held| held.access_token().to_string())
    }

    #[test]
    fn the_host_file_is_owner_only_and_holds_the_blob_as_given() {
        let dir = tempfile::tempdir().expect("tempdir");
        // A leftover of a killed write, with a looser mode.
        std::fs::write(dir.path().join("scout.claude.json.tmp"), "half").expect("leftover");
        store(dir.path(), "scout", Some(&credential("real"))).expect("store");

        let path = dir.path().join("scout.claude.json");
        assert_eq!(std::fs::read_to_string(&path).expect("read"), blob("real"));
        assert_eq!(std::fs::metadata(&path).expect("metadata").permissions().mode() & 0o777, 0o600);
        assert!(!dir.path().join("scout.claude.json.tmp").exists());
        assert_eq!(held_token(dir.path(), "scout").as_deref(), Some("real"));

        store(dir.path(), "scout", None).expect("clear");
        store(dir.path(), "scout", None).expect("clear twice");
        assert_eq!(held_token(dir.path(), "scout"), None);
    }

    #[test]
    fn a_rename_carries_the_credential_and_drops_one_left_under_the_new_name() {
        let dir = tempfile::tempdir().expect("tempdir");
        store(dir.path(), "old", Some(&credential("real"))).expect("store");
        store(dir.path(), "new", Some(&credential("stale"))).expect("store");
        rename(dir.path(), "old", "new").expect("rename");
        assert_eq!((held_token(dir.path(), "old"), held_token(dir.path(), "new").as_deref()), (None, Some("real")));

        rename(dir.path(), "old", "new").expect("rename an agent with no credential");
        assert_eq!(held_token(dir.path(), "new"), None);
    }

    #[test]
    fn a_sign_in_leaves_only_the_placeholder_in_the_body() {
        let mut body = serde_json::json!({"kind": "claude", "model": "opus-latest", "credentials": blob("real")});
        let taken = take_from_sign_in(&mut body).expect("take");
        assert_eq!(taken.access_token(), "real");
        assert!(!body.to_string().contains("real"));
        assert_eq!(body["model"], "opus-latest");
        assert_eq!(
            serde_json::from_str::<Value>(body["credentials"].as_str().expect("text")).expect("json"),
            serde_json::json!({"claudeAiOauth": {
                "accessToken": "held-by-gateway", "expiresAt": EXPIRES_AT, "scopes": ["user:inference"]}})
        );
    }

    #[test]
    fn a_sign_in_the_gateway_cannot_keep_is_refused_without_its_text() {
        let refreshable = r#"{"claudeAiOauth":{"accessToken":"secret","refreshToken":"secret","expiresAt":1}}"#;
        for (credentials, reason) in [
            (serde_json::json!(refreshable), "long-lived token"),
            (serde_json::json!(blob("held-by-gateway")), "no usable access token"),
            (serde_json::json!(r#"{"claudeAiOauth":{"accessToken":"secret"}}"#), "no expiresAt"),
            (serde_json::json!(r#"{"claudeAiOauth":"secret"}"#), "no usable access token"),
            (serde_json::json!("secret"), "no usable access token"),
            (Value::Null, "needs credentials"),
        ] {
            let mut body = serde_json::json!({"kind": "claude", "credentials": credentials});
            let error = take_from_sign_in(&mut body).expect_err("refused").to_string();
            assert!(error.contains(reason) && !error.contains("secret"), "{error}");
        }
    }

    #[test]
    fn a_debug_print_never_shows_the_token() {
        assert!(!format!("{:?}", credential("secret")).contains("secret"));
    }

    #[tokio::test]
    async fn an_agent_that_refuses_changes_nothing_of_what_the_gateway_holds() {
        let dir = tempfile::tempdir().expect("tempdir");
        store(dir.path(), "scout", Some(&credential("earlier"))).expect("store");
        let held = || held_token(dir.path(), "scout");

        let next = credential("next");
        let told = swap(dir.path(), "scout", Some(&next), async {
            assert_eq!(held().as_deref(), Some("next"), "the host holds it before the agent is told");
            Err::<(), _>("refused")
        });
        assert_eq!(told.await, Ok(Err("refused")));
        assert_eq!(held().as_deref(), Some("next"));

        let told = swap(dir.path(), "scout", None, async {
            assert_eq!(held(), None, "it is gone before the agent is told");
            // The start of an agent whose container still held one.
            store(dir.path(), "scout", Some(&credential("late"))).expect("store");
            Err::<(), _>("refused")
        });
        assert_eq!(told.await, Ok(Err("refused")));
        assert_eq!(held(), None);
    }

    #[test]
    fn the_operator_hears_of_a_sign_in_that_ends() {
        let advice = |token: &str, refresh: &str, now: u128| {
            let blob = serde_json::json!({"claudeAiOauth": {"accessToken": token, "refreshToken": refresh, "expiresAt": EXPIRES_AT}});
            ClaudeCredential::in_container(&blob.to_string()).expect("a sign-in").advice(now)
        };
        let expires_at = u128::try_from(EXPIRES_AT).expect("positive");
        assert_eq!(advice("a", "", expires_at - 1), None);
        assert!(advice("a", "r", expires_at - 1).expect("advice").contains("stops at its expiry"));
        for refresh in ["", "r"] {
            assert!(advice("a", refresh, expires_at).expect("advice").contains("has expired"));
        }
        assert_eq!(ClaudeCredential::in_container(&credential("a").placeholder()), None);
    }

    #[test]
    fn a_credential_in_a_container_moves_only_to_an_empty_host_file() {
        let (real, held) = (blob("real"), credential("held"));
        assert_eq!(plan_seal(Some(&real), None), SealPlan::Move(credential("real")));
        // A move that stopped after the host write, an old backup, or a login of the agent's own.
        assert_eq!(
            plan_seal(Some(&real), Some(&held)),
            SealPlan::Replace { placeholder: held.placeholder(), removes_credential: true }
        );
        // An upload that stopped halfway.
        assert_eq!(
            plan_seal(Some(&real[..20]), Some(&held)),
            SealPlan::Replace { placeholder: held.placeholder(), removes_credential: true }
        );
    }

    #[test]
    fn a_login_that_refreshes_moves_whole() {
        let login = r#"{"claudeAiOauth":{"accessToken":"a","refreshToken":"r","expiresAt":1}}"#;
        let SealPlan::Move(moved) = plan_seal(Some(login), None) else {
            panic!("the login moves");
        };
        assert!(moved.advice(0).is_some());
        assert_eq!(moved.blob, login, "nothing of it is lost");
        assert!(!moved.placeholder().contains("refreshToken"));
    }

    #[test]
    fn a_sealed_container_is_written_again_only_to_follow_the_real_expiry() {
        let held = credential("held");
        assert_eq!(plan_seal(Some(&held.placeholder()), Some(&held)), SealPlan::Nothing);
        let old = held.placeholder().replace(&EXPIRES_AT.to_string(), "5");
        assert_eq!(
            plan_seal(Some(&old), Some(&held)),
            SealPlan::Replace { placeholder: held.placeholder(), removes_credential: false }
        );
        assert_eq!(plan_seal(Some(&old), None), SealPlan::Nothing);
        assert_eq!(plan_seal(Some("not json"), None), SealPlan::Nothing);
        assert_eq!(plan_seal(None, Some(&held)), SealPlan::Nothing, "a signed-out agent stays signed out");
    }
}
