//! Thin HTTP proxy into an agent's config/provider endpoints.
//!
//! Vestad owns NO knowledge of credential file formats or provider parsing —
//! that all lives in the agent's `core/provider.py`. This module is just the
//! plumbing to call the agent's HTTP API authenticated with its agent token.

use std::path::Path;
use std::time::Duration;

use serde::Deserialize;

use crate::docker::read_agent_port_and_token;

/// Short HTTP timeout for the per-status-poll call; a hung agent should not
/// stall vestad's status loop. Status callers treat a timeout as `Starting`.
const STATUS_TIMEOUT: Duration = Duration::from_secs(2);
/// Longer timeout for config writes — the agent does file I/O.
const SET_TIMEOUT: Duration = Duration::from_secs(10);
/// Timeout for the live model-catalog relay: the agent's handler calls the Anthropic
/// Models API with a 15s budget (`claude_models.py`), so the relay must outlast it.
const MODELS_TIMEOUT: Duration = Duration::from_secs(20);

/// The largest answer vestad reads whole from an agent; a real one is a few kilobytes.
const ANSWER_MAX_BYTES: usize = 4 * 1024 * 1024;

/// The agent's `GET /status`: the readiness slice vestad needs to gate Alive vs `SettingUp` vs
/// `NotAuthenticated`. Distinct from the provider config it relays to the app via `GET /provider`.
#[derive(Deserialize, Debug)]
pub struct AgentStatusView {
    /// Defaults to `true` so a response missing the field isn't mislabeled `NotAuthenticated`; a
    /// not-authenticated agent reports `authed: false` explicitly.
    #[serde(default = "default_true")]
    pub authed: bool,
    /// Same back-compat default so a response without the field isn't stuck in `SettingUp`.
    #[serde(default = "default_true")]
    pub setup_complete: bool,
    /// Whether the agent has a provider chosen at all. Defaults to `true` for back-compat so an older
    /// agent that omits the field isn't mislabeled Unprovisioned; a fresh/signed-out agent reports
    /// `provider_configured: false` explicitly.
    #[serde(default = "default_true")]
    pub provider_configured: bool,
    /// Whether this boot's non-interruptible boot turns are done. Defaults to `true` for the brief
    /// pre-restart window where an older agent process omits the field, so it never reads as booting.
    #[serde(default = "default_true")]
    pub boot_complete: bool,
    /// The rate-limit window currently binding the agent, when its provider has rejected work.
    /// Absent on older agents, which is the same as not limited.
    #[serde(default)]
    pub rate_limited: Option<crate::docker::RateLimitedWindow>,
}

fn default_true() -> bool {
    true
}

pub struct AgentProvider<'a> {
    http_client: &'a reqwest::Client,
    agents_dir: &'a Path,
    name: String,
    /// The agent's address on its own bridge network (see `AgentStatusCache::bridge_ip`),
    /// which is where its API answers: each agent has its own network namespace.
    host: String,
}

impl<'a> AgentProvider<'a> {
    pub fn new(
        http_client: &'a reqwest::Client,
        agents_dir: &'a Path,
        name: impl Into<String>,
        host: impl Into<String>,
    ) -> Self {
        Self {
            http_client,
            agents_dir,
            name: name.into(),
            host: host.into(),
        }
    }

    /// GET the agent's /status readiness slice to gate its Alive status. Returns Err on network
    /// failure, missing env file (agent not yet provisioned), non-2xx, or timeout.
    pub async fn status(&self) -> Result<AgentStatusView, String> {
        self.get_json("/status", STATUS_TIMEOUT, "status").await
    }

    /// GET the agent's /config (prefs; vestad relays it to the app).
    pub async fn get_config(&self) -> Result<serde_json::Value, String> {
        self.get_json("/config", STATUS_TIMEOUT, "/config").await
    }

    /// GET the agent's /provider (active provider; vestad relays it to the app).
    pub async fn get_provider(&self) -> Result<serde_json::Value, String> {
        self.get_json("/provider", STATUS_TIMEOUT, "/provider")
            .await
    }

    /// GET the agent's /provider/models (live Claude catalog; vestad relays it to the app).
    pub async fn get_provider_models(&self) -> Result<serde_json::Value, String> {
        self.get_json("/provider/models", MODELS_TIMEOUT, "/provider/models")
            .await
    }

    /// PUT a prefs body to the agent's /config. Write only — caller restarts to apply.
    pub async fn put_config(&self, body: &serde_json::Value) -> Result<(), String> {
        self.write("PUT", "/config", Some(body)).await
    }

    /// PUT a provider body to /provider (sign in / switch). Write only — caller restarts to apply.
    pub async fn put_provider(&self, body: &serde_json::Value) -> Result<(), String> {
        self.write("PUT", "/provider", Some(body)).await
    }

    /// PATCH /provider (change model / context / thinking). Write only — caller restarts.
    pub async fn patch_provider(&self, body: &serde_json::Value) -> Result<(), String> {
        self.write("PATCH", "/provider", Some(body)).await
    }

    /// DELETE /provider (sign out, clearing credentials). Write only — caller restarts.
    pub async fn delete_provider(&self) -> Result<(), String> {
        self.write("DELETE", "/provider", None).await
    }

    /// Shared GET-and-parse helper for the relayed read endpoints.
    async fn get_json<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        timeout: Duration,
        label: &str,
    ) -> Result<T, String> {
        let (port, token) = self.port_and_token()?;
        let resp = self
            .http_client
            .get(format!("http://{}:{port}{path}", self.host))
            .header("X-Agent-Token", token)
            .timeout(timeout)
            .send()
            .await
            .map_err(|e| format!("agent {label} request failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("agent {label} returned HTTP {}", resp.status()));
        }
        let body = read_answer(resp)
            .await
            .map_err(|e| format!("agent {label} read failed: {e}"))?;
        serde_json::from_slice(&body).map_err(|e| format!("agent {label} parse failed: {e}"))
    }

    /// Shared body for the write endpoints: send `method path` with the agent token and an optional
    /// JSON body, mapping any non-2xx (or transport error) to a descriptive string.
    async fn write(
        &self,
        method: &str,
        path: &str,
        body: Option<&serde_json::Value>,
    ) -> Result<(), String> {
        let (port, token) = self.port_and_token()?;
        let url = format!("http://{}:{port}{path}", self.host);
        let mut req = match method {
            "PUT" => self.http_client.put(url),
            "PATCH" => self.http_client.patch(url),
            "DELETE" => self.http_client.delete(url),
            other => return Err(format!("unsupported agent write method {other}")),
        }
        .header("X-Agent-Token", token)
        .timeout(SET_TIMEOUT);
        if let Some(body) = body {
            req = req.json(body);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| format!("agent {path} request failed: {e}"))?;
        let status = resp.status();
        if status.is_success() {
            return Ok(());
        }
        let body = read_answer(resp).await.unwrap_or_default();
        let body_text = String::from_utf8_lossy(&body);
        Err(format!("agent {path} returned HTTP {status}: {body_text}"))
    }

    fn port_and_token(&self) -> Result<(u16, String), String> {
        let (port, token) = read_agent_port_and_token(&self.name, self.agents_dir);
        match (port, token) {
            (Some(p), Some(t)) => Ok((p, t)),
            _ => Err(format!(
                "agent '{}' missing port/token (env file not yet written)",
                self.name
            )),
        }
    }
}

async fn read_answer(mut response: reqwest::Response) -> Result<Vec<u8>, String> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| e.to_string())? {
        if body.len() + chunk.len() > ANSWER_MAX_BYTES {
            return Err(format!("the answer is larger than {ANSWER_MAX_BYTES} bytes"));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_complete_defaults_true_when_absent() {
        // Older agents predate the field; absence must not strand them in SettingUp.
        let s: AgentStatusView = serde_json::from_str(r#"{"authed":true}"#).unwrap();
        assert!(s.setup_complete);
    }

    #[test]
    fn authed_defaults_true_when_field_absent() {
        // A response without the `authed` key must not be mislabeled NotAuthenticated.
        let s: AgentStatusView = serde_json::from_str(r#"{"model":"opus"}"#).unwrap();
        assert!(s.authed && s.setup_complete);
    }

    #[test]
    fn parses_authed_and_setup_complete_ignoring_rest_of_provider() {
        // GET /status carries the two gating fields; vestad parses them and ignores any extras.
        let s: AgentStatusView = serde_json::from_str(
            r#"{"authed":true,"kind":"openrouter","setup_complete":false,"model":"deepseek/v4"}"#,
        )
        .unwrap();
        assert!(s.authed && !s.setup_complete);
    }

    #[test]
    fn parses_rate_limited_and_treats_the_absent_field_as_not_limited() {
        // Older agents omit the field entirely; a limited agent reports the window snake_case.
        let absent: AgentStatusView = serde_json::from_str(r#"{"authed":true}"#).unwrap();
        assert!(absent.rate_limited.is_none());
        let limited: AgentStatusView = serde_json::from_str(
            r#"{"authed":true,"rate_limited":{"window":"seven_day","resets_at":1787986800}}"#,
        )
        .unwrap();
        let window = limited.rate_limited.expect("limited window");
        assert_eq!(window.window.as_deref(), Some("seven_day"));
        assert_eq!(window.resets_at, Some(1_787_986_800));
        let bare: AgentStatusView =
            serde_json::from_str(r#"{"authed":true,"rate_limited":{"window":null,"resets_at":null}}"#).unwrap();
        assert_eq!(bare.rate_limited, Some(crate::docker::RateLimitedWindow { window: None, resets_at: None }));
    }
}
